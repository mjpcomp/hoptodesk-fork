use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

type CGError = i32;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPostMouseEvent(
        mouse_cursor_position: CGPoint,
        update_mouse_cursor_position: i32,
        button_count: u32,
        button1_down: i32,
        ...
    ) -> CGError;
    fn CGPostKeyboardEvent(key_char: u16, virtual_key: u16, key_down: i32) -> CGError;
    fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> CGError;
}

fn b(v: bool) -> i32 {
    if v {
        1
    } else {
        0
    }
}

pub fn mouse(x: i32, y: i32, left_down: bool, right_down: bool, is_move: bool) {
    let pos = CGPoint {
        x: x as f64,
        y: y as f64,
    };
    unsafe {
        if is_move {
            CGWarpMouseCursorPosition(pos);
        }
        CGPostMouseEvent(pos, 1, 2, b(left_down), b(right_down));
    }
}

pub fn key(virtual_key: u16, down: bool) {
    if HOLDABLE_MODIFIERS.contains(&virtual_key) {
        let mut held = HELD.lock().unwrap();
        held.retain(|code| *code != virtual_key);
        if down {
            held.push(virtual_key);
        }
    }
    unsafe {
        CGPostKeyboardEvent(0, virtual_key, b(down));
    }
}

pub type CharKey = (u16, bool, bool);

#[derive(Clone, Copy, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub option: bool,
    pub control: bool,
    pub command: bool,
    pub caps_lock: bool,
}

const KEY_RETURN: u16 = 36;
const KEY_TAB: u16 = 48;
const KEY_SPACE: u16 = 49;
const KEY_COMMAND: u16 = 55;
const KEY_SHIFT: u16 = 56;
const KEY_OPTION: u16 = 58;
const KEY_CONTROL: u16 = 59;
const MODIFIER_KEYS: [u16; 9] = [54, 55, 56, 57, 58, 59, 60, 61, 62];
const HOLDABLE_MODIFIERS: [u16; 8] = [54, 55, 56, 58, 59, 60, 61, 62];
const SHIFT_KEYS: [u16; 2] = [56, 60];
const OPTION_KEYS: [u16; 2] = [58, 61];
const CONTROL_KEYS: [u16; 2] = [59, 62];
const COMMAND_KEYS: [u16; 2] = [54, 55];
const EVENT_GAP: Duration = Duration::from_millis(8);

const US_KEYS: [(u16, char, char); 47] = [
    (0, 'a', 'A'),
    (1, 's', 'S'),
    (2, 'd', 'D'),
    (3, 'f', 'F'),
    (4, 'h', 'H'),
    (5, 'g', 'G'),
    (6, 'z', 'Z'),
    (7, 'x', 'X'),
    (8, 'c', 'C'),
    (9, 'v', 'V'),
    (11, 'b', 'B'),
    (12, 'q', 'Q'),
    (13, 'w', 'W'),
    (14, 'e', 'E'),
    (15, 'r', 'R'),
    (16, 'y', 'Y'),
    (17, 't', 'T'),
    (18, '1', '!'),
    (19, '2', '@'),
    (20, '3', '#'),
    (21, '4', '$'),
    (22, '6', '^'),
    (23, '5', '%'),
    (24, '=', '+'),
    (25, '9', '('),
    (26, '7', '&'),
    (27, '-', '_'),
    (28, '8', '*'),
    (29, '0', ')'),
    (30, ']', '}'),
    (31, 'o', 'O'),
    (32, 'u', 'U'),
    (33, '[', '{'),
    (34, 'i', 'I'),
    (35, 'p', 'P'),
    (37, 'l', 'L'),
    (38, 'j', 'J'),
    (39, '\'', '"'),
    (40, 'k', 'K'),
    (41, ';', ':'),
    (42, '\\', '|'),
    (43, ',', '<'),
    (44, '/', '?'),
    (45, 'n', 'N'),
    (46, 'm', 'M'),
    (47, '.', '>'),
    (50, '`', '~'),
];

lazy_static::lazy_static! {
    static ref LAYOUT: Mutex<Option<HashMap<char, CharKey>>> = Mutex::new(None);
    static ref HELD: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    static ref KEYS_DOWN: Mutex<Vec<(u16, Vec<u16>)>> = Mutex::new(Vec::new());
}

fn held_among(keys: &[u16]) -> Vec<u16> {
    HELD.lock()
        .unwrap()
        .iter()
        .copied()
        .filter(|code| keys.contains(code))
        .collect()
}

pub fn release_modifiers() {
    let keys_down: Vec<u16> = KEYS_DOWN.lock().unwrap().iter().map(|(code, _)| *code).collect();
    for code in keys_down {
        release_key(code);
    }
    let held: Vec<u16> = HELD.lock().unwrap().clone();
    for code in held {
        post(code, false);
    }
}

