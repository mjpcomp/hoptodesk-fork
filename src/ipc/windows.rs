use hbb_common::{
    anyhow::{anyhow, Context},
    bail, log,
    tokio::time::sleep,
    ResultType,
};
use parity_tokio_ipc::{ConnectionClient, SecurityAttributes};
use std::{
    ffi::c_void,
    fs::OpenOptions,
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, IntoRawHandle},
    },
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{CloseHandle, LocalFree, ERROR_PIPE_BUSY, HANDLE, HLOCAL},
        Security::{
            Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT},
            EqualSid, GetAce, GetTokenInformation, IsWellKnownSid, TokenUser,
            WinBuiltinAdministratorsSid, WinLocalServiceSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE,
            ACE_HEADER, ACL,
            DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_WRITE_DATA, SECURITY_IDENTIFICATION,
        },
        System::{
            Pipes::{GetNamedPipeServerProcessId, GetNamedPipeServerSessionId},
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
};

const CLIENT_ACCESS: u32 = FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0;
const PIPE_BUSY_RETRY: Duration = Duration::from_millis(50);
const REJECT_LOG_INTERVAL: Duration = Duration::from_secs(5);
const SYSTEM_SID: &str = "S-1-5-18";
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const CM_POSTFIX: &str = "_cm";
const SECURE_MAIN_SUFFIX: &str = "_v2";

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0))) };
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub(super) fn is_protected(postfix: &str) -> bool {
    postfix.is_empty() || postfix == CM_POSTFIX
}

pub(super) fn has_private_listener(postfix: &str) -> bool {
    postfix == CM_POSTFIX
        || postfix.starts_with(SESSION_CM_PREFIX)
        || postfix.starts_with(PORTABLE_SERVICE_PREFIX)
}

const SESSION_CM_PREFIX: &str = "_cm_s";
const PORTABLE_SERVICE_PREFIX: &str = "_portable_service_s";

pub(super) fn portable_service_postfix(sid: u32) -> String {
    format!("{PORTABLE_SERVICE_PREFIX}{sid}")
}

pub(super) async fn connect_portable_service(path: &str) -> ResultType<(ConnectionClient, u32)> {
    let client = open_pipe_waiting(path).await?;
    let pipe = HANDLE(client.as_raw_handle());
    let pid = server_pid(pipe)?;
    if !in_current_session(pipe)? {
        let error = anyhow!("Portable service IPC server belongs to a different session");
        log_rejection(path, &error);
        return Err(error);
    }
    if super::ipc_auth::peer_is_another_executable(Some(pid), None, PORTABLE_SERVICE_PREFIX) {
        let error = anyhow!("Portable service IPC server runs another executable");
        log_rejection(path, &error);
        return Err(error);
    }
    Ok((client, pid))
}

pub(super) fn session_cm_postfix(sid: u32) -> String {
    format!("{SESSION_CM_PREFIX}{sid}")
}

pub(super) async fn connect_session_cm(path: &str, sid: u32) -> ResultType<ConnectionClient> {
    let client = open_pipe_waiting(path).await?;
    let pipe = HANDLE(client.as_raw_handle());
    let pid = server_pid(pipe)?;
    let mut session = 0;
    unsafe { GetNamedPipeServerSessionId(pipe, &mut session) }
        .context("Failed to resolve session connection manager session")?;
    if session != sid {
        bail!("Session connection manager runs in session {} instead of {}", session, sid);
    }
    if super::ipc_auth::peer_is_another_executable(Some(pid), None, SESSION_CM_PREFIX) {
        bail!("Session connection manager runs another executable");
    }
    Ok(client)
}

pub(super) fn secure_main_path(main_path: &str) -> String {
    format!("{main_path}{SECURE_MAIN_SUFFIX}")
}

pub(super) fn listener_security_attributes() -> io::Result<SecurityAttributes> {
    owner_only_attributes("")
}

pub(super) fn secure_main_security_attributes() -> io::Result<SecurityAttributes> {
    owner_only_attributes(&format!("(A;;0x{CLIENT_ACCESS:x};;;WD)"))
}

fn owner_only_attributes(extra: &str) -> io::Result<SecurityAttributes> {
    let owner = current_process_user_sid_string()
        .map_err(|err| io::Error::new(io::ErrorKind::Other, err.to_string()))?;
    SecurityAttributes::from_sddl(&format!(
        "O:{owner}D:P(A;;GA;;;SY)(A;;GA;;;{owner}){extra}"
    ))
}

