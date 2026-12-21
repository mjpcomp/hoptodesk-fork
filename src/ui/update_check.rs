use crate::custom_update::is_version;
use hbb_common::{
    api::ApiError,
    config::{Config2, LocalConfig},
    get_version_number, log,
    sodiumoxide::base64,
    tokio,
};
use serde::Deserialize;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LATEST_KEY: &str = "update-latest";
const CHECKED_AT_KEY: &str = "update-checked-at";
const NOTICES_OFF_KEY: &str = "dontshowagain";
const RECHECK_AT_OPEN_SECS: u64 = 3600;
const RECHECK_WHILE_OPEN_SECS: u64 = 6 * 3600;
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(600);

static FETCHING: AtomicBool = AtomicBool::new(false);

lazy_static::lazy_static! {
    static ref LAST_ATTEMPT: Mutex<Option<Instant>> = Mutex::new(None);
}

#[derive(Deserialize)]
struct Version {
    winversion: String,
    linuxversion: String,
    macversion: String,
    none: String,
}

pub(super) fn platform_version(v: &serde_json::Value) -> Option<String> {
    let body = serde_json::from_value::<Version>(v.clone()).ok()?;
    Some(if cfg!(windows) {
        body.winversion
    } else if cfg!(target_os = "macos") {
        body.macversion
    } else if cfg!(target_os = "linux") {
        body.linuxversion
    } else {
        body.none
    })
}

pub(super) enum Latest {
    Known(String),
    NotPublished,
    Failed,
}

pub(super) fn is_standard_app() -> bool {
    env!("CARGO_PKG_NAME") == ["hop", "todesk"].concat()
        && crate::get_app_name() == ["Hop", "To", "Desk"].concat()
        && !std::env::var("ProgramFiles").map_or(false, |pf| pf.contains("WindowsApps"))
}

pub(super) fn is_newer(version: &str) -> bool {
    get_version_number(crate::VERSION) < get_version_number(version)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(super) fn fetch_latest() -> Latest {
    *LAST_ATTEMPT.lock().unwrap() = Some(Instant::now());
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            log::error!("Update check could not start: {}", err);
            return Latest::Failed;
        }
    };
    let found: Result<String, ApiError> = rt.block_on(async {
        let api = hbb_common::api::fetch_fresh().await?;
        if let Some(version) = platform_version(&api) {
            return Ok(version);
        }
        let public = hbb_common::api::call_public_api().await?;
        platform_version(&public)
            .ok_or_else(|| ApiError("no version in the API response".to_owned()))
    });
    match found {
        Ok(version) if is_version(&version) => {
            LocalConfig::set_option(LATEST_KEY.to_owned(), version.clone());
            LocalConfig::set_option(CHECKED_AT_KEY.to_owned(), now_secs().to_string());
            Latest::Known(version)
        }
        Ok(version) => {
            LocalConfig::set_option(CHECKED_AT_KEY.to_owned(), now_secs().to_string());
            log::info!("Update check: no version published for this platform ({})", version);
            Latest::NotPublished
        }
        Err(err) => {
            log::warn!("Update check failed: {}", err.0);
            Latest::Failed
        }
    }
}

fn cached_version() -> Option<String> {
    let cache = Config2::get().options.get("api-cache").cloned()?;
    let decoded = base64::decode(&cache, base64::Variant::Original).ok()?;
    let json = serde_json::from_slice::<serde_json::Value>(&decoded).ok()?;
    platform_version(&json).filter(|v| is_version(v))
}

pub(super) fn latest_known() -> String {
    let latest = LocalConfig::get_option(LATEST_KEY);
    if !latest.is_empty() {
        return latest;
    }
    cached_version().unwrap_or_default()
}

fn refresh_if_stale(max_age_secs: u64) {
    let checked = LocalConfig::get_option(CHECKED_AT_KEY)
        .parse::<u64>()
        .unwrap_or(0);
    let now = now_secs();
    if checked <= now && now - checked < max_age_secs {
        return;
    }
    if let Some(at) = *LAST_ATTEMPT.lock().unwrap() {
        if at.elapsed() < RETRY_AFTER_FAILURE {
            return;
        }
    }
    if FETCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        fetch_latest();
        FETCHING.store(false, Ordering::SeqCst);
    });
}

#[cfg(target_os = "macos")]
fn managed_updates_off() -> bool {
    !crate::mac_update::updates_allowed()
}

#[cfg(not(target_os = "macos"))]
fn managed_updates_off() -> bool {
    false
}

