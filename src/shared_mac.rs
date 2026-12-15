use crate::ipc::{self, Data, DataSessionAgent};
use hbb_common::{
    log,
    tokio::{self, sync::oneshot},
};
use crate::platform::macos::{daemon_target, launchctl};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Mutex;

const MARKER: &str = "shared-mac";
const HOST_ARG: &str = "--service";
const AGENT_ARG: &str = "--server";
pub const CAPTURE_ARG: &str = "--session-agent";
pub const COMMAND: &str = "--shared-mac";
const ROOT: u32 = 0;
const ROOT_FILE_MODE: u32 = 0o644;
const CONSOLE: &str = "/dev/console";
const MAX_IDLE_PER_USER: usize = 4;
const HELLO_TIMEOUT_MS: u64 = 5000;
const HELLO_FRAME_BYTES: usize = 4096;
const MAX_HANDSHAKES: usize = 16;
const ACCEPT_ERROR_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);
const MAX_CAPTURE_FRAME_BYTES: usize = 32 * 1024 * 1024;
const MAX_PASSWORD_INPUT: u64 = 512;
const DAEMON_STOP_WAIT_TRIES: u32 = 20;
const LISTENER_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

fn marker_path() -> PathBuf {
    crate::device_link::path().with_file_name(MARKER)
}

fn only_root_can_change(meta: &std::fs::Metadata) -> bool {
    crate::platform::writable_only_by(meta, ROOT)
}

fn marker_is_set() -> bool {
    let marker = marker_path();
    let folder_is_roots = marker
        .parent()
        .and_then(|dir| std::fs::symlink_metadata(dir).ok())
        .map_or(false, |meta| meta.is_dir() && only_root_can_change(&meta));
    folder_is_roots
        && std::fs::symlink_metadata(marker).map_or(false, |meta| meta.is_file() && only_root_can_change(&meta))
}

pub fn still_on() -> bool {
    marker_is_set()
}

pub fn admin_password_is_set() -> bool {
    crate::device_link::refresh_settings();
    hbb_common::config::Config::permanent_password_is_pinned()
        && !hbb_common::config::Config::get_permanent_password().is_empty()
}

fn first_arg_is(arg: &str) -> bool {
    std::env::args().nth(1).as_deref() == Some(arg)
}

lazy_static::lazy_static! {
    static ref MODE_ON: bool = marker_is_set();
    static ref IS_HOST: bool = *MODE_ON && crate::platform::runs_as_root() && first_arg_is(HOST_ARG);
    static ref IDLE: Mutex<Vec<Idle>> = Mutex::new(Vec::new());
}

static HANDSHAKES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Handshake;

impl Handshake {
    fn begin() -> Option<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        HANDSHAKES
            .fetch_update(SeqCst, SeqCst, |open| (open < MAX_HANDSHAKES).then_some(open + 1))
            .ok()
            .map(|_| Self)
    }
}