pub(super) fn session_agent_security_attributes() -> io::Result<SecurityAttributes> {
    SecurityAttributes::from_sddl("O:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)")
}

pub(super) async fn connect_session_agent(path: &str, sid: u32) -> ResultType<ConnectionClient> {
    let client = open_pipe_waiting(path).await?;
    ensure_session_agent_server(&client, sid)?;
    Ok(client)
}

fn ensure_session_agent_server(client: &ConnectionClient, sid: u32) -> ResultType<()> {
    let pipe = HANDLE(client.as_raw_handle());
    let pid = server_pid(pipe)?;
    if !owned_by_system(pipe)? {
        bail!("Session agent pipe is not owned by SYSTEM");
    }
    let mut session = 0;
    unsafe { GetNamedPipeServerSessionId(pipe, &mut session) }
        .context("Failed to resolve session agent session")?;
    if session != sid {
        bail!("Session agent runs in session {} instead of {}", session, sid);
    }
    if super::ipc_auth::peer_is_another_executable(Some(pid), None, "_session_agent") {
        bail!("Session agent runs another executable");
    }
    Ok(())
}

fn open_pipe(path: &str) -> io::Result<ConnectionClient> {
    let file = OpenOptions::new()
        .access_mode(CLIENT_ACCESS)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OVERLAPPED.0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(path)?;
    unsafe { ConnectionClient::from_raw_handle(file.into_raw_handle()) }
}

async fn open_pipe_waiting(path: &str) -> io::Result<ConnectionClient> {
    loop {
        match open_pipe(path) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                sleep(PIPE_BUSY_RETRY).await;
            }
            result => return result,
        }
    }
}

pub(super) async fn connect(path: &str, postfix: &str) -> ResultType<ConnectionClient> {
    let (client, verdict) = if postfix == CM_POSTFIX {
        let client = open_pipe_waiting(path).await?;
        let verdict = ensure_cm_server(&client);
        (client, verdict)
    } else {
        match open_pipe_waiting(&secure_main_path(path)).await {
            Ok(client) => {
                let verdict = ensure_secure_main_server(&client);
                (client, verdict)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let client = open_pipe_waiting(path).await?;
                let verdict = ensure_legacy_main_server(&client);
                (client, verdict)
            }
            Err(error) => return Err(error.into()),
        }
    };
    if let Err(error) = verdict {
        log_rejection(path, &error);
        return Err(error);
    }
    Ok(client)
}

pub(super) async fn connect_for_close(path: &str, postfix: &str) -> io::Result<ConnectionClient> {
    if postfix != CM_POSTFIX {
        if let Ok(client) = open_pipe_waiting(&secure_main_path(path)).await {
            return Ok(client);
        }
    }
    open_pipe_waiting(path).await
}

fn log_rejection(path: &str, error: &hbb_common::anyhow::Error) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.map_or(true, |at| at.elapsed() >= REJECT_LOG_INTERVAL) {
        *last = Some(Instant::now());
        log::warn!("Rejected untrusted Windows IPC server at '{}': {}", path, error);
    }
}

fn server_pid(pipe: HANDLE) -> ResultType<u32> {
    let mut pid = 0;
    unsafe { GetNamedPipeServerProcessId(pipe, &mut pid) }
        .context("Failed to resolve IPC server process")?;
    if pid == 0 {
        bail!("IPC server process is unavailable");
    }
    Ok(pid)
}

fn in_current_session(pipe: HANDLE) -> ResultType<bool> {
    let mut session = 0;
    unsafe { GetNamedPipeServerSessionId(pipe, &mut session) }
        .context("Failed to resolve IPC server session")?;
    Ok(crate::platform::windows::get_current_process_session_id() == Some(session))
}

fn ensure_cm_server(client: &ConnectionClient) -> ResultType<()> {
    let pipe = HANDLE(client.as_raw_handle());
    let pid = server_pid(pipe)?;
    if !in_current_session(pipe)? {
        bail!("IPC server belongs to a different session");
    }
    if super::ipc_auth::peer_is_another_executable(Some(pid), None, CM_POSTFIX) {
        bail!("IPC server runs another executable");
    }
    Ok(())
}

fn ensure_secure_main_server(client: &ConnectionClient) -> ResultType<()> {
    let pipe = HANDLE(client.as_raw_handle());
    server_pid(pipe)?;
    if ensure_pipe_security(pipe)? {
        return Ok(());
    }
    if !in_current_session(pipe)? {
        bail!("IPC server belongs to a different session");
    }
    Ok(())
}

