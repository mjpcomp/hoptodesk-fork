use crate::privacy_mode::PrivacyModeState;
#[cfg(not(target_os = "ios"))]
use crate::ui_interface::{get_local_option, set_local_option};
use bytes::Bytes;
#[cfg(not(target_os = "ios"))]
use parity_tokio_ipc::{Connection as Conn, ConnectionClient as ConnClient, Endpoint, Incoming};
use serde_derive::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(not(target_os = "ios"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
use std::fs::File;
#[cfg(not(windows))]
#[cfg(not(target_os = "ios"))]
use std::io::prelude::*;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use clipboard::ClipboardFile;
#[cfg(not(target_os = "ios"))]
use hbb_common::{
    api,
    allow_err, bail, bytes,
    bytes_codec::BytesCodec,
    config::{self, Config, Config2},
    futures::StreamExt as _,
    futures_util::sink::SinkExt,
    log, password_security as password, timeout,
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite},
    },
    tokio_util::codec::Framed,
    ResultType,
};
#[cfg(target_os = "ios")]
use hbb_common::{
    bytes,
    config::{self, Config, Config2},
};

#[cfg(not(target_os = "ios"))]
use crate::{common::is_server, privacy_mode, rendezvous_mediator::RendezvousMediator};

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[path = "ipc/auth.rs"]
mod ipc_auth;
#[cfg(target_os = "linux")]
pub(crate) use ipc_auth::is_allowed_service_peer_uid;

#[cfg(windows)]
#[path = "ipc/windows.rs"]
mod ipc_windows;

#[cfg(windows)]
pub fn dir_is_private(path: &std::path::Path) -> bool {
    ipc_windows::dir_is_private(path)
}

#[cfg(windows)]
pub(crate) fn current_user_sid_string() -> ResultType<String> {
    ipc_windows::current_process_user_sid_string()
}

#[cfg(windows)]
pub(crate) fn portable_service_postfix() -> ResultType<String> {
    let sid = crate::platform::windows::get_current_process_session_id()
        .ok_or_else(|| hbb_common::anyhow::anyhow!("Failed to read the current session"))?;
    Ok(ipc_windows::portable_service_postfix(sid))
}

#[cfg(windows)]
pub(crate) async fn connect_portable_service(
    ms_timeout: u64,
) -> ResultType<(ConnectionTmpl<ConnClient>, u32)> {
    let path = Config::ipc_path(&portable_service_postfix()?);
    let (client, server_pid) =
        timeout(ms_timeout, ipc_windows::connect_portable_service(&path)).await??;
    Ok((ConnectionTmpl::new(client), server_pid))
}

#[cfg(windows)]
#[path = "ipc/signed_build.rs"]
mod ipc_signed_build;

#[cfg(windows)]
pub fn pin_signed_update(path: &std::path::Path) -> ResultType<std::fs::File> {
    ipc_signed_build::pin_same_app(path, false)
}

#[cfg(windows)]
pub fn pin_signed_build(path: &std::path::Path) -> ResultType<std::fs::File> {
    ipc_signed_build::pin_same_app(path, true)
}

#[cfg(all(target_os = "linux", feature = "drm"))]
#[path = "ipc/drm.rs"]
mod ipc_drm;

#[cfg(all(target_os = "linux", feature = "drm"))]
pub use ipc_drm::{start_drm, DmabufDesc, DrmDisplayInfo, DrmPlacement};

#[cfg(all(target_os = "linux", feature = "drm"))]
pub(crate) use ipc_drm::connect_drm;

#[cfg(all(target_os = "linux", feature = "drm"))]
pub(crate) use ipc_auth::authorize_service_scoped_ipc_connection;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use ipc_auth::peer_uid_from_fd;

// IPC actions here.
#[cfg(not(target_os = "ios"))]
pub const IPC_ACTION_CLOSE: &str = "close";
#[cfg(not(target_os = "ios"))]
pub static EXIT_RECV_CLOSE: AtomicBool = AtomicBool::new(true);

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum FS {
    ReadEmptyDirs {
        dir: String,
        include_hidden: bool,
    },
    ReadDir {
        dir: String,
        include_hidden: bool,
    },
    SearchDir {
        id: i32,
        dir: String,
        pattern: String,
        include_hidden: bool,
    },
    RemoveDir {
        path: String,
        id: i32,
        recursive: bool,
    },
    RemoveFile {
        path: String,
        id: i32,
        file_num: i32,
    },
    CreateDir {
        path: String,
        id: i32,
    },
    NewWrite {
        path: String,
        id: i32,
        file_num: i32,
        files: Vec<(String, u64)>,
        overwrite_detection: bool,
        total_size: u64,
        conn_id: i32,
        is_bundle: bool,
    },
    CancelWrite {
        id: i32,
    },
    WriteBlock {
        id: i32,
        file_num: i32,
        data: Bytes,
        compressed: bool,
    },
    WriteDone {
        id: i32,
        file_num: i32,
    },
    WriteError {
        id: i32,
        file_num: i32,
        err: String,
    },
    WriteOffset {
        id: i32,
        file_num: i32,
        offset_blk: u32,
    },
    CheckDigest {
        id: i32,
        file_num: i32,
        file_size: u64,
        last_modified: u64,
        is_upload: bool,
        is_resume: bool,
    },
    SendConfirm(Vec<u8>),
    Rename {
        id: i32,
        path: String,
        new_name: String,
    },
}