impl Drop for Handshake {
    fn drop(&mut self) {
        HANDSHAKES.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn mode_on() -> bool {
    *MODE_ON
}

pub fn is_host() -> bool {
    *IS_HOST
}

pub fn agent_becomes_capture_process() -> bool {
    mode_on() && first_arg_is(AGENT_ARG)
}

pub fn console_uid() -> Option<u32> {
    std::fs::metadata(CONSOLE).ok().map(|meta| meta.uid())
}

type Handover = oneshot::Sender<ipc::Connection>;

struct Idle {
    uid: u32,
    claim: oneshot::Sender<Handover>,
}

fn admits(peer_uid: u32, console: Option<u32>) -> bool {
    peer_uid == ROOT || Some(peer_uid) == console
}

fn park(uid: u32, claim: oneshot::Sender<Handover>) -> bool {
    let mut idle = IDLE.lock().unwrap();
    idle.retain(|entry| !entry.claim.is_closed());
    if idle.iter().filter(|entry| entry.uid == uid).count() >= MAX_IDLE_PER_USER {
        return false;
    }
    idle.push(Idle { uid, claim });
    true
}

fn take_idle(uid: u32) -> Option<Idle> {
    let mut idle = IDLE.lock().unwrap();
    idle.retain(|entry| !entry.claim.is_closed());
    let index = idle.iter().position(|entry| entry.uid == uid)?;
    Some(idle.remove(index))
}

pub async fn claim_console_capture() -> Option<(u32, ipc::Connection)> {
    let uid = console_uid()?;
    while let Some(entry) = take_idle(uid) {
        let (handover, handed) = oneshot::channel();
        if entry.claim.send(handover).is_err() {
            continue;
        }
        if let Ok(conn) = handed.await {
            return Some((uid, conn));
        }
    }
    None
}

async fn admit(mut conn: ipc::Connection, handshake: Handshake) {
    let Some(uid) = conn.peer_uid() else {
        return;
    };
    if !admits(uid, console_uid()) {
        log::debug!("A capture process of user {} waits: that user is not at the console", uid);
        return;
    }
    if !conn.peer_is_own_app("capture") {
        log::warn!("Refused a capture process of user {}: it is not this app", uid);
        return;
    }
    conn.limit_frame_size(HELLO_FRAME_BYTES);
    match conn.next_timeout(HELLO_TIMEOUT_MS).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::Hello { sid, .. }))) if sid == uid => {}
        _ => {
            log::warn!("Dropped a capture process of user {} that did not introduce itself", uid);
            return;
        }
    }
    let (claim, claimed) = oneshot::channel::<Handover>();
    if !park(uid, claim) {
        log::warn!("Dropped a capture process of user {}: too many wait already", uid);
        return;
    }
    drop(handshake);
    log::info!("A capture process of user {} waits for a session", uid);
    tokio::select! {
        _ = conn.next() => {
            log::info!("A waiting capture process of user {} went away", uid);
        }
        handover = claimed => {
            if let Ok(handover) = handover {
                conn.limit_frame_size(MAX_CAPTURE_FRAME_BYTES);
                handover.send(conn).ok();
            }
        }
    }
}

async fn listen() {
    loop {
        match ipc::new_capture_host_listener() {
            Ok(mut incoming) => {
                while let Some(stream) = incoming.next().await {
                    match (stream, Handshake::begin()) {
                        (Ok(stream), Some(handshake)) => {
                            tokio::spawn(admit(ipc::Connection::new(stream), handshake));
                        }
                        (Ok(_), None) => tokio::time::sleep(ACCEPT_ERROR_PAUSE).await,
                        (Err(e), _) => {
                            log::warn!("A capture process could not connect: {}", e);
                            tokio::time::sleep(ACCEPT_ERROR_PAUSE).await;
                        }
                    }
                }
                log::error!("The listener for capture processes ended");
            }
            Err(e) => log::error!("No screen can be shown: cannot listen for capture processes: {}", e),
        }
        tokio::time::sleep(LISTENER_RETRY).await;
    }
}

pub fn run_host() {
    log::info!("Shared Mac mode: this root service is the host of this Mac");
    if !admin_password_is_set() {
        log::error!("Shared Mac mode: no administrator password is stored, every sign-in is refused");
    }
    crate::platform::keep_running_when_swap_runs_out();
    crate::common::set_server_running(true);
    serve();
}

#[tokio::main]
async fn serve() {
    tokio::spawn(listen());
    crate::RendezvousMediator::start_all().await;
}

pub fn become_capture_process() -> ! {
    use std::os::unix::process::CommandExt;
    let error = match std::env::current_exe() {
        Ok(exe) => std::process::Command::new(exe).arg(CAPTURE_ARG).exec().to_string(),
        Err(e) => e.to_string(),
    };
    log::error!("Shared Mac mode: could not start the capture process: {}", error);
    std::thread::sleep(std::time::Duration::from_secs(5));
    std::process::exit(1);
}

fn daemon_plist(program: &str) -> String {
    let label = format!("{}_service", crate::platform::macos::service_label());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
    <dict>
        <key>Label</key>
        <string>{label}</string>
        <key>KeepAlive</key>
        <true />
        <key>ThrottleInterval</key>
        <integer>5</integer>
        <key>RunAtLoad</key>
        <true />
        <key>ProgramArguments</key>
        <array>
            <string>{program}</string>
            <string>{HOST_ARG}</string>
        </array>
    </dict>
</plist>
"#
    )
}

fn xml_safe(text: &str) -> bool {
    !text.chars().any(|c| matches!(c, '<' | '>' | '&') || c.is_control())
}

fn write_root_file(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    hbb_common::fs::replace_file(path, content.as_bytes(), ROOT_FILE_MODE)
}

