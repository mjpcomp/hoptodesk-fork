use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_derive::Deserialize;

const CAMEL: &str = "HopToDesk";
const LOWER: &str = "hoptodesk";
const UPPER_APPNAME: &str = "HOPTODESK_APPNAME";
const COMPANY_URL: &str = "https://www.hoptodesk.com";
const PRIVACY_URL: &str = "https://www.hoptodesk.com/privacy";
const PRIVACY_URL_TOKEN: &str = "\u{1}privacy-url\u{1}";
const MAC_EXE_TOKEN: &str = "\u{1}mac-exe\u{1}";
const MAC_DIR_TOKEN: &str = "\u{1}mac-dir\u{1}";
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const URL_PUNCTUATION: &str = "-_.~:/?#@!$&*+,;=%";
const OWNER_PUNCTUATION: &str = " .,&'-";

type Rules = Vec<(String, String)>;

#[derive(Deserialize, Default)]
#[serde(default)]
struct BrandFile {
    app_name: String,
    company_url: String,
    privacy_url: String,
    owner_name: String,
    license_in_file_properties: bool,
    featured_png: String,
    settings: Option<serde_json::Value>,
    send_menu_clsid: String,
    files: HashMap<String, String>,
}

struct Brand {
    name: String,
    owner_name: String,
    license_in_file_properties: bool,
    featured_data_url: Option<String>,
    settings: Option<String>,
    send_menu_clsid: Option<String>,
    files: HashMap<String, Vec<u8>>,
    source_rules: Rules,
    ui_rules: Rules,
    plist_rules: Rules,
    script_rules: Rules,
}

static BRAND: OnceLock<Brand> = OnceLock::new();

pub fn init(data: &[u8]) -> Result<(), String> {
    let brand = Brand::parse(data)?;
    *crate::config::APP_NAME.write().unwrap() = brand.name.clone();
    #[cfg(target_os = "macos")]
    {
        *crate::config::ORG.write().unwrap() = format!("com.{}", lower_of(&brand.name));
    }
    BRAND
        .set(brand)
        .map_err(|_| "the brand is already set".to_owned())
}

pub fn is_set() -> bool {
    BRAND.get().is_some()
}

pub fn text(literal: &str) -> Cow<'_, str> {
    let Some(brand) = BRAND.get() else {
        return Cow::Borrowed(literal);
    };
    let quoted = apply(&format!("\"{literal}\""), &brand.source_rules);
    Cow::Owned(quoted[1..quoted.len() - 1].to_owned())
}

pub fn text_static(literal: &'static str) -> &'static str {
    if BRAND.get().is_none() {
        return literal;
    }
    static BRANDED: OnceLock<Mutex<HashMap<&'static str, &'static str>>> = OnceLock::new();
    let mut branded = BRANDED.get_or_init(Default::default).lock().unwrap();
    branded
        .entry(literal)
        .or_insert_with(|| Box::leak(text(literal).into_owned().into_boxed_str()))
}

pub fn mentions_default_name(text: &str) -> bool {
    BRAND.get().is_some() && text.contains(CAMEL)
}

pub fn lang(text: String) -> String {
    match BRAND.get() {
        Some(brand) if text.contains(CAMEL) => text.replace(CAMEL, &brand.name),
        _ => text,
    }
}

pub fn ui_file(name: &str, data: &[u8]) -> Option<Vec<u8>> {
    let brand = BRAND.get()?;
    let lower_name = name.to_ascii_lowercase();
    let is_script = lower_name.ends_with(".tis");
    let is_style = lower_name.ends_with(".css");
    if !is_script && !is_style {
        return None;
    }
    let mut out = apply(std::str::from_utf8(data).ok()?, &brand.ui_rules);
    if is_style {
        if let Some(featured) = &brand.featured_data_url {
            out = replace_featured_image(&out, featured);
        }
    }
    if name == "index.tis" && brand.license_in_file_properties {
        out = move_license_to_file_properties(&out, &brand.owner_name);
    }
    Some(out.into_bytes())
}

pub fn script_file(name: &str, text: &str) -> Option<String> {
    let brand = BRAND.get()?;
    let lower_name = name.to_ascii_lowercase();
    if lower_name.ends_with(".plist") {
        Some(apply(text, &brand.plist_rules))
    } else if lower_name.ends_with(".scpt") {
        Some(apply(text, &brand.script_rules))
    } else {
        Some(text.to_owned())
    }
}

pub fn file(path: &str) -> Option<&'static [u8]> {
    BRAND.get()?.files.get(path).map(|data| data.as_slice())
}

