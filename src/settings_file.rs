use hbb_common::{
    config::{option2bool, Config, DEFAULT_SETTINGS, OVERWRITE_SETTINGS},
    log,
    serde_json::{self, json, Map, Value},
};
use std::{collections::HashMap, net::IpAddr, path::Path};

pub const IPC_NAME: &str = "import-settings";
const FORMAT_KEY: &str = "hoptodesk_settings";
const FORMAT_VERSION: u64 = 1;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_ADDRESSES: usize = 500;

#[derive(Clone, Copy)]
enum Kind {
    Switch,
    Unattended,
    Choice(&'static [&'static str]),
    Days,
    Addresses,
}

const ALLOWED: &[(&str, Kind)] = &[
    ("enable-keyboard", Kind::Switch),
    ("allow-local-mouse-priority", Kind::Switch),
    ("enable-clipboard", Kind::Switch),
    ("enable-file-transfer", Kind::Switch),
    ("enable-remote-restart", Kind::Switch),
    ("enable-tunnel", Kind::Switch),
    ("enable-terminal", Kind::Switch),
    ("enable-usb-devices", Kind::Switch),
    ("enable-audio", Kind::Switch),
    ("direct-server", Kind::Switch),
    ("relay-443-only", Kind::Switch),
    ("allow-direct-connections", Kind::Switch),
    ("allow-sni", Kind::Switch),
    ("enable-lan-discovery", Kind::Switch),
    ("allow-remote-config-modification", Kind::Switch),
    ("unattended-access", Kind::Unattended),
    ("approve-mode", Kind::Choice(&["password", "click"])),
    (
        "verification-method",
        Kind::Choice(&[
            "use-temporary-password",
            "use-permanent-password",
            "use-both-passwords",
        ]),
    ),
    ("whitelist", Kind::Addresses),
    ("allow-auto-record-incoming", Kind::Switch),
    ("allow-new-otp-after-session", Kind::Switch),
    ("allow-lock-after-session", Kind::Switch),
    ("recording-retention-days", Kind::Days),
];

#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub values: Vec<(String, String)>,
    pub skipped: Vec<(String, &'static str)>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub applied: Vec<String>,
    pub skipped: Vec<(String, String)>,
}

pub fn is_allowed(key: &str) -> bool {
    kind_of(key).is_some()
}

fn kind_of(key: &str) -> Option<Kind> {
    ALLOWED.iter().find(|(k, _)| *k == key).map(|(_, kind)| *kind)
}

fn switch_text(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" | "true" | "on" | "1" => Some(true),
            "n" | "no" | "false" | "off" | "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => match n.as_u64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn normalize_addresses(value: &Value) -> Option<String> {
    let entries: Vec<String> = match value {
        Value::String(s) => s
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect(),
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                out.push(item.as_str()?.trim().to_owned());
            }
            out.retain(|e| !e.is_empty());
            out
        }
        _ => return None,
    };
    if entries.len() > MAX_ADDRESSES || !entries.iter().all(|e| is_address(e)) {
        return None;
    }
    Some(entries.join(","))
}

fn is_address(entry: &str) -> bool {
    let (ip, bits) = match entry.split_once('/') {
        Some((ip, bits)) => (ip, Some(bits)),
        None => (entry, None),
    };
    let Ok(ip) = ip.parse::<IpAddr>() else {
        return false;
    };
    let max = if ip.is_ipv4() { 32 } else { 128 };
    match bits {
        None => true,
        Some(bits) => bits.parse::<u8>().map_or(false, |b| b >= 1 && b <= max),
    }
}

fn normalize(kind: Kind, value: &Value) -> Option<String> {
    if value.as_str().map_or(false, |s| s.trim().is_empty()) || value.is_null() {
        return Some(String::new());
    }
    match kind {
        Kind::Switch => switch_text(value).map(|on| if on { "Y" } else { "N" }.to_owned()),
        Kind::Unattended => switch_text(value).map(|on| if on { "true" } else { "" }.to_owned()),
        Kind::Choice(choices) => {
            let s = value.as_str()?.trim();
            if s == "both" {
                return Some(String::new());
            }
            choices.contains(&s).then(|| s.to_owned())
        }
        Kind::Days => {
            let days = match value {
                Value::Number(n) => n.as_u64()?,
                Value::String(s) => s.trim().parse::<u64>().ok()?,
                _ => return None,
            };
            (days <= 3650).then(|| if days == 0 { String::new() } else { days.to_string() })
        }
        Kind::Addresses => normalize_addresses(value),
    }
}

