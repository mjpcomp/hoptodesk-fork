use hbb_common::{
    log,
    tokio::{self, net::TcpStream, sync::Notify},
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const SUSPEND_HOLD_MAX: Duration = Duration::from_secs(120);
const WAKE_POLL: Duration = Duration::from_millis(250);
const CLOCK_JUMP: Duration = Duration::from_secs(15);
const FIN_FLUSH: Duration = Duration::from_millis(200);
const GOODBYE_WAIT: Duration = Duration::from_millis(400);
const GOODBYE_POLL: Duration = Duration::from_millis(10);
const QUICK_RETRY_AFTER_WAKE: Duration = Duration::from_secs(60);

static SUSPENDED: AtomicBool = AtomicBool::new(false);
#[cfg_attr(not(windows), allow(dead_code))]
static NEXT_LINK: AtomicU64 = AtomicU64::new(1);
static LINKS: Mutex<Vec<Link>> = Mutex::new(Vec::new());
static WOKE_AT: Mutex<Option<Instant>> = Mutex::new(None);
static WOKE: Notify = Notify::const_new();
static SLEEPING: Notify = Notify::const_new();

struct Link {
    id: u64,
    name: &'static str,
    socket: std::net::TcpStream,
    says_goodbye: bool,
}

pub struct LinkGuard(u64);

fn links() -> std::sync::MutexGuard<'static, Vec<Link>> {
    LINKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Drop for LinkGuard {
    fn drop(&mut self) {
        links().retain(|link| link.id != self.0);
    }
}

#[cfg(windows)]
fn duplicate_socket(ws: &WebSocketStream<MaybeTlsStream<TcpStream>>) -> std::io::Result<std::net::TcpStream> {
    use std::os::windows::io::AsSocket;
    let tcp: &TcpStream = match ws.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::NativeTls(tls) => tls.get_ref().get_ref().get_ref(),
        #[allow(unreachable_patterns)]
        _ => return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "unknown stream type")),
    };
    Ok(std::net::TcpStream::from(tcp.as_socket().try_clone_to_owned()?))
}

pub fn track(name: &'static str, ws: &WebSocketStream<MaybeTlsStream<TcpStream>>) -> Option<LinkGuard> {
    track_link(name, ws, false)
}

pub fn track_with_goodbye(name: &'static str, ws: &WebSocketStream<MaybeTlsStream<TcpStream>>) -> Option<LinkGuard> {
    track_link(name, ws, true)
}

fn track_link(
    name: &'static str,
    ws: &WebSocketStream<MaybeTlsStream<TcpStream>>,
    says_goodbye: bool,
) -> Option<LinkGuard> {
    #[cfg(not(windows))]
    {
        let _ = (name, ws, says_goodbye);
        None
    }
    #[cfg(windows)]
    {
        let socket = match duplicate_socket(ws) {
            Ok(socket) => socket,
            Err(e) => {
                log::warn!("[power] cannot watch the {} link: {}", name, e);
                return None;
            }
        };
        let id = NEXT_LINK.fetch_add(1, Ordering::SeqCst);
        let mut links = links();
        if SUSPENDED.load(Ordering::SeqCst) {
            let _ = socket.shutdown(std::net::Shutdown::Both);
            log::info!("[power] {} opened while going to sleep: closed", name);
        }
        links.push(Link { id, name, socket, says_goodbye });
        Some(LinkGuard(id))
    }
}

pub fn is_suspended() -> bool {
    SUSPENDED.load(Ordering::SeqCst)
}

pub fn going_down(reason: &str) {
    let started = Instant::now();
    SUSPENDED.store(true, Ordering::SeqCst);
    SLEEPING.notify_waiters();
    let saying_goodbye: Vec<u64> = links().iter().filter(|link| link.says_goodbye).map(|link| link.id).collect();
    while started.elapsed() < GOODBYE_WAIT
        && links().iter().any(|link| saying_goodbye.contains(&link.id))
    {
        std::thread::sleep(GOODBYE_POLL);
    }
    let goodbyes_missing = links().iter().filter(|link| saying_goodbye.contains(&link.id)).count();
    let mut names = Vec::new();
    for link in links().iter() {
        if link.socket.shutdown(std::net::Shutdown::Both).is_ok() {
            names.push(link.name);
        }
    }
    let said_goodbye = saying_goodbye.len() - goodbyes_missing;
    if !names.is_empty() || said_goodbye > 0 {
        std::thread::sleep(FIN_FLUSH);
    }
    log::info!(
        "[power] {}: {} link(s) said goodbye, {} closed{} in {} ms",
        reason,
        said_goodbye,
        names.len(),
        if names.is_empty() { String::new() } else { format!(" ({})", names.join(", ")) },
        started.elapsed().as_millis()
    );
}

