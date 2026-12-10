use hbb_common::{
    anyhow::{anyhow, Context},
    bail, log, ResultType,
};
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    mem::size_of,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::{null_mut, read_unaligned},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows::{
    core::{s, w, PCSTR, PCWSTR},
    Win32::{
        Foundation::{HANDLE, HWND, INVALID_HANDLE_VALUE},
        Security::Cryptography::{
            CertGetNameStringW, CERT_CONTEXT, CERT_NAME_ATTR_TYPE, szOID_DEVICE_SERIAL_NUMBER,
            szOID_ORGANIZATION_NAME,
        },
        Security::WinTrust::{
            WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
            WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2,
            WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL,
            WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
            WTD_STATEACTION_VERIFY, WTD_UI_NONE,
        },
        Storage::FileSystem::{
            GetFileInformationByHandle, GetFileVersionInfoSizeW, GetFileVersionInfoW,
            VerQueryValueW, BY_HANDLE_FILE_INFORMATION, FILE_SHARE_READ, VS_FIXEDFILEINFO,
        },
    },
};

const FIXED_FILE_INFO_SIGNATURE: u32 = 0xFEEF_04BD;
const REMEMBERED_FILES: usize = 8;
const OWN_IDENTITY_RETRY: Duration = Duration::from_secs(60);
const PUBLISHER_FIELDS: [PCSTR; 4] = [
    szOID_ORGANIZATION_NAME,
    szOID_DEVICE_SERIAL_NUMBER,
    s!("1.3.6.1.4.1.311.60.2.1.3"),
    s!("1.3.6.1.4.1.311.60.2.1.2"),
];

struct BuildIdentity {
    publisher: Vec<String>,
    product: String,
    version: u64,
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    volume: u32,
    index: u64,
    size: u64,
    written: u64,
}

fn own_identity(current_exe: &Path) -> Option<&'static BuildIdentity> {
    static OWN: OnceLock<BuildIdentity> = OnceLock::new();
    static LAST_FAILURE: Mutex<Option<Instant>> = Mutex::new(None);
    if let Some(own) = OWN.get() {
        return Some(own);
    }
    let mut last_failure = LAST_FAILURE.lock().unwrap_or_else(|e| e.into_inner());
    if last_failure.is_some_and(|at| at.elapsed() < OWN_IDENTITY_RETRY) {
        return None;
    }
    match pin(current_exe).and_then(|file| identity(&file, current_exe)) {
        Ok(identity) => Some(OWN.get_or_init(|| identity)),
        Err(err) => {
            log::info!("Other builds of this app cannot use the main ipc channel: {}", err);
            *last_failure = Some(Instant::now());
            None
        }
    }
}

pub(super) fn is_same_app_not_older(peer_exe: &Path, current_exe: &Path) -> bool {
    static VERDICTS: Mutex<Vec<(FileStamp, bool)>> = Mutex::new(Vec::new());
    let Some(own) = own_identity(current_exe) else {
        return false;
    };
    let Ok(file) = pin(peer_exe) else {
        return false;
    };
    let Ok(stamp) = file_stamp(&file) else {
        return false;
    };
    let mut verdicts = VERDICTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, accepted)) = verdicts.iter().find(|(known, _)| *known == stamp) {
        return *accepted;
    }
    let accepted = match identity(&file, peer_exe).and_then(|peer| same_app(own, &peer, false).map(|_| peer)) {
        Ok(peer) => {
            log::info!(
                "Another build of this app ({}) may use the main ipc channel: {}",
                version_text(peer.version),
                peer_exe.display()
            );
            true
        }
        Err(err) => {
            log::warn!("Another build may not use the main ipc channel: {}: {}", peer_exe.display(), err);
            false
        }
    };
    if verdicts.len() >= REMEMBERED_FILES {
        verdicts.remove(0);
    }
    verdicts.push((stamp, accepted));
    accepted
}

pub(super) fn pin_same_app(candidate: &Path, allow_older: bool) -> ResultType<File> {
    let current_exe = std::env::current_exe().context("Failed to find this app's own file")?;
    let own = own_identity(&current_exe)
        .ok_or_else(|| anyhow!("This app has no valid signature to compare with"))?;
    let file = pin(candidate)?;
    let candidate_identity = identity(&file, candidate)?;
    same_app(own, &candidate_identity, allow_older)?;
    Ok(file)
}

fn same_app(own: &BuildIdentity, other: &BuildIdentity, allow_older: bool) -> ResultType<()> {
    if other.publisher != own.publisher {
        bail!("it is signed by a different publisher");
    }
    if other.product != own.product {
        bail!("it is a different product '{}'", other.product);
    }
    if !allow_older && other.version < own.version {
        bail!(
            "it is older ({} < {})",
            version_text(other.version),
            version_text(own.version)
        );
    }
    Ok(())
}

