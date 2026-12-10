use serde_json::{json, value::Value};
use std::sync::OnceLock;

type Table = std::collections::HashMap<&'static str, &'static str>;

include!(concat!(env!("OUT_DIR"), "/lang/index.rs"));

#[cfg(test)]
mod ar;
#[cfg(test)]
mod be;
#[cfg(test)]
mod bg;
#[cfg(test)]
mod ca;
#[cfg(test)]
mod cn;
#[cfg(test)]
mod cs;
#[cfg(test)]
mod da;
#[cfg(test)]
mod de;
#[cfg(test)]
mod el;
#[cfg(test)]
mod en;
#[cfg(test)]
mod eo;
#[cfg(test)]
mod es;
#[cfg(test)]
mod et;
#[cfg(test)]
mod eu;
#[cfg(test)]
mod fa;
#[cfg(test)]
mod fr;
#[cfg(test)]
mod he;
#[cfg(test)]
mod hr;
#[cfg(test)]
mod hu;
#[cfg(test)]
mod id;
#[cfg(test)]
mod it;
#[cfg(test)]
mod ja;
#[cfg(test)]
mod ko;
#[cfg(test)]
mod kz;
#[cfg(test)]
mod lt;
#[cfg(test)]
mod lv;
#[cfg(test)]
mod nb;
#[cfg(test)]
mod nl;
#[cfg(test)]
mod pl;
#[cfg(test)]
mod ptbr;
#[cfg(test)]
mod ro;
#[cfg(test)]
mod ru;
#[cfg(test)]
mod sk;
#[cfg(test)]
mod sl;
#[cfg(test)]
mod sq;
#[cfg(test)]
mod sr;
#[cfg(test)]
mod sv;
#[cfg(test)]
mod th;
#[cfg(test)]
mod tr;
#[cfg(test)]
mod tw;
#[cfg(test)]
mod uk;
#[cfg(test)]
mod vi;
#[cfg(test)]
mod fi;


lazy_static::lazy_static! {
    pub static ref LANGS: Value =
        json!(vec![
            ("en", "English"),
            ("fr", "Français"),
            ("es", "Español"),
            ("it", "Italiano"),
            ("de", "Deutsch"),
            ("nl", "Nederlands"),
            ("pt", "Português (Brazil)"),
            ("ca", "Català"),
            ("eo", "Esperanto"),
            ("eu", "Euskara"),            
            ("cs", "Čeština"),
            ("hu", "Magyar"),
            ("da", "Dansk"),
            ("nb", "Norsk bokmål"),            
            ("sv", "Svenska"),
            ("fi", "Suomi"),            
            ("pl", "Polski"),
            ("lt", "Lietuvių"),
    		("lv", "Latviešu"),            
    		("et", "Eesti keel"),    		
            ("sr", "Srpski"),
            ("hr", "Hrvatski"),
            ("sq", "Shqip"),
            ("sk", "Slovenčina"),
            ("sl", "Slovenščina"),
            ("ro", "Română"),            			
            ("bg", "български"),
            ("be", "Беларуская"),            
            ("el", "Ελληνικά"),
            ("tr", "Türkçe"),
            ("ru", "Русский"),
            ("uk", "Українська"),
            ("kz", "Қазақ"),
            ("ar", "العربية"),
            ("he", "עברית"),
            ("fa", "فارسی"),
            ("id", "Indonesia"),
            ("ko", "한국어"),
            ("ja", "日本語"),
            ("zh-cn", "简体中文"),
            ("zh-tw", "繁體中文"),
            ("vi", "Tiếng Việt"),
            ("th", "ไทย"),			
        ]);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn translate(name: String) -> String {
    let locale = sys_locale::get_locale().unwrap_or_default().to_lowercase();
    translate_locale(name, &locale)
}

pub fn translate_locale(name: String, locale: &str) -> String {
    let mut lang = hbb_common::config::LocalConfig::get_option("lang").to_lowercase();
    if lang.is_empty() {
        // zh_CN on Linux, zh-Hans-CN on mac, zh_CN_#Hans on Android
        if locale.starts_with("zh") {
            let traditional = locale.contains("tw")
                || (!locale.contains("hans")
                    && ["hk", "mo", "hant"].iter().any(|x| locale.contains(x)));
            lang = (if traditional { "zh-tw" } else { "zh-cn" }).to_owned();
        }
    }
    if lang.is_empty() {
        lang = locale
            .split("-")
            .next()
            .map(|x| x.split("_").next().unwrap_or_default())
            .unwrap_or_default()
            .to_owned();
        if lang == "iw" {
            lang = "he".to_owned();
        } else if lang == "in" {
            lang = "id".to_owned();
        } else if lang == "no" || lang == "nn" {
            lang = "nb".to_owned();
        }
    }
    let lang = lang.to_lowercase();
    translate_lang(name, &lang)
}

fn translate_lang(name: String, lang: &str) -> String {
    if !hbb_common::brand::is_set() {
        return lookup(&name, lang).map(str::to_owned).unwrap_or(name);
    }
    if let Some(key) = branded_key(&name) {
        return lookup(key, lang)
            .map(|found| hbb_common::brand::lang(found.to_owned()))
            .unwrap_or(name);
    }
    if hbb_common::brand::mentions_default_name(&name) {
        return name;
    }
    lookup(&name, lang)
        .map(|found| hbb_common::brand::lang(found.to_owned()))
        .unwrap_or(name)
}

fn branded_key(name: &str) -> Option<&'static str> {
    static KEYS: std::sync::OnceLock<std::collections::HashMap<String, &'static str>> =
        std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = std::collections::HashMap::new();
        for key in all_keys() {
            let branded = hbb_common::brand::lang(key.to_string());
            if branded != *key {
                keys.insert(branded, *key);
            }
        }
        keys
    })
    .get(name)
    .copied()
}

