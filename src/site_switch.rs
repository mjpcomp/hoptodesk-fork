#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::tokio;
use hbb_common::{
    config::{Config, OVERWRITE_SETTINGS},
    log, ResultType,
};
use std::path::PathBuf;

pub const OPTION_OFFER: &str = "allow-site-switch";
pub const CLOSE_REASON: &str = "Remote support was switched off at this device.";
const MARKER: &str = "SiteOff.toml";

pub const ARG_OFF: &str = "--site-off";
pub const ARG_ON: &str = "--site-on";
pub const ARG_STATUS: &str = "--site-status";
pub const ARG_NOTIFY: &str = "--notify";

#[cfg(not(any(target_os = "android", target_os = "ios")))]
const EXIT_ON: i32 = 0;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const EXIT_OFF: i32 = 10;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const EXIT_NOT_OFFERED: i32 = 2;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const EXIT_NO_SERVICE: i32 = 3;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const EXIT_REFUSED: i32 = 4;

pub fn is_command(arg: &str) -> bool {
    matches!(arg, ARG_OFF | ARG_ON | ARG_STATUS)
}

pub fn offered() -> bool {
    cfg!(windows)
        && OVERWRITE_SETTINGS
            .read()
            .unwrap()
            .get(OPTION_OFFER)
            .map_or(false, |v| v == "Y")
}

fn marker() -> PathBuf {
    Config::shared_path(MARKER)
}

pub fn is_off() -> bool {
    offered() && marker().exists()
}

pub fn incoming_stopped() -> bool {
    !Config::get_option("stop-service").is_empty() || is_off()
}

pub fn wait_while_off() {
    while is_off() {
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

pub async fn wait_while_off_async() {
    while is_off() {
        hbb_common::sleep(2.0).await;
    }
}

fn write_marker(off: bool) -> ResultType<()> {
    let path = marker();
    if off {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, "off = true\n")?;
    } else if path.exists() {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

pub fn apply(off: bool) {
    if !offered() || off == is_off() {
        return;
    }
    if let Err(err) = write_marker(off) {
        log::error!("Site switch: could not save the state: {}", err);
        return;
    }
    log::info!(
        "Site switch: remote support switched {} at the device",
        if off { "off" } else { "on" }
    );
    if off {
        crate::dashboard::site_switched_off();
    }
    crate::RendezvousMediator::restart();
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn status_text(off: bool) -> String {
    if off {
        format!(
            "{}\n{}",
            crate::client::translate("Remote support is switched off at this device.".to_owned()),
            crate::client::translate(
                "To switch it back on, choose Switch Remote Support On in the tray menu.".to_owned()
            )
        )
    } else {
        crate::client::translate("Remote support is on at this device.".to_owned())
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn request(change: Option<bool>) -> Result<bool, i32> {
    request_within(change, 1000, 5000)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn quick_status() -> Result<bool, i32> {
    request_within(None, 200, 300)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
async fn request_within(change: Option<bool>, connect_ms: u64, reply_ms: u64) -> Result<bool, i32> {
    let mut conn = crate::ipc::connect(connect_ms, "")
        .await
        .map_err(|_| EXIT_NO_SERVICE)?;
    conn.send(&crate::ipc::Data::SiteSwitch(change))
        .await
        .map_err(|_| EXIT_NO_SERVICE)?;
    match conn.next_timeout(reply_ms).await {
        Ok(Some(crate::ipc::Data::SiteSwitch(Some(off)))) => Ok(off),
        Ok(Some(crate::ipc::Data::SiteSwitch(None))) => Err(EXIT_REFUSED),
        _ => Err(EXIT_NO_SERVICE),
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn run_command(arg: &str, notify: bool) -> i32 {
    let (code, text) = command_result(arg);
    report(&text, notify);
    code
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn command_result(arg: &str) -> (i32, String) {
    if !offered() {
        return (
            EXIT_NOT_OFFERED,
            "This build does not include the switch to turn remote support off at the device.".to_owned(),
        );
    }
    let change = match arg {
        ARG_OFF => Some(true),
        ARG_ON => Some(false),
        _ => None,
    };
    match request(change) {
        Ok(off) if change.map_or(false, |wanted| wanted != off) => (
            EXIT_REFUSED,
            "The change was not saved. Check the log for details.".to_owned(),
        ),
        Ok(off) => (if off { EXIT_OFF } else { EXIT_ON }, status_text(off)),
        Err(EXIT_REFUSED) => (
            EXIT_REFUSED,
            "Run this command from the session of the person signed in at this device.".to_owned(),
        ),
        Err(code) => (
            code,
            format!("The {} service is not running. Start it, then try again.", crate::get_app_name()),
        ),
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn report(text: &str, notify: bool) {
    use std::io::Write;
    let mut out = std::io::stdout();
    writeln!(out, "{}", text).ok();
    out.flush().ok();
    #[cfg(windows)]
    if notify {
        crate::platform::windows::message_box(&crate::get_app_name(), text);
    }
    #[cfg(not(windows))]
    let _ = notify;
}