const LOGIN_WINDOW_INPUT_PREFS: &str =
    "/private/var/db/securityagent/Library/Preferences/com.apple.HIToolbox.plist";
const LOGIN_WINDOW_LAYOUT_KEY: &str = "AppleCurrentKeyboardLayoutInputSourceID";

fn layout_id_in_prefs(prefs: &[u8]) -> Option<String> {
    use core_foundation::{
        base::TCFType,
        data::CFData,
        dictionary::CFDictionary,
        propertylist::{create_with_data, kCFPropertyListImmutable, CFPropertyList},
        string::CFString,
    };
    let (list, _) = create_with_data(CFData::from_buffer(prefs), kCFPropertyListImmutable).ok()?;
    let list = unsafe { CFPropertyList::wrap_under_create_rule(list) };
    let prefs = list.downcast::<CFDictionary>()?;
    let key = CFString::new(LOGIN_WINDOW_LAYOUT_KEY);
    let value = prefs.find(key.as_concrete_TypeRef() as *const std::ffi::c_void)?;
    let value = unsafe { CFPropertyList::wrap_under_get_rule(*value) };
    let id = value.downcast::<CFString>()?.to_string();
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

pub fn login_window_layout_id() -> Option<String> {
    layout_id_in_prefs(&std::fs::read(LOGIN_WINDOW_INPUT_PREFS).ok()?)
}

pub fn set_layout(layout: Option<HashMap<char, CharKey>>) {
    *LAYOUT.lock().unwrap() = layout;
}

pub fn is_modifier(virtual_key: u16) -> bool {
    MODIFIER_KEYS.contains(&virtual_key)
}

fn us_key(ch: char) -> Option<CharKey> {
    US_KEYS.iter().find_map(|(code, plain, shifted)| {
        if *plain == ch {
            Some((*code, false, false))
        } else if *shifted == ch {
            Some((*code, true, false))
        } else {
            None
        }
    })
}

fn char_key(ch: char) -> Option<CharKey> {
    match ch {
        '\n' | '\r' => return Some((KEY_RETURN, false, false)),
        '\t' => return Some((KEY_TAB, false, false)),
        ' ' => return Some((KEY_SPACE, false, false)),
        _ => {}
    }
    match LAYOUT.lock().unwrap().as_ref() {
        Some(layout) => layout.get(&ch).copied(),
        None => us_key(ch),
    }
}

fn missing_modifier_keys(modifiers: &Modifiers) -> Vec<u16> {
    let wanted = [
        (modifiers.control, &CONTROL_KEYS, KEY_CONTROL),
        (modifiers.option, &OPTION_KEYS, KEY_OPTION),
        (modifiers.command, &COMMAND_KEYS, KEY_COMMAND),
        (modifiers.shift, &SHIFT_KEYS, KEY_SHIFT),
    ];
    wanted
        .iter()
        .filter(|(wanted, family, _)| *wanted && held_among(*family).is_empty())
        .map(|(_, _, code)| *code)
        .collect()
}

fn post(virtual_key: u16, down: bool) {
    key(virtual_key, down);
    std::thread::sleep(EVENT_GAP);
}

fn is_key_down(virtual_key: u16) -> bool {
    KEYS_DOWN.lock().unwrap().iter().any(|(code, _)| *code == virtual_key)
}

fn release_key(virtual_key: u16) {
    let pressed_with_it = {
        let mut keys_down = KEYS_DOWN.lock().unwrap();
        let found = keys_down.iter().position(|(code, _)| *code == virtual_key);
        found.map(|index| keys_down.remove(index).1)
    };
    post(virtual_key, false);
    for modifier in pressed_with_it.unwrap_or_default().iter().rev() {
        post(*modifier, false);
    }
}

pub fn key_with_modifiers(virtual_key: u16, down: bool, modifiers: &Modifiers) {
    if !down {
        release_key(virtual_key);
        return;
    }
    let mut pressed = missing_modifier_keys(modifiers);
    for modifier in &pressed {
        post(*modifier, true);
    }
    post(virtual_key, true);
    let mut keys_down = KEYS_DOWN.lock().unwrap();
    if let Some(index) = keys_down.iter().position(|(code, _)| *code == virtual_key) {
        pressed.extend(keys_down.remove(index).1);
    }
    keys_down.push((virtual_key, pressed));
}

fn is_hotkey(modifiers: &Modifiers) -> bool {
    modifiers.command || (modifiers.control && !modifiers.option)
}

fn tap_char(virtual_key: u16, shift: bool, option: bool) {
    let held_shift = held_among(&SHIFT_KEYS);
    let held_option = held_among(&OPTION_KEYS);
    let lift_shift = if shift { Vec::new() } else { held_shift.clone() };
    let lift_option = if option { Vec::new() } else { held_option.clone() };
    for code in lift_shift.iter().chain(lift_option.iter()) {
        post(*code, false);
    }
    let press_shift = shift && held_shift.is_empty();
    let press_option = option && held_option.is_empty();
    if press_option {
        post(KEY_OPTION, true);
    }
    if press_shift {
        post(KEY_SHIFT, true);
    }
    post(virtual_key, true);
    post(virtual_key, false);
    if press_shift {
        post(KEY_SHIFT, false);
    }
    if press_option {
        post(KEY_OPTION, false);
    }
    for code in lift_shift.iter().chain(lift_option.iter()) {
        post(*code, true);
    }
}

fn typed_char(ch: char, shift_held_by_viewer: bool) -> Option<CharKey> {
    if shift_held_by_viewer && ch.is_lowercase() {
        let mut upper = ch.to_uppercase();
        if let (Some(first), None) = (upper.next(), upper.next()) {
            if let Some(found) = char_key(first) {
                return Some(found);
            }
        }
    }
    char_key(ch)
}

pub fn chr(ch: char, down: bool, modifiers: &Modifiers) -> bool {
    if is_hotkey(modifiers) {
        let Some((virtual_key, shift, option)) = char_key(ch) else {
            return false;
        };
        let modifiers = Modifiers {
            shift: modifiers.shift || shift,
            option: modifiers.option || option,
            ..*modifiers
        };
        key_with_modifiers(virtual_key, down, &modifiers);
        return true;
    }
    let viewer_wants_capital = modifiers.shift && !modifiers.caps_lock;
    let Some((virtual_key, shift, option)) = typed_char(ch, viewer_wants_capital) else {
        return false;
    };
    if down {
        tap_char(virtual_key, shift, option);
    } else if is_key_down(virtual_key) {
        release_key(virtual_key);
    }
    true
}

pub fn type_text(text: &str) -> usize {
    let mut skipped = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        match char_key(ch) {
            Some((virtual_key, shift, option)) => tap_char(virtual_key, shift, option),
            None => skipped += 1,
        }
    }
    skipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_window_layout_is_read_from_its_prefs() {
        let prefs = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>AppleCurrentKeyboardLayoutInputSourceID</key><string>com.apple.keylayout.German</string>
<key>AppleEnabledInputSources</key><array/>
</dict></plist>"#;
        assert_eq!(
            layout_id_in_prefs(prefs).as_deref(),
            Some("com.apple.keylayout.German")
        );
        assert_eq!(layout_id_in_prefs(b"<plist version=\"1.0\"><dict/></plist>"), None);
        assert_eq!(layout_id_in_prefs(b"not a list"), None);
    }

    #[test]
    fn us_table_finds_plain_and_shifted_keys() {
        assert_eq!(us_key('a'), Some((0, false, false)));
        assert_eq!(us_key('B'), Some((11, true, false)));
        assert_eq!(us_key('@'), Some((19, true, false)));
        assert_eq!(us_key('\\'), Some((42, false, false)));
        assert_eq!(us_key('é'), None);
    }

    #[test]
    fn us_table_has_no_double_entries() {
        let mut seen = std::collections::HashSet::new();
        for (code, plain, shifted) in US_KEYS {
            assert!(seen.insert(plain), "{plain}");
            assert!(seen.insert(shifted), "{shifted}");
            assert!(code <= 50);
        }
    }

    #[test]
    fn a_viewer_shift_with_a_lower_case_letter_types_the_capital() {
        assert_eq!(typed_char('a', true), Some((0, true, false)));
        assert_eq!(typed_char('a', false), Some((0, false, false)));
        assert_eq!(typed_char('/', true), Some((44, false, false)));
        assert_eq!(typed_char('?', true), Some((44, true, false)));
    }

    #[test]
    fn only_command_or_plain_control_makes_a_hotkey() {
        let with = |control, option, command| Modifiers {
            option,
            control,
            command,
            ..Default::default()
        };
        assert!(is_hotkey(&with(false, false, true)));
        assert!(is_hotkey(&with(true, false, false)));
        assert!(!is_hotkey(&with(true, true, false)));
        assert!(!is_hotkey(&with(false, true, false)));
        assert!(!is_hotkey(&with(false, false, false)));
    }

    #[test]
    fn modifier_keys_are_told_apart() {
        assert!(is_modifier(KEY_SHIFT));
        assert!(is_modifier(KEY_COMMAND));
        assert!(!is_modifier(KEY_RETURN));
        assert!(!is_modifier(0));
    }
}