#[cfg(target_os = "windows")]
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t")]
pub struct ClipboardNonFile {
    pub compress: bool,
    pub content: bytes::Bytes,
    pub content_len: usize,
    pub next_raw: bool,
    pub width: i32,
    pub height: i32,
    // message.proto: ClipboardFormat
    pub format: i32,
    pub special_name: String,
    #[serde(default)]
    pub relays: u32,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum DataKeyboard {
    Sequence(String),
    KeyDown(enigo::Key),
    KeyUp(enigo::Key),
    KeyClick(enigo::Key),
    GetKeyState(enigo::Key),
    SetLayout(String, String),
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum DataKeyboardResponse {
    GetKeyState(bool),
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum DataMouse {
    MoveTo(i32, i32),
    MoveRelative(i32, i32),
    Down(enigo::MouseButton),
    Up(enigo::MouseButton),
    Click(enigo::MouseButton),
    ScrollX(i32),
    ScrollY(i32),
    Refresh,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum DataControl {
    Resolution {
        minx: i32,
        maxx: i32,
        miny: i32,
        maxy: i32,
    },
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum DataPortableService {
    Ping,
    Pong,
    ConnCount(Option<usize>),
    Mouse((Vec<u8>, i32, String, u32, bool, bool)),
    Pointer((Vec<u8>, i32)),
    Key(Vec<u8>),
    RequestStart,
    WillClose,
    CmShowElevation(bool),
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum DataSessionAgent {
    Start(u32),
    Hello { sid: u32, displays: usize },
    Snapshot(usize),
    SnapshotPng { width: usize, height: usize, png: Vec<u8> },
    Mouse(Vec<u8>),
    Key(Vec<u8>),
    Failed(String),
    Bind {
        conn_id: i32,
        display: usize,
        #[serde(default)]
        technician_id: String,
        #[serde(default)]
        technician_name: String,
        #[serde(default)]
        record: bool,
    },
    FilesHello { sid: u32 },
    Files { conn_id: i32, peer_version: String },
    FilesReady,
    TerminalHello { sid: u32 },
    Terminal { conn_id: i32, service_id: String },
    TerminalReady,
    TunnelHello { sid: u32 },
    Dial { conn_id: i32, address: String },
    WindowHello { sid: u32 },
    WindowFor { conn_id: i32, hide: bool },
    WindowReady,
    WindowAccepted { uid: u32 },
    ToolsHello { sid: u32 },
    Tool { name: String, arguments: String },
    ToolAnswer { content: Option<String>, error: Option<String> },
    ToolStarted,
    TicketHello { sid: u32 },
    TicketCall { call: String },
    TicketAnswer { answer: Option<String>, error: Option<String> },
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum Data {
    UsbTake(String),
    UsbGiveBack(String),
    UsbDone(String),
    Login {
        id: i32,
        is_file_transfer: bool,
        is_view_camera: bool,
        is_terminal: bool,
        peer_id: String,
        name: String,
        authorized: bool,
        port_forward: String,
        keyboard: bool,
        clipboard: bool,
        audio: bool,
        file: bool,
        file_transfer_enabled: bool,
        restart: bool,
        recording: bool,
        block_input: bool,
        from_switch: bool,        
        is_invite: bool,
        password_to_connect_to_inviter: String,
        security_numbers: String,
        secured: bool,
        avatar_image: String,
        guest_timeout: u32,
        guest_auto_accept: bool,
        countdown_by_policy: bool,
        #[serde(default)]
        rights_locked: Vec<String>,
        #[serde(default)]
        technician: String,
    },
    ChatMessage {
        text: String,
    },
    FileOffer {
        path: String,
        name: String,
        size: u64,
    },
    FileOfferReceived,
    UsbDevices {
        id: i32,
        names: Vec<String>,
    },
    TechIdentity {
        id: i32,
        verified: bool,
        display_name: String,
        org_name: String,
        png: String,
    },
    SwitchPermission {
        name: String,
        enabled: bool,
    },
    SystemInfo(Option<String>),
    ClickTime(i64),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    MouseMoveTime(i64),
    Authorize,
    SessionIssue(String),
    Close,
    CloseWithReason(String),
    #[cfg(windows)]
    CloseForSessionChange,
    CloseIncoming {
        id: String,
    },
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
	ListSessions {
        id: String,
    },
    #[cfg(windows)]
    SAS,
    UserSid(Option<u32>),
    OnlineStatus(Option<(i64, bool)>),
    Config((String, Option<String>)),
    Options(Option<HashMap<String, String>>),
    NatType(Option<i32>),
    RawMessage(Vec<u8>),
    Socks(Option<config::Socks5Server>),
    FS(FS),
    Test,
    SyncConfig(Option<(Config, Config2)>),
    #[cfg(windows)]
    ClipboardFile(ClipboardFile),
    ClipboardFileEnabled(bool),
    #[cfg(target_os = "windows")]
    ClipboardNonFile(Option<(String, Vec<ClipboardNonFile>)>),
    PrivacyModeState((i32, PrivacyModeState, String)),
    TestRendezvousServer,
    SiteSwitch(Option<bool>),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Keyboard(DataKeyboard),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    KeyboardResponse(DataKeyboardResponse),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Mouse(DataMouse),
    Control(DataControl),
    Theme(String),
    Language(String),
    Empty,
    Disconnected,
    DataPortableService(DataPortableService),
    SessionAgent(DataSessionAgent),
    SwitchSidesRequest(String),
    ShowMyScreenRequest(String),
    ShowMyScreenMainMonitorRequest(String),
    SwitchSidesReturn(String),
    SwitchSidesAuth(String),
    SupportLogBundle(Option<String>),
    SwitchSidesBack,
    UrlLink(String),
    VoiceCallIncoming,
    StartVoiceCall,
    VoiceCallResponse(bool),
    CloseVoiceCall(String),
    LinkDashboardIncoming {
        account_name: String,
        existing_account_name: String,
    },
    LinkDashboardResponse(bool),
    LinkDashboardTimeout,
    DashboardRelinked,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    AllowDashboardLinkAttempt,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    DashboardLinkState(Option<crate::dashboard::LinkState>),
    #[cfg(windows)]
    SyncWinCpuUsage(Option<f64>),
    FileTransferLog((String, String)),
    #[cfg(any(windows, target_os = "macos"))]
    ControlledSessionCount(usize),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    TicketReplyCounter(u64),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    AiActivity(String),
    CmErr(String),
    CheckHwcodec,
    #[cfg(feature = "flutter")]
    VideoConnCount(Option<usize>),
    // Although the key is not neccessary, it is used to avoid hardcoding the key.
    WaylandScreencastRestoreToken((String, String)),
    HwCodecConfig(Option<String>),
    RemoveTrustedDevices(Vec<Bytes>),
    ClearTrustedDevices,
    IncomingInvite {
        from_id: String,
        from_name: String,
        password_to_connect: String,
        original_connection_id: i32,
    },
    InviteResponse {
        id: i32,
        accepted: bool,
    },
    Invite(String, String, String),
    RespondToClientInvite {
        original_connection_id: i32,
        accepted: bool,
        reason: Option<String>,
    },
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Whiteboard((String, crate::whiteboard::CustomEvent)),
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "freebsd"))]
    PrinterData(Vec<u8>),
    #[cfg(target_os = "linux")]
    Reboot { done: bool, error: Option<String> },
    #[cfg(target_os = "linux")]
    PrivacyBacklight {
        blank: bool,
        block_input: bool,
        #[serde(default)]
        input_only: bool,
    },
    #[cfg(target_os = "linux")]
    RestartService { name: String, output: Option<String>, error: Option<String> },
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    InstallUpdate { request: String, output: Option<String>, error: Option<String> },
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmHello { wake: bool },
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmStart { display: i32, need_cpu: bool },
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmDisplayList(Vec<DrmDisplayInfo>),
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmDisplaysChanged(Vec<DrmDisplayInfo>),
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmFrame {
        width: u32,
        height: u32,
        #[serde(default)]
        placement: Option<ipc_drm::DrmPlacement>,
    },
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmFrameDmabuf(DmabufDesc),
    #[cfg(all(target_os = "linux", feature = "drm"))]
    DrmCursor {
        id: u64,
        width: u32,
        height: u32,
        hotx: i32,
        hoty: i32,
    },
    #[cfg(windows)]
    DashboardRelinkInvite(String),
    #[cfg(windows)]
    TamperAttempt(String),
    #[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
    KvmLinkToken(String),
    #[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
    KvmLinkOwned(Option<bool>),
    #[cfg(windows)]
    WindowsShuttingDown,
}

// ── IPC transport layer ── (not available on iOS) ──────────────────────
#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn start(postfix: &str) -> ResultType<()> {
    #[cfg(windows)]
    let secure = if postfix.is_empty() {
        Some(new_secure_main_listener().await?)
    } else {
        None
    };
    let incoming = new_listener(postfix).await?;
    #[cfg(windows)]
    if let Some(secure) = secure {
        tokio::spawn(start_with_listener("", secure));
    }
    #[cfg(target_os = "macos")]
    if postfix.is_empty() && is_server() && !crate::platform::is_root() {
        serve_keeping_ipc_path(postfix, incoming).await;
        return Ok(());
    }
    start_with_listener(postfix, incoming).await;
    Ok(())
}

#[cfg(target_os = "macos")]
const IPC_PATH_CHECK_SECS: f32 = 5.;

#[cfg(target_os = "macos")]
const FOREIGN_IPC_PATH_RECHECK: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(target_os = "macos")]
async fn serve_keeping_ipc_path(postfix: &str, mut incoming: Incoming) {
    let path = Config::ipc_path(postfix);
    let mut foreign: Option<((u64, u64), std::time::Instant)> = None;
    loop {
        let own = socket_file_id(&path);
        let serving = start_with_listener(postfix, incoming);
        tokio::pin!(serving);
        incoming = loop {
            tokio::select! {
                _ = &mut serving => return,
                _ = hbb_common::sleep(IPC_PATH_CHECK_SECS) => {}
            }
            let current = socket_file_id(&path);
            if current.is_some() && current == own {
                continue;
            }
            if let (Some(id), Some((seen, at))) = (current, foreign) {
                if id == seen && at.elapsed() < FOREIGN_IPC_PATH_RECHECK {
                    continue;
                }
            }
            match rebind_dead_ipc_path(postfix).await {
                Some(fresh) => {
                    log::warn!(
                        "ipc{} path {} no longer led to this server, listening on it again",
                        postfix,
                        path
                    );
                    break fresh;
                }
                None => foreign = current.map(|id| (id, std::time::Instant::now())),
            }
        };
        foreign = None;
    }
}

#[cfg(target_os = "macos")]
fn socket_file_id(path: &str) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(target_os = "macos")]
async fn rebind_dead_ipc_path(postfix: &str) -> Option<Incoming> {
    let _path_lock = lock_ipc_path(postfix).await;
    let path = Config::ipc_path(postfix);
    if matches!(timeout(1000, Endpoint::connect(&path)).await, Ok(Ok(_))) {
        return None;
    }
    std::fs::remove_file(&path).ok();
    let incoming = bind_ipc_path(postfix).ok()?;
    write_pid(postfix);
    Some(incoming)
}

#[cfg(windows)]
pub(crate) async fn new_secure_main_listener() -> ResultType<Incoming> {
    let path = ipc_windows::secure_main_path(&Config::ipc_path(""));
    let mut endpoint = Endpoint::new(path.clone());
    endpoint.set_security_attributes(ipc_windows::secure_main_security_attributes()?);
    let incoming = endpoint.incoming()?;
    log::info!("Started secure main ipc server at path: {}", path);
    Ok(incoming)
}

#[cfg(not(target_os = "ios"))]
pub(crate) async fn start_with_listener(postfix: &str, mut incoming: Incoming) {
    #[cfg(any(target_os = "linux", all(windows, any(target_arch = "x86_64", target_arch = "x86"))))]
    if postfix == crate::usb_share::SERVICE_IPC {
        crate::usb_share::serve::give_back_left_over();
    }
    loop {
        if let Some(result) = incoming.next().await {
            match result {
                Ok(stream) => {
                    let mut stream = Connection::new(stream);
                    #[cfg(any(
                        target_os = "windows",
                        target_os = "linux",
                        target_os = "macos"
                    ))]
                    if ipc_auth::peer_is_another_executable(
                        stream.peer_pid(),
                        stream.peer_uid(),
                        postfix,
                    ) {
                        continue;
                    }
                    #[cfg(windows)]
                    let standing = stream.peer_standing();
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    let trusted = stream.peer_is_trusted();
                    #[cfg(not(any(
                        target_os = "windows",
                        target_os = "linux",
                        target_os = "macos"
                    )))]
                    let trusted = true;
                    #[cfg(any(target_os = "linux", all(windows, any(target_arch = "x86_64", target_arch = "x86"))))]
                    let peer_uid = stream.peer_uid();
                    let postfix = postfix.to_owned();
                    tokio::spawn(async move {
                        #[cfg(target_os = "linux")]
                        let mut owns_backlight_blank = false;
                        #[cfg(any(target_os = "linux", all(windows, any(target_arch = "x86_64", target_arch = "x86"))))]
                        let mut usb_taken: Vec<String> = Vec::new();
                        loop {
                            match stream.next().await {
                                Err(err) => {
                                    log::trace!("ipc '{}' connection closed: {}", postfix, err);
                                    #[cfg(any(target_os = "linux", all(windows, any(target_arch = "x86_64", target_arch = "x86"))))]
                                    crate::usb_share::serve::give_back_taken(std::mem::take(&mut usb_taken));
                                    #[cfg(target_os = "linux")]
                                    if owns_backlight_blank
                                        && crate::privacy_mode::linux_backlight::is_active()
                                    {
                                        log::info!(
                                            "privacy: restoring the backlight because the ipc '{}' peer that requested the blank went away",
                                            postfix
                                        );
                                        crate::privacy_mode::linux_backlight::restore();
                                    }
                                    break;
                                }
                                Ok(Some(data)) => {
                                    #[cfg(target_os = "linux")]
                                    let is_blank_request = matches!(
                                        &data,
                                        Data::PrivacyBacklight { blank: true, .. }
                                    );
                                    #[cfg(windows)]
                                    let trusted = !admin_only_withholds(&data, &standing)
                                        && (standing.trusted_now()
                                            || (standing.shares_session
                                                && matches!(data, Data::ControlledSessionCount(_))));
                                    #[cfg(any(target_os = "linux", all(windows, any(target_arch = "x86_64", target_arch = "x86"))))]
                                    if let Some(reply) = crate::usb_share::serve::answer(&data, trusted, peer_uid, &postfix, &mut usb_taken).await {
                                        allow_err!(stream.send(&reply).await);
                                        continue;
                                    }
                                    #[cfg(windows)]
                                    if trusted
                                        && matches!(data, Data::SyncConfig(None))
                                        && admin_only_applies(&standing)
                                    {
                                        allow_err!(stream.send(&config_without_secrets()).await);
                                        continue;
                                    }
                                    #[cfg(target_os = "linux")]
                                    if !trusted && needs_trust_on_linux(&postfix, &data) {
                                        refuse(data, &mut stream).await;
                                        continue;
                                    }
                                    handle(data, &mut stream, trusted).await;
                                    #[cfg(target_os = "linux")]
                                    if is_blank_request {
                                        owns_backlight_blank =
                                            crate::privacy_mode::linux_backlight::is_active();
                                    }
                                }
                                _ => {}
                            }
                        }
                    });
                }
                Err(err) => {
                    log::error!("Couldn't get client: {:?}", err);
                }
            }
        }
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn new_listener(postfix: &str) -> ResultType<Incoming> {
    #[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
    let _path_lock = lock_ipc_path(postfix).await;
    #[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
    free_ipc_path(postfix).await;
    let incoming = bind_ipc_path(postfix)?;
    #[cfg(target_os = "android")]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            &Config::ipc_path(postfix),
            std::fs::Permissions::from_mode(0o0777),
        )
        .ok();
    }
    #[cfg(not(windows))]
    write_pid(postfix);
    Ok(incoming)
}