fn lookup(name: &str, lang: &str) -> Option<&'static str> {
    match table(lang).get(name) {
        Some(v) if !v.is_empty() => Some(*v),
        _ if lang != "en" => table("en").get(name).copied(),
        _ => None,
    }
}

fn unpack(packed: &[u8]) -> &'static str {
    use std::io::Read;
    let mut text = String::new();
    if flate2::read::DeflateDecoder::new(packed).read_to_string(&mut text).is_err() {
        text.clear();
    }
    Box::leak(text.into_boxed_str())
}

fn all_keys() -> &'static [&'static str] {
    static KEYS: OnceLock<Vec<&'static str>> = OnceLock::new();
    KEYS.get_or_init(|| unpack(PACKED_KEYS).split('\0').collect())
}

fn file_stem(lang: &str) -> &'static str {
    match lang {
        "fr" => "fr",
        "zh-cn" => "cn",
        "it" => "it",
        "zh-tw" => "tw",
        "de" => "de",
        "nb" => "nb",
        "nl" => "nl",
        "es" => "es",
        "et" => "et",
        "eu" => "eu",
        "hu" => "hu",
        "ru" => "ru",
        "eo" => "eo",
        "id" => "id",
        "ptbr" => "ptbr",
        "br" => "ptbr",
        "pt" => "ptbr",
        "tr" => "tr",
        "cs" => "cs",
        "da" => "da",
        "sk" => "sk",
        "vi" => "vi",
        "pl" => "pl",
        "ja" => "ja",
        "ko" => "ko",
        "kz" | "kk" => "kz",
        "uk" => "uk",
        "fa" => "fa",
        "fi" => "fi",
        "ca" => "ca",
        "el" => "el",
        "sv" => "sv",
        "sq" => "sq",
        "sr" => "sr",
        "th" => "th",
        "sl" => "sl",
        "ro" => "ro",
        "lt" => "lt",
        "lv" => "lv",
        "ar" => "ar",
        "bg" => "bg",
        "be" => "be",
        "he" => "he",
        "hr" => "hr",
        _ => "en",
    }
}