pub fn parse(text: &str) -> Result<Parsed, String> {
    let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| hbb_common::brand::text("This is not a HopToDesk settings file.").into_owned())?;
    let version = root.get(FORMAT_KEY).and_then(Value::as_u64);
    let settings = root.get("settings").and_then(Value::as_object);
    let (Some(version), Some(settings)) = (version, settings) else {
        return Err(hbb_common::brand::text("This is not a HopToDesk settings file.").into_owned());
    };
    if version > FORMAT_VERSION {
        return Err(hbb_common::brand::text("This settings file needs a newer version of HopToDesk.").into_owned());
    }
    let mut parsed = Parsed::default();
    for (key, value) in settings {
        match kind_of(key) {
            None => parsed.skipped.push((key.clone(), "not allowed in a settings file")),
            Some(kind) => match normalize(kind, value) {
                Some(v) => parsed.values.push((key.clone(), v)),
                None => parsed.skipped.push((key.clone(), "value not valid")),
            },
        }
    }
    Ok(parsed)
}

pub fn make_settings_path_absolute(args: &mut [String]) {
    let Some(i) = args.iter().position(|a| a == "--settings-file") else {
        return;
    };
    let Some(value) = args.get_mut(i + 1) else {
        return;
    };
    let path = Path::new(value.as_str());
    if path.is_relative() {
        if let Ok(dir) = std::env::current_dir() {
            *value = dir.join(path).to_string_lossy().to_string();
        }
    }
}

pub fn file_text_from_value(value: &Value) -> String {
    if value.get(FORMAT_KEY).is_some() {
        value.to_string()
    } else {
        json!({ FORMAT_KEY: FORMAT_VERSION, "settings": value }).to_string()
    }
}

pub fn read_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("Cannot read {}: {}", path.display(), e))?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(hbb_common::brand::text("This is not a HopToDesk settings file.").into_owned());
    }
    std::fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {}", path.display(), e))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn locked_by_build(key: &str) -> bool {
    !crate::device_link::pins_setting(key) && OVERWRITE_SETTINGS.read().unwrap().contains_key(key)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const SET_BY_ADMIN: &str = "set by the administrator of this device";

fn locked_reason(key: &str, value: &str) -> Option<&'static str> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if crate::device_link::pins_setting(key) {
        return (Config::get_option(key) != value).then_some(SET_BY_ADMIN);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = value;
    if OVERWRITE_SETTINGS.read().unwrap().contains_key(key) {
        Some("locked by this app's build")
    } else if crate::dashboard::is_option_forced(key) {
        Some("set by a dashboard policy")
    } else {
        None
    }
}

pub fn apply_in_service(text: &str) -> Report {
    let parsed = match parse(text) {
        Ok(p) => p,
        Err(e) => {
            return Report {
                applied: vec![],
                skipped: vec![(String::new(), e)],
            }
        }
    };
    let mut report = Report {
        applied: vec![],
        skipped: parsed
            .skipped
            .into_iter()
            .map(|(k, r)| (k, r.to_owned()))
            .collect(),
    };
    for (key, value) in parsed.values {
        if let Some(reason) = locked_reason(&key, &value) {
            report.skipped.push((key, reason.to_owned()));
            continue;
        }
        let matches_default = DEFAULT_SETTINGS
            .read()
            .unwrap()
            .get(&key)
            .map_or(false, |d| *d == value);
        let stored = if matches_default { String::new() } else { value };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if crate::device_link::pins_setting(&key) {
            Config::set_stored_option(key.clone(), stored.clone());
        }
        Config::set_option(key.clone(), stored);
        report.applied.push(key);
    }
    log::info!(
        "Settings file applied: {} set, {} skipped",
        report.applied.len(),
        report.skipped.len()
    );
    report
}

pub fn report_to_json(report: &Report) -> String {
    json!({
        "applied": report.applied,
        "skipped": report
            .skipped
            .iter()
            .map(|(k, r)| json!({ "key": k, "reason": r }))
            .collect::<Vec<_>>(),
    })
    .to_string()
}

