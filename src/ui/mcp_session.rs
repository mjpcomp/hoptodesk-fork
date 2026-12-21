use std::sync::{
    atomic::{AtomicBool, AtomicI32, Ordering},
    Mutex,
};

use hbb_common::{message_proto::*, protobuf::MessageField};
use serde_json::{json, Value};

use super::remote::RemoteUiHandler;
use crate::{
    client::{send_mouse, Data, Interface},
    input::*,
    keyboard,
    ui_session_interface::Session,
};

const SCREENSHOT_SID: &str = "mcp:";

lazy_static::lazy_static! {
    static ref SESSION: Mutex<Option<Session<RemoteUiHandler>>> = Default::default();
    static ref DISPLAY_ORIGINS: Mutex<Vec<(i32, i32)>> = Default::default();
    static ref DISPLAY_SCALES: Mutex<Vec<f64>> = Default::default();
    static ref RESOLUTION: Mutex<RemoteResolution> = Default::default();
    static ref VIRTUAL_DISPLAY: Mutex<VirtualDisplay> = Default::default();
}
static CURRENT_DISPLAY: AtomicI32 = AtomicI32::new(0);
static VIRTUAL_DISPLAY_AWAITING_HOST: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Default)]
pub struct RemoteResolution {
    pub display: i32,
    pub current: (i32, i32),
    pub original: (i32, i32),
    pub supported: Vec<(i32, i32)>,
}

impl RemoteResolution {
    pub fn can_change(&self) -> bool {
        self.supported.len() > 1
    }

    pub fn to_json(&self) -> Value {
        let size = |(w, h): (i32, i32)| json!({ "width": w, "height": h });
        json!({
            "display": self.display,
            "current": size(self.current),
            "original": if self.original.0 > 0 { size(self.original) } else { Value::Null },
            "supported": self.supported.iter().map(|&r| size(r)).collect::<Vec<_>>(),
        })
    }
}

pub fn set_session(session: Session<RemoteUiHandler>) {
    *SESSION.lock().unwrap() = Some(session);
}

pub fn set_displays(displays: &[DisplayInfo]) {
    *DISPLAY_ORIGINS.lock().unwrap() = displays.iter().map(|d| (d.x, d.y)).collect();
    *DISPLAY_SCALES.lock().unwrap() = displays.iter().map(|d| d.scale).collect();
    let mut resolution = RESOLUTION.lock().unwrap();
    if let Some(d) = displays.get(resolution.display.max(0) as usize) {
        resolution.current = logical_size(resolution.display, (d.width, d.height));
        resolution.original = original_size(&d.original_resolution);
    }
}

pub fn set_resolution(
    display: i32,
    size: (i32, i32),
    original: &MessageField<Resolution>,
    supported: &[Resolution],
) {
    let mut list: Vec<(i32, i32)> = supported
        .iter()
        .map(|r| (r.width, r.height))
        .filter(|&(w, h)| w > 0 && h > 0)
        .collect();
    list.sort_by(|a, b| b.cmp(a));
    list.dedup();
    *RESOLUTION.lock().unwrap() = RemoteResolution {
        display,
        current: logical_size(display, size),
        original: original_size(original),
        supported: list,
    };
}

pub fn resolution() -> RemoteResolution {
    RESOLUTION.lock().unwrap().clone()
}

pub fn resolution_unavailable(session: &Session<RemoteUiHandler>) -> Option<&'static str> {
    if session.is_view_camera() {
        Some("A camera view has no screen resolution to change")
    } else if super::remote::multi_layout_active() {
        Some("The session shows all displays at once; switch it to one display first")
    } else {
        None
    }
}

