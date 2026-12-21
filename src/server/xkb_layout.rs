use dbus::blocking::SyncConnection;
use hbb_common::{lazy_static, log};
use std::{
    collections::HashMap,
    ffi::CString,
    fs, ptr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use xkbcommon_dl::{
    xkb_context_flags, xkb_keymap_compile_flags, xkb_keysym_t, xkb_rule_names, xkbcommon_option,
};

const EVDEV_OFFSET: u32 = 8;
const MAX_LEVELS: u32 = 4;

const DEAD_KEY_MARKS: [(xkb_keysym_t, char); 13] = [
    (0xfe50, '\u{300}'),
    (0xfe51, '\u{301}'),
    (0xfe52, '\u{302}'),
    (0xfe53, '\u{303}'),
    (0xfe54, '\u{304}'),
    (0xfe55, '\u{306}'),
    (0xfe56, '\u{307}'),
    (0xfe57, '\u{308}'),
    (0xfe58, '\u{30a}'),
    (0xfe59, '\u{30b}'),
    (0xfe5a, '\u{30c}'),
    (0xfe5b, '\u{327}'),
    (0xfe5c, '\u{328}'),
];

fn dead_key_mark(keysym: xkb_keysym_t) -> Option<char> {
    DEAD_KEY_MARKS
        .iter()
        .find(|(sym, _)| *sym == keysym)
        .map(|(_, mark)| *mark)
}

fn is_dead_key_mark(c: char) -> bool {
    DEAD_KEY_MARKS.iter().any(|(_, mark)| *mark == c)
}

fn spacing_accent_mark(c: char) -> Option<char> {
    match c {
        '`' => Some('\u{300}'),
        '^' => Some('\u{302}'),
        '~' => Some('\u{303}'),
        _ => None,
    }
}

pub fn strokes_with(c: char, typable: impl Fn(char) -> bool) -> Option<Vec<char>> {
    use unicode_normalization::UnicodeNormalization;
    if is_dead_key_mark(c) {
        return None;
    }
    if typable(c) {
        return Some(vec![c]);
    }
    if let Some(mark) = spacing_accent_mark(c) {
        return (typable(mark) && typable(' ')).then(|| vec![mark, ' ']);
    }
    let parts: Vec<char> = std::iter::once(c).nfd().collect();
    match parts.as_slice() {
        [base, mark] if is_dead_key_mark(*mark) && typable(*base) && typable(*mark) => {
            Some(vec![*mark, *base])
        }
        _ => None,
    }
}

fn desktop_overrides_layout(
    kxkbrc: &str,
    system_layout: &str,
    system_variant: Option<&str>,
) -> bool {
    let mut in_layout = false;
    let (mut used, mut layouts, mut variants) = (false, String::new(), String::new());
    for line in kxkbrc.lines().map(str::trim) {
        if line.starts_with('[') {
            in_layout = line == "[Layout]";
            continue;
        }
        if !in_layout {
            continue;
        }
        match line.split_once('=') {
            Some(("Use", value)) => used = value.trim() == "true",
            Some(("LayoutList", value)) => layouts = value.trim().to_owned(),
            Some(("VariantList", value)) => variants = value.trim().to_owned(),
            _ => {}
        }
    }
    if !used || layouts.is_empty() {
        return false;
    }
    let first_variant = variants.split(',').next().unwrap_or_default().trim();
    layouts != system_layout || first_variant != system_variant.unwrap_or_default()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LayoutNames {
    pub layout: String,
    pub variant: String,
}

impl LayoutNames {
    pub fn new(layout: &str, variant: &str) -> Option<Self> {
        let (layout, variant) = (layout.trim(), variant.trim());
        let valid = is_xkb_name(layout) && (variant.is_empty() || is_xkb_name(variant));
        valid.then(|| Self {
            layout: layout.to_owned(),
            variant: variant.to_owned(),
        })
    }
}

fn is_xkb_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ',' | '(' | ')'))
}

type LayoutMap = Arc<HashMap<char, LayoutKey>>;

const MAX_CACHED_LAYOUTS: usize = 16;
const KDE_KEYBOARD: &str = "org.kde.keyboard";
const KDE_LAYOUTS_PATH: &str = "/Layouts";
const KDE_LAYOUTS_INTERFACE: &str = "org.kde.KeyboardLayouts";
const SESSION_CALL_TIMEOUT: Duration = Duration::from_millis(200);
const SESSION_RETRY: Duration = Duration::from_secs(10);

#[derive(Default)]
struct SessionBus {
    conn: Option<SyncConnection>,
    retry_at: Option<Instant>,
    last: Option<LayoutNames>,
}

