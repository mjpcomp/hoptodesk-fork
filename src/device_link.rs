use hbb_common::config::{Config, Config2, OVERWRITE_SETTINGS};
use crate::platform::{runs_as_root, writable_only_by};
use hbb_common::{log, tokio};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const FILE_NAME: &str = "device-settings.toml";
const MAX_FILE_BYTES: u64 = 16 * 1024;
const ROOT: u32 = 0;
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceLink {
    pub account: String,
    pub api_url: String,
    pub ws_url: String,
    pub device_id: String,
    pub enrolled_at: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct DeviceFile {
    link: Option<DeviceLink>,
    permanent_password: Option<String>,
    unreadable_password: Option<String>,
    settings: BTreeMap<String, String>,
}

static LOGIN_SCREEN_UID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(ROOT);

#[cfg(target_os = "linux")]
pub fn set_login_screen_uid(uid: Option<u32>) {
    LOGIN_SCREEN_UID.store(uid.unwrap_or(ROOT), std::sync::atomic::Ordering::Relaxed);
}

const SETTINGS_SECTION: &str = "[settings]";
const PASSWORD_FIELD: &str = "permanent_password";
const SECRET_VERSION: &str = "00";

hbb_common::lazy_static::lazy_static! {
    static ref PINNED: RwLock<Option<DeviceLink>> = Default::default();
    static ref PINNED_SETTINGS: RwLock<Vec<String>> = Default::default();
}

static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TURNED_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static UNREADABLE_PASSWORD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CONFIRMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OPEN_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const PINNED_OPTIONS: [&str; 4] = [
    "dashboard_user_id",
    "dashboard-api-url",
    "dashboard-ws-url",
    "dashboard-region-pinned",
];
const ROOT_KEPT_OPTIONS: [&str; 5] = [
    "dashboard-device-key",
    "dashboard-log-token",
    "dashboard_device_id",
    "invite_code",
    "last_enrolled_invite_code",
];

#[derive(Debug, PartialEq)]
enum Stored {
    Missing,
    Refused,
    Link(DeviceLink),
    SettingsOnly,
}

fn has_unsafe_text(value: &str) -> bool {
    value.chars().any(|c| c == '"' || c == '\\' || c.is_control())
}

fn pairs_of<'a>(lines: impl Iterator<Item = &'a str>) -> Option<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for line in lines.map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (name, value) = line.split_once('=')?;
        let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
        if has_unsafe_text(value) {
            return None;
        }
        pairs.push((name.trim().to_owned(), value.to_owned()));
    }
    Some(pairs)
}

impl DeviceFile {
    #[cfg(test)]
    fn with_link(link: DeviceLink) -> Self {
        Self { link: Some(link), ..Default::default() }
    }

    fn is_empty(&self) -> bool {
        self.link.is_none()
            && self.permanent_password.is_none()
            && self.unreadable_password.is_none()
            && self.settings.is_empty()
    }

    fn to_text(&self) -> Option<String> {
        let mut text = match &self.link {
            Some(link) => link.to_text()?,
            None => String::new(),
        };
        if let Some(password) = &self.permanent_password {
            let secret = hbb_common::password_security::encrypt_str_or_original(
                password,
                SECRET_VERSION,
                hbb_common::config::ENCRYPT_MAX_LEN,
            );
            if secret.is_empty() || has_unsafe_text(&secret) {
                return None;
            }
            text.push_str(&format!("{PASSWORD_FIELD} = \"{secret}\"\n"));
        } else if let Some(secret) = &self.unreadable_password {
            text.push_str(&format!("{PASSWORD_FIELD} = \"{secret}\"\n"));
        }
        if !self.settings.is_empty() {
            text.push_str(&format!("\n{SETTINGS_SECTION}\n"));
            for (name, value) in &self.settings {
                if has_unsafe_text(name) || has_unsafe_text(value) || name.contains('=') {
                    return None;
                }
                text.push_str(&format!("{name} = \"{value}\"\n"));
            }
        }
        Some(text)
    }

    fn from_text(text: &str) -> Option<Self> {
        let mut head = Vec::new();
        let mut tail = Vec::new();
        let mut in_settings = false;
        for line in text.lines() {
            if line.trim() == SETTINGS_SECTION {
                in_settings = true;
            } else if in_settings {
                tail.push(line);
            } else {
                head.push(line);
            }
        }
        let head = pairs_of(head.into_iter())?;
        let link = DeviceLink::from_pairs(&head);
        let names_a_link = !(link.account.is_empty() && link.api_url.is_empty() && link.ws_url.is_empty());
        if names_a_link && !link.is_valid() {
            return None;
        }
        let mut permanent_password = None;
        let mut unreadable_password = None;
        if let Some((_, value)) = head.iter().find(|(name, value)| name == PASSWORD_FIELD && !value.is_empty()) {
            let (password, decrypted, _) =
                hbb_common::password_security::decrypt_str_or_original(value, SECRET_VERSION);
            if !decrypted && value.starts_with(SECRET_VERSION) {
                unreadable_password = Some(value.clone());
            } else {
                permanent_password = Some(password);
            }
        }
        let settings = pairs_of(tail.into_iter())?
            .into_iter()
            .filter(|(name, _)| crate::settings_file::is_allowed(name))
            .collect();
        Some(Self { link: names_a_link.then_some(link), permanent_password, unreadable_password, settings })
    }
}

impl DeviceLink {
    fn is_valid(&self) -> bool {
        !self.account.trim().is_empty()
            && !self.account.starts_with("DASH-")
            && is_address(&self.api_url, "https://")
            && is_address(&self.ws_url, "wss://")
    }