#[cfg(not(target_os = "ios"))]
fn bind_ipc_path(postfix: &str) -> ResultType<Incoming> {
    let path = Config::ipc_path(postfix);
    #[cfg(not(any(windows, target_os = "android")))]
    let bound = hbb_common::ipc_dir::bind_socket(&path, 0o777, |staged| {
        Endpoint::new(staged.to_owned()).incoming()
    });
    #[cfg(any(windows, target_os = "android"))]
    let bound = {
        use parity_tokio_ipc::SecurityAttributes;
        let mut endpoint = Endpoint::new(path.clone());
        #[cfg(windows)]
        let attributes = if ipc_windows::has_private_listener(postfix) {
            ipc_windows::listener_security_attributes()
        } else {
            SecurityAttributes::allow_everyone_create()
        };
        #[cfg(not(windows))]
        let attributes = SecurityAttributes::allow_everyone_create();
        match attributes {
            Ok(attr) => endpoint.set_security_attributes(attr),
            Err(err) => {
                log::error!("Failed to set ipc{} security: {}", postfix, err);
                #[cfg(windows)]
                if ipc_windows::has_private_listener(postfix) {
                    return Err(err.into());
                }
            }
        };
        endpoint.incoming()
    };
    match bound {
        Ok(incoming) => {
            log::info!("Started ipc{} server at path: {}", postfix, &path);
            Ok(incoming)
        }
        Err(err) => {
            log::error!(
                "Failed to start ipc{} server at path {}: {}",
                postfix,
                path,
                err
            );
            Err(err.into())
        }
    }
}

#[cfg(not(target_os = "ios"))]
pub struct CheckIfRestart(String, Option<Vec<String>>, String, String);

#[cfg(not(target_os = "ios"))]
impl CheckIfRestart {
    pub async fn new() -> Self {
        Self(
            Config::get_option("stop-service"),
            Config::get_rendezvous_servers().await,
            Config::get_option("audio-input"),
            Config::get_option("voice-call-input"),
        )
    }