fn version_text(version: u64) -> String {
    format!(
        "{}.{}.{}.{}",
        version >> 48,
        (version >> 32) & 0xFFFF,
        (version >> 16) & 0xFFFF,
        version & 0xFFFF
    )
}

fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    plain_path(path)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn pin(path: &Path) -> ResultType<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(plain_path(path))
        .with_context(|| format!("Failed to open {}", path.display()))
}

fn file_stamp(file: &File) -> ResultType<FileStamp> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .context("Failed to read file information")?;
    Ok(FileStamp {
        volume: info.dwVolumeSerialNumber,
        index: (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64,
        size: (info.nFileSizeHigh as u64) << 32 | info.nFileSizeLow as u64,
        written: (info.ftLastWriteTime.dwHighDateTime as u64) << 32
            | info.ftLastWriteTime.dwLowDateTime as u64,
    })
}

fn identity(file: &File, path: &Path) -> ResultType<BuildIdentity> {
    let path = wide(path);
    let publisher = verified_publisher(file, &path)?;
    let (product, version) = version_info(PCWSTR(path.as_ptr()))?;
    Ok(BuildIdentity {
        publisher,
        product,
        version,
    })
}

fn verified_publisher(file: &File, path: &[u16]) -> ResultType<Vec<String>> {
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        pgKnownSubject: null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_NONE | WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe {
        WinVerifyTrust(
            HWND(INVALID_HANDLE_VALUE.0),
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut c_void,
        )
    };
    let publisher = if status == 0 {
        signer_publisher(data.hWVTStateData)
    } else {
        Err(anyhow!("The file has no valid signature (0x{:08X})", status as u32))
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            HWND(INVALID_HANDLE_VALUE.0),
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut c_void,
        )
    };
    publisher
}

fn signer_publisher(state: HANDLE) -> ResultType<Vec<String>> {
    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    if provider.is_null() {
        bail!("The signature check left no result");
    }
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, false, 0) };
    if signer.is_null() {
        bail!("The signature has no signer");
    }
    let certificate = unsafe { WTHelperGetProvCertFromChain(signer, 0) };
    if certificate.is_null() || unsafe { (*certificate).pCert.is_null() } {
        bail!("The signing certificate is missing");
    }
    let certificate = unsafe { (*certificate).pCert } as *const CERT_CONTEXT;
    let publisher: Vec<String> = PUBLISHER_FIELDS
        .iter()
        .map(|field| subject_field(certificate, *field))
        .collect();
    if publisher[0].is_empty() {
        bail!("The signing certificate names no organization");
    }
    Ok(publisher)
}

fn subject_field(certificate: *const CERT_CONTEXT, field: PCSTR) -> String {
    let mut text = [0u16; 256];
    let length = unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_ATTR_TYPE,
            0,
            Some(field.as_ptr() as *const c_void),
            Some(&mut text),
        )
    } as usize;
    String::from_utf16_lossy(&text[..length.saturating_sub(1).min(text.len())])
}

fn version_info(path: PCWSTR) -> ResultType<(String, u64)> {
    let size = unsafe { GetFileVersionInfoSizeW(path, None) };
    if size == 0 {
        bail!("The file has no version information");
    }
    let mut block = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(path, None, size, block.as_mut_ptr() as *mut c_void) }
        .context("Failed to read the version information")?;
    let (fixed, length) = query_value(&block, w!("\\"))?;
    if (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
        bail!("The version information is incomplete");
    }
    let fixed = unsafe { read_unaligned(fixed as *const VS_FIXEDFILEINFO) };
    if fixed.dwSignature != FIXED_FILE_INFO_SIGNATURE {
        bail!("The version information is malformed");
    }
    let version = (fixed.dwFileVersionMS as u64) << 32 | fixed.dwFileVersionLS as u64;
    let (translation, length) = query_value(&block, w!("\\VarFileInfo\\Translation"))?;
    if length < 4 {
        bail!("The version information has no language");
    }
    let language = unsafe { read_unaligned(translation as *const u16) };
    let codepage = unsafe { read_unaligned((translation as *const u16).add(1)) };
    let key: Vec<u16> = format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\ProductName")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let (name, length) = query_value(&block, PCWSTR(key.as_ptr()))?;
    let name = unsafe { std::slice::from_raw_parts(name as *const u16, length as usize) };
    let product = String::from_utf16_lossy(name)
        .trim_end_matches('\0')
        .to_owned();
    if product.is_empty() {
        bail!("The version information has no product name");
    }
    Ok((product, version))
}

fn query_value(block: &[u8], key: PCWSTR) -> ResultType<(*const c_void, u32)> {
    let mut value: *mut c_void = null_mut();
    let mut length = 0u32;
    let found = unsafe {
        VerQueryValueW(
            block.as_ptr() as *const c_void,
            key,
            &mut value,
            &mut length,
        )
    };
    if !found.as_bool() || value.is_null() {
        bail!("The version information has no {}", unsafe {
            key.to_string().unwrap_or_default()
        });
    }
    Ok((value as *const c_void, length))
}