pub fn report_from_json(text: &str) -> Report {
    let v: Value = serde_json::from_str(text).unwrap_or_default();
    Report {
        applied: v["applied"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
        skipped: v["skipped"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| {
                        (
                            x["key"].as_str().unwrap_or_default().to_owned(),
                            x["reason"].as_str().unwrap_or_default().to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

pub fn export_json(options: &HashMap<String, String>) -> String {
    let mut settings = Map::new();
    for (key, kind) in ALLOWED {
        let raw = options.get(*key).cloned().unwrap_or_default();
        let value = match kind {
            Kind::Switch => Value::Bool(option2bool(key, &raw)),
            Kind::Unattended => Value::Bool(raw == "true"),
            Kind::Choice(_) => Value::String(if raw.is_empty() { "both".to_owned() } else { raw }),
            Kind::Days => Value::Number(raw.parse::<u64>().unwrap_or(0).into()),
            Kind::Addresses => Value::Array(
                raw.split(',')
                    .filter(|e| !e.trim().is_empty())
                    .map(|e| Value::String(e.trim().to_owned()))
                    .collect(),
            ),
        };
        settings.insert((*key).to_owned(), value);
    }
    let mut root = Map::new();
    root.insert(FORMAT_KEY.to_owned(), Value::Number(FORMAT_VERSION.into()));
    root.insert("settings".to_owned(), Value::Object(settings));
    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use super::*;
    use crate::ipc::{self, Data};
    use hbb_common::tokio;
    use std::path::PathBuf;

    #[tokio::main(flavor = "current_thread")]
    async fn service_options() -> Result<HashMap<String, String>, String> {
        let mut c = ipc::connect(1000, "")
            .await
            .map_err(|_| hbb_common::brand::text("HopToDesk is not running.").into_owned())?;
        c.send(&Data::Options(None)).await.map_err(|e| e.to_string())?;
        match c.next_timeout(2000).await {
            Ok(Some(Data::Options(Some(v)))) => Ok(v),
            _ => Err(hbb_common::brand::text("HopToDesk did not answer.").into_owned()),
        }
    }

    #[tokio::main(flavor = "current_thread")]
    async fn send_to_service(text: String) -> Result<Report, String> {
        let mut c = ipc::connect(1000, "")
            .await
            .map_err(|_| hbb_common::brand::text("HopToDesk is not running.").into_owned())?;
        c.send(&Data::Config((IPC_NAME.to_owned(), Some(text))))
            .await
            .map_err(|e| e.to_string())?;
        match c.next_timeout(5000).await {
            Ok(Some(Data::Config((name, Some(report))))) if name == IPC_NAME => {
                let report = report_from_json(&report);
                match report.skipped.iter().find(|(key, _)| key.is_empty()) {
                    Some((_, reason)) => Err(reason.clone()),
                    None => Ok(report),
                }
            }
            _ => Err(hbb_common::brand::text("HopToDesk did not answer. The installed app may be older than this one.").into_owned()),
        }
    }

    pub fn export_text() -> Result<String, String> {
        service_options().map(|o| export_json(&o))
    }

    pub fn export_to(path: &Path) -> Result<(), String> {
        let text = export_text()?;
        std::fs::write(path, text).map_err(|e| format!("Cannot write {}: {}", path.display(), e))
    }

    pub fn desktop_file(kind: &str) -> PathBuf {
        let dir = hbb_common::directories_next::UserDirs::new()
            .and_then(|u| {
                u.desktop_dir()
                    .map(|d| d.to_path_buf())
                    .or_else(|| Some(u.home_dir().to_path_buf()))
            })
            .unwrap_or_else(std::env::temp_dir);
        dir.join(format!(
            "{}-{}-{}.json",
            crate::get_app_name(),
            kind,
            hbb_common::chrono::Local::now().format("%Y%m%d-%H%M%S")
        ))
    }

    pub fn export_to_desktop() -> Result<PathBuf, String> {
        let path = desktop_file("settings");
        export_to(&path)?;
        Ok(path)
    }

    pub fn import_text(text: &str) -> Result<Report, String> {
        let parsed = parse(text)?;
        if parsed.values.is_empty() && parsed.skipped.is_empty() {
            return Err("The settings file is empty.".to_owned());
        }
        send_to_service(text.to_owned())
    }

    pub fn import_after_install(text: &str) -> Result<Report, String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            match send_to_service(text.to_owned()) {
                Ok(report) => return Ok(report),
                Err(e) if std::time::Instant::now() >= deadline => return Err(e),
                Err(_) => std::thread::sleep(std::time::Duration::from_secs(1)),
            }
        }
    }

    pub fn print_report(report: &Report) {
        println!("Applied {} settings.", report.applied.len());
        for (key, reason) in &report.skipped {
            println!("Skipped {}: {}", key, reason);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn store_for_root(text: &str) -> Result<(), String> {
        let parsed = parse(text)?;
        if parsed.values.is_empty() && parsed.skipped.is_empty() {
            return Err("The settings file is empty.".to_owned());
        }
        crate::device_link::store_settings(&parsed.values)?;
        crate::device_link::tell_the_root_service(IPC_NAME, text);
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn store_for_root(_text: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn cli_import(path: &str) -> i32 {
        let imported = read_file(Path::new(path)).and_then(|text| {
            store_for_root(&text)?;
            import_text(&text)
        });
        match imported {
            Ok(report) => {
                print_report(&report);
                0
            }
            Err(e) => {
                println!("{}", e);
                log::error!("Settings file not applied: {}", e);
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                crate::device_link::say_if_settings_are_stored();
                1
            }
        }
    }

    pub fn cli_export(path: &str) -> i32 {
        match export_to(Path::new(path)) {
            Ok(()) => {
                println!("Saved to {}", path);
                0
            }
            Err(e) => {
                println!("{}", e);
                1
            }
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use desktop::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_never_holds_identity_secrets_or_network() {
        let forbidden = [
            "id",
            "key",
            "salt",
            "permanent-password",
            "temporary-password",
            "default-connect-password",
            "custom-rendezvous-server",
            "api-server",
            "custom-api-url",
            "relay-server",
            "proxy-url",
            "proxy-username",
            "proxy-password",
            "stop-service",
            "allow-hide-cm",
            "hide-tray",
            "enable-easy-access",
            "account-access-only",
            "trusted-devices",
            "dashboard_user_id",
            "dashboard_device_id",
            "dashboard_account_name",
            "dashboard-device-key",
            "dashboard-log-token",
            "dashboard-api-url",
            "dashboard-ws-url",
            "dashboard-region-pinned",
            "last_enrolled_invite_code",
            "invite_code",
            "avatar-mint-secret",
            "2fa",
            "bot",
            "tamper-code-hash",
            "tamper-code-salt",
            "pending_quick_connect_token",
            "session-notes-enabled",
            "reg_recovery",
        ];
        for (key, _) in ALLOWED {
            assert!(!forbidden.contains(key), "{key} must not be in a settings file");
            assert!(!key.starts_with("policy-"), "{key} is a policy key");
            assert!(!key.starts_with("hide-"), "{key} hides the app");
            assert!(!key.contains("password"), "{key} looks like a secret");
            assert!(!crate::core_main::SERVICE_ONLY_OPTIONS.contains(key));
        }
    }

    #[test]
    fn parse_keeps_allowed_and_reports_the_rest() {
        let parsed = parse(
            r#"{"hoptodesk_settings":1,"settings":{
                "enable-file-transfer": false,
                "approve-mode": "click",
                "unattended-access": true,
                "whitelist": ["192.0.2.0/24", "2001:db8::1"],
                "recording-retention-days": "30",
                "permanent-password": "secret",
                "custom-rendezvous-server": "198.51.100.7",
                "verification-method": "anything"
            }}"#,
        )
        .unwrap();
        let get = |k: &str| {
            parsed
                .values
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("enable-file-transfer").as_deref(), Some("N"));
        assert_eq!(get("approve-mode").as_deref(), Some("click"));
        assert_eq!(get("unattended-access").as_deref(), Some("true"));
        assert_eq!(get("whitelist").as_deref(), Some("192.0.2.0/24,2001:db8::1"));
        assert_eq!(get("recording-retention-days").as_deref(), Some("30"));
        assert!(get("permanent-password").is_none());
        assert!(get("custom-rendezvous-server").is_none());
        let skipped: Vec<&str> = parsed.skipped.iter().map(|(k, _)| k.as_str()).collect();
        assert!(skipped.contains(&"permanent-password"));
        assert!(skipped.contains(&"custom-rendezvous-server"));
        assert!(skipped.contains(&"verification-method"));
    }

    #[test]
    fn parse_refuses_other_files() {
        assert!(parse("id = '100000001'").is_err());
        assert!(parse(r#"{"settings":{}}"#).is_err());
        assert!(parse(r#"{"hoptodesk_settings":2,"settings":{}}"#).is_err());
        assert!(parse(r#"{"hoptodesk_settings":1,"settings":{"whitelist":"not-an-ip"}}"#)
            .unwrap()
            .values
            .is_empty());
    }

    #[test]
    fn export_round_trips_through_parse() {
        let mut options = HashMap::new();
        options.insert("enable-clipboard".to_owned(), "N".to_owned());
        options.insert("approve-mode".to_owned(), "password".to_owned());
        options.insert("whitelist".to_owned(), "192.0.2.10,192.0.2.11".to_owned());
        options.insert("dashboard-device-key".to_owned(), "do-not-export".to_owned());
        let text = export_json(&options);
        assert!(!text.contains("do-not-export"));
        let parsed = parse(&text).unwrap();
        assert!(parsed.skipped.is_empty());
        assert_eq!(parsed.values.len(), ALLOWED.len());
        let get = |k: &str| parsed.values.iter().find(|(key, _)| key == k).unwrap().1.clone();
        assert_eq!(get("enable-clipboard"), "N");
        assert_eq!(get("enable-keyboard"), "Y");
        assert_eq!(get("approve-mode"), "password");
        assert_eq!(get("verification-method"), "");
        assert_eq!(get("whitelist"), "192.0.2.10,192.0.2.11");
    }
}
