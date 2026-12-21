use crate::ipc::{self, Data, DataSessionAgent};
use hbb_common::{
    bail,
    log,
    message_proto::{KeyEvent, MouseEvent},
    protobuf::Message,
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite},
    },
    ResultType,
};
use scrap::{Capturer, Frame, TraitCapturer, TraitPixelBuffer};
use std::time::{Duration, Instant};

const WAIT_FOR_CLIENT: Duration = Duration::from_secs(30);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const AGENT_START_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(target_os = "macos")]
const CAPTURE_PROCESS_WAIT: Duration = Duration::from_secs(60);
#[cfg(target_os = "macos")]
const HOST_RETRY: Duration = Duration::from_secs(2);
#[cfg(target_os = "macos")]
const INPUT_QUEUE: usize = 4096;
#[cfg(target_os = "macos")]
const INPUT_THREAD_STOP_WAIT: Duration = Duration::from_secs(3);
#[cfg(target_os = "macos")]
const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_os = "macos")]
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[cfg(windows)]
pub fn run_agent() {
    if !crate::platform::is_root() {
        log::error!("Session agent refused: not running as SYSTEM");
        return;
    }
    if !crate::platform::multi_session_enabled() {
        log::error!("Session agent refused: multi_session is off");
        return;
    }
    let Some(sid) = crate::platform::get_current_process_session_id() else {
        log::error!("Session agent refused: no session id");
        return;
    };
    serve(sid);
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
async fn serve(sid: u32) {
    let mut incoming = match ipc::new_session_agent_listener(sid).await {
        Ok(incoming) => incoming,
        Err(e) => {
            log::error!("Session agent {} could not listen: {}", sid, e);
            return;
        }
    };
    let stream = match tokio::time::timeout(WAIT_FOR_CLIENT, incoming.next()).await {
        Ok(Some(Ok(stream))) => stream,
        _ => {
            log::info!("Session agent {}: no client, exit", sid);
            return;
        }
    };
    drop(incoming);
    let mut conn = ipc::Connection::new(stream);
    serve_host(&mut conn, sid).await;
    log::info!("Session agent {}: client gone, exit", sid);
}

#[cfg(target_os = "macos")]
pub fn run_agent() {
    std::thread::spawn(|| {
        serve();
        std::process::exit(0);
    });
    crate::tray::run_main_loop_for_input();
}

#[cfg(target_os = "macos")]
#[tokio::main(flavor = "current_thread")]
async fn serve() {
    let uid = unsafe { hbb_common::libc::geteuid() } as u32;
    let stays = crate::shared_mac::mode_on();
    if stays {
        log::info!("Shared Mac mode: user {} offers its screen to the root service", uid);
        super::shared_tools::start_user_side(uid);
        if uid != 0 {
            super::shared_files::start_user_side(uid);
            super::shared_terminal::start_user_side(uid);
            super::shared_tunnel::start_user_side(uid);
            super::shared_window::start_user_side(uid);
        }
    }
    loop {
        let started = Instant::now();
        let mut conn = loop {
            match ipc::connect_capture_host(1000).await {
                Ok(conn) => break conn,
                Err(e) if !stays && started.elapsed() > WAIT_FOR_CLIENT => {
                    log::info!("Session agent of user {}: no host, exit: {}", uid, e);
                    return;
                }
                Err(_) if stays && !crate::shared_mac::still_on() => {
                    log::info!("Shared Mac mode was turned off, user {} stops offering its screen", uid);
                    std::process::exit(1);
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        };
        prepare_input();
        serve_host(&mut conn, uid).await;
        if !stays {
            log::info!("Session agent of user {}: host gone, exit", uid);
            return;
        }
        tokio::time::sleep(HOST_RETRY).await;
    }
}

#[cfg(target_os = "macos")]
fn prepare_input() {
    rdev::set_mouse_extra_info(enigo::ENIGO_INPUT_EXTRA_VALUE);
    rdev::set_keyboard_extra_info(enigo::ENIGO_INPUT_EXTRA_VALUE);
    crate::input_service::reset_input_ondisconn();
}

#[cfg(windows)]
fn inject_mouse(evt: &MouseEvent, conn_id: i32) {
    crate::input_service::handle_mouse_(evt, conn_id, String::new(), 0, true, false);
}

#[cfg(target_os = "macos")]
fn inject_mouse(evt: &MouseEvent, conn_id: i32) {
    crate::input_service::handle_mouse(evt, conn_id, String::new(), 0, true, false);
}

#[cfg(windows)]
fn inject_key(evt: &KeyEvent) {
    crate::input_service::handle_key_(evt);
}

#[cfg(target_os = "macos")]
fn inject_key(evt: &KeyEvent) {
    crate::input_service::handle_key(evt);
}

#[cfg(windows)]
fn inject_pointer(evt: &hbb_common::message_proto::PointerDeviceEvent, conn_id: i32) {
    crate::input_service::handle_pointer_(evt, conn_id);
}

#[cfg(target_os = "macos")]
fn inject_pointer(evt: &hbb_common::message_proto::PointerDeviceEvent, conn_id: i32) {
    crate::input_service::handle_pointer(evt, conn_id);
}

#[cfg(windows)]
fn accept_session(technician_id: String, technician_name: String, record: bool) -> bool {
    if record
        && !crate::ui_interface::video_save_directory_locked()
        && !crate::platform::recording_dir_ready(&crate::ui_interface::video_save_directory(true))
    {
        return false;
    }
    super::connection::set_agent_session(technician_id, technician_name, record);
    true
}

#[cfg(target_os = "macos")]
fn accept_session(_technician_id: String, _technician_name: String, record: bool) -> bool {
    super::connection::set_agent_stream_recordable(record);
    true
}

async fn serve_host<T>(conn: &mut ipc::ConnectionTmpl<T>, sid: u32)
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let displays = crate::display_service::try_get_displays()
        .map(|d| d.len())
        .unwrap_or(0);
    if conn
        .send(&Data::SessionAgent(DataSessionAgent::Hello { sid, displays }))
        .await
        .is_err()
    {
        return;
    }
    loop {
        match conn.next().await {
            Ok(Some(Data::SessionAgent(msg))) => match msg {
                DataSessionAgent::Snapshot(display) => {
                    let reply = match snapshot(display) {
                        Ok((width, height, png)) => {
                            DataSessionAgent::SnapshotPng { width, height, png }
                        }
                        Err(e) => DataSessionAgent::Failed(e.to_string()),
                    };
                    if conn.send(&Data::SessionAgent(reply)).await.is_err() {
                        break;
                    }
                }
                DataSessionAgent::Mouse(v) => {
                    if let Ok(evt) = MouseEvent::parse_from_bytes(&v) {
                        inject_mouse(&evt, 0);
                    }
                }
                DataSessionAgent::Key(v) => {
                    if let Ok(evt) = KeyEvent::parse_from_bytes(&v) {
                        inject_key(&evt);
                    }
                }
                DataSessionAgent::Bind {
                    conn_id,
                    display,
                    technician_id,
                    technician_name,
                    record,
                } => {
                    if !accept_session(technician_id, technician_name, record) {
                        log::error!("Session agent {}: cannot record privately, refusing", sid);
                        break;
                    }
                    stream_session(conn, conn_id, display).await;
                    wait_for_recordings_to_close().await;
                    break;
                }
                _ => {}
            },
            Ok(Some(_)) => {}
            _ => break,
        }
    }
}

async fn stream_session<T>(conn: &mut ipc::ConnectionTmpl<T>, conn_id: i32, display: usize)
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    use super::{video_service, ConnInner};
    use scrap::codec::{Encoder, EncodingUpdate};
    let server = super::new();
    Encoder::update(EncodingUpdate::NewOnlyVP9(conn_id));
    video_service::VIDEO_QOS
        .lock()
        .unwrap()
        .on_connection_open(conn_id);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (tx_video, mut rx_video) = tokio::sync::mpsc::unbounded_channel();
    let screenshot_tx = tx.clone();
    let inner = ConnInner::new(conn_id, Some(tx), Some(tx_video));
    #[allow(unused_mut)]
    let mut noperms = vec![
        super::audio_service::NAME,
        crate::clipboard::CLIPBOARD_NAME,
        super::input_service::NAME_WINDOW_FOCUS,
        super::display_service::NAME,
    ];
    #[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
    if crate::shared_mac::mode_on() {
        noperms.push(crate::clipboard::FILE_CLIPBOARD_NAME);
    }
    {
        let mut s = server.write().unwrap();
        s.try_add_monitor_video_service(display);
        s.add_connection(inner.clone(), &noperms, display);
    }
    let layout = super::display_service::current_displays_msg().map(mark_bound_session);
    #[cfg(target_os = "macos")]
    let layout = layout.map(with_own_encoding);
    let switch = video_service::make_display_changed_msg(
        display,
        None,
        video_service::VideoSource::Monitor,
    );
    for msg in [layout, switch].into_iter().flatten() {
        if let Ok(bytes) = msg.write_to_bytes() {
            conn.send_raw(bytes.into()).await.ok();
        }
    }
    #[cfg(target_os = "macos")]
    prepare_input();
    #[cfg(target_os = "macos")]
    let mut input = InputThread::start(conn_id);
    #[cfg(target_os = "macos")]
    let _cursor_tracker = super::input_service::try_start_record_cursor_pos();
    log::info!("Session agent: streaming display {} to conn {}", display, conn_id);
    let mut files_on = false;
    #[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
    let file_clips = ::clipboard::get_rx_cliprdr_server(conn_id);
    #[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
    let mut rx_clip = file_clips.lock().await;
    #[cfg(not(all(target_os = "macos", feature = "unix-file-copy-paste")))]
    let (_tx_clip, mut rx_clip) = tokio::sync::mpsc::unbounded_channel::<()>();
    loop {
        tokio::select! {
            Some((instant, msg)) = rx_video.recv() => {
                video_service::notify_video_frame_fetched(conn_id, Some(instant.into()));
                let Ok(bytes) = msg.write_to_bytes() else { continue };
                if conn.send_raw(bytes.into()).await.is_err() {
                    break;
                }
            }
            Some((_, msg)) = rx.recv() => {
                let Ok(bytes) = msg.write_to_bytes() else { continue };
                if conn.send_raw(bytes.into()).await.is_err() {
                    break;
                }
            }
            Some(clip) = rx_clip.recv() => {
                let Some(msg) = copied_files_for_viewer(clip, files_on) else { continue };
                let Ok(bytes) = msg.write_to_bytes() else { continue };
                if conn.send_raw(bytes.into()).await.is_err() {
                    break;
                }
            }
            res = conn.next_raw() => {
                match res {
                    Ok(raw) => {
                        if let Ok(msg) = hbb_common::message_proto::Message::parse_from_bytes(&raw) {
                            #[cfg(target_os = "macos")]
                            if draw_for_viewer(&msg, conn_id) {
                                continue;
                            }
                            #[cfg(target_os = "macos")]
                            if let Some(answer) = answer_privacy_request(&msg, conn_id).await {
                                if let Ok(bytes) = answer.write_to_bytes() {
                                    conn.send_raw(bytes.into()).await.ok();
                                }
                                continue;
                            }
                            if let Some((name, enabled)) = permission_switch(&msg) {
                                server.write().unwrap().subscribe(name, inner.clone(), enabled);
                                if is_file_clipboard(name) {
                                    files_on = enabled;
                                    if !enabled {
                                        forget_copied_files(conn_id);
                                    }
                                }
                            } else if let Some(replies) = serve_copied_files(&msg, conn_id, files_on) {
                                for reply in replies {
                                    if let Ok(bytes) = reply.write_to_bytes() {
                                        conn.send_raw(bytes.into()).await.ok();
                                    }
                                }
                            } else if handle_view_request(&server, &msg, conn_id, &screenshot_tx) {
                            } else if let Some(replies) = handle_display_request(&server, &inner, &msg) {
                                for reply in replies {
                                    if let Ok(bytes) = reply.write_to_bytes() {
                                        conn.send_raw(bytes.into()).await.ok();
                                    }
                                }
                            } else {
                                #[cfg(target_os = "macos")]
                                input.queue(msg);
                                #[cfg(not(target_os = "macos"))]
                                handle_bound_input(msg, conn_id);
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        input.stop().await;
        super::input_service::try_stop_record_cursor_pos();
        end_privacy_of(conn_id);
        crate::whiteboard::unregister_whiteboard(crate::whiteboard::get_key_draw(conn_id));
    }
    forget_copied_files(conn_id);
    #[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
    {
        drop(rx_clip);
        ::clipboard::remove_channel_by_conn_id(conn_id);
    }
    server.write().unwrap().remove_connection(&inner);
    Encoder::update(EncodingUpdate::Remove(conn_id));
    video_service::VIDEO_QOS
        .lock()
        .unwrap()
        .on_connection_close(conn_id);
    log::info!("Session agent: stream to conn {} ended", conn_id);
}

#[cfg(target_os = "macos")]
struct InputThread {
    tx: std::sync::mpsc::SyncSender<hbb_common::message_proto::Message>,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    drop_logged: bool,
    done: std::thread::JoinHandle<()>,
}

#[cfg(target_os = "macos")]
impl InputThread {
    fn start(conn_id: i32) -> Self {
        use std::sync::atomic::Ordering::SeqCst;
        let (tx, rx) = std::sync::mpsc::sync_channel::<hbb_common::message_proto::Message>(INPUT_QUEUE);
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_seen = stopped.clone();
        let done = std::thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
                if stop_seen.load(SeqCst) {
                    break;
                }
                handle_bound_input(msg, conn_id);
            }
            super::prelogin_input_mac::release_modifiers();
            crate::input_service::reset_input_ondisconn();
        });
        Self { tx, stopped, drop_logged: false, done }
    }

    fn queue(&mut self, msg: hbb_common::message_proto::Message) {
        if self.tx.try_send(msg).is_err() && !self.drop_logged {
            self.drop_logged = true;
            log::warn!("Session agent: input was dropped, the input queue is full");
        }
    }

    async fn stop(self) {
        self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(self.tx);
        let done = self.done;
        let joined = tokio::task::spawn_blocking(move || done.join());
        if tokio::time::timeout(INPUT_THREAD_STOP_WAIT, joined).await.is_err() {
            log::warn!("Session agent: the input thread did not stop in time");
        }
    }
}

#[cfg(target_os = "macos")]
async fn answer_privacy_request(
    msg: &hbb_common::message_proto::Message,
    conn_id: i32,
) -> Option<hbb_common::message_proto::Message> {
    use hbb_common::message_proto::{back_notification::PrivacyModeState, message, misc};
    let Some(message::Union::Misc(m)) = &msg.union else {
        return None;
    };
    let Some(misc::Union::TogglePrivacyMode(t)) = &m.union else {
        return None;
    };
    if !t.on {
        return Some(super::Connection::turn_off_privacy_to_msg(conn_id));
    }
    if !crate::shared_mac::is_person(unsafe { hbb_common::libc::geteuid() } as u32) {
        return Some(crate::common::make_privacy_mode_msg(PrivacyModeState::PrvNotSupported, t.impl_key.clone()));
    }
    let answer = match crate::privacy_mode::turn_on_privacy(&t.impl_key, conn_id).await {
        Some(Ok(true)) => {
            log::info!("Session agent: privacy mode is on for conn {}", conn_id);
            crate::common::make_privacy_mode_msg(PrivacyModeState::PrvOnSucceeded, t.impl_key.clone())
        }
        Some(Ok(false)) => crate::common::make_privacy_mode_msg(PrivacyModeState::PrvOnFailedPlugin, t.impl_key.clone()),
        Some(Err(e)) => {
            log::error!("Session agent: privacy mode did not turn on for conn {}: {}", conn_id, e);
            crate::common::make_privacy_mode_msg_with_details(PrivacyModeState::PrvOnFailed, e.to_string(), t.impl_key.clone())
        }
        None => crate::common::make_privacy_mode_msg(PrivacyModeState::PrvNotSupported, t.impl_key.clone()),
    };
    Some(answer)
}

#[cfg(target_os = "macos")]
fn draw_for_viewer(msg: &hbb_common::message_proto::Message, conn_id: i32) -> bool {
    use crate::whiteboard::{self, CustomEvent};
    use hbb_common::message_proto::{annotation, message, misc};
    let Some(message::Union::Misc(m)) = &msg.union else {
        return false;
    };
    let Some(misc::Union::Annotation(a)) = &m.union else {
        return false;
    };
    if !crate::shared_mac::is_person(unsafe { hbb_common::libc::geteuid() } as u32) {
        return true;
    }
    let key = whiteboard::get_key_draw(conn_id);
    match &a.union {
        Some(annotation::Union::Active(true)) => whiteboard::register_whiteboard(key),
        Some(annotation::Union::Active(false)) => whiteboard::unregister_whiteboard(key),
        Some(annotation::Union::Shape(s)) => whiteboard::update_whiteboard(key, CustomEvent::Shape(whiteboard::shape_of(s))),
        Some(annotation::Union::Undo(_)) => whiteboard::update_whiteboard(key, CustomEvent::Undo),
        Some(annotation::Union::Clear(_)) => whiteboard::update_whiteboard(key, CustomEvent::Clear),
        _ => {}
    }
    true
}

#[cfg(target_os = "macos")]
fn end_privacy_of(conn_id: i32) {
    if crate::privacy_mode::get_privacy_mode_conn_id() != Some(conn_id) {
        return;
    }
    match crate::privacy_mode::turn_off_privacy(conn_id, None) {
        Some(Err(e)) => {
            log::error!("Session agent: privacy mode of conn {} did not turn off cleanly: {}", conn_id, e);
            crate::privacy_mode::clear();
        }
        _ => log::info!("Session agent: privacy mode of conn {} is off", conn_id),
    }
}

fn permission_switch(msg: &hbb_common::message_proto::Message) -> Option<(&'static str, bool)> {
    use hbb_common::message_proto::{message, misc, permission_info::Permission};
    let Some(message::Union::Misc(m)) = &msg.union else {
        return None;
    };
    let Some(misc::Union::PermissionInfo(p)) = &m.union else {
        return None;
    };
    match p.permission.enum_value() {
        Ok(Permission::Clipboard) => Some((crate::clipboard::CLIPBOARD_NAME, p.enabled)),
        Ok(Permission::Audio) => Some((super::audio_service::NAME, p.enabled)),
        #[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
        Ok(Permission::File) => Some((crate::clipboard::FILE_CLIPBOARD_NAME, p.enabled)),
        _ => None,
    }
}

#[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
fn is_file_clipboard(name: &str) -> bool {
    name == crate::clipboard::FILE_CLIPBOARD_NAME
}

#[cfg(not(all(target_os = "macos", feature = "unix-file-copy-paste")))]
fn is_file_clipboard(_name: &str) -> bool {
    false
}

#[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
fn forget_copied_files(conn_id: i32) {
    ::clipboard::platform::unix::serv_files::clear_files();
    crate::clipboard::try_empty_clipboard_files(crate::clipboard::ClipboardSide::Host, conn_id);
}

#[cfg(not(all(target_os = "macos", feature = "unix-file-copy-paste")))]
fn forget_copied_files(_conn_id: i32) {}

#[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
fn copied_files_for_viewer(
    clip: ::clipboard::ClipboardFile,
    files_on: bool,
) -> Option<hbb_common::message_proto::Message> {
    files_on.then(|| crate::clipboard_file::clip_2_msg(clip))
}

#[cfg(not(all(target_os = "macos", feature = "unix-file-copy-paste")))]
fn copied_files_for_viewer(_clip: (), _files_on: bool) -> Option<hbb_common::message_proto::Message> {
    None
}

#[cfg(all(target_os = "macos", feature = "unix-file-copy-paste"))]
fn serve_copied_files(
    msg: &hbb_common::message_proto::Message,
    conn_id: i32,
    files_on: bool,
) -> Option<Vec<hbb_common::message_proto::Message>> {
    use hbb_common::message_proto::{cliprdr, message};
    let Some(message::Union::Cliprdr(clip)) = &msg.union else {
        return None;
    };
    let Some(clip) = crate::clipboard_file::msg_2_clip(clip.clone()).filter(|_| files_on) else {
        return Some(vec![]);
    };
    if ::clipboard::platform::unix::macos::should_handle_msg(&clip) {
        match ::clipboard::ContextSend::make_sure_enabled() {
            Ok(()) => {
                let _ = ::clipboard::ContextSend::proc(|context| -> ResultType<()> {
                    context.server_clip_file(conn_id, clip).map_err(|e| e.into())
                });
            }
            Err(e) => log::error!("Session agent: the pasteboard for copied files did not start: {}", e),
        }
        return Some(vec![]);
    }
    let replies = crate::clipboard_file::unix_file_clip::serve_clip_messages(
        crate::clipboard::ClipboardSide::Host,
        clip,
        conn_id,
    );
    Some(
        replies
            .into_iter()
            .filter(|reply| {
                !matches!(
                    &reply.union,
                    Some(message::Union::Cliprdr(c)) if matches!(c.union, Some(cliprdr::Union::Files(_)))
                )
            })
            .collect(),
    )
}

#[cfg(not(all(target_os = "macos", feature = "unix-file-copy-paste")))]
fn serve_copied_files(
    msg: &hbb_common::message_proto::Message,
    _conn_id: i32,
    _files_on: bool,
) -> Option<Vec<hbb_common::message_proto::Message>> {
    use hbb_common::message_proto::message;
    matches!(msg.union, Some(message::Union::Cliprdr(_))).then(Vec::new)
}

async fn wait_for_recordings_to_close() {
    let started = Instant::now();
    while scrap::record::open_recorders() > 0 {
        if started.elapsed() > Duration::from_secs(10) {
            log::warn!("Session agent: a recording did not close in time");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn mark_bound_session(mut msg: hbb_common::message_proto::Message) -> hbb_common::message_proto::Message {
    if let Some(hbb_common::message_proto::message::Union::PeerInfo(pi)) = msg.union.as_mut() {
        let mut additions = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
            &pi.platform_additions,
        )
        .unwrap_or_default();
        additions.insert("bound_session".to_owned(), serde_json::Value::Bool(true));
        pi.platform_additions = serde_json::Value::Object(additions).to_string();
    }
    msg
}

#[cfg(target_os = "macos")]
fn with_own_encoding(mut msg: hbb_common::message_proto::Message) -> hbb_common::message_proto::Message {
    if let Some(hbb_common::message_proto::message::Union::PeerInfo(pi)) = msg.union.as_mut() {
        pi.encoding = Some(scrap::codec::Encoder::supported_encoding()).into();
    }
    msg
}

fn handle_view_request(
    server: &super::ServerPtr,
    msg: &hbb_common::message_proto::Message,
    conn_id: i32,
    screenshot_tx: &super::Sender,
) -> bool {
    use super::{display_service, video_service, video_service::VideoSource};
    use hbb_common::message_proto::{message, misc, ImageQuality};
    use hbb_common::protobuf::Enum as _;
    match &msg.union {
        Some(message::Union::Misc(m)) => match &m.union {
            Some(misc::Union::Option(o)) => {
                let image_quality = match o.image_quality.enum_value() {
                    Ok(ImageQuality::NotSet) => o.custom_image_quality,
                    Ok(q) => q.value(),
                    Err(_) => 0,
                };
                if image_quality > 0 {
                    video_service::VIDEO_QOS
                        .lock()
                        .unwrap()
                        .user_image_quality(conn_id, image_quality);
                }
                if o.custom_fps > 0 {
                    video_service::VIDEO_QOS
                        .lock()
                        .unwrap()
                        .user_custom_fps(conn_id, o.custom_fps as _);
                }
                if let Some(decoding) = o.supported_decoding.clone().into_option() {
                    scrap::codec::Encoder::update(scrap::codec::EncodingUpdate::Update(
                        conn_id, decoding,
                    ));
                }
                true
            }
            Some(misc::Union::ClientRecordStatus(record)) => {
                video_service::VIDEO_QOS.lock().unwrap().user_record(conn_id, *record);
                true
            }
            _ => false,
        },
        Some(message::Union::ScreenshotRequest(r)) => {
            let count = display_service::get_sync_displays().len();
            let display = r.display as usize;
            if !display_service::existing_displays(&[display], count).is_empty() {
                video_service::set_take_screenshot(display, r.sid.clone(), screenshot_tx.clone());
                video_service::refresh();
                server.read().unwrap().set_video_service_opt(
                    Some((VideoSource::Monitor, display)),
                    video_service::OPTION_REFRESH,
                    super::service::SERVICE_OPTION_VALUE_TRUE,
                );
            }
            true
        }
        _ => false,
    }
}

fn handle_display_request(
    server: &super::ServerPtr,
    inner: &super::ConnInner,
    msg: &hbb_common::message_proto::Message,
) -> Option<Vec<hbb_common::message_proto::Message>> {
    use super::{display_service, video_service, video_service::VideoSource};
    use hbb_common::message_proto::{message, misc};
    let Some(message::Union::Misc(m)) = &msg.union else {
        return None;
    };
    let count = display_service::get_sync_displays().len();
    let existing = |requested: &[usize]| display_service::existing_displays(requested, count);
    let capture = |displays: &[usize], include: bool, exclude: bool| {
        let mut lock = server.write().unwrap();
        if include {
            for display in displays {
                lock.try_add_monitor_video_service(*display);
            }
        }
        lock.capture_displays(inner.clone(), VideoSource::Monitor, displays, include, exclude);
    };
    match &m.union {
        Some(misc::Union::SwitchDisplay(s)) => {
            let Some(display) = existing(&[s.display as usize]).first().copied() else {
                return Some(vec![]);
            };
            capture(&[display], true, true);
            Some(
                video_service::make_display_changed_msg(display, None, VideoSource::Monitor)
                    .into_iter()
                    .collect(),
            )
        }
        Some(misc::Union::CaptureDisplays(c)) => {
            let to_usize = |v: &[i32]| v.iter().map(|d| *d as usize).collect::<Vec<_>>();
            let add = existing(&to_usize(&c.add));
            let set = existing(&to_usize(&c.set));
            if !add.is_empty() {
                capture(&add, true, false);
            } else if !set.is_empty() {
                capture(&set, true, true);
            }
            Some(vec![])
        }
        Some(misc::Union::RefreshVideo(true)) => {
            video_service::refresh();
            server.read().unwrap().set_video_service_opt(
                None,
                video_service::OPTION_REFRESH,
                super::service::SERVICE_OPTION_VALUE_TRUE,
            );
            Some(vec![])
        }
        Some(misc::Union::RefreshVideoDisplay(d)) => {
            if existing(&[*d as usize]).is_empty() {
                return Some(vec![]);
            }
            video_service::refresh();
            server.read().unwrap().set_video_service_opt(
                Some((VideoSource::Monitor, *d as usize)),
                video_service::OPTION_REFRESH,
                super::service::SERVICE_OPTION_VALUE_TRUE,
            );
            Some(vec![])
        }
        _ => None,
    }
}

fn handle_bound_input(msg: hbb_common::message_proto::Message, conn_id: i32) {
    use crate::clipboard::ClipboardSide;
    use hbb_common::message_proto::message;
    match msg.union {
        Some(message::Union::Clipboard(cb)) => {
            crate::clipboard::update_clipboard(vec![cb], ClipboardSide::Host);
        }
        Some(message::Union::MultiClipboards(mcb)) => {
            crate::clipboard::update_clipboard(mcb.clipboards, ClipboardSide::Host);
        }
        Some(message::Union::MouseEvent(evt)) => {
            inject_mouse(&evt, conn_id);
        }
        Some(message::Union::PointerDeviceEvent(evt)) => {
            inject_pointer(&evt, conn_id);
        }
        Some(message::Union::KeyEvent(mut evt)) => {
            let press = evt.press && !is_session_action_key(&evt);
            evt.press = false;
            if press {
                evt.down = true;
            }
            inject_key(&evt);
            if press {
                evt.down = false;
                inject_key(&evt);
            }
        }
        _ => {}
    }
}

fn is_session_action_key(evt: &hbb_common::message_proto::KeyEvent) -> bool {
    use hbb_common::message_proto::{key_event, ControlKey};
    use hbb_common::protobuf::Enum as _;
    matches!(
        &evt.union,
        Some(key_event::Union::ControlKey(ck))
            if ck.value() == ControlKey::CtrlAltDel.value() || ck.value() == ControlKey::LockScreen.value()
    )
}

fn snapshot(display: usize) -> ResultType<(usize, usize, Vec<u8>)> {
    #[cfg(windows)]
    crate::platform::try_change_desktop();
    let mut displays = crate::display_service::try_get_displays()?;
    if display >= displays.len() {
        bail!("No display {}", display);
    }
    let mut capturer = Capturer::new(displays.remove(display))?;
    let started = Instant::now();
    loop {
        match capturer.frame(Duration::from_millis(200)) {
            Ok(Frame::PixelBuffer(f)) => {
                let swap = match f.pixfmt() {
                    scrap::Pixfmt::BGRA => true,
                    scrap::Pixfmt::RGBA => false,
                    other => bail!("Unsupported pixel format {:?}", other),
                };
                let (width, height) = (f.width(), f.height());
                let stride = f.stride().first().copied().unwrap_or(width * 4);
                let data = f.data();
                let mut rgba = Vec::with_capacity(width * height * 4);
                for y in 0..height {
                    let row = &data[y * stride..y * stride + width * 4];
                    for px in row.chunks_exact(4) {
                        if swap {
                            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                        } else {
                            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                        }
                    }
                }
                let mut png = Vec::new();
                repng::encode(&mut png, width as u32, height as u32, &rgba)?;
                return Ok((width, height, png));
            }
            Ok(Frame::Texture(_)) => bail!("Texture frames are not supported"),
            Err(e) => {
                if started.elapsed() > SNAPSHOT_TIMEOUT {
                    bail!("No frame: {}", e);
                }
                #[cfg(windows)]
                if crate::platform::windows::desktop_changed() {
                    crate::platform::try_change_desktop();
                }
                #[cfg(target_os = "macos")]
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(windows)]
pub fn run_probe(args: &[String]) -> i32 {
    if !crate::platform::is_elevated(None).unwrap_or(false) {
        eprintln!("Run this from an elevated administrator prompt");
        return 5;
    }
    if !crate::platform::multi_session_enabled() {
        eprintln!("multi_session is off");
        return 6;
    }
    let (Some(sid), Some(out)) = (args.first().and_then(|s| s.parse::<u32>().ok()), args.get(1))
    else {
        eprintln!("Usage: --session-agent-probe <session id> <out.png> [video seconds]");
        return 2;
    };
    let video_secs = args.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    probe(sid, out.clone(), video_secs)
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
async fn probe(sid: u32, out: String, video_secs: u64) -> i32 {
    match ipc::connect(1000, crate::POSTFIX_SERVICE).await {
        Ok(mut service) => {
            if let Err(e) = service
                .send(&Data::SessionAgent(DataSessionAgent::Start(sid)))
                .await
            {
                eprintln!("Could not ask the service: {}", e);
                return 7;
            }
        }
        Err(e) => {
            eprintln!("Could not reach the service: {}", e);
            return 7;
        }
    }
    let started = Instant::now();
    let mut conn = loop {
        match ipc::connect_session_agent(1000, sid).await {
            Ok(conn) => break conn,
            Err(e) if started.elapsed() > AGENT_START_TIMEOUT => {
                eprintln!("Could not reach the session agent: {}", e);
                return 8;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    };
    match conn.next_timeout(5000).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::Hello { sid: agent_sid, displays }))) => {
            println!("agent in session {} with {} display(s)", agent_sid, displays);
            if agent_sid != sid {
                eprintln!("Agent reports session {} instead of {}", agent_sid, sid);
                return 9;
            }
        }
        other => {
            eprintln!("Unexpected first message: {:?}", other.map(|_| ()));
            return 9;
        }
    }
    if conn
        .send(&Data::SessionAgent(DataSessionAgent::Snapshot(0)))
        .await
        .is_err()
    {
        return 10;
    }
    let (width, height) = match conn.next_timeout(15000).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::SnapshotPng { width, height, png }))) => {
            if let Err(e) = std::fs::write(&out, &png) {
                eprintln!("Could not write {}: {}", out, e);
                return 11;
            }
            println!("snapshot {}x{} of session {} written to {}", width, height, sid, out);
            (width, height)
        }
        Ok(Some(Data::SessionAgent(DataSessionAgent::Failed(e)))) => {
            eprintln!("Snapshot failed: {}", e);
            return 12;
        }
        _ => {
            eprintln!("No snapshot");
            return 12;
        }
    };
    let mouse = MouseEvent {
        mask: crate::common::input::MOUSE_TYPE_MOVE,
        x: (width / 2) as i32,
        y: (height / 2) as i32,
        ..Default::default()
    };
    if let Ok(v) = mouse.write_to_bytes() {
        if conn
            .send(&Data::SessionAgent(DataSessionAgent::Mouse(v)))
            .await
            .is_ok()
        {
            println!("mouse moved to {},{} in session {}", width / 2, height / 2, sid);
        }
    }
    if video_secs == 0 {
        tokio::time::sleep(Duration::from_millis(300)).await;
        return 0;
    }
    count_stream(&mut conn, video_secs, "").await
}

#[cfg(target_os = "macos")]
pub fn run_probe(args: &[String]) -> i32 {
    if !crate::platform::is_root() {
        eprintln!("Run this with sudo");
        return 5;
    }
    let Some(out) = args.first() else {
        eprintln!("Usage: --session-agent-probe <out.png> [video seconds] [rounds] [key codes to press, as 0,11,8]");
        return 2;
    };
    let video_secs = args.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let rounds = args.get(2).and_then(|s| s.parse::<u32>().ok()).unwrap_or(1).max(1);
    let key_codes = args.get(3).cloned().unwrap_or_default();
    probe(out.clone(), video_secs, rounds, key_codes)
}

#[cfg(target_os = "macos")]
#[tokio::main(flavor = "current_thread")]
async fn probe(out: String, video_secs: u64, rounds: u32, key_codes: String) -> i32 {
    let mut incoming = match ipc::new_capture_host_listener() {
        Ok(incoming) => incoming,
        Err(e) => {
            eprintln!("Could not listen: {}", e);
            return 7;
        }
    };
    let code = probe_rounds(&mut incoming, &out, video_secs, rounds, &key_codes).await;
    ipc::remove_capture_host_socket();
    drop(incoming);
    code
}

#[cfg(target_os = "macos")]
async fn probe_rounds(
    incoming: &mut parity_tokio_ipc::Incoming,
    out: &str,
    video_secs: u64,
    rounds: u32,
    key_codes: &str,
) -> i32 {
    for round in 1..=rounds {
        let Some((mut conn, uid, displays)) = next_capture_process(incoming).await else {
            eprintln!("No capture process connected");
            return 8;
        };
        println!("round {}: capture process of user {} with {} display(s)", round, uid, displays);
        let file = if rounds == 1 {
            out.to_owned()
        } else {
            format!("{}.{}", out, round)
        };
        let code = probe_round(&mut conn, &file, video_secs, round, key_codes).await;
        if code != 0 {
            return code;
        }
    }
    0
}

#[cfg(target_os = "macos")]
async fn next_capture_process(
    incoming: &mut parity_tokio_ipc::Incoming,
) -> Option<(ipc::Connection, u32, usize)> {
    let deadline = Instant::now() + CAPTURE_PROCESS_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let stream = match tokio::time::timeout(left, incoming.next()).await {
            Ok(Some(Ok(stream))) => stream,
            Ok(Some(Err(_))) => continue,
            _ => return None,
        };
        let mut conn = ipc::Connection::new(stream);
        let Some(uid) = conn.peer_uid().filter(|_| conn.peer_is_own_app("capture")) else {
            eprintln!("Refused a caller that is not this app for root or the console user");
            continue;
        };
        let hello_wait = left.min(Duration::from_secs(5)).as_millis() as u64;
        match conn.next_timeout(hello_wait).await {
            Ok(Some(Data::SessionAgent(DataSessionAgent::Hello { sid, displays }))) if sid == uid => {
                return Some((conn, uid, displays));
            }
            _ => eprintln!("Dropped a caller of user {} that did not introduce itself", uid),
        }
    }
}

#[cfg(target_os = "macos")]
async fn probe_round(
    conn: &mut ipc::Connection,
    out: &str,
    video_secs: u64,
    round: u32,
    key_codes: &str,
) -> i32 {
    if conn
        .send(&Data::SessionAgent(DataSessionAgent::Snapshot(0)))
        .await
        .is_err()
    {
        return 10;
    }
    let (width, height) = match conn.next_timeout(15000).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::SnapshotPng { width, height, png }))) => {
            if let Err(e) = write_new_private_png(out, &png) {
                eprintln!("Could not write {}: {}", out, e);
                return 11;
            }
            println!("snapshot {}x{} written to {}", width, height, out);
            (width, height)
        }
        Ok(Some(Data::SessionAgent(DataSessionAgent::Failed(e)))) => {
            eprintln!("Snapshot failed: {}", e);
            return 12;
        }
        _ => {
            eprintln!("No snapshot");
            return 12;
        }
    };
    let divisor = (round + 1) as usize;
    let target = ((width / divisor) as i32, (height / divisor) as i32);
    let mouse = MouseEvent {
        mask: crate::common::input::MOUSE_TYPE_MOVE,
        x: target.0,
        y: target.1,
        ..Default::default()
    };
    let Ok(v) = mouse.write_to_bytes() else {
        return 10;
    };
    if conn
        .send(&Data::SessionAgent(DataSessionAgent::Mouse(v)))
        .await
        .is_err()
    {
        return 10;
    }
    println!("mouse sent to {},{}", target.0, target.1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    if video_secs == 0 {
        return 0;
    }
    count_stream(conn, video_secs, key_codes).await
}