pub fn request_resolution(
    session: &Session<RemoteUiHandler>,
    width: i32,
    height: i32,
) -> Result<RemoteResolution, String> {
    if let Some(e) = resolution_unavailable(session) {
        return Err(e.into());
    }
    if !*session.server_keyboard_enabled.read().unwrap() {
        return Err("The remote side turned off keyboard and mouse for this session".into());
    }
    let r = resolution();
    if !r.can_change() {
        return Err("The remote display does not offer other resolutions".into());
    }
    if !r.supported.contains(&(width, height)) {
        let offered: Vec<String> = r.supported.iter().map(|(w, h)| format!("{w}x{h}")).collect();
        return Err(format!(
            "{width}x{height} is not offered by the remote display. Offered: {}",
            offered.join(", ")
        ));
    }
    session.change_resolution(r.display, width, height);
    Ok(r)
}

#[derive(Clone, Copy, Default)]
pub struct VirtualDisplay {
    pub supported: bool,
    pub on: bool,
}

impl VirtualDisplay {
    pub fn to_json(&self) -> Value {
        json!({ "supported": self.supported, "on": self.on })
    }
}

fn htd_virtual_display_count(additions: &Value) -> Option<bool> {
    (additions["idd_impl"].as_str() == Some("htd_idd"))
        .then(|| additions["htd_virtual_displays"].as_u64().unwrap_or(0) > 0)
}

pub fn set_virtual_display_from_peer_info(platform: &str, additions: &Value) -> VirtualDisplay {
    let on = htd_virtual_display_count(additions);
    let state = VirtualDisplay {
        supported: platform == "Windows"
            && additions["is_installed"].as_bool() == Some(true)
            && on.is_some(),
        on: on.unwrap_or(false),
    };
    *VIRTUAL_DISPLAY.lock().unwrap() = state;
    state
}

pub fn set_virtual_display_from_display_change(additions: &Value) -> VirtualDisplay {
    let mut state = VIRTUAL_DISPLAY.lock().unwrap();
    if let Some(on) = htd_virtual_display_count(additions) {
        state.on = on;
    }
    *state
}

pub fn virtual_display() -> VirtualDisplay {
    *VIRTUAL_DISPLAY.lock().unwrap()
}

pub fn request_virtual_display(
    session: &Session<RemoteUiHandler>,
    on: bool,
) -> Result<VirtualDisplay, String> {
    let before = virtual_display();
    if !before.supported {
        return Err("The remote PC does not offer a virtual display. It needs the installed HopToDesk app on Windows 10 version 1809 or later".into());
    }
    require_input(session)?;
    if session.get_toggle_option("privacy-mode".to_string()) {
        return Err("Turn off privacy mode first".into());
    }
    session.toggle_virtual_display(0, on);
    if on {
        VIRTUAL_DISPLAY_AWAITING_HOST.store(true, Ordering::SeqCst);
    } else {
        save_virtual_display_choice(session, false);
    }
    Ok(before)
}

pub fn save_virtual_display_choice_when_host_confirms(state: VirtualDisplay) {
    if !state.on || !VIRTUAL_DISPLAY_AWAITING_HOST.swap(false, Ordering::SeqCst) {
        return;
    }
    let session = SESSION.lock().unwrap().clone();
    if let Some(session) = session {
        save_virtual_display_choice(&session, true);
    }
}

fn save_virtual_display_choice(session: &Session<RemoteUiHandler>, on: bool) {
    VIRTUAL_DISPLAY_AWAITING_HOST.store(false, Ordering::SeqCst);
    session.set_option(
        "virtual-display".to_string(),
        if on { "0" } else { "" }.to_string(),
    );
}

fn logical_size(display: i32, (w, h): (i32, i32)) -> (i32, i32) {
    let scale = DISPLAY_SCALES
        .lock()
        .unwrap()
        .get(display.max(0) as usize)
        .copied()
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    ((w as f64 / scale).round() as i32, (h as f64 / scale).round() as i32)
}

fn original_size(original: &MessageField<Resolution>) -> (i32, i32) {
    original.as_ref().map(|r| (r.width, r.height)).unwrap_or_default()
}

pub fn set_current_display(display: i32) {
    if display >= 0 {
        CURRENT_DISPLAY.store(display, Ordering::SeqCst);
    }
}