    fn fields(&self) -> [(&'static str, &String); 5] {
        [
            ("account", &self.account),
            ("api_url", &self.api_url),
            ("ws_url", &self.ws_url),
            ("device_id", &self.device_id),
            ("enrolled_at", &self.enrolled_at),
        ]
    }

    fn to_text(&self) -> Option<String> {
        let mut text = String::new();
        for (name, value) in self.fields() {
            if has_unsafe_text(value) {
                return None;
            }
            text.push_str(&format!("{name} = \"{value}\"\n"));
        }
        Some(text)
    }

    fn from_pairs(pairs: &[(String, String)]) -> Self {
        let mut link = Self::default();
        for (name, value) in pairs {
            match name.as_str() {
                "account" => link.account = value.clone(),
                "api_url" => link.api_url = value.clone(),
                "ws_url" => link.ws_url = value.clone(),
                "device_id" => link.device_id = value.clone(),
                "enrolled_at" => link.enrolled_at = value.clone(),
                _ => {}
            }
        }
        link
    }

    fn options(&self) -> [(&'static str, String); 4] {
        [
            ("dashboard_user_id", self.account.clone()),
            ("dashboard-api-url", self.api_url.clone()),
            ("dashboard-ws-url", self.ws_url.clone()),
            ("dashboard-region-pinned", "Y".to_owned()),
        ]
    }
}

fn is_address(value: &str, scheme: &str) -> bool {
    value
        .strip_prefix(scheme)
        .map_or(false, |rest| {
            !rest.is_empty() && rest.len() < 512 && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
        })
}

#[cfg(target_os = "linux")]
pub fn path() -> PathBuf {
    PathBuf::from(format!("/etc/{}", crate::get_app_name_lower())).join(FILE_NAME)
}

#[cfg(target_os = "macos")]
pub fn folder() -> PathBuf {
    PathBuf::from("/Library/Application Support").join(crate::get_app_name())
}

#[cfg(target_os = "macos")]
pub fn path() -> PathBuf {
    crate::shared_mac::own_settings_folder().unwrap_or_else(folder).join(FILE_NAME)
}

#[cfg(target_os = "macos")]
pub fn prepare_shared_mac_file(own_folder: &Path, password: Option<&str>, new_identity: bool) -> Result<(), String> {
    if !password.map_or(true, usable_password) {
        return Err("this password is too long".to_owned());
    }
    let file = own_folder.join(FILE_NAME);
    let mut content = if new_identity {
        let admin_file = folder().join(FILE_NAME);
        if stored_at(&admin_file, ROOT) == Stored::Refused {
            return Err(format!("{} is not valid. Fix or remove it first", admin_file.display()));
        }
        let settings = read_file_at(&admin_file, ROOT).map(|admin| admin.settings).unwrap_or_default();
        DeviceFile { settings, ..Default::default() }
    } else {
        match stored_at(&file, ROOT) {
            Stored::Missing => DeviceFile::default(),
            _ => read_file_at(&file, ROOT).ok_or_else(|| format!("{} is not valid. Remove it first", file.display()))?,
        }
    };
    if let Some(password) = password {
        content.unreadable_password = None;
        content.permanent_password = Some(password.to_owned());
    }
    write_file_at(&file, &content).map_err(|e| format!("{}: {}", file.display(), e))?;
    if read_file_at(&file, ROOT).as_ref() != Some(&content) {
        return Err(format!("{} could not be read back", file.display()));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn link_stored_in(own_folder: &Path) -> bool {
    matches!(stored_at(&own_folder.join(FILE_NAME), ROOT), Stored::Link(_))
}

fn stored_at(path: &Path, owner: u32) -> Stored {
    if std::fs::symlink_metadata(path).is_err() {
        return Stored::Missing;
    }
    match read_file_at(path, owner) {
        None => Stored::Refused,
        Some(DeviceFile { link: Some(link), .. }) => Stored::Link(link),
        Some(_) => Stored::SettingsOnly,
    }
}

#[cfg(test)]
fn read_at(path: &Path, owner: u32) -> Option<DeviceLink> {
    read_file_at(path, owner)?.link
}

fn read_file_at(path: &Path, owner: u32) -> Option<DeviceFile> {
    let dir = std::fs::symlink_metadata(path.parent()?).ok()?;
    if !dir.is_dir() || !writable_only_by(&dir, owner) {
        return None;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(hbb_common::libc::O_NOFOLLOW | hbb_common::libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !writable_only_by(&meta, owner) || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_FILE_BYTES).read_to_string(&mut text).ok()?;
    DeviceFile::from_text(&text)
}

fn write_at(path: &Path, link: &DeviceLink) -> std::io::Result<()> {
    let owner = unsafe { hbb_common::libc::geteuid() };
    let mut file = if std::fs::symlink_metadata(path).is_err() {
        DeviceFile::default()
    } else {
        read_file_at(path, owner)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "the file is not valid".to_owned()))?
    };
    file.link = Some(link.clone());
    write_file_at(path, &file)
}

fn write_file_at(path: &Path, content: &DeviceFile) -> std::io::Result<()> {
    let invalid = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, why.to_owned());
    let dir = path.parent().ok_or_else(|| invalid("no folder"))?;
    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::DirBuilder::new().mode(0o755).create(dir)?;
    }
    let text = content
        .to_text()
        .ok_or_else(|| invalid("a value is too long or holds a quote or a control character"))?;
    hbb_common::fs::replace_file(path, text.as_bytes(), 0o600)
}

pub fn pin_for_root() {
    if !runs_as_root() {
        return;
    }
    if std::fs::symlink_metadata(path()).is_err() {
        return;
    }
    match read_file_at(&path(), ROOT) {
        None => {
            REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
            OVERWRITE_SETTINGS
                .write()
                .unwrap()
                .insert("dashboard_user_id".to_owned(), String::new());
            Config::pin_permanent_password(Some(String::new()));
        }
        Some(file) => {
            if let Some(link) = file.link.clone() {
                pin(link);
            }
            pin_settings(&file);
        }
    }
}

fn pin_settings(file: &DeviceFile) {
    {
        let mut pinned = OVERWRITE_SETTINGS.write().unwrap();
        let mut names = PINNED_SETTINGS.write().unwrap();
        for name in names.drain(..) {
            pinned.remove(&name);
        }
        for (name, value) in &file.settings {
            if pinned.contains_key(name) {
                continue;
            }
            pinned.insert(name.clone(), value.clone());
            names.push(name.clone());
        }
    }
    UNREADABLE_PASSWORD.store(file.unreadable_password.is_some(), std::sync::atomic::Ordering::Relaxed);
    if file.unreadable_password.is_some() {
        Config::pin_permanent_password(Some(String::new()));
    } else {
        Config::pin_permanent_password(file.permanent_password.clone());
    }
}

pub fn pins_setting(name: &str) -> bool {
    PINNED_SETTINGS.read().unwrap().iter().any(|pinned| pinned == name)
}

pub fn refresh_settings() {
    if !runs_as_root() {
        return;
    }
    let before = Config::get_permanent_password();
    repin();
    if Config::get_permanent_password() != before {
        Config::clear_trusted_devices();
    }
}

fn repin() {
    if std::fs::symlink_metadata(path()).is_err() {
        pin_settings(&DeviceFile::default());
    } else if let Some(file) = read_file_at(&path(), ROOT) {
        pin_settings(&file);
    }
}

pub fn is_login_screen_account(peer_uid: Option<u32>) -> bool {
    let Some(uid) = peer_uid.filter(|uid| *uid != ROOT) else {
        return false;
    };
    runs_as_root() && LOGIN_SCREEN_UID.load(std::sync::atomic::Ordering::Relaxed) == uid
}

pub fn with_admin_settings(config: Config, options: &mut HashMap<String, String>) -> Config {
    refresh_settings();
    {
        let pinned = OVERWRITE_SETTINGS.read().unwrap();
        for name in PINNED_SETTINGS.read().unwrap().iter() {
            if let Some(value) = pinned.get(name) {
                options.insert(name.clone(), value.clone());
            }
        }
    }
    if Config::permanent_password_is_pinned() {
        config.with_permanent_password(&Config::get_permanent_password())
    } else {
        config
    }
}

fn keep_keys<'a>(
    incoming: &mut HashMap<String, String>,
    current: &HashMap<String, String>,
    keys: impl Iterator<Item = &'a str>,
) {
    for key in keys {
        match current.get(key) {
            Some(value) => incoming.insert(key.to_owned(), value.clone()),
            None => incoming.remove(key),
        };
    }
}

