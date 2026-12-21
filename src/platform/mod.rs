#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub mod win_device;

#[cfg(windows)]
pub mod pdf_print;

#[cfg(windows)]
pub mod winrt;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "macos")]
pub mod delegate;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod linux;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
pub mod print_socket;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
pub use print_socket::start_print_pipe_server;

#[cfg(target_os = "linux")]
pub mod linux_desktop_manager;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub mod gtk_sudo;

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub mod pinch_zoom;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn runs_as_root() -> bool {
    unsafe { hbb_common::libc::geteuid() == 0 }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn writable_only_by(meta: &std::fs::Metadata, owner: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == owner && meta.mode() & 0o022 == 0
}

#[cfg(target_os = "macos")]
pub fn ensure_root_only_folder(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::DirBuilder::new()
            .mode(0o755)
            .create(dir)
            .map_err(|e| format!("{}: {}", dir.display(), e))?;
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    if !meta.is_dir() || !writable_only_by(&meta, 0) {
        return Err(format!("{} is not a folder that only root can change", dir.display()));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn private_folder_of(dir: &std::path::Path, owner: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let held = |path: &std::path::Path| {
        std::fs::symlink_metadata(path)
            .map_or(false, |meta| meta.is_dir() && (writable_only_by(&meta, 0) || writable_only_by(&meta, owner)))
    };
    let existing = dir.ancestors().find(|path| std::fs::symlink_metadata(path).is_ok())?;
    if !std::fs::canonicalize(existing).ok()?.ancestors().all(held) {
        return None;
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).ok()?;
    let real = std::fs::canonicalize(dir).ok()?;
    if !real.ancestors().all(held) {
        return None;
    }
    let meta = std::fs::symlink_metadata(&real).ok()?;
    if meta.uid() != owner {
        return None;
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(meta.mode() & 0o700)).ok()?;
        let meta = std::fs::symlink_metadata(&real).ok()?;
        if meta.uid() != owner || meta.mode() & 0o077 != 0 {
            return None;
        }
    }
    Some(real)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::{message_proto::CursorData, ResultType};

#[cfg(not(target_os = "macos"))]
pub fn precise_sleep(duration: std::time::Duration) {
    std::thread::sleep(duration);
}

#[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
pub const SERVICE_INTERVAL: u64 = 300;

pub fn is_xfce() -> bool {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        return std::env::var_os("XDG_CURRENT_DESKTOP") == Some(std::ffi::OsString::from("XFCE"));
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        return false;
    }
}

#[cfg(not(debug_assertions))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn breakdown_callback() {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    crate::input_service::clear_remapped_keycode();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    crate::input_service::release_device_modifiers();
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn change_resolution(name: &str, width: usize, height: usize) -> ResultType<()> {
    let cur_resolution = current_resolution(name)?;
    hbb_common::log::info!(
        "change_resolution requested: display='{}', current={}x{}, requested={}x{}",
        name, cur_resolution.width, cur_resolution.height, width, height
    );
    if cur_resolution.width as usize == width && cur_resolution.height as usize == height {
        hbb_common::log::info!("change_resolution skipped: already at requested resolution");
        return Ok(());
    }
    hbb_common::log::warn!("Change resolution of '{}' to ({},{})", name, width, height);
    change_resolution_directly(name, width, height)
}

// Android
#[cfg(target_os = "android")]
pub fn get_active_username() -> String {
    // TODO
    "android".into()
}

// iOS
#[cfg(target_os = "ios")]
pub fn get_active_username() -> String {
    "ios".into()
}

#[cfg(target_os = "ios")]
pub fn resolutions(_name: &str) -> Vec<hbb_common::message_proto::Resolution> {
    vec![]
}

#[cfg(target_os = "android")]
pub const PA_SAMPLE_RATE: u32 = 48000;

#[cfg(target_os = "android")]
#[derive(Default)]
pub struct WakeLock {
    _lock: Option<android_wakelock::WakeLock>,
}

#[cfg(target_os = "android")]
impl WakeLock {
    pub fn new(tag: &str) -> Self {
        let tag = format!("{}:{tag}", crate::get_app_name());
        match android_wakelock::partial(tag) {
            Ok(lock) => Self { _lock: Some(lock) },
            Err(e) => {
                hbb_common::log::error!("Failed to get wakelock: {e:?}");
                Self::default()
            }
        }
    }
}

#[cfg(not(target_os = "ios"))]
pub fn get_wakelock(_display: bool) -> WakeLock {
    hbb_common::log::info!("new wakelock, require display on: {_display}");
    #[cfg(target_os = "android")]
    return crate::platform::WakeLock::new("server");
    // display: keep screen on
    // idle: keep cpu on
    // sleep: prevent system from sleeping, even manually
    #[cfg(not(target_os = "android"))]
    return crate::platform::WakeLock::new(_display, true, false);
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[inline]
pub fn is_prelogin() -> bool {
    false
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_cursor_data() {
        for _ in 0..30 {
            if let Some(hc) = get_cursor().unwrap() {
                let cd = get_cursor_data(hc).unwrap();
                repng::encode(
                    std::fs::File::create("cursor.png").unwrap(),
                    cd.width as _,
                    cd.height as _,
                    &cd.colors[..],
                )
                .unwrap();
            }
            #[cfg(target_os = "macos")]
            macos::is_process_trusted(false);
        }
    }
    #[test]
    fn test_get_cursor_pos() {
        for _ in 0..30 {
            assert!(!get_cursor_pos().is_none());
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn test_resolution() {
        let name = r"\\.\DISPLAY1";
        println!("current:{:?}", current_resolution(name));
        println!("change:{:?}", change_resolution(name, 2880, 1800));
        println!("resolutions:{:?}", resolutions(name));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod private_folder_tests {
    use super::private_folder_of;
    use std::os::unix::fs::PermissionsExt;

    fn me() -> u32 {
        unsafe { hbb_common::libc::geteuid() }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("htd-private-{}-{}", name, std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    #[test]
    fn a_new_folder_is_made_private() {
        let dir = scratch("new");
        let made = private_folder_of(&dir.join("inner"), me()).expect("a private folder");
        let mode = std::fs::metadata(&made).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        assert!(private_folder_of(&dir.join("inner"), me() + 1).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_folder_others_may_change_is_refused_and_one_they_may_read_is_closed() {
        let dir = scratch("open");
        let inner = dir.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o757)).unwrap();
        assert!(private_folder_of(&inner, me()).is_none());
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_folder_of(&inner, me()).is_some());
        assert_eq!(std::fs::metadata(&inner).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_folder_of(&inner, me()).is_none());
        assert!(private_folder_of(&dir.join("new"), me()).is_none());
        assert!(!dir.join("new").exists());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}