fn stop_daemon(target: &str) {
    launchctl(&["bootout", target]);
    for _ in 0..DAEMON_STOP_WAIT_TRIES {
        if !launchctl(&["print", target]) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

fn as_literal_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len());
    for c in text.chars() {
        if !c.is_ascii_alphanumeric() && c != '/' && c != ' ' && c != '-' && c != '_' {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

fn stop_processes(pattern: &str) {
    std::process::Command::new("/usr/bin/pkill").args(["-f", pattern]).status().ok();
}

fn restart_agents(program: &str) {
    for arg in [AGENT_ARG, CAPTURE_ARG] {
        stop_processes(&format!("^{} {}$", as_literal_pattern(program), arg));
    }
}

fn close_app_windows(program: &str) {
    stop_processes(&format!("^{}( --qs| --noinstall)?$", as_literal_pattern(program)));
}

static TERMINAL_WITH_ECHO: std::sync::OnceLock<hbb_common::libc::termios> = std::sync::OnceLock::new();

extern "C" fn restore_echo_and_quit(_: hbb_common::libc::c_int) {
    use hbb_common::libc;
    if let Some(settings) = TERMINAL_WITH_ECHO.get() {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, settings) };
    }
    unsafe { libc::_exit(130) };
}

fn typed_at_a_terminal() -> bool {
    unsafe { hbb_common::libc::isatty(hbb_common::libc::STDIN_FILENO) == 1 }
}

fn secret_line_from_stdin(prompt: &str) -> String {
    use hbb_common::libc;
    use std::io::{BufRead, Read, Write};
    let fd = libc::STDIN_FILENO;
    let mut shown = None;
    if typed_at_a_terminal() {
        let mut settings: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut settings) } == 0 {
            TERMINAL_WITH_ECHO.get_or_init(|| settings);
            let quit = restore_echo_and_quit as extern "C" fn(libc::c_int);
            let mut hidden = settings;
            hidden.c_lflag &= !libc::ECHO;
            unsafe {
                libc::signal(libc::SIGINT, quit as libc::sighandler_t);
                libc::signal(libc::SIGTERM, quit as libc::sighandler_t);
                libc::tcsetattr(fd, libc::TCSANOW, &hidden);
            }
            shown = Some(settings);
        }
        print!("{}", prompt);
        std::io::stdout().flush().ok();
    }
    let mut line = String::new();
    std::io::stdin().lock().take(MAX_PASSWORD_INPUT).read_line(&mut line).ok();
    if let Some(settings) = shown {
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &settings);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
        }
        println!();
    }
    line.trim_end_matches(['\r', '\n']).to_owned()
}

fn store_admin_password() -> Result<(), String> {
    let password = zeroize::Zeroizing::new(secret_line_from_stdin("New administrator password for remote access: "));
    if password.is_empty() {
        return Err("no password was given".to_owned());
    }
    if typed_at_a_terminal() {
        let again = zeroize::Zeroizing::new(secret_line_from_stdin("Type it again: "));
        if *again != *password {
            return Err("the two entries are not the same".to_owned());
        }
    }
    crate::device_link::store_password(&password)?;
    if !admin_password_is_set() {
        return Err("the password could not be stored".to_owned());
    }
    Ok(())
}

fn turn_on(program: &str) -> Result<(), String> {
    let marker = marker_path();
    let Some(dir) = marker.parent() else {
        return Err("no folder for the mode file".to_owned());
    };
    crate::platform::ensure_root_only_folder(dir)?;
    if let Err(e) = start_marked_daemon(program, &marker) {
        turn_off(program).ok();
        return Err(format!("{}. Shared Mac mode is off now", e));
    }
    restart_agents(program);
    close_app_windows(program);
    Ok(())
}

fn start_marked_daemon(program: &str, marker: &std::path::Path) -> Result<(), String> {
    write_root_file(marker, "").map_err(|e| format!("{}: {}", marker.display(), e))?;
    let plist = crate::platform::macos::daemon_plist_path();
    write_root_file(std::path::Path::new(&plist), &daemon_plist(program)).map_err(|e| format!("{}: {}", plist, e))?;
    let target = daemon_target();
    stop_daemon(&target);
    if !launchctl(&["bootstrap", "system", &plist]) && !launchctl(&["kickstart", "-k", &target]) {
        return Err("the root service did not start".to_owned());
    }
    Ok(())
}

