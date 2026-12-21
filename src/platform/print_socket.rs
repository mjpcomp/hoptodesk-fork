use hbb_common::{libc, log, ResultType};
use std::{
    io::Read,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    sync::mpsc::{channel, Sender},
    time::Duration,
};

pub const PRINTER_SOCKET_PATH: &str = "/tmp/hoptodesk-printer.sock";
const MAX_PRINT_JOB_BYTES: u64 = 1 << 30;
#[cfg(target_os = "macos")]
const FIRST_LOGIN_UID: u32 = 500;
#[cfg(not(target_os = "macos"))]
const FIRST_LOGIN_UID: u32 = 1000;

pub fn peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return crate::ipc::peer_uid_from_fd(stream.as_raw_fd());
    #[cfg(target_os = "freebsd")]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        (rc == 0).then_some(uid as u32)
    }
}

fn may_send_print_job(uid: Option<u32>) -> bool {
    let Some(uid) = uid else {
        return false;
    };
    uid < FIRST_LOGIN_UID || uid == unsafe { libc::geteuid() } as u32
}

fn read_print_job(mut stream: UnixStream) -> Option<Vec<u8>> {
    if !may_send_print_job(peer_uid(&stream)) {
        log::warn!("Print job refused: the sender is not the print system");
        return None;
    }
    #[cfg(target_os = "macos")]
    let shared_sender = if crate::shared_mac::is_host() {
        let Some(person) = crate::shared_mac::print_job_of_person_at_console(&stream) else {
            log::warn!("A print job was dropped: it was not printed by the person at the screen");
            return None;
        };
        Some(person)
    } else {
        None
    };
    let _ = stream.set_nonblocking(false);
    let mut data = Vec::new();
    let read = (&mut stream)
        .take(MAX_PRINT_JOB_BYTES + 1)
        .read_to_end(&mut data);
    match read {
        Ok(_) if data.is_empty() => log::warn!("Empty print job received"),
        Ok(_) if data.len() as u64 > MAX_PRINT_JOB_BYTES => log::warn!("Print job refused: too large"),
        #[cfg(target_os = "macos")]
        Ok(_) if shared_sender.is_some() && crate::shared_mac::person_at_console() != shared_sender => {
            log::warn!("A print job was dropped: the person who printed it left the screen")
        }
        Ok(_) => return Some(data),
        Err(e) => log::error!("Error reading print data: {}", e),
    }
    None
}

struct PrivateFolder(std::path::PathBuf);

impl PrivateFolder {
    fn new() -> ResultType<Self> {
        use std::os::unix::ffi::OsStringExt;
        let mut template = b"/tmp/hoptodesk-printer.XXXXXX\0".to_vec();
        if unsafe { libc::mkdtemp(template.as_mut_ptr() as *mut libc::c_char) }.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        template.pop();
        Ok(Self(std::ffi::OsString::from_vec(template).into()))
    }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bind_open_socket(destination: &std::path::Path) -> ResultType<UnixListener> {
    let folder = PrivateFolder::new()?;
    let staged = folder.0.join("sock");
    let listener = UnixListener::bind(&staged)?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o777))?;
    std::fs::rename(&staged, destination)?;
    Ok(listener)
}

pub fn start_print_pipe_server<F: Fn(Vec<u8>) + Send + 'static>(
    callback: F,
) -> ResultType<Sender<()>> {
    let listener = bind_open_socket(std::path::Path::new(PRINTER_SOCKET_PATH))?;
    listener.set_nonblocking(true)?;

    let (stop_tx, stop_rx) = channel::<()>();
    std::thread::spawn(move || {
        log::info!("Print socket server listening on {}", PRINTER_SOCKET_PATH);
        loop {
            if stop_rx.try_recv().is_ok() {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Some(data) = read_print_job(stream) {
                        log::info!("Received print job: {} bytes", data.len());
                        callback(data);
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_secs(1));
                }
                Err(e) => {
                    log::error!("Accept error: {}", e);
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        let _ = std::fs::remove_file(PRINTER_SOCKET_PATH);
        log::info!("Print socket server stopped");
    });

    Ok(stop_tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_planted_at_the_socket_name_is_replaced_not_followed() {
        use std::os::unix::fs::FileTypeExt;
        let folder = PrivateFolder::new().unwrap();
        let victim = folder.0.join("victim");
        std::fs::write(&victim, b"x").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();
        let name = folder.0.join("printer.sock");
        std::os::unix::fs::symlink(&victim, &name).unwrap();
        let _listener = bind_open_socket(&name).unwrap();
        assert_eq!(std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777, 0o600);
        let socket = std::fs::symlink_metadata(&name).unwrap();
        assert!(socket.file_type().is_socket());
        assert_eq!(socket.permissions().mode() & 0o777, 0o777);
        assert!(UnixStream::connect(&name).is_ok());
    }

    #[test]
    fn only_the_print_system_may_send() {
        assert!(may_send_print_job(Some(0)));
        assert!(may_send_print_job(Some(unsafe { libc::geteuid() } as u32)));
        assert!(!may_send_print_job(Some(54321)));
        assert!(!may_send_print_job(None));
    }
}