pub fn settings() -> Option<&'static str> {
    BRAND.get()?.settings.as_deref()
}

pub fn send_menu_clsid() -> Option<&'static str> {
    BRAND.get()?.send_menu_clsid.as_deref()
}

impl Brand {
    fn parse(data: &[u8]) -> Result<Brand, String> {
        let raw: BrandFile = serde_json::from_slice(data).map_err(|err| err.to_string())?;
        let name = clean_app_name(&raw.app_name);
        if camel_of(&name).is_empty() {
            return Err("app_name has no letters or digits".to_owned());
        }
        let company_url = clean_company_url(&raw.company_url);
        let privacy_url = clean_privacy_url(&raw.privacy_url);
        let owner_name = Some(clean_owner_name(&raw.owner_name))
            .filter(|owner| !owner.is_empty() && owner != CAMEL)
            .unwrap_or_else(|| name.clone());
        let featured_data_url = if raw.featured_png.is_empty() {
            None
        } else {
            let png = STANDARD.decode(&raw.featured_png).map_err(|err| err.to_string())?;
            if !png.starts_with(PNG_SIGNATURE) {
                return Err("featured_png is not a PNG".to_owned());
            }
            Some(format!("data:image/png;base64,{}", STANDARD.encode(png)))
        };
        let mut files = HashMap::new();
        for (path, encoded) in raw.files {
            let data = STANDARD
                .decode(&encoded)
                .map_err(|err| format!("{path}: {err}"))?;
            files.insert(path, data);
        }
        let camel = camel_of(&name);
        let lower = lower_of(&name);
        let ui_rules = ui_rules(&name, &company_url, &privacy_url);
        let mut source_rules = source_rules(&name, &camel, &lower);
        source_rules.extend(ui_rules.iter().cloned());
        let plist_rules = plist_rules(&name, &camel, &lower);
        let mut script_rules = vec![(
            format!("\"{CAMEL} wants to "),
            format!("\"{name} wants to "),
        )];
        script_rules.extend(plist_rules.iter().cloned());
        Ok(Brand {
            owner_name,
            license_in_file_properties: raw.license_in_file_properties,
            featured_data_url,
            settings: raw.settings.map(|value| value.to_string()),
            send_menu_clsid: Some(raw.send_menu_clsid).filter(|clsid| !clsid.is_empty()),
            files,
            source_rules,
            ui_rules,
            plist_rules,
            script_rules,
            name,
        })
    }
}

fn camel_of(name: &str) -> String {
    name.chars().filter(|c| !c.is_whitespace()).collect()
}

fn lower_of(name: &str) -> String {
    camel_of(name).to_ascii_lowercase()
}

fn clean_app_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .collect()
}

fn clean_url(url: &str, default: &str) -> String {
    let source = if url.is_empty() { default } else { url };
    source
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || URL_PUNCTUATION.contains(*c))
        .collect()
}

fn clean_company_url(url: &str) -> String {
    let cleaned = clean_url(url, COMPANY_URL).trim_end_matches('/').to_owned();
    if cleaned.is_empty() {
        COMPANY_URL.to_owned()
    } else {
        cleaned
    }
}

fn clean_privacy_url(url: &str) -> String {
    let cleaned = clean_url(url, PRIVACY_URL);
    if cleaned.is_empty() {
        PRIVACY_URL.to_owned()
    } else {
        cleaned
    }
}

fn owner_char_allowed(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || OWNER_PUNCTUATION.contains(c)
        || ('\u{C0}'..='\u{D6}').contains(&c)
        || ('\u{D8}'..='\u{F6}').contains(&c)
        || ('\u{F8}'..='\u{24F}').contains(&c)
        || ('\u{1E00}'..='\u{1EFF}').contains(&c)
}