    pub async fn check(&self) {
        if self.0 != Config::get_option("stop-service")
            || self.1 != Config::get_rendezvous_servers().await
        {
            RendezvousMediator::restart();
        }
        if self.2 != Config::get_option("audio-input") {
            crate::audio_service::restart();
        }
        if self.3 != Config::get_option("voice-call-input") {
            crate::audio_service::set_voice_call_input_device(
                Some(Config::get_option("voice-call-input")),
                true,
            )
        }
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn notify_dashboard_relinked() -> ResultType<()> {
    let mut conn = connect(1000, "").await?;
    conn.send(&Data::DashboardRelinked).await?;
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
pub async fn dashboard_link_state() -> ResultType<crate::dashboard::LinkState> {
    let mut conn = connect(1000, "").await?;
    conn.send(&Data::DashboardLinkState(None)).await?;
    match conn.next_timeout(1000).await? {
        Some(Data::DashboardLinkState(Some(state))) => Ok(state),
        _ => bail!("The service did not answer"),
    }
}

#[cfg(windows)]
pub async fn notify_dashboard_relink_invite(invite_code: &str) -> ResultType<()> {
    let mut conn = connect(1000, "").await?;
    conn.send(&Data::DashboardRelinkInvite(invite_code.to_owned()))
        .await?;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
const PUBLIC_CONFIG: [&str; 7] = [
    "id",
    "salt",
    "rendezvous_server",
    "rendezvous_servers",
    "hide_cm",
    "voice-call-input",
    "custom-api-url",
];

#[cfg(not(target_os = "ios"))]
pub(crate) const SECRET_OPTIONS: [&str; 11] = [
    "dashboard-device-key",
    "dashboard-log-token",
    "dashboard_user_id",
    "avatar-mint-secret",
    "2fa",
    "bot",
    "tamper-code-hash",
    "tamper-code-salt",
    "pending_quick_connect_token",
    "invite_code",
    "last_enrolled_invite_code",
];

#[cfg(windows)]
#[derive(Clone, Copy)]
struct PeerStanding {
    elevated: bool,
    shares_session: bool,
}

#[cfg(windows)]
impl PeerStanding {
    fn trusted_now(&self) -> bool {
        self.elevated
            || (self.shares_session
                && !(crate::platform::is_root()
                    && crate::platform::windows::multi_session_enabled()))
    }
}

#[cfg(windows)]
const SECRETS_KEPT_FROM_STANDARD_USERS: [&str; 5] = [
    "permanent-password",
    "guest-password",
    "password-file-transfer",
    "unlock-pin",
    "trusted-devices",
];

#[cfg(windows)]
fn admin_only_guards(data: &Data) -> bool {
    match data {
        Data::Config((name, Some(_))) => name != "temporary-password",
        Data::Config((name, None)) => SECRETS_KEPT_FROM_STANDARD_USERS.contains(&name.as_str()),
        Data::Options(Some(_))
        | Data::SyncConfig(Some(_))
        | Data::Socks(Some(_))
        | Data::SiteSwitch(Some(_))
        | Data::RemoveTrustedDevices(_)
        | Data::ClearTrustedDevices => true,
        _ => false,
    }
}

#[cfg(windows)]
fn admin_only_applies(standing: &PeerStanding) -> bool {
    !standing.elevated
        && crate::platform::is_root()
        && (crate::platform::windows::settings_admin_only_enabled()
            || Config::get_option(crate::dashboard::POLICY_SETTINGS_ADMIN_ONLY) == "Y")
}

#[cfg(windows)]
fn admin_only_withholds(data: &Data, standing: &PeerStanding) -> bool {
    admin_only_guards(data) && admin_only_applies(standing)
}

#[cfg(windows)]
fn config_without_secrets() -> Data {
    Data::SyncConfig(Some(
        (Config::get().without_passwords(), Config2::get().without_unlock_pin()).into(),
    ))
}

#[cfg(not(target_os = "ios"))]
pub(crate) const OPTIONS_WITHOUT_SECRETS: &str = "options-without-secrets";

#[cfg(not(target_os = "ios"))]
fn open_to_any_peer(data: &Data) -> bool {
    match data {
        Data::Config((name, None)) => PUBLIC_CONFIG.contains(&name.as_str()),
        Data::Options(None)
        | Data::SiteSwitch(None)
        | Data::Socks(None)
        | Data::OnlineStatus(_)
        | Data::NatType(_)
        | Data::SystemInfo(_)
        | Data::ClickTime(_)
        | Data::Close => true,
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::MouseMoveTime(_) => true,
        #[cfg(windows)]
        Data::SyncWinCpuUsage(None) => true,
        #[cfg(feature = "nativecodec")]
        Data::HwCodecConfig(None) => true,
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn needs_trust_on_linux(postfix: &str, data: &Data) -> bool {
    match data {
        Data::Socks(None) => true,
        Data::Close => postfix == crate::POSTFIX_SERVICE,
        _ => false,
    }
}

#[cfg(not(target_os = "ios"))]
fn first_refusal(kind: &str, pid: Option<u32>) -> bool {
    static LOGGED: std::sync::Mutex<Vec<(String, Option<u32>)>> =
        std::sync::Mutex::new(Vec::new());
    let who = (kind.to_owned(), pid);
    let mut logged = LOGGED.lock().unwrap();
    if logged.contains(&who) {
        return false;
    }
    if logged.len() >= 256 {
        logged.clear();
    }
    logged.push(who);
    true
}

#[cfg(not(target_os = "ios"))]
async fn refuse(data: Data, stream: &mut Connection) {
    if let Data::Config((name, None)) = data {
        allow_err!(stream.send(&Data::Config((name, None))).await);
        return;
    }
    let request = zeroize::Zeroizing::new(format!("{:?}", data));
    let kind = request.split(|c: char| !c.is_alphanumeric()).next().unwrap_or_default();
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    let pid = stream.peer_pid();
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let pid = None;
    if first_refusal(kind, pid) {
        log::warn!("IPC: refused {} from a process that may not change this device", kind);
    }
    match data {
        Data::Options(Some(_)) => allow_err!(stream.send(&Data::Options(None)).await),
        Data::SiteSwitch(_) => allow_err!(stream.send(&Data::SiteSwitch(None)).await),
        Data::SyncConfig(_) => allow_err!(stream.send(&Data::SyncConfig(None)).await),
        _ => {}
    }
}

#[cfg(not(target_os = "ios"))]
async fn handle(data: Data, stream: &mut Connection, trusted: bool) {
    if !trusted && !open_to_any_peer(&data) {
        refuse(data, stream).await;
        return;
    }
    #[cfg(windows)]
    let data = match data {
        Data::CloseForSessionChange => {
            log::info!("The Windows session changed, telling the dashboard before closing");
            crate::dashboard::announce_restart(crate::dashboard::WINDOWS_SESSION_CHANGED).await;
            Data::Close
        }
        data => data,
    };
    match data {
        #[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
        Data::KvmLinkToken(target) => {
            let token = if crate::is_server() { crate::kvm::link::token_for(&target, stream.peer_pid()) } else { String::new() };
            allow_err!(stream.send(&Data::KvmLinkToken(token)).await);
        }
        #[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
        Data::KvmLinkOwned(_) => {
            allow_err!(stream.send(&Data::KvmLinkOwned(crate::kvm::link::owns(stream.peer_pid()))).await);
        }
        Data::DashboardRelinked => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                log::info!("IPC: DashboardRelinked received, starting dashboard");
                std::thread::spawn(|| crate::dashboard::start());
            }
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::AllowDashboardLinkAttempt => crate::dashboard::allow_link_attempt_now(),
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::DashboardLinkState(None) => {
            allow_err!(stream.send(&Data::DashboardLinkState(Some(crate::dashboard::link_state()))).await);
        }
        #[cfg(windows)]
        Data::DashboardRelinkInvite(code) => {
            let code = code.trim().to_owned();
            if crate::is_server() && !code.is_empty() && !crate::dashboard::is_linked() {
                let path = Config::shared_path("InviteCode.toml");
                if !path.exists() {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = std::fs::write(&path, &code) {
                        log::warn!("IPC: DashboardRelinkInvite write failed: {}", e);
                    }
                }
            } else if crate::dashboard::is_linked() {
                log::info!("IPC: DashboardRelinkInvite ignored, service already linked");
            }
            std::thread::spawn(|| crate::dashboard::start());
        }
        #[cfg(windows)]
        Data::TamperAttempt(reason) => {
            if crate::is_server() {
                crate::dashboard::queue_tamper_attempt(&reason);
            }
        }
        #[cfg(windows)]
        Data::WindowsShuttingDown => {
            if crate::is_server() && stream.peer_is_elevated() {
                allow_err!(tokio::task::spawn_blocking(|| crate::power::going_down("shutdown")).await);
                allow_err!(stream.send(&Data::WindowsShuttingDown).await);
            }
        }
        Data::SystemInfo(_) => {
            let info = format!(
                "log_path: {}, config: {}, username: {}",
                Config::log_path().to_str().unwrap_or(""),
                Config::file().to_str().unwrap_or(""),
                crate::username(),
            );
            allow_err!(stream.send(&Data::SystemInfo(Some(info))).await);
        }
        Data::ClickTime(_) => {
            let t = crate::server::CLICK_TIME.load(Ordering::SeqCst);
            allow_err!(stream.send(&Data::ClickTime(t)).await);
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::MouseMoveTime(_) => {
            let t = crate::server::MOUSE_MOVE_TIME.load(Ordering::SeqCst);
            allow_err!(stream.send(&Data::MouseMoveTime(t)).await);
        }
        Data::Close => {
            log::info!("Receive close message");
            if EXIT_RECV_CLOSE.load(Ordering::SeqCst) {
                #[cfg(not(target_os = "android"))]
                crate::server::input_service::fix_key_down_timeout_at_exit();
                if is_server() {
                    let _ = privacy_mode::turn_off_privacy(0, Some(PrivacyModeState::OffByPeer));
                }
                #[cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
                if crate::is_main() {
                    // below part is for main windows can be reopen during rustdesk installation and installing service from UI
                    // this make new ipc server (domain socket) can be created.
                    std::fs::remove_file(&Config::ipc_path("")).ok();
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    {
                        hbb_common::sleep((crate::platform::SERVICE_INTERVAL * 2) as f32 / 1000.0)
                            .await;
                        crate::run_me::<&str>(vec![]).ok();
                    }
                    #[cfg(target_os = "macos")]
                    {
                        // our launchagent interval is 1 second
                        hbb_common::sleep(1.5).await;
                        std::process::Command::new("open")
                            .arg("-n")
                            .arg(&format!("/Applications/{}.app", crate::get_app_name()))
                            .spawn()
                            .ok();
                    }
                    // leave above open a little time
                    hbb_common::sleep(0.3).await;
                    // in case below exit failed
                    crate::platform::quit_gui();
                }
                std::process::exit(-1); // to make sure --server luauchagent process can restart because SuccessfulExit used
            }
        }
        Data::OnlineStatus(_) => {
            let x = config::get_online_state();
            let confirmed = Config::get_key_confirmed();
            allow_err!(stream.send(&Data::OnlineStatus(Some((x, confirmed)))).await);
        }
        Data::Socks(s) => match s {
            None => {
                allow_err!(stream.send(&Data::Socks(Config::get_socks())).await);
            }
            Some(data) => {
                if data.proxy.is_empty() {
                    Config::set_socks(None);
                } else {
                    Config::set_socks(Some(data));
                }
                RendezvousMediator::restart();
                log::info!("socks updated");
            }
        },
        #[cfg(feature = "flutter")]
        Data::VideoConnCount(None) => {
            let n = crate::server::AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .filter(|x| x.1 == crate::server::AuthConnType::Remote)
                .count();
            allow_err!(stream.send(&Data::VideoConnCount(Some(n))).await);
        }
        Data::Config((name, value)) => match value {
            None => {
                let value;
                if name == "id" {
                    value = Some(Config::get_id());
                } else if name == "temporary-password" {
					value = Some(password::temporary_password());
                } else if name == "permanent-password" {
                    #[cfg(target_os = "linux")]
                    let withheld = Config::permanent_password_is_pinned() && stream.peer_uid() != Some(0);
                    #[cfg(not(target_os = "linux"))]
                    let withheld = false;
                    value = (!withheld).then(Config::get_permanent_password);
                } else if name == "guest-password" {
                    value = Some(Config::get_guest_password());
                } else if name == "salt" {
                    value = Some(Config::get_salt());
                } else if name == "password-file-transfer" {
                    value = Some(String::new());
                } else if name == "rendezvous_server" {
                    value = Config::get_rendezvous_server().await;
                } else if name == "rendezvous_servers" {
                    value = Config::get_rendezvous_servers()
                        .await
                        .and_then(|v| Some(v.join(",")));
                } else if name == "hide_cm" {
                    value = None;
                } else if name == "voice-call-input" {
                    value = crate::audio_service::get_voice_call_input_device();
                } else if name == "custom-api-url" {
                    value = Some(get_option_async(&name).await)
                } else if name == "unlock-pin" {
                    value = Some(Config::get_unlock_pin());
                } else if name == "trusted-devices" {
                    value = Some(Config::get_trusted_devices_json());
                } else if name == crate::session_history::IPC_NAME {
                    value = Some(crate::session_history::read_json(31));
                } else {
                    value = None;
                }
                allow_err!(stream.send(&Data::Config((name, value))).await);
            }
            Some(value) => {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                crate::device_link::refresh_settings();
                if name == crate::settings_file::IPC_NAME {
                    #[cfg(windows)]
                    if !stream.peer_is_elevated() {
                        let refused = crate::settings_file::Report {
                            applied: vec![],
                            skipped: vec![(String::new(), "Run this as administrator.".to_owned())],
                        };
                        allow_err!(stream.send(&Data::Config((name, Some(crate::settings_file::report_to_json(&refused))))).await);
                        return;
                    }
                    let chk = CheckIfRestart::new().await;
                    let report = crate::settings_file::apply_in_service(&value);
                    chk.check().await;
                    allow_err!(stream.send(&Data::Config((name, Some(crate::settings_file::report_to_json(&report))))).await);
                    return;
                }
                if name == "id" {
                    Config::set_key_confirmed(false);
                    Config::set_id(&value);
                } else if name == "temporary-password" {
					password::update_temporary_password();
                } else if name == "permanent-password" {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if stream.peer_uid() == Some(0) {
                        Config::set_stored_permanent_password(&value);
                    }
                    Config::set_permanent_password(&value);
                } else if name == "guest-password" {
                    Config::set_guest_password(&value);
                } else if name == "salt" {
                    Config::set_salt(&value);
                } else if name == "voice-call-input" {
                    crate::audio_service::set_voice_call_input_device(Some(value), true);
                } else if name == "unlock-pin" {
                    Config::set_unlock_pin(&value);
                } else if name == "custom-api-url" {
                    set_option_async(&name, &value).await;
                    api::erase_api().await;
                    RendezvousMediator::restart()
                } else {
                    return;
                }
                log::info!("{} updated", name);
            }
        },
        Data::Options(value) => match value {
            None => {
                let mut v: HashMap<String, String> = Config::get_options();
                if !trusted {
                    v.retain(|key, _| !SECRET_OPTIONS.contains(&key.as_str()));
                    v.insert(OPTIONS_WITHOUT_SECRETS.to_owned(), "Y".to_owned());
                }
                allow_err!(stream.send(&Data::Options(Some(v))).await);
            }
            Some(value) if value.contains_key(OPTIONS_WITHOUT_SECRETS) => {
                log::warn!("IPC: refused an options map that was read without its secrets");
                allow_err!(stream.send(&Data::Options(None)).await);
            }
            Some(value) => {
                let chk = CheckIfRestart::new().await;
                if let Some(v) = value.get("privacy-mode-impl-key") {
                    crate::privacy_mode::switch(v);
                }
                let pre_opts = Config::get_options();
                #[cfg(windows)]
                let value = {
                    let mut value = value;
                    crate::dashboard::keep_service_owned_options(&mut value, &pre_opts);
                    value
                };
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                let value = {
                    let mut value = value;
                    crate::dashboard::keep_server_key(&mut value, &pre_opts);
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    crate::device_link::keep_root_values(&mut value, &Config2::get().options);
                    value
                };
                let clears_dashboard_link = pre_opts
                    .get("dashboard_user_id")
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
                    && value
                        .get("dashboard_user_id")
                        .map(|v| v.is_empty())
                        .unwrap_or(true);
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let clears_dashboard_link = clears_dashboard_link && !crate::device_link::manages_link();
                Config::set_options(value);
                if clears_dashboard_link {
                    crate::dashboard::remove_enrollment_artifacts();
                }
                chk.check().await;
                allow_err!(stream.send(&Data::Options(None)).await);
            }
        },
        Data::NatType(_) => {
            let t = Config::get_nat_type();
            allow_err!(stream.send(&Data::NatType(Some(t))).await);
        }
        #[cfg(target_os = "linux")]
        Data::Reboot { done: false, .. } => {
            let error = if !reboot_request_allowed(stream.peer_uid()) {
                Some("Not allowed".to_owned())
            } else {
                match tokio::task::spawn_blocking(crate::platform::reboot_now).await {
                    Ok(Ok(())) => None,
                    Ok(Err(err)) => Some(match err.to_string() {
                        text if text.is_empty() => "Reboot failed".to_owned(),
                        text => text,
                    }),
                    Err(_) => Some("Reboot request failed".to_owned()),
                }
            };
            allow_err!(stream.send(&Data::Reboot { done: true, error }).await);
        }
        #[cfg(target_os = "linux")]
        Data::PrivacyBacklight {
            blank,
            block_input,
            input_only,
        } => {
            let ok = if blank {
                match crate::privacy_mode::linux_backlight::blank(block_input, !input_only) {
                    Ok(()) => true,
                    Err(err) => {
                        log::warn!("privacy backlight request failed: {}", err);
                        crate::privacy_mode::linux_backlight::restore();
                        false
                    }
                }
            } else {
                crate::privacy_mode::linux_backlight::restore();
                false
            };
            allow_err!(
                stream
                    .send(&Data::PrivacyBacklight {
                        blank: ok,
                        block_input,
                        input_only,
                    })
                    .await
            );
        }
        #[cfg(target_os = "linux")]
        Data::RestartService { name, .. } => {
            let peer_uid = stream.peer_uid();
            let (output, error) = if !reboot_request_allowed(peer_uid) {
                log::warn!("IPC: refused a restart of the unit {} for uid {:?}", name, peer_uid);
                (None, Some("Not allowed".to_string()))
            } else {
                log::info!("IPC: restarting the unit {} for uid {:?}", name, peer_uid);
                let unit = name.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::mcp_server::restart_service_as_root(&unit)
                })
                .await
                {
                    Ok(Ok(output)) => (Some(output), None),
                    Ok(Err(error)) => (None, Some(error)),
                    Err(_) => (None, Some("Service request failed".to_string())),
                }
            };
            allow_err!(stream.send(&Data::RestartService { name, output, error }).await);
        }
        #[cfg(target_os = "linux")]
        Data::InstallUpdate { request, .. } => {
            let (output, error) = if !reboot_request_allowed(stream.peer_uid()) {
                (None, Some("Not allowed".to_string()))
            } else {
                let parsed = serde_json::from_str::<serde_json::Value>(&request).unwrap_or_default();
                match tokio::task::spawn_blocking(move || crate::custom_update::linux::install_as_root(&parsed)).await {
                    Ok(Ok(output)) => (Some(output), None),
                    Ok(Err(error)) => (None, Some(error)),
                    Err(_) => (None, Some("Update request failed".to_string())),
                }
            };
            allow_err!(stream.send(&Data::InstallUpdate { request: String::new(), output, error }).await);
        }
        #[cfg(windows)]
        Data::SyncConfig(Some(_)) => {
            log::warn!("IPC: refused a full config replace");
            allow_err!(stream.send(&Data::SyncConfig(None)).await);
        }
        #[cfg(not(windows))]
        Data::SyncConfig(Some((config, config2))) => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let (config, config2) = {
                let mut config2 = config2;
                let current = Config2::get().options;
                crate::device_link::keep_root_values(&mut config2.options, &current);
                if crate::device_link::is_login_screen_account(stream.peer_uid()) {
                    crate::device_link::keep_root_settings(&mut config2.options, &current);
                    (config.with_permanent_password(&Config::stored_permanent_password()), config2)
                } else {
                    (config, config2)
                }
            };
            let _chk = CheckIfRestart::new();
            let unattended_before = Config::get_option("unattended-access");
            Config::set(config);
            Config2::set(config2);
            Config::resave_if_unattended_changed(&unattended_before);
            allow_err!(stream.send(&Data::SyncConfig(None)).await);
        }
        Data::SyncConfig(None) => {
            #[allow(unused_mut)]
            let mut config2 = Config2::get();
            #[allow(unused_mut)]
            let mut config = Config::get();
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                crate::device_link::overlay(&mut config2.options);
                if crate::device_link::is_login_screen_account(stream.peer_uid()) {
                    config = crate::device_link::with_admin_settings(config, &mut config2.options);
                }
            }
            allow_err!(
                stream
                    .send(&Data::SyncConfig(Some((config, config2).into())))
                    .await
            );
        }
        #[cfg(windows)]
        Data::SyncWinCpuUsage(None) => {
            allow_err!(
                stream
                    .send(&Data::SyncWinCpuUsage(
                        hbb_common::platform::windows::cpu_uage_one_minute()
                    ))
                    .await
            );
        }
        Data::TestRendezvousServer => {
            crate::test_rendezvous_server();
        }
        Data::SiteSwitch(change) => {
            if let Some(off) = change {
                crate::site_switch::apply(off);
            }
            allow_err!(
                stream
                    .send(&Data::SiteSwitch(Some(crate::site_switch::is_off())))
                    .await
            );
        }
        Data::SwitchSidesRequest(id) => {
            let uuid = uuid::Uuid::new_v4();
            crate::server::insert_switch_sides_uuid(id, uuid.clone(), crate::server::SwitchKind::Control);
            allow_err!(
                stream
                    .send(&Data::SwitchSidesRequest(uuid.to_string()))
                    .await
            );
        }
        Data::ShowMyScreenRequest(id) => {
            let uuid = uuid::Uuid::new_v4();
            crate::server::insert_switch_sides_uuid(id, uuid.clone(), crate::server::SwitchKind::ViewOnly { main_monitor_only: false });
            allow_err!(
                stream
                    .send(&Data::ShowMyScreenRequest(uuid.to_string()))
                    .await
            );
        }
        Data::ShowMyScreenMainMonitorRequest(id) => {
            let uuid = uuid::Uuid::new_v4();
            crate::server::insert_switch_sides_uuid(id, uuid.clone(), crate::server::SwitchKind::ViewOnly { main_monitor_only: true });
            allow_err!(
                stream
                    .send(&Data::ShowMyScreenRequest(uuid.to_string()))
                    .await
            );
        }
        Data::SwitchSidesReturn(id) => {
            let uuid = crate::server::issue_switch_return_uuid(&id)
                .map(|uuid| uuid.to_string())
                .unwrap_or_default();
            allow_err!(stream.send(&Data::SwitchSidesReturn(uuid)).await);
        }
        #[cfg(windows)]
        Data::SupportLogBundle(None) if crate::is_server() => {
            let bundle = hbb_common::tokio::task::spawn_blocking(crate::support_logs::service_bundle_for_ipc)
                .await
                .ok()
                .flatten();
            allow_err!(stream.send(&Data::SupportLogBundle(bundle)).await);
        }
        Data::SwitchSidesAuth(peer_id) => {
            let granted = crate::server::outgoing_switch_allowed(&peer_id);
            allow_err!(
                stream
                    .send(&Data::SwitchSidesAuth(if granted {
                        "1".to_owned()
                    } else {
                        String::new()
                    }))
                    .await
            );
        }
        #[cfg(any(windows, target_os = "macos"))]
        Data::ControlledSessionCount(_) => {
            allow_err!(
                stream
                    .send(&Data::ControlledSessionCount(
                        crate::Connection::alive_conns().len()
                    ))
                    .await
            );
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::TicketReplyCounter(_) => {
            allow_err!(
                stream
                    .send(&Data::TicketReplyCounter(
                        crate::dashboard::get_ticket_reply_counter()
                    ))
                    .await
            );
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::AiActivity(_) => {
            allow_err!(
                stream
                    .send(&Data::AiActivity(crate::dashboard::get_ai_activity()))
                    .await
            );
        }
        #[cfg(feature = "nativecodec")]
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::CheckHwcodec => {
            scrap::hwcodec::start_check_process();
        }
        #[cfg(feature = "nativecodec")]
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        Data::HwCodecConfig(c) => {
            match c {
                None => {
                    let v = match scrap::hwcodec::HwCodecConfig::get_set_value() {
                        Some(v) => Some(serde_json::to_string(&v).unwrap_or_default()),
                        None => None,
                    };
                    allow_err!(stream.send(&Data::HwCodecConfig(v)).await);
                }
                Some(v) => {
                    // --server and portable
                    scrap::hwcodec::HwCodecConfig::set(v);
                }
            }
        }
        Data::WaylandScreencastRestoreToken((key, value)) => {
            let v = if value == "get" {
                let opt = get_local_option(key.clone());
                #[cfg(not(target_os = "linux"))]
                {
                    Some(opt)
                }
                #[cfg(target_os = "linux")]
                {
                    let v = if opt.is_empty() {
                        if scrap::wayland::pipewire::is_rdp_session_hold() {
                            "fake token".to_string()
                        } else {
                            "".to_owned()
                        }
                    } else {
                        opt
                    };
                    Some(v)
                }
            } else if value == "clear" {
                set_local_option(key.clone(), "".to_owned());
                #[cfg(target_os = "linux")]
                allow_err!(
                    hbb_common::tokio::task::spawn_blocking(
                        scrap::wayland::pipewire::close_session
                    )
                    .await
                );
                Some("".to_owned())
            } else {
                None
            };
            if let Some(v) = v {
                allow_err!(
                    stream
                        .send(&Data::WaylandScreencastRestoreToken((key, v)))
                        .await
                );
            }
        }
        Data::RemoveTrustedDevices(v) => {
            Config::remove_trusted_devices(&v);
        }
        Data::ClearTrustedDevices => {
            Config::clear_trusted_devices();
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
		Data::Invite(remote_id, self_id, password) => {
            tokio::spawn(async move {
                if let Err(err) =
                    crate::ui_interface::process_invite_request(remote_id, self_id, password).await
                {
                    log::error!("Failed to process invite request: {}", err);
                }
            });
        }
        _ => {}
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn connect(ms_timeout: u64, postfix: &str) -> ResultType<ConnectionTmpl<ConnClient>> {
    let path = Config::ipc_path(postfix);
    #[cfg(windows)]
    if ipc_windows::is_protected(postfix) {
        let client = timeout(ms_timeout, ipc_windows::connect(&path, postfix)).await??;
        return Ok(ConnectionTmpl::new(client));
    }
    let client = timeout(ms_timeout, Endpoint::connect(&path)).await??;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::io::AsRawFd;
        let server_uid = ipc_auth::peer_uid_from_fd(client.as_raw_fd());
        if !ipc_auth::ipc_server_user_is_trusted(server_uid) {
            bail!("ipc{} is served by another user: uid={:?}", postfix, server_uid);
        }
    }
    Ok(ConnectionTmpl::new(client))
}

#[cfg(windows)]
pub fn session_agent_postfix(sid: u32) -> String {
    format!("_session_agent_{}", sid)
}

#[cfg(windows)]
pub async fn new_session_agent_listener(sid: u32) -> ResultType<Incoming> {
    let path = Config::ipc_path(&session_agent_postfix(sid));
    let mut endpoint = Endpoint::new(path.clone());
    endpoint.set_security_attributes(ipc_windows::session_agent_security_attributes()?);
    let incoming = endpoint.incoming()?;
    log::info!("Started session agent ipc server at path: {}", path);
    Ok(incoming)
}

#[cfg(windows)]
pub fn session_cm_postfix(sid: u32) -> String {
    ipc_windows::session_cm_postfix(sid)
}

#[cfg(windows)]
pub async fn connect_session_cm(
    ms_timeout: u64,
    sid: u32,
) -> ResultType<ConnectionTmpl<ConnClient>> {
    let path = Config::ipc_path(&session_cm_postfix(sid));
    let client = timeout(ms_timeout, ipc_windows::connect_session_cm(&path, sid)).await??;
    Ok(ConnectionTmpl::new(client))
}

#[cfg(windows)]
pub async fn connect_session_agent(
    ms_timeout: u64,
    sid: u32,
) -> ResultType<ConnectionTmpl<ConnClient>> {
    let path = Config::ipc_path(&session_agent_postfix(sid));
    let client = timeout(ms_timeout, ipc_windows::connect_session_agent(&path, sid)).await??;
    Ok(ConnectionTmpl::new(client))
}

#[cfg(target_os = "macos")]
const CAPTURE_HOST_SOCKET: &str = "capture";
#[cfg(target_os = "macos")]
const SOCKET_PATH_LIMIT: usize = 103;

#[cfg(target_os = "macos")]
fn capture_host_path() -> std::path::PathBuf {
    crate::device_link::folder().join(CAPTURE_HOST_SOCKET)
}

#[cfg(target_os = "macos")]
pub fn new_capture_host_listener() -> ResultType<Incoming> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if !crate::platform::runs_as_root() {
        bail!("only root listens for capture processes");
    }
    let path = capture_host_path();
    let (Some(dir), Some(text)) = (path.parent(), path.to_str()) else {
        bail!("no usable socket path");
    };
    if text.len() > SOCKET_PATH_LIMIT {
        bail!("{} is too long for a socket", text);
    }
    if let Err(e) = crate::platform::ensure_root_only_folder(dir) {
        bail!(e);
    }
    match std::fs::symlink_metadata(&path) {
        Ok(old) if !old.file_type().is_socket() => bail!("{} is in the way", text),
        Ok(_) if std::os::unix::net::UnixStream::connect(&path).is_ok() => {
            bail!("another process already listens at {}", text)
        }
        Ok(_) => std::fs::remove_file(&path)?,
        Err(_) => {}
    }
    let incoming = Endpoint::new(text.to_owned()).incoming()?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    log::info!("Listening for capture processes at {}", text);
    Ok(incoming)
}

#[cfg(target_os = "macos")]
pub fn remove_capture_host_socket() {
    std::fs::remove_file(capture_host_path()).ok();
}

#[cfg(target_os = "macos")]
pub type CaptureHost = ConnectionTmpl<ConnClient>;

#[cfg(target_os = "macos")]
pub type ClientLink = ConnectionTmpl<ConnClient>;

#[cfg(target_os = "macos")]
pub async fn connect_capture_host(ms_timeout: u64) -> ResultType<CaptureHost> {
    use std::os::unix::io::AsRawFd;
    let client = timeout(ms_timeout, Endpoint::connect(capture_host_path())).await??;
    let fd = client.as_raw_fd();
    let host_uid = ipc_auth::peer_uid_from_fd(fd);
    if host_uid != Some(0) {
        bail!("the capture host is not root: uid={:?}", host_uid);
    }
    if ipc_auth::peer_is_another_executable(ipc_auth::peer_pid_from_fd(fd), host_uid, "capture") {
        bail!("the capture host is another program");
    }
    Ok(ConnectionTmpl::new(client))
}

#[cfg(not(target_os = "ios"))]
pub async fn connect_for_close(ms_timeout: u64, postfix: &str) -> ResultType<ConnectionTmpl<ConnClient>> {
    #[cfg(windows)]
    if ipc_windows::is_protected(postfix) {
        let path = Config::ipc_path(postfix);
        let client = timeout(ms_timeout, ipc_windows::connect_for_close(&path, postfix)).await??;
        return Ok(ConnectionTmpl::new(client));
    }
    connect(ms_timeout, postfix).await
}

#[cfg(not(target_os = "ios"))]
pub async fn pull_config(conn: &mut ConnectionTmpl<ConnClient>) {
    if conn.send(&Data::SyncConfig(None)).await.is_err() {
        return;
    }
    if let Ok(Some(Data::SyncConfig(Some((config, config2))))) = conn.next_timeout(1000).await {
        if Config::set(config) {
            log::info!("config synced");
        }
        if Config2::set(config2) {
            log::info!("config2 synced");
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
pub async fn start_pa() {
    use crate::audio_service::AUDIO_DATA_SIZE_U8;

    match new_listener("_pa").await {
        Ok(mut incoming) => {
            loop {
                if let Some(result) = incoming.next().await {
                    match result {
                        Ok(stream) => {
                            let mut stream = Connection::new(stream);
                            let mut device: String = "".to_owned();
                            if let Some(Ok(Some(Data::Config((_, Some(x)))))) =
                                stream.next_timeout2(1000).await
                            {
                                device = x;
                            }
                            if !device.is_empty() {
                                device = crate::platform::linux::get_pa_source_name(&device);
                            }
                            if device.is_empty() {
                                device = crate::platform::linux::get_pa_monitor();
                            }
                            if device.is_empty() {
                                continue;
                            }
                            let spec = pulse::sample::Spec {
                                format: pulse::sample::Format::F32le,
                                channels: 2,
                                rate: crate::platform::PA_SAMPLE_RATE,
                            };
                            log::info!("pa monitor: {:?}", device);
                            // systemctl --user status pulseaudio.service
                            let mut buf: Vec<u8> = vec![0; AUDIO_DATA_SIZE_U8];
                            match psimple::Simple::new(
                                None,                             // Use the default server
                                &crate::get_app_name(),           // Our application's name
                                pulse::stream::Direction::Record, // We want a record stream
                                Some(&device),                    // Use the default device
                                "record",                         // Description of our stream
                                &spec,                            // Our sample format
                                None,                             // Use default channel map
                                None, // Use default buffering attributes
                            ) {
                                Ok(s) => loop {
                                    if let Err(err) = s.read(&mut buf) {
                                        log::error!("Failed to read audio data:{}", err);
                                        break;
                                    }
                                    let out = if buf.iter().filter(|x| **x != 0).next().is_none() {
                                        vec![]
                                    } else {
                                        buf.clone()
                                    };
                                    if let Err(err) = stream.send_raw(out.into()).await {
                                        log::error!("Failed to send audio data:{}", err);
                                        break;
                                    }
                                },
                                Err(err) => {
                                    log::error!("Could not create simple pulse: {}", err);
                                }
                            }
                        }
                        Err(err) => {
                            log::error!("Couldn't get pa client: {:?}", err);
                        }
                    }
                }
            }
        }
        Err(err) => {
            log::error!("Failed to start pa ipc server: {}", err);
        }
    }
}

#[cfg(not(target_os = "ios"))]
#[inline]
#[cfg(not(windows))]
fn get_pid_file(postfix: &str) -> String {
    let path = Config::ipc_path(postfix);
    format!("{}.pid", path)
}

#[cfg(target_os = "macos")]
pub(crate) fn url_listener_pid() -> Option<u32> {
    use hbb_common::libc;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(get_pid_file("_url"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    Read::take(&mut file, 32).read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

#[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
const IPC_PATH_LOCK_TRIES: usize = 50;

#[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
async fn lock_ipc_path(postfix: &str) -> Option<File> {
    use hbb_common::libc;
    use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
    let path = format!("{}.lock", Config::ipc_path(postfix));
    let open = |write: bool| {
        std::fs::OpenOptions::new()
            .read(!write)
            .write(write)
            .create(write)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
    };
    let file = open(true).or_else(|_| open(false)).ok();
    let Some(file) = file.filter(|f| f.metadata().map_or(false, |m| m.is_file())) else {
        log::warn!("{} is not a usable lock file, going on without it", path);
        return None;
    };
    for _ in 0..IPC_PATH_LOCK_TRIES {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(file);
        }
        hbb_common::sleep(0.1).await;
    }
    log::warn!("ipc{} path lock is still held elsewhere, going on without it", postfix);
    None
}

#[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
async fn free_ipc_path(postfix: &str) {
    if connect(1000, postfix).await.is_ok() {
        return;
    }
    std::fs::remove_file(&Config::ipc_path(postfix)).ok();
}

#[cfg(not(target_os = "ios"))]
#[inline]
#[cfg(not(windows))]
fn write_pid(postfix: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = get_pid_file(postfix);
    let staged = format!("{}.{}", path, std::process::id());
    std::fs::remove_file(&staged).ok();
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)
    {
        file.set_permissions(std::fs::Permissions::from_mode(0o0644))
            .ok();
        if file
            .write_all(std::process::id().to_string().as_bytes())
            .is_ok()
            && std::fs::rename(&staged, &path).is_ok()
        {
            return;
        }
    }
    std::fs::remove_file(&staged).ok();
}

#[cfg(not(target_os = "ios"))]
pub struct ConnectionTmpl<T> {
    inner: Framed<T, BytesCodec>,
}

#[cfg(not(target_os = "ios"))]
pub type Connection = ConnectionTmpl<Conn>;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
impl Connection {
    fn peer_pid(&self) -> Option<u32> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            ipc_auth::peer_pid_from_handle(self.inner.get_ref().as_raw_handle())
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::io::AsRawFd;
            ipc_auth::peer_pid_from_fd(self.inner.get_ref().as_raw_fd())
        }
    }

    pub(crate) fn peer_uid(&self) -> Option<u32> {
        #[cfg(windows)]
        {
            None
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::io::AsRawFd;
            ipc_auth::peer_uid_from_fd(self.inner.get_ref().as_raw_fd())
        }
    }

    #[cfg(windows)]
    fn peer_standing(&self) -> PeerStanding {
        use std::os::windows::io::AsRawHandle;
        PeerStanding {
            elevated: self.peer_is_elevated(),
            shares_session: ipc_auth::peer_shares_session(self.inner.get_ref().as_raw_handle()),
        }
    }

    #[cfg(not(windows))]
    fn peer_is_trusted(&self) -> bool {
        ipc_auth::peer_is_trusted(self.peer_uid())
    }

    #[cfg(windows)]
    pub(crate) fn peer_shares_session(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        ipc_auth::peer_shares_session(self.inner.get_ref().as_raw_handle())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn peer_is_own_app(&self, postfix: &str) -> bool {
        !ipc_auth::peer_is_another_executable(self.peer_pid(), self.peer_uid(), postfix)
            && self.peer_is_trusted()
    }

    #[cfg(windows)]
    pub(crate) fn peer_is_elevated(&self) -> bool {
        self.peer_pid().map_or(false, |pid| {
            crate::platform::windows::is_elevated(Some(pid)).unwrap_or(false)
        })
    }
}

#[cfg(target_os = "freebsd")]
impl Connection {
    fn peer_pid(&self) -> Option<u32> {
        None
    }
}

#[cfg(target_os = "macos")]
impl<T: std::os::unix::io::AsRawFd> ConnectionTmpl<T> {
    pub(crate) fn raw_fd(&self) -> std::os::unix::io::RawFd {
        self.inner.get_ref().as_raw_fd()
    }
}

#[cfg(not(target_os = "ios"))]
impl<T> ConnectionTmpl<T>
where
    T: AsyncRead + AsyncWrite + std::marker::Unpin,
{
    pub fn new(conn: T) -> Self {
        Self {
            inner: Framed::new(conn, BytesCodec::new()),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn limit_frame_size(&mut self, bytes: usize) {
        self.inner.codec_mut().set_max_packet_length(bytes);
    }

    pub async fn send(&mut self, data: &Data) -> ResultType<()> {
        let v = serde_json::to_vec(data)?;
        self.inner.send(bytes::Bytes::from(v)).await?;
        Ok(())
    }

    async fn send_config(&mut self, name: &str, value: String) -> ResultType<()> {
        self.send(&Data::Config((name.to_owned(), Some(value))))
            .await
    }

    async fn wait_until_handled(&mut self) {
        if self.send(&Data::ClickTime(0)).await.is_ok() {
            self.next_timeout(1000).await.ok();
        }
    }

    pub async fn next_timeout(&mut self, ms_timeout: u64) -> ResultType<Option<Data>> {
        Ok(timeout(ms_timeout, self.next()).await??)
    }

    pub async fn next_timeout2(&mut self, ms_timeout: u64) -> Option<ResultType<Option<Data>>> {
        if let Ok(x) = timeout(ms_timeout, self.next()).await {
            Some(x)
        } else {
            None
        }
    }

    pub async fn next(&mut self) -> ResultType<Option<Data>> {
        match self.inner.next().await {
            Some(res) => Ok(decode_data(&res?)),
            _ => {
                bail!("Connection lost");
            }
        }
    }

    pub async fn send_raw(&mut self, data: Bytes) -> ResultType<()> {
        self.inner.send(data).await?;
        Ok(())
    }

    pub async fn next_raw(&mut self) -> ResultType<bytes::BytesMut> {
        match self.inner.next().await {
            Some(Ok(res)) => Ok(res),
            _ => {
                bail!("Connection lost");
            }
        }
    }

    pub fn split(self) -> (ConnectionReader<T>, ConnectionWriter<T>) {
        let (sink, stream) = self.inner.split();
        (
            ConnectionReader { inner: stream },
            ConnectionWriter { inner: sink },
        )
    }
}

#[cfg(not(target_os = "ios"))]
fn decode_data(bytes: &[u8]) -> Option<Data> {
    let s = std::str::from_utf8(bytes).ok()?;
    serde_json::from_str::<Data>(s).ok()
}

#[cfg(not(target_os = "ios"))]
pub struct ConnectionReader<T> {
    inner: hbb_common::futures::stream::SplitStream<Framed<T, BytesCodec>>,
}

#[cfg(not(target_os = "ios"))]
pub struct ConnectionWriter<T> {
    inner: hbb_common::futures::stream::SplitSink<Framed<T, BytesCodec>, Bytes>,
}

#[cfg(not(target_os = "ios"))]
impl<T> ConnectionReader<T>
where
    T: AsyncRead + AsyncWrite + std::marker::Unpin,
{
    pub async fn next(&mut self) -> ResultType<Option<Data>> {
        match self.inner.next().await {
            Some(res) => Ok(decode_data(&res?)),
            None => bail!("Connection lost"),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn next_raw(&mut self) -> ResultType<bytes::BytesMut> {
        match self.inner.next().await {
            Some(Ok(res)) => Ok(res),
            _ => bail!("Connection lost"),
        }
    }
}

#[cfg(not(target_os = "ios"))]
impl<T> ConnectionWriter<T>
where
    T: AsyncRead + AsyncWrite + std::marker::Unpin,
{
    pub async fn send(&mut self, data: &Data) -> ResultType<()> {
        self.inner.send(Bytes::from(serde_json::to_vec(data)?)).await?;
        Ok(())
    }

    pub async fn send_raw(&mut self, data: Bytes) -> ResultType<()> {
        self.inner.send(data).await?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
#[tokio::main(flavor = "current_thread")]
pub async fn controlled_session_count() -> Option<usize> {
    let mut c = connect(1_000, "").await.ok()?;
    c.send(&Data::ControlledSessionCount(0)).await.ok()?;
    match c.next_timeout(1_000).await.ok()? {
        Some(Data::ControlledSessionCount(n)) => Some(n),
        _ => None,
    }
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn get_config(name: &str) -> ResultType<Option<String>> {
    get_config_async(name, 1_000).await
}

#[cfg(not(target_os = "ios"))]
async fn get_config_async(name: &str, ms_timeout: u64) -> ResultType<Option<String>> {
    let mut c = connect(ms_timeout, "").await?;
    c.send(&Data::Config((name.to_owned(), None))).await?;
    if let Some(Data::Config((name2, value))) = c.next_timeout(ms_timeout).await? {
        if name == name2 {
            return Ok(value);
        }
    }
    return Ok(None);
}

#[cfg(not(target_os = "ios"))]
pub async fn set_config_async(name: &str, value: String) -> ResultType<()> {
    let mut c = connect(1000, "").await?;
    c.send_config(name, value).await?;
    c.wait_until_handled().await;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn set_data(data: &Data) -> ResultType<()> {
    set_data_async(data).await
}

#[cfg(not(target_os = "ios"))]
async fn set_data_async(data: &Data) -> ResultType<()> {
    let mut c = connect(1000, "").await?;
    c.send(data).await?;
    Ok(())
}

// New public async function

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn set_config(name: &str, value: String) -> ResultType<()> {
    set_config_async(name, value).await
}

#[cfg(not(target_os = "ios"))]
pub fn update_temporary_password() -> ResultType<()> {
    #[cfg(target_os = "macos")]
    if crate::shared_mac::mode_on() {
        crate::ui_interface::ask_shared_host_for_a_new_password();
        return Ok(());
    }
    set_config("temporary-password", "".to_owned())
}

#[cfg(not(target_os = "ios"))]
pub fn get_permanent_password() -> String {
    #[cfg(target_os = "macos")]
    if crate::shared_mac::mode_on() {
        return String::new();
    }
    if let Ok(Some(v)) = get_config("permanent-password") {
        Config::set_permanent_password(&v);
        v
    } else {
        Config::get_permanent_password()
    }
}

#[cfg(not(target_os = "ios"))]
pub fn get_fingerprint() -> String {
    get_config("fingerprint")
        .unwrap_or_default()
        .unwrap_or_default()
}

#[cfg(not(target_os = "ios"))]
pub fn set_permanent_password(v: String) -> ResultType<()> {
    #[cfg(target_os = "macos")]
    if crate::shared_mac::mode_on() {
        bail!("An administrator sets the password of a shared Mac");
    }
    Config::set_permanent_password(&v);
    set_config("permanent-password", v)
}

#[cfg(not(target_os = "ios"))]
pub fn get_guest_password() -> String {
    #[cfg(target_os = "macos")]
    if crate::shared_mac::mode_on() {
        return String::new();
    }
    if let Ok(Some(v)) = get_config("guest-password") {
        Config::set_guest_password(&v);
        v
    } else {
        Config::get_guest_password()
    }
}

#[cfg(not(target_os = "ios"))]
pub fn set_guest_password(v: String) -> ResultType<()> {
    #[cfg(target_os = "macos")]
    if crate::shared_mac::mode_on() {
        bail!("A shared Mac has no guest password");
    }
    Config::set_guest_password(&v);
    set_config("guest-password", v)
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn set_unlock_pin(v: String, translate: bool) -> ResultType<()> {
    let v = v.trim().to_owned();
    let min_len = 4;
    let max_len = crate::ui_interface::max_encrypt_len();
    let len = v.chars().count();
    if !v.is_empty() {
        if len < min_len {
            let err = if translate {
                crate::lang::translate("Requires at least {} characters".to_owned())
                    .replacen("{}", &min_len.to_string(), 1)
            } else {
                // Sometimes, translated can't show normally in command line
                format!("Requires at least {} characters", min_len)
            };
            bail!(err);
        }
        if len > max_len {
            bail!("No more than {max_len} characters");
        }
    }
    Config::set_unlock_pin(&v);
    set_config("unlock-pin", v)
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn get_unlock_pin() -> String {
    if let Ok(Some(v)) = get_config("unlock-pin") {
        Config::set_unlock_pin(&v);
        v
    } else {
        Config::get_unlock_pin()
    }
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn get_trusted_devices() -> String {
    if let Ok(Some(v)) = get_config("trusted-devices") {
        v
    } else {
        Config::get_trusted_devices_json()
    }
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn remove_trusted_devices(hwids: Vec<Bytes>) {
    Config::remove_trusted_devices(&hwids);
    allow_err!(set_data(&Data::RemoveTrustedDevices(hwids)));
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn clear_trusted_devices() {
    Config::clear_trusted_devices();
    allow_err!(set_data(&Data::ClearTrustedDevices));
}

#[cfg(not(target_os = "ios"))]
pub fn get_id() -> String {
    #[cfg(target_os = "macos")]
    if crate::shared_mac::mode_on() {
        return crate::shared_mac::shared_id().unwrap_or_default();
    }
    if let Ok(Some(v)) = get_config("id") {
        // update salt also, so that next time reinstallation not causing first-time auto-login failure
        if let Ok(Some(v2)) = get_config("salt") {
            Config::set_salt(&v2);
        }
        if v != Config::get_id() {
            Config::set_key_confirmed(false);
            Config::set_id(&v);
        }
        v
    } else {
        Config::get_id()
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn get_rendezvous_server(ms_timeout: u64) -> Option<String> {
    if let Ok(Some(v)) = get_config_async("rendezvous_server", ms_timeout).await {
        Some(v)
    } else {
        Config::get_rendezvous_server().await
    }
}

#[cfg(not(target_os = "ios"))]
async fn get_options_(ms_timeout: u64) -> ResultType<HashMap<String, String>> {
    let mut c = connect(ms_timeout, "").await?;
    c.send(&Data::Options(None)).await?;
    if let Some(Data::Options(Some(value))) = c.next_timeout(ms_timeout).await? {
        let mut stored = value.clone();
        stored.remove(OPTIONS_WITHOUT_SECRETS);
        Config::set_options(stored);
        Ok(value)
    } else {
        Ok(Config::get_options())
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn get_options_async() -> HashMap<String, String> {
    get_options_(1000).await.unwrap_or(Config::get_options())
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn get_options() -> HashMap<String, String> {
    get_options_async().await
}

#[cfg(not(target_os = "ios"))]
pub async fn get_option_async(key: &str) -> String {
    if let Some(v) = get_options_async().await.get(key) {
        v.clone()
    } else {
        "".to_owned()
    }
}

#[cfg(not(target_os = "ios"))]
pub fn set_option(key: &str, value: &str) {
    let mut options = get_options();
    if value.is_empty() {
        options.remove(key);
    } else {
        options.insert(key.to_owned(), value.to_owned());
    }
    set_options(options).ok();
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn set_options(value: HashMap<String, String>) -> ResultType<()> {
    set_options_async(value).await
}

#[cfg(not(target_os = "ios"))]
pub async fn set_options_async(value: HashMap<String, String>) -> ResultType<()> {
    if let Ok(mut c) = connect(1000, "").await {
        c.send(&Data::Options(Some(value.clone()))).await?;
        // do not put below before connect, because we need to check should_exit
        c.next_timeout(1000).await.ok();
    }
    let mut value = value;
    value.remove(OPTIONS_WITHOUT_SECRETS);
    Config::set_options(value);
    Ok(())
}

#[cfg(not(target_os = "ios"))]
pub async fn set_option_async(key: &str, value: &str) {
    let mut options = get_options_async().await;
    if value.is_empty() {
        options.remove(key);
    } else {
        options.insert(key.to_owned(), value.to_owned());
    }
    set_options_async(options).await.ok();
}

#[cfg(not(target_os = "ios"))]
#[inline]
async fn get_nat_type_(ms_timeout: u64) -> ResultType<i32> {
    let mut c = connect(ms_timeout, "").await?;
    c.send(&Data::NatType(None)).await?;
    if let Some(Data::NatType(Some(value))) = c.next_timeout(ms_timeout).await? {
        Config::set_nat_type(value);
        Ok(value)
    } else {
        Ok(Config::get_nat_type())
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn get_nat_type(ms_timeout: u64) -> i32 {
    get_nat_type_(ms_timeout)
        .await
        .unwrap_or(Config::get_nat_type())
}

#[cfg(not(target_os = "ios"))]
pub async fn get_rendezvous_servers(ms_timeout: u64) -> Vec<String> {
    if let Ok(Some(v)) = get_config_async("rendezvous_servers", ms_timeout).await {
        return v.split(',').map(|x| x.to_owned()).collect();
    }
    return Config::get_rendezvous_servers().await.unwrap_or_default();
}

#[cfg(not(target_os = "ios"))]
#[inline]
async fn get_socks_(ms_timeout: u64) -> ResultType<Option<config::Socks5Server>> {
    let mut c = connect(ms_timeout, "").await?;
    c.send(&Data::Socks(None)).await?;
    if let Some(Data::Socks(value)) = c.next_timeout(ms_timeout).await? {
        Config::set_socks(value.clone());
        Ok(value)
    } else {
        Ok(Config::get_socks())
    }
}

#[cfg(not(target_os = "ios"))]
pub async fn get_socks_async(ms_timeout: u64) -> Option<config::Socks5Server> {
    get_socks_(ms_timeout).await.unwrap_or(Config::get_socks())
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn get_socks() -> Option<config::Socks5Server> {
    get_socks_async(1_000).await
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn set_socks(value: config::Socks5Server) -> ResultType<()> {
    Config::set_socks(if value.proxy.is_empty() {
        None
    } else {
        Some(value.clone())
    });
    connect(1_000, "")
        .await?
        .send(&Data::Socks(Some(value)))
        .await?;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn send_url_scheme(url: String) -> ResultType<()> {
    connect(1_000, "_url")
        .await?
        .send(&Data::UrlLink(url))
        .await?;
    Ok(())
}

// Emit `close` events to ipc.
#[cfg(not(target_os = "ios"))]
pub fn close_all_instances() -> ResultType<bool> {
    match crate::ipc::send_url_scheme(IPC_ACTION_CLOSE.to_owned()) {
        Ok(_) => Ok(true),
        Err(err) => Err(err),
    }
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn connect_to_user_session(usid: Option<u32>) -> ResultType<()> {
    let mut stream = crate::ipc::connect(1000, crate::POSTFIX_SERVICE).await?;
    timeout(1000, stream.send(&crate::ipc::Data::UserSid(usid))).await??;
    Ok(())
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
pub async fn tell_service_windows_shuts_down() -> ResultType<()> {
    let mut stream = connect(500, crate::POSTFIX_SERVICE).await?;
    timeout(500, stream.send(&Data::WindowsShuttingDown)).await??;
    Ok(())
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
pub async fn tell_server_windows_shuts_down() -> ResultType<()> {
    let mut stream = connect(500, "").await?;
    timeout(500, stream.send(&Data::WindowsShuttingDown)).await??;
    stream.next_timeout(1500).await?;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn notify_server_to_check_hwcodec() -> ResultType<()> {
    connect(1_000, "").await?.send(&&Data::CheckHwcodec).await?;
    Ok(())
}

#[cfg(feature = "nativecodec")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
pub async fn get_hwcodec_config_from_server() -> ResultType<()> {
    if !scrap::codec::enable_hwcodec_option() || scrap::hwcodec::HwCodecConfig::already_set() {
        return Ok(());
    }
    let mut c = connect(50, "").await?;
    c.send(&Data::HwCodecConfig(None)).await?;
    if let Some(Data::HwCodecConfig(v)) = c.next_timeout(50).await? {
        match v {
            Some(v) => {
                scrap::hwcodec::HwCodecConfig::set(v);
                return Ok(());
            }
            None => {
                bail!("hwcodec config is none");
            }
        }
    }
    bail!("failed to get hwcodec config");
}

#[cfg(feature = "nativecodec")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn client_get_hwcodec_config_thread(wait_sec: u64) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !crate::platform::is_installed()
        || !scrap::codec::enable_hwcodec_option()
        || scrap::hwcodec::HwCodecConfig::already_set()
    {
        return;
    }
    ONCE.call_once(move || {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let mut intervals: Vec<u64> = vec![wait_sec, 3, 3, 6, 9];
            for i in intervals.drain(..) {
                if i > 0 {
                    std::thread::sleep(std::time::Duration::from_secs(i));
                }
                if get_hwcodec_config_from_server().is_ok() {
                    break;
                }
            }
        });
    });
}

#[cfg(feature = "nativecodec")]
#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn hwcodec_process() {
    if scrap::hwcodec::HwCodecConfig::has_valid_cache() {
        return;
    }
    let s = scrap::hwcodec::check_available_hwcodec();
    scrap::hwcodec::HwCodecConfig::set(s.clone());
    for _ in 0..5 {
        match crate::ipc::connect(1000, "").await {
            Ok(mut conn) => {
                match conn
                    .send(&crate::ipc::Data::HwCodecConfig(Some(s.clone())))
                    .await
                {
                    Ok(()) => {
                        log::info!("send ok");
                        break;
                    }
                    Err(e) => {
                        log::error!("send failed: {e:?}");
                    }
                }
            }
            Err(e) => {
                log::error!("connect failed: {e:?}");
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn get_wayland_screencast_restore_token(key: String) -> ResultType<String> {
    let v = handle_wayland_screencast_restore_token(key, "get".to_owned()).await?;
    Ok(v.unwrap_or_default())
}

#[cfg(not(target_os = "ios"))]
#[tokio::main(flavor = "current_thread")]
pub async fn clear_wayland_screencast_restore_token(key: String) -> ResultType<bool> {
    if let Some(v) = handle_wayland_screencast_restore_token(key, "clear".to_owned()).await? {
        return Ok(v.is_empty());
    }
    return Ok(false);
}

#[cfg(not(target_os = "ios"))]
async fn handle_wayland_screencast_restore_token(
    key: String,
    value: String,
) -> ResultType<Option<String>> {
    let ms_timeout = 1_000;
    let mut c = connect(ms_timeout, "").await?;
    c.send(&Data::WaylandScreencastRestoreToken((key, value)))
        .await?;
    if let Some(Data::WaylandScreencastRestoreToken((_key, v))) = c.next_timeout(ms_timeout).await?
    {
        return Ok(Some(v));
    }
    return Ok(None);
}

#[cfg(test)]
mod test {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn proxy_read_and_service_close_need_a_trusted_caller() {
        assert!(needs_trust_on_linux(crate::POSTFIX_SERVICE, &Data::Close));
        assert!(needs_trust_on_linux(crate::POSTFIX_SERVICE, &Data::Socks(None)));
        assert!(needs_trust_on_linux("", &Data::Socks(None)));
        assert!(!needs_trust_on_linux(crate::POSTFIX_SERVICE, &Data::Options(None)));
        assert!(!needs_trust_on_linux("", &Data::Close));
    }

    #[test]
    fn verify_ffi_enum_data_size() {
        println!("{}", std::mem::size_of::<Data>());
        assert!(std::mem::size_of::<Data>() <= 96);
    }
}

#[cfg(target_os = "linux")]
fn reboot_request_allowed(peer_uid: Option<u32>) -> bool {
    if !crate::platform::is_root() {
        return false;
    }
    match peer_uid {
        Some(0) => true,
        Some(uid) => crate::platform::linux::get_active_userid().parse::<u32>().ok() == Some(uid),
        None => false,
    }
}