pub fn keep_root_settings(incoming: &mut HashMap<String, String>, current: &HashMap<String, String>) {
    keep_keys(incoming, current, PINNED_SETTINGS.read().unwrap().iter().map(String::as_str));
}

pub fn say_if_settings_are_stored() {
    if runs_as_root() && !PINNED_SETTINGS.read().unwrap().is_empty() {
        println!("The settings are saved in {} and apply at the login screen", path().display());
    }
}

pub fn usable_password(password: &str) -> bool {
    password.len() <= hbb_common::config::ENCRYPT_MAX_LEN
        && !hbb_common::password_security::decrypt_str_or_original(password, SECRET_VERSION).1
}

fn update(change: impl FnOnce(&mut DeviceFile)) -> Result<(), String> {
    update_from(false, change)
}

fn update_from(replace_refused: bool, change: impl FnOnce(&mut DeviceFile)) -> Result<(), String> {
    let file = path();
    let mut content = if std::fs::symlink_metadata(&file).is_err() {
        DeviceFile::default()
    } else if replace_refused && stored_at(&file, ROOT) == Stored::Refused {
        std::fs::remove_file(&file).map_err(|e| format!("Could not remove {}: {e}", file.display()))?;
        DeviceFile::default()
    } else {
        read_file_at(&file, ROOT).ok_or_else(|| {
            format!(
                "{} is not used: it or its folder is not owned by root alone, or its content is not valid. Fix or remove it first",
                file.display()
            )
        })?
    };
    change(&mut content);
    if content.is_empty() {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Could not remove {}: {e}", file.display()))
            }
            _ => Ok(()),
        };
    }
    write_file_at(&file, &content).map_err(|e| format!("Could not write {}: {e}", file.display()))?;
    if read_file_at(&file, ROOT).as_ref() != Some(&content) {
        return Err(format!(
            "{} or its folder is not owned by root alone, so it is not used",
            file.display()
        ));
    }
    Ok(())
}

pub fn store_password(password: &str) -> Result<(), String> {
    keep_password(password)?;
    tell_the_root_service("permanent-password", password);
    Ok(())
}