fn turn_off(program: &str) -> Result<(), String> {
    let plist = crate::platform::macos::daemon_plist_path();
    stop_daemon(&daemon_target());
    for path in [PathBuf::from(&plist), marker_path()] {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {}", path.display(), e)),
            _ => {}
        }
    }
    ipc::remove_capture_host_socket();
    restart_agents(program);
    Ok(())
}

pub fn run_command(args: &[String]) -> i32 {
    let action = args.first().map(String::as_str);
    let wanted = match action {
        Some("on") => true,
        Some("off") => false,
        Some("password") => marker_is_set(),
        Some("status") => {
            println!("Shared Mac mode is {}", if marker_is_set() { "on" } else { "off" });
            return 0;
        }
        _ => {
            println!("Usage: sudo {} on|off|password|status", COMMAND);
            return 2;
        }
    };
    if !crate::platform::runs_as_root() {
        println!("Run this command with sudo");
        return 5;
    }
    if !crate::platform::is_installed() {
        println!("Run this command from the installed app in /Applications");
        return 6;
    }
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.canonicalize().ok())
        .and_then(|exe| exe.to_str().map(str::to_owned));
    let program = match program {
        Some(program) if xml_safe(&program) => program,
        _ => {
            println!("The path of this app cannot be used");
            return 6;
        }
    };
    if wanted && !std::path::Path::new(&crate::platform::macos::agent_plist_path()).exists() {
        println!("Install the app's service first: the mode needs it");
        return 6;
    }
    if action == Some("password") && !wanted {
        println!("Shared Mac mode is off");
        return 6;
    }
    if wanted {
        if let Err(e) = store_admin_password() {
            println!("The administrator password was not set: {}", e);
            return 6;
        }
    }
    if action == Some("password") {
        println!("The administrator password is set");
        return 0;
    }
    let done = if wanted { turn_on(&program) } else { turn_off(&program) };
    match done {
        Ok(()) => {
            println!("Shared Mac mode is {}", if wanted { "on" } else { "off" });
            0
        }
        Err(e) => {
            println!("Shared Mac mode could not be turned {}: {}", if wanted { "on" } else { "off" }, e);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_root_and_the_console_user_are_admitted() {
        assert!(admits(0, Some(501)));
        assert!(admits(501, Some(501)));
        assert!(!admits(502, Some(501)));
        assert!(!admits(501, None));
        assert!(!admits(501, Some(0)));
    }

    #[test]
    fn a_user_cannot_fill_the_waiting_list() {
        let uid = 4_000_001;
        let mut kept = Vec::new();
        for _ in 0..MAX_IDLE_PER_USER {
            let (claim, claimed) = oneshot::channel::<Handover>();
            assert!(park(uid, claim));
            kept.push(claimed);
        }
        let (claim, _claimed) = oneshot::channel::<Handover>();
        assert!(!park(uid, claim));
        kept.clear();
        let (claim, _claimed) = oneshot::channel::<Handover>();
        assert!(park(uid, claim));
        assert!(take_idle(uid).is_some());
        assert!(take_idle(uid).is_none());
    }

    #[test]
    fn the_daemon_file_names_the_host_command() {
        let plist = daemon_plist("/Applications/Example.app/Contents/MacOS/example");
        assert!(plist.contains("<string>/Applications/Example.app/Contents/MacOS/example</string>"));
        assert!(plist.contains("<string>--service</string>"));
        assert!(xml_safe("/Applications/Example App.app/Contents/MacOS/example"));
        assert!(!xml_safe("/Applications/<x>.app"));
    }

    #[test]
    fn the_app_path_is_matched_as_plain_text() {
        assert_eq!(
            as_literal_pattern("/Applications/Example (2).app/Contents/MacOS/ex+ample"),
            "/Applications/Example \\(2\\)\\.app/Contents/MacOS/ex\\+ample"
        );
    }

    #[test]
    fn handshakes_are_capped() {
        let held: Vec<Handshake> = std::iter::from_fn(Handshake::begin).take(MAX_HANDSHAKES * 2).collect();
        assert_eq!(held.len(), MAX_HANDSHAKES);
        drop(held);
        assert!(Handshake::begin().is_some());
    }
}