fn clean_owner_name(owner: &str) -> String {
    let allowed: String = owner.chars().filter(|c| owner_char_allowed(*c)).collect();
    allowed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(40)
        .collect()
}

fn apply(text: &str, rules: &[(String, String)]) -> String {
    let mut out = text.to_owned();
    for (from, to) in rules {
        if out.contains(from.as_str()) {
            out = out.replace(from.as_str(), to);
        }
    }
    out
}

fn ui_rules(name: &str, company_url: &str, privacy_url: &str) -> Rules {
    vec![
        (format!("<center>{CAMEL}</center>"), format!("<center>{name}</center>")),
        (PRIVACY_URL.to_owned(), PRIVACY_URL_TOKEN.to_owned()),
        (CAMEL.to_owned(), name.to_owned()),
        (COMPANY_URL.to_owned(), company_url.to_owned()),
        (PRIVACY_URL_TOKEN.to_owned(), privacy_url.to_owned()),
    ]
}

fn source_rules(name: &str, camel: &str, lower: &str) -> Rules {
    let upper = camel.to_ascii_uppercase();
    vec![
        (format!("{LOWER}_idd"), "custombuild_idd".to_owned()),
        (format!("info@{LOWER}.com"), String::new()),
        (format!("com.{LOWER}.owner"), format!("com.{lower}.owner")),
        (format!("\"{CAMEL}\".to_owned"), format!("\"{name}\".to_owned")),
        (format!("\"com.{LOWER}\""), format!("\"com.{lower}\"")),
        (format!("{CAMEL}.exe"), format!("{camel}.exe")),
        (format!("{LOWER}.exe"), format!("{lower}.exe")),
        (format!("\"{LOWER}:\""), format!("\"{lower}:\"")),
        (format!(":{LOWER}"), format!(":{lower}")),
        (format!("{LOWER}://"), format!("{lower}://")),
        (format!("\"{LOWER}\""), format!("\"{lower}\"")),
        (format!("\"{UPPER_APPNAME}\""), format!("\"{upper}_APPNAME\"")),
        (format!("{LOWER}\\"), format!("{lower}\\")),
        (format!("\"{CAMEL}\""), format!("\"{camel}\"")),
        (format!("\"{CAMEL} "), format!("\"{name} ")),
        (format!("/{CAMEL}/"), format!("/{camel}/")),
    ]
}

fn plist_rules(name: &str, camel: &str, lower: &str) -> Rules {
    let mac_dir = format!("/Applications/{CAMEL}.app/Contents/MacOS/");
    vec![
        (format!("{mac_dir}{LOWER}"), MAC_EXE_TOKEN.to_owned()),
        (mac_dir, MAC_DIR_TOKEN.to_owned()),
        (CAMEL.to_owned(), camel.to_owned()),
        (LOWER.to_owned(), lower.to_owned()),
        (
            MAC_EXE_TOKEN.to_owned(),
            format!("/Applications/{name}.app/Contents/MacOS/{LOWER}"),
        ),
        (
            MAC_DIR_TOKEN.to_owned(),
            format!("/Applications/{name}.app/Contents/MacOS/"),
        ),
    ]
}

const FEATURED_IMAGE_PREFIX: &str =
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAMgAAACGCAY";
const ABOUT_COPYRIGHT_OPEN: &str = "<div .about-copyright>";
const DIV_CLOSE: &str = "</div>";

fn replace_featured_image(text: &str, featured: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(FEATURED_IMAGE_PREFIX) {
        let after = &rest[at + FEATURED_IMAGE_PREFIX.len()..];
        let len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            .count();
        if len == 0 {
            out.push_str(&rest[..=at]);
            rest = &rest[at + 1..];
            continue;
        }
        out.push_str(&rest[..at]);
        out.push_str(featured);
        rest = &after[len..];
    }
    out.push_str(rest);
    out
}