pub fn keep_password(password: &str) -> Result<(), String> {
    if !runs_as_root() {
        return Ok(());
    }
    if !password.is_empty() && !usable_password(password) {
        return Err("This password is too long to store for the login screen".to_owned());
    }
    update(|file| {
        file.unreadable_password = None;
        file.permanent_password = (!password.is_empty()).then(|| password.to_owned());
    })?;
    Config::pin_permanent_password(None);
    Config::set_permanent_password(password);
    repin();
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
pub async fn tell_the_root_service(name: &str, value: &str) {
    if !runs_as_root() || cfg!(not(target_os = "linux")) {
        return;
    }
    let Ok(mut service) = crate::ipc::connect(1000, crate::POSTFIX_SERVICE).await else {
        return;
    };
    if service.send(&crate::ipc::Data::Config((name.to_owned(), Some(value.to_owned())))).await.is_ok()
        && service.send(&crate::ipc::Data::ClickTime(0)).await.is_ok()
    {
        service.next_timeout(3000).await.ok();
    }
}

pub fn store_settings(values: &[(String, String)]) -> Result<(), String> {
    if !runs_as_root() {
        return Ok(());
    }
    let values: Vec<(String, String)> = values
        .iter()
        .filter(|(name, _)| !crate::settings_file::locked_by_build(name))
        .cloned()
        .collect();
    update(|file| merge_settings(file, &values))?;
    repin();
    Ok(())
}

fn merge_settings(file: &mut DeviceFile, values: &[(String, String)]) {
    for (name, value) in values {
        if !crate::settings_file::is_allowed(name) {
            continue;
        }
        if value.is_empty() {
            file.settings.remove(name);
        } else {
            file.settings.insert(name.clone(), value.clone());
        }
    }
}

fn pin(link: DeviceLink) {
    {
        let mut pinned = OVERWRITE_SETTINGS.write().unwrap();
        for (key, value) in link.options() {
            pinned.insert(key.to_owned(), value);
        }
    }
    *PINNED.write().unwrap() = Some(link);
}

fn unpin() {
    let mut pinned = OVERWRITE_SETTINGS.write().unwrap();
    for key in PINNED_OPTIONS {
        pinned.remove(key);
    }
    *PINNED.write().unwrap() = None;
}

pub fn log_state() {
    if UNREADABLE_PASSWORD.load(std::sync::atomic::Ordering::Relaxed) {
        log::error!(
            "The password in {} was stored on another device and cannot be read here. No permanent password is used in root contexts until an admin runs --password again",
            path().display()
        );
    }
    if REFUSED.load(std::sync::atomic::Ordering::Relaxed) {
        log::error!(
            "{} is not used: it or its folder is not owned by root alone, or its content is not valid. The dashboard link is off for root until an admin runs --enroll or --unenroll",
            path().display()
        );
    } else if let Some(link) = pinned() {
        log::info!("Dashboard link comes from {}, enrolled {}", path().display(), link.enrolled_at);
    }
}

pub fn manages_link() -> bool {
    pinned().is_some()
        || REFUSED.load(std::sync::atomic::Ordering::Relaxed)
        || TURNED_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn keep_root_values(incoming: &mut HashMap<String, String>, current: &HashMap<String, String>) {
    if !manages_link() {
        return;
    }
    keep_keys(incoming, current, PINNED_OPTIONS.iter().chain(ROOT_KEPT_OPTIONS.iter()).copied());
}

pub fn follow_region(api_url: &str, ws_url: &str) {
    let Some(mut link) = pinned() else {
        return;
    };
    if !runs_as_root() || (link.api_url == api_url && link.ws_url == ws_url) {
        return;
    }
    link.api_url = api_url.to_owned();
    link.ws_url = ws_url.to_owned();
    if !link.is_valid() {
        return;
    }
    match write_at(&path(), &link) {
        Ok(()) => {
            log::info!("Dashboard region changed, stored in {}", path().display());
            pin(link);
        }
        Err(e) => log::error!("Could not store the new dashboard region in {}: {}", path().display(), e),
    }
}

pub fn pinned() -> Option<DeviceLink> {
    PINNED.read().unwrap().clone()
}

fn confirms(link: &DeviceLink, reply: &hbb_common::serde_json::Value) -> bool {
    !link.device_id.is_empty()
        && reply["dashboard_user_id"].as_str() == Some(link.account.as_str())
        && reply["device_id"].as_str() == Some(link.device_id.as_str())
}

pub fn forget_confirmation() {
    CONFIRMED.store(false, std::sync::atomic::Ordering::Relaxed);
    OPEN_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
}

pub fn confirm_registration(reply: &hbb_common::serde_json::Value) {
    let Some(link) = pinned() else {
        return;
    };
    let confirmed = confirms(&link, reply);
    CONFIRMED.store(confirmed, std::sync::atomic::Ordering::Relaxed);
    if !confirmed {
        log::warn!(
            "Dashboard: the sign-in answer does not name the account and device ID in {}, login-screen tools stay off",
            path().display()
        );
    }
}

struct LoginScreenGate {
    as_root: bool,
    enrolled: bool,
    turned_off: bool,
    file_matches: bool,
    id_matches: bool,
    confirmed: bool,
}

fn gate_refusal(gate: &LoginScreenGate, enroll_command: &str) -> Option<String> {
    let closed = "Not available while no user is logged in";
    let reason = if !gate.as_root {
        return Some(closed.to_owned());
    } else if !gate.enrolled {
        format!("An administrator can turn this on with: sudo {enroll_command} --enroll")
    } else if gate.turned_off {
        "The dashboard refused the administrator's link: run --enroll again".to_owned()
    } else if !gate.file_matches {
        "The administrator's link file is missing or changed: run --enroll again".to_owned()
    } else if !gate.id_matches {
        "This device's ID is not the ID an administrator enrolled: run --enroll again".to_owned()
    } else if !gate.confirmed {
        "The dashboard has not accepted this device's sign-in yet".to_owned()
    } else {
        return None;
    };
    Some(format!("{closed}. {reason}"))
}

fn enroll_command() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(exe) = std::env::current_exe() {
        return exe.display().to_string();
    }
    crate::get_app_name_lower()
}

pub fn login_screen_tools_refusal() -> Option<String> {
    let link = pinned();
    let file_matches = link.as_ref().map_or(false, |link| match stored_at(&path(), ROOT) {
        Stored::Link(stored) => {
            stored.account == link.account
                && stored.api_url == link.api_url
                && stored.ws_url == link.ws_url
                && stored.device_id == link.device_id
        }
        _ => false,
    });
    let gate = LoginScreenGate {
        as_root: runs_as_root(),
        enrolled: link.is_some(),
        turned_off: TURNED_OFF.load(std::sync::atomic::Ordering::Relaxed),
        file_matches,
        id_matches: link.as_ref().map_or(false, |link| !link.device_id.is_empty() && link.device_id == Config::get_id()),
        confirmed: CONFIRMED.load(std::sync::atomic::Ordering::Relaxed),
    };
    let refusal = gate_refusal(&gate, &enroll_command());
    if refusal.is_none() && !OPEN_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log::info!("Dashboard tools at the login screen are allowed by the administrator's link in {}", path().display());
    }
    refusal
}

pub fn turn_off(reason: &str) -> bool {
    if pinned().is_none() {
        return false;
    }
    TURNED_OFF.store(true, std::sync::atomic::Ordering::Relaxed);
    log::error!(
        "Dashboard: {}. The link in {} is off in this process. An admin should run --enroll or --unenroll",
        reason,
        path().display()
    );
    OVERWRITE_SETTINGS
        .write()
        .unwrap()
        .insert("dashboard_user_id".to_owned(), String::new());
    true
}

pub fn overlay(options: &mut HashMap<String, String>) {
    if REFUSED.load(std::sync::atomic::Ordering::Relaxed) || TURNED_OFF.load(std::sync::atomic::Ordering::Relaxed) {
        options.remove("dashboard_user_id");
        return;
    }
    if pinned().is_none() {
        return;
    }
    match stored_at(&path(), ROOT) {
        Stored::Link(link) => {
            for (key, value) in link.options() {
                options.insert(key.to_owned(), value);
            }
        }
        Stored::Missing | Stored::Refused | Stored::SettingsOnly => {
            options.remove("dashboard_user_id");
        }
    }
}

fn is_invite_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 128
        && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn addresses_of(dashboard: &str) -> Option<(String, String)> {
    let host = dashboard.trim().trim_end_matches('/').strip_prefix("https://")?;
    if host.is_empty() || host.contains('/') || !is_address(&format!("https://{host}"), "https://") {
        return None;
    }
    Some((format!("https://{host}/api"), format!("wss://{host}/socket.io/")))
}

fn region_of(reply: &hbb_common::serde_json::Value) -> Option<(String, String)> {
    let region = &reply["dashboard_region"];
    let (api, ws) = (region["api"].as_str()?, region["ws"].as_str()?);
    (is_address(api, "https://") && is_address(ws, "wss://")).then(|| (api.to_owned(), ws.to_owned()))
}

