#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use wl_arboard as backend;
#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
use arboard as backend;

pub fn get_text() -> Option<String> {
    backend::Clipboard::new().and_then(|mut c| c.get_text()).ok()
}

pub fn set_text(text: String) {
    let _ = backend::Clipboard::new().and_then(|mut c| c.set_text(text));
}
