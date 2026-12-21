#[cfg(not(target_os = "android"))]
use arboard::{ClipboardData, ClipboardFormat};
#[cfg(target_os = "linux")]
use arboard::{LinuxClipboardKind, SetExtLinux};
use hbb_common::message_proto::*;
#[cfg(not(target_os = "android"))]
use hbb_common::{bail, log, ResultType};
#[cfg(not(target_os = "android"))]
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub const CLIPBOARD_NAME: &'static str = "clipboard";
#[cfg(feature = "unix-file-copy-paste")]
pub const FILE_CLIPBOARD_NAME: &'static str = "file-clipboard";
pub const CLIPBOARD_INTERVAL: u64 = 333;

// This format is used to store the flag in the clipboard.
#[cfg(not(target_os = "android"))]
const HOPTODESK_CLIPBOARD_OWNER_FORMAT: &'static str = "dyn.com.hoptodesk.owner";

// Add special format for Excel XML Spreadsheet
#[cfg(not(target_os = "android"))]
const CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET: &'static str = "XML Spreadsheet";

#[cfg(not(target_os = "android"))]
lazy_static::lazy_static! {
    static ref ARBOARD_MTX: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
    // cache the clipboard msg
    static ref LAST_MULTI_CLIPBOARDS: Arc<Mutex<MultiClipboards>> = Arc::new(Mutex::new(MultiClipboards::new()));
    // For updating in server and getting content in cm.
    // Clipboard on Linux is "server--clients" mode.
    // The clipboard content is owned by the server and passed to the clients when requested.
    // Plain text is the only exception, it does not require the server to be present.
    static ref CLIPBOARD_CTX: Arc<Mutex<Option<ClipboardContext>>> = Arc::new(Mutex::new(None));
    static ref VIEWER_PEERS: Mutex<Vec<Option<PeerTag>>> = Mutex::new(Vec::new());
}

#[cfg(not(target_os = "android"))]
const MAX_RELAYS: u32 = 1;

pub const OPTION_COPY_BETWEEN_SESSIONS: &str = "allow-copy-between-sessions";

#[cfg(not(target_os = "android"))]
fn copy_between_sessions_on() -> bool {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static CHECKED_AT: AtomicU64 = AtomicU64::new(0);
    static ON: AtomicBool = AtomicBool::new(false);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    if now.saturating_sub(CHECKED_AT.load(Ordering::Relaxed)) >= 2 {
        let on = hbb_common::config::LocalConfig::get_option_from_file(OPTION_COPY_BETWEEN_SESSIONS) == "Y";
        ON.store(on, Ordering::Relaxed);
        CHECKED_AT.store(now, Ordering::Relaxed);
    }
    ON.load(Ordering::Relaxed)
}

#[cfg(not(target_os = "android"))]
type PeerTag = [u8; 8];

#[cfg(not(target_os = "android"))]
fn peer_tag(peer_id: &str) -> Option<PeerTag> {
    use sha2::{Digest, Sha256};
    let typed = peer_id.split(|c| c == '@' || c == '?').next().unwrap_or_default();
    if !typed.chars().all(|c| c.is_ascii_digit() || c == ' ') {
        return None;
    }
    let bare: String = typed.chars().filter(|c| c.is_ascii_digit()).collect();
    if bare.is_empty() {
        return None;
    }
    let digest = Sha256::new()
        .chain_update(b"hoptodesk-clipboard-origin:")
        .chain_update(bare.as_bytes())
        .finalize();
    let mut tag = PeerTag::default();
    tag.copy_from_slice(&digest[..8]);
    Some(tag)
}

#[cfg(not(target_os = "android"))]
pub fn add_viewer_peer(peer_id: &str) {
    let tag = peer_tag(peer_id);
    let mut peers = VIEWER_PEERS.lock().unwrap();
    if !peers.contains(&tag) {
        peers.push(tag);
    }
}

#[cfg(not(target_os = "android"))]
fn pass_on_targets(side: ClipboardSide) -> Option<Vec<PeerTag>> {
    match side {
        ClipboardSide::Client => VIEWER_PEERS.lock().unwrap().iter().copied().collect(),
        ClipboardSide::Host => crate::server::authed_peer_ids()
            .into_iter()
            .chain(crate::ui_cm_interface::connected_peer_ids())
            .map(|id| peer_tag(&id))
            .collect(),
    }
}

#[cfg(not(target_os = "android"))]
fn owner_origin(owner: &[u8]) -> Option<(u8, PeerTag)> {
    if owner.len() != 2 + std::mem::size_of::<PeerTag>() {
        return None;
    }
    Some((owner[1], owner[2..].try_into().ok()?))
}

#[cfg(not(target_os = "android"))]
fn relays_to_send(owner: Option<&[u8]>) -> u32 {
    match owner {
        None => 0,
        Some(owner) => owner_origin(owner)
            .map(|(relays, _)| u32::from(relays) + 1)
            .unwrap_or(MAX_RELAYS),
    }
}

#[cfg(not(target_os = "android"))]
fn may_pass_on(
    side: ClipboardSide,
    owner: &[u8],
    has_files: bool,
    between_sessions: bool,
    targets: Option<&[PeerTag]>,
) -> bool {
    if has_files {
        return false;
    }
    if side.wrote(owner) && !(between_sessions && matches!(side, ClipboardSide::Client)) {
        return false;
    }
    let Some((relays, origin)) = owner_origin(owner) else {
        return false;
    };
    if u32::from(relays) >= MAX_RELAYS {
        return false;
    }
    match targets {
        Some(targets) if !targets.is_empty() => !targets.contains(&origin),
        _ => false,
    }
}

#[cfg(not(target_os = "android"))]
fn has_file_urls(_data: &[ClipboardData]) -> bool {
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "macos"))]
    return _data.iter().any(|c| matches!(c, ClipboardData::FileUrl(_)));
    #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "macos")))]
    false
}