pub fn handle_command(request: &str) {
    let Ok(v) = serde_json::from_str::<Value>(request) else {
        return;
    };
    let id = v["id"].as_str().unwrap_or_default();
    if !crate::mcp_server::is_session_request_id(id) {
        return;
    }
    let session = SESSION.lock().unwrap().clone();
    let result = match session {
        None => Err("The session is not open yet".to_string()),
        Some(session) => run(&session, id, &v),
    };
    match result {
        Ok(None) => {}
        Ok(Some(out)) => crate::mcp_server::write_session_result(id, &out, None),
        Err(e) => crate::mcp_server::write_session_result(id, &json!({ "error": e }), None),
    }
}

pub fn handle_screenshot_resp(sid: &str, msg: &str) -> bool {
    let Some((display, id)) = sid.strip_prefix(SCREENSHOT_SID).and_then(|s| s.split_once(':')) else {
        return false;
    };
    if !crate::mcp_server::is_session_request_id(id) {
        return true;
    }
    let png = crate::client::screenshot::take_png();
    match png {
        Some(png) if msg.is_empty() => {
            let out = json!({ "display": display.parse::<i32>().unwrap_or(0) });
            crate::mcp_server::write_session_result(id, &out, Some(&png));
        }
        _ => {
            let error = if msg.is_empty() { "No screenshot came back" } else { msg };
            crate::mcp_server::write_session_result(id, &json!({ "error": error }), None);
        }
    }
    true
}

fn run(session: &Session<RemoteUiHandler>, id: &str, v: &Value) -> Result<Option<Value>, String> {
    let display = v["display"]
        .as_i64()
        .map(|d| d as i32)
        .unwrap_or_else(|| CURRENT_DISPLAY.load(Ordering::SeqCst));
    match v["op"].as_str().unwrap_or_default() {
        "screenshot" => {
            if !session.is_screenshot_supported() {
                return Err("The remote app is too old to send screenshots".into());
            }
            session.take_screenshot(display, format!("{SCREENSHOT_SID}{display}:{id}"));
            Ok(None)
        }
        "click" => {
            require_input(session)?;
            let (ox, oy) = display_origin(display)?;
            let x = ox + v["x"].as_i64().ok_or("Missing x")? as i32;
            let y = oy + v["y"].as_i64().ok_or("Missing y")? as i32;
            let button = match v["button"].as_str().unwrap_or("left") {
                "left" => MOUSE_BUTTON_LEFT,
                "right" => MOUSE_BUTTON_RIGHT,
                "middle" => MOUSE_BUTTON_WHEEL,
                b => return Err(format!("Unknown button {b}")),
            };
            let clicks = if v["double"].as_bool().unwrap_or(false) { 2 } else { 1 };
            send_mouse(MOUSE_TYPE_MOVE, x, y, false, false, false, false, session);
            for _ in 0..clicks {
                send_mouse(button << 3 | MOUSE_TYPE_DOWN, x, y, false, false, false, false, session);
                send_mouse(button << 3 | MOUSE_TYPE_UP, x, y, false, false, false, false, session);
            }
            Ok(Some(json!({ "x": x, "y": y })))
        }
        "key" => {
            require_input(session)?;
            let name = v["key"].as_str().ok_or("Missing key")?;
            let mods = modifiers(v)?;
            if session.peer_platform().eq_ignore_ascii_case("windows") {
                send_windows_keys(session, windows_vk(name)?, &mods);
                return Ok(Some(json!({})));
            }
            let mut event = key_event(name)?;
            event.press = true;
            keyboard::client::legacy_modifiers(
                &mut event,
                mods.contains(&"alt"),
                mods.contains(&"ctrl"),
                mods.contains(&"shift"),
                mods.contains(&"win"),
            );
            event.mode = KeyboardMode::Legacy.into();
            let mut msg = Message::new();
            msg.set_key_event(event);
            session.send(Data::Message(msg));
            Ok(Some(json!({})))
        }
        "type" => {
            require_input(session)?;
            for (i, c) in v["text"].as_str().ok_or("Missing text")?.chars().enumerate() {
                if i > 0 {
                    crate::platform::precise_sleep(crate::mcp_server::SESSION_TYPE_CHAR_GAP);
                }
                session.input_string(&c.to_string());
            }
            Ok(Some(json!({})))
        }
        "clipboard" => {
            if !*session.server_clipboard_enabled.read().unwrap() {
                return Err("The remote side turned off the clipboard for this session".into());
            }
            let text = v["text"].as_str().ok_or("Missing text")?;
            let mut msg = Message::new();
            msg.set_multi_clipboards(MultiClipboards {
                clipboards: vec![Clipboard {
                    content: text.as_bytes().to_vec().into(),
                    format: ClipboardFormat::Text.into(),
                    ..Default::default()
                }],
                ..Default::default()
            });
            session.send(Data::Message(msg));
            Ok(Some(json!({})))
        }
        "resolution" => match (v["width"].as_i64(), v["height"].as_i64()) {
            (None, None) => match resolution_unavailable(session) {
                Some(e) => Err(e.into()),
                None => Ok(Some(resolution().to_json())),
            },
            (Some(w), Some(h)) => {
                let before = request_resolution(session, w as i32, h as i32)?;
                Ok(Some(json!({
                    "display": before.display,
                    "previous": { "width": before.current.0, "height": before.current.1 },
                    "requested": { "width": w, "height": h },
                })))
            }
            _ => Err("Give both width and height, or neither".into()),
        },
        "virtual_display" => match v["on"].as_bool() {
            None => Ok(Some(virtual_display().to_json())),
            Some(on) => {
                let before = request_virtual_display(session, on)?;
                Ok(Some(json!({ "previous": before.on, "requested": on })))
            }
        },
        "usb" => match v["action"].as_str().unwrap_or("list") {
            "list" => Ok(Some(serde_json::from_str(&session.usb_devices()).unwrap_or_else(|_| json!([])))),
            "share" => {
                if !session.is_usb_supported() {
                    return Err("USB devices cannot be shared in this session: this PC must run Windows or Linux, and the remote PC must run Windows and allow USB devices".into());
                }
                let device = v["device"].as_str().ok_or("Missing device")?;
                session.usb_share(device.to_owned());
                Ok(Some(json!({})))
            }
            "stop" => {
                let id = v["usb_id"].as_i64().ok_or("Missing id")?;
                session.usb_stop(i32::try_from(id).map_err(|_| "Unknown id")?);
                Ok(Some(json!({})))
            }
            other => Err(format!("Unknown action {other}")),
        },
        op => Err(format!("Unknown session operation {op}")),
    }
}