pub(super) fn notice_version(at_open: bool) -> String {
    if !is_standard_app() || LocalConfig::get_option(NOTICES_OFF_KEY) == "1" || managed_updates_off() {
        return String::new();
    }
    refresh_if_stale(if at_open {
        RECHECK_AT_OPEN_SECS
    } else {
        RECHECK_WHILE_OPEN_SECS
    });
    let latest = latest_known();
    if is_newer(&latest) {
        latest
    } else {
        String::new()
    }
}

pub(super) fn check_now() -> &'static str {
    if !is_standard_app() || managed_updates_off() {
        return "latest";
    }
    match fetch_latest() {
        Latest::Known(version) if is_newer(&version) => "newer",
        Latest::Failed => "failed",
        _ => "latest",
    }
}

pub(super) fn remote_update_due() -> bool {
    if !is_standard_app() {
        log::info!("Remote update: this app does not update from the public download");
        return false;
    }
    match fetch_latest() {
        Latest::Known(version) if is_newer(&version) => {
            log::info!(
                "Remote update: {} is available, this app is {}",
                version,
                crate::VERSION
            );
            true
        }
        Latest::Known(version) => {
            log::info!(
                "Remote update: this app is {}, the latest is {}",
                crate::VERSION,
                version
            );
            false
        }
        Latest::NotPublished => {
            log::info!("Remote update: no version is published for this platform");
            false
        }
        Latest::Failed => {
            log::error!("Remote update: could not check for the latest version");
            false
        }
    }
}

lazy_static::lazy_static! {
    static ref INSTALL_STATE: Mutex<&'static str> = Mutex::new("");
}

pub(super) fn install_state() -> String {
    INSTALL_STATE.lock().unwrap().to_string()
}

#[cfg(target_os = "linux")]
pub(super) fn installs_in_place() -> bool {
    is_standard_app()
        && hbb_common::config::custom_build_id().is_empty()
        && crate::platform::is_installed()
        && std::env::var_os("APPDIR").is_none()
        && (std::path::Path::new("/usr/bin/dpkg").exists() || std::path::Path::new("/usr/bin/rpm").exists())
}

#[cfg(target_os = "macos")]
pub(super) fn installs_in_place() -> bool {
    is_standard_app() && crate::mac_update::can_install_in_place()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn installs_in_place() -> bool {
    false
}

#[cfg(target_os = "linux")]
const INSTALLED_APP: &str = "/usr/bin/hoptodesk";

#[cfg(target_os = "linux")]
pub(super) fn start_install(download_url: String) {
    {
        let mut state = INSTALL_STATE.lock().unwrap();
        if *state == "installing" {
            return;
        }
        *state = "installing";
    }
    std::thread::spawn(move || {
        let request = serde_json::json!({ "release": true }).to_string();
        let installed = match crate::mcp_server::install_update_through_root_service(request) {
            Ok(message) => {
                log::info!("Update: {}", message);
                wait_for_newer_install()
            }
            Err(err) => {
                log::error!("Update could not start: {}", err);
                false
            }
        };
        if installed {
            log::info!("Update installed, restarting the app");
            let _ = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("sleep 2; exec {}", INSTALLED_APP)])
                .spawn();
            std::process::exit(0);
        }
        *INSTALL_STATE.lock().unwrap() = "failed";
        crate::ui::open_in_browser(&download_url);
    });
}

#[cfg(target_os = "linux")]
fn wait_for_newer_install() -> bool {
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    std::thread::sleep(Duration::from_secs(3));
    while crate::custom_update::linux::update_running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(3));
    }
    let output = std::process::Command::new(INSTALLED_APP).arg("--version").output();
    let installed = output
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if is_version(&installed) && is_newer(&installed) {
        return true;
    }
    log::error!("Update did not install, the app is still {}", if installed.is_empty() { crate::VERSION } else { installed.as_str() });
    false
}

#[cfg(target_os = "macos")]
pub(super) fn start_install(download_url: String) {
    {
        let mut state = INSTALL_STATE.lock().unwrap();
        if *state == "installing" {
            return;
        }
        *state = "installing";
    }
    std::thread::spawn(move || {
        match crate::mac_update::start_release_update() {
            Ok(message) => {
                log::info!("Update: {}", message);
                std::thread::sleep(Duration::from_secs(3));
                while crate::mac_update::swap_running() {
                    if crate::mac_update::session_open_now() {
                        let mut state = INSTALL_STATE.lock().unwrap();
                        if *state == "installing" {
                            *state = "waiting";
                        }
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
                log::error!("Update did not install, the app is still {}", crate::VERSION);
            }
            Err(err) => log::error!("Update could not start: {}", err),
        }
        *INSTALL_STATE.lock().unwrap() = "failed";
        crate::ui::open_in_browser(&download_url);
    });
}