fn table(lang: &str) -> &'static Table {
    const UNLOADED: OnceLock<Table> = OnceLock::new();
    static TABLES: [OnceLock<Table>; LANG_COUNT] = [UNLOADED; LANG_COUNT];
    let stem = file_stem(lang);
    let index = PACKED_TABLES
        .iter()
        .position(|(name, _)| *name == stem)
        .unwrap_or_default();
    TABLES[index].get_or_init(|| {
        all_keys()
            .iter()
            .copied()
            .zip(unpack(PACKED_TABLES[index].1).split('\0'))
            .filter(|(_, value)| !value.is_empty())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_language_shows_an_internal_key_name() {
        let codes: Vec<String> = LANGS
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x.get(0).and_then(|c| c.as_str()).map(|c| c.to_owned()))
            .collect();
        assert!(codes.len() > 30);
        for code in &codes {
            for (&key, &english) in en::T.iter() {
                let internal_name = !key.contains(' ')
                    && key.to_lowercase() == key
                    && (key.contains('-') || key.contains('_'));
                if !internal_name || english.is_empty() {
                    continue;
                }
                assert_ne!(translate_lang(key.to_owned(), code), key, "{code} shows {key}");
            }
        }
    }

    fn source_tables() -> Vec<(&'static str, &'static Table)> {
        vec![
            ("ar", &*ar::T),
            ("be", &*be::T),
            ("bg", &*bg::T),
            ("ca", &*ca::T),
            ("cn", &*cn::T),
            ("cs", &*cs::T),
            ("da", &*da::T),
            ("de", &*de::T),
            ("el", &*el::T),
            ("en", &*en::T),
            ("eo", &*eo::T),
            ("es", &*es::T),
            ("et", &*et::T),
            ("eu", &*eu::T),
            ("fa", &*fa::T),
            ("fi", &*fi::T),
            ("fr", &*fr::T),
            ("he", &*he::T),
            ("hr", &*hr::T),
            ("hu", &*hu::T),
            ("id", &*id::T),
            ("it", &*it::T),
            ("ja", &*ja::T),
            ("ko", &*ko::T),
            ("kz", &*kz::T),
            ("lt", &*lt::T),
            ("lv", &*lv::T),
            ("nb", &*nb::T),
            ("nl", &*nl::T),
            ("pl", &*pl::T),
            ("ptbr", &*ptbr::T),
            ("ro", &*ro::T),
            ("ru", &*ru::T),
            ("sk", &*sk::T),
            ("sl", &*sl::T),
            ("sq", &*sq::T),
            ("sr", &*sr::T),
            ("sv", &*sv::T),
            ("th", &*th::T),
            ("tr", &*tr::T),
            ("tw", &*tw::T),
            ("uk", &*uk::T),
            ("vi", &*vi::T),
        ]
    }

    #[test]
    fn packed_tables_match_the_source_files() {
        let sources = source_tables();
        assert_eq!(sources.len(), LANG_COUNT);
        for (index, (stem, source)) in sources.iter().enumerate() {
            assert_eq!(PACKED_TABLES[index].0, *stem);
            let packed: Table = all_keys()
                .iter()
                .copied()
                .zip(unpack(PACKED_TABLES[index].1).split('\0'))
                .filter(|(_, value)| !value.is_empty())
                .collect();
            let filled = source.iter().filter(|(_, value)| !value.is_empty()).count();
            assert_eq!(packed.len(), filled, "{stem} entry count");
            for (key, value) in source.iter() {
                assert_eq!(packed.get(key).copied().unwrap_or(""), *value, "{stem} {key}");
            }
        }
    }

    #[test]
    fn every_language_code_opens_its_own_table() {
        for (stem, source) in source_tables() {
            let code = match stem {
                "cn" => "zh-cn",
                "tw" => "zh-tw",
                "ptbr" => "pt",
                other => other,
            };
            assert_eq!(file_stem(code), stem);
            for (key, value) in source.iter().filter(|(_, value)| !value.is_empty()) {
                assert_eq!(table(code).get(key), Some(value), "{code} {key}");
            }
        }
        assert_eq!(file_stem("kk"), "kz");
        assert_eq!(file_stem("xx"), "en");
    }
}
