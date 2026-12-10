use crate::ipc::{self, Data, DataSessionAgent};
use hbb_common::{
    bail,
    log,
    message_proto::{KeyEvent, MouseEvent},
    protobuf::Message,
    tokio, ResultType,
};
use scrap::{Capturer, Frame, TraitCapturer, TraitPixelBuffer};
use std::time::{Duration, Instant};

const WAIT_FOR_CLIENT: Duration = Duration::from_secs(30);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
const AGENT_START_TIMEOUT: Duration = Duration::from_secs(15);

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
                        crate::input_service::handle_mouse_(&evt, 0, String::new(), 0, true, false);
                    }
                }
                DataSessionAgent::Key(v) => {
                    if let Ok(evt) = KeyEvent::parse_from_bytes(&v) {
                        crate::input_service::handle_key_(&evt);
                    }
                }
                DataSessionAgent::Bind {
                    conn_id,
                    display,
                    technician_id,
                    technician_name,
                    record,
                } => {
                    if record
                        && !crate::ui_interface::video_save_directory_locked()
                        && !crate::platform::recording_dir_ready(
                            &crate::ui_interface::video_save_directory(true),
                        )
                    {
                        log::error!("Session agent {}: cannot record privately, refusing", sid);
                        break;
                    }
                    super::connection::set_agent_session(technician_id, technician_name, record);
                    stream_session(&mut conn, conn_id, display).await;
                    wait_for_recordings_to_close().await;
                    break;
                }
                _ => {}
            },
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    log::info!("Session agent {}: client gone, exit", sid);
}

async fn stream_session(conn: &mut ipc::Connection, conn_id: i32, display: usize) {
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
    let noperms = vec![
        super::audio_service::NAME,
        crate::clipboard::CLIPBOARD_NAME,
        super::input_service::NAME_WINDOW_FOCUS,
        super::display_service::NAME,
    ];
    {
        let mut s = server.write().unwrap();
        s.try_add_monitor_video_service(display);
        s.add_connection(inner.clone(), &noperms, display);
    }
    let layout = super::display_service::current_displays_msg().map(mark_bound_session);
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
    log::info!("Session agent: streaming display {} to conn {}", display, conn_id);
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
            res = conn.next_raw() => {
                match res {
                    Ok(raw) => {
                        if let Ok(msg) = hbb_common::message_proto::Message::parse_from_bytes(&raw) {
                            if let Some((name, enabled)) = permission_switch(&msg) {
                                server.write().unwrap().subscribe(name, inner.clone(), enabled);
                            } else if handle_view_request(&server, &msg, conn_id, &screenshot_tx) {
                            } else if let Some(replies) = handle_display_request(&server, &inner, &msg) {
                                for reply in replies {
                                    if let Ok(bytes) = reply.write_to_bytes() {
                                        conn.send_raw(bytes.into()).await.ok();
                                    }
                                }
                            } else {
                                handle_bound_input(msg, conn_id);
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    server.write().unwrap().remove_connection(&inner);
    Encoder::update(EncodingUpdate::Remove(conn_id));
    video_service::VIDEO_QOS
        .lock()
        .unwrap()
        .on_connection_close(conn_id);
    log::info!("Session agent: stream to conn {} ended", conn_id);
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
        _ => None,
    }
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
            crate::input_service::handle_mouse_(&evt, conn_id, String::new(), 0, true, false);
        }
        Some(message::Union::PointerDeviceEvent(evt)) => {
            crate::input_service::handle_pointer_(&evt, conn_id);
        }
        Some(message::Union::KeyEvent(mut evt)) => {
            let press = evt.press && !is_session_action_key(&evt);
            evt.press = false;
            if press {
                evt.down = true;
            }
            crate::input_service::handle_key_(&evt);
            if press {
                evt.down = false;
                crate::input_service::handle_key_(&evt);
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
                if crate::platform::windows::desktop_changed() {
                    crate::platform::try_change_desktop();
                }
            }
        }
    }
}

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
    count_stream(&mut conn, video_secs).await
}

async fn count_stream(conn: &mut ipc::ConnectionTmpl<parity_tokio_ipc::ConnectionClient>, secs: u64) -> i32 {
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