fn ensure_legacy_main_server(client: &ConnectionClient) -> ResultType<()> {
    let pipe = HANDLE(client.as_raw_handle());
    server_pid(pipe)?;
    if in_current_session(pipe)? || owned_by_system_or_admins(pipe)? {
        return Ok(());
    }
    bail!("IPC server is neither in this session nor owned by SYSTEM or Administrators")
}

fn ensure_pipe_security(pipe: HANDLE) -> ResultType<bool> {
    let mut owner = PSID::default();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetSecurityInfo(
            pipe,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
        .ok()
        .context("Failed to read IPC server security descriptor")?;
    }
    let _descriptor = LocalAllocation(descriptor.0);
    if owner.0.is_null() || dacl.is_null() {
        bail!("IPC server has no owner or restricted DACL");
    }
    let owner_string = sid_string(owner)?;
    let system = owner_string == SYSTEM_SID;
    if !system && owner_string != current_process_user_sid_string()? {
        bail!("IPC server is not owned by the expected identity");
    }
    ensure_restricted_dacl(dacl, owner)?;
    Ok(system)
}

fn ensure_restricted_dacl(dacl: *const ACL, owner: PSID) -> ResultType<()> {
    for index in 0..unsafe { (*dacl).AceCount } {
        let mut ace = std::ptr::null_mut();
        unsafe { GetAce(dacl, index.into(), &mut ace) }
            .context("Failed to read IPC server access rule")?;
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE
            || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
        {
            bail!("Unsupported IPC server access rule");
        }
        let ace = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
        let sid = PSID(std::ptr::addr_of!(ace.SidStart) as *mut c_void);
        let trusted = unsafe {
            EqualSid(sid, owner).is_ok() || IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
        };
        if !trusted && ace.Mask & !CLIENT_ACCESS != 0 {
            bail!("IPC server grants untrusted users more than client access");
        }
    }
    Ok(())
}

pub(super) fn dir_is_private(path: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let Ok(dir) = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return false;
    };
    match dir.metadata() {
        Ok(meta) if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
        _ => return false,
    }
    let mut owner = PSID::default();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let read = unsafe {
        GetSecurityInfo(
            HANDLE(dir.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    };
    if read.ok().is_err() {
        return false;
    }
    let _descriptor = LocalAllocation(descriptor.0);
    let trusted = |sid: PSID| unsafe {
        IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool()
            || IsWellKnownSid(sid, WinLocalServiceSid).as_bool()
    };
    if owner.0.is_null() || dacl.is_null() || !trusted(owner) {
        return false;
    }
    for index in 0..unsafe { (*dacl).AceCount } {
        let mut ace = std::ptr::null_mut();
        if unsafe { GetAce(dacl, index.into(), &mut ace) }.is_err() {
            return false;
        }
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE
            || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
        {
            return false;
        }
        let ace = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
        if !trusted(PSID(std::ptr::addr_of!(ace.SidStart) as *mut c_void)) {
            return false;
        }
    }
    true
}

fn pipe_owner_is(pipe: HANDLE, admins_too: bool) -> ResultType<bool> {
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetSecurityInfo(
            pipe,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
        .ok()
        .context("Failed to read IPC server owner")?;
    }
    let _descriptor = LocalAllocation(descriptor.0);
    if owner.0.is_null() {
        bail!("IPC server has no owner");
    }
    Ok(unsafe {
        IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
            || (admins_too && IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool())
    })
}

fn owned_by_system_or_admins(pipe: HANDLE) -> ResultType<bool> {
    pipe_owner_is(pipe, true)
}

fn owned_by_system(pipe: HANDLE) -> ResultType<bool> {
    pipe_owner_is(pipe, false)
}

fn sid_string(sid: PSID) -> ResultType<String> {
    let mut string = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut string) }.context("Failed to convert SID")?;
    let _string = LocalAllocation(string.0.cast());
    Ok(unsafe { string.to_string() }?)
}

pub(super) fn current_process_user_sid_string() -> ResultType<String> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .context("Failed to open current process token")?;
    let token = OwnedHandle(token);
    let mut size = 0u32;
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut size) };
    if size == 0 {
        bail!("Failed to size current process token user");
    }
    let mut buffer = vec![0u8; size as usize];
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
    }
    .context("Failed to read current process token user")?;
    let user: TOKEN_USER = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast()) };
    if user.User.Sid.0.is_null() {
        return Err(anyhow!("Current process token has no user SID"));
    }
    sid_string(user.User.Sid)
}