fn require_input(session: &Session<RemoteUiHandler>) -> Result<(), String> {
    if !*session.server_keyboard_enabled.read().unwrap() {
        return Err("The remote side turned off keyboard and mouse for this session".into());
    }
    if session.get_toggle_option("view-only".to_string()) {
        return Err("This session is view only".into());
    }
    Ok(())
}

fn display_origin(display: i32) -> Result<(i32, i32), String> {
    DISPLAY_ORIGINS
        .lock()
        .unwrap()
        .get(display.max(0) as usize)
        .copied()
        .ok_or_else(|| format!("The remote PC has no display {display}"))
}

fn modifiers(v: &Value) -> Result<Vec<&'static str>, String> {
    let mut mods = Vec::new();
    for m in v["modifiers"].as_array().into_iter().flatten().filter_map(|m| m.as_str()) {
        mods.push(match m.to_lowercase().as_str() {
            "ctrl" | "control" => "ctrl",
            "alt" => "alt",
            "shift" => "shift",
            "win" | "meta" | "cmd" | "command" | "super" => "win",
            _ => return Err(format!("Unknown modifier {m}")),
        });
    }
    Ok(mods)
}

fn send_windows_keys(session: &Session<RemoteUiHandler>, vk: u32, mods: &[&str]) {
    let mut vks: Vec<u32> = mods
        .iter()
        .map(|m| match *m {
            "ctrl" => 0xA2,
            "alt" => 0xA4,
            "shift" => 0xA0,
            _ => 0x5B,
        })
        .collect();
    vks.push(vk);
    let presses = vks.iter().map(|vk| (*vk, true)).chain(vks.iter().rev().map(|vk| (*vk, false)));
    for (vk, down) in presses {
        let scancode = match rdev::win_key_from_keycode(vk) {
            rdev::Key::Unknown(_) => 0,
            key => rdev::win_scancode_from_key(key).unwrap_or(0),
        };
        let mut event = KeyEvent::new();
        event.set_chr(if scancode >> 8 == 0xE0 { scancode } else { vk << 16 | scancode });
        event.down = down;
        event.mode = KeyboardMode::Translate.into();
        let mut msg = Message::new();
        msg.set_key_event(event);
        session.send(Data::Message(msg));
    }
}