fn remove_license_links(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let markers = ["<div .about-links>", "agpl-3.0", "gitlab.com/hoptodesk/hoptodesk/", DIV_CLOSE];
    let found = lines.windows(markers.len()).position(|w| {
        w.iter()
            .zip(markers)
            .all(|(line, marker)| line.ends_with('\n') && line.contains(marker))
    });
    match found {
        Some(i) => {
            let mut out = lines[..i].concat();
            out.push_str(&lines[i + markers.len()..].concat());
            out
        }
        None => text.to_owned(),
    }
}

fn replace_about_copyright(text: &str, replacement: &str) -> String {
    let mut from = 0;
    while let Some(at) = text[from..].find(ABOUT_COPYRIGHT_OPEN).map(|i| i + from) {
        let body = at + ABOUT_COPYRIGHT_OPEN.len();
        if let Some(lt) = text[body..].find('<') {
            if text[body + lt..].starts_with(DIV_CLOSE) {
                let end = body + lt + DIV_CLOSE.len();
                return format!("{}{}{}", &text[..at], replacement, &text[end..]);
            }
        }
        from = at + 1;
    }
    text.to_owned()
}

fn move_license_to_file_properties(index_tis: &str, owner_name: &str) -> String {
    let owner_html = owner_name.replace('&', "&amp;");
    replace_about_copyright(
        &remove_license_links(index_tis),
        &format!("{ABOUT_COPYRIGHT_OPEN}Copyright &copy; {owner_html}.{DIV_CLOSE}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::{NoExpand, Regex};

    fn random_text(seed: &mut u64, pieces: &[&str]) -> String {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let count = 1 + next() % 12;
        (0..count)
            .map(|_| pieces[(next() % pieces.len() as u64) as usize])
            .collect()
    }

    #[test]
    fn featured_image_matches_the_regex_version() {
        let pattern = Regex::new(&format!("{}[A-Za-z0-9+/=]+", regex::escape(FEATURED_IMAGE_PREFIX))).unwrap();
        let pieces = [FEATURED_IMAGE_PREFIX, "AbC09+/=", "x", "\"", ")", " ", "data:image/png", "\n", "é"];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..50_000 {
            let text = random_text(&mut seed, &pieces);
            assert_eq!(
                replace_featured_image(&text, "NEW"),
                pattern.replace_all(&text, NoExpand("NEW")),
                "{:?}",
                text
            );
        }
    }

    #[test]
    fn license_move_matches_the_regex_version() {
        let links = Regex::new(
            r"(?m)^[^\n]*<div \.about-links>[^\n]*\n[^\n]*agpl-3\.0[^\n]*\n[^\n]*gitlab\.com/hoptodesk/hoptodesk/[^\n]*\n[^\n]*</div>[^\n]*\n",
        )
        .unwrap();
        let copyright = Regex::new(r"<div \.about-copyright>[^<]*</div>").unwrap();
        let old = |text: &str, owner: &str| {
            let owner_html = owner.replace('&', "&amp;");
            copyright
                .replacen(
                    &links.replacen(text, 1, ""),
                    1,
                    NoExpand(&format!("<div .about-copyright>Copyright &copy; {owner_html}.</div>")),
                )
                .into_owned()
        };
        let pieces = [
            "  <div .about-links>", "<a href=\"https://www.gnu.org/licenses/agpl-3.0\">AGPL</a>",
            "<a href=\"https://gitlab.com/hoptodesk/hoptodesk/\">source</a>", "</div>", "\n", "\n", "\r\n",
            "<div .about-copyright>", "Copyright 2026 Example", "<b>", " ", "x",
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..50_000 {
            let text = random_text(&mut seed, &pieces);
            assert_eq!(move_license_to_file_properties(&text, "A & B"), old(&text, "A & B"), "{:?}", text);
        }
        let about = "<div .about>\n  <div .about-links>\n    <a agpl-3.0/>\n    <a gitlab.com/hoptodesk/hoptodesk/ />\n  </div>\n  <div .about-copyright>Copyright HopToDesk</div>\n</div>\n";
        assert_eq!(
            move_license_to_file_properties(about, "A & B"),
            "<div .about>\n  <div .about-copyright>Copyright &copy; A &amp; B.</div>\n</div>\n"
        );
    }
}