#[cfg(not(target_os = "android"))]
const CLIPBOARD_GET_MAX_RETRY: usize = 3;
#[cfg(not(target_os = "android"))]
const CLIPBOARD_GET_RETRY_INTERVAL_DUR: Duration = Duration::from_millis(33);

#[cfg(not(target_os = "android"))]
pub fn is_format_accepted_from_peer(special_name: &str) -> bool {
    special_name == CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET
}

#[cfg(not(target_os = "android"))]
fn supported_formats() -> Vec<ClipboardFormat<'static>> {
    vec![
        ClipboardFormat::Text,
        ClipboardFormat::Html,
        ClipboardFormat::Rtf,
        ClipboardFormat::ImageRgba,
        ClipboardFormat::ImagePng,
        ClipboardFormat::ImageSvg,
        #[cfg(feature = "unix-file-copy-paste")]
        ClipboardFormat::FileUrl,
        ClipboardFormat::Special(CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET),
        ClipboardFormat::Special(hbb_common::brand::text_static(HOPTODESK_CLIPBOARD_OWNER_FORMAT)),
    ]
}

#[cfg(target_os = "windows")]
mod vm_clipboard_agent {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    static FAILS: AtomicU32 = AtomicU32::new(0);
    static SUPPRESS_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn owner_is_vm_agent() -> bool {
        use winapi::um::processthreadsapi::OpenProcess;
        use winapi::um::winbase::QueryFullProcessImageNameW;
        use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;
        use winapi::um::winuser::{GetClipboardOwner, GetWindowThreadProcessId};

        unsafe {
            let hwnd = GetClipboardOwner();
            if hwnd.is_null() {
                return false;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return false;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
            winapi::um::handleapi::CloseHandle(handle);
            if ok == 0 {
                return false;
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
            let name = path.rsplit(['\\', '/']).next().unwrap_or("");
            matches!(name, "vboxtray.exe" | "vmtoolsd.exe" | "prl_cc.exe")
        }
    }

    pub fn should_skip() -> bool {
        now_ms() < SUPPRESS_UNTIL_MS.load(Ordering::Relaxed) && owner_is_vm_agent()
    }

    pub fn record_read(failed_or_empty: bool) {
        if failed_or_empty && owner_is_vm_agent() {
            let n = FAILS.fetch_add(1, Ordering::Relaxed) + 1;
            if n >= 2 {
                let backoff_ms = (1000u64 << n.min(5)).min(30_000);
                SUPPRESS_UNTIL_MS.store(now_ms() + backoff_ms, Ordering::Relaxed);
                if n == 2 {
                    hbb_common::log::info!(
                        "Clipboard owned by a VM integration agent with unrenderable data; backing off reads"
                    );
                }
            }
        } else {
            FAILS.store(0, Ordering::Relaxed);
            SUPPRESS_UNTIL_MS.store(0, Ordering::Relaxed);
        }
    }
}

#[cfg(not(target_os = "android"))]
pub fn check_clipboard(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<Message> {
    let (msg, clipboards) = read_clipboard_message(ctx, side, force)?;
    *LAST_MULTI_CLIPBOARDS.lock().unwrap() = clipboards;
    Some(msg)
}

#[cfg(target_os = "linux")]
pub fn peek_clipboard(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<Message> {
    let (msg, _) = read_clipboard_message(ctx, side, force)?;
    Some(msg)
}

#[cfg(not(target_os = "android"))]
fn read_clipboard_message(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<(Message, MultiClipboards)> {
    #[cfg(target_os = "windows")]
    if vm_clipboard_agent::should_skip() {
        return None;
    }
    if ctx.is_none() {
        *ctx = ClipboardContext::new().ok();
    }
    let ctx2 = ctx.as_mut()?;
    match ctx2.get(side, force) {
        Ok(content) => {
            #[cfg(target_os = "windows")]
            vm_clipboard_agent::record_read(content.is_empty());
            if !content.is_empty() {
                let mut msg = Message::new();
                let mut clipboards = proto::create_multi_clipboards(content);
                clipboards.relays = ctx2.relays;
                msg.set_multi_clipboards(clipboards.clone());
                return Some((msg, clipboards));
            }
        }
        Err(e) => {
            #[cfg(target_os = "windows")]
            vm_clipboard_agent::record_read(true);
            log::error!("Failed to get clipboard content. {}", e);
        }
    }
    None
}

#[cfg(all(feature = "unix-file-copy-paste", target_os = "macos"))]
pub fn is_file_url_set_by_rustdesk(url: &Vec<String>) -> bool {
    if url.len() != 1 {
        return false;
    }
    url.iter()
        .next()
        .map(|s| {
            use clipboard::platform::unix::macos::pasteboard_context::TEMP_FILE_PREFIX;
            s.strip_prefix("file://")
                .unwrap_or(s)
                .trim_start_matches('/')
                .strip_prefix("tmp/")
                .and_then(|name| name.strip_prefix(TEMP_FILE_PREFIX))
                .map(|id| id.parse::<uuid::Uuid>().is_ok())
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

#[cfg(feature = "unix-file-copy-paste")]
pub fn check_clipboard_files(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<Vec<String>> {
    if ctx.is_none() {
        *ctx = ClipboardContext::new().ok();
    }
    let ctx2 = ctx.as_mut()?;
    match ctx2.get_files(side, force) {
        Ok(Some(urls)) => {
            if !urls.is_empty() {
                return Some(urls);
            }
        }
        Err(e) => {
            log::error!("Failed to get clipboard file urls. {}", e);
        }
        _ => {}
    }
    None
}

#[cfg(feature = "unix-file-copy-paste")]
pub fn update_clipboard_files(files: Vec<String>, side: ClipboardSide) {
    if !files.is_empty() {
        std::thread::spawn(move || {
            do_update_clipboard_(vec![ClipboardData::FileUrl(files)], side, "", 0);
        });
    }
}

#[cfg(feature = "unix-file-copy-paste")]
pub fn try_empty_clipboard_files(_side: ClipboardSide, _conn_id: i32) {
    std::thread::spawn(move || {
        let mut ctx = CLIPBOARD_CTX.lock().unwrap();
        if ctx.is_none() {
            match ClipboardContext::new() {
                Ok(x) => {
                    *ctx = Some(x);
                }
                Err(e) => {
                    log::error!("Failed to create clipboard context: {}", e);
                    return;
                }
            }
        }
        #[allow(unused_mut)]
        if let Some(mut ctx) = ctx.as_mut() {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            {
                use clipboard::platform::unix;
                if unix::fuse::empty_local_files(_side == ClipboardSide::Client, _conn_id) {
                    ctx.try_empty_clipboard_files(_side);
                }
            }
            #[cfg(target_os = "macos")]
            {
                ctx.try_empty_clipboard_files(_side);
                // No need to make sure the context is enabled.
                clipboard::ContextSend::proc(|context| -> ResultType<()> {
                    context.empty_clipboard(_conn_id).ok();
                    Ok(())
                })
                .ok();
            }
        }
    });
}

#[cfg(target_os = "windows")]
pub fn try_empty_clipboard_files(side: ClipboardSide, conn_id: i32) {
    log::debug!("try to empty {} cliprdr for conn_id {}", side, conn_id);
    let _ = clipboard::ContextSend::proc(|context| -> ResultType<()> {
        context.empty_clipboard(conn_id)?;
        Ok(())
    });
}

#[cfg(target_os = "windows")]
pub fn check_clipboard_cm() -> ResultType<MultiClipboards> {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if ctx.is_none() {
        match ClipboardContext::new() {
            Ok(x) => {
                *ctx = Some(x);
            }
            Err(e) => {
                hbb_common::bail!("Failed to create clipboard context: {}", e);
            }
        }
    }
    if let Some(ctx) = ctx.as_mut() {
        let content = ctx.get(ClipboardSide::Host, false)?;
        let mut clipboards = proto::create_multi_clipboards(content);
        clipboards.relays = ctx.relays;
        Ok(clipboards)
    } else {
        hbb_common::bail!("Failed to create clipboard context");
    }
}

#[cfg(not(target_os = "android"))]
fn update_clipboard_(
    multi_clipboards: Vec<Clipboard>,
    side: ClipboardSide,
    origin: &str,
    relays: u32,
) -> bool {
    let to_update_data = proto::from_multi_clipbards(multi_clipboards);
    if to_update_data.is_empty() {
        return false;
    }
    do_update_clipboard_(to_update_data, side, origin, relays)
}

#[cfg(not(target_os = "android"))]
pub fn set_local_text_clipboard(text: &str) -> bool {
    set_clipboard_data(&[ClipboardData::Text(text.to_owned())])
}

#[cfg(not(target_os = "android"))]
fn do_update_clipboard_(
    to_update_data: Vec<ClipboardData>,
    side: ClipboardSide,
    origin: &str,
    relays: u32,
) -> bool {
    let data = append_owner_marker(to_update_data, side, origin, relays);
    #[cfg(target_os = "linux")]
    return crate::server::input_service::after_typed_paste_settles(|| set_clipboard_data(&data));
    #[cfg(not(target_os = "linux"))]
    set_clipboard_data(&data)
}

#[cfg(not(target_os = "android"))]
fn set_clipboard_data(data: &[ClipboardData]) -> bool {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if ctx.is_none() {
        match ClipboardContext::new() {
            Ok(x) => {
                *ctx = Some(x);
            }
            Err(e) => {
                log::error!("Failed to create clipboard context: {}", e);
                return false;
            }
        }
    }
    if let Some(ctx) = ctx.as_mut() {
        if let Err(e) = ctx.set(data) {
            log::error!("Failed to set clipboard: {}", e);
            return false;
        }
        return true;
    }
    false
}

#[cfg(not(target_os = "android"))]
fn append_owner_marker(
    mut data: Vec<ClipboardData>,
    side: ClipboardSide,
    origin: &str,
    relays: u32,
) -> Vec<ClipboardData> {
    let mut owner = side.get_owner_data();
    if let Some(tag) = peer_tag(origin) {
        owner.push(u8::try_from(relays).unwrap_or(u8::MAX));
        owner.extend_from_slice(&tag);
    }
    let marker = ClipboardData::Special((
        hbb_common::brand::text(HOPTODESK_CLIPBOARD_OWNER_FORMAT).into_owned(),
        owner,
    ));
    #[cfg(target_os = "windows")]
    data.insert(0, marker);
    #[cfg(not(target_os = "windows"))]
    data.push(marker);
    data
}

#[cfg(target_os = "linux")]
pub fn set_text_clipboard_with_owner_sync(text: &str, side: ClipboardSide) -> ResultType<()> {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if ctx.is_none() {
        *ctx = Some(ClipboardContext::new()?);
    }
    let clipboard_ctx = match ctx.as_mut() {
        Some(ctx) => ctx,
        None => bail!("Failed to create clipboard context"),
    };
    let data = append_owner_marker(vec![ClipboardData::Text(text.to_owned())], side, "", 0);
    clipboard_ctx.set_with_owner_marker_for_linux(&data)
}

#[cfg(target_os = "linux")]
pub fn get_clipboard_text_sync() -> Option<String> {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if ctx.is_none() {
        *ctx = ClipboardContext::new().ok();
    }
    ctx.as_mut()?.inner.get_text().ok()
}

#[cfg(not(target_os = "android"))]
pub fn update_clipboard(multi_clipboards: Vec<Clipboard>, side: ClipboardSide) {
    update_clipboard_from(multi_clipboards, side, String::new(), 0);
}

#[cfg(not(target_os = "android"))]
pub fn update_clipboard_from(
    multi_clipboards: Vec<Clipboard>,
    side: ClipboardSide,
    origin: String,
    relays: u32,
) {
    std::thread::spawn(move || {
        update_clipboard_(multi_clipboards, side, &origin, relays);
    });
}

#[cfg(not(target_os = "android"))]
pub struct ClipboardContext {
    inner: arboard::Clipboard,
    relays: u32,
}

#[cfg(not(target_os = "android"))]
#[allow(unreachable_code)]
impl ClipboardContext {
    pub fn new() -> ResultType<ClipboardContext> {
        let board;
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        {
            board = arboard::Clipboard::new()?;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            let mut i = 1;
            loop {
                // Try 5 times to create clipboard
                // Arboard::new() connect to X server or Wayland compositor, which shoud be ok at most time
                // But sometimes, the connection may fail, so we retry here.
                match arboard::Clipboard::new() {
                    Ok(x) => {
                        board = x;
                        break;
                    }
                    Err(e) => {
                        if i == 5 {
                            return Err(e.into());
                        } else {
                            std::thread::sleep(std::time::Duration::from_millis(30 * i));
                        }
                    }
                }
                i += 1;
            }
        }

        Ok(ClipboardContext {
            inner: board,
            relays: 0,
        })
    }

    fn get_formats(&mut self, formats: &[ClipboardFormat]) -> ResultType<Vec<ClipboardData>> {
        for i in 0..CLIPBOARD_GET_MAX_RETRY {
            match self.inner.get_formats(formats) {
                Ok(data) => {
                    return Ok(data
                        .into_iter()
                        .filter(|c| !matches!(c, arboard::ClipboardData::None))
                        .collect())
                }
                Err(e) => match e {
                    arboard::Error::ClipboardOccupied => {
                        log::debug!("Failed to get clipboard formats, clipboard is occupied, retrying... {}", i + 1);
                        std::thread::sleep(CLIPBOARD_GET_RETRY_INTERVAL_DUR);
                    }
                    _ => {
                        log::error!("Failed to get clipboard formats, {}", e);
                        return Err(e.into());
                    }
                },
            }
        }
        bail!("Failed to get clipboard formats, clipboard is occupied, {CLIPBOARD_GET_MAX_RETRY} retries failed");
    }

    pub fn get(&mut self, side: ClipboardSide, force: bool) -> ResultType<Vec<ClipboardData>> {
        let data = self.get_formats_filter(&supported_formats(), side, force)?;
        // We have a seperate service named `file-clipboard` to handle file copy-paste.
        // We need to read the file urls because file copy may set the other clipboard formats such as text.
        #[cfg(feature = "unix-file-copy-paste")]
        {
            if data.iter().any(|c| matches!(c, ClipboardData::FileUrl(_))) {
                return Ok(vec![]);
            }
        }
        Ok(data)
    }

    fn get_formats_filter(
        &mut self,
        formats: &[ClipboardFormat],
        side: ClipboardSide,
        force: bool,
    ) -> ResultType<Vec<ClipboardData>> {
        let data = {
            let _lock = ARBOARD_MTX.lock().unwrap();
            self.get_formats(formats)?
        };
        if data.is_empty() {
            return Ok(data);
        }
        let owner = data.iter().find_map(|c| match c {
            ClipboardData::Special((s, d))
                if s.as_str() == hbb_common::brand::text(HOPTODESK_CLIPBOARD_OWNER_FORMAT) =>
            {
                Some(d.clone())
            }
            _ => None,
        });
        let data: Vec<ClipboardData> = data
            .into_iter()
            .filter(|c| match c {
                ClipboardData::Special((s, _)) => {
                    s.as_str() != hbb_common::brand::text(HOPTODESK_CLIPBOARD_OWNER_FORMAT)
                }
                // Skip synchronizing empty text to the remote clipboard
                ClipboardData::Text(text) => !text.is_empty(),
                _ => true,
            })
            .collect();
        self.relays = relays_to_send(owner.as_deref());
        if force || data.is_empty() {
            return Ok(data);
        }
        if let Some(owner) = owner {
            let targets = pass_on_targets(side);
            let between_sessions =
                matches!(side, ClipboardSide::Client) && copy_between_sessions_on();
            if !may_pass_on(side, &owner, has_file_urls(&data), between_sessions, targets.as_deref()) {
                return Ok(vec![]);
            }
        }
        Ok(data)
    }

    #[cfg(feature = "unix-file-copy-paste")]
    pub fn get_files(
        &mut self,
        side: ClipboardSide,
        force: bool,
    ) -> ResultType<Option<Vec<String>>> {
        let data = self.get_formats_filter(
            &[
                ClipboardFormat::FileUrl,
                ClipboardFormat::Special(hbb_common::brand::text_static(
                    HOPTODESK_CLIPBOARD_OWNER_FORMAT,
                )),
            ],
            side,
            force,
        )?;
        Ok(data.into_iter().find_map(|c| match c {
            ClipboardData::FileUrl(urls) => Some(urls),
            _ => None,
        }))
    }

    fn set(&mut self, data: &[ClipboardData]) -> ResultType<()> {
        let _lock = ARBOARD_MTX.lock().unwrap();
        for i in 0..CLIPBOARD_GET_MAX_RETRY {
            match self.inner.set_formats(data) {
                Ok(()) => return Ok(()),
                Err(arboard::Error::ClipboardOccupied) => {
                    log::debug!("Failed to set clipboard, clipboard is occupied, retrying... {}", i + 1);
                    std::thread::sleep(CLIPBOARD_GET_RETRY_INTERVAL_DUR);
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!("Failed to set clipboard, clipboard is occupied, {CLIPBOARD_GET_MAX_RETRY} retries failed");
    }

    #[cfg(target_os = "linux")]
    fn set_with_owner_marker_for_linux(&mut self, data: &[ClipboardData]) -> ResultType<()> {
        let _lock = ARBOARD_MTX.lock().unwrap();
        self.inner
            .set()
            .clipboard(LinuxClipboardKind::Clipboard)
            .formats(data)?;
        if let Err(e) = self
            .inner
            .set()
            .clipboard(LinuxClipboardKind::Primary)
            .formats(data)
        {
            log::warn!("Failed to set PRIMARY clipboard with owner marker: {}", e);
        }
        Ok(())
    }

    #[cfg(all(feature = "unix-file-copy-paste", target_os = "macos"))]
    fn get_file_urls_set_by_rustdesk(
        data: Vec<ClipboardData>,
        _side: ClipboardSide,
    ) -> Vec<String> {
        for item in data.into_iter() {
            if let ClipboardData::FileUrl(urls) = item {
                if is_file_url_set_by_rustdesk(&urls) {
                    return urls;
                }
            }
        }
        vec![]
    }

    #[cfg(all(feature = "unix-file-copy-paste", target_os = "linux"))]
    fn get_file_urls_set_by_rustdesk(data: Vec<ClipboardData>, side: ClipboardSide) -> Vec<String> {
        let exclude_path =
            clipboard::platform::unix::fuse::get_exclude_paths(side == ClipboardSide::Client);
        data.into_iter()
            .filter_map(|c| match c {
                ClipboardData::FileUrl(urls) => Some(
                    urls.into_iter()
                        .filter(|s| s.starts_with(&*exclude_path))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>()
    }

    #[cfg(feature = "unix-file-copy-paste")]
    fn try_empty_clipboard_files(&mut self, side: ClipboardSide) {
        let _lock = ARBOARD_MTX.lock().unwrap();
        if let Ok(data) = self.get_formats(&[ClipboardFormat::FileUrl]) {
            let urls = Self::get_file_urls_set_by_rustdesk(data, side);
            if !urls.is_empty() {
                // FIXME:
                // The host-side clear file clipboard `let _ = self.inner.clear();`,
                // does not work on KDE Plasma for the installed version.

                // Don't use `hbb_common::platform::linux::is_kde()` here.
                // It's not correct in the server process.
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                let is_kde_x11 = {
                    use hbb_common::platform::linux::CMD_SH;
                    let is_kde = std::process::Command::new(CMD_SH.as_str())
                        .arg("-c")
                        .arg("ps -e | grep -E kded[0-9]+ | grep -v grep")
                        .stdout(std::process::Stdio::piped())
                        .output()
                        .map(|o| !o.stdout.is_empty())
                        .unwrap_or(false);
                    is_kde && crate::platform::linux::is_x11()
                };
                #[cfg(target_os = "macos")]
                let is_kde_x11 = false;
                let clear_holder_text = if is_kde_x11 {
                    "Placeholder to clear the file clipbard"
                } else {
                    ""
                }
                .to_string();
                self.inner
                    .set_formats(&[
                        ClipboardData::Text(clear_holder_text),
                        ClipboardData::Special((
                            hbb_common::brand::text(HOPTODESK_CLIPBOARD_OWNER_FORMAT).into_owned(),
                            side.get_owner_data(),
                        )),
                    ])
                    .ok();
            }
        }
    }
}

pub fn is_support_multi_clipboard(peer_version: &str, peer_platform: &str) -> bool {
    use hbb_common::get_version_number;
    if get_version_number(peer_version) < get_version_number("1.3.0") {
        return false;
    }
    if ["", &hbb_common::whoami::Platform::Ios.to_string()].contains(&peer_platform) {
        return false;
    }
    if "Android" == peer_platform && get_version_number(peer_version) < get_version_number("1.3.3")
    {
        return false;
    }
    true
}

#[cfg(not(target_os = "android"))]
pub fn get_current_clipboard_msg(
    peer_version: &str,
    peer_platform: &str,
    side: ClipboardSide,
) -> Option<Message> {
    let mut multi_clipboards = LAST_MULTI_CLIPBOARDS.lock().unwrap();
    if multi_clipboards.clipboards.is_empty() {
        let mut ctx = ClipboardContext::new().ok()?;
        *multi_clipboards = proto::create_multi_clipboards(ctx.get(side, true).ok()?);
        multi_clipboards.relays = ctx.relays;
    }
    if multi_clipboards.clipboards.is_empty() {
        return None;
    }

    if is_support_multi_clipboard(peer_version, peer_platform) {
        let mut msg = Message::new();
        msg.set_multi_clipboards(multi_clipboards.clone());
        Some(msg)
    } else {
        // Find the first text clipboard and send it.
        multi_clipboards
            .clipboards
            .iter()
            .find(|c| c.format.enum_value() == Ok(hbb_common::message_proto::ClipboardFormat::Text))
            .map(|c| {
                let mut msg = Message::new();
                msg.set_clipboard(c.clone());
                msg
            })
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum ClipboardSide {
    Host,
    Client,
}

#[cfg(not(target_os = "android"))]
impl ClipboardSide {
    // 01: the clipboard is owned by the host
    // 10: the clipboard is owned by the client
    fn get_owner_data(&self) -> Vec<u8> {
        match self {
            ClipboardSide::Host => vec![0b01],
            ClipboardSide::Client => vec![0b10],
        }
    }

    fn wrote(&self, owner: &[u8]) -> bool {
        match owner.first() {
            Some(bits) => bits & self.get_owner_data()[0] != 0,
            None => false,
        }
    }
}

impl std::fmt::Display for ClipboardSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipboardSide::Host => write!(f, "host"),
            ClipboardSide::Client => write!(f, "client"),
        }
    }
}

pub use proto::get_msg_if_not_support_multi_clip;
mod proto {
    #[cfg(not(target_os = "android"))]
    use arboard::ClipboardData;
    use hbb_common::message_proto::{ClipboardFormat, Message, MultiClipboards};
    #[cfg(not(target_os = "android"))]
    use hbb_common::{compress::compress as compress_func, message_proto::Clipboard};
    #[cfg(not(target_os = "android"))]
    use hbb_common::compress::decompress;

    #[cfg(not(target_os = "android"))]
    fn plain_to_proto(s: String, format: ClipboardFormat) -> Clipboard {
        let compressed = compress_func(s.as_bytes());
        let compress = compressed.len() < s.as_bytes().len();
        let content = if compress {
            compressed
        } else {
            s.bytes().collect::<Vec<u8>>()
        };
        Clipboard {
            compress,
            content: content.into(),
            format: format.into(),
            ..Default::default()
        }
    }

    #[cfg(not(target_os = "android"))]
    fn image_to_proto(a: arboard::ImageData) -> Clipboard {
        match &a {
            arboard::ImageData::Rgba(rgba) => {
                let compressed = compress_func(&a.bytes());
                let compress = compressed.len() < a.bytes().len();
                let content = if compress {
                    compressed
                } else {
                    a.bytes().to_vec()
                };
                Clipboard {
                    compress,
                    content: content.into(),
                    width: rgba.width as _,
                    height: rgba.height as _,
                    format: ClipboardFormat::ImageRgba.into(),
                    ..Default::default()
                }
            }
            arboard::ImageData::Png(png) => Clipboard {
                compress: false,
                content: png.to_owned().to_vec().into(),
                format: ClipboardFormat::ImagePng.into(),
                ..Default::default()
            },
            arboard::ImageData::Svg(_) => {
                let compressed = compress_func(&a.bytes());
                let compress = compressed.len() < a.bytes().len();
                let content = if compress {
                    compressed
                } else {
                    a.bytes().to_vec()
                };
                Clipboard {
                    compress,
                    content: content.into(),
                    format: ClipboardFormat::ImageSvg.into(),
                    ..Default::default()
                }
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn special_to_proto(d: Vec<u8>, s: String) -> Clipboard {
        let compressed = compress_func(&d);
        let compress = compressed.len() < d.len();
        let content = if compress { compressed } else { d };
        Clipboard {
            compress,
            content: content.into(),
            format: ClipboardFormat::Special.into(),
            special_name: s,
            ..Default::default()
        }
    }

    #[cfg(not(target_os = "android"))]
    fn clipboard_data_to_proto(data: ClipboardData) -> Option<Clipboard> {
        let d = match data {
            ClipboardData::Text(s) => plain_to_proto(s, ClipboardFormat::Text),
            ClipboardData::Rtf(s) => plain_to_proto(s, ClipboardFormat::Rtf),
            ClipboardData::Html(s) => plain_to_proto(s, ClipboardFormat::Html),
            ClipboardData::Image(a) => image_to_proto(a),
            ClipboardData::Special((s, d)) => special_to_proto(d, s),
            _ => return None,
        };
        Some(d)
    }

    #[cfg(not(target_os = "android"))]
    pub fn create_multi_clipboards(vec_data: Vec<ClipboardData>) -> MultiClipboards {
        MultiClipboards {
            clipboards: vec_data
                .into_iter()
                .filter_map(clipboard_data_to_proto)
                .collect(),
            ..Default::default()
        }
    }

    #[cfg(not(target_os = "android"))]
    fn from_clipboard(clipboard: Clipboard) -> Option<ClipboardData> {
        let data = if clipboard.compress {
            decompress(&clipboard.content)
        } else {
            clipboard.content.into()
        };
        match clipboard.format.enum_value() {
            Ok(ClipboardFormat::Text) => String::from_utf8(data).ok().map(ClipboardData::Text),
            Ok(ClipboardFormat::Rtf) => String::from_utf8(data).ok().map(ClipboardData::Rtf),
            Ok(ClipboardFormat::Html) => String::from_utf8(data).ok().map(ClipboardData::Html),
            Ok(ClipboardFormat::ImageRgba) => {
                let width = usize::try_from(clipboard.width).ok().filter(|w| *w > 0)?;
                let height = usize::try_from(clipboard.height).ok().filter(|h| *h > 0)?;
                if width.checked_mul(height)?.checked_mul(4)? != data.len() {
                    return None;
                }
                Some(ClipboardData::Image(arboard::ImageData::rgba(
                    width,
                    height,
                    data.into(),
                )))
            }
            Ok(ClipboardFormat::ImagePng) => {
                Some(ClipboardData::Image(arboard::ImageData::png(data.into())))
            }
            Ok(ClipboardFormat::ImageSvg) => Some(ClipboardData::Image(arboard::ImageData::svg(
                std::str::from_utf8(&data).unwrap_or_default(),
            ))),
            Ok(ClipboardFormat::Special) => {
                if !super::is_format_accepted_from_peer(&clipboard.special_name) {
                    hbb_common::log::warn!("Dropped a clipboard entry with an unknown format name from the peer");
                    return None;
                }
                Some(ClipboardData::Special((clipboard.special_name, data)))
            }
            _ => None,
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn from_multi_clipbards(multi_clipboards: Vec<Clipboard>) -> Vec<ClipboardData> {
        multi_clipboards
            .into_iter()
            .filter_map(from_clipboard)
            .collect()
    }

    pub fn get_msg_if_not_support_multi_clip(
        version: &str,
        platform: &str,
        multi_clipboards: &MultiClipboards,
    ) -> Option<Message> {
        if crate::clipboard::is_support_multi_clipboard(version, platform) {
            return None;
        }

        // Find the first text clipboard and send it.
        multi_clipboards
            .clipboards
            .iter()
            .find(|c| c.format.enum_value() == Ok(ClipboardFormat::Text))
            .map(|c| {
                let mut msg = Message::new();
                msg.set_clipboard(c.clone());
                msg
            })
    }
}

#[cfg(target_os = "android")]
pub fn handle_msg_clipboard(mut cb: Clipboard) {
    use hbb_common::protobuf::Message;

    if cb.compress {
        cb.content = bytes::Bytes::from(hbb_common::compress::decompress(&cb.content));
    }
    let multi_clips = MultiClipboards {
        clipboards: vec![cb],
        ..Default::default()
    };
    if let Ok(bytes) = multi_clips.write_to_bytes() {
        let _ = scrap::android::ffi::call_clipboard_manager_update_clipboard(&bytes);
    }
}

#[cfg(target_os = "android")]
pub fn handle_msg_multi_clipboards(mut mcb: MultiClipboards) {
    use hbb_common::protobuf::Message;

    for cb in mcb.clipboards.iter_mut() {
        if cb.compress {
            cb.content = bytes::Bytes::from(hbb_common::compress::decompress(&cb.content));
        }
    }
    if let Ok(bytes) = mcb.write_to_bytes() {
        let _ = scrap::android::ffi::call_clipboard_manager_update_clipboard(&bytes);
    }
}

#[cfg(target_os = "android")]
pub fn get_clipboards_msg(client: bool) -> Option<Message> {
    let mut clipboards = scrap::android::ffi::get_clipboards(client)?;
    let mut msg = Message::new();
    for c in &mut clipboards.clipboards {
        let compressed = hbb_common::compress::compress(&c.content);
        let compress = compressed.len() < c.content.len();
        if compress {
            c.content = compressed.into();
        }
        c.compress = compress;
    }
    msg.set_multi_clipboards(clipboards);
    Some(msg)
}

#[cfg(not(target_os = "android"))]
pub mod clipboard_listener {
    use clipboard_master::{CallbackResult, ClipboardHandler, Master, Shutdown};
    use hbb_common::{bail, log, ResultType};
    use std::{
        collections::HashMap,
        io,
        sync::mpsc::{channel, Sender},
        sync::{Arc, Mutex},
        thread::JoinHandle,
    };

    lazy_static::lazy_static! {
        pub static ref CLIPBOARD_LISTENER: Arc<Mutex<ClipboardListener>> = Default::default();
    }

    struct Handler {
        subscribers: Arc<Mutex<HashMap<String, Sender<CallbackResult>>>>,
    }

    impl ClipboardHandler for Handler {
        fn on_clipboard_change(&mut self) -> CallbackResult {
            let sub_lock = self.subscribers.lock().unwrap();
            for tx in sub_lock.values() {
                tx.send(CallbackResult::Next).ok();
            }
            CallbackResult::Next
        }

        fn on_clipboard_error(&mut self, error: io::Error) -> CallbackResult {
            let msg = format!("Clipboard listener error: {}", error);
            let sub_lock = self.subscribers.lock().unwrap();
            for tx in sub_lock.values() {
                tx.send(CallbackResult::StopWithError(io::Error::new(
                    io::ErrorKind::Other,
                    msg.clone(),
                )))
                .ok();
            }
            CallbackResult::Next
        }
    }

    #[derive(Default)]
    pub struct ClipboardListener {
        subscribers: Arc<Mutex<HashMap<String, Sender<CallbackResult>>>>,
        handle: Option<(Shutdown, JoinHandle<()>)>,
    }

    pub fn subscribe(name: String, tx: Sender<CallbackResult>) -> ResultType<()> {
        let mut listener_lock = CLIPBOARD_LISTENER.lock().unwrap();
        listener_lock
            .subscribers
            .lock()
            .unwrap()
            .insert(name.clone(), tx);

        cleanup_stale_listener(&mut listener_lock);
        if listener_lock.handle.is_none() {
            let handler = Handler {
                subscribers: listener_lock.subscribers.clone(),
            };
            let (tx_start_res, rx_start_res) = channel();
            let h = start_clipbard_master_thread(handler, tx_start_res);
            let shutdown = match rx_start_res.recv() {
                Ok((Some(s), _)) => s,
                Ok((None, err)) => {
                    bail!(err);
                }

                Err(e) => {
                    bail!("Failed to create clipboard listener: {}", e);
                }
            };
            listener_lock.handle = Some((shutdown, h));
        }

        Ok(())
    }

    fn cleanup_stale_listener(listener: &mut ClipboardListener) {
        if !listener
            .handle
            .as_ref()
            .map(|(_, h)| h.is_finished())
            .unwrap_or(false)
        {
            return;
        }
        if let Some((shutdown, h)) = listener.handle.take() {
            log::warn!("Cleaning up stale clipboard listener handle");
            if let Err(e) = h.join() {
                log::error!(
                    "Clipboard listener thread panicked during stale cleanup: {:?}",
                    e
                );
            }
            drop(shutdown);
        }
    }

    pub fn unsubscribe(name: &str) {
        let mut listener_lock = CLIPBOARD_LISTENER.lock().unwrap();
        let is_empty = {
            let mut sub_lock = listener_lock.subscribers.lock().unwrap();
            if let Some(tx) = sub_lock.remove(name) {
                tx.send(CallbackResult::Stop).ok();
            }
            sub_lock.is_empty()
        };
        if is_empty {
            if let Some((shutdown, h)) = listener_lock.handle.take() {
                shutdown.signal();
                h.join().ok();
            }
        }
    }

    fn start_clipbard_master_thread(
        handler: impl ClipboardHandler + Send + 'static,
        tx_start_res: Sender<(Option<Shutdown>, String)>,
    ) -> JoinHandle<()> {
        // https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getmessage#:~:text=The%20window%20must%20belong%20to%20the%20current%20thread.
        let h = std::thread::spawn(move || match Master::new(handler) {
            Ok(mut master) => {
                tx_start_res
                    .send((Some(master.shutdown_channel()), "".to_owned()))
                    .ok();
                if let Err(_err) = master.run() {
                } else {
                }
            }
            Err(err) => {
                tx_start_res
                    .send((
                        None,
                        format!("Failed to create clipboard listener: {}", err),
                    ))
                    .ok();
            }
        });
        h
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    fn owner(side: ClipboardSide, origin: &str, relays: u32) -> Vec<u8> {
        let marker = append_owner_marker(vec![], side, origin, relays);
        match marker.into_iter().next() {
            Some(ClipboardData::Special((_, owner))) => owner,
            _ => unreachable!(),
        }
    }

    fn tags(ids: &[&str]) -> Option<Vec<PeerTag>> {
        ids.iter().map(|id| peer_tag(id)).collect()
    }

    fn passes(side: ClipboardSide, owner: &[u8], targets: &Option<Vec<PeerTag>>) -> bool {
        may_pass_on(side, owner, false, false, targets.as_deref())
    }

    fn passes_between_sessions(owner: &[u8], targets: &Option<Vec<PeerTag>>) -> bool {
        may_pass_on(ClipboardSide::Client, owner, false, true, targets.as_deref())
    }

    #[test]
    fn a_side_never_passes_on_what_it_wrote() {
        let laptop = tags(&["100000001"]);
        assert!(!passes(ClipboardSide::Host, &owner(ClipboardSide::Host, "100000002", 0), &laptop));
        assert!(!passes(ClipboardSide::Client, &owner(ClipboardSide::Client, "100000002", 0), &laptop));
    }

    #[test]
    fn a_copy_travels_down_a_chain_in_both_directions() {
        let from_laptop = owner(ClipboardSide::Host, "100000001", 0);
        assert!(passes(ClipboardSide::Client, &from_laptop, &tags(&["100000003"])));
        assert_eq!(relays_to_send(Some(&from_laptop)), 1);
        let from_device = owner(ClipboardSide::Client, "100000003", 0);
        assert!(passes(ClipboardSide::Host, &from_device, &tags(&["100000001", "100000004"])));
        assert_eq!(relays_to_send(None), 0);
    }

    #[test]
    fn with_the_switch_on_a_copy_goes_from_one_session_to_another() {
        let second_session = tags(&["100000002"]);
        let from_first_session = owner(ClipboardSide::Client, "100000001", 0);
        assert!(!passes(ClipboardSide::Client, &from_first_session, &second_session));
        assert!(passes_between_sessions(&from_first_session, &second_session));
        assert!(!passes_between_sessions(&from_first_session, &tags(&["100000001"])));
        assert!(!passes_between_sessions(&owner(ClipboardSide::Client, "100000001", 1), &second_session));
        assert!(!passes_between_sessions(&owner(ClipboardSide::Client, "", 0), &second_session));
        assert!(!may_pass_on(ClipboardSide::Client, &from_first_session, true, true, second_session.as_deref()));
        assert!(!may_pass_on(ClipboardSide::Host, &owner(ClipboardSide::Host, "100000001", 0), false, true, second_session.as_deref()));
    }

    #[test]
    fn a_copy_passes_through_one_computer_at_most() {
        let at_device = owner(ClipboardSide::Host, "100000002", 1);
        assert!(!passes(ClipboardSide::Client, &at_device, &tags(&["100000004"])));
        let from_old_marker = vec![0b01];
        assert_eq!(relays_to_send(Some(&from_old_marker)), MAX_RELAYS);
    }

    #[test]
    fn a_ring_of_three_stops_after_one_pass() {
        let ids = ["100000001", "100000002", "100000003"];
        let mut hops = 0;
        let mut relays = relays_to_send(None);
        let mut from = 0;
        loop {
            let at = (from + 1) % ids.len();
            let next = (at + 1) % ids.len();
            let marker = owner(ClipboardSide::Host, ids[from], relays);
            hops += 1;
            if !passes(ClipboardSide::Client, &marker, &tags(&[ids[next]])) {
                break;
            }
            relays = relays_to_send(Some(&marker));
            from = at;
            assert!(hops < 10);
        }
        assert_eq!(hops, 2);
    }

    #[test]
    fn a_copy_never_goes_back_to_the_computer_it_came_from() {
        let both_ways = tags(&["100000001"]);
        assert!(!passes(ClipboardSide::Client, &owner(ClipboardSide::Host, "100000001", 0), &both_ways));
        assert!(!passes(ClipboardSide::Host, &owner(ClipboardSide::Client, "100000001", 0), &both_ways));
        let typed_with_server = tags(&["100 000 001@relay.example"]);
        assert!(!passes(ClipboardSide::Host, &owner(ClipboardSide::Client, "100000001", 0), &typed_with_server));
    }

    #[test]
    fn an_address_connection_passes_nothing() {
        assert_eq!(peer_tag("192.0.2.20"), None);
        assert_eq!(peer_tag("desktop-example.local"), None);
        let marker = owner(ClipboardSide::Client, "192.0.2.20", 0);
        assert_eq!(marker, vec![0b10]);
        let mixed = tags(&["100000003", "192.0.2.20"]);
        assert!(!passes(ClipboardSide::Client, &owner(ClipboardSide::Host, "100000001", 0), &mixed));
    }

    #[test]
    fn unknown_origin_files_and_no_session_stay_local() {
        let device = tags(&["100000003"]);
        assert!(!passes(ClipboardSide::Client, &owner(ClipboardSide::Host, "", 0), &device));
        assert!(!passes(ClipboardSide::Client, &[0b01], &device));
        let from_laptop = owner(ClipboardSide::Host, "100000001", 0);
        assert!(!may_pass_on(ClipboardSide::Client, &from_laptop, true, false, device.as_deref()));
        assert!(!passes(ClipboardSide::Client, &from_laptop, &Some(vec![])));
        assert!(!passes(ClipboardSide::Host, &owner(ClipboardSide::Client, "100000003", 0), &Some(vec![])));
    }

    #[test]
    fn the_marker_holds_a_tag_not_the_id_text() {
        let marker = owner(ClipboardSide::Host, "100000001", 0);
        assert_eq!(marker.len(), 10);
        assert!(!marker.windows(9).any(|w| w == b"100000001"));
        assert_eq!(marker[0] & 0b11, 0b01);
    }

    #[test]
    fn peer_cannot_name_a_clipboard_format() {
        assert!(is_format_accepted_from_peer(CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET));
        assert!(!is_format_accepted_from_peer("text/uri-list"));
        assert!(!is_format_accepted_from_peer(HOPTODESK_CLIPBOARD_OWNER_FORMAT));
        assert!(!is_format_accepted_from_peer(""));
    }

    #[test]
    fn a_named_entry_from_the_peer_is_dropped_unless_known() {
        use hbb_common::message_proto::Clipboard;
        let planted = Clipboard {
            format: hbb_common::message_proto::ClipboardFormat::Special.into(),
            special_name: "text/uri-list".to_owned(),
            content: b"file:///Users/example/secret".to_vec().into(),
            ..Default::default()
        };
        let known = Clipboard {
            format: hbb_common::message_proto::ClipboardFormat::Special.into(),
            special_name: CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET.to_owned(),
            content: b"<xml/>".to_vec().into(),
            ..Default::default()
        };
        assert_eq!(proto::from_multi_clipbards(vec![planted, known]).len(), 1);
    }
}