fn windows_vk(name: &str) -> Result<u32, String> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return match c.to_ascii_uppercase() {
            c @ ('A'..='Z' | '0'..='9') => Ok(c as u32),
            ' ' => Ok(0x20),
            '-' => Ok(0xBD),
            '=' => Ok(0xBB),
            '[' => Ok(0xDB),
            ']' => Ok(0xDD),
            '\\' => Ok(0xDC),
            ';' => Ok(0xBA),
            '\'' => Ok(0xDE),
            ',' => Ok(0xBC),
            '.' => Ok(0xBE),
            '/' => Ok(0xBF),
            '`' => Ok(0xC0),
            _ => Err(format!("No key types {c}; use session_type for it")),
        };
    }
    named_key(name).map(|(_, vk)| vk).ok_or_else(|| format!("Unknown key {name}"))
}

fn key_event(name: &str) -> Result<KeyEvent, String> {
    let mut event = KeyEvent::new();
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        event.set_chr(c.to_ascii_lowercase() as u32);
        return Ok(event);
    }
    let (key, _) = named_key(name).ok_or_else(|| format!("Unknown key {name}"))?;
    event.set_control_key(key);
    Ok(event)
}

fn named_key(name: &str) -> Option<(ControlKey, u32)> {
    Some(match name.to_lowercase().as_str() {
        "enter" | "return" => (ControlKey::Return, 0x0D),
        "escape" | "esc" => (ControlKey::Escape, 0x1B),
        "tab" => (ControlKey::Tab, 0x09),
        "backspace" => (ControlKey::Backspace, 0x08),
        "delete" | "del" => (ControlKey::Delete, 0x2E),
        "insert" => (ControlKey::Insert, 0x2D),
        "home" => (ControlKey::Home, 0x24),
        "end" => (ControlKey::End, 0x23),
        "pageup" => (ControlKey::PageUp, 0x21),
        "pagedown" => (ControlKey::PageDown, 0x22),
        "up" => (ControlKey::UpArrow, 0x26),
        "down" => (ControlKey::DownArrow, 0x28),
        "left" => (ControlKey::LeftArrow, 0x25),
        "right" => (ControlKey::RightArrow, 0x27),
        "space" => (ControlKey::Space, 0x20),
        "win" | "meta" | "cmd" | "super" => (ControlKey::Meta, 0x5B),
        "capslock" => (ControlKey::CapsLock, 0x14),
        "printscreen" => (ControlKey::Snapshot, 0x2C),
        "f1" => (ControlKey::F1, 0x70),
        "f2" => (ControlKey::F2, 0x71),
        "f3" => (ControlKey::F3, 0x72),
        "f4" => (ControlKey::F4, 0x73),
        "f5" => (ControlKey::F5, 0x74),
        "f6" => (ControlKey::F6, 0x75),
        "f7" => (ControlKey::F7, 0x76),
        "f8" => (ControlKey::F8, 0x77),
        "f9" => (ControlKey::F9, 0x78),
        "f10" => (ControlKey::F10, 0x79),
        "f11" => (ControlKey::F11, 0x7A),
        "f12" => (ControlKey::F12, 0x7B),
        _ => return None,
    })
}
