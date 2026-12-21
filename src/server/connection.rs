use super::{input_service::*, *};
#[cfg(feature = "unix-file-copy-paste")]
use crate::clipboard::try_empty_clipboard_files;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::{update_clipboard, ClipboardSide};
#[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
use crate::clipboard_file::*;
#[cfg(target_os = "android")]
use crate::keyboard::client::map_key_to_control_key;
#[cfg(target_os = "linux")]
use crate::platform::linux_desktop_manager;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
use crate::platform::WallPaperRemover;
#[cfg(windows)]
use crate::portable_service::client as portable_client;
use crate::{
    client::{
        new_voice_call_request, new_voice_call_response, start_audio_thread, MediaData, MediaSender,
    },
    display_service, ipc, privacy_mode, video_service, VERSION,
};
#[cfg(any(target_os = "android", target_os = "ios"))]
use crate::flutter::connection_manager::start_channel;
#[cfg(any(target_os = "android", target_os = "ios"))]
use crate::common::DEVICE_NAME;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use hbb_common::platform::linux::run_cmds;
#[cfg(target_os = "android")]
use hbb_common::protobuf::EnumOrUnknown;
use hbb_common::{
    config::{self, keys, Config, TrustedDevice},
    fs::{self, can_enable_overwrite_detection, JobType},
    futures::{SinkExt, StreamExt},
    get_time, get_version_number,
    message_proto::{option_message::BoolOption, permission_info::Permission},
    password_security::{self as password, ApproveMode},
    sleep, timeout,
    tokio::{
        net::TcpStream,
        sync::mpsc,
        time::{self, Duration, Instant},
    },
    tokio_util::codec::{BytesCodec, Framed},
};
#[cfg(target_os = "android")]
use scrap::android::{call_main_service_key_event, call_main_service_pointer_input};
#[cfg(not(target_os = "ios"))]
use scrap::camera;
use serde_derive::Serialize;
use serde_json::{json, value::Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
#[cfg(not(target_os = "ios"))]
use std::sync::atomic::Ordering;
use std::{
    num::NonZeroI64,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU8},
        mpsc as std_mpsc,
    },
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::sync::atomic::AtomicUsize;
use super::session_rights::{SessionRights, ASK_SECONDS};

#[cfg(windows)]
use crate::virtual_display_manager;
#[cfg(not(any(target_os = "ios")))]
use std::collections::HashSet;
pub type Sender = mpsc::UnboundedSender<(Instant, Arc<Message>)>;

lazy_static::lazy_static! {
    static ref LOGIN_FAILURES: [Arc::<Mutex<HashMap<String, (i32, i32, i32)>>>; 2] = Default::default();
    static ref TFA_DEVICE_GUARD: Mutex<TfaDeviceGuard> = Default::default();
    static ref TFA_CLOCK_START: Instant = Instant::now();
    static ref SESSIONS: Arc::<Mutex<HashMap<SessionKey, Session>>> = Default::default();
    static ref ALIVE_CONNS: Arc::<Mutex<Vec<i32>>> = Default::default();
	pub static ref AUTHED_CONNS: Arc::<Mutex<Vec<(i32, AuthConnType, SessionKey)>>> = Default::default();
    static ref SWITCH_SIDES_UUID: Arc::<Mutex<HashMap<String, (Instant, uuid::Uuid, SwitchKind)>>> = Default::default();
    static ref SWITCH_RETURN: Arc::<Mutex<HashMap<String, (Instant, SessionGrant)>>> = Default::default();
    static ref OUTGOING_SWITCH: Arc::<Mutex<HashMap<String, Instant>>> = Default::default();
    static ref ACCEPTED_ASKS: Arc::<Mutex<HashMap<SessionKey, (Instant, bool)>>> = Default::default();
}

#[cfg(target_os = "macos")]
lazy_static::lazy_static! {
    static ref SHARED_SCREENS_TO_PRINT_ON: Mutex<HashMap<i32, mpsc::UnboundedSender<Vec<u8>>>> = Default::default();
}

#[cfg(target_os = "macos")]
pub fn set_up_shared_printer() {
    let wanted = Config::get_option("enable-remote-printing") == "Y"
        && !dashboard_policy_denies("enable-remote-printing");
    let done = if wanted {
        crate::platform::macos::install_virtual_printer_as_root()
    } else {
        crate::platform::macos::uninstall_virtual_printer_as_root()
    };
    if let Err(e) = done {
        log::error!("{}", e);
    }
    if wanted && crate::platform::macos::is_virtual_printer_installed() {
        crate::server::printer_service::start_remote_printing();
    }
}

#[cfg(target_os = "macos")]
pub fn print_on_shared_screens(data: Vec<u8>) -> usize {
    if !Connection::is_remote_printing_supported() {
        return 0;
    }
    let mut screens = SHARED_SCREENS_TO_PRINT_ON.lock().unwrap();
    screens.retain(|_, screen| screen.send(data.clone()).is_ok());
    screens.len()
}

#[cfg(not(target_os = "ios"))]
lazy_static::lazy_static! {
    static ref WAKELOCK_SENDER: Arc::<Mutex<std::sync::mpsc::Sender<(usize, usize)>>> = Arc::new(Mutex::new(start_wakelock_thread()));
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
lazy_static::lazy_static! {
    static ref WALLPAPER_REMOVER: Arc<Mutex<Option<WallPaperRemover>>> = Default::default();
}
pub static CLICK_TIME: AtomicI64 = AtomicI64::new(0);
#[cfg(target_os = "macos")]
const SHARED_ACCEPT_AFTER_VIEWER_CLICK_MS: i64 = 500;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub static MOUSE_MOVE_TIME: AtomicI64 = AtomicI64::new(0);

#[cfg(not(any(target_os = "android", target_os = "ios")))]
lazy_static::lazy_static! {
    static ref INPUT_BLOCKER_TX: Mutex<std::sync::Weak<std_mpsc::Sender<MessageInput>>> = Default::default();
}


#[derive(Clone, Default)]
pub struct ConnInner {
    id: i32,
    tx: Option<Sender>,
    tx_video: Option<Sender>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct InputMouse {
    msg: MouseEvent,
    conn_id: i32,
    username: String,
    argb: u32,
    simulate: bool,
    show_cursor: bool,
}

enum MessageInput {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Mouse(InputMouse),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Key((KeyEvent, bool)),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Pointer((PointerDeviceEvent, i32)),
    BlockOn,
    BlockOff,
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct SessionKey {
    peer_id: String,
    name: String,
    session_id: u64,
}

#[derive(Clone, Debug)]
struct Session {
    last_recv_time: Arc<Mutex<Instant>>,
    salted_password: Zeroizing<Vec<u8>>,
    tfa: bool,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct StartCmIpcPara {
    rx_to_cm: mpsc::UnboundedReceiver<ipc::Data>,
    tx_from_cm: mpsc::UnboundedSender<ipc::Data>,
    rx_desktop_ready: mpsc::Receiver<()>,
    tx_cm_stream_ready: mpsc::Sender<()>,
    fs_write_backlog: Arc<AtomicUsize>,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum AuthConnType {
    Remote,
    FileTransfer,
    PortForward,
    ViewCamera,
    Terminal,
}

#[cfg(windows)]
struct SessionAgentLink {
    tx: mpsc::UnboundedSender<hbb_common::bytes::Bytes>,
    clipboard: Arc<AtomicBool>,
    audio: Arc<AtomicBool>,
}

#[cfg(windows)]
struct BoundRecord {
    sid: u32,
    conn_id: i32,
    peer_id: String,
    signed_in_with_password: bool,
}

#[cfg(windows)]
static BOUND_SESSIONS: std::sync::Mutex<Vec<BoundRecord>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
struct BoundSession(u32);

#[cfg(windows)]
impl BoundSession {
    fn claim(
        sid: u32,
        conn_id: i32,
        peer_id: &str,
        signed_in_with_password: bool,
    ) -> Option<Self> {
        let mut bound = BOUND_SESSIONS.lock().unwrap();
        if bound.iter().any(|b| b.sid == sid) {
            return None;
        }
        bound.push(BoundRecord {
            sid,
            conn_id,
            peer_id: peer_id.to_owned(),
            signed_in_with_password,
        });
        Some(Self(sid))
    }

    fn of_password_peer(peer_id: &str) -> Option<u32> {
        BOUND_SESSIONS
            .lock()
            .unwrap()
            .iter()
            .find(|b| b.signed_in_with_password && b.peer_id == peer_id)
            .map(|b| b.sid)
    }

    fn is_taken(sid: u32) -> bool {
        BOUND_SESSIONS.lock().unwrap().iter().any(|b| b.sid == sid)
    }

    fn conn_ids() -> Vec<i32> {
        BOUND_SESSIONS.lock().unwrap().iter().map(|b| b.conn_id).collect()
    }
}

#[cfg(windows)]
impl Drop for BoundSession {
    fn drop(&mut self) {
        BOUND_SESSIONS.lock().unwrap().retain(|b| b.sid != self.0);
    }
}

#[cfg(windows)]
impl SessionAgentLink {
    fn forward(&self, msg: Message) {
        if let Ok(v) = hbb_common::protobuf::Message::write_to_bytes(&msg) {
            self.tx.send(v.into()).ok();
        }
    }
}

#[cfg(target_os = "macos")]
const CAPTURE_QUEUE: usize = 4096;
#[cfg(target_os = "macos")]
const MAX_CAPTURE_INPUT_BYTES: usize = 256 * 1024;
#[cfg(target_os = "macos")]
const MAX_CAPTURE_CLIPBOARD_BYTES: usize = 32 * 1024 * 1024;
#[cfg(target_os = "macos")]
const MAX_CAPTURE_IN_FLIGHT: usize = 8;
#[cfg(target_os = "macos")]
const CAPTURE_ROOM_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(target_os = "macos")]
const CAPTURE_CLAIM_TRIES: usize = 24;
#[cfg(target_os = "macos")]
const CAPTURE_CLAIM_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);
#[cfg(target_os = "macos")]
const CAPTURE_LAYOUT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(target_os = "macos")]
const MAX_CAPTURE_DISPLAYS: usize = 16;
#[cfg(target_os = "macos")]
const MAX_CAPTURE_DISPLAY_NAME: usize = 128;
#[cfg(target_os = "macos")]
const CAPTURE_NOTICE_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);
#[cfg(target_os = "macos")]
const CAPTURE_PICTURE_NUDGE: std::time::Duration = std::time::Duration::from_secs(6);
#[cfg(target_os = "macos")]
const NOBODY: i64 = -1;
#[cfg(target_os = "macos")]
static CAPTURE_SEAT_TAKEN: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
struct CaptureSeat;

#[cfg(target_os = "macos")]
impl CaptureSeat {
    fn take() -> Option<Self> {
        CAPTURE_SEAT_TAKEN
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self)
    }
}

#[cfg(target_os = "macos")]
impl Drop for CaptureSeat {
    fn drop(&mut self) {
        CAPTURE_SEAT_TAKEN.store(false, Ordering::SeqCst);
    }
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct CaptureView {
    options: OptionMessage,
    display: usize,
    all_shown: Vec<i32>,
    drawing: bool,
}

#[cfg(target_os = "macos")]
impl CaptureView {
    fn remember(&mut self, o: &OptionMessage) {
        if o.image_quality != OptionMessage::default().image_quality {
            self.options.image_quality = o.image_quality;
        }
        if o.custom_image_quality != 0 {
            self.options.custom_image_quality = o.custom_image_quality;
        }
        if o.custom_fps != 0 {
            self.options.custom_fps = o.custom_fps;
        }
        if o.supported_decoding.is_some() {
            self.options.supported_decoding = o.supported_decoding.clone();
        }
    }

    fn remember_shown(&mut self, wanted: &CaptureDisplays) {
        if !wanted.set.is_empty() {
            self.all_shown = wanted.set.clone();
        }
        self.all_shown.truncate(MAX_CAPTURE_DISPLAYS);
        for display in wanted.add.iter().take(MAX_CAPTURE_DISPLAYS) {
            if self.all_shown.len() < MAX_CAPTURE_DISPLAYS && !self.all_shown.contains(display) {
                self.all_shown.push(*display);
            }
        }
        self.all_shown.retain(|display| !wanted.sub.contains(display));
    }

    fn all_shown_on(&self, displays: &[DisplayInfo]) -> Vec<i32> {
        self.all_shown
            .iter()
            .copied()
            .filter(|display| usize::try_from(*display).map_or(false, |index| index < displays.len()))
            .collect()
    }

    fn display_on(&self, displays: &[DisplayInfo]) -> usize {
        if self.display < displays.len() {
            self.display
        } else {
            0
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
struct CaptureServices {
    clipboard: Arc<AtomicBool>,
    audio: Arc<AtomicBool>,
    files: Arc<AtomicBool>,
}

#[cfg(target_os = "macos")]
impl CaptureServices {
    fn set(&self, clipboard: bool, audio: bool, files: bool) {
        self.clipboard.store(clipboard, Ordering::SeqCst);
        self.audio.store(audio, Ordering::SeqCst);
        self.files.store(files, Ordering::SeqCst);
    }

    fn copies_files_for(&self, uid: u32) -> bool {
        crate::shared_mac::is_person(uid) && self.files.load(Ordering::SeqCst)
    }


    fn for_capture(&self, uid: u32) -> Vec<Message> {
        [
            (Permission::Clipboard, self.clipboard.load(Ordering::SeqCst)),
            (Permission::Audio, self.audio.load(Ordering::SeqCst)),
            (Permission::File, self.copies_files_for(uid)),
        ]
        .into_iter()
        .map(|(permission, enabled)| {
            let mut misc = Misc::new();
            misc.set_permission_info(PermissionInfo {
                permission: permission.into(),
                enabled,
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_misc(misc);
            msg
        })
        .collect()
    }

    fn allow(&self, msg: &Message, uid: u32) -> bool {
        match &msg.union {
            Some(message::Union::Clipboard(_)) | Some(message::Union::MultiClipboards(_)) => {
                self.clipboard.load(Ordering::SeqCst)
            }
            Some(message::Union::Cliprdr(_)) => self.copies_files_for(uid),
            Some(message::Union::AudioFrame(_)) => self.audio.load(Ordering::SeqCst),
            Some(message::Union::Misc(misc)) if matches!(misc.union, Some(misc::Union::AudioFormat(_))) => {
                self.audio.load(Ordering::SeqCst)
            }
            _ => true,
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
struct CaptureFlow {
    in_flight: Arc<AtomicUsize>,
    drained: Arc<tokio::sync::Notify>,
}

#[cfg(target_os = "macos")]
impl CaptureFlow {
    fn has_room(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst) < MAX_CAPTURE_IN_FLIGHT
    }

    fn note_queued(&self) {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
    }

    fn note_sent(&self) {
        self.in_flight
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |queued| queued.checked_sub(1))
            .ok();
        self.drained.notify_one();
    }
}

#[cfg(target_os = "macos")]
type CaptureInput = (u32, hbb_common::bytes::Bytes);

#[cfg(target_os = "macos")]
struct CaptureLink {
    bound: Arc<std::sync::atomic::AtomicI64>,
    input_open: Arc<AtomicBool>,
    tx: mpsc::Sender<CaptureInput>,
    additions: String,
    view: Arc<Mutex<CaptureView>>,
    services: CaptureServices,
    record: bool,
    encoding: Option<SupportedEncoding>,
    flow: CaptureFlow,
    drop_logged: AtomicBool,
    _seat: CaptureSeat,
}

#[cfg(target_os = "macos")]
impl CaptureLink {
    fn new(uid: u32, tx: mpsc::Sender<CaptureInput>, seat: CaptureSeat) -> Self {
        Self {
            bound: Arc::new(std::sync::atomic::AtomicI64::new(uid as i64)),
            input_open: Arc::new(AtomicBool::new(true)),
            tx,
            additions: String::new(),
            view: Default::default(),
            services: CaptureServices::default(),
            record: false,
            encoding: None,
            flow: CaptureFlow::default(),
            drop_logged: AtomicBool::new(false),
            _seat: seat,
        }
    }

    fn console_user_it_shows(&self) -> Option<u32> {
        let uid = u32::try_from(self.bound.load(Ordering::SeqCst)).ok()?;
        (!self.tx.is_closed() && crate::shared_mac::console_uid() == Some(uid)).then_some(uid)
    }

    fn has_ended(&self) -> bool {
        self.tx.is_closed()
    }

    fn is_input(msg: &Message) -> bool {
        matches!(
            msg.union,
            Some(message::Union::MouseEvent(_))
                | Some(message::Union::KeyEvent(_))
                | Some(message::Union::PointerDeviceEvent(_))
        )
    }

    fn forward(&self, msg: Message) {
        let Some(uid) = self.console_user_it_shows() else {
            return;
        };
        if matches!(msg.union, Some(message::Union::Cliprdr(_))) && !self.services.copies_files_for(uid) {
            return;
        }
        let input = Self::is_input(&msg);
        if input && !self.input_open.load(Ordering::SeqCst) {
            return;
        }
        let Ok(v) = hbb_common::protobuf::Message::write_to_bytes(&msg) else {
            return;
        };
        if v.len() > Self::size_limit_of(&msg) {
            log::warn!("A message of {} bytes for the capture process of user {} was too large and was dropped", v.len(), uid);
            return;
        }
        if input {
            crate::local_activity::remote_input();
        }
        if self.tx.try_send((uid, v.into())).is_err() && !self.drop_logged.swap(true, Ordering::SeqCst) {
            log::warn!("Input for the capture process of user {} was dropped: the queue is full", uid);
        }
    }

    fn size_limit_of(msg: &Message) -> usize {
        match msg.union {
            Some(message::Union::Clipboard(_))
            | Some(message::Union::MultiClipboards(_))
            | Some(message::Union::Cliprdr(_)) => MAX_CAPTURE_CLIPBOARD_BYTES,
            _ => MAX_CAPTURE_INPUT_BYTES,
        }
    }
}

#[cfg(target_os = "macos")]
struct PendingCapture {
    uid: u32,
    conn: ipc::Connection,
    displays: Vec<DisplayInfo>,
    rx: mpsc::Receiver<CaptureInput>,
}

#[cfg(target_os = "macos")]
enum CaptureEnd {
    ScreenGone,
    ViewerGone,
    RecordingFailed,
}

#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
struct RecordedScreens {
    sizes: HashMap<usize, (usize, usize)>,
}

#[cfg(target_os = "macos")]
impl RecordedScreens {
    fn on(displays: &[DisplayInfo]) -> Self {
        let sizes = displays
            .iter()
            .enumerate()
            .map(|(index, d)| (index, (d.width.max(0) as usize, d.height.max(0) as usize)))
            .collect();
        Self { sizes }
    }

    fn frame_size(&mut self, msg: &Message) -> Option<(usize, usize, usize)> {
        match &msg.union {
            Some(message::Union::PeerInfo(pi)) => {
                *self = Self::on(&pi.displays);
                None
            }
            Some(message::Union::Misc(misc)) => {
                if let Some(misc::Union::SwitchDisplay(s)) = &misc.union {
                    self.sizes
                        .insert(s.display.max(0) as usize, (s.width.max(0) as usize, s.height.max(0) as usize));
                }
                None
            }
            Some(message::Union::VideoFrame(vf)) => {
                let display = vf.display.max(0) as usize;
                let (width, height) = *self.sizes.get(&display)?;
                (width > 0 && height > 0).then_some((display, width, height))
            }
            _ => None,
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
enum Recorded {
    NotAPicture,
    Written,
    Dropped,
    WantsAPicture,
    Failed,
}

#[cfg(target_os = "macos")]
struct ConsoleRecording {
    dir: String,
    label: String,
    technician_id: String,
    technician_name: String,
    screens: RecordedScreens,
    recorders: HashMap<usize, scrap::record::Recorder>,
    last_asked: Option<Instant>,
}

#[cfg(target_os = "macos")]
impl ConsoleRecording {
    fn start(uid: u32, technician_id: &str, technician_name: &str, displays: &[DisplayInfo]) -> Option<Self> {
        let chosen = crate::ui_interface::video_save_directory(false);
        let Some(dir) = crate::platform::private_folder_of(std::path::Path::new(&chosen), 0) else {
            log::error!("The recordings folder {} is not a folder only root can open", chosen);
            return None;
        };
        Some(Self::to(dir.to_string_lossy().into_owned(), uid, technician_id, technician_name, displays))
    }

    fn to(dir: String, uid: u32, technician_id: &str, technician_name: &str, displays: &[DisplayInfo]) -> Self {
        let label = match crate::shared_mac::user_name_of(uid) {
            Some(name) => format!("{} {}", crate::common::hostname(), name),
            None => crate::common::hostname(),
        };
        Self {
            dir,
            label,
            technician_id: technician_id.to_owned(),
            technician_name: technician_name.to_owned(),
            screens: RecordedScreens::on(displays),
            recorders: HashMap::new(),
            last_asked: None,
        }
    }

    fn recorder_for(&mut self, display: usize) -> Option<&mut scrap::record::Recorder> {
        if !self.recorders.contains_key(&display) {
            let recorder = scrap::record::Recorder::new(scrap::record::RecorderContext {
                server: true,
                id: Config::get_id(),
                dir: self.dir.clone(),
                display_idx: display,
                camera: false,
                label: self.label.clone(),
                technician_id: self.technician_id.clone(),
                technician_name: self.technician_name.clone(),
                tx: None,
            })
            .ok()?;
            self.recorders.insert(display, recorder);
        }
        self.recorders.get_mut(&display)
    }

    fn encoded_frames(frame: &video_frame::Union) -> usize {
        match frame {
            video_frame::Union::Vp8s(f) | video_frame::Union::Vp9s(f) | video_frame::Union::Av1s(f) => f.frames.len(),
            video_frame::Union::H264s(f) | video_frame::Union::H265s(f) => f.frames.len(),
            _ => 0,
        }
    }

    fn write(&mut self, msg: &Message) -> Recorded {
        let sized = self.screens.frame_size(msg);
        let vf = match &msg.union {
            Some(message::Union::VideoFrame(vf)) => vf,
            Some(message::Union::ScreenshotResponse(_)) => return Recorded::Dropped,
            _ => return Recorded::NotAPicture,
        };
        let (Some((display, width, height)), Some(frame)) = (sized, &vf.union) else {
            return Recorded::Dropped;
        };
        if Self::encoded_frames(frame) == 0 {
            return Recorded::Dropped;
        }
        let Some(recorder) = self.recorder_for(display) else {
            return Recorded::Failed;
        };
        if recorder.write_frame(frame, width, height).is_ok() {
            return Recorded::Written;
        }
        if recorder.inner.is_none() || recorder.started() {
            return Recorded::Failed;
        }
        if self.last_asked.map_or(false, |at| at.elapsed() < RECORDING_PICTURE_ASK_GAP) {
            return Recorded::Dropped;
        }
        self.last_asked = Some(Instant::now());
        Recorded::WantsAPicture
    }
}

#[cfg(target_os = "macos")]
struct CaptureRelay {
    conn_id: i32,
    technician_id: String,
    technician_name: String,
    record: bool,
    inner: ConnInner,
    flow: CaptureFlow,
    bound: Arc<std::sync::atomic::AtomicI64>,
    input_open: Arc<AtomicBool>,
    view: Arc<Mutex<CaptureView>>,
    services: CaptureServices,
    additions: String,
    viewer_shows_notices: bool,
    notice_shown: AtomicBool,
    gap_started: Option<tokio::time::Instant>,
    only_shows: Option<u32>,
}

#[cfg(target_os = "macos")]
impl CaptureRelay {
    fn may_show(&self, uid: Option<u32>) -> bool {
        self.only_shows.is_none() || self.only_shows == uid
    }

    async fn layout_of(
        conn_id: i32,
        technician_id: &str,
        technician_name: &str,
        uid: u32,
        record: bool,
        mut capture: ipc::Connection,
    ) -> Result<PendingOpen, &'static str> {
        let bind = ipc::Data::SessionAgent(ipc::DataSessionAgent::Bind {
            conn_id,
            display: 0,
            technician_id: technician_id.to_owned(),
            technician_name: technician_name.to_owned(),
            record,
        });
        if capture.send(&bind).await.is_err() {
            return Err(NO_CONSOLE_SCREEN);
        }
        let deadline = tokio::time::Instant::now() + CAPTURE_LAYOUT_WAIT;
        let (displays, encoding) = loop {
            let Ok(Ok(raw)) = tokio::time::timeout_at(deadline, capture.next_raw()).await else {
                log::error!("#{} the capture process of user {} sent no screen layout", conn_id, uid);
                return Err(NO_CONSOLE_SCREEN);
            };
            let Ok(msg) = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&raw) else {
                continue;
            };
            if let Some(message::Union::PeerInfo(pi)) = &msg.union {
                break (Connection::capture_displays_of(pi), Connection::capture_encoding_of(pi));
            }
        };
        if displays.is_empty() || crate::shared_mac::console_uid() != Some(uid) {
            return Err(NO_CONSOLE_SCREEN);
        }
        Ok(PendingOpen { uid, conn: capture, displays, encoding })
    }

    fn carries_a_picture(msg: &Message) -> bool {
        let Some(message::Union::VideoFrame(frame)) = &msg.union else {
            return false;
        };
        match &frame.union {
            Some(video_frame::Union::Vp9s(encoded))
            | Some(video_frame::Union::Vp8s(encoded))
            | Some(video_frame::Union::Av1s(encoded))
            | Some(video_frame::Union::H264s(encoded))
            | Some(video_frame::Union::H265s(encoded)) => encoded.frames.iter().any(|frame| !frame.data.is_empty()),
            _ => false,
        }
    }

    fn refresh_request() -> hbb_common::bytes::Bytes {
        let mut misc = Misc::new();
        misc.set_refresh_video(true);
        let mut msg = Message::new();
        msg.set_misc(misc);
        hbb_common::protobuf::Message::write_to_bytes(&msg)
            .unwrap_or_default()
            .into()
    }

    fn drawing_on() -> Message {
        let mut annotation = Annotation::new();
        annotation.set_active(true);
        let mut misc = Misc::new();
        misc.set_annotation(annotation);
        let mut msg = Message::new();
        msg.set_misc(misc);
        msg
    }

    fn waiting_notice() -> Message {
        message_box("custom-nocancel-nook-hasclose", "Waiting", "Connected, waiting for image...")
    }

    fn end_of_notice() -> Message {
        message_box("", "", "")
    }

    fn layout_for_viewer(&self, uid: u32, displays: &[DisplayInfo], display: usize) -> Vec<Message> {
        let mut layout = Message::new();
        layout.set_peer_info(PeerInfo {
            displays: displays.to_vec(),
            platform_additions: Connection::additions_for(&self.additions, Some(uid)),
            ..Default::default()
        });
        let mut messages = vec![layout];
        if let Some(shown) = displays.get(display) {
            let mut misc = Misc::new();
            misc.set_switch_display(SwitchDisplay {
                display: display as i32,
                x: shown.x,
                y: shown.y,
                width: shown.width,
                height: shown.height,
                cursor_embedded: shown.cursor_embedded,
                original_resolution: Some(Resolution {
                    width: shown.width,
                    height: shown.height,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            });
            let mut switch = Message::new();
            switch.set_misc(misc);
            messages.push(switch);
        }
        messages
    }

    fn view_for_capture(view: &CaptureView, display: usize, all_shown: Vec<i32>) -> Vec<Message> {
        let mut messages = Vec::new();
        if view.options != OptionMessage::default() {
            let mut misc = Misc::new();
            misc.set_option(view.options.clone());
            let mut msg = Message::new();
            msg.set_misc(misc);
            messages.push(msg);
        }
        if display != 0 {
            let mut misc = Misc::new();
            misc.set_switch_display(SwitchDisplay {
                display: display as i32,
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_misc(misc);
            messages.push(msg);
        }
        if !all_shown.is_empty() {
            let mut misc = Misc::new();
            misc.set_capture_displays(CaptureDisplays {
                set: all_shown,
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_misc(misc);
            messages.push(msg);
        }
        messages
    }

    fn drop_gap_input(rx: &mut mpsc::Receiver<CaptureInput>) -> bool {
        loop {
            match rx.try_recv() {
                Ok(_) => {}
                Err(mpsc::error::TryRecvError::Empty) => return true,
                Err(mpsc::error::TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn show_notice_if_due(&mut self) {
        let due = self.gap_started.map_or(false, |started| started.elapsed() >= CAPTURE_NOTICE_AFTER);
        if self.viewer_shows_notices && due && !self.notice_shown.swap(true, Ordering::SeqCst) {
            self.inner.send(Arc::new(Self::waiting_notice()));
        }
    }

    async fn next_console_screen(&mut self, rx: &mut mpsc::Receiver<CaptureInput>) -> Option<PendingOpen> {
        log::info!("#{} waits for the screen of the console", self.conn_id);
        loop {
            if !Self::drop_gap_input(rx)
                || !crate::shared_mac::still_on()
                || !self.may_show(crate::shared_mac::console_uid())
            {
                return None;
            }
            if let Some((uid, capture)) = crate::shared_mac::claim_console_capture().await {
                if !Self::drop_gap_input(rx) || !self.may_show(Some(uid)) {
                    return None;
                }
                self.show_notice_if_due();
                let opened =
                    Self::layout_of(self.conn_id, &self.technician_id, &self.technician_name, uid, self.record, capture)
                        .await;
                if let Ok(mut open) = opened {
                    self.bound.store(open.uid as i64, Ordering::SeqCst);
                    let (display, mut for_capture) = {
                        let mut view = self.view.lock().unwrap();
                        view.display = view.display_on(&open.displays);
                        let all_shown = view.all_shown_on(&open.displays);
                        (view.display, Self::view_for_capture(&view, view.display, all_shown))
                    };
                    for_capture.extend(self.services.for_capture(open.uid));
                    if self.view.lock().unwrap().drawing && crate::shared_mac::is_person(open.uid) {
                        for_capture.push(Self::drawing_on());
                    }
                    let mut replayed = true;
                    for msg in for_capture {
                        let Ok(bytes) = hbb_common::protobuf::Message::write_to_bytes(&msg) else {
                            continue;
                        };
                        replayed &= open.conn.send_raw(bytes.into()).await.is_ok();
                    }
                    if replayed {
                        for msg in self.layout_for_viewer(open.uid, &open.displays, display) {
                            self.flow.note_queued();
                            self.inner.send(Arc::new(msg));
                        }
                        return Some(open);
                    }
                    self.bound.store(NOBODY, Ordering::SeqCst);
                }
            }
            self.show_notice_if_due();
            tokio::time::sleep(CAPTURE_CLAIM_PAUSE).await;
        }
    }

    fn stop_for_recording(&mut self, uid: u32) {
        log::error!("#{} the session of user {} cannot be recorded, it ends", self.conn_id, uid);
        let mut misc = Misc::new();
        misc.set_close_reason(RECORDING_NOT_READY.to_owned());
        let mut msg = Message::new();
        msg.set_misc(misc);
        self.inner.send(Arc::new(msg));
    }

    async fn relay(
        &mut self,
        uid: u32,
        capture: ipc::Connection,
        mut recording: Option<ConsoleRecording>,
        rx: &mut mpsc::Receiver<CaptureInput>,
    ) -> CaptureEnd {
        let conn_id = self.conn_id;
        let flow = self.flow.clone();
        let additions = self.additions.clone();
        let services = self.services.clone();
        let mut inner = self.inner.clone();
        let mut notice_inner = self.inner.clone();
        let input_open = self.input_open.clone();
        let notice_shown = &self.notice_shown;
        let notice_due_from = self.gap_started.filter(|_| self.viewer_shows_notices);
        let (mut reader, mut writer) = capture.split();
        let (mut video_frames, mut dropped) = (0u64, 0u64);
        let wants_a_picture = tokio::sync::Notify::new();
        let to_viewer = async {
            loop {
                while !flow.has_room() {
                    let waited = tokio::time::timeout(CAPTURE_ROOM_WAIT, flow.drained.notified()).await;
                    if waited.is_err() && crate::shared_mac::console_uid() != Some(uid) {
                        return CaptureEnd::ScreenGone;
                    }
                }
                let Ok(raw) = reader.next_raw().await else {
                    return CaptureEnd::ScreenGone;
                };
                if crate::shared_mac::console_uid() != Some(uid) {
                    log::info!("#{} user {} left the console", conn_id, uid);
                    return CaptureEnd::ScreenGone;
                }
                let allowed = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&raw)
                    .ok()
                    .and_then(|msg| Connection::capture_may_send(msg, &additions, &services, uid));
                match allowed {
                    Some(msg) => {
                        Connection::note_privacy_answer(conn_id, &msg);
                        match recording.as_mut().map(|recording| recording.write(&msg)) {
                            Some(Recorded::Failed) => return CaptureEnd::RecordingFailed,
                            Some(Recorded::WantsAPicture) => {
                                wants_a_picture.notify_one();
                                dropped += 1;
                                continue;
                            }
                            Some(Recorded::Dropped) => {
                                dropped += 1;
                                continue;
                            }
                            _ => {}
                        }
                        let is_picture = Self::carries_a_picture(&msg);
                        if is_picture {
                            video_frames += 1;
                            if notice_shown.swap(false, Ordering::SeqCst) {
                                inner.send(Arc::new(Self::end_of_notice()));
                            }
                        }
                        flow.note_queued();
                        inner.send(Arc::new(msg));
                        if is_picture {
                            input_open.store(true, Ordering::SeqCst);
                        }
                    }
                    None => dropped += 1,
                }
            }
        };
        let refresh_request = Self::refresh_request();
        let mut picture_nudge =
            tokio::time::interval_at(tokio::time::Instant::now() + CAPTURE_PICTURE_NUDGE, CAPTURE_PICTURE_NUDGE);
        picture_nudge.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let to_capture = async {
            loop {
                let bytes = tokio::select! {
                    queued = rx.recv() => match queued {
                        Some((meant_for, bytes)) if meant_for == uid => bytes,
                        Some(_) => continue,
                        None => return CaptureEnd::ViewerGone,
                    },
                    _ = picture_nudge.tick() => {
                        if input_open.load(Ordering::SeqCst) {
                            continue;
                        }
                        log::info!("#{} asks user {} for a picture again", conn_id, uid);
                        refresh_request.clone()
                    }
                    _ = wants_a_picture.notified() => refresh_request.clone(),
                };
                if crate::shared_mac::console_uid() != Some(uid) || writer.send_raw(bytes).await.is_err() {
                    return CaptureEnd::ScreenGone;
                }
            }
        };
        let console_watch = async {
            loop {
                tokio::time::sleep(CAPTURE_ROOM_WAIT).await;
                if crate::shared_mac::console_uid() != Some(uid) {
                    log::info!("#{} user {} is no longer at the console", conn_id, uid);
                    return CaptureEnd::ScreenGone;
                }
                let no_picture_yet = !input_open.load(Ordering::SeqCst);
                let due = notice_due_from.map_or(false, |started| started.elapsed() >= CAPTURE_NOTICE_AFTER);
                if no_picture_yet && due && !notice_shown.swap(true, Ordering::SeqCst) {
                    notice_inner.send(Arc::new(Self::waiting_notice()));
                }
            }
        };
        let end = tokio::select! {
            end = to_viewer => end,
            end = to_capture => end,
            end = console_watch => end,
        };
        log::info!(
            "#{} link to the capture process of user {} ended after {} video frames, {} messages dropped",
            conn_id,
            uid,
            video_frames,
            dropped
        );
        end
    }

    async fn run(mut self, first: PendingCapture) {
        let PendingCapture { uid, conn, displays, mut rx } = first;
        let mut next = Some((uid, conn, displays));
        loop {
            let (uid, conn, displays) = match next.take() {
                Some(link) => link,
                None => match self.next_console_screen(&mut rx).await {
                    Some(open) => {
                        log::info!("#{} now shows the screen of user {} ({} displays)", self.conn_id, open.uid, open.displays.len());
                        (open.uid, open.conn, open.displays)
                    }
                    None => break,
                },
            };
            let recording = if self.record {
                match ConsoleRecording::start(uid, &self.technician_id, &self.technician_name, &displays) {
                    Some(recording) => Some(recording),
                    None => {
                        self.stop_for_recording(uid);
                        break;
                    }
                }
            } else {
                None
            };
            let end = self.relay(uid, conn, recording, &mut rx).await;
            if crate::shared_mac::privacy_left_by(self.conn_id) && !matches!(end, CaptureEnd::ViewerGone) {
                self.inner.send(Arc::new(crate::common::make_privacy_mode_msg(
                    back_notification::PrivacyModeState::PrvOffByPeer,
                    String::new(),
                )));
            }
            if matches!(end, CaptureEnd::RecordingFailed) {
                self.stop_for_recording(uid);
                break;
            }
            self.bound.store(NOBODY, Ordering::SeqCst);
            let saw_a_picture = self.input_open.swap(false, Ordering::SeqCst);
            if saw_a_picture || self.gap_started.is_none() {
                self.gap_started = Some(tokio::time::Instant::now());
            }
            if matches!(end, CaptureEnd::ViewerGone) {
                break;
            }
        }
        log::info!("#{} no longer follows the console", self.conn_id);
    }
}

#[cfg(target_os = "macos")]
struct PendingOpen {
    uid: u32,
    conn: ipc::Connection,
    displays: Vec<DisplayInfo>,
    encoding: Option<SupportedEncoding>,
}

pub struct Connection {
    inner: ConnInner,
    #[cfg(target_os = "macos")]
    capture: Option<CaptureLink>,
    shared_files: Option<SharedUserLink>,
    shared_terminal: Option<SharedUserLink>,
    #[cfg(target_os = "macos")]
    shared_downloads: HashMap<i32, String>,
    #[cfg(target_os = "macos")]
    pending_capture: Option<PendingCapture>,
    #[cfg(windows)]
    password_login: bool,
    tfa_prompt_open: bool,
    #[cfg(windows)]
    session_agent: Option<SessionAgentLink>,
    #[cfg(windows)]
    cm_tx_from: mpsc::UnboundedSender<ipc::Data>,
    #[cfg(target_os = "macos")]
    shared_print_tx: mpsc::UnboundedSender<Vec<u8>>,
    #[cfg(windows)]
    offered_sessions: Vec<u32>,
    #[cfg(windows)]
    hold_cm_login: bool,
    #[cfg(windows)]
    files_routed: bool,
    #[cfg(windows)]
    cm_login_sent: bool,
    #[cfg(windows)]
    windows_user_asked: bool,
    #[cfg(windows)]
    asked_session: Option<u32>,
    #[cfg(windows)]
    asked_window_accepted: bool,
    #[cfg(windows)]
    held_cm_login: Option<(String, String, String, bool)>,
    display_idx: usize,
    stream: super::Stream,
    server: super::ServerPtrWeak,
    hash: Hash,
    read_jobs: Vec<fs::TransferJob>,
    timer: crate::RustDeskInterval,
    file_timer: crate::RustDeskInterval,
    file_transfer: Option<(String, bool)>,
    view_camera: bool,
    camera: bool,
    terminal: bool,
    #[cfg(windows)]
    usb: crate::usb_share::Host,
    login_conn_kind: Option<u8>,
    port_forward_socket: Option<Framed<TcpStream, BytesCodec>>,
    port_forward_address: String,
    port_forward_rdp: bool,
    tunnel_streams: bool,
    tunnel_dial_as: Option<u32>,
    #[cfg(target_os = "macos")]
    tunnel_console: Option<u32>,
    tunnel_framed: bool,
    tx_to_cm: mpsc::UnboundedSender<ipc::Data>,
    authorized: bool,
    easy_access_verified: Option<String>,
    easy_access_purpose: String,
    easy_access_checked_at: Instant,
    easy_access_checking: Arc<AtomicBool>,
    easy_access_refusals: Arc<AtomicU8>,
    session_rights: Option<SessionRights>,
    rights_resolved: bool,
    rights_accepted: bool,
    rights_asking: bool,
    rights_from_strictest: bool,
    accepted_ask_key: Option<SessionKey>,
    rights_update: Arc<Mutex<Option<Option<SessionRights>>>>,
    technician: String,
    relayed: bool,
    desk_peer: Option<(String, Instant)>,
    insecure_accepted: bool,
    guest: bool,
    approval_deadline: Option<Instant>,
    policy_countdown: u32,
    require_2fa: Option<totp_rs::TOTP>,
    keyboard: bool,
    clipboard: bool,
    audio: bool,
    file: bool,
    restart: bool,
    recording: bool,
    block_input: bool,
    last_test_delay: Option<Instant>,
    network_delay: u32,
    lock_after_session_end: bool,
    show_remote_cursor: bool,
    // by peer
    ip: String,
    // by peer
    disable_keyboard: bool,
    // by peer
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    show_my_cursor: bool,
    // by peer
    disable_clipboard: bool,
    disable_audio: bool,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "macos"))]
    #[allow(dead_code)]
    enable_file_transfer: bool,
    audio_sender: Option<MediaSender>,
    tx_input: Arc<std_mpsc::Sender<MessageInput>>,
    video_ack_required: bool,
    lr: LoginRequest,
    peer_argb: u32,
    session_last_recv_time: Option<Arc<Mutex<Instant>>>,
    chat_unanswered: bool,
    file_transferred: bool,
    #[cfg(windows)]
    portable: PortableState,
    from_switch: bool,
    main_monitor_only: bool,
    only_display: Option<usize>,
    switch_view_only: bool,
    switch_return: bool,
    history: Option<crate::session_history::Open>,
    approved_with: &'static str,
    #[cfg(target_os = "macos")]
    one_time_password_of: Option<u32>,
    #[cfg(target_os = "macos")]
    accepted_at_console: bool,
    approval_clicked: bool,
    second_factor_passed: bool,
    tfa_wrong_codes: u32,
    desk_link_accepted: bool,
    voice_call_request_timestamp: Option<NonZeroI64>,
    voice_calling: bool,
    pending_link_invite_code: Option<String>,
    direct_link: Option<crate::direct_probe::Link>,
    lane_dial: Option<SocketAddr>,
    lane_host: Option<crate::lanes::Host>,
    direct_backlog: Option<crate::direct_probe::Backlog>,
    direct_activity: Option<crate::direct_probe::Activity>,
    pending_link_request_at: Option<std::time::Instant>,
    options_in_login: Option<OptionMessage>,
    #[cfg(not(any(target_os = "ios")))]
    pressed_modifiers: HashSet<rdev::Key>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    linux_headless_handle: LinuxHeadlessHandle,
    closed: bool,
    close_reason_sent: bool,
    closed_at_this_computer: bool,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    start_cm_ipc_para: Option<StartCmIpcPara>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fs_write_backlog: Arc<AtomicUsize>,
    auto_disconnect_timer: Option<(Instant, u64)>,
    authed_conn_id: Option<self::raii::AuthedConnID>,
    file_remove_log_control: FileRemoveLogControl,
    last_supported_encoding: Option<SupportedEncoding>,
    services_subed: bool,
    delayed_read_dir: Option<(String, bool)>,
    #[cfg(target_os = "macos")]
    login_screen_input_warned: bool,
    #[cfg(target_os = "macos")]
    login_screen_input_checked_at: i64,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fs_prelogin: Option<bool>,
    #[cfg(feature = "unix-file-copy-paste")]
    root_without_user: std::sync::OnceLock<bool>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fs_local_tx: Option<mpsc::UnboundedSender<ipc::FS>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fs_reply_tx: mpsc::UnboundedSender<ipc::Data>,
    session_issue: String,
    #[cfg(target_os = "macos")]
    retina: Retina,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    follow_remote_cursor: bool,
    follow_remote_window: bool,
    multi_ui_session: bool,

    printer_data: Vec<(Instant, String, Vec<u8>)>,
    security_numbers: String,
    pending_invite_password_to_connect_to_inviter: Option<String>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    terminal_service_id: String,
}

impl ConnInner {
    pub fn new(id: i32, tx: Option<Sender>, tx_video: Option<Sender>) -> Self {
        Self { id, tx, tx_video }
    }
}

impl Subscriber for ConnInner {
    #[inline]
    fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    fn send(&mut self, msg: Arc<Message>) {
        // Send SwitchDisplay on the same channel as VideoFrame to avoid send order problems.
        let tx_by_video = match &msg.union {
            Some(message::Union::VideoFrame(_)) => true,
            Some(message::Union::Misc(misc)) => match &misc.union {
                Some(misc::Union::SwitchDisplay(_)) => true,
                _ => false,
            },
            _ => false,
        };
        let tx = if tx_by_video {
            self.tx_video.as_mut()
        } else {
            self.tx.as_mut()
        };
        tx.map(|tx| {
            allow_err!(tx.send((Instant::now(), msg)));
        });
    }
}

const TEST_DELAY_TIMEOUT: Duration = Duration::from_secs(1);
const SEC30: Duration = Duration::from_secs(30);
const H1: Duration = Duration::from_secs(3600);
const MILLI1: Duration = Duration::from_millis(1);
const SEND_TIMEOUT_VIDEO: u64 = 12_000;
const SEND_TIMEOUT_OTHER: u64 = SEND_TIMEOUT_VIDEO * 10;

fn direct_link_has_room(backlog: &Option<crate::direct_probe::Backlog>) -> bool {
    backlog.as_ref().map_or(true, |backlog| backlog.has_room())
}

async fn direct_link_room(backlog: &Option<crate::direct_probe::Backlog>) {
    match backlog {
        Some(backlog) => backlog.room().await,
        None => std::future::pending().await,
    }
}
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const MAX_FS_WRITE_BACKLOG: usize = 32 * 1024 * 1024;
const SESSION_TIMEOUT: Duration = Duration::from_secs(30);
const EASY_ACCESS_RECHECK: Duration = Duration::from_secs(120);
const EASY_ACCESS_CONFIRM: Duration = Duration::from_secs(15);
const SWITCH_SIDES_VALID_DURATION: Duration = Duration::from_secs(60);
const SWITCH_RETURN_VALID_DURATION: Duration = Duration::from_secs(8 * 3600);
const ACCEPTED_ASK_KEEP: Duration = Duration::from_secs(30);
const NOBODY_TO_ACCEPT: &str = "Nobody is signed in on the remote computer to accept this connection.";

#[derive(Clone, Copy, Debug)]
pub struct SessionGrant {
    keyboard: bool,
    clipboard: bool,
    audio: bool,
    file: bool,
    restart: bool,
    recording: bool,
    block_input: bool,
    rights: Option<SessionRights>,
}

#[derive(Clone, Copy, Debug)]
pub enum SwitchKind {
    Control,
    ViewOnly { main_monitor_only: bool },
    Return(SessionGrant),
}
const PEER_HANG_UP_GRACE: Duration = Duration::from_secs(2);

#[cfg(all(target_os = "linux", feature = "drm"))]
async fn drm_can_serve_login_screen() -> bool {
    super::drm_capturer::drm_capture_enabled()
        && hbb_common::tokio::task::spawn_blocking(super::drm_capturer::is_available_after_warm)
            .await
            .unwrap_or(false)
}

#[cfg(all(target_os = "linux", not(feature = "drm")))]
async fn drm_can_serve_login_screen() -> bool {
    false
}

pub fn authed_peer_ids() -> Vec<String> {
    AUTHED_CONNS
        .lock()
        .unwrap()
        .iter()
        .map(|(_, _, key)| key.peer_id.clone())
        .collect()
}

#[cfg(target_os = "macos")]
static AGENT_STREAM_RECORDABLE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
pub fn set_agent_stream_recordable(recordable: bool) {
    AGENT_STREAM_RECORDABLE.store(recordable, Ordering::SeqCst);
}

pub fn stream_must_be_recordable() -> bool {
    #[cfg(target_os = "macos")]
    if crate::common::is_session_agent() {
        return AGENT_STREAM_RECORDABLE.load(Ordering::SeqCst);
    }
    false
}

pub fn recording_forced_or_enabled() -> bool {
    #[cfg(windows)]
    if crate::common::is_session_agent() {
        return AGENT_RECORD.load(Ordering::SeqCst);
    }
    #[cfg(target_os = "macos")]
    if crate::common::is_session_agent() {
        return false;
    }
    #[cfg(not(target_os = "ios"))]
    if crate::dashboard::policy_forces_recording() {
        return true;
    }
    config::option2bool(
        "allow-auto-record-incoming",
        &Config::get_option("allow-auto-record-incoming"),
    )
}

#[cfg(windows)]
static AGENT_TECHNICIAN: std::sync::Mutex<(String, String)> =
    std::sync::Mutex::new((String::new(), String::new()));

#[cfg(windows)]
static AGENT_RECORD: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
fn recording_ready_if_needed() -> bool {
    if !crate::platform::is_root()
        || !crate::platform::multi_session_enabled()
        || !recording_forced_or_enabled()
        || crate::ui_interface::video_save_directory_locked()
    {
        return true;
    }
    let ready =
        crate::platform::recording_dir_ready(&crate::ui_interface::video_save_directory(true));
    if !ready {
        log::error!("Recording is on but the recording folder is not private; no bound session");
    }
    ready
}

#[cfg(windows)]
pub fn set_agent_session(technician_id: String, technician_name: String, record: bool) {
    *AGENT_TECHNICIAN.lock().unwrap() = (technician_id, technician_name);
    AGENT_RECORD.store(record, Ordering::SeqCst);
}

pub fn recording_technician() -> (String, String) {
    #[cfg(windows)]
    if crate::common::is_session_agent() {
        return AGENT_TECHNICIAN.lock().unwrap().clone();
    }
    #[cfg(windows)]
    let bound = BoundSession::conn_ids();
    #[cfg(not(windows))]
    let bound: Vec<i32> = Vec::new();
    AUTHED_CONNS
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|c| c.1 == AuthConnType::Remote && !bound.contains(&c.0))
        .map(|c| (c.2.peer_id.clone(), c.2.name.clone()))
        .unwrap_or_default()
}

lazy_static::lazy_static! {
    static ref POLICY_TIMEOUT_COOLDOWN: Arc<Mutex<HashMap<String, Instant>>> =
        Arc::new(Mutex::new(HashMap::new()));
}

fn start_policy_timeout_cooldown(peer_id: &str, minutes: u64) {
    let secs = (minutes * 60).clamp(60, 300);
    if let Ok(mut map) = POLICY_TIMEOUT_COOLDOWN.lock() {
        map.retain(|_, until| *until > Instant::now());
        map.insert(peer_id.to_owned(), Instant::now() + Duration::from_secs(secs));
    }
    log::info!("Policy session timeout: {} blocked from reconnecting for {}s", peer_id, secs);
}

fn policy_timeout_cooldown_active(peer_id: &str) -> bool {
    match POLICY_TIMEOUT_COOLDOWN.lock() {
        Ok(map) => map.get(peer_id).map(|until| *until > Instant::now()).unwrap_or(false),
        Err(_) => false,
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn is_headless_server() -> bool {
    #[cfg(target_os = "freebsd")]
    return true;
    #[cfg(target_os = "linux")]
    return hbb_common::platform::linux::get_values_of_seat0_with_gdm_wayland(&[2])[0].is_empty();
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    false
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn acts_as_root_without_user() -> bool {
    #[cfg(target_os = "linux")]
    return {
        let seat_user = hbb_common::platform::linux::get_values_of_seat0_with_gdm_wayland(&[2])[0].clone();
        let outranks_seat_user = if crate::platform::is_root() {
            seat_user != "root"
        } else {
            seat_user == crate::username() && crate::platform::is_prelogin()
        };
        outranks_seat_user && hbb_common::platform::linux::seat0_has_session()
    };
    #[cfg(target_os = "macos")]
    return crate::platform::is_root() && crate::platform::is_prelogin();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    false
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn file_action_changes_files(fa: &FileAction) -> Option<i32> {
    match &fa.union {
        Some(file_action::Union::Receive(r)) => Some(r.id),
        Some(file_action::Union::RemoveDir(d)) => Some(d.id),
        Some(file_action::Union::RemoveFile(f)) => Some(f.id),
        Some(file_action::Union::Create(c)) => Some(c.id),
        Some(file_action::Union::Rename(r)) => Some(r.id),
        _ => None,
    }
}

fn dashboard_policy_denies(enable_prefix_option: &str) -> bool {
    #[cfg(not(target_os = "ios"))]
    {
        crate::dashboard::policy_blocks(Config::get_option, enable_prefix_option)
    }
    #[cfg(target_os = "ios")]
    {
        let _ = enable_prefix_option;
        false
    }
}

pub fn permission_option(name: &str) -> Option<&'static str> {
    Some(match name {
        "keyboard" => "enable-keyboard",
        "clipboard" => "enable-clipboard",
        "audio" => "enable-audio",
        "file" => keys::OPTION_ENABLE_FILE_TRANSFER,
        "restart" => "enable-remote-restart",
        "recording" => "enable-record-session",
        "block_input" => "enable-block-input",
        "camera" => keys::OPTION_ENABLE_CAMERA,
        _ => return None,
    })
}

pub fn permission_locked(name: &str) -> bool {
    permission_option(name).map_or(false, |key| {
        hbb_common::config::OVERWRITE_SETTINGS.read().unwrap().contains_key(key)
    })
}

impl Connection {
    pub async fn start(
        addr: SocketAddr,
        stream: super::Stream,
        id: i32,
        server: super::ServerPtrWeak,
        security_numbers: String,
        relayed: bool,
        lane_dial: Option<SocketAddr>,
    ) {
        let _raii_id = raii::ConnectionID::new(id);
        let hash = Hash {
            salt: Config::get_salt(),
            challenge: Config::get_auto_password(6),
            tunnel_framed: true,
            ..Default::default()
        };
        let (tx_from_cm_holder, mut rx_from_cm) = mpsc::unbounded_channel::<ipc::Data>();
        // holding tx_from_cm_holder to avoid cpu burning of rx_from_cm.recv when all sender closed
        let tx_from_cm = tx_from_cm_holder.clone();
        let (_shared_print_holder, mut rx_shared_print) = mpsc::unbounded_channel::<Vec<u8>>();
        let (tx_to_cm, rx_to_cm) = mpsc::unbounded_channel::<ipc::Data>();
        let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Arc<Message>)>();
        let (tx_video, mut rx_video) = mpsc::unbounded_channel::<(Instant, Arc<Message>)>();
        let (tx_input, _rx_input) = std_mpsc::channel();
        let tx_input = Arc::new(tx_input);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let input_sender = Arc::downgrade(&tx_input);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let (tx_cm_stream_ready, _rx_cm_stream_ready) = mpsc::channel(1);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let (_tx_desktop_ready, rx_desktop_ready) = mpsc::channel(1);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let linux_headless_handle =
            LinuxHeadlessHandle::new(_rx_cm_stream_ready, _tx_desktop_ready);

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let tx_cloned = tx.clone();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let fs_write_backlog = Arc::new(AtomicUsize::new(0));
        let mut conn = Self {
            inner: ConnInner {
                id,
                tx: Some(tx),
                tx_video: Some(tx_video),
            },
            #[cfg(target_os = "macos")]
            capture: None,
            shared_files: None,
            shared_terminal: None,
            #[cfg(target_os = "macos")]
            shared_downloads: HashMap::new(),
            #[cfg(target_os = "macos")]
            pending_capture: None,
            #[cfg(windows)]
            password_login: false,
            tfa_prompt_open: false,
            #[cfg(windows)]
            session_agent: None,
            #[cfg(windows)]
            cm_tx_from: tx_from_cm_holder.clone(),
            #[cfg(target_os = "macos")]
            shared_print_tx: _shared_print_holder.clone(),
            #[cfg(windows)]
            offered_sessions: Vec::new(),
            #[cfg(windows)]
            hold_cm_login: false,
            #[cfg(windows)]
            files_routed: false,
            #[cfg(windows)]
            cm_login_sent: false,
            #[cfg(windows)]
            windows_user_asked: false,
            #[cfg(windows)]
            asked_session: None,
            #[cfg(windows)]
            asked_window_accepted: false,
            #[cfg(windows)]
            held_cm_login: None,
            require_2fa: crate::auth_2fa::get_2fa(None),
            display_idx: *display_service::PRIMARY_DISPLAY_IDX,
            stream,
            server,
            hash,
            read_jobs: Vec::new(),
            timer: crate::rustdesk_interval(time::interval(SEC30)),
            file_timer: crate::rustdesk_interval(time::interval(SEC30)),
            file_transfer: None,
            view_camera: false,
            camera: true,
            terminal: false,
            #[cfg(windows)]
            usb: Default::default(),
            login_conn_kind: None,
            port_forward_socket: None,
            port_forward_address: "".to_owned(),
            port_forward_rdp: false,
            tunnel_streams: false,
            tunnel_dial_as: None,
            #[cfg(target_os = "macos")]
            tunnel_console: None,
            tunnel_framed: false,
            tx_to_cm,
            authorized: false,
            easy_access_verified: None,
            easy_access_purpose: String::new(),
            easy_access_checked_at: Instant::now(),
            easy_access_checking: Default::default(),
            easy_access_refusals: Default::default(),
            session_rights: None,
            rights_resolved: false,
            rights_accepted: false,
            rights_asking: false,
            rights_from_strictest: false,
            accepted_ask_key: None,
            rights_update: Default::default(),
            technician: String::new(),
            relayed,
            desk_peer: None,
            insecure_accepted: false,
            guest: false,
            approval_deadline: None,
            policy_countdown: 0,
            keyboard: Connection::permission("enable-keyboard"),
            clipboard: Connection::permission("enable-clipboard"),
            audio: Connection::permission("enable-audio"),
            file: Connection::permission(keys::OPTION_ENABLE_FILE_TRANSFER),
            restart: Connection::permission("enable-remote-restart"),
            recording: Connection::permission("enable-record-session"),
            block_input: Connection::permission("enable-block-input"),
            last_test_delay: None,
            network_delay: 0,
            lock_after_session_end: false,
            show_remote_cursor: false,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            follow_remote_cursor: false,
            follow_remote_window: false,
            multi_ui_session: false,
            ip: "".to_owned(),
            disable_audio: false,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "macos"))]
            enable_file_transfer: false,
            disable_clipboard: false,
            disable_keyboard: false,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            show_my_cursor: false,
            tx_input,
            video_ack_required: false,
            lr: Default::default(),
            peer_argb: 0u32,
            session_last_recv_time: None,
            chat_unanswered: false,
            file_transferred: false,
            #[cfg(windows)]
            portable: Default::default(),
            from_switch: false,
            main_monitor_only: false,
            only_display: None,
            history: None,
            approved_with: "",
            #[cfg(target_os = "macos")]
            one_time_password_of: None,
            #[cfg(target_os = "macos")]
            accepted_at_console: false,
            approval_clicked: false,
            second_factor_passed: false,
            tfa_wrong_codes: 0,
            desk_link_accepted: false,
            switch_view_only: false,
            switch_return: false,
            audio_sender: None,
            voice_call_request_timestamp: None,
            voice_calling: false,
            pending_link_invite_code: None,
            direct_link: None,
            lane_dial,
            lane_host: None,
            direct_backlog: None,
            direct_activity: None,
            pending_link_request_at: None,
            options_in_login: None,
            #[cfg(not(any(target_os = "ios")))]
            pressed_modifiers: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            linux_headless_handle,
            closed: false,
            close_reason_sent: false,
            closed_at_this_computer: false,
            security_numbers,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            start_cm_ipc_para: Some(StartCmIpcPara {
                rx_to_cm,
                tx_from_cm,
                rx_desktop_ready,
                tx_cm_stream_ready,
                fs_write_backlog: fs_write_backlog.clone(),
            }),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            fs_write_backlog,
            auto_disconnect_timer: None,
            authed_conn_id: None,
            file_remove_log_control: FileRemoveLogControl::new(id),
            last_supported_encoding: None,
            services_subed: false,
            delayed_read_dir: None,
            #[cfg(target_os = "macos")]
            login_screen_input_warned: false,
            #[cfg(target_os = "macos")]
            login_screen_input_checked_at: 0,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            fs_prelogin: None,
            #[cfg(feature = "unix-file-copy-paste")]
            root_without_user: std::sync::OnceLock::new(),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            fs_local_tx: None,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            fs_reply_tx: tx_from_cm_holder.clone(),
            session_issue: String::new(),
            #[cfg(target_os = "macos")]
            retina: Retina::default(),
            pending_invite_password_to_connect_to_inviter: None,
            printer_data: Vec::new(),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            terminal_service_id: "".to_owned(),
        };
        let addr = hbb_common::try_into_v4(addr);
        if !conn.on_open(addr).await {
            conn.closed = true;
            // sleep to ensure msg got received.
            sleep(1.).await;
            return;
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        start_channel(rx_to_cm, tx_from_cm);
        #[cfg(target_os = "android")]
        conn.send_permission(Permission::Keyboard, conn.keyboard)
            .await;
        conn.send_denied_permissions().await;
        let mut test_delay_timer =
            crate::rustdesk_interval(time::interval_at(Instant::now(), TEST_DELAY_TIMEOUT));
        let mut last_recv_time = Instant::now();

        conn.stream.set_send_timeout(SEND_TIMEOUT_VIDEO);

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        std::thread::spawn(move || Self::handle_input(_rx_input, input_sender, tx_cloned));
        let mut second_timer = crate::rustdesk_interval(time::interval(Duration::from_secs(1)));
        let mut terminal_timer = crate::rustdesk_interval(time::interval(Duration::from_millis(30)));

        #[cfg(feature = "unix-file-copy-paste")]
        let rx_clip_holder;
        let mut rx_clip;
        let _tx_clip: mpsc::UnboundedSender<i32>;
        #[cfg(feature = "unix-file-copy-paste")]
        {
            rx_clip_holder = (
                clipboard::get_rx_cliprdr_server(id),
                crate::SimpleCallOnReturn {
                    b: true,
                    f: Box::new(move || {
                        clipboard::remove_channel_by_conn_id(id);
                    }),
                },
            );
            rx_clip = rx_clip_holder.0.lock().await;
        }
        #[cfg(not(feature = "unix-file-copy-paste"))]
        {
            (_tx_clip, rx_clip) = mpsc::unbounded_channel::<i32>();
        }
        
        loop {
            tokio::select! {
                // biased; // video has higher priority // causing test_delay_timer failed while transferring big file

                Some(data) = rx_from_cm.recv() => {
                    if !conn.port_forward_address.is_empty() && Self::window_message_for_viewer(&data) {
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    let data = if crate::shared_mac::is_host() {
                        let asked_root = matches!(
                            data,
                            ipc::Data::SwitchPermission { .. }
                                | ipc::Data::SessionAgent(ipc::DataSessionAgent::WindowAccepted { .. })
                        );
                        match conn.from_shared_window(data) {
                            Some(data) => data,
                            None => {
                                log::warn!("#{} dropped a message from the connection window", conn.inner.id());
                                if asked_root {
                                    conn.show_window_the_session();
                                }
                                continue;
                            }
                        }
                    } else {
                        data
                    };
                    #[cfg(windows)]
                    if (conn.is_bound_to_agent() && !Self::bound_cm_allows(&data))
                        || (conn.files_routed && !Self::routed_files_cm_allows(&data))
                        || (conn.asked_session.is_some()
                            && !conn.authorized
                            && !Self::asking_window_allows(&data))
                    {
                        log::warn!("#{} dropped a window message a bound session does not handle", conn.inner.id());
                        continue;
                    }
                    match data {
                        ipc::Data::SessionIssue(v) => {
                            conn.session_issue = v;
                        }
                        ipc::Data::Authorize => {
                            #[cfg(windows)]
                            if conn.asked_session.is_some() {
                                conn.asked_window_accepted = true;
                            }
                            #[cfg(target_os = "macos")]
                            let click_ends_second_factor = !crate::shared_mac::is_host();
                            #[cfg(not(target_os = "macos"))]
                            let click_ends_second_factor = true;
                            let _second_factor_was_open = click_ends_second_factor && conn.require_2fa.take().is_some();
                            #[cfg(windows)]
                            if _second_factor_was_open && conn.tfa_prompt_open {
                                conn.password_login = false;
                            }
                            conn.insecure_accepted = true;
                            conn.approval_deadline = None;
                            conn.approval_clicked = true;
                            conn.rights_asking = false;
                            conn.rights_accepted = true;
                            if !conn.send_logon_response().await {
                                break;
                            }
                            conn.refresh_rights_in_cm();
                            if conn.port_forward_ready() {
                                break;
                            }
                        }
                        ipc::Data::Close => {
							conn.chat_unanswered = false; 
                            conn.file_transferred = false; 
                            conn.forget_rights_accept();
                            let mut misc = Misc::new();
                            misc.set_close_reason("The remote partner has closed the session.".into());
                            let mut msg_out = Message::new();
                            msg_out.set_misc(misc);
                            if let Err(e) = conn.send(msg_out).await {
                                log::error!("[Connection] Failed to send Close (IPC Data::Close) message for conn_id {}: {:?}", conn.inner.id(), e);
                            }
                            conn.close_reason_sent = true;
                            conn.closed_at_this_computer = true;
                            conn.on_close("Close requested from connection manager", false).await;
                            log::info!("Closed: {}", &conn.lr.my_id);
                            break;
                        }
                        ipc::Data::CloseWithReason(reason) => {
                            conn.chat_unanswered = false;
                            conn.file_transferred = false;
                            conn.forget_rights_accept();
                            let mut misc = Misc::new();
                            misc.set_close_reason(reason.clone());
                            let mut msg_out = Message::new();
                            msg_out.set_misc(misc);
                            if let Err(e) = conn.send(msg_out).await {
                                log::error!("[Connection] Failed to send CloseWithReason message for conn_id {}: {:?}", conn.inner.id(), e);
                            }
                            conn.close_reason_sent = true;
                            conn.on_close(&reason, false).await;
                            break;
                        }
                        ipc::Data::InviteResponse { id: _, accepted } => {
                            log::info!("[Connection] Received InviteResponse from CM. accepted: {}", accepted);
                            let invite_response = hbb_common::message_proto::InviteResponse {
                                accepted,
                                ..Default::default()
                            };
                            let msg_out = Message {
                                union: Some(message::Union::InviteResponse(invite_response)),
                                ..Default::default()
                            };
                            if let Err(e) = conn.send(msg_out).await {
                                log::error!("[Connection] Failed to send InviteResponse message for conn_id {}: {:?}", conn.inner.id(), e);
                            }

                            // If not accepted, close the connection
                            if !accepted {
                                conn.send_close_reason_no_retry("The invite was declined.").await;
                                conn.on_close("Invite declined by user", false).await;
                                break;
                            }
                        }
                        ipc::Data::CmErr(err_msg) => { 
                            log::error!("[Connection] Received CmErr from IPC: '{}'. Conn_id: {}", err_msg, conn.inner.id());
                            if err_msg == "expected" {
                                log::info!("[Connection] Received 'expected' CmErr for conn_id {}. No action taken.", conn.inner.id());
                            } else {
                                log::warn!("[Connection] Unhandled CmErr: '{}' for conn_id {}. Closing connection.", err_msg, conn.inner.id());
                                conn.on_close(&format!("connection manager error: {}", err_msg), false).await;
                                break; 
                            }
                        }
                        
                        ipc::Data::ChatMessage{text} => {
							let mut misc = Misc::new();
                            misc.set_chat_message(ChatMessage {
                                text,
                                ..Default::default()
                            });
                            let mut msg_out = Message::new();
                            msg_out.set_misc(misc);
                            let _ = conn.send(msg_out).await;
                            conn.chat_unanswered = false;
                        }
                        ipc::Data::FileOffer { path, name, size } => {
                            if conn.file {
                                let mut misc = Misc::new();
                                misc.set_file_offer(FileOffer {
                                    path,
                                    name,
                                    size,
                                    ..Default::default()
                                });
                                let mut msg_out = Message::new();
                                msg_out.set_misc(misc);
                                let _ = conn.send(msg_out).await;
                            }
                        }
                        ipc::Data::SwitchPermission{name, enabled} if !permission_locked(&name) => {
                            log::info!("Change permission {} -> {}", name, enabled);
                            if enabled && !conn.rights_allow(&name) {
                                continue;
                            }
                            conn.switch_permission(&name, enabled).await;
                        }
                        ipc::Data::RawMessage(bytes) => {
                            allow_err!(conn.stream.send_raw(bytes).await);
                        }
                        #[cfg(target_os = "windows")]
                        ipc::Data::ClipboardFile(clip) => {
                            match clip {
                                clipboard::ClipboardFile::Files { files: _ } => {
                                }
                                _ => {
                                    allow_err!(conn.stream.send(&clip_2_msg(clip)).await);
                                }
                            }
                        }
                        ipc::Data::PrivacyModeState((_, state, impl_key)) => {
                            let msg_out = match state {
                                privacy_mode::PrivacyModeState::OffSucceeded => {
                                    crate::common::make_privacy_mode_msg(
                                        back_notification::PrivacyModeState::PrvOffSucceeded,
                                        impl_key,
                                    )
                                }
                                privacy_mode::PrivacyModeState::OffByPeer => {
                                    crate::common::make_privacy_mode_msg(
                                        back_notification::PrivacyModeState::PrvOffByPeer,
                                        impl_key,
                                    )
                                }
                                privacy_mode::PrivacyModeState::OffUnknown => {
                                     crate::common::make_privacy_mode_msg(
                                        back_notification::PrivacyModeState::PrvOffUnknown,
                                        impl_key,
                                    )
                                }
                            };
                            let _ = conn.send(msg_out).await;
                        }
                        #[cfg(windows)]
                        ipc::Data::DataPortableService(ipc::DataPortableService::RequestStart) => {
                            if let Err(e) = portable_client::start_portable_service(portable_client::StartPara::Direct) {
                                log::error!("Failed to start portable service from cm:{:?}", e);
                            }
                        }
                        ipc::Data::SwitchSidesBack => {
                            let mut misc = Misc::new();
                            misc.set_switch_back(SwitchBack::default());
                            let mut msg = Message::new();
                            msg.set_misc(misc);
                            let _ = conn.send(msg).await;
                        }
                        ipc::Data::VoiceCallResponse(accepted) => {
                            conn.handle_voice_call(accepted).await;
                        }
                        ipc::Data::CloseVoiceCall(_reason) => {
                            log::debug!("Close the voice call from the ipc.");
                            conn.close_voice_call().await;
                            // Notify the peer that we closed the voice call.
                            let msg = new_voice_call_request(false);
                            let _ = conn.send(msg).await;
                        }
                        ipc::Data::LinkDashboardResponse(accepted) => {
                            conn.handle_link_dashboard_response(accepted).await;
                        }
                        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "freebsd"))]
                        ipc::Data::PrinterData(data) => {
                            log::info!("[pid={}] Received PrinterData via IPC: {} bytes", std::process::id(), data.len());
                            conn.send_printer_data(data).await;
                        }
                        _ => {}
                    }
                },
                res = conn.stream.next() => {
                    if let Some(res) = res {
                        match res {
                            Err(err) => {
                                conn.on_close(&err.to_string(), true).await;
                                break;
                            },
                            Ok(bytes) => {
                                last_recv_time = Instant::now();
                                conn.session_last_recv_time.as_mut().map(|t| *t.lock().unwrap() = Instant::now());
                                if let Ok(msg_in) = Message::parse_from_bytes(&bytes) {
                                    if !conn.on_message(msg_in).await {
                                        break;
                                    }
                                    if conn.port_forward_socket.is_some() && conn.authorized {
                                        log::info!("Port forward, last_test_delay is none: {}", conn.last_test_delay.is_none());
                                        // Avoid TestDelay reply injection into rdp data stream
                                        if conn.last_test_delay.is_none() {
                                            break;
                                        }
                                    }
                                    if conn.tunnel_streams_ready() {
                                        break;
                                    }
                                }
                            }
                        }
                    } else {
                        conn.on_close("Connection lost", true).await;
                        break;
                    }
                },
                _ = conn.file_timer.tick() => {
                    if !conn.read_jobs.is_empty() && conn.file_transfer.is_some() && !conn.file {
                        conn.close_file_transfer_denied().await;
                        break;
                    }
                    if !conn.read_jobs.is_empty() {
                        conn.send_to_cm(ipc::Data::FileTransferLog(("transfer".to_string(), fs::serialize_transfer_jobs(&conn.read_jobs))));
                        match fs::handle_read_jobs(&mut conn.read_jobs, &mut conn.stream, true).await {
                            Ok(log) => {
                                if !log.is_empty() {
                                    conn.send_to_cm(ipc::Data::FileTransferLog(("transfer".to_string(), log)));
                                }
                            }
                            Err(err) =>  {
                                conn.on_close(&err.to_string(), false).await;
                                break;
                            }
                        }
                    } else {
                        conn.file_timer = crate::rustdesk_interval(time::interval_at(Instant::now() + SEC30, SEC30));
                    }
                }
                Some(job) = rx_shared_print.recv() => {
                    #[cfg(target_os = "macos")]
                    conn.send_printer_data(job).await;
                    #[cfg(not(target_os = "macos"))]
                    let _ = job;
                }
                Some(reply) = next_user_link_reply(&mut conn.shared_files) => {
                    #[cfg(target_os = "macos")]
                    conn.note_shared_download(&reply);
                    if let Err(err) = conn.send(reply).await {
                        conn.on_close(&err.to_string(), false).await;
                        break;
                    }
                }
                Some(reply) = next_user_link_reply(&mut conn.shared_terminal) => {
                    if let Err(err) = conn.send(reply).await {
                        conn.on_close(&err.to_string(), false).await;
                        break;
                    }
                }
                _ = direct_link_room(&conn.direct_backlog), if !direct_link_has_room(&conn.direct_backlog) => {}
                Some((instant, value)) = rx_video.recv(), if direct_link_has_room(&conn.direct_backlog) => {
                    #[cfg(target_os = "macos")]
                    if let Some(link) = &conn.capture {
                        link.flow.note_sent();
                        if let Some(shown) = Self::display_the_capture_switched_to(&value) {
                            conn.display_idx = shown;
                        }
                    }
                    if !conn.video_ack_required {
                        video_service::notify_video_frame_fetched(id, Some(instant.into()));
                    }
                    if let Err(err) = conn.send_ref(&value as &Message).await {
                        conn.on_close(&err.to_string(), false).await;
                        break;
                    }
                },
                Some((instant, value)) = rx.recv() => {
                    #[cfg(target_os = "macos")]
                    if let Some(link) = conn.capture.as_ref().filter(|_| Self::is_capture_kind(&value)) {
                        link.flow.note_sent();
                    }
                    let latency = instant.elapsed().as_millis() as i64;
                    #[allow(unused_mut)]
                    let mut msg = value;

                    if latency > 1000 {
                        match &msg.union {
                            Some(message::Union::AudioFrame(_)) => {
                                continue;
                            }
                            _ => {}
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if conn.capture.is_some() {
                        match &msg.union {
                            Some(message::Union::PeerInfo(pi)) => conn.retina.set_displays(&pi.displays),
                            Some(message::Union::CursorPosition(pos)) => {
                                if let Some(mapped) = conn.retina.on_cursor_pos(pos, conn.display_idx) {
                                    msg = Arc::new(mapped);
                                }
                            }
                            _ => {}
                        }
                    }
                    match &msg.union {
                        Some(message::Union::Misc(m)) => {
                            match &m.union {
                                Some(misc::Union::StopService(_)) => {
                                    conn.send_close_reason_no_retry("").await;
                                    conn.on_close("stop service", false).await;
                                    break;
                                }
                                _ => {},
                            }
                        }
                        Some(message::Union::PeerInfo(_pi)) if !conn.is_bound_to_agent() => {
                            conn.refresh_video_display(None);
                            #[cfg(target_os = "macos")]
                            conn.retina.set_displays(&_pi.displays);
                            #[cfg(not(any(target_os = "android", target_os = "ios")))]
                            if let Some(shown) = conn.only_display {
                                if !_pi.displays.is_empty() {
                                    let main = super::display_service::primary_of(&_pi.displays);
                                    if main != shown {
                                        conn.only_display = Some(main);
                                        conn.capture_displays(&[], &[], &[main]).await;
                                        conn.display_idx = main;
                                    }
                                }
                            }
                            #[cfg(not(any(target_os = "android", target_os = "ios")))]
                            conn.leave_missing_displays(&_pi.displays).await;
                        }
                        Some(message::Union::CursorPosition(_pos)) if !conn.is_bound_to_agent() => {
                            #[cfg(not(any(target_os = "android", target_os = "ios")))]
                            {
                                if conn.follow_remote_cursor {
                                    conn.handle_cursor_switch_display(_pos.clone()).await;
                                }
                            }
                            #[cfg(target_os = "macos")]
                            if let Some(new_msg) = conn.retina.on_cursor_pos(&_pos, conn.display_idx) {
                                msg = Arc::new(new_msg);
                            }
                        }
                        Some(message::Union::MultiClipboards(_multi_clipboards)) => {
                            #[cfg(not(target_os = "ios"))]
                            if let Some(msg_out) = crate::clipboard::get_msg_if_not_support_multi_clip(&conn.lr.version, &conn.lr.my_platform, _multi_clipboards) {
                                if let Err(err) = conn.stream.send(&msg_out).await {
                                    conn.on_close(&err.to_string(), false).await;
                                    break;
                                }
                                continue;
                            }
                        }
                        _ => {}
                    }
                    let msg: &Message = &msg;
                    if let Err(err) = conn.send_ref(msg).await {
                        conn.on_close(&err.to_string(), false).await;
                        break;
                    }
                },
                _ = second_timer.tick() => {
                    #[cfg(target_os = "linux")]
                    if privacy_mode::linux::take_lost(conn.inner.id()) {
                        let msg_out = crate::common::make_privacy_mode_msg(
                            back_notification::PrivacyModeState::PrvOffUnknown,
                            privacy_mode::linux::PRIVACY_MODE_IMPL.to_owned(),
                        );
                        let _ = conn.send(msg_out).await;
                    }
                    #[cfg(windows)]
                    conn.portable_check();
                    #[cfg(windows)]
                    conn.usb_recheck();
                    #[cfg(target_os = "macos")]
                    if conn.one_time_password_is_over() {
                        conn.send_close_reason_no_retry(conn.console_owner_left()).await;
                        conn.on_close("the user whose one-time password opened it left the console", false).await;
                        break;
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(link) = &conn.shared_files {
                        if link.has_ended() || link.left_the_console() {
                            conn.on_close("the signed-in user whose files were shared is gone", false).await;
                            break;
                        }
                        if !conn.file_transfer_allowed() {
                            conn.close_file_transfer_denied().await;
                            break;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if conn.shared_terminal.as_ref().map_or(false, |link| link.has_ended() || link.left_the_console()) {
                        conn.on_close("the signed-in user whose terminal was open is gone", false).await;
                        break;
                    }
                    #[cfg(target_os = "macos")]
                    if conn.capture.as_ref().map_or(false, |link| link.has_ended()) {
                        conn.on_close("the shared host stopped following the console", false).await;
                        break;
                    }
                    if crate::site_switch::is_off() {
                        conn.send_close_reason_no_retry(crate::site_switch::CLOSE_REASON).await;
                        conn.on_close("remote support switched off at the device", false).await;
                        break;
                    }
                    if conn.easy_access_revoked() {
                        conn.send_close_reason_no_retry(crate::client::LOGIN_MSG_ACCESS_LOCKED).await;
                        conn.on_close("Easy Access no longer allowed", false).await;
                        break;
                    }
                    if conn.desk_peer.as_ref().map_or(false, |(peer, _)| !crate::desk::accepts(peer)) {
                        conn.send_close_reason_no_retry("The desk link ended.").await;
                        conn.on_close("desk link no longer allowed", false).await;
                        break;
                    }
                    if let Some((instant, minute)) = conn.auto_disconnect_timer.as_ref() {
                        if instant.elapsed().as_secs() > minute * 60 {
                            #[cfg(not(target_os = "ios"))]
                            if crate::dashboard::policy_session_timeout().is_some() {
                                start_policy_timeout_cooldown(&conn.lr.my_id, *minute);
                            }
                            conn.send_close_reason_no_retry("Connection failed due to inactivity").await;
                            conn.on_close("auto disconnect", true).await;
                            break;
                        }
                    }
                    conn.remember_rights_accept();
                    if let Some(reason) = conn.take_rights_update().await {
                        conn.send_close_reason_no_retry(reason).await;
                        conn.on_close("session rights changed by the dashboard", false).await;
                        break;
                    }
                    if let Some(deadline) = conn.approval_deadline {
                        if Instant::now() >= deadline {
                            conn.approval_deadline = None;
                            if !conn.authorized && conn.rights_asking {
                                log::info!("#{} refused: nobody accepted the connection in time", conn.inner.id());
                                conn.send_close_reason_no_retry("The remote partner has closed the session.").await;
                                conn.on_close("session rights prompt not answered", false).await;
                                break;
                            }
                            if !conn.authorized {
                                let kind = if conn.guest { "guest" } else { "policy" };
                                if conn.guest && !password::guest_auto_accept() {
                                    log::info!(
                                        "#{} refused: the {} wait time passed with no answer",
                                        conn.inner.id(),
                                        kind
                                    );
                                    conn.send_close_reason_no_retry("The remote partner has closed the session.").await;
                                    conn.on_close("guest wait time passed", false).await;
                                    break;
                                }
                                log::info!(
                                    "#{} accepted automatically: the {} wait time passed with no answer",
                                    conn.inner.id(),
                                    kind
                                );
                                if !conn.send_logon_response().await {
                                    break;
                                }
                                conn.try_start_cm(
                                    conn.lr.my_id.clone(),
                                    conn.lr.my_name.clone(),
                                    conn.lr.avatar_image.clone(),
                                    conn.authorized,
                                );
                                if conn.port_forward_ready() {
                                    break;
                                }
                            }
                        }
                    }
                    conn.maybe_timeout_pending_link_dashboard().await;
                    conn.file_remove_log_control.on_timer().drain(..).map(|x| conn.send_to_cm(x)).count();
                    #[cfg(feature = "nativecodec")]
                    conn.update_supported_encoding();
                }
                _ = terminal_timer.tick() => {
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if conn.terminal && conn.authorized && !conn.terminal_service_id.is_empty() && conn.shared_terminal.is_none() {
                        let proxy = crate::terminal_service::TerminalServiceProxy::new(
                            conn.terminal_service_id.clone(), None, None,
                        );
                        for response in proxy.read_outputs() {
                            let mut msg_out = Message::new();
                            msg_out.set_terminal_response(response);
                            if let Err(e) = conn.send(msg_out).await {
                                log::error!("Failed to send terminal output: {}", e);
                            }
                        }
                    }
                }
                _ = test_delay_timer.tick() => {
                    if last_recv_time.elapsed() >= SEC30 && crate::direct_probe::idle(&conn.direct_activity) >= SEC30 {
                        conn.on_close("Timeout", true).await;
                        break;
                    }
                    // The control end will jump out of the loop after receiving LoginResponse and will not reply to the TestDelay
                    if conn.last_test_delay.is_none() && !(conn.is_tunnel() && conn.authorized) {
                        conn.last_test_delay = Some(Instant::now());
                        let mut msg_out = Message::new();
                        msg_out.set_test_delay(TestDelay{
                            last_delay: conn.network_delay,
                            target_bitrate: video_service::VIDEO_QOS.lock().unwrap().bitrate(),
                            ..Default::default()
                        });
                        if let Err(e) = conn.send(msg_out.into()).await {
                            log::error!("[Connection] Failed to send TestDelay message for conn_id {}: {:?}", conn.inner.id(), e);
                        }
                    }
                    if conn.is_authed_remote_conn() || conn.view_camera {
                        if let Some(last_test_delay) = conn.last_test_delay {
                            video_service::VIDEO_QOS.lock().unwrap().user_delay_response_elapsed(id, last_test_delay.elapsed().as_millis());
                        }
                    }
                }
                clip_file = rx_clip.recv() => match clip_file {
                    Some(_clip) => {
                        #[cfg(feature = "unix-file-copy-paste")]
                        if conn.lr.cross_platform_file_clipboard
                        {
                            conn.handle_file_clip(_clip).await;
                        }
                    }
                    None => {
                        //
                    }
                },
            }
        }

        #[cfg(feature = "unix-file-copy-paste")]
        {
            conn.try_empty_file_clipboard();
        }
        
        if let Some(video_privacy_conn_id) = privacy_mode::get_privacy_mode_conn_id() {
            if video_privacy_conn_id == id {
                let _ = Self::turn_off_privacy_to_msg(id);
            }
        }
        #[cfg(target_os = "macos")]
        crate::shared_mac::privacy_left_by(id);
        video_service::notify_video_frame_fetched(id, None);
        if conn.authorized {
			let unattended = Config::get_option("unattended-access");
			if unattended != "true" {
				password::update_temporary_password();
			}
        }
        if let Err(err) = conn.try_port_forward_loop(&mut rx_from_cm).await {
            conn.on_close(&err.to_string(), false).await;
            raii::AuthedConnID::check_remove_session(conn.inner.id(), conn.session_key());
        }

        conn.post_conn_audit(json!({
            "action": "close",
        }));
        if let Some(s) = conn.server.upgrade() {
            let mut s = s.write().unwrap();
            s.remove_connection(&conn.inner);
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            try_stop_record_cursor_pos();
        }
        if conn.close_reason_sent {
            conn.wait_for_peer_to_hang_up().await;
        }
        conn.on_close("End", true).await;
        log::info!("#{} connection loop exited", id);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn handle_input(
        receiver: std_mpsc::Receiver<MessageInput>,
        _input_sender: std::sync::Weak<std_mpsc::Sender<MessageInput>>,
        tx: Sender,
    ) {
        let mut block_input_mode = false;
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            rdev::set_mouse_extra_info(enigo::ENIGO_INPUT_EXTRA_VALUE);
            rdev::set_keyboard_extra_info(enigo::ENIGO_INPUT_EXTRA_VALUE);
        }
        #[cfg(target_os = "macos")]
        reset_input_ondisconn();
        loop {
            match receiver.recv_timeout(std::time::Duration::from_millis(500)) {
                Ok(v) => match v {
                    MessageInput::Mouse(mouse_input) => {
                        let simulate = mouse_input.simulate;
                        if simulate {
                            crate::local_activity::remote_input();
                        }
                        handle_mouse(
                            &mouse_input.msg,
                            mouse_input.conn_id,
                            mouse_input.username,
                            mouse_input.argb,
                            simulate,
                            mouse_input.show_cursor,
                        );
                        if simulate {
                            crate::local_activity::remote_input();
                        }
                    }
                    MessageInput::Key((mut msg, press)) => {
                        crate::local_activity::remote_input();
                        // Set the press state to false, use `down` only in `handle_key()`.
                        msg.press = false;
                        if press {
                            msg.down = true;
                        }
                        if is_activation_key(&msg) {
                            CLICK_TIME.store(get_time(), Ordering::SeqCst);
                        }
                        handle_key(&msg);
                        if press {
                            msg.down = false;
                            handle_key(&msg);
                        }
                        crate::local_activity::remote_input();
                    }
                    MessageInput::Pointer((msg, id)) => {
                        crate::local_activity::remote_input();
                        handle_pointer(&msg, id);
                    }
                    MessageInput::BlockOn => {
                        let (ok, msg) = crate::platform::block_input(true);
                        if ok {
                            block_input_mode = true;
                            #[cfg(target_os = "windows")]
                            {
                                *INPUT_BLOCKER_TX.lock().unwrap() = _input_sender.clone();
                            }
                        } else {
                            Self::send_block_input_error(
                                &tx,
                                back_notification::BlockInputState::BlkOnFailed,
                                msg,
                            );
                        }
                    }
                    MessageInput::BlockOff => {
                        let (ok, msg) = crate::platform::block_input(false);
                        if ok {
                            block_input_mode = false;
                            #[cfg(target_os = "windows")]
                            {
                                *INPUT_BLOCKER_TX.lock().unwrap() = Default::default();
                            }
                        } else {
                            Self::send_block_input_error(
                                &tx,
                                back_notification::BlockInputState::BlkOffFailed,
                                msg,
                            );
                        }
                    }
                },
                Err(err) => {
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if block_input_mode {
                        let _ = crate::platform::block_input(true);
                    }
                    if std_mpsc::RecvTimeoutError::Disconnected == err {
                        break;
                    }
                }
            }
        }
        if block_input_mode {
            let _ = crate::platform::block_input(false);
        }
        #[cfg(target_os = "macos")]
        crate::server::prelogin_input_mac::release_modifiers();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        clear_remapped_keycode();
        log::debug!("Input thread exited");
    }

    async fn try_port_forward_loop(
        &mut self,
        rx_from_cm: &mut mpsc::UnboundedReceiver<Data>,
    ) -> ResultType<()> {
        if self.tunnel_streams_ready() {
            return self.tunnel_streams_loop(rx_from_cm).await;
        }
        let mut last_recv_time = Instant::now();
        if let Some(mut forward) = self.port_forward_socket.take() {
            let framed = self.tunnel_framed;
            log::info!("Running port forwarding loop, framed: {}", framed);
            crate::tunnel_mux::settle(&mut self.stream, framed);
            let mut host_rules = time::interval(Duration::from_secs(2));
            loop {
                tokio::select! {
                    _ = host_rules.tick() => {
                        if let Some(reason) = Self::tunnel_switched_off() {
                            bail!(reason);
                        }
                        if self.tunnel_lost_its_person() {
                            bail!(TUNNEL_PERSON_CHANGED);
                        }
                    }
                                    Some(data) = rx_from_cm.recv() => {
                        match data {
                            ipc::Data::Close => {
                                self.forget_rights_accept();
                                bail!("Close requested from connection manager");
                            }
                            ipc::Data::CmErr(e) => {
                                log::error!("Connection manager error: {e}");
                                bail!("{e}");
                            }
                            _ => {}
                        }
                    }
                                    res = forward.next() => {
                                        if let Some(res) = res {
                                            last_recv_time = Instant::now();
                                            crate::tunnel_mux::forward_data(&mut self.stream, res?.into(), framed).await?;
                                        } else {
                                            bail!("Forward reset by the peer");
                                        }
                                    },
                                    res = self.stream.next() => {
                                        if let Some(res) = res {
                                            last_recv_time = Instant::now();
                                            timeout(SEND_TIMEOUT_OTHER, forward.send(res?)).await??;
                                        } else {
                                            bail!("Stream reset by the peer");
                                        }
                                    },
                                    _ = self.timer.tick() => {
                                        if last_recv_time.elapsed() >= H1 {
                                            bail!("Timeout");
                                        }
                                        if self.easy_access_revoked() {
                                            bail!("Easy Access no longer allowed");
                                        }
                                        if let Some(reason) = self.take_rights_update().await {
                                            self.tell_tunnel_viewer_why(reason).await;
                                            bail!(reason);
                                        }
                                    }
                /*
                                    Ok(conns) = hbbs_rx.recv() => {
                                        if conns.contains(&self.inner.id) {
                                            // todo: check reconnect
                                            bail!("Closed manually by the web console");
                                        }
                                    }
                */
                                }
            }
        }
        Ok(())
    }

    async fn tunnel_streams_loop(
        &mut self,
        rx_from_cm: &mut mpsc::UnboundedReceiver<Data>,
    ) -> ResultType<()> {
        log::info!("Running tunnel stream loop");
        self.stream
            .set_max_packet_length(crate::tunnel_mux::MAX_FRAME_BYTES);
        let target_label = if self.port_forward_rdp {
            "RDP".to_owned()
        } else {
            self.port_forward_address.clone()
        };
        let mut tunnel = crate::tunnel_mux::Tunnel::new(
            crate::tunnel_mux::Role::Host {
                target: self.port_forward_address.clone(),
                target_label,
                dial_as: self.tunnel_dial_as,
            },
            crate::tunnel_mux::Limits::from_options(),
        );
        let mut host_rules = time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                Some(data) = rx_from_cm.recv() => {
                    match data {
                        ipc::Data::Close => {
                            self.forget_rights_accept();
                            self.tell_tunnel_viewer_why("The remote partner has closed the session.").await;
                            bail!("Close requested from connection manager");
                        }
                        ipc::Data::CloseWithReason(reason) => {
                            self.forget_rights_accept();
                            self.tell_tunnel_viewer_why(&reason).await;
                            bail!("{reason}");
                        }
                        ipc::Data::CmErr(e) => {
                            log::error!("Connection manager error: {e}");
                            bail!("{e}");
                        }
                        _ => {}
                    }
                }
                event = tunnel.next(&mut self.stream) => {
                    if let Err(err) = event {
                        if tunnel.closed_by_peer() {
                            bail!("Peer close");
                        }
                        return Err(err);
                    }
                }
                _ = self.timer.tick() => {
                    if self.easy_access_revoked() {
                        bail!("Easy Access no longer allowed");
                    }
                    if let Some(reason) = self.take_rights_update().await {
                        self.tell_tunnel_viewer_why(reason).await;
                        bail!(reason);
                    }
                }
                _ = host_rules.tick() => {
                    if !Connection::permission("enable-tunnel") {
                        self.tell_tunnel_viewer_why("TCP Tunneling is not enabled on the remote machine").await;
                    } else if crate::site_switch::is_off() {
                        self.tell_tunnel_viewer_why(crate::site_switch::CLOSE_REASON).await;
                    }
                    if let Some(reason) = Self::tunnel_switched_off() {
                        bail!(reason);
                    }
                    if self.tunnel_lost_its_person() {
                        self.tell_tunnel_viewer_why(TUNNEL_PERSON_CHANGED).await;
                        bail!(TUNNEL_PERSON_CHANGED);
                    }
                }
            }
        }
    }

    fn approval_label(&self) -> &'static str {
        if self.from_switch {
            "switch_sides"
        } else if self.desk_link_accepted {
            "desk_link"
        } else if !self.approved_with.is_empty() {
            self.approved_with
        } else if self.approval_clicked {
            "click"
        } else {
            "auto_accept"
        }
    }

    fn is_remote_control(&self) -> bool {
        !(self.file_transfer.is_some() || self.terminal || self.is_tunnel() || self.view_camera)
    }

    fn host_requires_lock(&self) -> bool {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            self.authorized
                && self.is_remote_control()
                && !self.closed_at_this_computer
                && (Config::get_option(crate::dashboard::OPTION_LOCK_AFTER_SESSION) == "Y"
                    || Config::get_option(crate::dashboard::POLICY_LOCK_AFTER_SESSION) == "Y")
                && !raii::AuthedConnID::other_remote_live(self.inner.id())
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        false
    }

    fn allowed_now(&self) -> Vec<String> {
        if !self.is_remote_control() {
            return Vec::new();
        }
        [
            ("control", self.keyboard),
            ("clipboard", self.clipboard),
            ("files", self.file),
            ("audio", self.audio),
            ("restart", self.restart),
            ("recording", self.recording),
        ]
        .iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| name.to_string())
        .collect()
    }

    fn tunnel_switched_off() -> Option<&'static str> {
        if !Connection::permission("enable-tunnel") {
            Some("TCP Tunneling switched off at the device")
        } else if crate::site_switch::is_off() {
            Some("remote support switched off at the device")
        } else {
            None
        }
    }

    async fn tell_tunnel_viewer_why(&mut self, reason: &str) {
        let mut misc = Misc::new();
        misc.set_close_reason(reason.to_owned());
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        if let Ok(Ok(())) = timeout(3000, self.send(msg_out)).await {
            self.close_reason_sent = true;
        }
    }

    async fn send_permission(&mut self, permission: Permission, enabled: bool) {
        let mut misc = Misc::new();
        misc.set_permission_info(PermissionInfo {
            permission: permission.into(),
            enabled,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        if let Err(e) = self.send(msg_out).await {
            log::error!("Failed to send permission update for {:?} to {}: {:?}", permission, enabled, e);
        }
    }

    async fn check_privacy_mode_on(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            let Some(owner) = crate::shared_mac::privacy_owner() else {
                return true;
            };
            if !Self::alive_conns().contains(&owner) {
                crate::shared_mac::privacy_left_by(owner);
                return true;
            }
            self.send_login_error("Someone turned on privacy mode, exiting.").await;
            return false;
        }
        if !privacy_mode::is_in_privacy_mode() {
            return true;
        }
        let owner = privacy_mode::get_privacy_mode_conn_id()
            .unwrap_or(privacy_mode::INVALID_PRIVACY_MODE_CONN_ID);
        if !Self::alive_conns().contains(&owner) {
            log::warn!("Privacy mode was left on by closed connection #{owner}, turning it off");
            match privacy_mode::turn_off_privacy(owner, None) {
                Some(Err(e)) => log::error!("Failed to turn off stale privacy mode: {e}"),
                _ => return true,
            }
        }
        self.send_login_error("Someone turned on privacy mode, exiting.")
            .await;
        false
    }
        
    async fn on_open(&mut self, addr: SocketAddr) -> bool {
        log::debug!("#{} Connection opened from {}.", self.inner.id, addr);
        if hbb_common::config::is_outgoing_only() {
            log::info!("Outgoing only app: refusing the incoming connection from {}", addr.ip());
            self.send_login_error(crate::client::LOGIN_MSG_OUTGOING_ONLY).await;
            return false;
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if crate::is_server() && Config::get_option("allow-only-conn-window-open") == "Y" {
            if !crate::check_process("", !crate::platform::is_root()) {
                // Before calling send_login_error, ensure it also handles the Result from send.
                // For now, let's assume send_login_error will be fixed to handle it.
                self.send_login_error("The main window is not open").await;
                return false;
            }
        }
        self.ip = addr.ip().to_string();
        let mut msg_out = Message::new();
        msg_out.set_hash(self.hash.clone());
        if let Err(e) = self.send(msg_out).await {
            log::error!("Failed to send hash message on open: {:?}", e);
        }
        self.post_conn_audit(json!({
            "ip": addr.ip(),
            "action": "new",
        }));
        true
    }

	fn post_conn_audit(&self, _v: Value) {
	    
	}
    
	pub fn post_alarm_audit(_typ: AlarmAuditType, _info: Value) {
	    
	}
    
    async fn send_logon_response(&mut self) -> bool {
        if self.authorized {
            return true;
        }
        if self.require_2fa.is_some() && !self.is_recent_session(true) && !self.from_switch {
            self.require_2fa.as_ref().map(|totp| {
                let bot = crate::auth_2fa::TelegramBot::get();
                let bot = match bot {
                    Ok(Some(bot)) => bot,
                    Err(err) => {
                        log::error!("Failed to get telegram bot: {}", err);
                        return;
                    }
                    _ => return,
                };
                let code = totp.generate_current();
                if let Ok(code) = code {
                    let text = format!(
                        "2FA code: {}\n\nA new connection has been established to your device with ID {}. The source IP address is {}.",
                        code,
                        Config::get_id(),
                        self.ip,
                    );
                    #[cfg(not(target_os = "ios"))]
                    tokio::spawn(async move {
                        if let Err(err) =
                            crate::auth_2fa::send_2fa_code_to_telegram(&text, bot).await
                        {
                            log::error!("Failed to send 2fa code to telegram bot: {}", err);
                        }
                    });
                }
            });
            self.tfa_prompt_open = true;
            self.send_login_error(crate::client::REQUIRE_2FA).await;
            return true;
        }
        #[cfg(feature = "fips")]
        if !self.stream.is_secured() {
            self.send_login_error("FIPS mode: the connection is not encrypted").await;
            return false;
        }
        #[cfg(not(feature = "fips"))]
        if !self.stream.is_secured() && !self.insecure_accepted && !self.from_switch {
            return true;
        }
        if let Some(keep) = self.session_rights_gate().await {
            return keep;
        }
        #[cfg(windows)]
        if self.file_transfer.is_none()
            && self.port_forward_address.is_empty()
            && !self.terminal
            && !recording_ready_if_needed()
        {
            log::error!("#{} refused: recording is on and the recordings folder is not private", self.inner.id());
            self.send_login_error(RECORDING_NOT_READY).await;
            return false;
        }
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() && !self.port_forward_address.is_empty() {
            if let Err(reason) = self.bind_console_tunnel() {
                self.send_login_error(reason).await;
                return false;
            }
        }
        if !self.port_forward_address.is_empty()
            && self.port_forward_socket.is_none()
            && !self.tunnel_streams
        {
            match timeout(3000, crate::tunnel_mux::dial_target(&self.port_forward_address, self.tunnel_dial_as)).await {
                Ok(Ok(sock)) => {
                    self.port_forward_socket = Some(Framed::new(sock, BytesCodec::new()));
                }
                _ => {
                    let addr = if self.port_forward_rdp {
                        "RDP".to_owned()
                    } else {
                        self.port_forward_address.clone()
                    };
                    self.send_login_error(format!(
                        "Could not connect to {}. Make sure the service is running on that port.",
                        addr
                    ))
                    .await;
                    return false;
                }
            }
        }
        #[cfg(target_os = "macos")]
        let mut capture_displays = None;
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            let bound = if self.file_transfer.is_some() {
                self.bind_console_files().await.map(|_| Vec::new())
            } else if self.terminal {
                self.bind_console_terminal().await.map(|_| Vec::new())
            } else if !self.port_forward_address.is_empty() {
                Ok(Vec::new())
            } else {
                self.bind_console_capture().await
            };
            match bound {
                Ok(displays) => capture_displays = Some(displays),
                Err(reason) => {
                    self.send_login_error(reason).await;
                    return false;
                }
            }
        }
        self.authorized = true;
        self.stream
            .set_max_packet_length(hbb_common::bytes_codec::MAX_PACKET_LENGTH);
        let (conn_type, auth_conn_type) = if self.file_transfer.is_some() {
            (1, AuthConnType::FileTransfer)
        } else if self.is_tunnel() {
            (2, AuthConnType::PortForward)
        } else if self.view_camera {
            (3, AuthConnType::ViewCamera)
        } else if self.terminal {
            (4, AuthConnType::Terminal)
        } else {
            (0, AuthConnType::Remote)
        };
        self.authed_conn_id = Some(self::raii::AuthedConnID::new(
            self.inner.id(),
            auth_conn_type,
            self.session_key(),
        ));
        #[cfg(target_os = "macos")]
        if auth_conn_type == AuthConnType::Remote && crate::shared_mac::is_host() {
            SHARED_SCREENS_TO_PRINT_ON
                .lock()
                .unwrap()
                .insert(self.inner.id(), self.shared_print_tx.clone());
        }
        self.history = Some(crate::session_history::Open::start(
            self.inner.id(),
            &self.lr.my_id,
            &self.lr.my_name,
            history_kind(auth_conn_type),
            self.approval_label(),
            self.second_factor_passed,
            self.allowed_now(),
        ));
        if auth_conn_type == AuthConnType::Remote || auth_conn_type == AuthConnType::FileTransfer {
            let stype = if auth_conn_type == AuthConnType::FileTransfer { "file_transfer" } else { "screen" };
            #[cfg(not(target_os = "ios"))]
            crate::dashboard::set_in_session(true, stype, &self.ip, &self.session_issue, &self.lr.my_name);
        }
        self.session_last_recv_time = SESSIONS
            .lock()
            .unwrap()
            .get(&self.session_key())
            .map(|s| s.last_recv_time.clone());
        self.post_conn_audit(
            json!({"peer": ((&self.lr.my_id, &self.lr.my_name)), "type": conn_type}),
        );
        #[allow(unused_mut)]
        let mut username = crate::common::configured_display_name();
        let mut res = LoginResponse::new();
        #[cfg(not(target_os = "ios"))]
        let dashboard_linked = !crate::dashboard::get_dashboard_user_id().is_empty();
        #[cfg(target_os = "ios")]
        let dashboard_linked = false;
        let mut pi = PeerInfo {
            username: username.clone(),
            version: VERSION.to_owned(),
            dashboard_linked,
            ..Default::default()
        };

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            pi.hostname = crate::whoami_hostname();
            pi.platform = hbb_common::whoami::platform().to_string();
        }
        #[cfg(target_os = "ios")]
        {
            pi.hostname = crate::common::hostname();
            pi.platform = "iOS".to_string();
        }
        #[cfg(target_os = "android")]
        {
            pi.hostname = DEVICE_NAME.lock().unwrap().clone();
            pi.platform = "Android".into();
        }
        #[cfg(all(target_os = "macos", not(feature = "unix-file-copy-paste")))]
        let mut platform_additions = serde_json::Map::new();
        #[cfg(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd",
            target_os = "android",
            all(target_os = "macos", feature = "unix-file-copy-paste")
        ))]
        let mut platform_additions = serde_json::Map::new();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            if crate::platform::current_is_wayland() {
                platform_additions.insert("is_wayland".into(), json!(true));
            }
            #[cfg(target_os = "linux")]
            if crate::platform::is_headless_allowed() {
                if linux_desktop_manager::is_headless() {
                    platform_additions.insert("headless".into(), json!(true));
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            platform_additions.insert(
                "is_installed".into(),
                json!(crate::platform::is_installed()),
            );
            if crate::platform::is_installed() {
                platform_additions.extend(virtual_display_manager::get_platform_additions());
            }
            platform_additions.insert(
                "supported_privacy_mode_impl".into(),
                json!(privacy_mode::get_supported_privacy_mode_impl()),
            );
            if crate::platform::is_elevated(None).unwrap_or(false) {
                platform_additions.insert("block_input".into(), json!(true));
            }
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        platform_additions.insert("relative_mouse".into(), json!(true));
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            platform_additions.insert("bound_session".into(), json!(true));
            platform_additions.insert(
                "supported_privacy_mode_impl".into(),
                json!(privacy_mode::get_supported_privacy_mode_impl()),
            );
        } else {
            platform_additions.insert(
                "supported_privacy_mode_impl".into(),
                json!(privacy_mode::get_supported_privacy_mode_impl()),
            );
            platform_additions.insert("block_input".into(), json!(true));
        }
        #[cfg(not(target_os = "ios"))]
        {
            let dashboard_device_name = Config::get_option("dashboard_device_name");
            if !dashboard_device_name.is_empty() {
                platform_additions.insert("dashboard_device_name".into(), json!(dashboard_device_name));
            }
            if Config::get_option("session-notes-enabled") == "Y" {
                platform_additions.insert("session_notes".into(), json!(true));
            }
        }

        #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
        {
            let is_both_windows = cfg!(target_os = "windows")
                && self.lr.my_platform == hbb_common::whoami::Platform::Windows.to_string();
            let has_file_clipboard = is_both_windows
                || (self.lr.cross_platform_file_clipboard && crate::common::has_cross_platform_file_clipboard());
            platform_additions.insert("has_file_clipboard".into(), json!(has_file_clipboard));
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            platform_additions.insert("support_view_camera".into(), json!(true));
        }

        #[cfg(windows)]
        if let Some(sid) = self
            .asked_session
            .or_else(crate::platform::get_current_process_session_id)
        {
            platform_additions.insert("windows_session_id".into(), json!(sid));
        }

        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "windows", target_os = "macos", target_os = "android"))]
        if !platform_additions.is_empty() {
            pi.platform_additions = serde_json::to_string(&platform_additions).unwrap_or("".into());
            #[cfg(target_os = "macos")]
            if crate::shared_mac::is_host() {
                pi.platform_additions = Self::additions_for(&pi.platform_additions, crate::shared_mac::console_uid());
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(link) = self.capture.as_mut() {
            link.additions = pi.platform_additions.clone();
        }

        if self.is_tunnel() {
            if self.tunnel_streams || self.tunnel_framed {
                pi.features = Some(Features {
                    tunnel_streams: self.tunnel_streams,
                    tunnel_framed: self.tunnel_framed,
                    ..Default::default()
                })
                .into();
            }
            let mut msg_out = Message::new();
            res.set_peer_info(pi);
            msg_out.set_login_response(res);
            if let Err(e) = self.send(msg_out).await {
                log::error!("Failed to send logon response (port forward): {:?}", e);
            }
            self.join_session_people(self.desktop_session());
            return true;
        }
        #[cfg(target_os = "linux")]
        if self.is_remote() {
            let mut msg = "".to_string();
            if crate::platform::linux::is_login_screen_wayland() {
                if !drm_can_serve_login_screen().await {
                    msg = if super::wayland::unattended_switch_off() {
                        crate::client::LOGIN_SCREEN_WAYLAND_SWITCH_OFF
                    } else {
                        crate::client::LOGIN_SCREEN_WAYLAND
                    }
                    .to_owned()
                }
            } else {
                let dtype = crate::platform::linux::get_display_server();
                if dtype != crate::platform::linux::DISPLAY_SERVER_X11
                    && dtype != crate::platform::linux::DISPLAY_SERVER_WAYLAND
                {
                    msg = format!(
                        "Unsupported display server type \"{}\", x11 or wayland expected",
                        dtype
                    );
                }
            }
            if !msg.is_empty() {
                res.set_error(msg);
                let mut msg_out = Message::new();
                msg_out.set_login_response(res);
                if let Err(e) = self.send(msg_out).await {
                    log::error!("Failed to send logon response (linux display server error): {:?}", e);
                }
                return true;
            }
        }
        #[allow(unused_mut)]
        let mut sas_enabled = false;
        #[cfg(windows)]
        if crate::platform::is_root() {
            sas_enabled = true;
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if self.file_transfer.is_some() {
            if crate::platform::is_prelogin() {
                username = "".to_owned();
            }
        }

        pi.username = username;
        pi.sas_enabled = sas_enabled;
        pi.features = Some(Features {
            privacy_mode: privacy_mode::is_privacy_mode_available_now(),
            remote_printing: Self::is_remote_printing_supported() && self.rights_allow("printing"),
            annotation: cfg!(not(any(target_os = "android", target_os = "ios"))),
            annotation_fade: cfg!(not(any(target_os = "android", target_os = "ios"))),
            voice_call: true,
            switch_sides_disabled: !Connection::permission("enable-switch-sides") || !self.rights_allow("switch_sides"),
            safe_mode_restart: Self::is_safe_mode_restart_supported(),
            os_login: cfg!(any(target_os = "windows", target_os = "macos")),
            kvm_disabled: crate::desk::switched_off(&Config::get_options()) || !self.rights_allow("kvm"),
            usb_devices: self.usb_offered(),
            direct_connections: self.stream.is_secured() && crate::direct_probe::host_allowed(),
            parallel_lanes: self.file_transfer.is_some()
                && !Self::is_shared_mac_host()
                && self.stream.is_secured()
                && crate::lanes::host_can_dial(self.lane_dial),
            ..Default::default()
        })
        .into();

        let mut sub_service = false;
        #[allow(unused_mut)]
        let mut wait_session_id_confirm = false;
        #[cfg(windows)]
        self.handle_windows_specific_session(&mut pi, &mut wait_session_id_confirm);
        if self.file_transfer.is_some() || self.terminal {
            res.set_peer_info(pi);
        } else if self.view_camera {
            let supported_encoding = scrap::codec::Encoder::supported_encoding();
            self.last_supported_encoding = Some(supported_encoding.clone());
            log::info!("peer info supported_encoding: {:?}", supported_encoding);
            pi.encoding = Some(supported_encoding).into();

            pi.displays = camera::Cameras::all_info().unwrap_or(Vec::new());
            pi.current_display = camera::PRIMARY_CAMERA_IDX as _;
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                pi.resolutions = Some(SupportedResolutions {
                    resolutions: camera::Cameras::get_camera_resolution(
                        pi.current_display as usize,
                    )
                    .ok()
                    .into_iter()
                    .collect(),
                    ..Default::default()
                })
                .into();
            }
            res.set_peer_info(pi);
            self.update_codec_on_login();
        } else {
            #[cfg(target_os = "macos")]
            let supported_encoding = self
                .capture
                .as_ref()
                .and_then(|link| link.encoding.clone())
                .unwrap_or_else(scrap::codec::Encoder::supported_encoding);
            #[cfg(not(target_os = "macos"))]
            let supported_encoding = scrap::codec::Encoder::supported_encoding();
            self.last_supported_encoding = Some(supported_encoding.clone());
            log::info!("peer info supported_encoding: {:?}", supported_encoding);
            pi.encoding = Some(supported_encoding).into();
            if let Some(msg_out_init) = super::display_service::is_inited_msg() {
                if let Err(e) = self.send(msg_out_init).await {
                    log::error!("Failed to send display_service is_inited_msg: {:?}", e);
                }
            }

            try_activate_screen();

            // On iOS, the display dimensions come from the broadcast extension which may
            // not have reported its screen size yet. Wait up to 5 seconds for valid dimensions.
            #[cfg(target_os = "ios")]
            {
                let wait_start = std::time::Instant::now();
                while wait_start.elapsed() < std::time::Duration::from_secs(5) {
                    let size = scrap::ios::ffi::get_screen_size();
                    if size.0 > 0 && size.1 > 0 {
                        log::info!("[connection] iOS screen size ready: {}x{} (waited {:?})", size.0, size.1, wait_start.elapsed());
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }

            #[cfg(target_os = "macos")]
            let login_displays = match capture_displays.take() {
                Some(displays) => Ok((displays, 0)),
                None => super::display_service::update_get_sync_displays_on_login().await,
            };
            #[cfg(not(target_os = "macos"))]
            let login_displays = super::display_service::update_get_sync_displays_on_login().await;
            match login_displays {
                Err(err) => {
                    #[cfg(target_os = "ios")]
                    scrap::ios::ffi::diag_video_svc_error(&format!("login_displays: {}", err));
                    log::error!("[connection] update_get_sync_displays_on_login failed: {}", err);
                    res.set_error(format!("{}", err));
                }
                Ok((displays, primary_display_idx)) => {
                    for (i, d) in displays.iter().enumerate() {
                        log::info!("[connection] send_logon_response display[{}]: {}x{} origin=({},{})",
                            i, d.width, d.height, d.x, d.y);
                    }
                    // For compatibility with old versions, we need to send the displays to the peer.
                    // But the displays may be updated later, before creating the video capturer.
                    #[cfg(target_os = "macos")]
                    {
                        self.retina.set_displays(&displays);
                    }
                    self.display_idx = primary_display_idx;
                    if self.main_monitor_only && displays.len() > 1 && !self.view_camera {
                        self.only_display = Some(primary_display_idx);
                    }
                    video_service::note_told_displays(&displays);
                    pi.displays = displays;
                    pi.current_display = self.display_idx as _;
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    {
                        pi.resolutions = Some(SupportedResolutions {
                            resolutions: pi
                                .displays
                                .get(self.display_idx)
                                .filter(|_| !Self::is_shared_mac_host())
                                .map(|d| crate::platform::resolutions(&d.name))
                                .unwrap_or(vec![]),
                            ..Default::default()
                        })
                        .into();
                    }
                    res.set_peer_info(pi);
                    sub_service = true;

                    #[cfg(target_os = "linux")]
                    {
                        // use rdp_input when uinput is not available in wayland. Ex: flatpak
                        if input_service::wayland_use_rdp_input() {
                            let _ = setup_rdp_input().await;
                        }
                    }
                }
            }
            self.on_remote_authorized();
        }

        let mut msg_out_final = Message::new();
        msg_out_final.set_login_response(res);
        if let Err(e) = self.send(msg_out_final).await {
            log::error!("Failed to send final logon response: {:?}", e);
        }
        if !wait_session_id_confirm {
            self.join_session_people(self.desktop_session());
        }

        #[cfg(windows)]
        let defer_login_options = self.hold_cm_login || self.asked_session.is_some();
        #[cfg(not(windows))]
        let defer_login_options = Self::is_shared_mac_host();
        if !defer_login_options {
            if let Some(o) = self.options_in_login.take().and_then(|o| self.scoped_options(o)) {
                self.update_options(&o).await; // Assuming update_options handles its own send errors if any
            }
        }

        #[cfg(windows)]
        if let Some(sid) = self.asked_session {
            return self.bind_asked_session(sid).await;
        }
        #[cfg(windows)]
        if self.file_transfer.is_some() && self.authorized {
            self.route_files_to_bound_session();
        }
        if let Some((dir, show_hidden)) = self.file_transfer.clone() {
            let dir = if !dir.is_empty() && (Self::is_shared_mac_host() || std::path::Path::new(&dir).is_dir()) {
                &dir
            } else {
                ""
            };
            if !wait_session_id_confirm {
                self.read_dir(dir, show_hidden);
            } else {
                self.delayed_read_dir = Some((dir.to_owned(), show_hidden));
            }
        } else if self.view_camera {
            if !wait_session_id_confirm {
                self.try_sub_camera_displays();
            }
            self.keyboard = false;
            self.send_permission(Permission::Keyboard, false).await;
        } else if sub_service {
            log::info!("#{} In send_logon_response, about to check if we should subscribe services. Is invite? {}", self.inner.id(), self.pending_invite_password_to_connect_to_inviter.is_some());
            if self.pending_invite_password_to_connect_to_inviter.is_some() {
                // This is an invite connection. Do not subscribe to services.
                // The connection will stay open, waiting for the user to accept/decline via the CM.
                //log::info!("#{} This is an invite connection, suppressing service subscriptions.", self.inner.id());
            } else {
                // This is a regular connection.
				if !wait_session_id_confirm {
					self.try_sub_monitor_services();
				}
            }
        }
        true
    }

    fn try_sub_camera_displays(&mut self) {
        if let Some(s) = self.server.upgrade() {
            let mut s = s.write().unwrap();

            s.try_add_primary_camera_service();
            s.add_camera_connection(self.inner.clone(), self.camera);
        }
    }

    #[inline]
    fn is_remote(&self) -> bool {
        self.file_transfer.is_none()
            && self.port_forward_address.is_empty()
            && !self.view_camera
            && !self.terminal
    }
    
    fn try_sub_monitor_services(&mut self) {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            self.start_capture_relay();
            return;
        }
        let is_remote = self.is_remote();
        if is_remote && !self.services_subed {
            self.services_subed = true;
            if let Some(s) = self.server.upgrade() {
                let mut noperms = Vec::new();
                if !self.peer_keyboard_enabled() && !self.show_remote_cursor {
                    noperms.push(NAME_CURSOR);
                }
                if !self.show_remote_cursor {
                    noperms.push(NAME_POS);
                }
                if !self.follow_remote_window {
                    noperms.push(NAME_WINDOW_FOCUS);
                }
                if !self.can_sub_clipboard_service() {
                    noperms.push(super::clipboard_service::NAME);
                }
                #[cfg(feature = "unix-file-copy-paste")]
                if !self.can_sub_file_clipboard_service() {
                    noperms.push(super::clipboard_service::FILE_NAME);
                }
                if !self.audio_enabled() {
                    noperms.push(super::audio_service::NAME);
                }
                let mut s = s.write().unwrap();
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let _h = try_start_record_cursor_pos();
                self.auto_disconnect_timer = Self::get_auto_disconenct_timer();
                s.try_add_monitor_video_service(self.display_idx);
                s.add_connection(self.inner.clone(), &noperms, self.display_idx);
            }
        }
    }

    #[cfg(windows)]
    fn handle_windows_specific_session(
        &mut self,
        pi: &mut PeerInfo,
        wait_session_id_confirm: &mut bool,
    ) {
        if self.windows_user_asked {
            return;
        }
        let sessions = crate::platform::get_available_sessions(true);
        if let Some(current_sid) = crate::platform::get_current_process_session_id() {
            if crate::platform::is_installed()
                && crate::platform::is_share_rdp()
                && ((raii::AuthedConnID::non_port_forward_conn_count() == 1
                    && !(crate::platform::multi_session_enabled()
                        && self.session_rights.map_or(false, |r| r.ask_first)))
                    || self.may_bind_session_agent())
                && (self.password_login || !crate::platform::multi_session_enabled())
                && sessions.len() > 1
                && sessions.iter().any(|e| e.sid == current_sid)
                && self.pending_invite_password_to_connect_to_inviter.is_none()
                && self.lr.option.support_windows_specific_session.enum_value()
                    == Ok(BoolOption::Yes)
            {
                self.offered_sessions = sessions.iter().map(|s| s.sid).collect();
                self.hold_cm_login = crate::platform::multi_session_enabled();
                pi.windows_sessions = Some(WindowsSessions {
                    sessions,
                    current_sid,
                    ..Default::default()
                })
                .into();
                *wait_session_id_confirm = true;
            }
        }
    }
    
    fn on_remote_authorized(&self) {
        self.update_codec_on_login();
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        if config::option2bool(
            "allow-remove-wallpaper",
            &Config::get_option("allow-remove-wallpaper"),
        ) {
            // multi connections set once
            let mut wallpaper = WALLPAPER_REMOVER.lock().unwrap();
            if wallpaper.is_none() {
                match crate::platform::WallPaperRemover::new() {
                    Ok(remover) => {
                        *wallpaper = Some(remover);
                    }
                    Err(e) => {
                        log::info!("create wallpaper remover failed:{:?}", e);
                    }
                }
            }
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    async fn type_auto_login_password(&self, password: String) {
        let at_logon_screen =
            hbb_common::tokio::task::spawn_blocking(crate::platform::is_logon_screen)
                .await
                .unwrap_or(false);
        if !at_logon_screen {
            log::info!("Auto login dropped, not at the logon or lock screen");
            return;
        }
        #[cfg(target_os = "macos")]
        if hbb_common::tokio::task::spawn_blocking(crate::platform::is_prelogin)
            .await
            .unwrap_or(true)
        {
            log::info!("Auto login dropped, the Mac login window can have its name field in focus");
            return;
        }
        let mut key_event = KeyEvent::new();
        key_event.mode = KeyboardMode::Legacy.into();
        key_event.press = true;
        key_event.set_seq(password);
        self.input_key(key_event.clone(), false);
        key_event.set_control_key(ControlKey::Return);
        CLICK_TIME.store(get_time(), Ordering::SeqCst);
        MOUSE_MOVE_TIME.store(get_time(), Ordering::SeqCst);
        self.input_key(key_event, true);
    }

    fn peer_keyboard_enabled(&self) -> bool {
        self.keyboard && !self.disable_keyboard
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn clipboard_origin(&self) -> String {
        if self.peer_keyboard_enabled() {
            self.lr.my_id.clone()
        } else {
            String::new()
        }
    }

    fn clipboard_enabled(&self) -> bool {
        self.clipboard && !self.disable_clipboard
    }

    #[inline]
    fn can_sub_clipboard_service(&self) -> bool {
        self.clipboard_enabled()
            && self.peer_keyboard_enabled()
            && crate::get_builtin_option(keys::OPTION_ONE_WAY_CLIPBOARD_REDIRECTION) != "Y"
    }

    fn audio_enabled(&self) -> bool {
        (self.audio || self.voice_calling) && !self.disable_audio
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    fn file_transfer_enabled(&self) -> bool {
        self.file && self.enable_file_transfer
    }

    #[cfg(feature = "unix-file-copy-paste")]
    fn file_clipboard_refused(&self) -> bool {
        Self::is_shared_mac_host() || *self.root_without_user.get_or_init(acts_as_root_without_user)
    }

    #[cfg(feature = "unix-file-copy-paste")]
    fn can_sub_file_clipboard_service(&self) -> bool {
        self.clipboard_enabled()
            && self.file_transfer_enabled()
            && self.lr.cross_platform_file_clipboard
            && !self.file_clipboard_refused()
            && crate::get_builtin_option(keys::OPTION_ONE_WAY_FILE_TRANSFER) != "Y"
    }
    
    fn try_start_cm(&mut self, peer_id: String, name: String, avatar_image: String, authorized: bool) {
        #[cfg(windows)]
        if self.asked_session.is_some() {
            return;
        }
        #[cfg(windows)]
        if self.hold_cm_login {
            self.held_cm_login = Some((peer_id, name, avatar_image, authorized));
            return;
        }
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            if !authorized && !self.shared_click_could_let_in() {
                return;
            }
            self.start_shared_window();
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        self.try_start_cm_ipc();
        let is_invite = self.pending_invite_password_to_connect_to_inviter.is_some();
        let login_data = self.cm_login_data(peer_id, name, avatar_image, authorized);
        log::info!("#{} Sending login to CM: is_invite={}, authorized={}", self.inner.id(), is_invite, authorized);
        self.send_to_cm(login_data);
        #[cfg(windows)]
        {
            self.cm_login_sent = true;
        }
        self.send_avatar_identity_to_cm();
    }

    fn cm_login_data(&self, peer_id: String, name: String, avatar_image: String, authorized: bool) -> ipc::Data {
        let is_invite = self.pending_invite_password_to_connect_to_inviter.is_some();
        let password_to_connect_to_inviter = self.pending_invite_password_to_connect_to_inviter.clone().unwrap_or_default();
        ipc::Data::Login {
            id: self.inner.id(),
            is_file_transfer: self.file_transfer.is_some(),
            is_view_camera: self.view_camera,
            is_terminal: self.terminal,
            port_forward: self.port_forward_address.clone(),
            peer_id,
            name,
            authorized,
            keyboard: self.keyboard && self.rights_allow("keyboard"),
            clipboard: self.clipboard && self.rights_allow("clipboard"),
            audio: self.audio && self.rights_allow("audio"),
            file: self.file && self.rights_allow("file"),
            file_transfer_enabled: self.file && self.rights_allow("file"),
            restart: self.restart && self.rights_allow("restart"),
            recording: self.recording && self.rights_allow("recording"),
            block_input: self.block_input && self.rights_allow("block_input"),
            from_switch: self.from_switch && !self.switch_return,
            is_invite,
            password_to_connect_to_inviter,
            security_numbers: self.security_numbers.clone(),
            secured: self.stream.is_secured(),
            avatar_image,
            guest_timeout: if self.rights_asking {
                ASK_SECONDS
            } else if self.guest {
                password::guest_accept_timeout_secs()
            } else {
                self.policy_countdown
            },
            guest_auto_accept: !self.rights_asking && (!self.guest || password::guest_auto_accept()),
            countdown_by_policy: self.rights_asking || (!self.guest && self.policy_countdown > 0),
            rights_locked: self.session_rights.map(|r| r.taken_away()).unwrap_or_default(),
            technician: self.technician.clone(),
        }
    }

    fn send_avatar_identity_to_cm(&self) {
        #[cfg(not(target_os = "ios"))]
        {
        let avatar_token = self.lr.avatar_token.clone();
        if !avatar_token.is_empty() {
            let id = self.inner.id();
            let tx = self.tx_to_cm.clone();
            tokio::spawn(async move {
                if let Some(identity) = crate::dashboard::fetch_avatar_identity(&avatar_token).await {
                    if identity.verified {
                        super::session_people::set_verified(id, &identity.display_name, &identity.org_name);
                    }
                    tx.send(ipc::Data::TechIdentity {
                        id,
                        verified: identity.verified,
                        display_name: identity.display_name,
                        org_name: identity.org_name,
                        png: identity.png,
                    })
                    .ok();
                }
            });
        }
        }
    }

    #[inline]
    fn send_to_cm(&mut self, data: ipc::Data) {
        if let Err(err) = self.tx_to_cm.send(data) {
            log::error!("Failed to send data to connection manager: {:?}", err);
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn local_fs_tx(&mut self) -> &mpsc::UnboundedSender<ipc::FS> {
        if self.fs_local_tx.is_none() {
            let (tx, mut rx) = mpsc::unbounded_channel::<ipc::FS>();
            let tx_from_cm = self.fs_reply_tx.clone();
            let backlog = self.fs_write_backlog.clone();
            tokio::spawn(async move {
                let mut write_jobs: Vec<hbb_common::fs::TransferJob> = Vec::new();
                while let Some(fs) = rx.recv().await {
                    let written = match &fs {
                        ipc::FS::WriteBlock { data, .. } => data.len(),
                        _ => 0,
                    };
                    crate::ui_cm_interface::handle_fs(fs, &mut write_jobs, &tx_from_cm, None).await;
                    if written > 0 {
                        backlog.fetch_sub(written, Ordering::SeqCst);
                    }
                }
            });
            self.fs_local_tx = Some(tx);
        }
        self.fs_local_tx.as_ref().unwrap()
    }

    fn usb_offered(&self) -> bool {
        #[cfg(windows)]
        {
            self.is_remote()
                && !self.is_bound_to_agent()
                && Connection::permission(crate::usb_share::OPTION)
                && self.rights_allow("usb")
                && crate::usb_share::host_ready()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[cfg(windows)]
    fn usb_rights(&self) -> Option<crate::usb_share::usbip::ClassRights> {
        (self.authorized && self.usb_offered()).then(|| crate::usb_share::usbip::ClassRights {
            input: self.peer_keyboard_enabled() && self.rights_allow("keyboard"),
            storage: self.file_transfer_allowed() && self.rights_allow("file"),
            network: Connection::permission("enable-tunnel") && self.rights_allow("tunnel"),
        })
    }

    #[cfg(windows)]
    fn usb_recheck(&mut self) {
        if self.usb.is_active() {
            let rights = self.usb_rights();
            self.usb.recheck(rights);
        }
    }

    fn file_transfer_allowed(&self) -> bool {
        self.file && Connection::permission(keys::OPTION_ENABLE_FILE_TRANSFER)
    }

    async fn close_file_transfer_denied(&mut self) {
        self.read_jobs.clear();
        self.send_close_reason_no_retry("No permission of file transfer").await;
        self.on_close("file transfer permission removed", false).await;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn fs_changes_blocked(&mut self) -> bool {
        *self.fs_prelogin.get_or_insert_with(crate::platform::is_prelogin)
            && !is_headless_server()
            && !Connection::permission(keys::OPTION_ENABLE_TERMINAL)
    }

    #[inline]
    fn send_fs(&mut self, data: ipc::FS) {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            log::warn!("#{} the shared host does no file work itself", self.inner.id());
            return;
        }
        #[cfg(windows)]
        if self.files_routed {
            self.send_to_cm(ipc::Data::FS(data));
            return;
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if *self.fs_prelogin.get_or_insert_with(crate::platform::is_prelogin) {
            let _ = self.local_fs_tx().send(data);
            return;
        }
        self.send_to_cm(ipc::Data::FS(data));
    }

    async fn send_login_error<T: std::string::ToString>(&mut self, err: T) {
        let mut msg_out = Message::new();
        let mut res = LoginResponse::new();
        res.set_error(err.to_string());
        if err.to_string() == crate::client::REQUIRE_2FA {
            res.enable_trusted_devices = Self::enable_trusted_devices();
        }
        msg_out.set_login_response(res);
        if let Err(e) = self.send(msg_out).await {
            log::error!("Failed to send login error '{}': {:?}", err.to_string(), e);
        }
    }

    #[inline]
    pub fn send_block_input_error(
        s: &Sender,
        state: back_notification::BlockInputState,
        details: String,
    ) {
        let mut misc = Misc::new();
        let mut back_notification = BackNotification {
            details,
            ..Default::default()
        };
        back_notification.set_block_input_state(state);
        misc.set_back_notification(back_notification);
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        s.send((Instant::now(), Arc::new(msg_out))).ok();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn send_input(&self, msg: MessageInput) {
        let blocker = INPUT_BLOCKER_TX.lock().unwrap().upgrade();
        blocker.as_ref().unwrap_or(&self.tx_input).send(msg).ok();
    }

    fn is_bound_to_agent(&self) -> bool {
        #[cfg(windows)]
        return self.session_agent.is_some();
        #[cfg(target_os = "macos")]
        return crate::shared_mac::is_host();
        #[cfg(not(any(windows, target_os = "macos")))]
        return false;
    }

    #[inline]
    fn is_shared_mac_host() -> bool {
        #[cfg(target_os = "macos")]
        return crate::shared_mac::is_host();
        #[cfg(not(target_os = "macos"))]
        false
    }

    #[cfg(target_os = "macos")]
    fn shared_host_allows(msg: &Message) -> bool {
        match &msg.union {
            Some(message::Union::LoginRequest(_))
            | Some(message::Union::Auth2fa(_))
            | Some(message::Union::TestDelay(_))
            | Some(message::Union::MouseEvent(_))
            | Some(message::Union::PointerDeviceEvent(_))
            | Some(message::Union::KeyEvent(_))
            | Some(message::Union::Clipboard(_))
            | Some(message::Union::MultiClipboards(_))
            | Some(message::Union::Cliprdr(_))
            | Some(message::Union::ScreenshotRequest(_)) => true,
            Some(message::Union::Misc(misc)) => matches!(
                misc.union,
                Some(misc::Union::VideoReceived(_))
                    | Some(misc::Union::Option(_))
                    | Some(misc::Union::SwitchDisplay(_))
                    | Some(misc::Union::CaptureDisplays(_))
                    | Some(misc::Union::RefreshVideo(_))
                    | Some(misc::Union::RefreshVideoDisplay(_))
                    | Some(misc::Union::ClientRecordStatus(_))
                    | Some(misc::Union::RecordingFinished(_))
                    | Some(misc::Union::ChatMessage(_))
                    | Some(misc::Union::TogglePrivacyMode(_))
                    | Some(misc::Union::Annotation(_))
            ),
            _ => false,
        }
    }

    #[cfg(target_os = "macos")]
    fn asks_for_more_than_the_screen(lr: &LoginRequest) -> bool {
        let runs_as_the_user = matches!(
            lr.union,
            Some(login_request::Union::FileTransfer(_))
                | Some(login_request::Union::Terminal(_))
                | Some(login_request::Union::PortForward(_))
        );
        (lr.union.is_some() && !runs_as_the_user) || crate::desk::is_token(&lr.tokenex)
    }

    #[cfg(target_os = "macos")]
    fn shared_terminal_allows(msg: &Message) -> bool {
        matches!(
            msg.union,
            Some(message::Union::LoginRequest(_))
                | Some(message::Union::Auth2fa(_))
                | Some(message::Union::TestDelay(_))
                | Some(message::Union::TerminalAction(_))
        )
    }

    #[cfg(target_os = "macos")]
    fn shared_files_allow(msg: &Message) -> bool {
        matches!(
            msg.union,
            Some(message::Union::LoginRequest(_))
                | Some(message::Union::Auth2fa(_))
                | Some(message::Union::TestDelay(_))
                | Some(message::Union::FileAction(_))
                | Some(message::Union::FileResponse(_))
        )
    }

    #[cfg(target_os = "macos")]
    async fn bind_console_files(&mut self) -> Result<(), &'static str> {
        self.may_act_as_the_console_user()?;
        let link = super::shared_files::open(self.inner.id(), self.lr.version.clone()).await?;
        self.link_belongs_to_the_password_giver(link.uid)?;
        self.shared_files = Some(link);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn bind_console_terminal(&mut self) -> Result<(), &'static str> {
        self.may_act_as_the_console_user()?;
        let link = super::shared_terminal::open(self.inner.id(), self.terminal_service_id.clone()).await?;
        self.link_belongs_to_the_password_giver(link.uid)?;
        self.shared_terminal = Some(link);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn bind_console_tunnel(&mut self) -> Result<(), &'static str> {
        self.may_act_as_the_console_user()?;
        let console = crate::shared_mac::console_uid();
        let person = console.filter(|uid| crate::shared_mac::is_person(*uid));
        match person {
            Some(uid) => self.link_belongs_to_the_password_giver(uid)?,
            None if self.one_time_password_of.is_some() => {
                log::info!("#{} refused: the person who gave the one-time password left", self.inner.id());
                return Err(self.console_owner_left());
            }
            None => {}
        }
        self.tunnel_dial_as = person;
        self.tunnel_console = console;
        log::info!("#{} the tunnel dials as user {}", self.inner.id(), person.unwrap_or(0));
        Ok(())
    }

    fn tunnel_lost_its_person(&self) -> bool {
        #[cfg(target_os = "macos")]
        return Self::is_shared_mac_host() && crate::shared_mac::console_uid() != self.tunnel_console;
        #[cfg(not(target_os = "macos"))]
        false
    }

    #[cfg(target_os = "macos")]
    fn may_act_as_the_console_user(&self) -> Result<(), &'static str> {
        if self.guest || self.desk_link_accepted {
            log::info!("#{} refused: the shared host takes a plain password sign-in to act as a user", self.inner.id());
            return Err("Not available");
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn link_belongs_to_the_password_giver(&self, uid: u32) -> Result<(), &'static str> {
        if self.one_time_password_of.map_or(false, |owner| owner != uid) {
            log::info!("#{} refused: the one-time password was for another user of this Mac", self.inner.id());
            return Err(self.console_owner_left());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn forward_to_user_terminal(&mut self, action: TerminalAction) -> bool {
        let Some(link) = &self.shared_terminal else {
            return true;
        };
        let mut msg = Message::new();
        msg.set_terminal_action(action);
        if link.forward(&msg).await {
            return true;
        }
        self.on_close("the terminal link of the signed-in user ended", false).await;
        false
    }

    #[cfg(target_os = "macos")]
    async fn forward_to_user_files(&mut self, msg: Message) -> bool {
        let Some(link) = &self.shared_files else {
            return true;
        };
        if link.forward(&msg).await {
            return true;
        }
        self.on_close("the file link of the signed-in user ended", false).await;
        false
    }

    #[cfg(target_os = "macos")]
    fn log_shared_file_action(&mut self, fa: &FileAction) {
        match &fa.union {
            Some(file_action::Union::Send(s)) => {
                if self.shared_downloads.len() >= MAX_SHARED_DOWNLOADS_LISTED {
                    self.shared_downloads.clear();
                }
                self.shared_downloads.insert(s.id, s.path.clone());
                self.file_transferred = true;
            }
            Some(file_action::Union::Receive(r)) => {
                crate::dashboard::log_file_transfer(
                    "upload",
                    &r.path,
                    r.files.iter().map(|f| (f.name.clone(), f.size as i64)).collect(),
                    self.lr.my_name.clone(),
                );
                self.file_transferred = true;
            }
            _ => {}
        }
    }

    #[cfg(target_os = "macos")]
    fn note_shared_download(&mut self, reply: &Message) {
        let Some((id, files)) = super::shared_files::listed_download(reply) else {
            return;
        };
        if let Some(path) = self.shared_downloads.remove(&id) {
            crate::dashboard::log_file_transfer("download", &path, files, self.lr.my_name.clone());
        }
    }

    #[cfg(target_os = "macos")]
    fn shared_host_refuses(lr: &LoginRequest) -> bool {
        Self::asks_for_more_than_the_screen(lr)
            || Self::nobody_can_let_in(
                Self::click_approval_required(),
                password::approve_mode(),
                Self::shared_host_has_a_password(),
                crate::shared_mac::person_at_console().is_some(),
            )
    }

    #[cfg(target_os = "macos")]
    fn nobody_can_let_in(click_required: bool, mode: ApproveMode, has_password: bool, person: bool) -> bool {
        match (click_required, mode) {
            (true, _) => !person,
            (false, ApproveMode::Both) => !has_password && !person,
            (false, _) => !has_password,
        }
    }

    #[cfg(target_os = "macos")]
    fn shared_host_has_a_password() -> bool {
        (password::permanent_enabled() && crate::shared_mac::admin_password_is_set())
            || crate::shared_mac::one_time_password().is_some()
    }

    #[cfg(target_os = "macos")]
    fn console_owner_left(&self) -> &'static str {
        if self.accepted_at_console {
            ACCEPTER_LEFT
        } else {
            PASSWORD_GIVER_LEFT
        }
    }

    #[cfg(target_os = "macos")]
    fn one_time_password_is_over(&self) -> bool {
        self.one_time_password_of.is_some() && self.one_time_password_of != crate::shared_mac::console_uid()
    }

    #[cfg(target_os = "macos")]
    fn forward_to_capture(&self, msg: Message) {
        if let Some(link) = &self.capture {
            link.forward(msg);
        }
    }

    #[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
    fn shared_file_clipboard(&self) -> bool {
        self.clipboard_enabled()
            && self.file_transfer_enabled()
            && self.lr.cross_platform_file_clipboard
            && crate::get_builtin_option(keys::OPTION_ONE_WAY_FILE_TRANSFER) != "Y"
    }

    #[cfg(all(target_os = "macos", not(feature = "unix-file-copy-paste")))]
    fn shared_file_clipboard(&self) -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    fn sync_capture_services(&self) {
        let Some(link) = &self.capture else {
            return;
        };
        link.services.set(self.can_sub_clipboard_service(), self.audio_enabled(), self.shared_file_clipboard());
        let uid = link.console_user_it_shows().unwrap_or(0);
        for msg in link.services.for_capture(uid) {
            self.forward_to_capture(msg);
        }
    }

    #[cfg(target_os = "macos")]
    fn handle_shared_host_message(&mut self, msg: &Message) -> bool {
        match &msg.union {
            Some(message::Union::ScreenshotRequest(request)) => {
                if self.capture.as_ref().map_or(false, |link| link.record) {
                    let mut response = ScreenshotResponse::new();
                    response.sid = request.sid.clone();
                    response.msg = "Failed to take screenshot, please try again later.".to_owned();
                    let mut msg_out = Message::new();
                    msg_out.set_screenshot_response(response);
                    self.inner.send(Arc::new(msg_out));
                } else {
                    self.forward_to_capture(msg.clone());
                }
                return true;
            }
            Some(message::Union::Clipboard(_)) | Some(message::Union::MultiClipboards(_)) => {
                if self.clipboard && self.is_authed_remote_conn() {
                    self.forward_to_capture(msg.clone());
                }
                return true;
            }
            Some(message::Union::Cliprdr(_)) => {
                if self.is_authed_remote_conn() {
                    self.forward_to_capture(msg.clone());
                }
                return true;
            }
            _ => {}
        }
        let Some(message::Union::Misc(misc)) = &msg.union else {
            return false;
        };
        match &misc.union {
            Some(misc::Union::Option(o)) => {
                self.apply_bound_option_flags(o);
                self.sync_capture_services();
                self.forward_view_options_to_capture(o);
                true
            }
            Some(misc::Union::ClientRecordStatus(_)) => {
                self.forward_to_capture(msg.clone());
                true
            }
            Some(misc::Union::SwitchDisplay(s)) => {
                self.display_idx = s.display.max(0) as usize;
                if let Some(link) = &self.capture {
                    let mut view = link.view.lock().unwrap();
                    view.display = self.display_idx;
                    view.all_shown = vec![s.display.max(0)];
                }
                self.forward_to_capture(msg.clone());
                true
            }
            Some(misc::Union::CaptureDisplays(wanted)) => {
                if let Some(link) = &self.capture {
                    link.view.lock().unwrap().remember_shown(wanted);
                }
                self.forward_to_capture(msg.clone());
                true
            }
            Some(misc::Union::RefreshVideo(_)) | Some(misc::Union::RefreshVideoDisplay(_)) => {
                self.forward_to_capture(msg.clone());
                true
            }
            Some(misc::Union::TogglePrivacyMode(t)) => {
                self.toggle_shared_privacy(t, msg);
                true
            }
            Some(misc::Union::Annotation(a)) => {
                self.draw_on_shared_screen(a);
                true
            }
            _ => false,
        }
    }

    #[cfg(target_os = "macos")]
    fn draw_on_shared_screen(&self, a: &Annotation) {
        let turning_off = matches!(a.union, Some(annotation::Union::Active(false)));
        if !self.is_authed_remote_conn() || (!self.keyboard && !turning_off) {
            return;
        }
        let Some(link) = &self.capture else {
            return;
        };
        if let Some(annotation::Union::Active(on)) = a.union {
            link.view.lock().unwrap().drawing = on;
        }
        if !link.console_user_it_shows().map_or(false, crate::shared_mac::is_person) {
            return;
        }
        let mut mapped = a.clone();
        if let Some(annotation::Union::Shape(s)) = mapped.union.as_mut() {
            self.retina.map_shape(s, self.display_idx);
        }
        let mut misc = Misc::new();
        misc.set_annotation(mapped);
        let mut msg = Message::new();
        msg.set_misc(misc);
        self.forward_to_capture(msg);
    }

    #[cfg(target_os = "macos")]
    fn toggle_shared_privacy(&mut self, t: &TogglePrivacyMode, msg: &Message) {
        if !self.is_authed_remote_conn() || (t.on && !self.keyboard) {
            return;
        }
        let shows_a_person = self
            .capture
            .as_ref()
            .and_then(|link| link.console_user_it_shows())
            .map_or(false, crate::shared_mac::is_person);
        if t.on && !shows_a_person {
            self.inner.send(Arc::new(crate::common::make_privacy_mode_msg_with_details(
                back_notification::PrivacyModeState::PrvOnFailed,
                PRIVACY_NEEDS_A_PERSON.to_owned(),
                t.impl_key.clone(),
            )));
            return;
        }
        self.forward_to_capture(msg.clone());
    }

    #[cfg(target_os = "macos")]
    fn additions_for(additions: &str, console: Option<u32>) -> String {
        let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str::<serde_json::Value>(additions) else {
            return additions.to_owned();
        };
        if console.map_or(false, crate::shared_mac::is_person) {
            map.insert("bound_session_tools".into(), json!(SHARED_HOST_TOOLS));
        } else {
            map.remove("bound_session_tools");
        }
        serde_json::to_string(&map).unwrap_or_else(|_| additions.to_owned())
    }

    #[cfg(target_os = "macos")]
    fn privacy_answer_state(msg: &Message) -> Option<back_notification::PrivacyModeState> {
        use back_notification::PrivacyModeState::*;
        let Some(message::Union::Misc(misc)) = &msg.union else {
            return None;
        };
        let Some(misc::Union::BackNotification(notification)) = &misc.union else {
            return None;
        };
        let Some(back_notification::Union::PrivacyModeState(state)) = &notification.union else {
            return None;
        };
        state.enum_value().ok().filter(|state| {
            matches!(
                state,
                PrvNotSupported
                    | PrvOnSucceeded
                    | PrvOnFailed
                    | PrvOnFailedPlugin
                    | PrvOffSucceeded
                    | PrvOffFailed
                    | PrvOffByPeer
                    | PrvOffUnknown
            )
        })
    }

    #[cfg(target_os = "macos")]
    fn note_privacy_answer(conn_id: i32, msg: &Message) {
        use back_notification::PrivacyModeState::*;
        match Self::privacy_answer_state(msg) {
            Some(PrvOnSucceeded) => crate::shared_mac::privacy_turned_on_by(conn_id),
            Some(PrvOffFailed) | None => {}
            Some(_) => {
                crate::shared_mac::privacy_left_by(conn_id);
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn forward_view_options_to_capture(&self, o: &OptionMessage) {
        let mut view = OptionMessage {
            image_quality: o.image_quality,
            custom_image_quality: o.custom_image_quality,
            custom_fps: o.custom_fps,
            supported_decoding: o.supported_decoding.clone(),
            ..Default::default()
        };
        if let Some(decoding) = view.supported_decoding.as_mut() {
            self.clamp_decoding(decoding);
        }
        if view == OptionMessage::default() {
            return;
        }
        if let Some(link) = &self.capture {
            link.view.lock().unwrap().remember(&view);
        }
        let mut misc = Misc::new();
        misc.set_option(view);
        let mut msg = Message::new();
        msg.set_misc(misc);
        self.forward_to_capture(msg);
    }

    #[cfg(target_os = "macos")]
    fn capture_encoding_of(pi: &PeerInfo) -> Option<SupportedEncoding> {
        let encoding = pi.encoding.as_ref()?;
        Some(SupportedEncoding {
            h264: encoding.h264,
            h265: encoding.h265,
            vp8: encoding.vp8,
            i444: encoding.i444.clone(),
            ..Default::default()
        })
    }

    #[cfg(target_os = "macos")]
    fn capture_displays_of(pi: &PeerInfo) -> Vec<DisplayInfo> {
        pi.displays
            .iter()
            .take(MAX_CAPTURE_DISPLAYS)
            .map(|d| DisplayInfo {
                x: d.x,
                y: d.y,
                width: d.width,
                height: d.height,
                name: d.name.chars().take(MAX_CAPTURE_DISPLAY_NAME).collect(),
                online: d.online,
                cursor_embedded: d.cursor_embedded,
                scale: d.scale,
                ..Default::default()
            })
            .filter(|d| d.width > 0 && d.height > 0)
            .collect()
    }

    #[cfg(target_os = "macos")]
    fn is_capture_kind(msg: &Message) -> bool {
        match &msg.union {
            Some(message::Union::VideoFrame(_))
            | Some(message::Union::CursorData(_))
            | Some(message::Union::CursorId(_))
            | Some(message::Union::CursorPosition(_))
            | Some(message::Union::ScreenshotResponse(_))
            | Some(message::Union::PeerInfo(_))
            | Some(message::Union::Clipboard(_))
            | Some(message::Union::MultiClipboards(_))
            | Some(message::Union::Cliprdr(_))
            | Some(message::Union::AudioFrame(_)) => true,
            Some(message::Union::Misc(misc)) => match &misc.union {
                Some(misc::Union::SwitchDisplay(_))
                | Some(misc::Union::FollowCurrentDisplay(_))
                | Some(misc::Union::AudioFormat(_)) => true,
                Some(misc::Union::BackNotification(_)) => Self::privacy_answer_state(msg).is_some(),
                _ => false,
            },
            _ => false,
        }
    }

    #[cfg(target_os = "macos")]
    fn capture_may_send(msg: Message, additions: &str, services: &CaptureServices, uid: u32) -> Option<Message> {
        if !Self::is_capture_kind(&msg) || !services.allow(&msg, uid) {
            return None;
        }
        match &msg.union {
            Some(message::Union::PeerInfo(pi)) => {
                let mut layout = Message::new();
                layout.set_peer_info(PeerInfo {
                    displays: Self::capture_displays_of(pi),
                    platform_additions: Self::additions_for(additions, Some(uid)),
                    ..Default::default()
                });
                Some(layout)
            }
            _ => Some(msg),
        }
    }

    #[cfg(target_os = "macos")]
    async fn bind_console_capture(&mut self) -> Result<Vec<DisplayInfo>, &'static str> {
        let conn_id = self.inner.id();
        if self.guest || self.desk_link_accepted {
            log::info!("#{} refused: the shared host takes a plain password sign-in", conn_id);
            return Err("Not available");
        }
        let Some(seat) = CaptureSeat::take() else {
            log::info!("#{} refused: another session already follows the console", conn_id);
            return Err(SESSION_TAKEN);
        };
        let mut claimed = None;
        for _ in 0..CAPTURE_CLAIM_TRIES {
            claimed = crate::shared_mac::claim_console_capture().await;
            if claimed.is_some() {
                break;
            }
            tokio::time::sleep(CAPTURE_CLAIM_PAUSE).await;
        }
        let Some((uid, capture)) = claimed else {
            log::info!("#{} no capture process is free for the console", conn_id);
            return Err(NO_CONSOLE_SCREEN);
        };
        if self.one_time_password_of.map_or(false, |owner| owner != uid) {
            log::info!("#{} refused: the one-time password was for another user of this Mac", conn_id);
            return Err(self.console_owner_left());
        }
        let record = recording_forced_or_enabled();
        let PendingOpen { uid, conn, displays, encoding } =
            CaptureRelay::layout_of(conn_id, &self.lr.my_id, &self.lr.my_name, uid, record, capture)
                .await?;
        let (tx, rx) = mpsc::channel(CAPTURE_QUEUE);
        let mut link = CaptureLink::new(uid, tx, seat);
        link.record = record;
        link.encoding = encoding;
        self.capture = Some(link);
        self.pending_capture = Some(PendingCapture {
            uid,
            conn,
            displays: displays.clone(),
            rx,
        });
        if let Some(o) = self.options_in_login.take() {
            self.apply_bound_option_flags(&o);
            self.forward_view_options_to_capture(&o);
        }
        self.sync_capture_services();
        log::info!("#{} bound to the capture process of user {} ({} displays)", conn_id, uid, displays.len());
        Ok(displays)
    }

    #[cfg(target_os = "macos")]
    fn from_shared_window(&mut self, data: ipc::Data) -> Option<ipc::Data> {
        if let ipc::Data::SessionAgent(ipc::DataSessionAgent::WindowAccepted { uid }) = data {
            if !self.shared_click_counts(uid) {
                return None;
            }
            self.one_time_password_of = Some(uid);
            self.accepted_at_console = true;
            return Some(ipc::Data::Authorize);
        }
        let allowed = match &data {
            ipc::Data::SwitchPermission { name, enabled: true } => self.shared_window_may_turn_on(name),
            ipc::Data::SwitchPermission { name, enabled: false } => super::shared_window::SWITCHES.contains(&name.as_str()),
            ipc::Data::Close | ipc::Data::ChatMessage { .. } => true,
            _ => false,
        };
        allowed.then_some(data)
    }

    #[cfg(target_os = "macos")]
    fn shared_click_counts(&self, uid: u32) -> bool {
        crate::shared_mac::person_at_console() == Some(uid)
            && self.one_time_password_of.map_or(true, |owner| owner == uid)
            && !self.tfa_prompt_open
            && self.shared_click_could_let_in()
            && !Self::soon_after_a_viewer_click(get_time(), CLICK_TIME.load(Ordering::SeqCst))
    }

    #[cfg(target_os = "macos")]
    fn soon_after_a_viewer_click(now: i64, viewer_click: i64) -> bool {
        now.saturating_sub(viewer_click) < SHARED_ACCEPT_AFTER_VIEWER_CLICK_MS
    }

    #[cfg(target_os = "macos")]
    fn show_window_the_session(&mut self) {
        if self.authorized {
            self.refresh_rights_in_cm();
        } else if self.shared_click_could_let_in() {
            let login = self.cm_login_data(
                self.lr.my_id.clone(),
                self.lr.my_name.clone(),
                self.lr.avatar_image.clone(),
                false,
            );
            self.send_to_cm(login);
        }
    }

    #[cfg(target_os = "macos")]
    fn start_shared_window(&mut self) {
        if let Some(p) = self.start_cm_ipc_para.take() {
            tokio::spawn(super::shared_window::serve_session(
                p.rx_to_cm,
                p.tx_from_cm,
                self.inner.id(),
                password::hide_cm(),
            ));
        }
    }

    #[cfg(target_os = "macos")]
    fn shared_click_could_let_in(&self) -> bool {
        Self::click_may_let_in(
            self.authorized,
            Self::click_approval_required(),
            password::approve_mode(),
            self.stream.is_secured(),
            self.approval_deadline.is_some() || self.rights_asking,
        )
    }

    #[cfg(target_os = "macos")]
    fn click_may_let_in(authorized: bool, click_required: bool, mode: ApproveMode, secured: bool, waiting: bool) -> bool {
        !authorized && (click_required || mode != ApproveMode::Password || !secured || waiting)
    }

    #[cfg(target_os = "macos")]
    fn shared_window_may_turn_on(&self, name: &str) -> bool {
        super::shared_window::SWITCHES.contains(&name)
            && permission_option(name).map_or(false, Self::permission)
            && self.rights_allow(name)
    }

    #[cfg(target_os = "macos")]
    fn screen_only_notices() -> Vec<Message> {
        [
            Permission::Restart,
            Permission::BlockInput,
            Permission::Camera,
        ]
        .into_iter()
        .map(|permission| {
            let mut misc = Misc::new();
            misc.set_permission_info(PermissionInfo {
                permission: permission.into(),
                enabled: false,
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_misc(misc);
            msg
        })
        .collect()
    }

    #[cfg(target_os = "macos")]
    fn display_the_capture_switched_to(msg: &Message) -> Option<usize> {
        let Some(message::Union::Misc(misc)) = &msg.union else {
            return None;
        };
        let Some(misc::Union::SwitchDisplay(s)) = &misc.union else {
            return None;
        };
        usize::try_from(s.display).ok().filter(|display| *display < MAX_CAPTURE_DISPLAYS)
    }

    #[cfg(target_os = "macos")]
    fn viewer_shows_host_notices(platform: &str) -> bool {
        use hbb_common::whoami::Platform;
        [Platform::Windows, Platform::MacOS, Platform::Linux]
            .iter()
            .any(|desktop| desktop.to_string() == platform)
    }

    #[cfg(target_os = "macos")]
    fn start_capture_relay(&mut self) {
        let Some(pending) = self.pending_capture.take() else {
            return;
        };
        let Some(link) = self.capture.as_ref() else {
            return;
        };
        self.auto_disconnect_timer = Self::get_auto_disconenct_timer();
        let mut relay = CaptureRelay {
            conn_id: self.inner.id(),
            technician_id: self.lr.my_id.clone(),
            technician_name: self.lr.my_name.clone(),
            record: link.record,
            inner: self.inner.clone(),
            flow: link.flow.clone(),
            bound: link.bound.clone(),
            input_open: link.input_open.clone(),
            view: link.view.clone(),
            services: link.services.clone(),
            additions: link.additions.clone(),
            viewer_shows_notices: Self::viewer_shows_host_notices(&self.lr.my_platform),
            notice_shown: AtomicBool::new(false),
            gap_started: None,
            only_shows: self.one_time_password_of,
        };
        for msg in Self::screen_only_notices() {
            relay.inner.send(Arc::new(msg));
        }
        for msg in relay.layout_for_viewer(pending.uid, &pending.displays, 0).into_iter().take(1) {
            relay.flow.note_queued();
            relay.inner.send(Arc::new(msg));
        }
        tokio::spawn(relay.run(pending));
    }

    #[cfg(windows)]
    fn may_bind_session_agent(&self) -> bool {
        crate::platform::multi_session_enabled()
            && crate::platform::is_installed()
            && crate::platform::is_share_rdp()
            && self.password_login
            && !Self::click_approval_required()
            && !self.guest
            && self.policy_countdown == 0
            && !self.session_rights.map_or(false, |r| r.ask_first)
            && self.session_agent.is_none()
            && self.file_transfer.is_none()
            && !self.view_camera
            && !self.terminal
            && recording_ready_if_needed()
    }

    #[cfg(windows)]
    fn allowed_before_session_pick(msg: &Message) -> bool {
        matches!(
            &msg.union,
            Some(message::Union::Misc(misc)) if matches!(misc.union, Some(misc::Union::SelectedSid(_)))
        )
    }

    #[cfg(windows)]
    fn bound_session_allows(msg: &Message) -> bool {
        match &msg.union {
            Some(message::Union::MouseEvent(_))
            | Some(message::Union::PointerDeviceEvent(_))
            | Some(message::Union::KeyEvent(_))
            | Some(message::Union::TestDelay(_))
            | Some(message::Union::Clipboard(_))
            | Some(message::Union::MultiClipboards(_))
            | Some(message::Union::Cliprdr(_))
            | Some(message::Union::ScreenshotRequest(_)) => true,
            Some(message::Union::Misc(misc)) => matches!(
                misc.union,
                Some(misc::Union::ChatMessage(_))
                    | Some(misc::Union::VideoReceived(_))
                    | Some(misc::Union::Option(_))
                    | Some(misc::Union::SwitchDisplay(_))
                    | Some(misc::Union::CaptureDisplays(_))
                    | Some(misc::Union::RefreshVideo(_))
                    | Some(misc::Union::RefreshVideoDisplay(_))
                    | Some(misc::Union::ClientRecordStatus(_))
            ),
            _ => false,
        }
    }

    #[cfg(windows)]
    fn handle_bound_message(&mut self, msg: &Message) -> bool {
        match &msg.union {
            Some(message::Union::Clipboard(_)) | Some(message::Union::MultiClipboards(_)) => {
                if self.clipboard && self.is_authed_remote_conn() {
                    if let Some(link) = &self.session_agent {
                        link.forward(msg.clone());
                    }
                }
                true
            }
            Some(message::Union::Cliprdr(c)) => {
                if let Some(clip) = msg_2_clip(c.clone()) {
                    self.send_to_cm(ipc::Data::ClipboardFile(clip));
                }
                true
            }
            Some(message::Union::ScreenshotRequest(_)) => {
                if let Some(link) = &self.session_agent {
                    link.forward(msg.clone());
                }
                true
            }
            Some(message::Union::Misc(misc)) => match &misc.union {
                Some(misc::Union::Option(o)) => {
                    self.apply_bound_option_flags(o);
                    self.sync_bound_services();
                    self.forward_view_options(o);
                    true
                }
                Some(misc::Union::SwitchDisplay(_))
                | Some(misc::Union::CaptureDisplays(_))
                | Some(misc::Union::RefreshVideo(_))
                | Some(misc::Union::RefreshVideoDisplay(_))
                | Some(misc::Union::ClientRecordStatus(_)) => {
                    if let Some(link) = &self.session_agent {
                        link.forward(msg.clone());
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn apply_bound_option_flags(&mut self, o: &OptionMessage) {
        if let Ok(q) = o.disable_clipboard.enum_value() {
            if q != BoolOption::NotSet {
                self.disable_clipboard = q == BoolOption::Yes;
            }
        }
        if let Ok(q) = o.disable_keyboard.enum_value() {
            if q != BoolOption::NotSet {
                self.disable_keyboard = q == BoolOption::Yes;
            }
        }
        if let Ok(q) = o.disable_audio.enum_value() {
            if q != BoolOption::NotSet {
                self.disable_audio = q == BoolOption::Yes;
            }
        }
        if let Ok(q) = o.enable_file_transfer.enum_value() {
            if q != BoolOption::NotSet {
                self.enable_file_transfer = q == BoolOption::Yes;
                #[cfg(windows)]
                self.send_to_cm(ipc::Data::ClipboardFileEnabled(self.file_transfer_enabled()));
            }
        }
    }

    #[cfg(windows)]
    fn forward_view_options(&self, o: &OptionMessage) {
        let Some(link) = &self.session_agent else {
            return;
        };
        let mut view = OptionMessage {
            image_quality: o.image_quality,
            custom_image_quality: o.custom_image_quality,
            custom_fps: o.custom_fps,
            supported_decoding: o.supported_decoding.clone(),
            ..Default::default()
        };
        if let Some(decoding) = view.supported_decoding.as_mut() {
            self.clamp_decoding(decoding);
        }
        if view == OptionMessage::default() {
            return;
        }
        let mut misc = Misc::new();
        misc.set_option(view);
        let mut msg = Message::new();
        msg.set_misc(misc);
        link.forward(msg);
    }

    #[cfg(windows)]
    fn sync_bound_services(&self) {
        let Some(link) = &self.session_agent else {
            return;
        };
        let clipboard = self.can_sub_clipboard_service();
        let audio = self.audio && !self.disable_audio;
        link.clipboard.store(clipboard, Ordering::SeqCst);
        link.audio.store(audio, Ordering::SeqCst);
        for (permission, enabled) in [(Permission::Clipboard, clipboard), (Permission::Audio, audio)] {
            let mut misc = Misc::new();
            misc.set_permission_info(PermissionInfo {
                permission: permission.into(),
                enabled,
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_misc(misc);
            link.forward(msg);
        }
    }

    #[cfg(windows)]
    fn bound_cm_allows(data: &ipc::Data) -> bool {
        matches!(
            data,
            ipc::Data::Close
                | ipc::Data::CloseWithReason(_)
                | ipc::Data::CmErr(_)
                | ipc::Data::ChatMessage { .. }
                | ipc::Data::SwitchPermission { .. }
                | ipc::Data::SessionIssue(_)
                | ipc::Data::ClipboardFile(_)
        )
    }

    #[cfg(windows)]
    fn agent_may_send(msg: &Message, clipboard: bool, audio: bool) -> bool {
        match &msg.union {
            Some(message::Union::Clipboard(_)) | Some(message::Union::MultiClipboards(_)) => clipboard,
            Some(message::Union::AudioFrame(_)) => audio,
            Some(message::Union::VideoFrame(_))
            | Some(message::Union::CursorData(_))
            | Some(message::Union::CursorId(_))
            | Some(message::Union::CursorPosition(_))
            | Some(message::Union::PeerInfo(_))
            | Some(message::Union::ScreenshotResponse(_)) => true,
            Some(message::Union::Misc(misc)) => match misc.union {
                Some(misc::Union::SwitchDisplay(_)) | Some(misc::Union::FollowCurrentDisplay(_)) => true,
                Some(misc::Union::AudioFormat(_)) => audio,
                _ => false,
            },
            _ => false,
        }
    }

    #[cfg(windows)]
    fn bind_session_agent(&mut self, sid: u32, bound: BoundSession, window_open: bool) {
        if let Some(server) = self.server.upgrade() {
            server.write().unwrap().unsubscribe_all(self.inner.id());
        }
        self.auto_disconnect_timer = Self::get_auto_disconenct_timer();
        scrap::codec::Encoder::update(scrap::codec::EncodingUpdate::Remove(self.inner.id()));
        video_service::VIDEO_QOS
            .lock()
            .unwrap()
            .on_connection_close(self.inner.id());
        let (tx, mut rx) = mpsc::unbounded_channel::<hbb_common::bytes::Bytes>();
        let clipboard = Arc::new(AtomicBool::new(false));
        let clipboard_live = clipboard.clone();
        let audio = Arc::new(AtomicBool::new(false));
        let audio_live = audio.clone();
        let (cm_ready_tx, cm_ready_rx) = tokio::sync::oneshot::channel::<()>();
        let mut inner = self.inner.clone();
        let window = self.cm_tx_from.clone();
        let conn_id = inner.id();
        let technician_id = self.lr.my_id.clone();
        let technician_name = self.lr.my_name.clone();
        let record = recording_forced_or_enabled();
        tokio::spawn(async move {
            let _bound = bound;
            match ipc::connect(1000, crate::POSTFIX_SERVICE).await {
                Ok(mut service) => {
                    if let Err(e) = service
                        .send(&ipc::Data::SessionAgent(ipc::DataSessionAgent::Start(sid)))
                        .await
                    {
                        log::error!("#{} could not ask for a session agent: {}", conn_id, e);
                        close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
                        return;
                    }
                }
                Err(e) => {
                    log::error!("#{} could not reach the service: {}", conn_id, e);
                    close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
                    return;
                }
            }
            let started = std::time::Instant::now();
            let mut agent = loop {
                match ipc::connect_session_agent(1000, sid).await {
                    Ok(agent) => break agent,
                    Err(e) if started.elapsed() > std::time::Duration::from_secs(15) => {
                        log::error!("#{} could not reach the session agent for {}: {}", conn_id, sid, e);
                        close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
                        return;
                    }
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(300)).await,
                }
            };
            match agent.next_timeout(5000).await {
                Ok(Some(ipc::Data::SessionAgent(ipc::DataSessionAgent::Hello { sid: agent_sid, .. })))
                    if agent_sid == sid => {}
                _ => {
                    log::error!("#{} session agent for {} did not say hello", conn_id, sid);
                    close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
                    return;
                }
            }
            if !matches!(
                tokio::time::timeout(std::time::Duration::from_secs(15), cm_ready_rx).await,
                Ok(Ok(()))
            ) {
                log::error!("#{} the connection window in session {} did not open", conn_id, sid);
                close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
                return;
            }
            if agent
                .send(&ipc::Data::SessionAgent(ipc::DataSessionAgent::Bind {
                    conn_id,
                    display: 0,
                    technician_id,
                    technician_name,
                    record,
                }))
                .await
                .is_err()
            {
                close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
                return;
            }
            log::info!("#{} bound to the session agent in session {}", conn_id, sid);
            let (mut video_frames, mut audio_frames) = (0u64, 0u64);
            loop {
                tokio::select! {
                    res = agent.next_raw() => match res {
                        Ok(raw) => {
                            if let Ok(msg) = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&raw) {
                                if Connection::agent_may_send(
                                    &msg,
                                    clipboard_live.load(Ordering::SeqCst),
                                    audio_live.load(Ordering::SeqCst),
                                ) {
                                    match &msg.union {
                                        Some(message::Union::VideoFrame(_)) => video_frames += 1,
                                        Some(message::Union::AudioFrame(_)) => audio_frames += 1,
                                        _ => {}
                                    }
                                    inner.send(Arc::new(msg));
                                } else {
                                    log::debug!("#{} dropped an agent message the link does not carry", conn_id);
                                }
                            }
                        }
                        Err(_) => break,
                    },
                    bytes = rx.recv() => match bytes {
                        Some(bytes) => {
                            if agent.send_raw(bytes).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    },
                }
            }
            log::info!(
                "#{} session agent link for session {} ended after {} video and {} audio frames",
                conn_id,
                sid,
                video_frames,
                audio_frames
            );
            close_bound_client(&mut inner, &window, SESSION_AGENT_FAILED);
        });
        self.session_agent = Some(SessionAgentLink { tx, clipboard, audio });
        let new_window = if window_open {
            cm_ready_tx.send(()).ok();
            None
        } else {
            let (tx_to_cm, rx_to_cm) = mpsc::unbounded_channel::<ipc::Data>();
            self.tx_to_cm = tx_to_cm;
            let login = self.cm_login_data(
                self.lr.my_id.clone(),
                self.lr.my_name.clone(),
                self.lr.avatar_image.clone(),
                true,
            );
            self.send_to_cm(login);
            self.send_avatar_identity_to_cm();
            Some((rx_to_cm, cm_ready_tx))
        };
        if let Some(o) = self.options_in_login.take() {
            self.apply_bound_option_flags(&o);
            self.forward_view_options(&o);
        }
        self.sync_bound_services();
        if let Some((rx_to_cm, cm_ready_tx)) = new_window {
            tokio::spawn(start_session_cm_ipc(
                sid,
                rx_to_cm,
                self.cm_tx_from.clone(),
                cm_ready_tx,
                self.fs_write_backlog.clone(),
                true,
            ));
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn main_window_waits_for_login(&self) -> bool {
        #[cfg(windows)]
        return self.is_remote() && crate::platform::multi_session_enabled();
        #[cfg(not(windows))]
        return false;
    }

    #[cfg(windows)]
    fn may_ask_windows_user(&self) -> bool {
        crate::platform::multi_session_enabled()
            && crate::platform::is_installed()
            && crate::platform::is_share_rdp()
            && password::approve_mode() != ApproveMode::Password
            && self.lr.windows_user_approval
            && !self.cm_login_sent
            && self.is_remote()
            && self.require_2fa.is_none()
            && !self.guest
            && self.policy_countdown == 0
            && self.pending_invite_password_to_connect_to_inviter.is_none()
            && crate::platform::get_available_sessions(false).len() > 1
            && recording_ready_if_needed()
    }

    #[cfg(windows)]
    async fn ask_windows_user(&mut self, password_allowed: bool) {
        let user = self.lr.windows_user.trim().to_owned();
        if user.is_empty() {
            self.send_login_error(if password_allowed {
                crate::client::LOGIN_MSG_WINDOWS_USER_OR_PASSWORD
            } else {
                crate::client::LOGIN_MSG_WINDOWS_USER
            })
            .await;
            return;
        }
        if !self.windows_user_asked {
            self.windows_user_asked = true;
            let main_sid = crate::platform::get_current_process_session_id();
            match crate::platform::session_of_windows_user(&user) {
                Some(sid) if Some(sid) == main_sid => self.try_start_cm(
                    self.lr.my_id.clone(),
                    self.lr.my_name.clone(),
                    self.lr.avatar_image.clone(),
                    false,
                ),
                Some(sid) if !BoundSession::is_taken(sid) => self.open_asking_window(sid),
                _ => log::info!("#{} no window to ask for the named Windows user", self.inner.id()),
            }
        }
        self.send_login_error(crate::client::LOGIN_MSG_NO_PASSWORD_ACCESS).await;
    }

    #[cfg(windows)]
    fn open_asking_window(&mut self, sid: u32) {
        self.asked_session = Some(sid);
        self.start_cm_ipc_para = None;
        let (tx_to_cm, rx_to_cm) = mpsc::unbounded_channel::<ipc::Data>();
        self.tx_to_cm = tx_to_cm;
        let login = self.cm_login_data(
            self.lr.my_id.clone(),
            self.lr.my_name.clone(),
            self.lr.avatar_image.clone(),
            false,
        );
        self.send_to_cm(login);
        self.send_avatar_identity_to_cm();
        let (ready_tx, _ready_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(start_session_cm_ipc(
            sid,
            rx_to_cm,
            self.cm_tx_from.clone(),
            ready_tx,
            self.fs_write_backlog.clone(),
            false,
        ));
        log::info!("#{} asking the Windows user in session {}", self.inner.id(), sid);
    }

    #[cfg(windows)]
    async fn bind_asked_session(&mut self, sid: u32) -> bool {
        let bound = if crate::platform::multi_session_enabled()
            && crate::platform::is_share_rdp()
            && password::approve_mode() != ApproveMode::Password
            && self.asked_window_accepted
            && !self.guest
            && self.policy_countdown == 0
            && crate::platform::get_available_sessions(false).iter().any(|e| e.sid == sid)
            && recording_ready_if_needed()
        {
            BoundSession::claim(sid, self.inner.id(), &self.lr.my_id, false)
        } else {
            None
        };
        match bound {
            Some(bound) => {
                self.bind_session_agent(sid, bound, true);
                true
            }
            None => {
                log::info!("#{} could not bind the approved session {}", self.inner.id(), sid);
                self.send_close_reason_no_retry(SESSION_AGENT_FAILED).await;
                false
            }
        }
    }

    #[cfg(windows)]
    fn asking_window_allows(data: &ipc::Data) -> bool {
        matches!(
            data,
            ipc::Data::Authorize | ipc::Data::Close | ipc::Data::CloseWithReason(_)
        )
    }

    #[cfg(windows)]
    fn route_files_to_bound_session(&mut self) {
        if self.files_routed || self.cm_login_sent {
            return;
        }
        if !(self.password_login
            && !Self::click_approval_required()
            && !self.guest
            && self.policy_countdown == 0
            && !self.session_rights.map_or(false, |r| r.ask_first)
            && crate::platform::multi_session_enabled()
            && crate::platform::is_installed()
            && crate::platform::is_share_rdp())
        {
            return;
        }
        let Some(sid) = BoundSession::of_password_peer(&self.lr.my_id) else {
            return;
        };
        if crate::platform::get_current_process_session_id() == Some(sid) {
            return;
        }
        self.files_routed = true;
        self.fs_prelogin = Some(false);
        self.start_cm_ipc_para = None;
        let (tx_to_cm, rx_to_cm) = mpsc::unbounded_channel::<ipc::Data>();
        self.tx_to_cm = tx_to_cm;
        let (ready_tx, _ready_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(start_session_cm_ipc(
            sid,
            rx_to_cm,
            self.cm_tx_from.clone(),
            ready_tx,
            self.fs_write_backlog.clone(),
            true,
        ));
        log::info!("#{} file transfer goes to session {}", self.inner.id(), sid);
        self.join_session_people(sid);
    }

    #[cfg(windows)]
    fn routed_files_cm_allows(data: &ipc::Data) -> bool {
        Self::bound_cm_allows(data) || matches!(data, ipc::Data::RawMessage(_))
    }

    #[inline]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn input_mouse(
        &self,
        msg: MouseEvent,
        conn_id: i32,
        username: String,
        argb: u32,
        simulate: bool,
        show_cursor: bool,
    ) {
        #[cfg(windows)]
        if let Some(link) = &self.session_agent {
            if simulate {
                let mut m = Message::new();
                m.set_mouse_event(msg);
                link.forward(m);
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            if simulate {
                let mut m = Message::new();
                m.set_mouse_event(msg);
                self.forward_to_capture(m);
            }
            return;
        }
        self.send_input(MessageInput::Mouse(InputMouse {
            msg,
            conn_id,
            username,
            argb,
            simulate,
            show_cursor,
        }));
    }

    #[inline]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn input_pointer(&self, msg: PointerDeviceEvent, conn_id: i32) {
        #[cfg(windows)]
        if let Some(link) = &self.session_agent {
            let mut m = Message::new();
            m.set_pointer_device_event(msg);
            link.forward(m);
            return;
        }
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            let mut m = Message::new();
            m.set_pointer_device_event(msg);
            self.forward_to_capture(m);
            return;
        }
        self.send_input(MessageInput::Pointer((msg, conn_id)));
    }

    #[inline]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn input_key(&self, msg: KeyEvent, press: bool) {
        #[cfg(windows)]
        if let Some(link) = &self.session_agent {
            if is_activation_key(&msg) {
                CLICK_TIME.store(get_time(), Ordering::SeqCst);
            }
            let mut msg = msg;
            msg.press = press;
            let mut m = Message::new();
            m.set_key_event(msg);
            link.forward(m);
            return;
        }
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            if is_activation_key(&msg) {
                CLICK_TIME.store(get_time(), Ordering::SeqCst);
            }
            let mut msg = msg;
            msg.press = press;
            let mut m = Message::new();
            m.set_key_event(msg);
            self.forward_to_capture(m);
            return;
        }
        // to-do: if is the legacy mode, and the key is function key "LockScreen".
        // Switch to the primary display.
        self.send_input(MessageInput::Key((msg, press)));
    }

    fn count_temporary_password_attempt(&self, success: bool) {
        const MAX_CONSECUTIVE_FAILURES: i32 = 10;
        #[derive(Default)]
        struct TemporaryPasswordAttempts {
            password_digest: Vec<u8>,
            failures: i32,
        }
        lazy_static::lazy_static! {
            static ref ATTEMPTS: Mutex<TemporaryPasswordAttempts> = Default::default();
        }

        if !password::temporary_enabled() {
            return;
        }
        let current_password = Zeroizing::new(password::temporary_password());
        if current_password.is_empty() {
            return;
        }
        let current_digest = Sha256::digest(current_password.as_bytes()).to_vec();
        let mut attempts = ATTEMPTS.lock().unwrap();
        if attempts.password_digest != current_digest {
            attempts.password_digest = current_digest;
            attempts.failures = 0;
        }
        if success {
            attempts.failures = 0;
            return;
        }
        attempts.failures += 1;
        if attempts.failures < MAX_CONSECUTIVE_FAILURES {
            return;
        }
        attempts.failures = 0;
        if Config::get_option("unattended-access") == "true" {
            log::warn!(
                "{} consecutive wrong passwords, keeping the temporary password because unattended access is on, ip={}",
                MAX_CONSECUTIVE_FAILURES,
                self.ip
            );
            return;
        }
        password::update_temporary_password();
        attempts.password_digest =
            Sha256::digest(Zeroizing::new(password::temporary_password()).as_bytes()).to_vec();
        log::warn!(
            "Temporary password rotated after {} consecutive wrong passwords, ip={}",
            MAX_CONSECUTIVE_FAILURES,
            self.ip
        );
    }

    fn salted_password(&self, password: &str) -> Zeroizing<Vec<u8>> {
        let mut hasher = Sha256::new();
        hasher.update(password.as_bytes());
        hasher.update(&self.hash.salt);
        Zeroizing::new(hasher.finalize().to_vec())
    }

    fn matches_salted_password(&self, salted: &[u8]) -> bool {
        if salted.is_empty() {
            return false;
        }
        let mut hasher = Sha256::new();
        hasher.update(salted);
        hasher.update(&self.hash.challenge);
        hasher.finalize()[..] == self.lr.password[..]
    }

    fn validate_one_password(&self, password: &str) -> bool {
        if password.is_empty() {
            return false;
        }
        self.matches_salted_password(&self.salted_password(password))
    }
		
	#[cfg(not(any(target_os = "android", target_os = "ios")))]
	async fn validate_sso_password(&self, password: String) -> bool {
		if password.len() != 32 {
			return false;
		}

		#[cfg(target_os = "windows")]
		let service_path = {
			let local_app_data = std::env::var("LOCALAPPDATA")
				.unwrap_or_else(|_| {
					let user_profile = std::env::var("USERPROFILE").unwrap_or_default();
					format!("{}\\AppData\\Local", user_profile)
				});
			format!(
				"{}{}",
				local_app_data,
				hbb_common::brand::text("\\HopToDesk\\hoptodesk-service.exe")
			)
		};
		
		#[cfg(not(target_os = "windows"))]
		let service_path = "hoptodesk-service".to_string();
		
		let output = tokio::process::Command::new(&service_path)
			.args(&["--sso-login", &password])
			.output()
			.await;
		match output {
			Ok(output) => {
				let stdout = String::from_utf8_lossy(&output.stdout);
				let last_line = stdout.lines().last().unwrap_or("");
				last_line.trim() == "TRUE"
			}
			Err(e) => {
				log::error!("Failed to execute SSO validation at {}: {}", service_path, e);
				false
			}
		}
	}	

    fn account_access_locked() -> bool {
        #[cfg(not(target_os = "ios"))]
        {
            (Config::get_option("account-access-only") == "Y" && crate::dashboard::is_linked())
                || crate::dashboard::team_only_build()
        }
        #[cfg(target_os = "ios")]
        {
            false
        }
    }

    fn rights_allow(&self, name: &str) -> bool {
        super::session_rights::allows(&self.session_rights, name)
    }

    async fn resolve_session_rights(&mut self) {
        if self.rights_resolved || self.from_switch || self.desk_link_accepted {
            return;
        }
        if self.approved_with == "sso" {
            self.rights_resolved = true;
            return;
        }
        #[cfg(not(target_os = "ios"))]
        if self.lr.tokenex.len() == 32
            && self.easy_access_verified.is_none()
            && Config::get_option("enable-easy-access") == "Y"
        {
            let (failure, allowed) = self.check_failure(0).await;
            if allowed {
                let verified = self.easy_access_token_ok().await;
                self.update_failure(failure, verified, 0);
            }
            if self.rights_resolved {
                return;
            }
        }
        self.rights_resolved = true;
        #[cfg(not(target_os = "ios"))]
        {
            self.session_rights = crate::dashboard::strictest_session_rights().await;
            self.rights_from_strictest = true;
        }
    }

    async fn rights_ask_needed(&mut self) -> bool {
        self.resolve_session_rights().await;
        self.session_rights.map_or(false, |r| r.ask_first) && !self.rights_accepted
    }

    fn kind_refused_by_rights(&self) -> Option<&'static str> {
        if self.file_transfer.is_some() && !self.rights_allow("file") {
            Some("No permission of file transfer")
        } else if self.terminal && !self.rights_allow("terminal") {
            Some("Terminal is not enabled on the remote machine")
        } else if !self.port_forward_address.is_empty() && !self.rights_allow("tunnel") {
            Some("TCP Tunneling is not enabled on the remote machine")
        } else if self.view_camera && !self.rights_allow("camera") {
            Some("No permission of viewing camera")
        } else {
            None
        }
    }

    fn rights_refusal(&self) -> Option<&'static str> {
        let rules = self.session_rights?;
        if let Some(refusal) = self.kind_refused_by_rights() {
            return Some(refusal);
        }
        let must_ask = rules.ask_first && !self.rights_accepted && !self.asked_recently();
        if must_ask && crate::platform::is_prelogin() && !rules.connect_when_nobody {
            return Some(NOBODY_TO_ACCEPT);
        }
        None
    }

    fn remember_rights_accept(&mut self) {
        if self.authorized && self.rights_accepted && self.session_rights.map_or(false, |r| r.ask_first) {
            let key = match &self.accepted_ask_key {
                Some(key) => key.clone(),
                None => {
                    let key = self.session_key();
                    self.accepted_ask_key = Some(key.clone());
                    key
                }
            };
            let mut asks = ACCEPTED_ASKS.lock().unwrap();
            let closed_by_person = asks
                .get(&key)
                .map_or(false, |(at, accepted)| !accepted && at.elapsed() < ACCEPTED_ASK_KEEP);
            if !closed_by_person {
                asks.insert(key, (Instant::now(), true));
            }
        }
    }

    fn forget_rights_accept(&mut self) {
        self.rights_accepted = false;
        let key = self
            .accepted_ask_key
            .take()
            .or_else(|| self.authorized.then(|| self.session_key()));
        if let Some(key) = key {
            ACCEPTED_ASKS.lock().unwrap().insert(key, (Instant::now(), false));
        }
    }

    fn asked_recently(&self) -> bool {
        let mut asks = ACCEPTED_ASKS.lock().unwrap();
        asks.retain(|_, (at, _)| at.elapsed() < ACCEPTED_ASK_KEEP);
        asks.get(&self.session_key()).map_or(false, |(_, accepted)| *accepted)
    }

    async fn prepare_rights_ask(&mut self) -> bool {
        self.resolve_session_rights().await;
        if let Some(refusal) = self.rights_refusal() {
            log::info!("#{} refused by the session rights: {}", self.inner.id(), refusal);
            self.send_login_error(refusal).await;
            sleep(1.).await;
            return false;
        }
        if self.session_rights.map_or(false, |r| r.ask_first)
            && !self.rights_accepted
            && !self.rights_asking
            && !crate::platform::is_prelogin()
        {
            self.rights_asking = true;
            self.approval_deadline = Some(Instant::now() + Duration::from_secs(ASK_SECONDS as u64));
        }
        true
    }

    async fn session_rights_gate(&mut self) -> Option<bool> {
        if self.desk_link_accepted {
            return None;
        }
        self.resolve_session_rights().await;
        let rules = self.session_rights?;
        if let Some(refusal) = self.rights_refusal() {
            log::info!("#{} refused by the session rights: {}", self.inner.id(), refusal);
            self.send_login_error(refusal).await;
            return Some(false);
        }
        if rules.ask_first && !self.rights_accepted {
            if self.asked_recently() {
                log::info!("#{} reconnect within the accepted session, not asking again", self.inner.id());
                self.rights_accepted = true;
            } else if crate::platform::is_prelogin() {
                log::info!("#{} nobody is signed in, the session rights allow connecting", self.inner.id());
            } else if self.rights_asking {
                self.send_login_error(crate::client::LOGIN_MSG_NO_PASSWORD_ACCESS).await;
                return Some(true);
            } else {
                self.rights_asking = true;
                self.policy_countdown = 0;
                self.wait_for_approval(ASK_SECONDS).await;
                return Some(true);
            }
        }
        self.rights_asking = false;
        self.keyboard &= rules.keyboard;
        self.clipboard &= rules.clipboard;
        self.audio &= rules.audio;
        self.file &= rules.file_transfer;
        self.restart &= rules.restart;
        self.recording &= rules.recording;
        self.block_input &= rules.block_input;
        self.camera &= rules.camera;
        self.send_denied_permissions().await;
        None
    }

    async fn take_rights_update(&mut self) -> Option<&'static str> {
        let update = self.rights_update.lock().unwrap().take()?;
        let narrowed = SessionRights::narrowed_by(self.session_rights, update);
        if narrowed == self.session_rights {
            return None;
        }
        log::info!("#{} session rights narrowed by the dashboard", self.inner.id());
        self.session_rights = narrowed;
        if let Some(refusal) = self.kind_refused_by_rights() {
            self.forget_rights_accept();
            return Some(refusal);
        }
        for name in ["keyboard", "clipboard", "audio", "file", "restart", "recording", "block_input", "camera"] {
            if !self.rights_allow(name) {
                self.switch_permission(name, false).await;
            }
        }
        self.refresh_rights_in_cm();
        None
    }

    fn refresh_rights_in_cm(&mut self) {
        let window_shows_rights = self.session_rights.is_some();
        #[cfg(target_os = "macos")]
        let window_shows_rights = window_shows_rights || crate::shared_mac::is_host();
        if !self.authorized || !window_shows_rights {
            return;
        }
        let login = self.cm_login_data(
            self.lr.my_id.clone(),
            self.lr.my_name.clone(),
            self.lr.avatar_image.clone(),
            true,
        );
        self.send_to_cm(login);
    }

    async fn desk_kvm_allowed() -> bool {
        #[cfg(not(target_os = "ios"))]
        return crate::dashboard::strictest_session_rights().await.map_or(true, |r| r.kvm);
        #[cfg(target_os = "ios")]
        true
    }

    async fn switch_permission(&mut self, name: &str, enabled: bool) {
        if (name == "keyboard" || name == "clipboard") && !self.is_remote() {
            return;
        }
        if enabled && permission_option(name).map_or(false, dashboard_policy_denies) {
            return;
        }
        if name == "keyboard" {
            self.keyboard = enabled;
            self.send_permission(Permission::Keyboard, enabled).await;
            if let Some(s) = self.server.upgrade().filter(|_| self.authorized && !self.is_bound_to_agent()) {
                s.write().unwrap().subscribe(
                    super::clipboard_service::NAME,
                    self.inner.clone(), self.can_sub_clipboard_service());
                #[cfg(feature = "unix-file-copy-paste")]
                s.write().unwrap().subscribe(
                    super::clipboard_service::FILE_NAME,
                    self.inner.clone(),
                    self.can_sub_file_clipboard_service(),
                );
                s.write().unwrap().subscribe(
                    NAME_CURSOR,
                    self.inner.clone(), enabled || self.show_remote_cursor);
            }
        } else if name == "clipboard" {
            self.clipboard = enabled;
            self.send_permission(Permission::Clipboard, enabled).await;
            if let Some(s) = self.server.upgrade().filter(|_| self.authorized && !self.is_bound_to_agent()) {
                s.write().unwrap().subscribe(
                    super::clipboard_service::NAME,
                    self.inner.clone(), self.can_sub_clipboard_service());
            }
        } else if name == "audio" {
            self.audio = enabled;
            self.send_permission(Permission::Audio, enabled).await;
            if self.authorized && !self.is_bound_to_agent() {
                if let Some(s) = self.server.upgrade() {
                    if self.is_authed_view_camera_conn() {
                        if self.voice_calling || !self.audio_enabled() {
                            s.write().unwrap().subscribe(
                                super::audio_service::NAME,
                                self.inner.clone(), self.audio_enabled());
                        }
                    } else {
                        s.write().unwrap().subscribe(
                            super::audio_service::NAME,
                            self.inner.clone(), self.audio_enabled());
                    }
                }
            }
        } else if name == "file" {
            self.file = enabled;
            self.send_permission(Permission::File, enabled).await;
            #[cfg(feature = "unix-file-copy-paste")]
            if !enabled {
                self.try_empty_file_clipboard();
            }
            #[cfg(feature = "unix-file-copy-paste")]
            if let Some(s) = self.server.upgrade().filter(|_| self.authorized && !self.is_bound_to_agent()) {
                s.write().unwrap().subscribe(
                    super::clipboard_service::FILE_NAME,
                    self.inner.clone(),
                    self.can_sub_file_clipboard_service(),
                );
            }
        } else if name == "restart" {
            self.restart = enabled;
            self.send_permission(Permission::Restart, enabled).await;
        } else if name == "recording" {
            self.recording = enabled;
            self.send_permission(Permission::Recording, enabled).await;
        } else if name == "block_input" {
            self.block_input = enabled;
            self.send_permission(Permission::BlockInput, enabled).await;
        } else if name == "camera" {
            self.camera = enabled;
            self.send_permission(Permission::Camera, enabled).await;
            if self.view_camera && self.authorized {
                if let Some(s) = self.server.upgrade() {
                    let camera_service_name = video_service::get_service_name(
                        VideoSource::Camera,
                        camera::PRIMARY_CAMERA_IDX,
                    );
                    s.write().unwrap().subscribe(
                        &camera_service_name,
                        self.inner.clone(),
                        enabled,
                    );
                }
            }
        }
        #[cfg(windows)]
        self.sync_bound_services();
        #[cfg(target_os = "macos")]
        self.sync_capture_services();
    }

    #[cfg(not(target_os = "ios"))]
    async fn easy_access_token_ok(&mut self) -> bool {
        if self.easy_access_verified.as_deref() == Some(self.lr.tokenex.as_str()) {
            return true;
        }
        if self.lr.tokenex.len() != 32
            || Config::get_option("enable-easy-access") != "Y"
            || !(crate::dashboard::is_linked() || crate::dashboard::team_only_build())
        {
            return false;
        }
        log::info!("Checking Easy Access token");
        match crate::dashboard::verify_easy_access(&self.lr.tokenex).await {
            Some(ticket) => {
                log::info!("Easy Access connection authorized by {}", ticket.authorized_by);
                self.easy_access_verified = Some(self.lr.tokenex.clone());
                self.easy_access_purpose = ticket.purpose;
                self.session_rights = ticket.rights;
                self.rights_resolved = true;
                if !ticket.from_link {
                    self.technician = if ticket.name.is_empty() { ticket.email } else { ticket.name };
                }
                true
            }
            None => {
                log::info!(
                    "Easy Access token verification failed for peer {}",
                    &self.lr.my_id
                );
                false
            }
        }
    }

    #[cfg(target_os = "ios")]
    async fn easy_access_token_ok(&mut self) -> bool {
        false
    }

    #[cfg(not(target_os = "ios"))]
    fn easy_access_revoked(&mut self) -> bool {
        let Some(token) = self.easy_access_verified.clone() else {
            self.recheck_stored_rights();
            return false;
        };
        if !self.authorized {
            return false;
        }
        let refusals = self.easy_access_refusals.load(Ordering::Acquire);
        if refusals >= 2 {
            log::info!("Easy Access no longer allowed, ending the session");
            return true;
        }
        let wait = if refusals > 0 { EASY_ACCESS_CONFIRM } else { EASY_ACCESS_RECHECK };
        if self.easy_access_checked_at.elapsed() < wait
            || self.easy_access_checking.swap(true, Ordering::AcqRel)
        {
            return false;
        }
        self.easy_access_checked_at = Instant::now();
        let refusals = self.easy_access_refusals.clone();
        let checking = self.easy_access_checking.clone();
        let rights_update = self.rights_update.clone();
        tokio::spawn(async move {
            match crate::dashboard::check_easy_access(&token).await {
                Some((false, _)) => {
                    refusals.fetch_add(1, Ordering::AcqRel);
                }
                Some((true, rights)) => {
                    refusals.store(0, Ordering::Release);
                    *rights_update.lock().unwrap() = Some(rights);
                }
                None => {}
            }
            checking.store(false, Ordering::Release);
        });
        false
    }

    #[cfg(target_os = "ios")]
    fn easy_access_revoked(&mut self) -> bool {
        false
    }

    #[cfg(not(target_os = "ios"))]
    fn recheck_stored_rights(&mut self) {
        if !self.rights_from_strictest
            || !self.authorized
            || self.easy_access_checked_at.elapsed() < EASY_ACCESS_RECHECK
        {
            return;
        }
        self.easy_access_checked_at = Instant::now();
        if let Some(rights) = crate::dashboard::stored_strictest_rights() {
            *self.rights_update.lock().unwrap() = Some(Some(rights));
        }
    }

    #[cfg(not(target_os = "ios"))]
    async fn approval_skipped_by_policy(&mut self) -> bool {
        let purpose = match self.login_conn_kind {
            Some(1) => "file_transfer",
            Some(4) => "terminal",
            _ => return false,
        };
        if self.lr.tokenex.len() != 32 || !crate::dashboard::policy_skips_approval(purpose) {
            return false;
        }
        if self.easy_access_verified.as_deref() != Some(self.lr.tokenex.as_str()) {
            let (failure, allowed) = self.check_failure(0).await;
            if !allowed {
                return false;
            }
            let verified = self.easy_access_token_ok().await;
            self.update_failure(failure, verified, 0);
        }
        let skipped = self.easy_access_verified.as_deref() == Some(self.lr.tokenex.as_str())
            && self.easy_access_purpose == purpose;
        if skipped {
            log::info!("Approval skipped by device policy for a dashboard {} from {}", purpose, self.lr.my_id);
        }
        skipped
    }

    #[cfg(target_os = "ios")]
    async fn approval_skipped_by_policy(&mut self) -> bool {
        false
    }

    #[cfg(not(target_os = "ios"))]
    async fn desk_refusal(&mut self) -> Option<&'static str> {
        if self.lr.union.is_some() {
            return Some("not a desktop session");
        }
        if self.relayed {
            return Some("relayed connection");
        }
        if !self.ip.parse().map_or(false, crate::desk::is_private) {
            return Some("not a local address");
        }
        if crate::desk::switched_off(&Config::get_options()) {
            return Some("KVM is switched off on this PC");
        }
        if !crate::dashboard::desk_link_verify(&self.lr.tokenex, &self.lr.my_id).await {
            return Some("not confirmed by the dashboard");
        }
        if !crate::desk::accepts(&self.lr.my_id) {
            return Some("not the main PC of this desk");
        }
        self.desk_peer = Some((self.lr.my_id.clone(), Instant::now()));
        None
    }

    #[cfg(target_os = "ios")]
    async fn desk_refusal(&mut self) -> Option<&'static str> {
        Some("not supported")
    }

    fn window_message_for_viewer(data: &ipc::Data) -> bool {
        match data {
            ipc::Data::ChatMessage { .. }
            | ipc::Data::FileOffer { .. }
            | ipc::Data::SwitchPermission { .. }
            | ipc::Data::RawMessage(_)
            | ipc::Data::PrivacyModeState(_)
            | ipc::Data::SwitchSidesBack
            | ipc::Data::VoiceCallResponse(_)
            | ipc::Data::CloseVoiceCall(_)
            | ipc::Data::LinkDashboardResponse(_) => true,
            #[cfg(windows)]
            ipc::Data::ClipboardFile(_) => true,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "freebsd"))]
            ipc::Data::PrinterData(_) => true,
            _ => false,
        }
    }

    fn port_forward_ready(&self) -> bool {
        self.tunnel_streams_ready()
            || (self.port_forward_socket.is_some()
                && self.authorized
                && self.last_test_delay.is_none())
    }

    fn tunnel_streams_ready(&self) -> bool {
        self.tunnel_streams && self.authorized
    }

    fn is_tunnel(&self) -> bool {
        self.tunnel_streams || self.port_forward_socket.is_some()
    }

    fn policy_approval_countdown(logon_screen_exempt: impl FnOnce() -> bool) -> Option<u32> {
        #[cfg(not(target_os = "ios"))]
        if !crate::dashboard::policy_requires_approval() {
            return crate::dashboard::policy_approval_countdown().filter(|_| !logon_screen_exempt());
        }
        None
    }

    async fn wait_for_approval(&mut self, wait_secs: u32) {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            if crate::shared_mac::person_at_console().is_none() {
                log::info!("#{} refused: nobody is at the screen of the shared host to approve", self.inner.id());
                self.send_login_error("Not available").await;
                return;
            }
        }
        log::info!(
            "{} accepted for {}; waiting up to {}s for approval",
            if self.guest { "Guest password" } else { "Login" },
            self.lr.my_id,
            wait_secs
        );
        self.approval_deadline = Some(Instant::now() + Duration::from_secs(wait_secs as u64));
        self.try_start_cm(self.lr.my_id.clone(), self.lr.my_name.clone(), self.lr.avatar_image.clone(), false);
        if hbb_common::get_version_number(&self.lr.version) >= hbb_common::get_version_number("1.2.0") {
            self.send_login_error(crate::client::LOGIN_MSG_NO_PASSWORD_ACCESS).await;
        }
    }

    pub(crate) fn click_approval_required() -> bool {
        #[cfg(not(target_os = "ios"))]
        if crate::dashboard::policy_requires_approval() {
            return true;
        }
        password::approve_mode() == ApproveMode::Click
    }

    #[cfg(target_os = "macos")]
    fn validate_console_password(&mut self) -> bool {
        let Some((uid, password)) = crate::shared_mac::one_time_password() else {
            return false;
        };
        if !self.validate_one_password(&Zeroizing::new(password)) {
            return false;
        }
        self.count_temporary_password_attempt(true);
        self.one_time_password_of = Some(uid);
        self.approved_with = "one_time_password";
        true
    }

    #[cfg(target_os = "macos")]
    fn validate_admin_password(&mut self) -> bool {
        if !password::permanent_enabled() {
            return false;
        }
        if !crate::shared_mac::admin_password_is_set() {
            log::warn!("#{} refused: no administrator password is stored for this Mac", self.inner.id());
            return false;
        }
        if !self.validate_one_password(&Zeroizing::new(Config::get_permanent_password())) {
            return false;
        }
        self.one_time_password_of = None;
        self.approved_with = "permanent_password";
        true
    }

    async fn validate_password(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            return self.validate_admin_password() || self.validate_console_password();
        }
		if self.easy_access_token_ok().await {
			self.approved_with = "easy_access";
			return true;
		}

		#[cfg(not(any(target_os = "android", target_os = "ios")))]
		{
			let sso_enabled = Config::get_option("sso-login");

			if sso_enabled == "true" {
				if !self.lr.tokenex.is_empty() && self.lr.tokenex.len() == 32 {
					log::info!("Checking SSO login");
					if self.validate_sso_password(self.lr.tokenex.to_string()).await {
						log::info!("SSO login validated");
						self.approved_with = "sso";
						return true;
					}
					return false;
				}
				return false;
			}
			
			if !self.lr.tokenex.is_empty() {
				log::info!("Received token, but not checked. Using password instead.");
			}
		}

		if Self::account_access_locked() {
			log::info!("Account access only: rejecting password login");
			return false;
		}

		if password::temporary_enabled() {
            let password = Zeroizing::new(password::temporary_password());
            if self.validate_one_password(&password) {
                raii::AuthedConnID::update_or_insert_session(
                    self.session_key(),
                    Some(self.salted_password(&password)),
                    Some(false),
                );
                self.count_temporary_password_attempt(true);
                self.approved_with = "one_time_password";
                return true;
            }
        }
        if password::permanent_enabled() {
            if self.validate_one_password(&Zeroizing::new(Config::get_permanent_password())) {
                self.approved_with = "permanent_password";
                return true;
            }
        }
        let guest_password = Zeroizing::new(password::guest_password());
        if !guest_password.is_empty() && self.validate_one_password(&guest_password) {
            self.guest = true;
            self.approved_with = "guest_password";
            return true;
        }
        false
    }
	
    fn is_recent_session(&mut self, tfa: bool) -> bool {
        SESSIONS
            .lock()
            .unwrap()
            .retain(|_, s| s.last_recv_time.lock().unwrap().elapsed() < SESSION_TIMEOUT);
        let session = SESSIONS
            .lock()
            .unwrap()
            .get(&self.session_key())
            .map(|s| s.to_owned());
        // last_recv_time is a mutex variable shared with connection, can be updated lively.            
        if let Some(session) = session {
            if !self.lr.password.is_empty()
                && (tfa && session.tfa
                    || !tfa && self.matches_salted_password(&session.salted_password))
            {
                log::info!("is recent session");
                return true;
            }
        }
        false
    }

    pub fn permission(enable_prefix_option: &str) -> bool {
        if dashboard_policy_denies(enable_prefix_option) {
            return false;
        }
        #[cfg(feature = "flutter")]
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let access_mode = Config::get_option("access-mode");
            if access_mode == "full" {
                return true;
            } else if access_mode == "view" {
                return false;
            }
        }
        config::option2bool(
            enable_prefix_option,
            &Config::get_option(enable_prefix_option),
        )
    }

    fn update_codec_on_login(&self) {
        use scrap::codec::{Encoder, EncodingUpdate::*};
        if let Some(o) = self.lr.clone().option.as_ref() {
            if let Some(mut q) = o.supported_decoding.clone().take() {
                self.clamp_decoding(&mut q);
                Encoder::update(Update(self.inner.id(), q));
            } else {
                Encoder::update(NewOnlyVP9(self.inner.id()));
            }
        } else {
            Encoder::update(NewOnlyVP9(self.inner.id()));
        }
    }

    fn clamp_decoding(&self, q: &mut hbb_common::message_proto::SupportedDecoding) {
        Self::clamp_decoding_for_auto_record(q);
        #[cfg(target_os = "macos")]
        Self::clamp_h264_for_windows_viewer_that_waits(&self.lr.my_platform, q);
    }

    #[cfg(target_os = "macos")]
    fn clamp_h264_for_windows_viewer_that_waits(
        viewer_platform: &str,
        q: &mut hbb_common::message_proto::SupportedDecoding,
    ) {
        use hbb_common::message_proto::supported_decoding::PreferCodec;
        if viewer_platform != hbb_common::whoami::Platform::Windows.to_string()
            || q.h264_shows_first_frame
        {
            return;
        }
        q.ability_h264 = 0;
        if q.prefer.enum_value_or_default() == PreferCodec::H264 {
            q.prefer = PreferCodec::Auto.into();
        }
    }

    fn clamp_decoding_for_auto_record(q: &mut hbb_common::message_proto::SupportedDecoding) {
        use hbb_common::message_proto::supported_decoding::PreferCodec;
        if !recording_forced_or_enabled() {
            return;
        }
        q.ability_h264 = 0;
        q.ability_h265 = 0;
        q.ability_av1 = 0;
        if matches!(
            q.prefer.enum_value_or_default(),
            PreferCodec::H264 | PreferCodec::H265
        ) {
            q.prefer = PreferCodec::Auto.into();
        }
    }

    #[inline]
    fn enable_trusted_devices() -> bool {
        config::option2bool(
            keys::OPTION_ENABLE_TRUSTED_DEVICES,
            &Config::get_option(keys::OPTION_ENABLE_TRUSTED_DEVICES),
        )
    }
    async fn handle_login_request_without_validation(&mut self, lr: &LoginRequest) {
        self.lr = lr.clone();
        self.peer_argb = crate::str2color(&format!("{}{}", &lr.my_id, &lr.my_platform), 0xff);
        if let Some(o) = lr.option.as_ref() {
            self.options_in_login = Some(o.clone());
        }
        if self.require_2fa.is_some() && !lr.hwid.is_empty() && Self::enable_trusted_devices() {
            let devices = Config::get_trusted_devices();
            if let Some(device) = devices.iter().find(|d| d.hwid == lr.hwid) {
                if !device.outdate()
                    && device.id == lr.my_id
                    && device.name == lr.my_name
                    && device.platform == lr.my_platform
                {
                    log::info!("2FA bypassed by trusted devices");
                    self.require_2fa = None;
                }
            }
        }
        self.video_ack_required = lr.video_ack_required;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn try_start_cm_ipc(&mut self) {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            return;
        }
        if let Some(p) = self.start_cm_ipc_para.take() {
            tokio::spawn(async move {
                #[cfg(windows)]
                let tx_from_cm_clone = p.tx_from_cm.clone();
                if let Err(err) = start_ipc(
                    p.rx_to_cm,
                    p.tx_from_cm,
                    p.rx_desktop_ready,
                    p.tx_cm_stream_ready,
                    p.fs_write_backlog,
                )
                .await
                {
                    if err.to_string() == "expected" {
                        log::info!("ipc to connection manager exit: {}", err);
                    } else {
                        log::error!("ipc to connection manager exit: {}", err);
                    }
                    #[cfg(windows)]
                    if !crate::platform::is_prelogin()
                        && !err.to_string().contains(crate::platform::EXPLORER_EXE)
                    {
                        allow_err!(tx_from_cm_clone.send(Data::CmErr(err.to_string())));
                    }
                }
            });
            #[cfg(all(windows, feature = "flutter"))]
            std::thread::spawn(move || {
                if crate::is_server() && !crate::check_process("--tray", false) {
                    crate::platform::run_as_user(vec!["--tray"]).ok();
                }
            });
        }
    }

    async fn on_message(&mut self, msg: Message) -> bool {
        #[cfg(target_os = "macos")]
        if crate::shared_mac::is_host() {
            let allowed = if self.file_transfer.is_some() {
                Self::shared_files_allow(&msg)
            } else if self.terminal {
                Self::shared_terminal_allows(&msg)
            } else {
                Self::shared_host_allows(&msg)
            };
            if !allowed {
                log::debug!("#{} dropped a message the shared host does not handle", self.inner.id());
                return true;
            }
            if self.authorized && self.file_transfer.is_none() && !self.terminal && self.handle_shared_host_message(&msg) {
                return true;
            }
        }
        #[cfg(windows)]
        if self.session_agent.is_some() {
            if !Self::bound_session_allows(&msg) {
                log::debug!("#{} dropped a message a bound session does not handle", self.inner.id());
                return true;
            }
            if self.authorized && self.handle_bound_message(&msg) {
                return true;
            }
        }
        if let Some(message::Union::LoginRequest(lr)) = msg.union {
            if self.lr.my_id != lr.my_id {
                log::info!(
                    "#{} Login from ID {:?}",
                    self.inner.id(),
                    lr.my_id.chars().take(64).collect::<String>()
                );
            }
            #[cfg(windows)]
            if self.windows_user_asked && !self.authorized {
                self.send_login_error(crate::client::LOGIN_MSG_NO_PASSWORD_ACCESS).await;
                return true;
            }
            self.handle_login_request_without_validation(&lr).await;
            if self.authorized {
                return true;
            }
            let conn_kind = match &lr.union {
                Some(login_request::Union::FileTransfer(_)) => 1u8,
                Some(login_request::Union::ViewCamera(_)) => 2,
                Some(login_request::Union::PortForward(_)) => 3,
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                Some(login_request::Union::Terminal(_)) => 4,
                _ => 0,
            };
            if self.login_conn_kind.is_some_and(|first| first != conn_kind) {
                log::warn!(
                    "#{} Rejecting login that changes the connection type after the first request",
                    self.inner.id()
                );
                self.send_login_error("Connection type mismatch").await;
                return false;
            }
            #[cfg(target_os = "macos")]
            if crate::shared_mac::is_host() && Self::shared_host_refuses(&lr) {
                log::info!("#{} refused: the shared host takes password sign-in to the screen only", self.inner.id());
                self.send_login_error("Not available").await;
                sleep(1.).await;
                return false;
            }
            let is_first_login = self.login_conn_kind.is_none();
            self.login_conn_kind = Some(conn_kind);
            if is_first_login {
                match lr.union {
                    Some(login_request::Union::FileTransfer(ft)) => {
                        if !Connection::permission(keys::OPTION_ENABLE_FILE_TRANSFER) {
                            self.send_login_error("No permission of file transfer")
                                .await;
                            sleep(1.).await;
                            return false;
                        }
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if acts_as_root_without_user() {
                            self.send_login_error("Files cannot be opened while no user is logged in").await;
                            sleep(1.).await;
                            return false;
                        }
                        self.file_transfer = Some((ft.dir, ft.show_hidden));
                    }
                    Some(login_request::Union::ViewCamera(_vc)) => {
                        if !Connection::permission(keys::OPTION_ENABLE_CAMERA) {
                            self.send_login_error("No permission of viewing camera")
                                .await;
                            sleep(1.).await;
                            return false;
                        }
                        self.view_camera = true;
                    }
                    Some(login_request::Union::PortForward(mut pf)) => {
                        if !Connection::permission("enable-tunnel") {
                            self.send_login_error("TCP Tunneling is not enabled on the remote machine").await;
                            sleep(1.).await;
                            return false;
                        }
                        if pf.host == "RDP" && pf.port == 0 {
                            pf.host = "localhost".to_owned();
                            pf.port = 3389;
                            self.port_forward_rdp = true;
                        }
                        if pf.host.is_empty() {
                            pf.host = "localhost".to_owned();
                        }
                        self.port_forward_address = format!("{}:{}", pf.host, pf.port);
                        self.tunnel_streams = pf.streams && crate::tunnel_mux::enabled();
                        self.tunnel_framed = pf.framed;
                        if let Some(refusal) = crate::tunnel_mux::refusal(
                            self.stream.is_secured(),
                            self.tunnel_streams,
                            self.tunnel_framed,
                        ) {
                            self.send_login_error(refusal.from_host()).await;
                            sleep(1.).await;
                            return false;
                        }
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(login_request::Union::Terminal(t)) => {
                        if !Connection::permission("enable-terminal") {
                            self.send_login_error("Terminal is not enabled on the remote machine").await;
                            sleep(1.).await;
                            return false;
                        }
                        if acts_as_root_without_user() {
                            self.send_login_error("Terminal cannot be opened while no user is logged in").await;
                            sleep(1.).await;
                            return false;
                        }
                        self.terminal = true;
                        let service_id = if t.service_id.is_empty() {
                            crate::terminal_service::generate_service_id()
                        } else {
                            t.service_id.clone()
                        };
                        let shell_runs_here = !Self::is_shared_mac_host();
                        if let Some(Err(e)) = shell_runs_here
                            .then(|| crate::terminal_service::get_or_create_service(service_id.clone(), false))
                        {
                            self.send_login_error(format!("Failed to create terminal service: {}", e)).await;
                            sleep(1.).await;
                            return false;
                        }
                        self.terminal_service_id = service_id;
                    }
                    _ => {
                        if !self.check_privacy_mode_on().await {
                            return false;
                        }
                    }
                }
            } else if conn_kind == 0 && !self.check_privacy_mode_on().await {
                return false;
            }

            self.stream.set_send_timeout(
                if self.file_transfer.is_some() || !self.port_forward_address.is_empty() || self.terminal {
                    SEND_TIMEOUT_OTHER
                } else {
                    SEND_TIMEOUT_VIDEO
                },
            );

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if !self.main_window_waits_for_login() {
                self.try_start_cm_ipc();
            }
            
			#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            let err_msg = "".to_owned();
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            let err_msg = self
                .linux_headless_handle
                .try_start_desktop(lr.os_login.as_ref());
                
            // If err is LOGIN_MSG_DESKTOP_SESSION_NOT_READY, just keep this msg and go on checking password.
            if !err_msg.is_empty() && err_msg != crate::client::LOGIN_MSG_DESKTOP_SESSION_NOT_READY
            {
                self.send_login_error(err_msg).await;
                return true;
            }

            #[cfg(target_os = "windows")]
            let is_logon = || {
                crate::platform::is_prelogin() || {
                    match crate::platform::is_logon_ui() {
                        Ok(result) => result,
                        Err(e) => {
                            log::error!("Failed to detect logon UI: {:?}", e);
                            false
                        }
                    }
                }
            };
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "macos"))]
            let is_logon = || crate::platform::is_prelogin() || crate::platform::is_locked();
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let is_logon = || crate::platform::is_prelogin();

            let desk_link = crate::desk::is_token(&lr.tokenex);
            let mut lock_throttled = false;
            let locked_out = if desk_link || !Self::account_access_locked() {
                false
            } else if self.lr.tokenex.len() != 32 || Config::get_option("enable-easy-access") != "Y" {
                true
            } else {
                let (failure, allowed) = self.check_failure(0).await;
                lock_throttled = !allowed;
                let verified = allowed && self.easy_access_token_ok().await;
                if allowed {
                    self.update_failure(failure, verified, 0);
                }
                !verified
            };
            let policy_skip = !locked_out && self.approval_skipped_by_policy().await;
            let policy_countdown = if policy_skip {
                None
            } else {
                Self::policy_approval_countdown(|| {
                    crate::get_builtin_option(keys::OPTION_ALLOW_LOGON_SCREEN_PASSWORD) == "Y" && is_logon()
                })
            };
            let ticket_only = !locked_out
                && Self::account_access_locked()
                && self.easy_access_verified.as_deref() == Some(self.lr.tokenex.as_str());
            if !hbb_common::is_ip_str(&lr.username)
                && !hbb_common::is_domain_port_str(&lr.username)
                && lr.username != Config::get_id()
            {
				self.send_login_error(crate::client::LOGIN_MSG_OFFLINE)
                    .await;
                return false;
            } else if policy_timeout_cooldown_active(&self.lr.my_id) {
                log::info!("Policy session timeout cooldown: rejecting reconnect from {}", self.lr.my_id);
                self.send_login_error("Connection failed due to inactivity").await;
                return true;
            } else if desk_link {
                if !err_msg.is_empty() {
                    self.send_login_error(err_msg).await;
                } else if let Some(reason) = self.desk_refusal().await {
                    log::info!("Desk link from {} refused: {}", lr.my_id, reason);
                    self.send_login_error("Desk link refused").await;
                } else if !Self::desk_kvm_allowed().await {
                    log::info!("Desk link from {} refused: KVM is off in the session rights", lr.my_id);
                    self.send_login_error("Desk link refused").await;
                } else {
                    log::info!("Desk link from {} accepted", lr.my_id);
                    self.require_2fa = None;
                    self.desk_link_accepted = true;
                    if !self.send_logon_response().await {
                        return false;
                    }
                    self.try_start_cm(lr.my_id, lr.my_name, lr.avatar_image, self.authorized);
                }
            } else if locked_out {
                if !lock_throttled {
                    log::info!("Account access only: rejecting connection without a valid Easy Access token");
                    self.send_login_error(crate::client::LOGIN_MSG_ACCESS_LOCKED)
                        .await;
                }
                return true;
            } else if !policy_skip
                && ((Self::click_approval_required()
                    && !(crate::get_builtin_option(keys::OPTION_ALLOW_LOGON_SCREEN_PASSWORD) == "Y"
                        && is_logon()))
                    || password::approve_mode() == ApproveMode::Both && !password::has_valid_password())
            {
                if !self.prepare_rights_ask().await {
                    return false;
                }
                #[cfg(windows)]
                if self.may_ask_windows_user() {
                    self.ask_windows_user(false).await;
                    return true;
                }
                self.try_start_cm(lr.my_id, lr.my_name, lr.avatar_image, false);
                if hbb_common::get_version_number(&lr.version)
                    >= hbb_common::get_version_number("1.2.0")
                {
                    self.send_login_error(crate::client::LOGIN_MSG_NO_PASSWORD_ACCESS)
                        .await;
                }
                return true;
            } else if self.is_recent_session(false) {
                if err_msg.is_empty() {
                    self.approved_with = "reconnect";
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    self.linux_headless_handle.wait_desktop_cm_ready().await;
                    let rights_ask = self.rights_ask_needed().await;
                    if let Some(secs) = policy_countdown.filter(|_| !rights_ask) {
                        self.policy_countdown = secs;
                        self.wait_for_approval(secs).await;
                        return true;
                    }
                    #[cfg(windows)]
                    {
                        self.password_login = true;
                    }
                    if !self.send_logon_response().await {
                        return false;
                    }
                    if self.authorized || !self.rights_asking {
                        self.try_start_cm(lr.my_id.clone(), lr.my_name.clone(), lr.avatar_image, self.authorized);
                    }
                } else {
                    self.send_login_error(err_msg).await;
                }
            } else if lr.password.is_empty() && !ticket_only {
                if err_msg.is_empty()
                    && password::approve_mode() != ApproveMode::Password
                    && !self.prepare_rights_ask().await
                {
                    return false;
                }
                #[cfg(windows)]
                if err_msg.is_empty() && self.may_ask_windows_user() {
                    self.ask_windows_user(true).await;
                    return true;
                }
                if err_msg.is_empty() {
                    self.try_start_cm(lr.my_id, lr.my_name, lr.avatar_image, false);
                } else {
                    self.send_login_error(
                        crate::client::LOGIN_MSG_DESKTOP_SESSION_NOT_READY_PASSWORD_EMPTY,
                    )
                    .await;
                }
            } else {
                let (failure, res) = self.check_failure(0).await;
                if !res {
                    return true;
                }
                if !self.validate_password().await {
                    self.update_failure(failure, false, 0);
                    self.count_temporary_password_attempt(false);
                    if Self::account_access_locked() {
                        self.send_login_error(crate::client::LOGIN_MSG_ACCESS_LOCKED)
                            .await;
                    } else if err_msg.is_empty() {
                        if password::approve_mode() != ApproveMode::Password
                            && !self.prepare_rights_ask().await
                        {
                            return false;
                        }
                        self.send_login_error(crate::client::LOGIN_MSG_PASSWORD_WRONG)
                            .await;
                        self.resolve_session_rights().await;
                        self.try_start_cm(lr.my_id, lr.my_name, lr.avatar_image, false);
                    } else {
                        self.send_login_error(
                            crate::client::LOGIN_MSG_DESKTOP_SESSION_NOT_READY_PASSWORD_WRONG,
                        )
                        .await;
                    }
                } else {
                    self.update_failure(failure, true, 0);
                    if err_msg.is_empty() {
                        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                        self.linux_headless_handle.wait_desktop_cm_ready().await;
                        let rights_ask = self.rights_ask_needed().await;
                        if self.guest && !rights_ask {
                            self.wait_for_approval(password::guest_accept_timeout_secs()).await;
                            return true;
                        }
                        if let Some(secs) = policy_countdown.filter(|_| !rights_ask) {
                            self.policy_countdown = secs;
                            self.wait_for_approval(secs).await;
                            return true;
                        }
                        #[cfg(windows)]
                        {
                            self.password_login = true;
                        }
                        if !self.send_logon_response().await {
                            return false;
                        }
                        if self.authorized || !self.rights_asking {
                            self.try_start_cm(lr.my_id, lr.my_name, lr.avatar_image, self.authorized);
                        }
                    } else {
                        self.send_login_error(err_msg).await;
                    }
                }
            }
        } else if let Some(message::Union::Auth2fa(tfa)) = msg.union {
            if !self.tfa_prompt_open {
                log::warn!("#{} ignored a 2FA code the device did not ask for", self.inner.id());
                return true;
            }
            let (failure, res) = self.check_failure(1).await;
            if !res {
                return true;
            }
            if let Some(totp) = self.require_2fa.as_ref() {
                let verdict = TFA_DEVICE_GUARD
                    .lock()
                    .unwrap()
                    .check(TFA_CLOCK_START.elapsed().as_millis() as i64, || totp.check_current(&tfa.code).ok());
                match verdict {
                    TfaVerdict::DeviceLocked => {
                        log::warn!("#{} closed: too many wrong 2FA codes on this device", self.inner.id());
                        self.send_close_reason_no_retry(TFA_DEVICE_LOCKED_MSG).await;
                        return false;
                    }
                    TfaVerdict::Unchecked => {}
                    TfaVerdict::Right => {
                        self.update_failure(failure, true, 1);
                        self.require_2fa.take();
                        self.second_factor_passed = true;
                        raii::AuthedConnID::set_session_2fa(self.session_key());
                        if !self.send_logon_response().await {
                            return false;
                        }
                        if self.authorized || !self.rights_asking {
                            self.try_start_cm(
                                self.lr.my_id.to_owned(),
                                self.lr.my_name.to_owned(),
                                self.lr.avatar_image.clone(),
                                self.authorized,
                            );
                        }
                        if !tfa.hwid.is_empty() && Self::enable_trusted_devices() {
                            Config::add_trusted_device(TrustedDevice {
                                hwid: tfa.hwid,
                                time: hbb_common::get_time(),
                                id: self.lr.my_id.clone(),
                                name: self.lr.my_name.clone(),
                                platform: self.lr.my_platform.clone(),
                            });
                        }
                    }
                    TfaVerdict::Wrong => {
                        self.update_failure(failure, false, 1);
                        self.tfa_wrong_codes += 1;
                        if tfa_wrong_codes_exhausted(self.tfa_wrong_codes) {
                            log::warn!("#{} closed: too many wrong 2FA codes on this connection", self.inner.id());
                            self.send_close_reason_no_retry(crate::client::LOGIN_MSG_2FA_WRONG).await;
                            return false;
                        }
                        self.send_login_error(crate::client::LOGIN_MSG_2FA_WRONG)
                            .await;
                    }
                }
            }
        } else if let Some(message::Union::InviteRequest(invite_req)) = msg.union {
            if self.authorized {
                log::warn!("#{} ignored an invite on a signed-in connection", self.inner.id());
                return true;
            }
            log::info!("[Connection] Received InviteRequest on server from_id={}, from_name='{}'",
                invite_req.from_id,
                invite_req.from_name
            );
            log::info!("#{} Set pending_invite_password. The connection is now marked as an invite.", self.inner.id());

            self.pending_invite_password_to_connect_to_inviter = Some(invite_req.password_to_connect.clone());
            self.try_start_cm(
                invite_req.from_id.clone(),
                invite_req.from_name.clone(),
                "".to_string(), // No avatar for invites
                false, // Not authorized yet
            );
            return true;
        } else if let Some(message::Union::TestDelay(t)) = msg.union {
            if t.from_client {
                let mut msg_out = Message::new();
                msg_out.set_test_delay(t);
                self.inner.send(msg_out.into());
            } else {
                if let Some(tm) = self.last_test_delay {
                    self.last_test_delay = None;
                    let new_delay = tm.elapsed().as_millis() as u32;
                    video_service::VIDEO_QOS
                        .lock()
                        .unwrap()
                        .user_network_delay(self.inner.id(), new_delay);
                    self.network_delay = new_delay;
                }
            }
        } else if let Some(message::Union::SwitchSidesResponse(_s)) = msg.union {
            log::info!("[Connection.rs] SwitchSidesResponse");
            if let Some(lr) = _s.lr.clone().take() {
                self.handle_login_request_without_validation(&lr).await;
                SWITCH_SIDES_UUID
                    .lock()
                    .unwrap()
                    .retain(|_, v| v.0.elapsed() < SWITCH_SIDES_VALID_DURATION);
                let uuid_old = SWITCH_SIDES_UUID.lock().unwrap().remove(&lr.my_id);
                let switch_kind = match (
                    uuid::Uuid::from_slice(_s.uuid.to_vec().as_ref()),
                    uuid_old,
                ) {
                    (Ok(uuid), Some((_, uuid_old, kind))) if uuid == uuid_old => Some(kind),
                    _ => None,
                };
                if let Some(kind) = switch_kind {
                    self.from_switch = true;
                    match kind {
                        SwitchKind::Control => {}
                        SwitchKind::ViewOnly { main_monitor_only } => {
                            self.main_monitor_only = main_monitor_only;
                            self.switch_view_only = true;
                            self.keyboard = false;
                            self.file = false;
                            self.restart = false;
                            self.recording = false;
                        }
                        SwitchKind::Return(grant) => {
                            self.switch_return = true;
                            self.limit_to_grant(grant);
                        }
                    }
                    if !self.send_logon_response().await {
                        return false;
                    }
                    self.send_denied_permissions().await;
                    self.try_start_cm(
                        lr.my_id.clone(),
                        lr.my_name.clone(),
                        lr.avatar_image.clone(),
                        true,
                    );
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    self.try_start_cm_ipc();
                } else {
                    log::warn!(
                        "#{} switch sides uuid unknown or expired for {}",
                        self.inner.id(),
                        lr.my_id
                    );
                    self.send_login_error("Connection failed").await;
                    sleep(1.).await;
                    return false;
                }
            }

        } else if self.authorized {
            if self.is_tunnel() {
                return true;
            }
            if !self.message_in_session_scope(&msg) {
                log::debug!("#{} dropped a message outside the session type", self.inner.id());
                return true;
            }
            #[cfg(windows)]
            if self.hold_cm_login && !Self::allowed_before_session_pick(&msg) {
                log::debug!("#{} dropped a message before the session pick", self.inner.id());
                return true;
            }
            match msg.union {
                #[allow(unused_mut)]
                Some(message::Union::MouseEvent(mut me)) => {
                    if self.is_authed_view_camera_conn() || self.file_transfer.is_some() || self.terminal {
                        return true;
                    }
                    #[cfg(target_os = "android")]
                    if !self.peer_keyboard_enabled() {
                        self.update_auto_disconnect_timer();
                        return true;
                    }
                    #[cfg(target_os = "android")]
                    if let Err(e) = call_main_service_pointer_input("mouse", me.mask, me.x, me.y) {
                        log::debug!("call_main_service_pointer_input fail:{}", e);
                    }
                    #[cfg(target_os = "macos")]
                    if self.peer_keyboard_enabled() && is_left_up(&me) {
                        self.warn_login_screen_input_blocked().await;
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if self.peer_keyboard_enabled() {
                        if is_left_up(&me) {
                            CLICK_TIME.store(get_time(), Ordering::SeqCst);
                        } else {
                            MOUSE_MOVE_TIME.store(get_time(), Ordering::SeqCst);
                        }
                        #[cfg(target_os = "macos")]
                        self.retina.on_mouse_event(&mut me, self.display_idx);
                        self.input_mouse(
                            me,
                            self.inner.id(),
                            self.lr.my_name.clone(),
                            self.peer_argb,
                            true,
                            self.show_my_cursor,
                        );
                    } else if self.show_my_cursor {
                        #[cfg(target_os = "macos")]
                        self.retina.on_mouse_event(&mut me, self.display_idx);
                        self.input_mouse(
                            me,
                            self.inner.id(),
                            self.lr.my_name.clone(),
                            self.peer_argb,
                            false,
                            true,
                        );
                    }
                    self.update_auto_disconnect_timer();
                }
                Some(message::Union::PointerDeviceEvent(pde)) => {
                    if self.is_authed_view_camera_conn() || self.file_transfer.is_some() || self.terminal {
                        return true;
                    }
                    #[cfg(target_os = "android")]
                    if !self.peer_keyboard_enabled() {
                        self.update_auto_disconnect_timer();
                        return true;
                    }
                    #[cfg(target_os = "android")]
                    if let Err(e) = match pde.union {
                        Some(pointer_device_event::Union::TouchEvent(touch)) => match touch.union {
                            Some(touch_event::Union::PanStart(pan_start)) => {
                                call_main_service_pointer_input(
                                    "touch",
                                    4,
                                    pan_start.x,
                                    pan_start.y,
                                )
                            }
                            Some(touch_event::Union::PanUpdate(pan_update)) => {
                                call_main_service_pointer_input(
                                    "touch",
                                    5,
                                    pan_update.x,
                                    pan_update.y,
                                )
                            }
                            Some(touch_event::Union::PanEnd(pan_end)) => {
                                call_main_service_pointer_input("touch", 6, pan_end.x, pan_end.y)
                            }
                            _ => Ok(()),
                        },
                        _ => Ok(()),
                    } {
                        log::debug!("call_main_service_pointer_input fail:{}", e);
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if self.peer_keyboard_enabled() {
                        MOUSE_MOVE_TIME.store(get_time(), Ordering::SeqCst);
                        self.input_pointer(pde, self.inner.id());
                    }
                    self.update_auto_disconnect_timer();
                }
                #[cfg(any(target_os = "ios"))]
                Some(message::Union::KeyEvent(..)) => {}
                #[cfg(any(target_os = "android"))]
                Some(message::Union::KeyEvent(mut me)) => {
                    if self.is_authed_view_camera_conn() || self.file_transfer.is_some() || self.terminal {
                        return true;
                    }
                    if !self.peer_keyboard_enabled() {
                        return true;
                    }
                    let key = match me.mode.enum_value() {
                        Ok(KeyboardMode::Map) => {
                            Some(crate::keyboard::keycode_to_rdev_key(me.chr()))
                        }
                        Ok(KeyboardMode::Translate) => {
                            if let Some(key_event::Union::Chr(code)) = me.union {
                                Some(crate::keyboard::keycode_to_rdev_key(code & 0x0000FFFF))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                    .filter(crate::keyboard::is_modifier);

                    let is_press =
                        (me.press || me.down) && !(crate::is_modifier(&me) || key.is_some());

                    if let Some(key) = key {
                        if is_press {
                            self.pressed_modifiers.insert(key);
                        } else {
                            self.pressed_modifiers.remove(&key);
                        }
                    }

                    let mut modifiers = vec![];

                    for key in self.pressed_modifiers.iter() {
                        if let Some(control_key) = map_key_to_control_key(key) {
                            modifiers.push(EnumOrUnknown::new(control_key));
                        }
                    }

                    me.modifiers = modifiers;

                    let encode_result = me.write_to_bytes();

                    match encode_result {
                        Ok(data) => {
                            let result = call_main_service_key_event(&data);
                            if let Err(e) = result {
                                log::debug!("call_main_service_key_event fail: {}", e);
                            }
                        }
                        Err(e) => {
                            log::debug!("encode key event fail: {}", e);
                        }
                    }
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                Some(message::Union::KeyEvent(me)) => {
                    if self.is_authed_view_camera_conn() || self.file_transfer.is_some() || self.terminal {
                        return true;
                    }
                    #[cfg(target_os = "macos")]
                    if self.peer_keyboard_enabled() {
                        self.warn_login_screen_input_blocked().await;
                    }
                    if self.peer_keyboard_enabled() {
                        // https://github.com/rustdesk/rustdesk/issues/8633
                        MOUSE_MOVE_TIME.store(get_time(), Ordering::SeqCst);

                        let key = match me.mode.enum_value() {
                            Ok(KeyboardMode::Map) => {
                                Some(crate::keyboard::keycode_to_rdev_key(me.chr()))
                            }
                            Ok(KeyboardMode::Translate) => {
                                if let Some(key_event::Union::Chr(code)) = me.union {
                                    Some(crate::keyboard::keycode_to_rdev_key(code & 0x0000FFFF))
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        }
                        .filter(crate::keyboard::is_modifier);

                        // handle all down as press
                        // fix unexpected repeating key on remote linux, seems also fix abnormal alt/shift, which
                        // make sure all key are released
                        // https://github.com/rustdesk/rustdesk/issues/6793
                        let is_press = if cfg!(any(target_os = "linux", target_os = "freebsd")) {
                            (me.press || me.down) && !(crate::is_modifier(&me) || key.is_some())
                        } else {
                            me.press
                        };
                        
                        if let Some(key) = key {
                            if is_press {
                                self.pressed_modifiers.insert(key);
                            } else {
                                self.pressed_modifiers.remove(&key);
                            }
                        }

                        if is_press {
                            match me.union {
                                Some(key_event::Union::Unicode(_))
                                | Some(key_event::Union::Seq(_)) => {
                                    self.input_key(me, false);
                                }
                                _ => {
                                    self.input_key(me, true);
                                }
                            }
                        } else {
                            self.input_key(me, false);
                        }
                    }
                    self.update_auto_disconnect_timer();
                }
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                Some(message::Union::OsLogin(login)) => {
                    if self.peer_keyboard_enabled() {
                        self.type_auto_login_password(login.password).await;
                    }
                    self.update_auto_disconnect_timer();
                }
                Some(message::Union::Clipboard(cb)) => {
                    if self.clipboard && self.is_authed_remote_conn() {
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        update_clipboard(vec![cb], ClipboardSide::Host);
                        // ios as the controlled side is actually not supported for now.
                        // The following code is only used to preserve the logic of handling text clipboard on mobile.
                        #[cfg(target_os = "ios")]
                        {
                            let content = if cb.compress {
                                hbb_common::compress::decompress(&cb.content)
                            } else {
                                cb.content.into()
                            };
                            if let Ok(content) = String::from_utf8(content) {
                                let data =
                                    HashMap::from([("name", "clipboard"), ("content", &content)]);
                                if let Ok(data) = serde_json::to_string(&data) {
                                    let _ = crate::flutter::push_global_event(
                                        crate::flutter::APP_TYPE_MAIN,
                                        data,
                                    );
                                }
                            }
                        }
                        #[cfg(target_os = "android")]
                        crate::clipboard::handle_msg_clipboard(cb);
                    }
                }
                Some(message::Union::MultiClipboards(_mcb)) => {
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if self.clipboard && self.is_authed_remote_conn() {
                        crate::clipboard::update_clipboard_from(
                            _mcb.clipboards,
                            ClipboardSide::Host,
                            self.clipboard_origin(),
                            _mcb.relays,
                        );
                    }
                    #[cfg(target_os = "android")]
                    if self.clipboard && self.is_authed_remote_conn() {
                        crate::clipboard::handle_msg_multi_clipboards(_mcb);
                    }
                }
                #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                Some(message::Union::Cliprdr(clip)) => {
                    if let Some(clip) = msg_2_clip(clip) {
                        #[cfg(target_os = "windows")]
                        {
                            self.send_to_cm(ipc::Data::ClipboardFile(clip));
                        }
                        #[cfg(feature = "unix-file-copy-paste")]
                        if self.lr.cross_platform_file_clipboard && !self.file_clipboard_refused() {
                            let mut out_msgs = vec![];

                            #[cfg(target_os = "macos")]
                            if clipboard::platform::unix::macos::should_handle_msg(&clip) {
                                if let Err(e) = clipboard::ContextSend::make_sure_enabled() {
                                    log::error!("failed to restart clipboard context: {}", e);
                                } else {
                                    let _ =
                                        clipboard::ContextSend::proc(|context| -> ResultType<()> {
                                            context
                                                .server_clip_file(self.inner.id(), clip)
                                                .map_err(|e| e.into())
                                        });
                                }
                            } else {
                                out_msgs = unix_file_clip::serve_clip_messages(
                                    ClipboardSide::Host,
                                    clip,
                                    self.inner.id(),
                                );
                            }

                            #[cfg(not(target_os = "macos"))]
                            {
                                out_msgs = unix_file_clip::serve_clip_messages(
                                    ClipboardSide::Host,
                                    clip,
                                    self.inner.id(),
                                );
                            }

                            for msg in out_msgs.into_iter() {
                                if let Some(message::Union::Cliprdr(cliprdr)) = msg.union.as_ref() {
                                    if let Some(cliprdr::Union::Files(_)) =
                                        cliprdr.union.as_ref()
                                    {
                                        continue;
                                    }
                                }
                                let _ = self.send(msg).await;
                            }
                        }
                    }
                }
                Some(message::Union::FileAction(fa)) => {
                    log::info!("[handle_msg_from_peer] FileAction");
                    if self.file_transfer.is_some() {
                        log::info!("[handle_msg_from_peer] file_transfer.is_some()");
                        if !self.file_transfer_allowed() {
                            self.close_file_transfer_denied().await;
                            return false;
                        }
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if let Some(job_id) = file_action_changes_files(&fa) {
                            if self.fs_changes_blocked() {
                                let _ = self
                                    .send(fs::new_error(
                                        job_id,
                                        "Files cannot be changed while no user is logged in",
                                        0,
                                    ))
                                    .await;
                                return true;
                            }
                        }
                        if self.delayed_read_dir.is_some() {
                            if let Some(file_action::Union::ReadDir(rd)) = fa.union {
                                self.delayed_read_dir = Some((rd.path, rd.include_hidden));
                            }
                            return true;
                        }
                        if crate::get_builtin_option(keys::OPTION_ONE_WAY_FILE_TRANSFER) == "Y" {
                            let mut job_id = None;
                            match &fa.union {
                                Some(file_action::Union::Send(s)) => {
                                    job_id = Some(s.id);
                                }
                                Some(file_action::Union::RemoveFile(rf)) => {
                                    job_id = Some(rf.id);
                                }
                                Some(file_action::Union::Rename(r)) => {
                                    job_id = Some(r.id);
                                }
                                Some(file_action::Union::Create(c)) => {
                                    job_id = Some(c.id);
                                }
                                Some(file_action::Union::RemoveDir(rd)) => {
                                    job_id = Some(rd.id);
                                }
                                _ => {}
                            }
                            if let Some(job_id) = job_id {
                                let _ = self.send(fs::new_error(job_id, "one-way-file-transfer-tip", 0))
                                    .await;
                                return true;
                            }
                        }
                        #[cfg(target_os = "macos")]
                        if self.shared_files.is_some() {
                            self.log_shared_file_action(&fa);
                            let mut out = Message::new();
                            out.set_file_action(fa);
                            return self.forward_to_user_files(out).await;
                        }
                        #[cfg(target_os = "android")]
                        {
                            let (paths, job_id): (Vec<String>, i32) = match &fa.union {
                                Some(file_action::Union::ReadEmptyDirs(rd)) => {
                                    (vec![rd.path.clone()], -1)
                                }
                                Some(file_action::Union::SearchDir(s)) => (vec![s.path.clone()], s.id),
                                Some(file_action::Union::AllFiles(f)) => (vec![f.path.clone()], f.id),
                                Some(file_action::Union::Send(s))
                                    if JobType::from_proto(s.file_type) == JobType::Generic =>
                                {
                                    (vec![s.path.clone()], s.id)
                                }
                                Some(file_action::Union::Receive(r)) => (
                                    std::iter::once(r.path.clone())
                                        .chain(r.files.iter().map(|f| {
                                            std::path::Path::new(&r.path)
                                                .join(&f.name)
                                                .to_string_lossy()
                                                .into_owned()
                                        }))
                                        .collect(),
                                    r.id,
                                ),
                                Some(file_action::Union::RemoveDir(d)) => (vec![d.path.clone()], d.id),
                                Some(file_action::Union::RemoveFile(f)) => (vec![f.path.clone()], f.id),
                                Some(file_action::Union::Create(c)) => (vec![c.path.clone()], c.id),
                                Some(file_action::Union::Rename(r)) => (
                                    vec![
                                        r.path.clone(),
                                        std::path::Path::new(&r.path)
                                            .parent()
                                            .map(|p| p.join(&r.new_name).to_string_lossy().into_owned())
                                            .unwrap_or_default(),
                                    ],
                                    r.id,
                                ),
                                _ => (Vec::new(), -1),
                            };
                            if paths
                                .iter()
                                .any(|p| !crate::common::is_peer_path_allowed(p, false))
                            {
                                log::warn!("Rejected a file action on a private app path");
                                if job_id >= 0 {
                                    let _ = self
                                        .send(fs::new_error(job_id, "Permission denied", -1))
                                        .await;
                                }
                                return true;
                            }
                        }
                        match fa.union {
                            Some(file_action::Union::ReadEmptyDirs(rd)) => {
                                self.read_empty_dirs(&rd.path, rd.include_hidden);
                            }
                            Some(file_action::Union::ReadDir(rd)) => {
                                self.read_dir(&rd.path, rd.include_hidden);
                            }
                            Some(file_action::Union::SearchDir(s)) => {
                                self.search_dir(s.id, &s.path, &s.pattern, s.include_hidden);
                            }
                            Some(file_action::Union::AllFiles(f)) => {
                                match fs::get_recursive_files(&f.path, f.include_hidden) {
                                    Err(err) => {
                                        let _ = self.send(fs::new_error(f.id, err, -1)).await;
                                    }
                                    Ok(files) => {
                                        let _ = self.send(fs::new_dir(f.id, f.path, files)).await;
                                    }
                                }
                            }
                            Some(file_action::Union::Send(s)) => {
                                // server to client
                                let id = s.id;
                                let od = can_enable_overwrite_detection(get_version_number(
                                    &self.lr.version,
                                ));
                                let allow_bundle = fs::can_bundle_transfer(get_version_number(
                                    &self.lr.version,
                                ));
                                let path = s.path.clone();
                                let r#type = JobType::from_proto(s.file_type);
                                let data_source;
                                match r#type {
                                    JobType::Generic => {
                                        data_source =
                                            fs::DataSource::FilePath(PathBuf::from(&path));
                                    }
                                    JobType::Printer => {
                                        if let Some((_, _, data)) = self
                                            .printer_data
                                            .iter()
                                            .position(|(_, p, _)| *p == path)
                                            .map(|index| self.printer_data.remove(index))
                                        {
                                            data_source = fs::DataSource::MemoryCursor(
                                                std::io::Cursor::new(data),
                                            );
                                        } else {
                                            // Ignore this message if the printer data is not found
                                            return true;
                                        }
                                    }
                                };
                                match fs::TransferJob::new_read(
                                    id,
                                    r#type,
                                    "".to_string(),
                                    data_source,
                                    s.file_num,
                                    s.include_hidden,
                                    false,
                                    od,
                                    allow_bundle,
                                ) {
                                    Err(err) => {
                                        log::error!(
                                            "[Connection::on_message] Failed to create TransferJob::new_read for path '{}': {}",
                                            &path, err
                                        );
                                        let _ = self.send(fs::new_error(id, err, 0)).await;
                                    }
                                    Ok(mut job) => {
                                        log::info!(
                                            "[Connection::on_message] Successfully created TransferJob::new_read for path '{}'. Job files: {:?}",
                                            &path, job.files().iter().map(|f| &f.name).collect::<Vec<_>>()
                                        );
                                        let _ = self.send(fs::new_dir2(id, path, job.files().to_vec(), job.is_bundle()))
                                            .await;
                                        let mut _files = job.files().to_owned();
                                        job.is_remote = true;
                                        job.conn_id = self.inner.id();
                                        self.read_jobs.push(job);
                                        self.file_timer =
                                            crate::rustdesk_interval(time::interval(MILLI1));
                                        #[cfg(not(target_os = "ios"))]
                                        crate::dashboard::log_file_transfer(
                                            "download",
                                            &s.path,
                                            _files.iter().map(|f| (f.name.clone(), f.size as i64)).collect(),
                                            self.lr.my_name.clone(),
                                        );
                                    }
                                }
                                self.file_transferred = true;
                            }
                            Some(file_action::Union::Receive(r)) => {
                                // client to server
                                // note: 1.1.10 introduced identical file detection, which breaks original logic of send/recv files
                                // whenever got send/recv request, check peer version to ensure old version
                                let od = can_enable_overwrite_detection(get_version_number(
                                    &self.lr.version,
                                ));
                                self.send_fs(ipc::FS::NewWrite {
                                    path: r.path.clone(),
                                    id: r.id,
                                    file_num: r.file_num,
                                    files: r
                                        .files
                                        .to_vec()
                                        .drain(..)
                                        .map(|f| (f.name, f.modified_time))
                                        .collect(),
                                    overwrite_detection: od,
                                    total_size: r.total_size,
                                    conn_id: self.inner.id(),
                                    is_bundle: r.is_bundle,
                                });
                                #[cfg(not(target_os = "ios"))]
                                crate::dashboard::log_file_transfer(
                                    "upload",
                                    &r.path,
                                    r.files.iter().map(|f| (f.name.clone(), f.size as i64)).collect(),
                                    self.lr.my_name.clone(),
                                );
                                self.file_transferred = true;
                            }
                            Some(file_action::Union::RemoveDir(d)) => {
                                self.send_fs(ipc::FS::RemoveDir {
                                    path: d.path.clone(),
                                    id: d.id,
                                    recursive: d.recursive,
                                });
                                self.file_remove_log_control.on_remove_dir(d);
                            }
                            Some(file_action::Union::RemoveFile(f)) => {
                                self.send_fs(ipc::FS::RemoveFile {
                                    path: f.path.clone(),
                                    id: f.id,
                                    file_num: f.file_num,
                                });
                                self.file_remove_log_control.on_remove_file(f);
                            }
                            Some(file_action::Union::Create(c)) => {
                                self.send_fs(ipc::FS::CreateDir {
                                    path: c.path.clone(),
                                    id: c.id,
                                });
                                self.send_to_cm(ipc::Data::FileTransferLog((
                                    "create_dir".to_string(),
                                    serde_json::to_string(&FileActionLog {
                                        id: c.id,
                                        conn_id: self.inner.id(),
                                        path: c.path,
                                        dir: true,
                                    })
                                    .unwrap_or_default(),
                                )));
                            }
                            Some(file_action::Union::Cancel(c)) => {
                                self.send_fs(ipc::FS::CancelWrite { id: c.id });
                                if let Some(job) = fs::get_job_immutable(c.id, &self.read_jobs) {
                                    self.send_to_cm(ipc::Data::FileTransferLog((
                                        "transfer".to_string(),
                                        fs::serialize_transfer_job(job, false, true, ""),
                                    )));
                                }
                                fs::remove_job(c.id, &mut self.read_jobs);
                            }
                            Some(file_action::Union::SendConfirm(r)) => {
                                if let Some(job) = fs::get_job(r.id, &mut self.read_jobs) {
                                    job.confirm(&r).await;
                                } else {
                                    if let Ok(sc) = r.write_to_bytes() {
                                        self.send_fs(ipc::FS::SendConfirm(sc));
                                    }
                                }
                            }                            
                            Some(file_action::Union::Rename(r)) => {
                                self.send_fs(ipc::FS::Rename {
                                    id: r.id,
                                    path: r.path.clone(),
                                    new_name: r.new_name.clone(),
                                });
                                self.send_to_cm(ipc::Data::FileTransferLog((
                                    "rename".to_string(),
                                    serde_json::to_string(&FileRenameLog {
                                        conn_id: self.inner.id(),
                                        path: r.path,
                                        new_name: r.new_name,
                                    })
                                    .unwrap_or_default(),
                                )));
                            }
                            _ => {}
                        }
                    }
                }
                #[cfg(windows)]
                Some(message::Union::UsbStream(stream)) => {
                    let rights = self.usb_rights();
                    let tx = self.inner.tx.clone();
                    let emit: crate::usb_share::link::Emit = Arc::new(move |out| {
                        if let Some(tx) = &tx {
                            let _ = tx.send((Instant::now(), Arc::new(crate::usb_share::to_message(out))));
                        }
                    });
                    let tx_cm = self.tx_to_cm.clone();
                    let conn_id = self.inner.id();
                    let peer_id = self.lr.my_id.clone();
                    let peer_name = self.lr.my_name.clone();
                    self.usb.handle(stream, rights, emit, move || {
                        Arc::new(move |names, attached| {
                            tx_cm.send(ipc::Data::UsbDevices { id: conn_id, names }).ok();
                            if let Some(device) = attached {
                                crate::dashboard::queue_usb_attached(&peer_id, &peer_name, &device);
                            }
                        })
                    });
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                Some(message::Union::TerminalAction(action)) => {
                    log::debug!("Received TerminalAction: terminal={}, authorized={}", self.terminal, self.authorized);
                    #[cfg(target_os = "macos")]
                    if self.terminal && self.authorized && self.shared_terminal.is_some() {
                        return self.forward_to_user_terminal(action).await;
                    }
                    if self.terminal && self.authorized {
                        let mut proxy = crate::terminal_service::TerminalServiceProxy::new(
                            self.terminal_service_id.clone(), None, None,
                        );
                        match proxy.handle_action(&action) {
                            Ok(Some(response)) => {
                                let mut msg_out = Message::new();
                                msg_out.set_terminal_response(response);
                                let _ = self.send(msg_out).await;
                            }
                            Ok(None) => {}
                            Err(e) => { log::error!("Terminal action error: {}", e); }
                        }
                        for response in proxy.read_outputs() {
                            let mut msg_out = Message::new();
                            msg_out.set_terminal_response(response);
                            let _ = self.send(msg_out).await;
                        }
                    }
                }
                Some(message::Union::FileResponse(_))
                    if self.file_transfer.is_some() && !self.file_transfer_allowed() =>
                {
                    self.close_file_transfer_denied().await;
                    return false;
                }
                #[cfg(target_os = "macos")]
                Some(message::Union::FileResponse(fr)) if self.shared_files.is_some() => {
                    let mut out = Message::new();
                    out.set_file_response(fr);
                    return self.forward_to_user_files(out).await;
                }
                Some(message::Union::FileResponse(fr)) => match fr.union {
                    Some(file_response::Union::Block(block)) => {
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        {
                            while self.fs_write_backlog.load(Ordering::SeqCst)
                                >= MAX_FS_WRITE_BACKLOG
                                && !self.tx_to_cm.is_closed()
                            {
                                sleep(0.02).await;
                            }
                            self.fs_write_backlog
                                .fetch_add(block.data.len(), Ordering::SeqCst);
                        }
                        self.send_fs(ipc::FS::WriteBlock {
                            id: block.id,
                            file_num: block.file_num,
                            data: block.data,
                            compressed: block.compressed,
                        });
                    }
                    Some(file_response::Union::Done(d)) => {
                        self.send_fs(ipc::FS::WriteDone {
                            id: d.id,
                            file_num: d.file_num,
                        });
                    }
                    Some(file_response::Union::Digest(d)) => self.send_fs(ipc::FS::CheckDigest {
                        id: d.id,
                        file_num: d.file_num,
                        file_size: d.file_size,
                        last_modified: d.last_modified,
                        is_upload: true,
                        is_resume: d.is_resume,
                    }),
                    Some(file_response::Union::Error(e)) => {
                        self.send_fs(ipc::FS::WriteError {
                            id: e.id,
                            file_num: e.file_num,
                            err: e.error,
                        });
                    }
                    _ => {}
                },
                Some(message::Union::Misc(misc)) => match misc.union {
                    Some(misc::Union::SwitchDisplay(s)) => {
                        self.handle_switch_display(s).await;
                    }
                    Some(misc::Union::CaptureDisplays(displays)) => {
                        if self.file_transfer.is_none() {
                            let add = displays.add.iter().map(|d| self.viewer_display(*d as usize)).collect::<Vec<_>>();
                            let sub = if self.only_display.is_some() { Vec::new() } else { displays.sub.iter().map(|d| *d as usize).collect::<Vec<_>>() };
                            let set = displays.set.iter().map(|d| self.viewer_display(*d as usize)).collect::<Vec<_>>();
                            self.capture_displays(&add, &sub, &set).await;
                        }
                    }
                    #[cfg(windows)]
                    Some(misc::Union::ToggleVirtualDisplay(t)) => {
                        self.toggle_virtual_display(t).await;
                    }
                    Some(misc::Union::TogglePrivacyMode(t)) => {
                        self.toggle_privacy_mode(t).await;
                    }
                    Some(misc::Union::FileOfferReceived(_)) => {
                        self.send_to_cm(ipc::Data::FileOfferReceived);
                    }
                    Some(misc::Union::DirectOffer(offer)) => {
                        if self.direct_link.is_none() && self.stream.is_secured() {
                            let mut inner = self.inner.clone();
                            self.direct_link = Some(crate::direct_probe::answer_offer(offer, move |msg| inner.send(msg.into())));
                        }
                    }
                    Some(misc::Union::LaneOffer(offer)) => {
                        if let Some(addr) = self.lane_dial.take() {
                            if self.file_transfer.is_some() && self.stream.is_secured() && crate::lanes::host_can_dial(Some(addr)) {
                                self.lane_host = crate::lanes::start_host(addr, &offer);
                            }
                        }
                    }
                    Some(misc::Union::LaneStep(step)) => {
                        let host = self.lane_host.take();
                        if step.step == crate::lanes::STEP_SWITCH {
                            if self.stream.reads_moved() {
                                log::warn!("[lanes] move (host): the session already moved, closing");
                                return false;
                            }
                            let lanes = match host {
                                Some(mut host) => hbb_common::timeout(crate::lanes::SWITCH_WAIT_MS, host.take(step.lanes)).await.ok().flatten(),
                                None => None,
                            };
                            let Some(lanes) = lanes else {
                                log::warn!("[lanes] move (host): the viewer moved but the lanes are not ready, closing");
                                return false;
                            };
                            let count = lanes.len();
                            let (reads, writes) = hbb_common::lanes::join(lanes);
                            self.stream.move_reads_to(reads);
                            if self.stream.send(&crate::lanes::step_message(crate::lanes::STEP_SWITCH, step.lanes)).await.is_err() {
                                return false;
                            }
                            self.stream.move_writes_to(writes);
                            log::info!("[lanes] move (host): the session now runs on {} lanes", count);
                        }
                    }
                    Some(misc::Union::DirectStep(step)) => {
                        if step != crate::direct_probe::STEP_SWITCH {
                            if let Some(link) = &self.direct_link {
                                link.on_step(step);
                            }
                        } else if !self.stream.reads_moved() {
                            let stream = hbb_common::timeout(2_000, crate::direct_probe::next_stream(&mut self.direct_link)).await;
                            let Ok(stream) = stream else {
                                log::warn!("[direct] move (host): the viewer moved but no direct link is ready, closing");
                                return false;
                            };
                            let (reads, writes) = crate::direct_probe::split(stream, crate::direct_probe::HOST_LINK_STALL);
                            self.direct_backlog = Some(writes.backlog());
                            self.direct_activity = Some(reads.activity());
                            self.stream.move_reads_to(reads);
                            if self.stream.send(&crate::direct_probe::step_message(crate::direct_probe::STEP_SWITCH)).await.is_err() {
                                return false;
                            }
                            self.stream.move_writes_to(writes);
                            log::info!("[direct] move (host): the session now runs on the direct link");
                        }
                    }
                    Some(misc::Union::ChatMessage(c)) => {
                        self.send_to_cm(ipc::Data::ChatMessage { text: c.text });
                        self.chat_unanswered = true;
                        self.update_auto_disconnect_timer();
                    }
                    Some(misc::Union::SessionNote(n)) => {
                        #[cfg(not(target_os = "ios"))]
                        crate::dashboard::queue_session_note(n.note, n.billable, "");
                    }
                    Some(misc::Union::RecordingFinished(r)) => {
                        #[cfg(not(target_os = "ios"))]
                        crate::dashboard::queue_relayed_recording(r, &self.lr.my_name);
                    }
                    Some(misc::Union::Option(o)) => {
                        if let Some(o) = self.scoped_options(o) {
                            self.update_options(&o).await;
                        }
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(misc::Union::Annotation(a)) => {
                        self.handle_annotation(a).await;
                        self.update_auto_disconnect_timer();
                    }
                    Some(misc::Union::RefreshVideo(r)) => {
                        if r {
                            // Refresh all videos.
                            // Compatibility with old versions and the desktop remote window.
                            self.refresh_video_display(None);
                        }
                        self.update_auto_disconnect_timer();
                    }
                    Some(misc::Union::RefreshVideoDisplay(display)) => {
                        self.refresh_video_display(Some(self.viewer_display(display as usize)));
                        self.update_auto_disconnect_timer();
                    }
                    Some(misc::Union::VideoReceived(_)) => {
                        video_service::notify_video_frame_fetched(
                            self.inner.id,
                            Some(Instant::now().into()),
                        );
                    }
                    Some(misc::Union::CloseReason(_)) => {
                        self.on_close("Peer close", true).await;
                        raii::AuthedConnID::check_remove_session(
                            self.inner.id(),
                            self.session_key(),
                        );
                        return false;
                    }

                    Some(misc::Union::RestartRemoteDevice(_)) => {
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if self.restart {
                            let mut inner = self.inner.clone();
                            tokio::spawn(async move {
                                match crate::platform::reboot().await {
                                    Ok(_) => log::info!("Restart by the peer"),
                                    Err(e) => {
                                        log::error!("Failed to restart: {}", e);
                                        inner.send(Arc::new(message_box(
                                            "custom-error-nocancel-nook-hasclose",
                                            "Restart Remote Device",
                                            &hbb_common::brand::text(
                                                crate::client::RESTART_FAILED_TIP,
                                            ),
                                        )));
                                    }
                                }
                            });
                        }
                    }
                    #[cfg(windows)]
                    Some(misc::Union::ElevationRequest(r)) => match r.union {
                        Some(elevation_request::Union::Direct(_)) => {
                            self.handle_elevation_request(portable_client::StartPara::Direct)
                                .await;
                        }
                        Some(elevation_request::Union::Logon(r)) => {
                            self.handle_elevation_request(portable_client::StartPara::Logon(
                                r.username, r.password,
                            ))
                            .await;
                        }
                        _ => {}
                    },
                    #[cfg(windows)]
                    Some(misc::Union::RestartRemoteDeviceSafeMode(_)) => {
                        if self.restart {
                            match crate::platform::restart_in_safe_mode() {
                                Ok(_) => log::info!("Restart in Safe Mode by the peer"),
                                Err(e) => log::error!("Failed to restart in Safe Mode: {}", e),
                            }
                        }
                    }
                    Some(misc::Union::AudioFormat(format)) => {
                        if !self.disable_audio && self.voice_calling {
                            // Drop the audio sender previously.
                            drop(std::mem::replace(&mut self.audio_sender, None));
                            self.audio_sender = Some(start_audio_thread());
                            self.audio_sender
                                .as_ref()
                                .map(|a| allow_err!(a.send(MediaData::AudioFormat(format))));
                        }
                    }
					// NOTE: commented to be able to send the SwitchSidesRequiest from the rust version
                    // #[cfg(feature = "flutter")]
                    Some(misc::Union::SwitchSidesRequest(s)) => {
                        log::info!("[SwitchSides Peer] Received MISC SwitchSidesRequest with UUID: {:?}", s.uuid);
                        if !Connection::permission("enable-switch-sides") || !self.rights_allow("switch_sides") {
                            log::info!("[SwitchSides] refused, disabled for this client");
                        } else if let Ok(uuid) = uuid::Uuid::from_slice(&s.uuid.to_vec()[..]) {
                            let peer_id = self.lr.my_id.clone();
                            let uuid_str = uuid.to_string();
                            let grant = (self.is_authed_remote_conn() && !self.switch_view_only)
                                .then(|| self.session_grant());
                            remember_switch_return(&peer_id, grant);
                            crate::server::authorize_outgoing_switch(peer_id.clone());
                            // Close old session FIRST so the remote server is free to accept
                            // the new incoming connection (fixes first-attempt failure)
                            log::info!("[SwitchSides] Closing old session before spawning new client");
                            self.send_close_reason_no_retry("").await;
                            self.on_close("switch sides", false).await;
                            // Brief delay to let the remote side clean up
                            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                            crate::run_me(vec![
                                "--connect",
                                &peer_id,
                                "--switch_uuid",
                                &uuid_str,
                            ])
                            .ok();
                            log::info!("[SwitchSides] Spawned new client: {} - {}", &peer_id, &uuid_str);
                            return false;
                        }
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(misc::Union::ChangeResolution(r)) => self.change_resolution(None, &r),
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(misc::Union::ChangeDisplayResolution(dr)) => {
                        self.change_resolution(Some(self.viewer_display(dr.display as usize)), &dr.resolution)
                    }
                    Some(misc::Union::AutoAdjustFps(fps)) => video_service::VIDEO_QOS
                        .lock()
                        .unwrap()
                        .user_auto_adjust_fps(self.inner.id(), fps),
                    Some(misc::Union::ClientRecordStatus(status)) => video_service::VIDEO_QOS
                        .lock()
                        .unwrap()
                        .user_record(self.inner.id(), status),
                    #[cfg(windows)]
                    Some(misc::Union::SelectedSid(sid)) => {
                        if self.pending_invite_password_to_connect_to_inviter.is_some() {
                            return true;
                        }
                        if let Some(current_process_sid) =
                            crate::platform::get_current_process_session_id()
                        {
                            let sessions = crate::platform::get_available_sessions(false);
                            let held_cm_login = if self.hold_cm_login {
                                self.hold_cm_login = false;
                                self.held_cm_login.take()
                            } else {
                                None
                            };
                            if self.may_bind_session_agent()
                                && !self.services_subed
                                && current_process_sid != sid
                                && self.offered_sessions.contains(&sid)
                                && sessions.iter().any(|e| e.sid == sid)
                            {
                                match BoundSession::claim(sid, self.inner.id(), &self.lr.my_id, true) {
                                    Some(bound) => {
                                        self.bind_session_agent(sid, bound, false);
                                        self.join_session_people(sid);
                                        return true;
                                    }
                                    None => {
                                        log::info!("#{} session {} already has a technician", self.inner.id(), sid);
                                        self.send_close_reason_no_retry(SESSION_TAKEN).await;
                                        return false;
                                    }
                                }
                            }
                            if current_process_sid != sid && !recording_ready_if_needed() {
                                log::warn!(
                                    "#{} cannot record session {} privately, closing",
                                    self.inner.id(),
                                    sid
                                );
                                self.send_close_reason_no_retry(RECORDING_NOT_READY).await;
                                return false;
                            }
                            if crate::platform::is_installed()
                                && crate::platform::is_share_rdp()
                                && !crate::platform::multi_session_enabled()
                                && raii::AuthedConnID::non_port_forward_conn_count() == 1
                                && sessions.len() > 1
                                && current_process_sid != sid
                                && sessions.iter().any(|e| e.sid == sid)
                            {
                                std::thread::spawn(move || {
                                    let _ = ipc::connect_to_user_session(Some(sid));
                                });
                                return false;
                            }
                            if crate::platform::multi_session_enabled() && current_process_sid != sid {
                                log::warn!("#{} could not open session {}, closing", self.inner.id(), sid);
                                self.send_close_reason_no_retry(SESSION_AGENT_FAILED).await;
                                return false;
                            }
                            if let Some((peer_id, name, avatar_image, authorized)) = held_cm_login {
                                self.try_start_cm(peer_id, name, avatar_image, authorized);
                            }
                            self.join_session_people(current_process_sid);
                            if let Some(o) = self.options_in_login.take().and_then(|o| self.scoped_options(o)) {
                                self.update_options(&o).await;
                            }
                            if self.file_transfer.is_some() {
                                if let Some((dir, show_hidden)) = self.delayed_read_dir.take() {
                                    self.read_dir(&dir, show_hidden);
                                }
                            } else if self.view_camera {
                                self.try_sub_camera_displays();
                            } else {
                                self.try_sub_monitor_services();
                            }
                        }
                    }
                    Some(misc::Union::MessageQuery(mq)) => {
                        if let Some(msg_out) = video_service::make_display_changed_msg(
                            mq.switch_display as _,
                            None,
                            self.video_source(),
                        ) {
                            let _ = self.send(msg_out).await;
                        }
                    }
                    #[cfg(not(target_os = "ios"))]
                    Some(misc::Union::LinkDashboardRequest(req)) => {
                        self.handle_link_dashboard_request(req.invite_code).await;
                    }
                    #[cfg(target_os = "ios")]
                    Some(misc::Union::LinkDashboardRequest(_)) => {
                        let mut resp = hbb_common::message_proto::LinkDashboardResponse::new();
                        resp.accepted = false;
                        resp.reason = "unsupported_platform".to_owned();
                        let mut misc = Misc::new();
                        misc.set_link_dashboard_response(resp);
                        let mut msg = Message::new();
                        msg.set_misc(misc);
                        let _ = self.send(msg).await;
                    }
                    _ => {}
                },
                Some(message::Union::AudioFrame(frame)) => {
                    if !self.disable_audio && self.voice_calling {
                        if let Some(sender) = &self.audio_sender {
                            allow_err!(sender.send(MediaData::AudioFrame(Box::new(frame))));
                        } else {
                            log::warn!(
                                "Processing audio frame without the voice call audio sender."
                            );
                        }
                    }
                }
                Some(message::Union::VoiceCallRequest(request)) => {
                    if request.is_connect {
                        if Connection::permission("enable-voice-call") {
                            self.voice_call_request_timestamp = Some(
                                NonZeroI64::new(request.req_timestamp)
                                    .unwrap_or(NonZeroI64::new(get_time()).unwrap()),
                            );
                            // Notify the connection manager.
                            self.send_to_cm(Data::VoiceCallIncoming);
                        } else {
                            let msg = new_voice_call_response(request.req_timestamp, false);
                            allow_err!(self.send(msg).await);
                        }
                    } else {
                        self.close_voice_call().await;
                    }
                }
                Some(message::Union::VoiceCallResponse(_response)) => {
                    // TODO: Maybe we can do a voice call from cm directly.
                }
                Some(message::Union::ScreenshotRequest(request)) => {
                    if !self.screenshot_display_exists(request.display) {
                        let mut response = ScreenshotResponse::new();
                        response.sid = request.sid;
                        response.msg =
                            "Failed to take screenshot, please try again later.".to_owned();
                        let mut msg_out = Message::new();
                        msg_out.set_screenshot_response(response);
                        allow_err!(self.send(msg_out).await);
                        return true;
                    }
                    if self.file_transfer.is_none() {
                        if let Some(tx) = self.inner.tx.clone() {
                            crate::video_service::set_take_screenshot(
                                self.viewer_display(request.display as usize) as _,
                                request.sid.clone(),
                                tx,
                            );
                            self.refresh_video_display(Some(self.viewer_display(request.display as usize)));
                        }
                    }
                }
                _ => {}
            }
        }
        true
    }

    fn update_failure(&self, (mut failure, time): ((i32, i32, i32), i32), remove: bool, i: usize) {
        if remove {
            if failure.0 != 0 {
                LOGIN_FAILURES[i].lock().unwrap().remove(&self.ip);
            }
            return;
        }
        if failure.0 == time {
            failure.1 += 1;
            failure.2 += 1;
        } else {
            failure.0 = time;
            failure.1 = 1;
            failure.2 += 1;
        }
        LOGIN_FAILURES[i]
            .lock()
            .unwrap()
            .insert(self.ip.clone(), failure);
    }

    async fn check_failure(&mut self, i: usize) -> (((i32, i32, i32), i32), bool) {
        let failure = LOGIN_FAILURES[i]
            .lock()
            .unwrap()
            .get(&self.ip)
            .map(|x| x.clone())
            .unwrap_or((0, 0, 0));
        let time = (get_time() / 60_000) as i32;
        let res = if failure.2 > 30 {
            self.send_login_error("Too many wrong attempts").await;
            Self::post_alarm_audit(
                AlarmAuditType::ExceedThirtyAttempts,
                json!({
                            "ip": self.ip,
                            "id": self.lr.my_id.clone(),
                            "name": self.lr.my_name.clone(),
                }),
            );
            false
        } else if time == failure.0 && failure.1 > 6 {
            self.send_login_error("Please try 1 minute later").await;
            Self::post_alarm_audit(
                AlarmAuditType::SixAttemptsWithinOneMinute,
                json!({
                            "ip": self.ip,
                            "id": self.lr.my_id.clone(),
                            "name": self.lr.my_name.clone(),
                }),
            );
            false
        } else {
            true
        };
        ((failure, time), res)
    }
    
    fn refresh_video_display(&self, display: Option<usize>) {
        video_service::refresh();
        self.server.upgrade().map(|s| {
            s.read().unwrap().set_video_service_opt(
                display.map(|d| (self.video_source(), d)),
                video_service::OPTION_REFRESH,
                super::service::SERVICE_OPTION_VALUE_TRUE,
            );
        });
    }

    async fn handle_switch_display(&mut self, s: SwitchDisplay) {
        let requested = self.viewer_display(s.display as usize);
        let display_idx = self
            .existing_monitor_displays(&[requested])
            .first()
            .copied()
            .unwrap_or(requested);
        let replaced = display_idx != requested;
        let moves = self.display_idx != display_idx;
        if moves {
            if let Some(server) = self.server.upgrade() {
                self.switch_display_to(display_idx, server.clone());

                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                if !replaced && s.width != 0 && s.height != 0 {
                    self.change_resolution(
                        None,
                        &Resolution {
                            width: s.width,
                            height: s.height,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        if moves || replaced {
            // Send display changed message.
            // 1. For compatibility with old versions ( < 1.2.4 ).
            // 2. Desktop version.
            // 3. Update `SupportedResolutions`.
            if let Some(msg_out) =
                video_service::make_display_changed_msg(self.display_idx, None, self.video_source())
            {
                let _ = self.send(msg_out).await;
            }
        }
    }

    fn video_source(&self) -> VideoSource {
        if self.view_camera {
            VideoSource::Camera
        } else {
            VideoSource::Monitor
        }
    }
    
    fn switch_display_to(&mut self, display_idx: usize, server: Arc<RwLock<Server>>) {
        let new_service_name = video_service::get_service_name(self.video_source(), display_idx);
        let old_service_name =
            video_service::get_service_name(self.video_source(), self.display_idx);
        let mut lock = server.write().unwrap();
        if !lock.contains(&new_service_name) {
            lock.add_service(Box::new(video_service::new(
                self.video_source(),
                display_idx,
            )));
        }
        // For versions greater than 1.2.4, a `CaptureDisplays` message will be sent immediately.
        // Unnecessary capturers will be removed then.
        if !crate::common::is_support_multi_ui_session(&self.lr.version) {
            lock.subscribe(&old_service_name, self.inner.clone(), false);
        }
        lock.subscribe(&new_service_name, self.inner.clone(), true);
        self.display_idx = display_idx;
    }

    fn screenshot_display_exists(&self, display: i32) -> bool {
        if display < 0 {
            return false;
        }
        let count = match self.video_source() {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            VideoSource::Monitor => display_service::get_sync_displays().len(),
            #[cfg(any(target_os = "android", target_os = "ios"))]
            VideoSource::Monitor => 0,
            VideoSource::Camera => camera::Cameras::get_sync_cameras().len(),
        };
        count == 0 || (display as usize) < count
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn existing_monitor_displays(&self, requested: &[usize]) -> Vec<usize> {
        if self.video_source() != VideoSource::Monitor {
            return requested.to_vec();
        }
        let displays = display_service::get_sync_displays();
        if displays.is_empty() {
            return requested.to_vec();
        }
        let existing = display_service::existing_displays(requested, displays.len());
        if existing.is_empty() && !requested.is_empty() {
            vec![display_service::primary_of(&displays)]
        } else {
            existing
        }
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn existing_monitor_displays(&self, requested: &[usize]) -> Vec<usize> {
        requested.to_vec()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn leave_missing_displays(&mut self, displays: &[DisplayInfo]) {
        if displays.is_empty() || self.video_source() != VideoSource::Monitor {
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let watched = server
            .read()
            .unwrap()
            .subscribed_displays(self.inner.id(), VideoSource::Monitor);
        if watched.iter().all(|d| *d < displays.len()) {
            return;
        }
        let mut keep = display_service::existing_displays(&watched, displays.len());
        if keep.is_empty() {
            keep.push(display_service::primary_of(displays));
        }
        log::info!(
            "#{} displays {:?} are gone ({} left), now capturing {:?}",
            self.inner.id(),
            watched,
            displays.len(),
            keep
        );
        self.capture_displays(&[], &[], &keep).await;
        if !keep.contains(&self.display_idx) {
            self.display_idx = keep[0];
        }
        if let Some(msg_out) = video_service::make_display_changed_msg(
            self.display_idx,
            displays.get(self.display_idx).cloned(),
            VideoSource::Monitor,
        ) {
            let _ = self.send(msg_out).await;
        }
    }

    #[cfg(windows)]
    async fn handle_elevation_request(&mut self, para: portable_client::StartPara) {
        let mut err;
        if !self.keyboard {
            err = "No permission".to_string();
        } else {
            err = "No need to elevate".to_string();
            if !crate::platform::is_installed() && !portable_client::running() {
                err = portable_client::start_portable_service(para)
                    .err()
                    .map_or("".to_string(), |e| e.to_string());
            }
        }
        
        let mut misc = Misc::new();
        misc.set_elevation_response(err);
        let mut msg = Message::new();
        msg.set_misc(misc);
        let _ = self.send(msg).await;
        self.update_auto_disconnect_timer();
    }

    async fn capture_displays(&mut self, add: &[usize], sub: &[usize], set: &[usize]) {
        let add = &self.existing_monitor_displays(add)[..];
        let set = &self.existing_monitor_displays(set)[..];
        let video_source = self.video_source();
        if let Some(sever) = self.server.upgrade() {
            let mut lock = sever.write().unwrap();
            for display in add.iter() {
                let service_name = video_service::get_service_name(video_source, *display);
                if !lock.contains(&service_name) {
                    lock.add_service(Box::new(video_service::new(video_source, *display)));
                }
            }
            for display in set.iter() {
                let service_name = video_service::get_service_name(video_source, *display);
                if !lock.contains(&service_name) {
                    lock.add_service(Box::new(video_service::new(video_source, *display)));
                }
            }
            if !add.is_empty() {
                lock.capture_displays(self.inner.clone(), video_source, add, true, false);
            } else if !sub.is_empty() {
                lock.capture_displays(self.inner.clone(), video_source, sub, false, true);
            } else {
                lock.capture_displays(self.inner.clone(), video_source, set, true, true);
            }
            self.multi_ui_session = lock.get_subbed_displays_count(self.inner.id()) > 1;
            if self.follow_remote_window {
                lock.subscribe(
                    NAME_WINDOW_FOCUS,
                    self.inner.clone(),
                    !self.multi_ui_session,
                );
            }
            drop(lock);
        }
    }

    #[cfg(windows)]
    async fn toggle_virtual_display(&mut self, t: ToggleVirtualDisplay) {
        if !self.is_authed_remote_conn() || !self.keyboard {
            return;
        }
        let make_msg = |text: String| {
            let mut msg_out = Message::new();
            let res = MessageBox {
                msgtype: "custom-nook-nocancel-hasclose".to_owned(),
                title: "Virtual display".to_owned(),
                text,
                link: "".to_owned(),
                ..Default::default()
            };
            msg_out.set_message_box(res);
            msg_out
        };

        if t.on {
            if !virtual_display_manager::is_virtual_display_supported() {
                let _ = self.send(make_msg("idd_not_support_under_win10_1809_tip".to_string()))
                    .await;
            } else {
                if let Err(e) = virtual_display_manager::plug_in_monitor(t.display as _, Vec::new())
                {
                    log::error!("Failed to plug in virtual display: {}", e);
                    let _ = self.send(make_msg(format!(
                        "Failed to plug in virtual display: {}",
                        e
                    )))
                    .await;
                }
            }
        } else if !crate::privacy_mode::is_in_privacy_mode()
            && !virtual_display_manager::htd_idd::is_only_display()
        {
            if let Err(e) = virtual_display_manager::plug_out_monitor(t.display, false, true) {
                log::error!("Failed to plug out virtual display {}: {}", t.display, e);
                let _ = self.send(make_msg(format!(
                    "Failed to plug out virtual displays: {}",
                    e
                )))
                .await;
            }
        }
    }
    
    async fn toggle_privacy_mode(&mut self, t: TogglePrivacyMode) {
        if !self.is_authed_remote_conn() || (t.on && !self.keyboard) {
            return;
        }
        if t.on {
            self.turn_on_privacy(t.impl_key).await;
        } else {
            self.turn_off_privacy(t.impl_key).await;
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn change_resolution(&mut self, d: Option<usize>, r: &Resolution) {
        if self.keyboard {
            if let Ok(displays) = display_service::try_get_displays() {
                let display_idx = d.unwrap_or(self.display_idx);
                if let Some(display) = displays.get(display_idx) {
                    let name = display.name();
                    #[cfg_attr(not(windows), allow(unused_mut))]
                    let mut record_changed = true;
                    #[cfg(windows)]
                    if virtual_display_manager::htd_idd::is_my_display(&name)
                    {
                        record_changed = false;
                    }
                    #[cfg(not(target_os = "macos"))]
                    let scale = 1.0;
                    #[cfg(target_os = "macos")]
                    let scale = display.scale();
                    let original = (
                        ((display.width() as f64) / scale).round() as _,
                        (display.height() as f64 / scale).round() as _,
                    );
                    // On macOS, skip if requested resolution matches current logical resolution
                    // to prevent CoreGraphics display mode switch from minimizing maximized windows
                    #[cfg(target_os = "macos")]
                    if original.0 == r.width && original.1 == r.height {
                        log::info!("Skipping resolution change on macOS: already at {}x{}", r.width, r.height);
                        return;
                    }
                    if record_changed {
                        display_service::set_last_changed_resolution(
                            &name,
                            original,
                            (r.width, r.height),
                        );
                    }
                    if let Err(e) =
                        crate::platform::change_resolution(&name, r.width as _, r.height as _)
                    {
                        log::error!(
                            "Failed to change resolution '{}' to ({},{}): {:?}",
                            &name,
                            r.width,
                            r.height,
                            e
                        );
                    }
                }
            }
        }
    }

    pub async fn handle_voice_call(&mut self, accepted: bool) {
        if let Some(ts) = self.voice_call_request_timestamp.take() {
            let msg = new_voice_call_response(ts.get(), accepted);
            if accepted {
                crate::audio_service::set_voice_call_input_device(
                    crate::common::get_voice_call_microphone(Config::get_option("voice-call-microphone"))
                        .or(Some(String::new())),
                    false,
                );
                self.send_to_cm(Data::StartVoiceCall);
            } else {
                self.send_to_cm(Data::CloseVoiceCall("".to_owned()));
            }
            if let Err(e) = self.send(msg).await {
                log::error!("[Connection] Failed to send VoiceCallResponse (accepted: {}) for conn_id {}: {:?}", accepted, self.inner.id(), e);
            }
            self.voice_calling = accepted;
            if let Some(s) = self.server.upgrade() {
                s.write().unwrap().subscribe(
                    super::audio_service::NAME,
                    self.inner.clone(),
                    self.audio_enabled(),
                );
            }
        } else {
            log::warn!("Possible a voice call attack.");
        }
    }

    pub async fn close_voice_call(&mut self) {
        self.voice_call_request_timestamp = None;
        crate::audio_service::set_voice_call_input_device(None, true);
        // Notify the connection manager that the voice call has been closed.
        self.send_to_cm(Data::CloseVoiceCall("".to_owned()));
        self.voice_calling = false;
        if let Some(s) = self.server.upgrade() {
            s.write().unwrap().subscribe(
                super::audio_service::NAME,
                self.inner.clone(),
                self.audio_enabled(),
            );
        }
    }

    #[cfg(not(target_os = "ios"))]
    async fn handle_link_dashboard_request(&mut self, invite_code: String) {
        #[cfg(windows)]
        if crate::platform::is_root() && crate::platform::multi_session_enabled() {
            log::warn!("#{} dashboard link request refused in multi-user server mode", self.inner.id());
            self.send_link_dashboard_response(false, "not_supported").await;
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if crate::device_link::manages_link() {
            log::warn!("#{} dashboard link request refused, an admin set the link", self.inner.id());
            self.send_link_dashboard_response(false, "not_supported").await;
            return;
        }
        let trimmed = invite_code.trim().to_string();
        if trimmed.is_empty() {
            self.send_link_dashboard_response(false, "invalid_invite").await;
            return;
        }
        if self.pending_link_invite_code.is_some() {
            self.send_link_dashboard_response(false, "busy").await;
            return;
        }
        let (new_user_id, account_name) = match crate::dashboard::validate_invite(&trimmed).await {
            Ok((_, user_id, _, name)) => (user_id, name),
            Err(e) => {
                log::warn!("LinkDashboardRequest: validate_invite failed: {}", e);
                self.send_link_dashboard_response(false, "invalid_invite").await;
                return;
            }
        };
        let existing_user_id = crate::dashboard::get_dashboard_user_id();
        if !existing_user_id.is_empty() && existing_user_id == new_user_id {
            self.send_link_dashboard_response(false, "already_linked").await;
            return;
        }
        let existing_account_name = if !existing_user_id.is_empty() {
            hbb_common::config::Config::get_option("dashboard_account_name")
        } else {
            String::new()
        };
        self.pending_link_invite_code = Some(trimmed);
        self.pending_link_request_at = Some(std::time::Instant::now());
        self.send_to_cm(Data::LinkDashboardIncoming {
            account_name,
            existing_account_name,
        });
    }

    #[cfg(not(target_os = "ios"))]
    async fn handle_link_dashboard_response(&mut self, accepted: bool) {
        let invite_code = self.pending_link_invite_code.take();
        self.pending_link_request_at = None;
        if !accepted {
            self.send_link_dashboard_response(false, "declined").await;
            return;
        }
        let Some(code) = invite_code else {
            self.send_link_dashboard_response(false, "declined").await;
            return;
        };
        hbb_common::config::Config::set_option("invite_code".to_owned(), code.clone());
        if let Err(e) = crate::dashboard::link_device().await {
            log::warn!("LinkDashboard: link_device failed: {}", e);
            let reason = if crate::dashboard::is_device_limit_error(&e) {
                "device_limit"
            } else {
                "link_failed"
            };
            self.send_link_dashboard_response(false, reason).await;
            return;
        }
        hbb_common::config::Config::set_option("invite_code".to_owned(), String::new());
        hbb_common::config::Config::set_option("last_enrolled_invite_code".to_owned(), code);
        #[cfg(not(target_os = "android"))]
        let _ = crate::ipc::notify_dashboard_relinked().await;
        #[cfg(target_os = "android")]
        std::thread::spawn(|| crate::dashboard::start());
        self.send_link_dashboard_response(true, "").await;
    }

    #[cfg(target_os = "ios")]
    async fn handle_link_dashboard_response(&mut self, _accepted: bool) {
        self.pending_link_invite_code = None;
        self.pending_link_request_at = None;
        self.send_link_dashboard_response(false, "not_supported").await;
    }

    async fn send_link_dashboard_response(&mut self, accepted: bool, reason: &str) {
        let mut resp = hbb_common::message_proto::LinkDashboardResponse::new();
        resp.accepted = accepted;
        resp.reason = reason.to_owned();
        let mut misc = Misc::new();
        misc.set_link_dashboard_response(resp);
        let mut msg = Message::new();
        msg.set_misc(misc);
        if let Err(e) = self.send(msg).await {
            log::warn!("Failed to send LinkDashboardResponse: {:?}", e);
        }
    }

    async fn maybe_timeout_pending_link_dashboard(&mut self) {
        if let Some(started) = self.pending_link_request_at {
            if started.elapsed() >= std::time::Duration::from_secs(120) {
                self.pending_link_invite_code = None;
                self.pending_link_request_at = None;
                self.send_to_cm(Data::LinkDashboardTimeout);
                self.send_link_dashboard_response(false, "timeout").await;
            }
        }
    }

    async fn update_options(&mut self, o: &OptionMessage) {
        log::info!("Option update: {:?}", o);
        if let Ok(q) = o.image_quality.enum_value() {
            let image_quality;
            if let ImageQuality::NotSet = q {
                if o.custom_image_quality > 0 {
                    image_quality = o.custom_image_quality;
                } else {
                    image_quality = -1;
                }
            } else {
                image_quality = q.value();
            }
            if image_quality > 0 {
                video_service::VIDEO_QOS
                    .lock()
                    .unwrap()
                    .user_image_quality(self.inner.id(), image_quality);
            }
        }
        if o.custom_fps > 0 {
            video_service::VIDEO_QOS
                .lock()
                .unwrap()
                .user_custom_fps(self.inner.id(), o.custom_fps as _);
        }
        if let Some(mut q) = o.supported_decoding.clone().take() {
            self.clamp_decoding(&mut q);
            scrap::codec::Encoder::update(scrap::codec::EncodingUpdate::Update(self.inner.id(), q));
        }
        if let Ok(q) = o.lock_after_session_end.enum_value() {
            if q != BoolOption::NotSet {
                self.lock_after_session_end = q == BoolOption::Yes;
            }
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if let Ok(q) = o.show_remote_cursor.enum_value() {
            if q != BoolOption::NotSet {
                self.show_remote_cursor = q == BoolOption::Yes;
                if let Some(s) = self.server.upgrade() {
                    s.write().unwrap().subscribe(
                        NAME_CURSOR,
                        self.inner.clone(),
                        self.peer_keyboard_enabled() || self.show_remote_cursor,
                    );
                    s.write().unwrap().subscribe(
                        NAME_POS,
                        self.inner.clone(),
                        self.show_remote_cursor,
                    );
                }
            }
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if let Ok(q) = o.follow_remote_cursor.enum_value() {
            if q != BoolOption::NotSet {
                self.follow_remote_cursor = q == BoolOption::Yes;
            }
        }
        if let Ok(q) = o.follow_remote_window.enum_value() {
            if q != BoolOption::NotSet {
                self.follow_remote_window = q == BoolOption::Yes;
                if let Some(s) = self.server.upgrade() {
                    s.write().unwrap().subscribe(
                        NAME_WINDOW_FOCUS,
                        self.inner.clone(),
                        self.follow_remote_window,
                    );
                }
            }
        }
        if let Ok(q) = o.disable_audio.enum_value() {
            if q != BoolOption::NotSet {
                self.disable_audio = q == BoolOption::Yes;
                if let Some(s) = self.server.upgrade() {
                    if self.is_authed_view_camera_conn() {
                        if self.voice_calling || !self.audio_enabled() {
                            s.write().unwrap().subscribe(
                                super::audio_service::NAME,
                                self.inner.clone(),
                                self.audio_enabled(),
                            );
                        }
                    } else {
                        s.write().unwrap().subscribe(
                            super::audio_service::NAME,
                            self.inner.clone(),
                            self.audio_enabled(),
                        );
                    }
                }
            }
        }
        #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
        if let Ok(q) = o.enable_file_transfer.enum_value() {
            if q != BoolOption::NotSet {
                self.enable_file_transfer = q == BoolOption::Yes;
                #[cfg(target_os = "windows")]
                self.send_to_cm(ipc::Data::ClipboardFileEnabled(
                    self.file_transfer_enabled(),
                ));
                #[cfg(feature = "unix-file-copy-paste")]
                if !self.enable_file_transfer {
                    self.try_empty_file_clipboard();
                }
                #[cfg(feature = "unix-file-copy-paste")]
                if let Some(s) = self.server.upgrade() {
                    s.write().unwrap().subscribe(
                        super::clipboard_service::FILE_NAME,
                        self.inner.clone(),
                        self.can_sub_file_clipboard_service(),
                    );
                }
            }
        }
        if let Ok(q) = o.disable_clipboard.enum_value() {
            if q != BoolOption::NotSet {
                self.disable_clipboard = q == BoolOption::Yes;
                if let Some(s) = self.server.upgrade() {
                    s.write().unwrap().subscribe(
                        super::clipboard_service::NAME,
                        self.inner.clone(),
                        self.can_sub_clipboard_service(),
                    );
                }
            }
        }
        if let Ok(q) = o.disable_keyboard.enum_value() {
            if q != BoolOption::NotSet {
                self.disable_keyboard = q == BoolOption::Yes;
                if let Some(s) = self.server.upgrade() {
                    s.write().unwrap().subscribe(
                        super::clipboard_service::NAME,
                        self.inner.clone(),
                        self.can_sub_clipboard_service(),
                    );
                    #[cfg(feature = "unix-file-copy-paste")]
                    s.write().unwrap().subscribe(
                        super::clipboard_service::FILE_NAME,
                        self.inner.clone(),
                        self.can_sub_file_clipboard_service(),
                    );
                    s.write().unwrap().subscribe(
                        NAME_CURSOR,
                        self.inner.clone(),
                        self.peer_keyboard_enabled() || self.show_remote_cursor,
                    );
                }
            }
        }
        // For compatibility with old versions ( < 1.40.8 ).
        if hbb_common::get_version_number(&self.lr.version)
            < hbb_common::get_version_number("1.40.8")
        {
            if let Ok(q) = o.privacy_mode.enum_value() {
                if self.keyboard {
                    match q {
                        BoolOption::Yes => {
							self.turn_on_privacy("".to_owned()).await;
                        }
                        BoolOption::No => {
							self.turn_off_privacy("".to_owned()).await;
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Ok(q) = o.block_input.enum_value() {
            if self.keyboard && self.block_input {
                match q {
                    BoolOption::Yes => {
                        self.tx_input.send(MessageInput::BlockOn).ok();
                    }
                    BoolOption::No => {
                        self.tx_input.send(MessageInput::BlockOff).ok();
                    }
                    _ => {}
                }
            } else {
                if q != BoolOption::NotSet {
                    let state = if q == BoolOption::Yes {
                        back_notification::BlockInputState::BlkOnFailed
                    } else {
                        back_notification::BlockInputState::BlkOffFailed
                    };
                    if let Some(tx) = &self.inner.tx {
                        Self::send_block_input_error(tx, state, "No permission".to_string());
                    }
                }
            }
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if let Ok(q) = o.show_my_cursor.enum_value() {
            if q != BoolOption::NotSet && self.is_authed_remote_conn() {
                use crate::whiteboard;
                self.show_my_cursor = q == BoolOption::Yes;
                let not_support_msg = Self::whiteboard_support_msg();
                if q == BoolOption::Yes {
                    if not_support_msg.is_empty() {
                        whiteboard::register_whiteboard(whiteboard::get_key_cursor(self.inner.id));
                    } else {
                        self.send_whiteboard_support_box("Show my cursor", not_support_msg)
                            .await;
                    }
                } else {
                    if not_support_msg.is_empty() {
                        whiteboard::unregister_whiteboard(whiteboard::get_key_cursor(
                            self.inner.id,
                        ));
                    }
                }
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn whiteboard_support_msg() -> &'static str {
        #[cfg(target_os = "windows")]
        if !crate::platform::windows::is_win_10_or_greater() {
            return "Windows 10 or greater is required.";
        }
        #[cfg(target_os = "linux")]
        if !crate::whiteboard::is_supported() {
            return "This feature is not supported on native Wayland, please install XWayland or switch to X11.";
        }
        ""
    }

    #[cfg(target_os = "macos")]
    async fn warn_login_screen_input_blocked(&mut self) {
        const RECHECK_MS: i64 = 5_000;
        if self.login_screen_input_warned || crate::shared_mac::is_host() {
            return;
        }
        let now = get_time();
        if now - self.login_screen_input_checked_at < RECHECK_MS {
            return;
        }
        self.login_screen_input_checked_at = now;
        let blocked = hbb_common::tokio::task::spawn_blocking(|| {
            !crate::platform::macos::is_process_trusted(false) && crate::platform::is_prelogin()
        })
        .await
        .unwrap_or(false);
        if !blocked {
            return;
        }
        self.login_screen_input_warned = true;
        log::warn!("Login screen input is blocked, Accessibility is not allowed for this app");
        let _ = self
            .send(message_box(
                "custom-nook-nocancel-hasclose",
                "Accessibility",
                LOGIN_SCREEN_INPUT_BLOCKED_TIP,
            ))
            .await;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn send_whiteboard_support_box(&mut self, title: &str, text: &str) {
        let _ = self
            .send(message_box("custom-nook-nocancel-hasclose", title, text))
            .await;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn handle_annotation(&mut self, a: Annotation) {
        use crate::whiteboard;
        let turning_off = matches!(a.union, Some(annotation::Union::Active(false)));
        if !self.is_authed_remote_conn() || (!self.keyboard && !turning_off) {
            return;
        }
        let key = whiteboard::get_key_draw(self.inner.id);
        match a.union {
            Some(annotation::Union::Active(active)) => {
                if active {
                    let not_support_msg = Self::whiteboard_support_msg();
                    if not_support_msg.is_empty() {
                        whiteboard::register_whiteboard(key);
                    } else {
                        self.send_whiteboard_support_box("Draw on screen", not_support_msg)
                            .await;
                    }
                } else {
                    whiteboard::unregister_whiteboard(key);
                }
            }
            #[allow(unused_mut)]
            Some(annotation::Union::Shape(mut s)) => {
                #[cfg(target_os = "macos")]
                self.retina.map_shape(&mut s, self.display_idx);
                whiteboard::update_whiteboard(key, whiteboard::CustomEvent::Shape(whiteboard::shape_of(&s)));
            }
            Some(annotation::Union::Undo(_)) => {
                whiteboard::update_whiteboard(key, whiteboard::CustomEvent::Undo);
            }
            Some(annotation::Union::Clear(_)) => {
                whiteboard::update_whiteboard(key, whiteboard::CustomEvent::Clear);
            }
            _ => {}
        }
    }

    async fn turn_on_privacy(&mut self, impl_key: String) {
		let msg_out = if !privacy_mode::is_privacy_mode_available_now() {
            crate::common::make_privacy_mode_msg_with_details(
                back_notification::PrivacyModeState::PrvNotSupported,
                "Unsupported. 1 Multi-screen is not supported. 2 Please confirm the license is activated.".to_string(),
                impl_key,
            )
        } else {
            let is_pre_privacy_on = privacy_mode::is_in_privacy_mode();
            let pre_impl_key = privacy_mode::get_cur_impl_key();

            if is_pre_privacy_on {
                if let Some(pre_impl_key) = pre_impl_key {
                    if !privacy_mode::is_current_privacy_mode_impl(&pre_impl_key) {
                        let off_msg = crate::common::make_privacy_mode_msg(
                            back_notification::PrivacyModeState::PrvOffSucceeded,
                            pre_impl_key,
                        );
                        let _ = self.send(off_msg).await;
                    }
                }
            }

			let turn_on_res = privacy_mode::turn_on_privacy(&impl_key, self.inner.id).await;			
            match turn_on_res {
                Some(Ok(res)) => {
						if res {
							let err_msg = privacy_mode::check_privacy_mode_err(
							self.inner.id,
							self.display_idx,
							5_000,
							);
						if err_msg.is_empty() {
							crate::common::make_privacy_mode_msg(
								back_notification::PrivacyModeState::PrvOnSucceeded,
								impl_key,
							)
						} else {
							log::error!(
								"Check privacy mode failed: {}, turn off privacy mode.",
								&err_msg
							);
							let _ = Self::turn_off_privacy_to_msg(self.inner.id);
							crate::common::make_privacy_mode_msg_with_details(
								back_notification::PrivacyModeState::PrvOnFailed,
								err_msg,
								impl_key,
							)
						}
                    } else {
						crate::common::make_privacy_mode_msg(
                            back_notification::PrivacyModeState::PrvOnFailedPlugin,
                            impl_key,
                        )
                    }
                }
                Some(Err(e)) => {
                    log::error!("Failed to turn on privacy mode. {}", e);
                    if privacy_mode::is_in_privacy_mode() {
                        let _ = Self::turn_off_privacy_to_msg(
                            privacy_mode::INVALID_PRIVACY_MODE_CONN_ID,
                        );
                    }
                    crate::common::make_privacy_mode_msg_with_details(
                        back_notification::PrivacyModeState::PrvOnFailed,
                        e.to_string(),
                        impl_key,
                    )
                }
                None => crate::common::make_privacy_mode_msg_with_details(
                    back_notification::PrivacyModeState::PrvOffFailed,
                    "Not supported".to_string(),
                    impl_key,
                ),
            }
        };
        let _ = self.send(msg_out).await;
    }

    async fn turn_off_privacy(&mut self, impl_key: String) {
        let msg_out = if !privacy_mode::is_privacy_mode_supported() {
            crate::common::make_privacy_mode_msg_with_details(
                back_notification::PrivacyModeState::PrvNotSupported,
                // This error message is used for magnifier. It is ok to use it here.
                "Unsupported. 1 Multi-screen is not supported. 2 Please confirm the license is activated.".to_string(),
                impl_key,
            )
        } else {
            Self::turn_off_privacy_to_msg(self.inner.id)
        };
        let _ = self.send(msg_out).await;
    }

    pub fn turn_off_privacy_to_msg(_conn_id: i32) -> Message {
        let impl_key = "".to_owned();
        match privacy_mode::turn_off_privacy(_conn_id, None) {
            Some(Ok(_)) => crate::common::make_privacy_mode_msg(
                back_notification::PrivacyModeState::PrvOffSucceeded,
                impl_key,
            ),
            Some(Err(e)) => {
                log::error!("Failed to turn off privacy mode {}", e);
                crate::common::make_privacy_mode_msg_with_details(
                    back_notification::PrivacyModeState::PrvOffFailed,
                    e.to_string(),
                    impl_key,
                )
            }
            None => crate::common::make_privacy_mode_msg_with_details(
                back_notification::PrivacyModeState::PrvOffFailed,
                "Not supported".to_string(),
                impl_key,
            ),
        }
    }

    fn is_remote_printing_supported() -> bool {
        if dashboard_policy_denies("enable-remote-printing") {
            return false;
        }
        #[cfg(target_os = "windows")]
        {
            Config::get_option("enable-remote-printing") == "Y"
                && crate::platform::is_remote_printing_available()
        }
        #[cfg(target_os = "macos")]
        {
            Config::get_option("enable-remote-printing") == "Y"
                && crate::platform::macos::is_virtual_printer_installed()
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            Config::get_option("enable-remote-printing") == "Y"
                && crate::platform::linux::is_cups_available()
        }
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            false
        }
    }

    fn is_safe_mode_restart_supported() -> bool {
        #[cfg(windows)]
        {
            crate::platform::is_self_service_running()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    async fn on_close(&mut self, reason: &str, lock: bool) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.remember_rights_accept();
        #[cfg(not(target_os = "ios"))]
        if let Some((peer, since)) = self.desk_peer.take() {
            crate::dashboard::desk_link_ended(peer, since.elapsed().as_secs());
        }
        // If voice A,B -> C, and A,B has voice call
        // B disconnects, C will reset the voice call input.
        //
        // It may be acceptable, because it's not a common case,
        // and it's immediately known when the input device changes.
        // C can change the input device manually in cm interface.
        //
        // We can add a (Vec<conn_id>, input device) to avoid this.
        // But it's not necessary now and we have to consider two audio services(client, server).
        crate::audio_service::set_voice_call_input_device(None, true);
        log::info!("#{} Connection closed: {}", self.inner.id(), reason);
        if self.authorized {
            let end = crate::drop_history::incoming_end_reason(reason);
            #[cfg(not(target_os = "ios"))]
            crate::dashboard::set_session_end_reason(end.map_or("", |e| e.0));
            if end.map_or(false, |e| e.1) {
                crate::drop_history::record_incoming_drop(&self.lr.my_id, reason);
            }
        }
        let allowed = self.allowed_now();
        if let Some(history) = self.history.as_mut() {
            history.finish(crate::session_history::ended_by(reason), allowed);
        }
        let viewer_asked_lock = lock && self.lock_after_session_end && self.keyboard;
        if (viewer_asked_lock || self.host_requires_lock())
            && !raii::AuthedConnID::session_reconnected(self.inner.id(), &self.session_key())
        {
            #[cfg(target_os = "macos")]
            privacy_mode::macos::turn_off_before_lock(self.inner.id());
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            lock_screen().await;
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let data = if self.chat_unanswered || self.file_transferred && cfg!(feature = "flutter") {
            ipc::Data::Disconnected
        } else {
            ipc::Data::Close
        };
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let data = ipc::Data::Close;
        self.tx_to_cm.send(data).ok();
        self.port_forward_socket.take();
        self.tunnel_streams = false;
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if self.terminal && !self.terminal_service_id.is_empty() && self.shared_terminal.is_none() {
            crate::terminal_service::TerminalServiceProxy::new(
                self.terminal_service_id.clone(),
                None,
                None,
            )
            .on_disconnect();
        }
    }

    // The `reason` should be consistent with `check_if_retry` if not empty
    async fn send_close_reason_no_retry(&mut self, reason: &str) {
        let mut misc = Misc::new();
        if reason.is_empty() {
            misc.set_close_reason("Closed manually by the peer".to_string());
        } else {
            misc.set_close_reason(reason.to_string());
        }
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        if let Err(e) = self.send(msg_out).await {
            log::error!("[Connection] Failed to send close reason '{}' for conn_id {}: {:?}", reason, self.inner.id(), e);
        }
        self.close_reason_sent = true;
        raii::AuthedConnID::check_remove_session(self.inner.id(), self.session_key());
    }

    async fn wait_for_peer_to_hang_up(&mut self) {
        let deadline = Instant::now() + PEER_HANG_UP_GRACE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match timeout(left.as_millis() as u64, self.stream.next()).await {
                Ok(Some(Ok(_))) => continue,
                _ => break,
            }
        }
    }

    fn read_empty_dirs(&mut self, dir: &str, include_hidden: bool) {
        let dir = dir.to_string();
        self.send_fs(ipc::FS::ReadEmptyDirs {
            dir,
            include_hidden,
        });
    }
    
    fn read_dir(&mut self, dir: &str, include_hidden: bool) {
        #[cfg(target_os = "macos")]
        if let Some(link) = &self.shared_files {
            link.try_forward(super::shared_files::read_dir_message(dir, include_hidden));
            return;
        }
        let dir = if crate::common::is_peer_path_allowed(dir, true) {
            dir.to_string()
        } else {
            String::new()
        };
        self.send_fs(ipc::FS::ReadDir {
            dir,
            include_hidden,
        });
    }

    fn search_dir(&mut self, id: i32, dir: &str, pattern: &str, include_hidden: bool) {
        self.send_fs(ipc::FS::SearchDir {
            id,
            dir: dir.to_string(),
            pattern: pattern.to_string(),
            include_hidden,
        });
    }

    #[inline]
    async fn send(&mut self, msg: Message) -> Result<(), hbb_common::anyhow::Error> {
        self.send_ref(&msg).await
    }

    async fn send_ref(&mut self, msg: &Message) -> Result<(), hbb_common::anyhow::Error> {
        match self.only_display {
            Some(shown) => match super::one_display::limit_to_one_display(msg, shown) {
                super::one_display::Outgoing::Keep => self.stream.send(msg).await,
                super::one_display::Outgoing::Drop => Ok(()),
                super::one_display::Outgoing::Replace(out) => self.stream.send(&out).await,
            },
            None => self.stream.send(msg).await,
        }
    }

    fn viewer_display(&self, requested: usize) -> usize {
        self.only_display.unwrap_or(requested)
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "freebsd"))]
    async fn send_printer_data(&mut self, data: Vec<u8>) {
        use crate::server::printer_service::{PrintJob, create_print_job_messages};
        use std::sync::atomic::{AtomicI32};

        static PRINT_JOB_COUNTER: AtomicI32 = AtomicI32::new(1);
        if !self.rights_allow("printing") {
            log::info!("#{} print job dropped: printing is off in the session rights", self.inner.id());
            return;
        }
        let job_id = PRINT_JOB_COUNTER.fetch_add(1, Ordering::SeqCst);

        log::info!("Sending printer data: job_id={}, {} bytes", job_id, data.len());

        let job = PrintJob { id: job_id, data };
        let messages = create_print_job_messages(&job);

        for msg in messages {
            if let Err(e) = self.send(msg).await {
                log::error!("Failed to send print job message: {}", e);
                break;
            }
        }

        log::info!("Finished sending printer data for job_id={}", job_id);
    }

    pub fn alive_conns() -> Vec<i32> {
        ALIVE_CONNS.lock().unwrap().clone()
    }

    #[cfg(windows)]
    fn portable_check(&mut self) {
        if self.closed || self.portable.is_installed || !self.is_remote() || !self.keyboard {
            return;
        }
        let running = portable_client::running();
        let show_elevation = !running;
        self.send_to_cm(ipc::Data::DataPortableService(
            ipc::DataPortableService::CmShowElevation(show_elevation),
        ));
        if self.authorized {
            let p = &mut self.portable;
            if Some(running) != p.last_running {
                p.last_running = Some(running);
                let mut misc = Misc::new();
                misc.set_portable_service_running(running);
                let mut msg = Message::new();
                msg.set_misc(misc);
                self.inner.send(msg.into());
            }
            let uac = crate::video_service::IS_UAC_RUNNING.lock().unwrap().clone();
            if p.last_uac != uac {
                p.last_uac = uac;
                if !uac || !running {
                    let mut misc = Misc::new();
                    misc.set_uac(uac);
                    let mut msg = Message::new();
                    msg.set_misc(misc);
                    self.inner.send(msg.into());
                }
            }
            let foreground_window_elevated = crate::video_service::IS_FOREGROUND_WINDOW_ELEVATED
                .lock()
                .unwrap()
                .clone();
            if p.last_foreground_window_elevated != foreground_window_elevated {
                p.last_foreground_window_elevated = foreground_window_elevated;
                if !foreground_window_elevated || !running {
                    let mut misc = Misc::new();
                    misc.set_foreground_window_elevated(foreground_window_elevated);
                    let mut msg = Message::new();
                    msg.set_misc(misc);
                    self.inner.send(msg.into());
                }
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn release_pressed_modifiers(&mut self) {
        for modifier in self.pressed_modifiers.iter() {
            rdev::simulate(&rdev::EventType::KeyRelease(*modifier)).ok();
        }
        self.pressed_modifiers.clear();
    }

    fn get_auto_disconenct_timer() -> Option<(Instant, u64)> {
        #[cfg(not(target_os = "ios"))]
        if let Some(minutes) = crate::dashboard::policy_session_timeout() {
            return Some((Instant::now(), minutes));
        }
        if Config::get_option("allow-auto-disconnect") == "Y" {
            let mut minute: u64 = Config::get_option("auto-disconnect-timeout")
                .parse()
                .unwrap_or(10);
            if minute == 0 {
                minute = 10;
            }
            Some((Instant::now(), minute))
        } else {
            None
        }
    }

    fn update_auto_disconnect_timer(&mut self) {
        self.auto_disconnect_timer
            .as_mut()
            .map(|t| t.0 = Instant::now());
    }

    #[cfg(feature = "nativecodec")]
    fn update_supported_encoding(&mut self) {
        #[cfg(target_os = "macos")]
        if self.capture.is_some() {
            return;
        }
        let Some(last) = &self.last_supported_encoding else {
            return;
        };
        let usable = scrap::codec::Encoder::usable_encoding();
        let Some(usable) = usable else {
            return;
        };
        if usable.vp8 != last.vp8
            //|| usable.av1 != last.av1
            || usable.h264 != last.h264
            || usable.h265 != last.h265
        {
            let mut misc: Misc = Misc::new();
            let supported_encoding = SupportedEncoding {
                vp8: usable.vp8,
                h264: usable.h264,
                h265: usable.h265,
                ..last.clone()
            };
            log::info!("update supported encoding: {:?}", supported_encoding);
            self.last_supported_encoding = Some(supported_encoding.clone());
            misc.set_supported_encoding(supported_encoding);
            let mut msg = Message::new();
            msg.set_misc(misc);
            self.inner.send(msg.into());
        };
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn handle_cursor_switch_display(&mut self, pos: CursorPosition) {
        if self.multi_ui_session || self.only_display.is_some() {
            return;
        }
        let displays = super::display_service::get_sync_displays();
        let d_index = displays.iter().position(|d| {
            let scale = d.scale;
            pos.x >= d.x
                && pos.y >= d.y
                && (pos.x - d.x) as f64 * scale < d.width as f64
                && (pos.y - d.y) as f64 * scale < d.height as f64
        });
        if let Some(d_index) = d_index {
            if self.display_idx != d_index {
                let mut misc = Misc::new();
                misc.set_follow_current_display(d_index as i32);
                let mut msg_out = Message::new();
                msg_out.set_misc(misc);
                let _ = self.send(msg_out).await;
            }
        }
    }

    #[inline]
    fn join_session_people(&self, desktop_session: u32) {
        if self.pending_invite_password_to_connect_to_inviter.is_some() || self.desk_link_accepted {
            return;
        }
        let Some(conn_type) = self.authed_conn_id.as_ref().map(|id| id.conn_type()) else {
            return;
        };
        super::session_people::join(
            self.inner.id(),
            desktop_session,
            &self.lr.my_name,
            session_people_kind(conn_type),
            (conn_type == AuthConnType::Remote).then(|| self.inner.clone()),
        );
    }

    fn desktop_session(&self) -> u32 {
        #[cfg(windows)]
        {
            self.asked_session
                .or_else(crate::platform::get_current_process_session_id)
                .unwrap_or(0)
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    fn session_key(&self) -> SessionKey {
        SessionKey {
            peer_id: self.lr.my_id.clone(),
            name: self.lr.my_name.clone(),
            session_id: self.lr.session_id,
        }
    }

    async fn send_denied_permissions(&mut self) {
        #[cfg(not(target_os = "android"))]
        if !self.keyboard {
            self.send_permission(Permission::Keyboard, false).await;
        }
        let denied = [
            (Permission::Clipboard, self.clipboard),
            (Permission::Audio, self.audio),
            (Permission::File, self.file),
            (Permission::Restart, self.restart),
            (Permission::Recording, self.recording),
            (Permission::BlockInput, self.block_input),
        ];
        for (permission, enabled) in denied {
            if !enabled {
                self.send_permission(permission, false).await;
            }
        }
    }

    fn session_grant(&self) -> SessionGrant {
        SessionGrant {
            keyboard: self.keyboard,
            clipboard: self.clipboard,
            audio: self.audio,
            file: self.file,
            restart: self.restart,
            recording: self.recording,
            block_input: self.block_input,
            rights: self.session_rights,
        }
    }

    fn limit_to_grant(&mut self, grant: SessionGrant) {
        self.session_rights = grant.rights;
        self.rights_resolved = true;
        self.rights_accepted = true;
        self.keyboard &= grant.keyboard;
        self.clipboard &= grant.clipboard;
        self.audio &= grant.audio;
        self.file &= grant.file;
        self.restart &= grant.restart;
        self.recording &= grant.recording;
        self.block_input &= grant.block_input;
    }

    fn authed_conn_type(&self) -> Option<AuthConnType> {
        self.authed_conn_id.as_ref().map(|id| id.conn_type())
    }

    fn is_authed_remote_conn(&self) -> bool {
        self.authed_conn_type() == Some(AuthConnType::Remote)
    }

    fn is_authed_view_camera_conn(&self) -> bool {
        self.authed_conn_type() == Some(AuthConnType::ViewCamera)
    }

    fn message_in_session_scope(&self, msg: &Message) -> bool {
        use message::Union as U;
        let Some(conn_type) = self.authed_conn_type() else {
            return false;
        };
        if conn_type == AuthConnType::Remote {
            return true;
        }
        let misc = match &msg.union {
            Some(U::Misc(m)) => m.union.as_ref(),
            _ => None,
        };
        if matches!(
            misc,
            Some(
                misc::Union::CloseReason(_)
                    | misc::Union::ChatMessage(_)
                    | misc::Union::SessionNote(_)
                    | misc::Union::RecordingFinished(_)
            )
        ) {
            return true;
        }
        match conn_type {
            AuthConnType::FileTransfer => {
                matches!(msg.union, Some(U::FileAction(_) | U::FileResponse(_)))
                    || matches!(
                        misc,
                        Some(misc::Union::SelectedSid(_) | misc::Union::LaneOffer(_) | misc::Union::LaneStep(_))
                    )
            }
            AuthConnType::Terminal => {
                matches!(msg.union, Some(U::TerminalAction(_)))
                    || matches!(
                        misc,
                        Some(misc::Union::Option(_) | misc::Union::SelectedSid(_))
                    )
            }
            AuthConnType::ViewCamera => {
                matches!(
                    msg.union,
                    Some(U::AudioFrame(_) | U::VoiceCallRequest(_) | U::VoiceCallResponse(_))
                ) || matches!(
                    misc,
                    Some(
                        misc::Union::SwitchDisplay(_)
                            | misc::Union::CaptureDisplays(_)
                            | misc::Union::RefreshVideo(_)
                            | misc::Union::RefreshVideoDisplay(_)
                            | misc::Union::VideoReceived(_)
                            | misc::Union::AudioFormat(_)
                            | misc::Union::AutoAdjustFps(_)
                            | misc::Union::ClientRecordStatus(_)
                            | misc::Union::MessageQuery(_)
                            | misc::Union::SelectedSid(_)
                            | misc::Union::Option(_)
                    )
                )
            }
            _ => false,
        }
    }

    fn scoped_options(&self, o: OptionMessage) -> Option<OptionMessage> {
        match self.authed_conn_type() {
            Some(AuthConnType::Remote) => Some(o),
            Some(AuthConnType::ViewCamera) => Some(OptionMessage {
                image_quality: o.image_quality,
                custom_image_quality: o.custom_image_quality,
                custom_fps: o.custom_fps,
                supported_decoding: o.supported_decoding,
                disable_audio: o.disable_audio,
                ..Default::default()
            }),
            Some(AuthConnType::Terminal) => Some(OptionMessage {
                terminal_persistent: o.terminal_persistent,
                ..Default::default()
            }),
            _ => None,
        }
    }

    #[cfg(feature = "unix-file-copy-paste")]
    async fn handle_file_clip(&mut self, clip: clipboard::ClipboardFile) {
        let is_stopping_allowed = clip.is_stopping_allowed();
        let file_transfer_enabled = self.file_transfer_enabled();
        let stop = is_stopping_allowed && !file_transfer_enabled;
        log::debug!(
            "Process clipboard message from clip, stop: {}, is_stopping_allowed: {}, file_transfer_enabled: {}",
            stop, is_stopping_allowed, file_transfer_enabled);
        if !stop {
            use hbb_common::config::keys::OPTION_ONE_WAY_FILE_TRANSFER;
            // Note: Code will not reach here if `crate::get_builtin_option(OPTION_ONE_WAY_FILE_TRANSFER) == "Y"` is true.
            // Because `file-clipboard` service will not be subscribed.
            // But we still check it here to keep the same logic to windows version in `ui_cm_interface.rs`.
            if clip.is_beginning_message()
                && crate::get_builtin_option(OPTION_ONE_WAY_FILE_TRANSFER) == "Y"
            {
                // If one way file transfer is enabled, don't send clipboard file to client
            } else {
                // Maybe we should end the connection, because copy&paste files causes everything to wait.
                allow_err!(
                    self.stream
                        .send(&crate::clipboard_file::clip_2_msg(clip))
                        .await
                );
            }
        }
    }

    #[inline]
    #[cfg(feature = "unix-file-copy-paste")]
    fn try_empty_file_clipboard(&mut self) {
        try_empty_clipboard_files(ClipboardSide::Host, self.inner.id());
    }

}

pub fn insert_switch_sides_uuid(id: String, uuid: uuid::Uuid, kind: SwitchKind) {
    log::info!("insert_switch_sides_uuid, uuid: {}, kind: {:?}", uuid, kind);
    SWITCH_SIDES_UUID
        .lock()
        .unwrap()
        .insert(id, (tokio::time::Instant::now(), uuid, kind));
}

fn remember_switch_return(peer_id: &str, grant: Option<SessionGrant>) {
    let mut tickets = SWITCH_RETURN.lock().unwrap();
    tickets.retain(|_, v| v.0.elapsed() < SWITCH_RETURN_VALID_DURATION);
    match grant {
        Some(grant) => tickets.insert(peer_id.to_owned(), (Instant::now(), grant)),
        None => tickets.remove(peer_id),
    };
}

pub fn issue_switch_return_uuid(peer_id: &str) -> Option<uuid::Uuid> {
    let (created, grant) = SWITCH_RETURN.lock().unwrap().remove(peer_id)?;
    if created.elapsed() >= SWITCH_RETURN_VALID_DURATION
        || !Connection::permission("enable-switch-sides")
    {
        return None;
    }
    let uuid = uuid::Uuid::new_v4();
    insert_switch_sides_uuid(peer_id.to_owned(), uuid, SwitchKind::Return(grant));
    Some(uuid)
}

pub fn authorize_outgoing_switch(peer_id: String) {
    OUTGOING_SWITCH
        .lock()
        .unwrap()
        .insert(peer_id, tokio::time::Instant::now());
}

pub fn outgoing_switch_allowed(peer_id: &str) -> bool {
    let mut pending = OUTGOING_SWITCH.lock().unwrap();
    pending.retain(|_, t| t.elapsed() < SWITCH_SIDES_VALID_DURATION);
    pending.contains_key(peer_id)
}


#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn start_ipc(
    mut rx_to_cm: mpsc::UnboundedReceiver<ipc::Data>,
    tx_from_cm: mpsc::UnboundedSender<ipc::Data>,
    mut _rx_desktop_ready: mpsc::Receiver<()>,
    tx_stream_ready: mpsc::Sender<()>,
    fs_write_backlog: Arc<AtomicUsize>,
) -> ResultType<()> {

    loop {
        if tx_from_cm.is_closed() {
            return Ok(());
        }
        if !crate::platform::is_prelogin() {
            break;
        }
        sleep(1.).await;
    }
    let mut stream = None;
    if let Ok(s) = crate::ipc::connect(1000, "_cm").await {
        stream = Some(s);
        } else {
        #[allow(unused_mut)]
        #[allow(unused_assignments)]
        let mut args = vec!["--cm"];
        if password::hide_cm() {
            args.push("--hide");
        }
        #[allow(unused_mut)]
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let mut user = None;

        // Cm run as user, wait until desktop session is ready.
        #[cfg(target_os = "linux")]
        if crate::platform::is_headless_allowed() && linux_desktop_manager::is_headless() {
            let mut username = linux_desktop_manager::get_username();
            loop {
                if !username.is_empty() {
                    break;
                }
                if tx_from_cm.is_closed() {
                    return Ok(());
                }
                let _res = timeout(1_000, _rx_desktop_ready.recv()).await;
                username = linux_desktop_manager::get_username();
            }
            let uid = {
                let output = run_cmds(&format!("id -u {}", &username))?;
                let output = output.trim();
                if output.is_empty() || !output.parse::<i32>().is_ok() {
                    bail!("Invalid username {}", &username);
                }
                output.to_string()
            };
            user = Some((uid, username));
            args = vec!["--cm-no-ui"];
        }
        let run_done;
        if crate::platform::is_root() {
            let mut res = Ok(None);
            for _ in 0..10 {
                #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                {
                    res = crate::platform::run_as_user(args.clone());
                }
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                {
                    res = crate::platform::run_as_user(
                        args.clone(),
                        user.clone(),
                        None::<(&str, &str)>,
                    );
                }
                if res.is_ok() {
                    break;
                }
                sleep(1.).await;
            }
            if let Some(task) = res? {
                super::CHILD_PROCESS.lock().unwrap().push(task);
            }
            run_done = true;
        } else {
            run_done = false;
        }
        if !run_done {
            super::CHILD_PROCESS
                .lock()
                .unwrap()
                .push(crate::run_me(args)?);
        }
        for _ in 0..20 {
            sleep(0.3).await;
            if let Ok(s) = crate::ipc::connect(1000, "_cm").await {
                stream = Some(s);
                break;
            }
        }
        if stream.is_none() {
            bail!("Failed to connect to connection manager");
        }
    }

    let _res = tx_stream_ready.send(()).await;
    let stream = stream.ok_or(anyhow!("none stream"))?;
    match relay_cm_ipc(stream, &mut rx_to_cm, &tx_from_cm, &fs_write_backlog).await {
        CmLinkEnd::ConnectionGone => bail!("expected"),
        CmLinkEnd::CmGone(err) => Err(err),
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
enum CmLinkEnd {
    ConnectionGone,
    CmGone(hbb_common::anyhow::Error),
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn relay_cm_ipc<T>(
    stream: ipc::ConnectionTmpl<T>,
    rx_to_cm: &mut mpsc::UnboundedReceiver<ipc::Data>,
    tx_from_cm: &mpsc::UnboundedSender<ipc::Data>,
    fs_write_backlog: &AtomicUsize,
) -> CmLinkEnd
where
    T: hbb_common::tokio::io::AsyncRead + hbb_common::tokio::io::AsyncWrite + Unpin,
{
    let (mut reader, mut writer) = stream.split();
    let (tx_click_reply, mut rx_click_reply) = mpsc::unbounded_channel::<ipc::Data>();
    let reading = async {
        loop {
            match reader.next().await {
                Ok(Some(ipc::Data::ClickTime(_))) => {
                    let ct = CLICK_TIME.load(Ordering::SeqCst);
                    tx_click_reply.send(ipc::Data::ClickTime(ct)).ok();
                }
                Ok(Some(data)) => {
                    if tx_from_cm.send(data).is_err() {
                        return CmLinkEnd::ConnectionGone;
                    }
                }
                Ok(None) => {}
                Err(err) => return CmLinkEnd::CmGone(err),
            }
        }
    };
    let writing = async {
        loop {
            let data = tokio::select! {
                Some(reply) = rx_click_reply.recv() => reply,
                res = rx_to_cm.recv() => match res {
                    Some(data) => data,
                    None => return CmLinkEnd::ConnectionGone,
                },
            };
            let sent = match data {
                ipc::Data::FS(ipc::FS::WriteBlock { id, file_num, data, compressed }) => {
                    let block_len = data.len();
                    let header = ipc::Data::FS(ipc::FS::WriteBlock {
                        id,
                        file_num,
                        data: Bytes::new(),
                        compressed,
                    });
                    let sent = match writer.send(&header).await {
                        Ok(()) => writer.send_raw(data).await,
                        Err(err) => Err(err),
                    };
                    if sent.is_ok() {
                        fs_write_backlog.fetch_sub(block_len, Ordering::SeqCst);
                    }
                    sent
                }
                data => writer.send(&data).await,
            };
            if let Err(err) = sent {
                return CmLinkEnd::CmGone(err);
            }
        }
    };
    tokio::select! {
        end = reading => end,
        end = writing => end,
    }
}

#[cfg(windows)]
const SESSION_AGENT_FAILED: &str = "Connection failed";

#[cfg(any(windows, target_os = "macos"))]
const SESSION_TAKEN: &str = "Another technician is already connected to this user";

#[cfg(target_os = "macos")]
const NO_CONSOLE_SCREEN: &str = "No displays";
#[cfg(target_os = "macos")]
const MAX_SHARED_DOWNLOADS_LISTED: usize = 256;
#[cfg(target_os = "macos")]
const RECORDING_PICTURE_ASK_GAP: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(target_os = "macos")]
type SharedUserLink = super::user_link::UserLink;
#[cfg(not(target_os = "macos"))]
type SharedUserLink = ();

async fn next_user_link_reply(link: &mut Option<SharedUserLink>) -> Option<Message> {
    #[cfg(target_os = "macos")]
    return super::user_link::next_from(link).await;
    #[cfg(not(target_os = "macos"))]
    {
        let _ = link;
        std::future::pending().await
    }
}
const TUNNEL_PERSON_CHANGED: &str = "the person at the shared Mac changed";
#[cfg(target_os = "macos")]
const PRIVACY_NEEDS_A_PERSON: &str = "Privacy mode is not available while no user is logged in";
#[cfg(target_os = "macos")]
const SHARED_HOST_TOOLS: &[&str] = &["privacy-mode", "annotate"];
#[cfg(target_os = "macos")]
const PASSWORD_GIVER_LEFT: &str = "The person who gave this password is no longer at the computer. Ask for a new one-time password.";
#[cfg(target_os = "macos")]
const ACCEPTER_LEFT: &str = "The person who accepted this connection is no longer at the computer.";

#[cfg(any(windows, target_os = "macos"))]
const RECORDING_NOT_READY: &str = "The recordings folder on this server is not ready";

#[cfg(windows)]
fn close_bound_client(
    inner: &mut ConnInner,
    window: &mpsc::UnboundedSender<ipc::Data>,
    reason: &str,
) {
    let mut misc = Misc::new();
    misc.set_close_reason(reason.to_owned());
    let mut msg = Message::new();
    msg.set_misc(misc);
    inner.send(Arc::new(msg));
    let window = window.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        window.send(ipc::Data::Close).ok();
    });
}

#[cfg(windows)]
async fn start_session_cm_ipc(
    sid: u32,
    mut rx_to_cm: mpsc::UnboundedReceiver<ipc::Data>,
    tx_from_cm: mpsc::UnboundedSender<ipc::Data>,
    ready: tokio::sync::oneshot::Sender<()>,
    fs_write_backlog: Arc<AtomicUsize>,
    close_when_unreachable: bool,
) {
    let mut stream = ipc::connect_session_cm(1000, sid).await.ok();
    if stream.is_none() {
        match crate::platform::run_as_session_user(vec!["--cm", "--session-cm"], sid) {
            Ok(Some(child)) => super::CHILD_PROCESS.lock().unwrap().push(child),
            Ok(None) => {}
            Err(e) => {
                log::error!("Could not start the connection manager in session {}: {}", sid, e);
                if close_when_unreachable {
                    tx_from_cm.send(ipc::Data::Close).ok();
                }
                return;
            }
        }
        for _ in 0..30 {
            sleep(0.3).await;
            if let Ok(s) = ipc::connect_session_cm(1000, sid).await {
                stream = Some(s);
                break;
            }
        }
    }
    let Some(stream) = stream else {
        log::error!("Could not reach the connection manager in session {}", sid);
        if close_when_unreachable {
            tx_from_cm.send(ipc::Data::Close).ok();
        }
        return;
    };
    ready.send(()).ok();
    let connection_gone = matches!(
        relay_cm_ipc(stream, &mut rx_to_cm, &tx_from_cm, &fs_write_backlog).await,
        CmLinkEnd::ConnectionGone
    );
    if !connection_gone {
        log::info!("The connection manager in session {} went away, closing the bound connection", sid);
        tx_from_cm.send(ipc::Data::Close).ok();
    }
}

// in case screen is sleep and blank, here to activate it
fn try_activate_screen() {
    #[cfg(windows)]
    std::thread::spawn(|| {
        crate::local_activity::remote_input();
        mouse_move_relative(-6, -6);
        std::thread::sleep(std::time::Duration::from_millis(30));
        mouse_move_relative(6, 6);
        crate::local_activity::remote_input();
    });
}

pub enum AlarmAuditType {
    IpWhitelist = 0,
    ExceedThirtyAttempts = 1,
    SixAttemptsWithinOneMinute = 2,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileActionLog {
    id: i32,
    conn_id: i32,
    path: String,
    dir: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileRenameLog {
    conn_id: i32,
    path: String,
    new_name: String,
}

struct FileRemoveLogControl {
    conn_id: i32,
    instant: Instant,
    removed_files: Vec<FileRemoveFile>,
    removed_dirs: Vec<FileRemoveDir>,
}

impl FileRemoveLogControl {
    fn new(conn_id: i32) -> Self {
        FileRemoveLogControl {
            conn_id,
            instant: Instant::now(),
            removed_files: vec![],
            removed_dirs: vec![],
        }
    }

    fn on_remove_file(&mut self, f: FileRemoveFile) -> Option<ipc::Data> {
        self.instant = Instant::now();
        self.removed_files.push(f.clone());
        Some(ipc::Data::FileTransferLog((
            "remove".to_string(),
            serde_json::to_string(&FileActionLog {
                id: f.id,
                conn_id: self.conn_id,
                path: f.path,
                dir: false,
            })
            .unwrap_or_default(),
        )))
    }

    fn on_remove_dir(&mut self, d: FileRemoveDir) -> Option<ipc::Data> {
        self.instant = Instant::now();
        let direct_child = |parent: &str, child: &str| {
            PathBuf::from(child).parent().map(|x| x.to_path_buf()) == Some(PathBuf::from(parent))
        };
        self.removed_files
            .retain(|f| !direct_child(&f.path, &d.path));
        self.removed_dirs
            .retain(|x| !direct_child(&d.path, &x.path));
        if !self
            .removed_dirs
            .iter()
            .any(|x| direct_child(&x.path, &d.path))
        {
            self.removed_dirs.push(d.clone());
        }
        Some(ipc::Data::FileTransferLog((
            "remove".to_string(),
            serde_json::to_string(&FileActionLog {
                id: d.id,
                conn_id: self.conn_id,
                path: d.path,
                dir: true,
            })
            .unwrap_or_default(),
        )))
    }

    fn on_timer(&mut self) -> Vec<ipc::Data> {
        if self.instant.elapsed().as_secs() < 1 {
            return vec![];
        }
        let mut v: Vec<ipc::Data> = vec![];
        self.removed_files
            .drain(..)
            .map(|f| {
                v.push(ipc::Data::FileTransferLog((
                    "remove".to_string(),
                    serde_json::to_string(&FileActionLog {
                        id: f.id,
                        conn_id: self.conn_id,
                        path: f.path,
                        dir: false,
                    })
                    .unwrap_or_default(),
                )));
            })
            .count();
        self.removed_dirs
            .drain(..)
            .map(|d| {
                v.push(ipc::Data::FileTransferLog((
                    "remove".to_string(),
                    serde_json::to_string(&FileActionLog {
                        id: d.id,
                        conn_id: self.conn_id,
                        path: d.path,
                        dir: true,
                    })
                    .unwrap_or_default(),
                )));
            })
            .count();
        v
    }
}

#[cfg(not(target_os = "ios"))]
fn start_wakelock_thread() -> std::sync::mpsc::Sender<(usize, usize)> {
    use crate::platform::{get_wakelock, WakeLock};
    let (tx, rx) = std::sync::mpsc::channel::<(usize, usize)>();
    std::thread::spawn(move || {
        let mut wakelock: Option<WakeLock> = None;
        let mut last_display = false;
        loop {
            match rx.recv() {
                Ok((conn_count, remote_count)) => {
                    if conn_count == 0 {
                        wakelock = None;
                    } else {
                        let mut display = remote_count > 0;
                        if let Some(_w) = wakelock.as_mut() {
                            if display != last_display {
                                #[cfg(any(target_os = "windows", target_os = "macos"))]
                                {
                                    log::info!("set wakelock display to {display}");
                                    if let Err(e) = _w.set_display(display) {
                                        log::error!(
                                            "failed to set wakelock display to {display}: {e:?}"
                                        );
                                    }
                                }
                            }
                        } else {
                            if cfg!(any(target_os = "linux", target_os = "freebsd")) {
                                display = true;
                            }
                            wakelock = Some(get_wakelock(display));
                        }
                        last_display = display;
                    }
                }
                Err(e) => {
                    log::error!("wakelock receive error: {e:?}");
                    break;
                }
            }
        }
    });
    tx
}
#[cfg(windows)]
pub struct PortableState {
    pub last_uac: bool,
    pub last_foreground_window_elevated: bool,
    pub last_running: Option<bool>,
    pub is_installed: bool,
}

#[cfg(windows)]
impl Default for PortableState {
    fn default() -> Self {
        Self {
            is_installed: crate::platform::is_installed(),
            last_uac: Default::default(),
            last_foreground_window_elevated: Default::default(),
            last_running: Default::default(),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            self.release_pressed_modifiers();
            release_mouse_owner(self.inner.id());
        }
        #[cfg(target_os = "macos")]
        SHARED_SCREENS_TO_PRINT_ON.lock().unwrap().remove(&self.inner.id());
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
struct LinuxHeadlessHandle {
    pub is_headless_allowed: bool,
    pub is_headless: bool,
    pub wait_ipc_timeout: u64,
    pub rx_cm_stream_ready: mpsc::Receiver<()>,
    pub tx_desktop_ready: mpsc::Sender<()>,
}

#[cfg(target_os = "linux")]
impl LinuxHeadlessHandle {
    pub fn new(rx_cm_stream_ready: mpsc::Receiver<()>, tx_desktop_ready: mpsc::Sender<()>) -> Self {
        let is_headless_allowed = crate::is_server() && crate::platform::is_headless_allowed();
        let is_headless = is_headless_allowed && linux_desktop_manager::is_headless();
        Self {
            is_headless_allowed,
            is_headless,
            wait_ipc_timeout: 10_000,
            rx_cm_stream_ready,
            tx_desktop_ready,
        }
    }

    pub fn try_start_desktop(&mut self, os_login: Option<&OSLogin>) -> String {
        if self.is_headless_allowed {
            match os_login {
                Some(os_login) => {
                    linux_desktop_manager::try_start_desktop(&os_login.username, &os_login.password)
                }
                None => linux_desktop_manager::try_start_desktop("", ""),
            }
        } else {
            "".to_string()
        }
    }

    pub async fn wait_desktop_cm_ready(&mut self) {
        if self.is_headless {
            self.tx_desktop_ready.send(()).await.ok();
            let _res = timeout(self.wait_ipc_timeout, self.rx_cm_stream_ready.recv()).await;
        }
    }
}

#[cfg(target_os = "freebsd")]
impl LinuxHeadlessHandle {
    pub fn new(rx_cm_stream_ready: mpsc::Receiver<()>, tx_desktop_ready: mpsc::Sender<()>) -> Self {
        Self {
            is_headless_allowed: false,
            is_headless: false,
            wait_ipc_timeout: 10_000,
            rx_cm_stream_ready,
            tx_desktop_ready,
        }
    }

    pub fn try_start_desktop(&mut self, _os_login: Option<&OSLogin>) -> String {
        "".to_string()
    }

    pub async fn wait_desktop_cm_ready(&mut self) {}
}

extern "C" fn connection_shutdown_hook() {
    // https://stackoverflow.com/questions/35980148/why-does-an-atexit-handler-panic-when-it-accesses-stdout
    // Please make sure there is no print in the call stack
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    {
        *WALLPAPER_REMOVER.lock().unwrap() = None;
    }
}

#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
struct Retina {
    displays: Vec<DisplayInfo>,
}

#[cfg(target_os = "macos")]
impl Retina {
    #[inline]
    fn set_displays(&mut self, displays: &Vec<DisplayInfo>) {
        self.displays = displays.clone();
    }

    #[inline]
    fn on_mouse_event(&mut self, e: &mut MouseEvent, current: usize) {
        let evt_type = e.mask & 0x7;
        if evt_type == crate::input::MOUSE_TYPE_WHEEL || evt_type == crate::input::MOUSE_TYPE_MOVE_RELATIVE {
            // x and y are always 0, +1 or -1
            return;
        }
        let (x, y) = self.map_point(e.x, e.y, current);
        e.x = x;
        e.y = y;
    }

    #[inline]
    fn map_shape(&self, s: &mut DrawShape, current: usize) {
        (s.x1, s.y1) = self.map_point(s.x1, s.y1, current);
        (s.x2, s.y2) = self.map_point(s.x2, s.y2, current);
        s.points.truncate(crate::whiteboard::MAX_SHAPE_POINT_VALUES);
        let points: Vec<i32> = s
            .points
            .chunks_exact(2)
            .flat_map(|p| {
                let (x, y) = self.map_point(p[0], p[1], current);
                [x, y]
            })
            .collect();
        s.points = points;
    }

    fn map_point(&self, x: i32, y: i32, current: usize) -> (i32, i32) {
        let Some(d) = self.displays.get(current) else {
            return (x, y);
        };
        let s = d.scale;
        if s > 1.0 && x >= d.x && y >= d.y && x < d.x + d.width && y < d.y + d.height {
            (
                d.x + ((x - d.x) as f64 / s) as i32,
                d.y + ((y - d.y) as f64 / s) as i32,
            )
        } else {
            (x, y)
        }
    }

    #[inline]
    fn on_cursor_pos(&mut self, pos: &CursorPosition, current: usize) -> Option<Message> {
        let Some(d) = self.displays.get(current) else {
            return None;
        };
        let s = d.scale;
        if s > 1.0
            && pos.x >= d.x
            && pos.y >= d.y
            && (pos.x - d.x) as f64 * s < d.width as f64
            && (pos.y - d.y) as f64 * s < d.height as f64
        {
            let mut pos = pos.clone();
            pos.x = d.x + ((pos.x - d.x) as f64 * s) as i32;
            pos.y = d.y + ((pos.y - d.y) as f64 * s) as i32;
            let mut msg = Message::new();
            msg.set_cursor_position(pos);
            return Some(msg);
        }
        None
    }
}

fn session_people_kind(conn_type: AuthConnType) -> &'static str {
    match conn_type {
        AuthConnType::Remote => "desktop",
        AuthConnType::FileTransfer => "file_transfer",
        AuthConnType::PortForward => "tunnel",
        AuthConnType::ViewCamera => "camera",
        AuthConnType::Terminal => "terminal",
    }
}

mod raii {
    // ALIVE_CONNS: all connections, including unauthorized connections
    // AUTHED_CONNS: all authorized connections
    
    use super::*;
    pub struct ConnectionID(i32);

    impl ConnectionID {
        pub fn new(id: i32) -> Self {
            ALIVE_CONNS.lock().unwrap().push(id);
            Self(id)
        }
    }

    impl Drop for ConnectionID {
        fn drop(&mut self) {
            ALIVE_CONNS.lock().unwrap().retain(|&c| c != self.0);
            crate::server::session_people::leave(self.0);
        }
    }

    pub struct AuthedConnID(i32, AuthConnType);

    impl AuthedConnID {
        pub fn new(conn_id: i32, conn_type: AuthConnType, session_key: SessionKey) -> Self {
            AUTHED_CONNS
                .lock()
                .unwrap()
                .push((conn_id, conn_type, session_key));
            #[cfg(not(target_os = "ios"))]
            Self::check_wake_lock();
            use std::sync::Once;
            static _ONCE: Once = Once::new();
            _ONCE.call_once(|| {
                shutdown_hooks::add_shutdown_hook(connection_shutdown_hook);
            });
            if conn_type == AuthConnType::Remote || conn_type == AuthConnType::ViewCamera {
                video_service::VIDEO_QOS
                    .lock()
                    .unwrap()
                    .on_connection_open(conn_id);
            }
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "freebsd"))]
            if conn_type == AuthConnType::Remote {
                if Config::get_option("enable-remote-printing") == "Y" {
                    // On Windows, install printer here (no admin prompt needed).
                    // On macOS, printer is installed when user enables the setting
                    // (requires admin prompt, so we only do it once from settings UI).
                    #[cfg(target_os = "windows")]
                    if crate::platform::is_remote_printing_available() {
                        if let Err(e) = crate::platform::install_virtual_printer() {
                            log::error!("Failed to install virtual printer on session start: {}", e);
                        }
                    } else {
                        if crate::platform::is_virtual_printer_installed() {
                            if let Err(e) = crate::platform::uninstall_virtual_printer() {
                                log::error!("Failed to remove stale virtual printer: {}", e);
                            }
                        }
                        log::warn!("Remote printing requires the PDF printer driver (Windows 10 or newer); skipping");
                    }
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    if let Err(e) = crate::platform::install_virtual_printer() {
                        log::error!("Failed to install virtual printer on session start: {}", e);
                    }
                    #[cfg(target_os = "macos")]
                    if !crate::shared_mac::is_host() && !crate::platform::macos::is_virtual_printer_installed() {
                        log::warn!("Remote printing enabled but printer not installed — skipping (enable in Settings to install)");
                    }
                    #[cfg(target_os = "macos")]
                    let should_start_printing = !crate::shared_mac::is_host()
                        && crate::platform::macos::is_virtual_printer_installed();
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    let should_start_printing = crate::platform::linux::is_virtual_printer_installed();
                    #[cfg(target_os = "windows")]
                    let should_start_printing = crate::platform::is_remote_printing_available();
                    if should_start_printing {
                        crate::server::printer_service::start_remote_printing();
                    }
                }
            }
            #[cfg(target_os = "macos")]
            if conn_type == AuthConnType::Remote && crate::shared_mac::is_host() {
                set_up_shared_printer();
            }
            #[cfg(target_os = "windows")]
            if conn_type == AuthConnType::Remote
                && Config::get_option("enable-remote-printing") != "Y"
                && crate::platform::is_virtual_printer_installed()
            {
                if let Err(e) = crate::platform::uninstall_virtual_printer() {
                    log::error!("Failed to remove the virtual printer while Remote Printing is off: {}", e);
                }
            }
            Self(conn_id, conn_type)
        }

        #[cfg(not(target_os = "ios"))]
        fn check_wake_lock() {
            let conn_count = AUTHED_CONNS.lock().unwrap().len();
            let remote_count = AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.1 == AuthConnType::Remote)
                .count();
            allow_err!(WAKELOCK_SENDER
                .lock()
                .unwrap()
                .send((conn_count, remote_count)));
        }

        #[allow(dead_code)]
        pub fn non_port_forward_conn_count() -> usize {
            AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.1 != AuthConnType::PortForward)
                .count()
        }

        pub fn other_remote_live(conn_id: i32) -> bool {
            AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.0 != conn_id && c.1 == AuthConnType::Remote)
        }

        pub fn session_reconnected(conn_id: i32, key: &SessionKey) -> bool {
            AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.0 > conn_id && c.1 == AuthConnType::Remote && &c.2 == key)
        }

        pub fn check_remove_session(conn_id: i32, key: SessionKey) {
            let mut lock = SESSIONS.lock().unwrap();
            let contains = lock.contains_key(&key);
            if contains {
                // No two remote connections with the same session key, just for ensure.
                let is_remote = AUTHED_CONNS
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.0 == conn_id && c.1 == AuthConnType::Remote);
                // If there are 2 connections with the same peer_id and session_id, a remote connection and a file transfer or port forward connection,
                // If any of the connections is closed allowing retry, this will not be called;
                // If the file transfer/port forward connection is closed with no retry, the session should be kept for remote control menu action;
                // If the remote connection is closed with no retry, keep the session is not reasonable in case there is a retry button in the remote side, and ignore network fluctuations.
                let another_remote = AUTHED_CONNS
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.0 != conn_id && c.2 == key && c.1 == AuthConnType::Remote);
                if is_remote || !another_remote {
                    lock.remove(&key);
                    log::info!("remove session");
                } else {
                    // Keep the session if there is another remote connection with same peer_id and session_id.
                    log::info!("skip remove session");
                }
            }
        }

        pub fn update_or_insert_session(
            key: SessionKey,
            salted_password: Option<Zeroizing<Vec<u8>>>,
            tfa: Option<bool>,
        ) {
            let mut lock = SESSIONS.lock().unwrap();
            let session = lock.get_mut(&key);
            if let Some(session) = session {
                if let Some(salted_password) = salted_password {
                    session.salted_password = salted_password;
                }
                if let Some(tfa) = tfa {
                    session.tfa = tfa;
                }
            } else {
                lock.insert(
                    key,
                    Session {
                        salted_password: salted_password.unwrap_or_default(),
                        tfa: tfa.unwrap_or_default(),
                        last_recv_time: Arc::new(Mutex::new(Instant::now())),
                    },
                );
            }
        }

        pub fn set_session_2fa(key: SessionKey) {
            let mut lock = SESSIONS.lock().unwrap();
            let session = lock.get_mut(&key);
            if let Some(session) = session {
                session.tfa = true;
            } else {
                lock.insert(
                    key,
                    Session {
                        last_recv_time: Arc::new(Mutex::new(Instant::now())),
                        salted_password: Default::default(),
                        tfa: true,
                    },
                );
            }
        }

        pub fn conn_type(&self) -> AuthConnType {
            self.1
        }
    }

    impl Drop for AuthedConnID {
        fn drop(&mut self) {
            if self.1 == AuthConnType::Remote || self.1 == AuthConnType::ViewCamera {
                scrap::codec::Encoder::update(scrap::codec::EncodingUpdate::Remove(self.0));
                video_service::VIDEO_QOS
                    .lock()
                    .unwrap()
                    .on_connection_close(self.0);
            }
            AUTHED_CONNS.lock().unwrap().retain(|c| c.0 != self.0);
            if AUTHED_CONNS.lock().unwrap().is_empty() && crate::session_history::new_password_after_session() {
                hbb_common::password_security::update_temporary_password();
                log::info!("new one-time password after the last session ended");
            }
            if self.1 == AuthConnType::Remote || self.1 == AuthConnType::FileTransfer {
                let session_conns = AUTHED_CONNS
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|c| c.1 == AuthConnType::Remote || c.1 == AuthConnType::FileTransfer)
                    .count();
                if session_conns == 0 {
                    #[cfg(not(target_os = "ios"))]
                    crate::dashboard::set_in_session(false, "", "", "", "");
                }
            }
            let remote_count = AUTHED_CONNS
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.1 == AuthConnType::Remote)
                .count();
            if remote_count == 0 {
                #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
                {
                    *WALLPAPER_REMOVER.lock().unwrap() = None;
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                display_service::restore_resolutions();
                #[cfg(windows)]
                let _ = virtual_display_manager::reset_all();
                #[cfg(target_os = "linux")]
                if self.1 == AuthConnType::Remote || self.1 == AuthConnType::ViewCamera {
                    crate::server::wayland::try_close_portal_session();
                }
                // Stop the print pipe server when last remote session ends.
                // Keep the virtual printer installed to avoid clipboard conflicts
                // caused by AddPrinterW/DeletePrinter triggering clipboard events
                // (which VirtualBox shared clipboard syncs to the host, locking it).
                #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
                {
                    crate::server::printer_service::stop_remote_printing();
                }
            }
            #[cfg(not(target_os = "ios"))]
            Self::check_wake_lock();
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                use crate::whiteboard;
                whiteboard::unregister_whiteboard(whiteboard::get_key_cursor(self.0));
                whiteboard::unregister_whiteboard(whiteboard::get_key_draw(self.0));
            }
        }
    }
}

mod test {
    #[allow(unused)]
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn retina() {
        let mut retina = Retina {
            displays: vec![DisplayInfo {
                x: 10,
                y: 10,
                width: 1000,
                height: 1000,
                scale: 2.0,
                ..Default::default()
            }],
        };
        let mut mouse: MouseEvent = MouseEvent {
            x: 510,
            y: 510,
            ..Default::default()
        };
        retina.on_mouse_event(&mut mouse, 0);
        assert_eq!(mouse.x, 260);
        assert_eq!(mouse.y, 260);
        let pos = CursorPosition {
            x: 260,
            y: 260,
            ..Default::default()
        };
        let msg = retina.on_cursor_pos(&pos, 0).unwrap();
        let pos = msg.cursor_position();
        assert_eq!(pos.x, 510);
        assert_eq!(pos.y, 510);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_drawing_lands_where_the_mouse_would() {
        let retina = Retina {
            displays: vec![DisplayInfo {
                x: 10,
                y: 10,
                width: 1000,
                height: 1000,
                scale: 2.0,
                ..Default::default()
            }],
        };
        let mut shape = DrawShape {
            x1: 510,
            y1: 510,
            x2: 110,
            y2: 110,
            points: vec![510, 510, 110],
            ttl_ms: u32::MAX,
            ..Default::default()
        };
        retina.map_shape(&mut shape, 0);
        assert_eq!((shape.x1, shape.y1, shape.x2, shape.y2), (260, 260, 60, 60));
        assert_eq!(shape.points, vec![260, 260]);
        let drawn = crate::whiteboard::shape_of(&shape);
        assert_eq!(drawn.ttl_ms, crate::whiteboard::MAX_TTL_MS);
        assert_ne!(drawn.argb, 0);
        let mut long = DrawShape {
            points: vec![1; crate::whiteboard::MAX_SHAPE_POINT_VALUES + 3],
            ..Default::default()
        };
        retina.map_shape(&mut long, 0);
        assert_eq!(long.points.len(), crate::whiteboard::MAX_SHAPE_POINT_VALUES);
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn message_box(msgtype: &str, title: &str, text: &str) -> Message {
    let mut msg_out = Message::new();
    msg_out.set_message_box(MessageBox {
        msgtype: msgtype.to_owned(),
        title: title.to_owned(),
        text: text.to_owned(),
        link: "".to_owned(),
        ..Default::default()
    });
    msg_out
}

#[cfg(target_os = "macos")]
const LOGIN_SCREEN_INPUT_BLOCKED_TIP: &str = "HopToDesk is not allowed to control this Mac yet, so your keys and clicks do not arrive at its login screen. On the Mac, turn on HopToDesk in System Settings, Privacy & Security, Accessibility.";

const TFA_WRONG_CODES_PER_CONNECTION: u32 = 5;

fn tfa_wrong_codes_exhausted(wrong_codes: u32) -> bool {
    wrong_codes >= TFA_WRONG_CODES_PER_CONNECTION
}

const TFA_DEVICE_FREE_WRONG_CODES: u32 = 10;
const TFA_DEVICE_FIRST_LOCK_MS: i64 = 60_000;
const TFA_DEVICE_MAX_LOCK_MS: i64 = 3_600_000;
const TFA_DEVICE_QUIET_RESET_MS: i64 = 86_400_000;
const TFA_DEVICE_LOCKED_MSG: &str = "Too many wrong attempts";

#[derive(Debug, PartialEq)]
enum TfaVerdict {
    DeviceLocked,
    Right,
    Wrong,
    Unchecked,
}

#[derive(Default)]
struct TfaDeviceGuard {
    wrong_codes: u32,
    last_wrong_ms: i64,
    locked_until_ms: i64,
}

impl TfaDeviceGuard {
    fn check(&mut self, now_ms: i64, code_is_right: impl FnOnce() -> Option<bool>) -> TfaVerdict {
        if now_ms < self.locked_until_ms {
            return TfaVerdict::DeviceLocked;
        }
        match code_is_right() {
            Some(true) => {
                *self = Self::default();
                TfaVerdict::Right
            }
            Some(false) => {
                self.record_wrong_code(now_ms);
                TfaVerdict::Wrong
            }
            None => TfaVerdict::Unchecked,
        }
    }

    fn record_wrong_code(&mut self, now_ms: i64) {
        if now_ms - self.last_wrong_ms >= TFA_DEVICE_QUIET_RESET_MS {
            self.wrong_codes = 0;
        }
        self.wrong_codes = self.wrong_codes.saturating_add(1);
        self.last_wrong_ms = now_ms;
        if self.wrong_codes >= TFA_DEVICE_FREE_WRONG_CODES {
            let doublings = (self.wrong_codes - TFA_DEVICE_FREE_WRONG_CODES).min(6);
            let lock_ms = (TFA_DEVICE_FIRST_LOCK_MS << doublings).min(TFA_DEVICE_MAX_LOCK_MS);
            self.locked_until_ms = now_ms + lock_ms;
        }
    }
}

#[cfg(test)]
mod tfa_wrong_code_limit_tests {
    use super::*;

    #[test]
    fn fifth_wrong_code_closes_the_connection() {
        assert!(!tfa_wrong_codes_exhausted(TFA_WRONG_CODES_PER_CONNECTION - 1));
        assert!(tfa_wrong_codes_exhausted(TFA_WRONG_CODES_PER_CONNECTION));
    }

    const START: i64 = 1_000_000_000;

    fn wrong(guard: &mut TfaDeviceGuard, now: i64) -> TfaVerdict {
        guard.check(now, || Some(false))
    }

    fn not_checked() -> Option<bool> {
        panic!("a code was checked while the device was locked")
    }

    #[test]
    fn tenth_wrong_code_locks_the_device_for_a_minute() {
        let mut guard = TfaDeviceGuard::default();
        for i in 0..TFA_DEVICE_FREE_WRONG_CODES {
            assert_eq!(wrong(&mut guard, START + i as i64), TfaVerdict::Wrong);
        }
        let last = START + TFA_DEVICE_FREE_WRONG_CODES as i64 - 1;
        assert_eq!(guard.check(last + 59_999, not_checked), TfaVerdict::DeviceLocked);
        assert_eq!(wrong(&mut guard, last + 60_000), TfaVerdict::Wrong);
    }

    #[test]
    fn nine_wrong_codes_leave_the_device_open() {
        let mut guard = TfaDeviceGuard::default();
        for i in 0..TFA_DEVICE_FREE_WRONG_CODES - 1 {
            wrong(&mut guard, START + i as i64);
        }
        assert_eq!(guard.check(START + 100, || Some(true)), TfaVerdict::Right);
    }

    #[test]
    fn each_further_wrong_code_doubles_the_wait_up_to_an_hour() {
        let mut guard = TfaDeviceGuard::default();
        let mut now = START;
        for _ in 0..TFA_DEVICE_FREE_WRONG_CODES {
            wrong(&mut guard, now);
        }
        let mut waits = vec![guard.locked_until_ms - now];
        for _ in 0..8 {
            now = guard.locked_until_ms;
            wrong(&mut guard, now);
            waits.push(guard.locked_until_ms - now);
        }
        let minute = 60_000;
        assert_eq!(
            waits,
            vec![minute, 2 * minute, 4 * minute, 8 * minute, 16 * minute, 32 * minute, 60 * minute, 60 * minute, 60 * minute]
        );
    }

    #[test]
    fn a_right_code_is_refused_while_the_device_is_locked() {
        let mut guard = TfaDeviceGuard::default();
        for _ in 0..TFA_DEVICE_FREE_WRONG_CODES {
            wrong(&mut guard, START);
        }
        assert_eq!(guard.check(START + 1, || Some(true)), TfaVerdict::DeviceLocked);
    }

    #[test]
    fn a_right_code_clears_the_count() {
        let mut guard = TfaDeviceGuard::default();
        for _ in 0..TFA_DEVICE_FREE_WRONG_CODES - 1 {
            wrong(&mut guard, START);
        }
        assert_eq!(guard.check(START, || Some(true)), TfaVerdict::Right);
        for _ in 0..TFA_DEVICE_FREE_WRONG_CODES - 1 {
            wrong(&mut guard, START);
        }
        assert_eq!(guard.check(START, || Some(true)), TfaVerdict::Right);
    }

    #[test]
    fn a_day_without_wrong_codes_clears_the_count() {
        let mut guard = TfaDeviceGuard::default();
        for _ in 0..TFA_DEVICE_FREE_WRONG_CODES - 1 {
            wrong(&mut guard, START);
        }
        let next_day = START + TFA_DEVICE_QUIET_RESET_MS;
        assert_eq!(wrong(&mut guard, next_day), TfaVerdict::Wrong);
        assert_eq!(guard.check(next_day + 1, || Some(true)), TfaVerdict::Right);
    }

    #[test]
    fn a_code_that_cannot_be_checked_changes_nothing() {
        let mut guard = TfaDeviceGuard::default();
        for _ in 0..TFA_DEVICE_FREE_WRONG_CODES - 1 {
            wrong(&mut guard, START);
        }
        assert_eq!(guard.check(START, || None), TfaVerdict::Unchecked);
        assert_eq!(guard.wrong_codes, TFA_DEVICE_FREE_WRONG_CODES - 1);
    }
}

#[cfg(test)]
mod tunnel_window_message_tests {
    use super::*;

    #[test]
    fn messages_for_the_viewer_are_kept_out_of_a_tunnel() {
        for data in [
            ipc::Data::ChatMessage { text: String::new() },
            ipc::Data::RawMessage(Vec::new()),
            ipc::Data::SwitchSidesBack,
            ipc::Data::VoiceCallResponse(true),
            ipc::Data::CloseVoiceCall(String::new()),
            ipc::Data::LinkDashboardResponse(true),
        ] {
            assert!(Connection::window_message_for_viewer(&data));
        }
    }

    #[test]
    fn control_messages_still_reach_a_tunnel_connection() {
        for data in [
            ipc::Data::Authorize,
            ipc::Data::Close,
            ipc::Data::CmErr(String::new()),
            ipc::Data::InviteResponse { id: 0, accepted: false },
        ] {
            assert!(!Connection::window_message_for_viewer(&data));
        }
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod cm_link_tests {
    use super::*;

    #[tokio::test]
    async fn a_file_block_and_a_large_cm_reply_cross_a_small_pipe() {
        let (server_end, cm_end) = tokio::io::duplex(8192);
        let mut cm = ipc::ConnectionTmpl::new(cm_end);
        let (tx_to_cm, mut rx_to_cm) = mpsc::unbounded_channel::<ipc::Data>();
        let (tx_from_cm, mut rx_from_cm) = mpsc::unbounded_channel::<ipc::Data>();
        let backlog = AtomicUsize::new(0);
        let block = Bytes::from(vec![7u8; 512 * 1024]);
        backlog.fetch_add(block.len(), Ordering::SeqCst);
        tx_to_cm
            .send(ipc::Data::FS(ipc::FS::WriteBlock {
                id: 1,
                file_num: 0,
                data: block.clone(),
                compressed: false,
            }))
            .unwrap();
        let reply_len = 256 * 1024;
        let fake_cm = async move {
            let header = cm.next().await.unwrap();
            assert!(matches!(
                header,
                Some(ipc::Data::FS(ipc::FS::WriteBlock { id: 1, .. }))
            ));
            cm.send(&ipc::Data::RawMessage(vec![1u8; reply_len]))
                .await
                .unwrap();
            assert_eq!(cm.next_raw().await.unwrap().len(), block.len());
            let forwarded = rx_from_cm.recv().await;
            drop(tx_to_cm);
            (cm, forwarded)
        };
        let relay = relay_cm_ipc(
            ipc::ConnectionTmpl::new(server_end),
            &mut rx_to_cm,
            &tx_from_cm,
            &backlog,
        );
        let (end, (_cm, forwarded)) = time::timeout(Duration::from_secs(10), async {
            tokio::join!(relay, fake_cm)
        })
        .await
        .expect("the relay and the cm blocked each other");
        assert!(matches!(end, CmLinkEnd::ConnectionGone));
        assert!(matches!(
            forwarded,
            Some(ipc::Data::RawMessage(v)) if v.len() == reply_len
        ));
        assert_eq!(backlog.load(Ordering::SeqCst), 0);
    }
}

fn history_kind(conn_type: AuthConnType) -> &'static str {
    match conn_type {
        AuthConnType::Remote => "remote_control",
        AuthConnType::FileTransfer => "file_transfer",
        AuthConnType::PortForward => "tunnel",
        AuthConnType::ViewCamera => "camera",
        AuthConnType::Terminal => "terminal",
    }
}

#[cfg(all(test, target_os = "macos"))]
mod shared_mac_host_tests {
    use super::*;

    fn misc(fill: impl FnOnce(&mut Misc)) -> Message {
        let mut misc = Misc::new();
        fill(&mut misc);
        let mut msg = Message::new();
        msg.set_misc(misc);
        msg
    }

    #[test]
    fn the_viewer_may_sign_in_look_and_control() {
        let mut login = Message::new();
        login.set_login_request(LoginRequest::new());
        let mut mouse = Message::new();
        mouse.set_mouse_event(MouseEvent::new());
        let mut key = Message::new();
        key.set_key_event(KeyEvent::new());
        for msg in [
            login,
            mouse,
            key,
            misc(|m| m.set_option(OptionMessage::new())),
            misc(|m| m.set_refresh_video(true)),
            misc(|m| m.set_switch_display(SwitchDisplay::new())),
            misc(|m| m.set_client_record_status(true)),
            misc(|m| m.set_chat_message(ChatMessage::new())),
        ] {
            assert!(Connection::shared_host_allows(&msg));
        }
        let mut clipboard = Message::new();
        clipboard.set_clipboard(Clipboard::new());
        let mut clipboards = Message::new();
        clipboards.set_multi_clipboards(MultiClipboards::new());
        assert!(Connection::shared_host_allows(&clipboard));
        assert!(Connection::shared_host_allows(&clipboards));
    }

    #[test]
    fn the_viewer_may_do_nothing_else() {
        let mut file = Message::new();
        file.set_file_action(FileAction::new());
        let mut os_login = Message::new();
        os_login.set_os_login(OSLogin::new());
        for msg in [
            file,
            os_login,
            misc(|m| m.set_restart_remote_device(true)),
            misc(|m| m.set_elevation_request(ElevationRequest::new())),
            Message::new(),
        ] {
            assert!(!Connection::shared_host_allows(&msg));
        }
    }

    #[test]
    fn a_camera_sign_in_is_refused() {
        assert!(!Connection::asks_for_more_than_the_screen(&LoginRequest::new()));
        let mut lr = LoginRequest::new();
        lr.set_file_transfer(FileTransfer::new());
        assert!(!Connection::asks_for_more_than_the_screen(&lr));
        let mut lr = LoginRequest::new();
        lr.set_port_forward(PortForward::new());
        assert!(!Connection::asks_for_more_than_the_screen(&lr));
        let mut lr = LoginRequest::new();
        lr.set_terminal(Terminal::new());
        assert!(!Connection::asks_for_more_than_the_screen(&lr));
        let mut lr = LoginRequest::new();
        lr.set_view_camera(ViewCamera::new());
        assert!(Connection::asks_for_more_than_the_screen(&lr));
    }

    fn display(width: i32, height: i32) -> DisplayInfo {
        DisplayInfo { width, height, ..Default::default() }
    }

    fn frame_of(display: i32) -> Message {
        let mut msg = Message::new();
        msg.set_video_frame(VideoFrame { display, ..Default::default() });
        msg
    }

    #[test]
    fn every_shown_screen_is_recorded_at_its_size() {
        let mut screens = RecordedScreens::on(&[display(1920, 1080), display(1280, 800)]);
        assert_eq!(screens.frame_size(&frame_of(0)), Some((0, 1920, 1080)));
        assert_eq!(screens.frame_size(&frame_of(1)), Some((1, 1280, 800)));
        assert_eq!(screens.frame_size(&frame_of(2)), None);
        let resized = misc(|m| {
            m.set_switch_display(SwitchDisplay { display: 1, width: 2560, height: 1600, ..Default::default() })
        });
        assert_eq!(screens.frame_size(&resized), None);
        assert_eq!(screens.frame_size(&frame_of(1)), Some((1, 2560, 1600)));
        assert_eq!(screens.frame_size(&frame_of(0)), Some((0, 1920, 1080)));
        let mut cursor = Message::new();
        cursor.set_cursor_position(CursorPosition::new());
        assert_eq!(screens.frame_size(&cursor), None);
    }

    #[test]
    fn a_screen_of_unknown_size_is_not_recorded() {
        let mut screens = RecordedScreens::on(&[display(0, 0)]);
        assert_eq!(screens.frame_size(&frame_of(0)), None);
        let mut layout = Message::new();
        layout.set_peer_info(PeerInfo { displays: vec![display(800, 600)].into(), ..Default::default() });
        assert_eq!(screens.frame_size(&layout), None);
        assert_eq!(screens.frame_size(&frame_of(0)), Some((0, 800, 600)));
    }

    #[test]
    fn a_frame_that_cannot_start_a_file_asks_for_a_picture_once_a_second() {
        let scratch = std::env::temp_dir().join(format!("htd-console-recording-{}", std::process::id()));
        let mut recording = ConsoleRecording::to(scratch.to_string_lossy().into_owned(), 0, "", "", &[display(64, 64)]);
        let mut frame = Message::new();
        frame.set_video_frame(VideoFrame {
            union: Some(video_frame::Union::Vp9s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame { key: false, ..Default::default() }].into(),
                ..Default::default()
            })),
            ..Default::default()
        });
        assert_eq!(recording.write(&frame), Recorded::WantsAPicture);
        assert_eq!(recording.write(&frame), Recorded::Dropped);
        let mut cursor = Message::new();
        cursor.set_cursor_position(CursorPosition::new());
        assert_eq!(recording.write(&cursor), Recorded::NotAPicture);
        assert_eq!(recording.write(&frame_of(5)), Recorded::Dropped);
        let mut empty = Message::new();
        empty.set_video_frame(VideoFrame {
            union: Some(video_frame::Union::Vp9s(EncodedVideoFrames::default())),
            ..Default::default()
        });
        assert_eq!(recording.write(&empty), Recorded::Dropped);
        let mut screenshot = Message::new();
        screenshot.set_screenshot_response(ScreenshotResponse { data: vec![1].into(), ..Default::default() });
        assert_eq!(recording.write(&screenshot), Recorded::Dropped);
        drop(recording);
        std::fs::remove_dir_all(&scratch).ok();
    }

    #[test]
    fn the_viewer_may_list_its_own_recording() {
        assert!(Connection::shared_host_allows(&misc(|m| m.set_recording_finished(RecordingFinished::new()))));
    }

    #[test]
    fn a_file_session_may_only_send_file_work() {
        let mut action = Message::new();
        action.set_file_action(FileAction::new());
        let mut response = Message::new();
        response.set_file_response(FileResponse::new());
        let mut login = Message::new();
        login.set_login_request(LoginRequest::new());
        for msg in [action, response, login] {
            assert!(Connection::shared_files_allow(&msg));
        }
        let mut key = Message::new();
        key.set_key_event(KeyEvent::new());
        let mut clipboard = Message::new();
        clipboard.set_clipboard(Clipboard::new());
        let mut terminal = Message::new();
        terminal.set_terminal_action(TerminalAction::new());
        for msg in [
            key,
            clipboard,
            terminal,
            misc(|m| m.set_chat_message(ChatMessage::new())),
            misc(|m| m.set_option(OptionMessage::new())),
            Message::new(),
        ] {
            assert!(!Connection::shared_files_allow(&msg));
        }
    }

    #[test]
    fn a_terminal_session_may_only_send_terminal_work() {
        let mut action = Message::new();
        action.set_terminal_action(TerminalAction::new());
        let mut login = Message::new();
        login.set_login_request(LoginRequest::new());
        for msg in [action, login] {
            assert!(Connection::shared_terminal_allows(&msg));
        }
        let mut key = Message::new();
        key.set_key_event(KeyEvent::new());
        let mut file = Message::new();
        file.set_file_action(FileAction::new());
        let mut reply = Message::new();
        reply.set_terminal_response(TerminalResponse::new());
        for msg in [key, file, reply, misc(|m| m.set_option(OptionMessage::new())), Message::new()] {
            assert!(!Connection::shared_terminal_allows(&msg));
        }
        let mut reply = Message::new();
        reply.set_terminal_response(TerminalResponse::new());
        let mut action = Message::new();
        action.set_terminal_action(TerminalAction::new());
        assert!(super::super::shared_terminal::user_may_send(&reply));
        assert!(!super::super::shared_terminal::user_may_send(&action));
        assert!(super::super::shared_terminal::viewer_may_send(&action));
        assert!(!super::super::shared_terminal::viewer_may_send(&reply));
    }

    #[test]
    fn a_capture_process_may_send_the_picture_and_the_pointer() {
        let mut frame = Message::new();
        frame.set_video_frame(VideoFrame::new());
        let mut cursor = Message::new();
        cursor.set_cursor_position(CursorPosition::new());
        let mut screenshot = Message::new();
        screenshot.set_screenshot_response(ScreenshotResponse::new());
        for msg in [frame, cursor, screenshot, misc(|m| m.set_switch_display(SwitchDisplay::new()))] {
            assert!(Connection::capture_may_send(msg, "", &CaptureServices::default(), 501).is_some());
        }
    }

    #[test]
    fn privacy_mode_goes_to_the_user_and_only_its_answer_comes_back() {
        use back_notification::PrivacyModeState::*;
        let answer = |state| crate::common::make_privacy_mode_msg(state, String::new());
        let mut block = BackNotification::new();
        block.set_block_input_state(back_notification::BlockInputState::BlkOnSucceeded);
        assert!(Connection::shared_host_allows(&misc(|m| m.set_toggle_privacy_mode(TogglePrivacyMode::new()))));
        assert!(Connection::shared_host_allows(&misc(|m| m.set_annotation(Annotation::new()))));
        for state in [PrvOnSucceeded, PrvOnFailed, PrvOffSucceeded, PrvOffByPeer, PrvNotSupported] {
            assert!(Connection::capture_may_send(answer(state), "", &CaptureServices::default(), 501).is_some());
        }
        for msg in [answer(PrvOnByOther), answer(PrvStateUnknown), misc(|m| m.set_back_notification(block))] {
            assert!(Connection::capture_may_send(msg, "", &CaptureServices::default(), 501).is_none());
        }
    }

    #[test]
    fn the_tools_are_offered_only_while_a_person_is_at_the_screen() {
        let base = r#"{"bound_session":true,"bound_session_tools":["privacy-mode"]}"#;
        for console in [None, Some(0)] {
            assert_eq!(Connection::additions_for(base, console), r#"{"bound_session":true}"#);
        }
        assert!(Connection::additions_for(base, Some(501)).contains("annotate"));
        assert_eq!(Connection::additions_for("", Some(501)), "");
    }

    #[test]
    fn privacy_mode_belongs_to_one_session_until_it_ends() {
        let (owner, other) = (100000001, 100000002);
        crate::shared_mac::privacy_left_by(crate::shared_mac::privacy_owner().unwrap_or(owner));
        let on = crate::common::make_privacy_mode_msg(back_notification::PrivacyModeState::PrvOnSucceeded, String::new());
        let off = crate::common::make_privacy_mode_msg(back_notification::PrivacyModeState::PrvOffSucceeded, String::new());
        let failed = crate::common::make_privacy_mode_msg(back_notification::PrivacyModeState::PrvOnFailed, String::new());
        Connection::note_privacy_answer(owner, &on);
        Connection::note_privacy_answer(other, &failed);
        assert_eq!(crate::shared_mac::privacy_owner(), Some(owner));
        assert!(!crate::shared_mac::privacy_left_by(other));
        Connection::note_privacy_answer(owner, &off);
        assert_eq!(crate::shared_mac::privacy_owner(), None);
        Connection::note_privacy_answer(owner, &on);
        assert!(crate::shared_mac::privacy_left_by(owner));
        assert!(!crate::shared_mac::privacy_left_by(owner));
    }

    #[test]
    fn the_viewer_may_ask_for_a_screenshot() {
        let mut request = Message::new();
        request.set_screenshot_request(ScreenshotRequest::new());
        assert!(Connection::shared_host_allows(&request));
    }

    fn relay_for_tests() -> CaptureRelay {
        CaptureRelay {
            conn_id: 1,
            technician_id: String::new(),
            technician_name: String::new(),
            record: false,
            inner: ConnInner { id: 1, tx: None, tx_video: None },
            flow: CaptureFlow::default(),
            bound: Arc::new(std::sync::atomic::AtomicI64::new(NOBODY)),
            input_open: Default::default(),
            view: Default::default(),
            services: CaptureServices::default(),
            additions: r#"{"bound_session":true}"#.to_owned(),
            viewer_shows_notices: true,
            notice_shown: AtomicBool::new(false),
            gap_started: None,
            only_shows: None,
        }
    }

    #[test]
    fn a_one_time_password_session_shows_only_the_user_it_came_from() {
        let mut relay = relay_for_tests();
        assert!(relay.may_show(Some(501)) && relay.may_show(Some(0)) && relay.may_show(None));
        relay.only_shows = Some(501);
        assert!(relay.may_show(Some(501)));
        assert!(!relay.may_show(Some(502)));
        assert!(!relay.may_show(Some(0)));
        assert!(!relay.may_show(None));
    }

    fn two_displays() -> Vec<DisplayInfo> {
        vec![
            DisplayInfo { width: 1280, height: 800, ..Default::default() },
            DisplayInfo { x: 1280, width: 1920, height: 1080, ..Default::default() },
        ]
    }

    #[test]
    fn the_viewer_is_told_only_the_screen_is_shared() {
        let notices = Connection::screen_only_notices();
        assert_eq!(notices.len(), 3);
        for notice in &notices {
            let Some(message::Union::Misc(m)) = &notice.union else {
                panic!("not a permission notice");
            };
            assert!(!m.permission_info().enabled);
            let permission = m.permission_info().permission.enum_value();
            for shared in [
                Permission::Keyboard,
                Permission::Clipboard,
                Permission::Audio,
                Permission::File,
                Permission::Recording,
            ] {
                assert_ne!(permission, Ok(shared));
            }
        }
    }

    #[test]
    fn the_viewer_gets_the_layout_of_the_new_screen() {
        let relay = relay_for_tests();
        let messages = relay.layout_for_viewer(0, &two_displays(), 1);
        let Some(message::Union::PeerInfo(layout)) = &messages[0].union else {
            panic!("no layout");
        };
        assert_eq!(layout.displays.len(), 2);
        assert_eq!(layout.platform_additions, Connection::additions_for(&relay.additions, Some(0)));
        assert!(layout.username.is_empty());
        assert_eq!(Connection::display_the_capture_switched_to(&messages[1]), Some(1));
        let Some(message::Union::Misc(m)) = &messages[1].union else {
            panic!("no display switch");
        };
        assert_eq!((m.switch_display().x, m.switch_display().width, m.switch_display().height), (1280, 1920, 1080));
        assert_eq!(relay.layout_for_viewer(0, &two_displays(), 5).len(), 1);
    }

    #[test]
    fn the_view_is_replayed_on_the_new_screen() {
        let mut view = CaptureView::default();
        assert!(CaptureRelay::view_for_capture(&view, 0, Vec::new()).is_empty());
        view.remember(&OptionMessage { custom_fps: 20, ..Default::default() });
        view.remember(&OptionMessage { custom_image_quality: 70, ..Default::default() });
        view.remember(&OptionMessage::default());
        assert_eq!((view.options.custom_fps, view.options.custom_image_quality), (20, 70));
        view.display = 1;
        assert_eq!(view.display_on(&two_displays()), 1);
        assert_eq!(view.display_on(&two_displays()[..1]), 0);
        let replay = CaptureRelay::view_for_capture(&view, 1, Vec::new());
        assert_eq!(replay.len(), 2);
        assert!(replay.iter().all(Connection::shared_host_allows));
        assert_eq!(CaptureRelay::view_for_capture(&view, 0, Vec::new()).len(), 1);

        view.remember_shown(&CaptureDisplays { set: vec![0, 1, 7], ..Default::default() });
        view.remember_shown(&CaptureDisplays { add: vec![1, 2], sub: vec![7], ..Default::default() });
        assert_eq!(view.all_shown, vec![0, 1, 2]);
        assert_eq!(view.all_shown_on(&two_displays()), vec![0, 1]);
        let replay = CaptureRelay::view_for_capture(&view, 0, view.all_shown_on(&two_displays()));
        assert_eq!(replay.len(), 2);
        assert!(replay.iter().all(Connection::shared_host_allows));
        let replay = CaptureRelay::view_for_capture(&view, 1, vec![0, 1]);
        assert_eq!(replay.len(), 3);
        let kind = |msg: &Message| match &msg.union {
            Some(message::Union::Misc(misc)) => misc.union.clone(),
            _ => None,
        };
        assert!(matches!(kind(&replay[1]), Some(misc::Union::SwitchDisplay(_))));
        assert!(matches!(kind(&replay[2]), Some(misc::Union::CaptureDisplays(shown)) if shown.set == vec![0, 1]));
        view.remember_shown(&CaptureDisplays { set: vec![-1], ..Default::default() });
        assert!(view.all_shown_on(&two_displays()).is_empty());
    }

    #[test]
    fn input_opens_only_on_a_frame_with_a_picture_in_it() {
        let frame_with = |data: &[u8]| {
            let mut frame = VideoFrame::new();
            frame.set_vp9s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame {
                    data: hbb_common::bytes::Bytes::copy_from_slice(data),
                    ..Default::default()
                }],
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_video_frame(frame);
            msg
        };
        let mut empty = Message::new();
        empty.set_video_frame(VideoFrame::new());
        assert!(!CaptureRelay::carries_a_picture(&empty));
        assert!(!CaptureRelay::carries_a_picture(&frame_with(&[])));
        assert!(CaptureRelay::carries_a_picture(&frame_with(&[1, 2, 3])));
        assert!(!CaptureRelay::carries_a_picture(&Message::new()));
        let nudge = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&CaptureRelay::refresh_request()).unwrap();
        assert!(Connection::shared_host_allows(&nudge));
        assert!(!CaptureLink::is_input(&nudge));
    }

    #[test]
    fn only_desktop_viewers_get_the_waiting_notice() {
        for platform in ["Windows", "Mac OS", "Linux"] {
            assert!(Connection::viewer_shows_host_notices(platform), "{platform}");
        }
        for platform in ["Android", "iOS", "", "Web"] {
            assert!(!Connection::viewer_shows_host_notices(platform), "{platform}");
        }
        let notice = CaptureRelay::waiting_notice();
        assert!(notice.message_box().msgtype.contains("custom"));
        assert!(notice.message_box().msgtype.contains("hasclose"));
        assert!(CaptureRelay::end_of_notice().message_box().msgtype.is_empty());
        assert!(Connection::capture_may_send(notice, "", &CaptureServices::default(), 501).is_none());
    }

    #[test]
    fn the_capture_process_cannot_point_the_cursor_map_out_of_range() {
        let switch_to = |display: i32| {
            misc(|m| m.set_switch_display(SwitchDisplay { display, ..Default::default() }))
        };
        assert_eq!(Connection::display_the_capture_switched_to(&switch_to(2)), Some(2));
        assert_eq!(Connection::display_the_capture_switched_to(&switch_to(-1)), None);
        assert_eq!(Connection::display_the_capture_switched_to(&switch_to(MAX_CAPTURE_DISPLAYS as i32)), None);
        assert_eq!(Connection::display_the_capture_switched_to(&misc(|m| m.set_refresh_video(true))), None);
    }

    #[test]
    fn input_typed_in_a_gap_is_dropped() {
        let (tx, mut rx) = mpsc::channel::<CaptureInput>(4);
        tx.try_send((501, Default::default())).unwrap();
        tx.try_send((501, Default::default())).unwrap();
        assert!(CaptureRelay::drop_gap_input(&mut rx));
        assert!(rx.try_recv().is_err());
        drop(tx);
        assert!(!CaptureRelay::drop_gap_input(&mut rx));
    }

    #[test]
    fn a_capture_process_may_send_nothing_else() {
        let mut login = Message::new();
        login.set_login_response(LoginResponse::new());
        let mut hash = Message::new();
        hash.set_hash(Hash::new());
        let mut file = Message::new();
        file.set_file_response(FileResponse::new());
        let mut box_msg = Message::new();
        box_msg.set_message_box(MessageBox::new());
        for msg in [
            login,
            hash,
            file,
            box_msg,
            misc(|m| m.set_close_reason("x".to_owned())),
            misc(|m| m.set_chat_message(ChatMessage::new())),
            misc(|m| m.set_permission_info(PermissionInfo::new())),
            Message::new(),
        ] {
            let services = CaptureServices::default();
            services.set(true, true, true);
            assert!(Connection::capture_may_send(msg, "", &services, 501).is_none());
        }
    }

    fn user_clipboard_and_sound() -> Vec<Message> {
        let mut clipboard = Message::new();
        clipboard.set_clipboard(Clipboard::new());
        let mut clipboards = Message::new();
        clipboards.set_multi_clipboards(MultiClipboards::new());
        let mut sound = Message::new();
        sound.set_audio_frame(AudioFrame::new());
        vec![clipboard, clipboards, sound, misc(|m| m.set_audio_format(AudioFormat::new()))]
    }

    #[test]
    fn the_user_clipboard_and_sound_pass_only_while_allowed() {
        let services = CaptureServices::default();
        for msg in user_clipboard_and_sound() {
            assert!(Connection::capture_may_send(msg, "", &services, 501).is_none());
        }
        services.set(true, false, false);
        let passed: Vec<bool> = user_clipboard_and_sound()
            .into_iter()
            .map(|msg| Connection::capture_may_send(msg, "", &services, 501).is_some())
            .collect();
        assert_eq!(passed, vec![true, true, false, false]);
        services.set(false, true, false);
        let passed: Vec<bool> = user_clipboard_and_sound()
            .into_iter()
            .map(|msg| Connection::capture_may_send(msg, "", &services, 501).is_some())
            .collect();
        assert_eq!(passed, vec![false, false, true, true]);
    }

    #[test]
    fn a_large_clipboard_may_go_to_the_capture_process() {
        let mut clipboard = Message::new();
        clipboard.set_clipboard(Clipboard::new());
        let mut mouse = Message::new();
        mouse.set_mouse_event(MouseEvent::new());
        assert_eq!(CaptureLink::size_limit_of(&clipboard), MAX_CAPTURE_CLIPBOARD_BYTES);
        assert_eq!(CaptureLink::size_limit_of(&mouse), MAX_CAPTURE_INPUT_BYTES);
    }

    #[test]
    fn a_new_capture_process_learns_what_is_allowed() {
        let services = CaptureServices::default();
        services.set(true, false, false);
        let told: Vec<(Permission, bool)> = services
            .for_capture(501)
            .iter()
            .map(|msg| {
                let Some(message::Union::Misc(m)) = &msg.union else {
                    panic!("not a permission switch");
                };
                (m.permission_info().permission.enum_value().unwrap(), m.permission_info().enabled)
            })
            .collect();
        assert_eq!(
            told,
            vec![(Permission::Clipboard, true), (Permission::Audio, false), (Permission::File, false)]
        );
        let mut relay = relay_for_tests();
        relay.services = services.clone();
        assert_eq!(relay.services.for_capture(501).len(), 3);
    }

    fn file_clip() -> Message {
        let mut msg = Message::new();
        msg.set_cliprdr(Cliprdr::new());
        msg
    }

    #[test]
    fn copied_files_pass_only_while_allowed_and_never_for_the_login_window() {
        assert!(Connection::shared_host_allows(&file_clip()));
        let services = CaptureServices::default();
        assert!(Connection::capture_may_send(file_clip(), "", &services, 501).is_none());
        services.set(false, false, true);
        assert!(Connection::capture_may_send(file_clip(), "", &services, 501).is_some());
        assert!(Connection::capture_may_send(file_clip(), "", &services, 0).is_none());
        assert!(Connection::capture_may_send(file_clip(), "", &services, 89).is_none());
        let told_root: Vec<bool> = services
            .for_capture(0)
            .iter()
            .map(|msg| {
                let Some(message::Union::Misc(m)) = &msg.union else {
                    panic!("not a permission switch");
                };
                m.permission_info().enabled
            })
            .collect();
        assert_eq!(told_root, vec![false, false, false]);
        assert_eq!(CaptureLink::size_limit_of(&file_clip()), MAX_CAPTURE_CLIPBOARD_BYTES);
    }

    fn file_clip_of(fill: impl FnOnce(&mut Cliprdr)) -> Message {
        let mut clip = Cliprdr::new();
        fill(&mut clip);
        let mut msg = Message::new();
        msg.set_cliprdr(clip);
        msg
    }

    #[test]
    fn nothing_of_a_file_copy_passes_once_files_are_off() {
        let starts = file_clip_of(|c| c.set_format_list(CliprdrServerFormatList::new()));
        let reads = file_clip_of(|c| c.set_file_contents_request(CliprdrFileContentsRequest::new()));
        let services = CaptureServices::default();
        services.set(false, false, true);
        assert!(services.allow(&starts, 501) && services.allow(&reads, 501));
        services.set(false, false, false);
        assert!(!services.allow(&starts, 501) && !services.allow(&reads, 501));
    }

    #[test]
    fn an_accept_right_after_a_viewer_click_is_not_taken() {
        assert!(Connection::soon_after_a_viewer_click(10_000, 9_900));
        assert!(Connection::soon_after_a_viewer_click(10_000, 10_000));
        assert!(Connection::soon_after_a_viewer_click(10_000, 9_501));
        assert!(!Connection::soon_after_a_viewer_click(10_000, 9_500));
        assert!(!Connection::soon_after_a_viewer_click(10_000, 0));
    }

    #[test]
    fn a_click_lets_in_only_a_session_that_waits_for_one() {
        assert!(!Connection::click_may_let_in(true, true, ApproveMode::Click, true, true));
        assert!(!Connection::click_may_let_in(false, false, ApproveMode::Password, true, false));
        assert!(Connection::click_may_let_in(false, true, ApproveMode::Password, true, false));
        assert!(Connection::click_may_let_in(false, false, ApproveMode::Both, true, false));
        assert!(Connection::click_may_let_in(false, false, ApproveMode::Click, true, false));
        assert!(Connection::click_may_let_in(false, false, ApproveMode::Password, false, false));
        assert!(Connection::click_may_let_in(false, false, ApproveMode::Password, true, true));
    }

    #[test]
    fn someone_must_be_able_to_let_a_viewer_in() {
        for mode in [ApproveMode::Password, ApproveMode::Click, ApproveMode::Both] {
            assert!(Connection::nobody_can_let_in(true, mode, true, false));
            assert!(!Connection::nobody_can_let_in(true, mode, false, true));
        }
        assert!(!Connection::nobody_can_let_in(false, ApproveMode::Both, true, false));
        assert!(!Connection::nobody_can_let_in(false, ApproveMode::Both, false, true));
        assert!(Connection::nobody_can_let_in(false, ApproveMode::Both, false, false));
        assert!(Connection::nobody_can_let_in(false, ApproveMode::Password, false, true));
        assert!(!Connection::nobody_can_let_in(false, ApproveMode::Password, true, false));
    }

    #[test]
    fn the_codec_list_comes_from_the_capture_process() {
        let pi = PeerInfo {
            encoding: Some(SupportedEncoding {
                h264: true,
                h265: true,
                vp8: true,
                av1: true,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let taken = Connection::capture_encoding_of(&pi).unwrap();
        assert!(taken.h264 && taken.h265 && taken.vp8);
        assert!(!taken.av1);
        assert!(Connection::capture_encoding_of(&PeerInfo::new()).is_none());
    }

    #[test]
    fn only_the_display_list_is_taken_from_a_capture_process() {
        let mut pi = PeerInfo {
            username: "user@example".to_owned(),
            hostname: "DESKTOP-EXAMPLE".to_owned(),
            platform_additions: r#"{"is_installed":true}"#.to_owned(),
            ..Default::default()
        };
        for i in 0..(MAX_CAPTURE_DISPLAYS as i32 + 4) {
            pi.displays.push(DisplayInfo {
                x: i * 100,
                width: 100,
                height: 100,
                name: "n".repeat(MAX_CAPTURE_DISPLAY_NAME * 2),
                scale: 2.0,
                ..Default::default()
            });
        }
        pi.displays.insert(0, DisplayInfo::default());
        let mut msg = Message::new();
        msg.set_peer_info(pi);
        let sent = Connection::capture_may_send(msg, r#"{"bound_session":true}"#, &CaptureServices::default(), 501).unwrap();
        let Some(message::Union::PeerInfo(sent)) = sent.union else {
            panic!("the display list was not passed on");
        };
        assert!(sent.username.is_empty() && sent.hostname.is_empty());
        assert_eq!(sent.platform_additions, r#"{"bound_session":true,"bound_session_tools":["privacy-mode","annotate"]}"#);
        assert_eq!(sent.displays.len(), MAX_CAPTURE_DISPLAYS - 1);
        assert!(sent.displays.iter().all(|d| d.name.len() == MAX_CAPTURE_DISPLAY_NAME && d.scale == 2.0));
    }

    #[test]
    fn one_session_holds_the_seat_and_input_goes_only_to_the_console_user() {
        let seat = CaptureSeat::take().expect("the seat is free");
        assert!(CaptureSeat::take().is_none());
        let mut key = Message::new();
        key.set_key_event(KeyEvent::new());

        let (tx, mut rx) = mpsc::channel::<CaptureInput>(4);
        let link = CaptureLink::new(u32::MAX, tx, seat);
        assert!(link.console_user_it_shows().is_none());
        link.forward(key.clone());
        assert!(rx.try_recv().is_err());

        link.bound.store(NOBODY, Ordering::SeqCst);
        link.forward(key.clone());
        assert!(rx.try_recv().is_err());

        if let Some(console) = crate::shared_mac::console_uid() {
            link.bound.store(console as i64, Ordering::SeqCst);
            assert_eq!(link.console_user_it_shows(), Some(console));
            link.input_open.store(false, Ordering::SeqCst);
            link.forward(key.clone());
            assert!(rx.try_recv().is_err());
            link.forward(misc(|m| m.set_refresh_video(true)));
            assert_eq!(rx.try_recv().map(|(meant_for, _)| meant_for), Ok(console));
            link.input_open.store(true, Ordering::SeqCst);
            link.forward(key.clone());
            assert_eq!(rx.try_recv().map(|(meant_for, _)| meant_for), Ok(console));
            drop(rx);
            assert!(link.has_ended());
            assert!(link.console_user_it_shows().is_none());
        }

        drop(link);
        assert!(CaptureSeat::take().is_some());
    }

    #[test]
    fn the_relay_waits_while_the_viewer_link_is_behind() {
        let flow = CaptureFlow::default();
        for _ in 0..MAX_CAPTURE_IN_FLIGHT {
            assert!(flow.has_room());
            flow.note_queued();
        }
        assert!(!flow.has_room());
        flow.note_sent();
        assert!(flow.has_room());
        for _ in 0..(MAX_CAPTURE_IN_FLIGHT * 2) {
            flow.note_sent();
        }
        assert!(flow.has_room());
        flow.note_queued();
        assert_eq!(flow.in_flight.load(Ordering::SeqCst), 1);
    }
}