lazy_static::lazy_static! {
    static ref LAYOUT_MAPS: Mutex<HashMap<LayoutNames, Option<LayoutMap>>> = Default::default();
    static ref SESSION_BUS: Mutex<SessionBus> = Default::default();
}

pub fn layout_map(names: &LayoutNames) -> Option<LayoutMap> {
    let mut maps = LAYOUT_MAPS.lock().unwrap();
    if let Some(map) = maps.get(names) {
        return map.clone();
    }
    if maps.len() >= MAX_CACHED_LAYOUTS {
        maps.clear();
    }
    let map = build_layout_map(names).map(Arc::new);
    maps.insert(names.clone(), map.clone());
    map
}

fn read_system_layout_names() -> Option<LayoutNames> {
    let (layout, variant) = system_layout();
    LayoutNames::new(&layout?, variant.as_deref().unwrap_or_default())
}

lazy_static::lazy_static! {
    static ref SYSTEM_LAYOUT: Option<LayoutNames> = read_system_layout_names();
}

fn system_layout_names() -> Option<LayoutNames> {
    SYSTEM_LAYOUT.clone()
}

pub fn system_layout_map() -> Option<LayoutMap> {
    layout_map(&system_layout_names().unwrap_or_default())
}

fn kde_active_layout(conn: &SyncConnection) -> Option<LayoutNames> {
    let proxy = conn.with_proxy(KDE_KEYBOARD, KDE_LAYOUTS_PATH, SESSION_CALL_TIMEOUT);
    let (index,): (u32,) = proxy
        .method_call(KDE_LAYOUTS_INTERFACE, "getLayout", ())
        .ok()?;
    let (layouts,): (Vec<(String, String, String)>,) = proxy
        .method_call(KDE_LAYOUTS_INTERFACE, "getLayoutsList", ())
        .ok()?;
    let (layout, variant, _) = layouts.get(index as usize)?;
    LayoutNames::new(layout, variant)
}

pub fn session_layout() -> Option<LayoutNames> {
    let mut bus = SESSION_BUS.lock().unwrap();
    if bus.retry_at.is_some_and(|at| Instant::now() < at) {
        return None;
    }
    if bus.conn.is_none() {
        bus.conn = SyncConnection::new_session().ok();
    }
    let found = bus.conn.as_ref().and_then(kde_active_layout);
    match &found {
        Some(names) if bus.last.as_ref() != Some(names) => {
            log::info!(
                "xkb_layout: desktop layout is {:?} variant {:?}",
                names.layout,
                names.variant
            );
            bus.last = Some(names.clone());
        }
        Some(_) => {}
        None => {
            bus.conn = None;
            bus.retry_at = Some(Instant::now() + SESSION_RETRY);
        }
    }
    found
}

fn typing_layout() -> Option<LayoutNames> {
    if let Some(active) = session_layout() {
        return Some(active);
    }
    let system = system_layout_names()?;
    let kxkbrc = std::env::var_os("HOME")
        .map(|home| std::path::Path::new(&home).join(".config/kxkbrc"))
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    if desktop_overrides_layout(&kxkbrc, &system.layout, Some(&system.variant)) {
        log::debug!("xkb_layout: the desktop sets its own keyboard layout, typing non-ASCII by paste");
        return None;
    }
    Some(system)
}

pub fn typing_map() -> Option<LayoutMap> {
    session_layout()
        .and_then(|names| layout_map(&names))
        .or_else(system_layout_map)
}

pub fn layout_strokes(c: char) -> Option<Vec<char>> {
    let map = layout_map(&typing_layout()?)?;
    strokes_with(c, |k| map.contains_key(&k))
}