#[cfg(target_os = "macos")]
fn write_new_private_png(path: &str, png: &[u8]) -> std::io::Result<()> {
    if png.len() > MAX_SNAPSHOT_BYTES || !png.starts_with(PNG_SIGNATURE) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the capture process did not send a PNG of a sane size",
        ));
    }
    hbb_common::fs::write_private_file(std::path::Path::new(path), png)
}

fn key_presses(codes: &str) -> Vec<Vec<u8>> {
    use hbb_common::message_proto::{KeyboardMode, Message as Msg};
    codes
        .split(',')
        .filter_map(|code| code.trim().parse::<u32>().ok())
        .flat_map(|code| [(code, true), (code, false)])
        .filter_map(|(code, down)| {
            let mut evt = KeyEvent::new();
            evt.set_chr(code);
            evt.down = down;
            evt.mode = KeyboardMode::Map.into();
            let mut msg = Msg::new();
            msg.set_key_event(evt);
            msg.write_to_bytes().ok()
        })
        .collect()
}

async fn count_stream<T>(conn: &mut ipc::ConnectionTmpl<T>, secs: u64, key_codes: &str) -> i32
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    use hbb_common::message_proto::{message, video_frame, Message as Msg};
    if conn
        .send(&Data::SessionAgent(DataSessionAgent::Bind {
            conn_id: 1,
            display: 0,
            technician_id: String::new(),
            technician_name: String::new(),
            record: false,
        }))
        .await
        .is_err()
    {
        return 13;
    }
    for key in key_presses(key_codes) {
        if conn.send_raw(key.into()).await.is_err() {
            return 13;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(secs);
    let (mut frames, mut cursors, mut positions, mut other, mut bytes) = (0, 0, 0, 0, 0usize);
    let mut codec = String::new();
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, conn.next_raw()).await {
            Ok(Ok(raw)) => {
                bytes += raw.len();
                match Msg::parse_from_bytes(&raw).map(|m| m.union) {
                    Ok(Some(message::Union::VideoFrame(vf))) => {
                        frames += 1;
                        if codec.is_empty() {
                            codec = match vf.union {
                                Some(video_frame::Union::Vp9s(_)) => "VP9".into(),
                                Some(video_frame::Union::Vp8s(_)) => "VP8".into(),
                                Some(video_frame::Union::H264s(_)) => "H264".into(),
                                Some(video_frame::Union::H265s(_)) => "H265".into(),
                                Some(video_frame::Union::Av1s(_)) => "AV1".into(),
                                _ => "other".into(),
                            };
                        }
                    }
                    Ok(Some(message::Union::CursorData(_))) => cursors += 1,
                    Ok(Some(message::Union::CursorPosition(_))) => positions += 1,
                    _ => other += 1,
                }
            }
            Ok(Err(e)) => {
                eprintln!("Stream ended: {}", e);
                break;
            }
            Err(_) => break,
        }
    }
    println!(
        "stream: {} video frames ({}), {} cursor shapes, {} cursor positions, {} other, {} bytes in {} s",
        frames, codec, cursors, positions, other, bytes, secs
    );
    if frames == 0 {
        return 14;
    }
    0
}
