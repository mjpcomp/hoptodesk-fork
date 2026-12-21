use super::win_ffi::is_wow64;
use hbb_common::log;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::Mutex;

#[cfg(feature = "usb-helper")]
const HELPER: &[u8] = include_bytes!(concat!(env!("USB_HELPER_DIR"), "/usb-helper.exe"));
#[cfg(not(feature = "usb-helper"))]
const HELPER: &[u8] = &[];

pub const FILE_NAME: &str = "usb-helper.exe";
pub const AT_RESTART: u32 = 1;
pub const IN_USE: u32 = 12 << 24;
const FILE_SHARE_READ: u32 = 1;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static RUNNING: Mutex<()> = Mutex::new(());

pub fn available() -> bool {
    !HELPER.is_empty() && is_wow64() && super::windows_is_x64()
}

fn path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(FILE_NAME))
}

fn locked_copy(path: &PathBuf) -> std::io::Result<File> {
    if fs::read(path).ok().as_deref() != Some(HELPER) {
        fs::write(path, HELPER)?;
    }
    let mut file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?;
    let mut bytes = Vec::with_capacity(HELPER.len());
    file.read_to_end(&mut bytes)?;
    if bytes != HELPER {
        return Err(std::io::Error::other("helper bytes differ"));
    }
    Ok(file)
}

pub fn run(verb: &str, instance: &str) -> Option<u32> {
    if !available() {
        return None;
    }
    let path = path()?;
    let _running = RUNNING.lock().unwrap();
    let file = match locked_copy(&path) {
        Ok(file) => file,
        Err(e) => {
            log::error!("USB sharing: could not write {}: {}", path.display(), e);
            return None;
        }
    };
    let status = std::process::Command::new(&path)
        .arg(verb)
        .arg(instance)
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    drop(file);
    match status {
        Ok(status) => {
            let code = status.code().map(|c| c as u32);
            if code != Some(0) {
                log::warn!("USB sharing: helper {} {} returned {:#x?}", verb, instance, code);
            }
            code
        }
        Err(e) => {
            log::error!("USB sharing: helper did not start: {}", e);
            None
        }
    }
}