pub fn uinput_strokes(c: char) -> Option<Vec<char>> {
    match typing_layout().and_then(|names| layout_map(&names)) {
        Some(map) => strokes_with(c, |k| map.contains_key(&k)),
        None if (' '..='~').contains(&c) => Some(vec![c]),
        None => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LayoutKey {
    pub key: evdev::Key,
    pub shift: bool,
    pub altgr: bool,
}

fn parse_env_value(content: &str, wanted: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == wanted {
                let value = value.trim().trim_matches('"').trim_matches('\'');
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn parse_xorg_option(content: &str, wanted: &str) -> Option<String> {
    for line in content.lines() {
        let parts: Vec<&str> = line.split('"').collect();
        if parts.len() >= 4
            && parts[0].trim().eq_ignore_ascii_case("Option")
            && parts[1] == wanted
            && !parts[3].is_empty()
        {
            return Some(parts[3].to_owned());
        }
    }
    None
}

fn system_layout() -> (Option<String>, Option<String>) {
    for path in ["/etc/default/keyboard", "/etc/vconsole.conf"] {
        if let Ok(content) = fs::read_to_string(path) {
            if let Some(layout) = parse_env_value(&content, "XKBLAYOUT") {
                return (Some(layout), parse_env_value(&content, "XKBVARIANT"));
            }
        }
    }
    for path in [
        "/etc/X11/xorg.conf.d/00-keyboard.conf",
        "/usr/share/X11/xorg.conf.d/00-keyboard.conf",
    ] {
        if let Ok(content) = fs::read_to_string(path) {
            if let Some(layout) = parse_xorg_option(&content, "XkbLayout") {
                return (Some(layout), parse_xorg_option(&content, "XkbVariant"));
            }
        }
    }
    (None, None)
}

fn build_layout_map(names: &LayoutNames) -> Option<HashMap<char, LayoutKey>> {
    let xkb = xkbcommon_option()?;
    log::info!(
        "xkb_layout: building layout map, layout={:?} variant={:?}",
        names.layout,
        names.variant
    );
    let layout_c = Some(names.layout.as_str())
        .filter(|s| !s.is_empty())
        .and_then(|s| CString::new(s).ok());
    let variant_c = Some(names.variant.as_str())
        .filter(|s| !s.is_empty())
        .and_then(|s| CString::new(s).ok());
    let names = xkb_rule_names {
        rules: ptr::null(),
        model: ptr::null(),
        layout: layout_c.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        variant: variant_c.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        options: ptr::null(),
    };
    unsafe {
        let context = (xkb.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
        if context.is_null() {
            return None;
        }
        let keymap = (xkb.xkb_keymap_new_from_names)(
            context,
            &names,
            xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
        );
        if keymap.is_null() {
            (xkb.xkb_context_unref)(context);
            return None;
        }
        let mut map: HashMap<char, LayoutKey> = HashMap::new();
        let min_kc = (xkb.xkb_keymap_min_keycode)(keymap).max(EVDEV_OFFSET);
        let max_kc = (xkb.xkb_keymap_max_keycode)(keymap)
            .min(EVDEV_OFFSET + evdev::Key::BTN_TRIGGER_HAPPY40.code() as u32);
        for level in 0..MAX_LEVELS {
            for kc in min_kc..=max_kc {
                if level >= (xkb.xkb_keymap_num_levels_for_key)(keymap, kc, 0) {
                    continue;
                }
                let mut syms: *const xkb_keysym_t = ptr::null();
                if (xkb.xkb_keymap_key_get_syms_by_level)(keymap, kc, 0, level, &mut syms) != 1 {
                    continue;
                }
                let utf32 = (xkb.xkb_keysym_to_utf32)(*syms);
                let c = match dead_key_mark(*syms) {
                    Some(mark) => mark,
                    None if utf32 < 0x20 || utf32 == 0x7f => continue,
                    None => match char::from_u32(utf32) {
                        Some(c) => c,
                        None => continue,
                    },
                };
                let key = evdev::Key::new((kc - EVDEV_OFFSET) as u16);
                let key_name = format!("{:?}", &key);
                if key_name.contains("unknown key") || key_name.starts_with("KEY_KP") {
                    continue;
                }
                map.entry(c).or_insert(LayoutKey {
                    key,
                    shift: level & 1 != 0,
                    altgr: level & 2 != 0,
                });
            }
        }
        (xkb.xkb_keymap_unref)(keymap);
        (xkb.xkb_context_unref)(context);
        if map.is_empty() {
            log::warn!("xkb_layout: layout map is empty, falling back to static table");
            None
        } else {
            log::info!("xkb_layout: layout map built with {} chars", map.len());
            Some(map)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn portuguese(c: char) -> bool {
        c.is_ascii_graphic() || matches!(c, 'ç' | 'Ç' | 'º' | 'ª' | '\u{303}' | '\u{301}' | '\u{300}' | '\u{302}')
    }

    #[test]
    fn a_key_on_the_layout_is_one_stroke() {
        assert_eq!(strokes_with('ç', portuguese), Some(vec!['ç']));
        assert_eq!(strokes_with('a', portuguese), Some(vec!['a']));
    }

    #[test]
    fn an_accented_letter_is_its_dead_key_then_the_letter() {
        assert_eq!(strokes_with('ã', portuguese), Some(vec!['\u{303}', 'a']));
        assert_eq!(strokes_with('Õ', portuguese), Some(vec!['\u{303}', 'O']));
        assert_eq!(strokes_with('é', portuguese), Some(vec!['\u{301}', 'e']));
        assert_eq!(strokes_with('ê', portuguese), Some(vec!['\u{302}', 'e']));
    }

    #[test]
    fn what_the_layout_cannot_make_has_no_strokes() {
        assert_eq!(strokes_with('ü', portuguese), None);
        assert_eq!(strokes_with('😀', portuguese), None);
        assert_eq!(strokes_with('ß', portuguese), None);
        assert_eq!(strokes_with('ǖ', portuguese), None);
    }

    #[test]
    fn a_spacing_accent_with_only_a_dead_key_is_the_dead_key_then_space() {
        let dead_tilde_and_circumflex = |k: char| {
            k == ' ' || (portuguese(k) && k != '~' && k != '^')
        };
        assert_eq!(strokes_with('~', dead_tilde_and_circumflex), Some(vec!['\u{303}', ' ']));
        assert_eq!(strokes_with('^', dead_tilde_and_circumflex), Some(vec!['\u{302}', ' ']));
        assert_eq!(strokes_with('`', |k| k == ' '), None);
        assert_eq!(strokes_with('~', |k| k == '~' || k == '\u{303}'), Some(vec!['~']));
    }

    #[test]
    fn a_lone_accent_mark_is_never_sent_as_a_dead_key() {
        assert_eq!(strokes_with('\u{303}', portuguese), None);
    }

    #[test]
    fn a_kde_layout_other_than_the_system_one_turns_key_typing_off() {
        let br = "[Layout]\nLayoutList=br\nUse=true\nVariantList=\n";
        assert!(!desktop_overrides_layout(br, "br", None));
        assert!(!desktop_overrides_layout(br, "br", Some("")));
        assert!(desktop_overrides_layout(br, "us", None));
        assert!(desktop_overrides_layout(br, "br", Some("thinkpad")));
        assert!(desktop_overrides_layout("[Layout]\nLayoutList=br,us\nUse=true\n", "br", None));
        assert!(desktop_overrides_layout("[Layout]\nLayoutList=de\nUse=true\nVariantList=nodeadkeys\n", "de", None));
    }

    #[test]
    fn kde_without_its_own_layout_keeps_key_typing() {
        assert!(!desktop_overrides_layout("", "br", None));
        assert!(!desktop_overrides_layout("[Layout]\nLayoutList=us\nUse=false\n", "br", None));
        assert!(!desktop_overrides_layout("[Other]\nLayoutList=us\nUse=true\n", "br", None));
    }

    #[test]
    fn only_plain_xkb_names_are_accepted() {
        assert_eq!(
            LayoutNames::new("pt", ""),
            Some(LayoutNames {
                layout: "pt".into(),
                variant: String::new()
            })
        );
        assert!(LayoutNames::new("de", "nodeadkeys").is_some());
        assert!(LayoutNames::new("us,ru", "").is_some());
        assert!(LayoutNames::new("", "").is_none());
        assert!(LayoutNames::new("../../etc/passwd", "").is_none());
        assert!(LayoutNames::new("pt", "x y").is_none());
        assert!(LayoutNames::new(&"a".repeat(65), "").is_none());
    }

    #[test]
    fn each_layout_builds_its_own_map() {
        let (Some(pt), Some(us)) = (
            layout_map(&LayoutNames::new("pt", "").unwrap()),
            layout_map(&LayoutNames::new("us", "").unwrap()),
        ) else {
            return;
        };
        assert_eq!(pt.get(&'ç').map(|k| k.key), Some(evdev::Key::KEY_SEMICOLON));
        assert_eq!(us.get(&';').map(|k| k.key), Some(evdev::Key::KEY_SEMICOLON));
        assert!(pt.get(&'@').is_some_and(|k| k.altgr && k.key == evdev::Key::KEY_2));
        assert!(us.get(&'@').is_some_and(|k| k.shift && !k.altgr));
        assert_eq!(pt.get(&'"').map(|k| k.key), Some(evdev::Key::KEY_2));
        assert_eq!(us.get(&'"').map(|k| k.key), Some(evdev::Key::KEY_APOSTROPHE));
        assert!(!pt.contains_key(&'~'));
        assert!(Arc::ptr_eq(
            &pt,
            &layout_map(&LayoutNames::new("pt", "").unwrap()).unwrap()
        ));
    }

    #[test]
    fn every_dead_key_maps_to_a_combining_mark() {
        for (sym, mark) in DEAD_KEY_MARKS {
            assert_eq!(dead_key_mark(sym), Some(mark));
            assert!(('\u{300}'..='\u{36f}').contains(&mark));
        }
        assert_eq!(dead_key_mark(0x61), None);
    }
}