pub async fn going_to_sleep() {
    loop {
        let notified = SLEEPING.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if SUSPENDED.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }
}

pub fn resumed(reason: &str) {
    if let Ok(mut woke) = WOKE_AT.lock() {
        *woke = Some(Instant::now());
    }
    let was_waiting = SUSPENDED.swap(false, Ordering::SeqCst);
    WOKE.notify_waiters();
    log::info!("[power] {}{}", reason, if was_waiting { ": reconnecting" } else { "" });
}

pub fn recently_woke() -> bool {
    WOKE_AT
        .lock()
        .ok()
        .and_then(|woke| *woke)
        .map_or(false, |at| at.elapsed() < QUICK_RETRY_AFTER_WAKE)
}

pub async fn wait_until_awake() -> bool {
    if !SUSPENDED.load(Ordering::SeqCst) {
        return false;
    }
    let started = Instant::now();
    let mut last_clock = SystemTime::now();
    loop {
        tokio::time::sleep(WAKE_POLL).await;
        if !SUSPENDED.load(Ordering::SeqCst) {
            break;
        }
        let clock = SystemTime::now();
        let jump = clock.duration_since(last_clock).unwrap_or_default();
        last_clock = clock;
        if jump >= CLOCK_JUMP {
            resumed("clock jumped after sleep");
            break;
        }
        if started.elapsed() >= SUSPEND_HOLD_MAX {
            resumed("no resume notice");
            break;
        }
    }
    true
}

pub async fn woke() {
    WOKE.notified().await
}

pub async fn nap(duration: Duration) {
    tokio::select! {
        _ = tokio::time::sleep(duration) => {}
        _ = woke() => {}
    }
}

#[cfg(windows)]
mod watch_window {
    use std::sync::atomic::{AtomicBool, Ordering};
    use winapi::shared::minwindef::{LPARAM, LRESULT, TRUE, UINT, WPARAM};
    use winapi::shared::windef::HWND;
    use winapi::um::libloaderapi::GetModuleHandleW;
    use winapi::um::winuser::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassExW,
        TranslateMessage, ENDSESSION_CLOSEAPP, ENDSESSION_LOGOFF, MSG, PBT_APMRESUMEAUTOMATIC,
        PBT_APMRESUMECRITICAL, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, WM_ENDSESSION, WM_POWERBROADCAST,
        WNDCLASSEXW, WS_POPUP,
    };

    static WATCHING: AtomicBool = AtomicBool::new(false);

    fn hold_service_restarts() {
        if !crate::is_server() {
            return;
        }
        if let Err(e) = crate::ipc::tell_service_windows_shuts_down() {
            hbb_common::log::warn!("[power] could not tell the service that Windows is shutting down: {}", e);
        }
    }

    unsafe extern "system" fn watcher_proc(hwnd: HWND, msg: UINT, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_POWERBROADCAST => {
                match wparam {
                    PBT_APMSUSPEND => super::going_down("sleep"),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL => {
                        super::resumed("wake")
                    }
                    _ => {}
                }
                TRUE as LRESULT
            }
            WM_ENDSESSION => {
                if wparam != 0 && (lparam as u32) & (ENDSESSION_LOGOFF | ENDSESSION_CLOSEAPP) == 0 {
                    super::going_down("shutdown");
                    hold_service_restarts();
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn start() {
        if WATCHING.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(|| unsafe {
            let class: Vec<u16> = "HopToDeskPowerWatch\0".encode_utf16().collect();
            let instance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as UINT;
            wc.lpfnWndProc = Some(watcher_proc);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            );
            if hwnd.is_null() {
                hbb_common::log::warn!("[power] could not create the power watch window");
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }
}

pub fn watch() {
    #[cfg(windows)]
    watch_window::start();
}