#[cfg(target_os = "linux")]
fn runs_inside_the_service() -> bool {
    let unit = format!("/{}.service", crate::get_app_name_lower());
    std::fs::read_to_string("/proc/self/cgroup").map_or(false, |groups| {
        groups.lines().any(|line| line.ends_with(&unit) || line.contains(&format!("{unit}/")))
    })
}

fn may_restart_the_service() -> bool {
    if !home_is_roots() {
        println!("Run this command with root's own home folder, for example with: sudo -H");
        return false;
    }
    #[cfg(target_os = "linux")]
    if runs_inside_the_service() {
        println!("Run this command from a console or over SSH, not from a session of this app: it restarts the service");
        return false;
    }
    true
}

pub fn keep_going_after_signals() {
    for signal in [hbb_common::libc::SIGHUP, hbb_common::libc::SIGINT, hbb_common::libc::SIGTERM] {
        unsafe { hbb_common::libc::signal(signal, hbb_common::libc::SIG_IGN) };
    }
}

#[cfg(target_os = "macos")]
fn with_service_stopped<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if crate::shared_mac::still_on() {
        keep_going_after_signals();
        return crate::shared_mac::with_host_stopped(|| {
            Config2::reload_from_disk();
            crate::dashboard::take_over_link();
            work()
        });
    }
    Config2::reload_from_disk();
    crate::dashboard::take_over_link();
    let done = work();
    crate::platform::restart_login_window_host();
    done
}

#[cfg(target_os = "macos")]
fn take_login_window_identity() {
    Config2::reload_from_disk();
    match crate::platform::prelogin_identity_dir() {
        Some(dir) if crate::platform::mirror_identity_from(&dir) => {
            println!("Using the ID the login window copies from {}", dir.display());
        }
        _ => println!("No user on this Mac holds an ID yet, using the login window's own ID"),
    }
    Config::set_option("dashboard-log-token".to_owned(), String::new());
}

#[cfg(target_os = "linux")]
fn with_service_stopped<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    keep_going_after_signals();
    let was_active = crate::platform::is_service_active();
    if was_active {
        service("stop")?;
    }
    Config2::reload_from_disk();
    crate::dashboard::take_over_link();
    let done = work();
    if was_active {
        let started = service("start");
        return done.and_then(|value| started.map(|_| value));
    }
    done
}

#[cfg(target_os = "linux")]
fn service(action: &str) -> Result<(), String> {
    let unit = crate::get_app_name_lower();
    match std::process::Command::new("systemctl").args([action, unit.as_str()]).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("systemctl {action} {unit}: {status}")),
        Err(e) => Err(format!("systemctl {action} {unit}: {e}")),
    }
}

fn roots_home() -> Option<std::ffi::OsString> {
    let entry = unsafe { hbb_common::libc::getpwuid(ROOT) };
    if entry.is_null() {
        return None;
    }
    let home = unsafe { std::ffi::CStr::from_ptr((*entry).pw_dir) };
    Some(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(home.to_bytes()).to_owned())
}

fn home_is_roots() -> bool {
    std::env::var_os("XDG_CONFIG_HOME").is_none()
        && roots_home().map_or(false, |home| std::env::var_os("HOME") == Some(home))
}

const ADMIN_COMMANDS: [&str; 5] = ["--password", "--import-settings", "--enroll", "--unenroll", "--shared-mac"];

hbb_common::lazy_static::lazy_static! {
    static ref LEFT_SETTINGS_DIR: RwLock<Option<PathBuf>> = Default::default();
}

fn owner_of_nearest_existing(path: &Path) -> Option<u32> {
    path.ancestors().find_map(|dir| std::fs::metadata(dir).ok()).map(|meta| meta.uid())
}

fn root_leaves_home(admin_command: bool, home_is_roots: bool, folder_owners: &[Option<u32>]) -> bool {
    !home_is_roots && (admin_command || folder_owners.iter().flatten().any(|owner| *owner != ROOT))
}

#[cfg(target_os = "linux")]
fn keep_display_access() {
    if std::env::var_os("XAUTHORITY").is_some() {
        return;
    }
    let file = Config::get_home().join(".Xauthority");
    if file.is_file() {
        std::env::set_var("XAUTHORITY", file);
    }
}

pub fn keep_root_out_of_user_homes() {
    if !runs_as_root() {
        return;
    }
    let admin_command = cfg!(target_os = "macos")
        && std::env::args().nth(1).map_or(false, |arg| ADMIN_COMMANDS.contains(&arg.as_str()));
    let settings_dir = Config::path("");
    let settings_owner = owner_of_nearest_existing(&settings_dir);
    let folder_owners = [settings_owner, owner_of_nearest_existing(&Config::get_home())];
    if !root_leaves_home(admin_command, home_is_roots(), &folder_owners) {
        return;
    }
    let Some(home) = roots_home() else {
        return;
    };
    #[cfg(target_os = "linux")]
    keep_display_access();
    std::env::set_var("HOME", home);
    std::env::remove_var("XDG_CONFIG_HOME");
    if settings_owner.map_or(false, |owner| owner != ROOT) {
        *LEFT_SETTINGS_DIR.write().unwrap() = Some(settings_dir);
    }
}

pub fn id_of_left_home() -> Option<String> {
    let dir = LEFT_SETTINGS_DIR.read().unwrap().clone()?;
    if let Ok(Some(id)) = crate::ipc::get_config("id") {
        return Some(id);
    }
    Config::load_from_dir(&dir).map(|config| config.id.clone())
}

struct Enrolled {
    link: DeviceLink,
    device_key: Option<String>,
    settings: Vec<(String, String)>,
    permanent_password: Option<String>,
}

fn deployment_of(reply: &hbb_common::serde_json::Value) -> (Vec<(String, String)>, Option<String>) {
    let profile = &reply["deployment_settings"];
    let mut settings = Vec::new();
    if profile["enable_unattended_access"].as_bool() == Some(true) {
        settings.push(("unattended-access".to_owned(), "true".to_owned()));
    }
    if profile["enable_auto_record"].as_bool() == Some(true) {
        settings.push(("allow-auto-record-incoming".to_owned(), "Y".to_owned()));
    }
    let password = profile["default_password"]
        .as_str()
        .filter(|p| !p.is_empty() && usable_password(p))
        .map(str::to_owned);
    (settings, password)
}

fn store(enrolled: &Enrolled) -> Result<(), String> {
    if let Some(key) = &enrolled.device_key {
        Config::set_option("dashboard-device-key".to_owned(), key.clone());
        if Config2::option_on_disk("dashboard-device-key").as_ref() != Some(key) {
            return Err("Could not store the device key. Run --enroll again".to_owned());
        }
    }
    Config::set_option("dashboard_device_id".to_owned(), enrolled.link.device_id.clone());
    for key in ["invite_code", "last_enrolled_invite_code"] {
        Config::set_option(key.to_owned(), String::new());
    }
    pin_settings(&DeviceFile::default());
    update_from(true, |file| {
        file.link = Some(enrolled.link.clone());
        merge_settings(file, &enrolled.settings);
        if let Some(password) = &enrolled.permanent_password {
            file.unreadable_password = None;
            file.permanent_password = Some(password.clone());
        }
    })?;
    for (name, value) in &enrolled.settings {
        Config::set_stored_option(name.clone(), value.clone());
    }
    if let Some(password) = &enrolled.permanent_password {
        Config::set_stored_permanent_password(password);
    }
    Ok(())
}

fn request_failed(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

fn base_addresses(dashboard: Option<&str>) -> Result<(String, String), String> {
    match dashboard {
        Some(address) => {
            addresses_of(address).ok_or_else(|| "The dashboard address must look like https://host".to_owned())
        }
        None => Ok(crate::dashboard::builtin_addresses()),
    }
}

async fn accepted_invite(
    client: &reqwest::Client,
    api_url: &str,
    invite_code: &str,
) -> Result<hbb_common::serde_json::Value, String> {
    if !is_invite_code(invite_code) {
        return Err("The invite code is not valid".to_owned());
    }
    let invite: hbb_common::serde_json::Value = client
        .get(format!("{api_url}?action=validateInvite&invite_code={invite_code}"))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(request_failed)?
        .json()
        .await
        .map_err(request_failed)?;
    if invite["success"].as_bool() != Some(true) {
        let reason = invite["message"].as_str().or_else(|| invite["error"].as_str()).unwrap_or("refused");
        return Err(format!("The dashboard did not accept the invite code: {reason}"));
    }
    Ok(invite)
}

#[tokio::main(flavor = "current_thread")]
async fn enroll(
    invite_code: &str,
    device_id: String,
    device_key: String,
    dashboard: Option<&str>,
) -> Result<Enrolled, String> {
    use hbb_common::serde_json::Value;
    let (mut api_url, mut ws_url) = base_addresses(dashboard)?;
    let client = crate::common::make_http_client();
    let failed = request_failed;
    let invite = accepted_invite(&client, &api_url, invite_code).await?;
    if dashboard.is_none() {
        if let Some((api, ws)) = region_of(&invite) {
            api_url = api;
            ws_url = ws;
        }
    }
    let token = invite["invite"]["enrollment_token"].as_str().unwrap_or("").to_owned();
    if device_id.is_empty() {
        return Err("This device has no ID yet".to_owned());
    }
    let device_name = crate::common::display_hostname();
    let build_id = hbb_common::config::custom_build_id();
    let mut form: Vec<(&str, &str)> = vec![
        ("device_id", &device_id),
        ("device_name", &device_name),
        ("computer_name", &device_name),
        ("os", std::env::consts::OS),
        ("invite_code", invite_code),
        ("key_capable", "1"),
    ];
    for (name, value) in [("enrollment_token", &token), ("device_key", &device_key), ("build_id", &build_id)] {
        if !value.is_empty() {
            form.push((name, value));
        }
    }
    let reply: Value = client
        .post(format!("{api_url}?action=registerDevice"))
        .form(&form)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(failed)?
        .json()
        .await
        .map_err(failed)?;
    if reply["success"].as_bool() != Some(true) {
        let reason = reply["error"].as_str().unwrap_or("refused");
        return Err(format!("The dashboard did not add this device: {reason}"));
    }
    if dashboard.is_none() {
        if let Some((api, ws)) = region_of(&reply) {
            api_url = api;
            ws_url = ws;
        }
    }
    let account = reply["dashboard_user_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .or_else(|| invite["invite"]["dashboard_user_id"].as_str())
        .unwrap_or("")
        .to_owned();
    let link = DeviceLink {
        account,
        api_url,
        ws_url,
        device_id,
        enrolled_at: hbb_common::chrono::Utc::now().to_rfc3339(),
    };
    if !link.is_valid() {
        return Err("The dashboard reply named no account".to_owned());
    }
    let device_key = reply["device_key"].as_str().filter(|key| !key.is_empty()).map(str::to_owned);
    let (settings, permanent_password) = deployment_of(&reply);
    Ok(Enrolled { link, device_key, settings, permanent_password })
}

fn with_the_key_it_needs(enrolled: Enrolled, needs_new_key: bool) -> Result<Enrolled, String> {
    if needs_new_key && enrolled.device_key.is_none() {
        return Err(
            "The dashboard sent no new key for this Mac, so the link was not stored. Wait two minutes and run --enroll again"
                .to_owned(),
        );
    }
    Ok(enrolled)
}

#[cfg(target_os = "macos")]
fn say_what_the_dashboard_changes(enrolled: &Enrolled) {
    if enrolled.permanent_password.is_some() {
        println!("The administrator password is now the default password from the dashboard's deployment settings");
    }
    if enrolled.settings.iter().any(|(name, _)| name == "allow-auto-record-incoming") {
        println!("The dashboard records every session. Shared Mac mode cannot record yet, so it refuses sessions until recording is off");
    }
}

fn invite_code_from_stdin() -> String {
    let mut line = String::new();
    std::io::stdin().take(256).read_to_string(&mut line).ok();
    line.lines().next().unwrap_or("").trim().to_owned()
}

pub fn cli_enroll(args: &[String]) -> i32 {
    let dashboard = match args {
        [] => None,
        [flag, address] if flag == "--dashboard" => Some(address.as_str()),
        _ => {
            println!("Usage: --enroll [--dashboard https://host] < file-with-the-code");
            return 1;
        }
    };
    if !crate::platform::is_installed() || !runs_as_root() {
        println!("Installation and administrative privileges required!");
        return 1;
    }
    if !may_restart_the_service() {
        return 1;
    }
    #[cfg(target_os = "macos")]
    let needs_new_key = crate::shared_mac::still_on();
    #[cfg(not(target_os = "macos"))]
    let needs_new_key = false;
    #[cfg(target_os = "macos")]
    if !needs_new_key {
        take_login_window_identity();
    }
    let device_key = if needs_new_key { String::new() } else { crate::dashboard::get_device_key() };
    let enrolled = enroll(&invite_code_from_stdin(), Config::get_id(), device_key, dashboard)
        .and_then(|enrolled| with_the_key_it_needs(enrolled, needs_new_key));
    let enrolled = match enrolled {
        Ok(enrolled) => enrolled,
        Err(reason) => {
            println!("{reason}");
            return 1;
        }
    };
    let done = with_service_stopped(|| store(&enrolled));
    match done {
        Ok(()) => {
            #[cfg(target_os = "macos")]
            if needs_new_key {
                say_what_the_dashboard_changes(&enrolled);
            }
            println!("Done!");
            0
        }
        Err(reason) => {
            println!("{reason}");
            println!("The dashboard added this device, but the link is not complete. Run --enroll again");
            1
        }
    }
}

pub fn cli_unenroll() -> i32 {
    if !crate::platform::is_installed() || !runs_as_root() {
        println!("Installation and administrative privileges required!");
        return 1;
    }
    if !may_restart_the_service() {
        return 1;
    }
    if matches!(stored_at(&path(), ROOT), Stored::Missing | Stored::SettingsOnly) {
        println!("This device has no admin link");
        return 0;
    }
    let done = with_service_stopped(|| {
        if stored_at(&path(), ROOT) == Stored::Refused {
            std::fs::remove_file(path()).map_err(|e| format!("Could not remove {}: {e}", path().display()))?;
        } else {
            update(|file| file.link = None)?;
        }
        unpin();
        for key in PINNED_OPTIONS.iter().chain(ROOT_KEPT_OPTIONS.iter()) {
            Config::set_option((*key).to_owned(), String::new());
        }
        crate::dashboard::remove_enrollment_artifacts();
        match Config2::options_on_disk() {
            Some(left) if !left.contains_key("dashboard_user_id") => Ok(()),
            _ => Err("Could not clear the stored link".to_owned()),
        }
    });
    match done {
        Ok(()) => {
            println!("Done!");
            0
        }
        Err(reason) => {
            println!("{reason}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn me() -> u32 {
        unsafe { hbb_common::libc::geteuid() }
    }

    fn sample() -> DeviceLink {
        DeviceLink {
            account: "account-1".to_owned(),
            api_url: "https://dashboard.example/api".to_owned(),
            ws_url: "wss://dashboard.example/socket.io/".to_owned(),
            device_id: "100000001".to_owned(),
            enrolled_at: "2026-12-14T00:00:00+00:00".to_owned(),
        }
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("device-link-{}-{}", name, std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::DirBuilder::new().mode(0o755).create(&dir).unwrap();
        dir
    }

    #[test]
    fn root_stays_in_its_own_home() {
        assert!(!root_leaves_home(false, true, &[Some(501), Some(501)]));
        assert!(!root_leaves_home(true, true, &[Some(ROOT), Some(ROOT)]));
    }

    #[test]
    fn root_leaves_a_folder_that_belongs_to_a_user() {
        assert!(root_leaves_home(false, false, &[Some(501), Some(501)]));
        assert!(root_leaves_home(false, false, &[Some(ROOT), Some(501)]));
        assert!(root_leaves_home(false, false, &[Some(501), None]));
    }

    #[test]
    fn root_keeps_a_home_that_no_user_owns() {
        assert!(!root_leaves_home(false, false, &[Some(ROOT), Some(ROOT)]));
        assert!(!root_leaves_home(false, false, &[None, None]));
    }

    #[test]
    fn an_admin_command_always_runs_from_roots_home() {
        assert!(root_leaves_home(true, false, &[Some(ROOT), Some(ROOT)]));
        assert!(root_leaves_home(true, false, &[None, None]));
    }

    #[test]
    fn the_owner_comes_from_the_nearest_folder_that_exists() {
        let dir = folder("nearest-owner");
        assert_eq!(owner_of_nearest_existing(&dir), Some(me()));
        assert_eq!(owner_of_nearest_existing(&dir.join("not/made/yet")), Some(me()));
        assert_eq!(owner_of_nearest_existing(Path::new("/")), Some(ROOT));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_stored_link_reads_back() {
        let dir = folder("round-trip");
        let file = dir.join(FILE_NAME);
        write_file_at(&file, &DeviceFile::with_link(sample().clone())).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(read_at(&file, me()), Some(sample()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_file_others_can_change_is_ignored() {
        let dir = folder("loose-file");
        let file = dir.join(FILE_NAME);
        write_file_at(&file, &DeviceFile::with_link(sample().clone())).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o620)).unwrap();
        assert_eq!(read_at(&file, me()), None);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o602)).unwrap();
        assert_eq!(read_at(&file, me()), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_folder_others_can_change_is_ignored() {
        let dir = folder("loose-folder");
        let file = dir.join(FILE_NAME);
        write_file_at(&file, &DeviceFile::with_link(sample().clone())).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(read_at(&file, me()), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_file_of_another_owner_is_ignored() {
        let dir = folder("owner");
        let file = dir.join(FILE_NAME);
        write_file_at(&file, &DeviceFile::with_link(sample().clone())).unwrap();
        assert_eq!(read_at(&file, me().wrapping_add(1)), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_link_to_a_file_is_ignored() {
        let dir = folder("symlink");
        let real = dir.join("real.toml");
        write_file_at(&real, &DeviceFile::with_link(sample().clone())).unwrap();
        let file = dir.join(FILE_NAME);
        std::os::unix::fs::symlink(&real, &file).unwrap();
        assert_eq!(read_at(&real, me()), Some(sample()));
        assert_eq!(read_at(&file, me()), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_link_without_account_or_with_plain_addresses_is_ignored() {
        let dir = folder("invalid");
        let file = dir.join(FILE_NAME);
        for broken in [
            DeviceLink { account: String::new(), ..sample() },
            DeviceLink { api_url: "http://dashboard.example/api".to_owned(), ..sample() },
            DeviceLink { ws_url: "ws://dashboard.example/socket.io/".to_owned(), ..sample() },
        ] {
            write_file_at(&file, &DeviceFile::with_link(broken.clone())).unwrap();
            assert_eq!(read_at(&file, me()), None);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_missing_file_differs_from_a_refused_one() {
        let dir = folder("missing");
        let file = dir.join(FILE_NAME);
        assert_eq!(stored_at(&file, me()), Stored::Missing);
        std::fs::write(&file, "account = ").unwrap();
        assert_eq!(stored_at(&file, me()), Stored::Refused);
        write_file_at(&file, &DeviceFile::with_link(sample().clone())).unwrap();
        assert_eq!(stored_at(&file, me()), Stored::Link(sample()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_push_keeps_roots_values_only_while_root_manages_the_link() {
        let current: HashMap<String, String> = [
            ("dashboard-device-key", "root-key"),
            ("dashboard_user_id", "account-1"),
            ("other", "old"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let pushed: HashMap<String, String> = [
            ("dashboard-device-key", "pushed-key"),
            ("dashboard_user_id", "account-2"),
            ("invite_code", "pushed-code"),
            ("other", "new"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

        let mut unmanaged = pushed.clone();
        keep_root_values(&mut unmanaged, &current);
        assert_eq!(unmanaged, pushed);

        *PINNED.write().unwrap() = Some(sample());
        let mut managed = pushed.clone();
        keep_root_values(&mut managed, &current);
        *PINNED.write().unwrap() = None;
        assert_eq!(managed["dashboard-device-key"], "root-key");
        assert_eq!(managed["dashboard_user_id"], "account-1");
        assert!(!managed.contains_key("invite_code"));
        assert_eq!(managed["other"], "new");
    }

    #[test]
    fn a_file_may_hold_settings_and_a_password_without_a_link() {
        let dir = folder("settings-only");
        let file = dir.join(FILE_NAME);
        let mut content = DeviceFile::default();
        content.permanent_password = Some("pass word-1".to_owned());
        merge_settings(
            &mut content,
            &[
                ("enable-terminal".to_owned(), "N".to_owned()),
                ("not-a-setting".to_owned(), "Y".to_owned()),
            ],
        );
        write_file_at(&file, &content).unwrap();
        assert_eq!(content.settings.len(), 1);
        assert_eq!(read_file_at(&file, me()), Some(content.clone()));
        assert_eq!(stored_at(&file, me()), Stored::SettingsOnly);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("pass word-1"));

        write_at(&file, &sample()).unwrap();
        let with_link = read_file_at(&file, me()).unwrap();
        assert_eq!(with_link.link, Some(sample()));
        assert_eq!(with_link.permanent_password, content.permanent_password);
        assert_eq!(with_link.settings, content.settings);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_password_this_device_cannot_decrypt_is_kept_but_not_used() {
        let text = format!("account = \"account-1\"\napi_url = \"https://dashboard.example\"\nws_url = \"wss://dashboard.example\"\n{PASSWORD_FIELD} = \"00not-a-secret\"\n");
        let file = DeviceFile::from_text(&text).unwrap();
        assert!(file.link.is_some());
        assert_eq!(file.permanent_password, None);
        assert_eq!(file.unreadable_password.as_deref(), Some("00not-a-secret"));
        assert_eq!(DeviceFile::from_text(&file.to_text().unwrap()), Some(file));
        let plain = format!("{PASSWORD_FIELD} = \"plain-text\"\n");
        assert_eq!(
            DeviceFile::from_text(&plain).and_then(|file| file.permanent_password),
            Some("plain-text".to_owned())
        );
        assert!(usable_password("quote\" and \\ slash"));
        assert!(!usable_password(&"a".repeat(200)));
        assert!(usable_password("pass word-1"));
    }

    #[test]
    fn an_empty_value_removes_a_setting() {
        let mut content = DeviceFile::default();
        merge_settings(&mut content, &[("enable-terminal".to_owned(), "N".to_owned())]);
        merge_settings(&mut content, &[("enable-terminal".to_owned(), String::new())]);
        assert!(content.is_empty());
    }

    #[test]
    fn a_dashboard_address_is_a_bare_https_host() {
        assert_eq!(
            addresses_of("https://dashboard.example/"),
            Some(("https://dashboard.example/api".to_owned(), "wss://dashboard.example/socket.io/".to_owned()))
        );
        assert_eq!(addresses_of("http://dashboard.example"), None);
        assert_eq!(addresses_of("https://dashboard.example/path"), None);
        assert_eq!(addresses_of("https://"), None);
    }

    #[test]
    fn only_a_sign_in_answer_naming_the_enrolled_account_and_id_confirms() {
        let link = sample();
        let reply = |account: &str, id: &str| {
            hbb_common::serde_json::json!({ "dashboard_user_id": account, "device_id": id })
        };
        assert!(confirms(&link, &reply("account-1", "100000001")));
        assert!(!confirms(&link, &reply("account-2", "100000001")));
        assert!(!confirms(&link, &reply("account-1", "100000002")));
        assert!(!confirms(&link, &hbb_common::serde_json::json!({ "device_id": "100000001" })));
        assert!(!confirms(&DeviceLink { device_id: String::new(), ..sample() }, &reply("account-1", "")));
    }

    #[test]
    fn login_screen_tools_open_only_when_every_condition_holds() {
        let open = LoginScreenGate {
            as_root: true,
            enrolled: true,
            turned_off: false,
            file_matches: true,
            id_matches: true,
            confirmed: true,
        };
        assert_eq!(gate_refusal(&open, "app"), None);
        let closed = [
            LoginScreenGate { as_root: false, ..open },
            LoginScreenGate { enrolled: false, ..open },
            LoginScreenGate { turned_off: true, ..open },
            LoginScreenGate { file_matches: false, ..open },
            LoginScreenGate { id_matches: false, ..open },
            LoginScreenGate { confirmed: false, ..open },
        ];
        for gate in closed {
            assert!(gate_refusal(&gate, "app").unwrap().starts_with("Not available while no user is logged in"));
        }
        assert!(gate_refusal(&LoginScreenGate { enrolled: false, ..open }, "/Applications/App.app/Contents/MacOS/app")
            .unwrap()
            .contains("sudo /Applications/App.app/Contents/MacOS/app --enroll"));
    }

    #[test]
    fn an_invite_code_is_short_and_plain() {
        assert!(is_invite_code("Abc-123_x"));
        assert!(!is_invite_code(""));
        assert!(!is_invite_code("a&device_id=1"));
        assert!(!is_invite_code(&"a".repeat(129)));
    }
}
