use crate::ipc::{self, Data, DataSessionAgent};
use hbb_common::{
    log,
    tokio::{self, sync::oneshot},
};
use crate::platform::macos::{daemon_target, launchctl};
use hbb_common::config::{Config, Config2};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

const MARKER: &str = "shared-mac";
const OWN_FOLDER: &str = "shared-mac-data";
const NETWORK_FILE: &str = "api.json";
const HOST_ARG: &str = "--service";
const AGENT_ARG: &str = "--server";
pub const CAPTURE_ARG: &str = "--session-agent";
pub const COMMAND: &str = "--shared-mac";
const AFTER_INSTALL: &str = "after-install";
const AFTER_UNINSTALL: &str = "after-uninstall";
const MODE_IS_OFF: i32 = 3;
const CHANGE_RUNNING: i32 = 9;
const ROOT: u32 = 0;
const FIRST_PERSON: u32 = 500;
const ROOT_FILE_MODE: u32 = 0o644;
const CONSOLE: &str = "/dev/console";
const MAX_IDLE_PER_USER: usize = 4;
const HELLO_TIMEOUT_MS: u64 = 5000;
const HELLO_FRAME_BYTES: usize = 4096;
const MAX_HANDSHAKES: usize = 16;
const MAX_WINDOWS: usize = 16;
const MAX_TICKET_CALLS: usize = 4;
const WINDOW_IDLE_MS: u64 = 10_000;
const HOST_ANSWER_MS: u64 = 1000;
pub const ONE_TIME_PASSWORD: &str = "temporary-password";
const CONSOLE_CHECK: std::time::Duration = std::time::Duration::from_secs(1);
const MAX_ID_CHARS: usize = 64;
const ACCEPT_ERROR_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);
const MAX_CAPTURE_FRAME_BYTES: usize = 32 * 1024 * 1024;
const MAX_PASSWORD_INPUT: u64 = 512;
const DAEMON_STOP_WAIT_TRIES: u32 = 20;
const LISTENER_RETRY: std::time::Duration = std::time::Duration::from_secs(10);
const HOST_RESTART_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
const MANAGED_KEY: &str = "shared_mac";
const MANAGED_ACTION: &str = "managed";
const MANAGED_BY_ORGANIZATION: i32 = 8;
const FROM_ARG: &str = "--from";
const KEEP_WINDOW_ARG: &str = "--keep-window";
pub const PASSWORD_FILE: &str = "password";
pub const CODE_FILE: &str = "code";
const MAX_CODE_INPUT: u64 = 256;
pub const RESULT_PREFIX: &str = "@shared-mac ";
const LOCK_FILE: &str = "shared-mac.lock";
const KEPT_WINDOW_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

pub fn managed_choice() -> Option<bool> {
    crate::mac_update::managed_switch(Path::new(crate::mac_update::MANAGED_SETTINGS), MANAGED_KEY)
}

pub fn offered() -> bool {
    crate::platform::is_installed() && Path::new(&crate::platform::macos::agent_plist_path()).exists()
}

fn marker_path() -> PathBuf {
    crate::device_link::folder().join(MARKER)
}

fn own_folder() -> PathBuf {
    crate::device_link::folder().join(OWN_FOLDER)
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

fn usable_id(text: &str) -> Option<String> {
    let id = text.trim();
    let usable = !id.is_empty()
        && id.len() <= MAX_ID_CHARS
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    usable.then(|| id.to_owned())
}

pub fn shared_id() -> Option<String> {
    if !marker_is_set() {
        return None;
    }
    usable_id(&std::fs::read_to_string(marker_path()).ok()?)
}

fn only_root_can_open(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .map_or(false, |meta| meta.is_dir() && only_root_can_change(&meta) && meta.mode() & 0o077 == 0)
}

fn own_folder_to_use() -> Option<PathBuf> {
    let dir = own_folder();
    let complete = crate::platform::runs_as_root()
        && shared_id().is_some()
        && only_root_can_open(&dir)
        && std::fs::symlink_metadata(Config::file_in_dir(&dir)).map_or(false, |meta| meta.is_file());
    complete.then_some(dir)
}

pub fn own_settings_folder() -> Option<PathBuf> {
    OWN_FOLDER_IN_USE.clone()
}

fn changes_the_settings_of_the_host(args: &[String]) -> bool {
    let command = args.first().map_or("", String::as_str);
    matches!(command, "--enroll" | "--unenroll" | "--import-settings")
        || command == COMMAND && args.get(1).map_or(false, |action| action == "password")
}

pub fn use_own_settings_folder() -> bool {
    if let Some(dir) = own_settings_folder() {
        Config::use_settings_dir(dir);
        return true;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if mode_on() && crate::platform::runs_as_root() && changes_the_settings_of_the_host(&args) {
        println!("Shared Mac mode has no settings it can use. Run {} on again first", COMMAND);
        return false;
    }
    true
}

pub fn admin_password_is_set() -> bool {
    crate::device_link::refresh_settings();
    Config::permanent_password_is_pinned() && !Config::get_permanent_password().is_empty()
}

fn first_arg_is(arg: &str) -> bool {
    std::env::args().nth(1).as_deref() == Some(arg)
}

lazy_static::lazy_static! {
    static ref MODE_ON: bool = marker_is_set();
    static ref IS_HOST: bool = *MODE_ON && crate::platform::runs_as_root() && first_arg_is(HOST_ARG);
    static ref IDLE: Mutex<Vec<Idle>> = Mutex::new(Vec::new());
    static ref LINK_PARKED: tokio::sync::Notify = tokio::sync::Notify::new();
    static ref OWN_FOLDER_IN_USE: Option<PathBuf> = own_folder_to_use();
}

static HANDSHAKES: AtomicUsize = AtomicUsize::new(0);
static WINDOWS: AtomicUsize = AtomicUsize::new(0);
static TICKET_CALLS: AtomicUsize = AtomicUsize::new(0);
static PASSWORD_MADE_FOR: Mutex<Option<Option<u32>>> = Mutex::new(None);
static PRIVACY_OWNER: AtomicI32 = AtomicI32::new(NO_PRIVACY_OWNER);
static HOST_RUNTIME: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();
const NO_PRIVACY_OWNER: i32 = 0;

struct Slot(&'static AtomicUsize);

impl Slot {
    fn take(open: &'static AtomicUsize, most: usize) -> Option<Self> {
        open.fetch_update(SeqCst, SeqCst, |now| (now < most).then_some(now + 1)).ok().map(|_| Self(open))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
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

pub fn service_is_complete(agent_file: bool, daemon_file: bool) -> bool {
    service_complete_for(still_on(), agent_file, daemon_file)
}

fn service_complete_for(mode: bool, agent_file: bool, daemon_file: bool) -> bool {
    agent_file && daemon_file == mode
}

pub fn console_uid() -> Option<u32> {
    std::fs::metadata(CONSOLE).ok().map(|meta| meta.uid())
}

type Handover = oneshot::Sender<ipc::Connection>;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LinkKind {
    Screen,
    Files,
    Terminal,
    Tunnel,
    Window,
    Tools,
}

impl LinkKind {
    pub fn opens_at_the_login_window(self) -> bool {
        matches!(self, LinkKind::Screen | LinkKind::Tools)
    }
}

struct Idle {
    uid: u32,
    kind: LinkKind,
    claim: oneshot::Sender<Handover>,
}

fn admits(peer_uid: u32, console: Option<u32>) -> bool {
    peer_uid == ROOT || Some(peer_uid) == console
}

fn park(uid: u32, kind: LinkKind, claim: oneshot::Sender<Handover>) -> bool {
    let mut idle = IDLE.lock().unwrap();
    idle.retain(|entry| !entry.claim.is_closed());
    if idle.iter().filter(|entry| entry.uid == uid && entry.kind == kind).count() >= MAX_IDLE_PER_USER {
        return false;
    }
    idle.push(Idle { uid, kind, claim });
    drop(idle);
    LINK_PARKED.notify_waiters();
    true
}

pub fn link_parked() -> tokio::sync::futures::Notified<'static> {
    LINK_PARKED.notified()
}

fn take_idle(uid: u32, kind: LinkKind) -> Option<Idle> {
    let mut idle = IDLE.lock().unwrap();
    idle.retain(|entry| !entry.claim.is_closed());
    let index = idle.iter().position(|entry| entry.uid == uid && entry.kind == kind)?;
    Some(idle.remove(index))
}

pub async fn claim_console_capture() -> Option<(u32, ipc::Connection)> {
    claim_console(LinkKind::Screen).await
}

pub fn window_postfix() -> String {
    window_postfix_for(mode_on(), unsafe { hbb_common::libc::geteuid() } as u32)
}

fn window_postfix_for(mode: bool, uid: u32) -> String {
    if mode {
        format!("_cm_{}", uid)
    } else {
        "_cm".to_owned()
    }
}

pub async fn claim_console_window() -> Option<(u32, ipc::Connection)> {
    claim_console(LinkKind::Window).await
}

pub fn user_name_of(uid: u32) -> Option<String> {
    let mut entry: hbb_common::libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut hbb_common::libc::passwd = std::ptr::null_mut();
    let mut buffer = vec![0 as hbb_common::libc::c_char; 4096];
    let status = unsafe {
        hbb_common::libc::getpwuid_r(uid, &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found)
    };
    if status != 0 || found.is_null() || entry.pw_name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) };
    Some(name.to_string_lossy().into_owned()).filter(|name| !name.is_empty())
}

pub fn person_at_console() -> Option<u32> {
    password_holder(console_uid())
}

pub fn print_job_of_person_at_console(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    let person = person_at_console()?;
    let sender = print_job_sender(stream)?;
    (user_name_of(person)? == sender).then_some(person)
}

fn print_job_sender(stream: &std::os::unix::net::UnixStream) -> Option<String> {
    use std::os::unix::io::AsRawFd;
    let helper = peer_pid(stream.as_raw_fd())?;
    let backend = process_columns(helper, "ppid=")?.parse::<i32>().ok()?;
    job_user_of_backend(&process_columns(backend, "uid=,args=")?, &crate::platform::macos::cups_backend_path())
}

fn peer_pid(fd: i32) -> Option<i32> {
    let mut pid: hbb_common::libc::pid_t = 0;
    let mut len = std::mem::size_of::<hbb_common::libc::pid_t>() as hbb_common::libc::socklen_t;
    let status = unsafe {
        hbb_common::libc::getsockopt(
            fd,
            hbb_common::libc::SOL_LOCAL,
            hbb_common::libc::LOCAL_PEERPID,
            &mut pid as *mut _ as *mut hbb_common::libc::c_void,
            &mut len,
        )
    };
    (status == 0 && pid > 0).then_some(pid)
}

fn process_columns(pid: i32, columns_without_headers: &str) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-ww", "-o", columns_without_headers, "-p", &pid.to_string()])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn job_user_of_backend(uid_and_args: &str, backend: &str) -> Option<String> {
    let mut words = uid_and_args.split_whitespace();
    (words.next()? == "0").then_some(())?;
    words.next()?;
    (words.next()? == backend).then_some(())?;
    words.next()?.parse::<u32>().ok()?;
    words.next().map(str::to_owned)
}

pub async fn claim_console(kind: LinkKind) -> Option<(u32, ipc::Connection)> {
    let uid = console_uid()?;
    if !kind.opens_at_the_login_window() && password_holder(Some(uid)).is_none() {
        return None;
    }
    while let Some(entry) = take_idle(uid, kind) {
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

pub fn privacy_owner() -> Option<i32> {
    Some(PRIVACY_OWNER.load(SeqCst)).filter(|conn_id| *conn_id != NO_PRIVACY_OWNER)
}

pub fn privacy_turned_on_by(conn_id: i32) {
    PRIVACY_OWNER.store(conn_id, SeqCst);
}

pub fn privacy_left_by(conn_id: i32) -> bool {
    conn_id != NO_PRIVACY_OWNER && PRIVACY_OWNER.compare_exchange(conn_id, NO_PRIVACY_OWNER, SeqCst, SeqCst).is_ok()
}

pub fn is_person(uid: u32) -> bool {
    password_holder(Some(uid)).is_some()
}

fn password_holder(console: Option<u32>) -> Option<u32> {
    console.filter(|uid| *uid >= FIRST_PERSON)
}

fn new_password_when_the_console_changed(made_for: &mut Option<Option<u32>>, console: Option<u32>) {
    if *made_for != Some(console) {
        hbb_common::password_security::update_temporary_password();
        *made_for = Some(console);
    }
}

pub fn one_time_password() -> Option<(u32, String)> {
    let mut made_for = PASSWORD_MADE_FOR.lock().unwrap();
    let console = console_uid();
    new_password_when_the_console_changed(&mut made_for, console);
    let uid = password_holder(console)?;
    if !hbb_common::password_security::temporary_enabled() {
        return None;
    }
    let password = hbb_common::password_security::temporary_password();
    (!password.is_empty()).then_some((uid, password))
}

fn renew_one_time_password(uid: u32) {
    let mut made_for = PASSWORD_MADE_FOR.lock().unwrap();
    let console = console_uid();
    if password_holder(console) == Some(uid) {
        hbb_common::password_security::update_temporary_password();
        *made_for = Some(console);
    }
}

fn keep_the_marker_current() {
    let Some(id) = usable_id(&Config::get_id()) else {
        return;
    };
    if !still_on() || shared_id().as_ref() == Some(&id) {
        return;
    }
    match write_root_file(&marker_path(), &id) {
        Ok(()) => log::info!("Shared Mac mode: the ID of this Mac is now {}", id),
        Err(e) => log::error!("Shared Mac mode: the new ID {} was not stored for the users: {}", id, e),
    }
}

fn watch_the_console() {
    loop {
        one_time_password();
        keep_the_marker_current();
        std::thread::sleep(CONSOLE_CHECK);
    }
}

fn answer_for_a_window(uid: u32, asked: Data) -> Option<Data> {
    match asked {
        Data::OnlineStatus(_) => Some(Data::OnlineStatus(Some((hbb_common::config::get_online_state(), true)))),
        Data::Config((name, value)) if name == ONE_TIME_PASSWORD => {
            if value.is_some() {
                renew_one_time_password(uid);
            }
            let password = one_time_password().filter(|(holder, _)| *holder == uid).map(|(_, password)| password);
            Some(Data::Config((name, Some(password.unwrap_or_default()))))
        }
        _ => None,
    }
}

async fn serve_a_window(mut conn: ipc::Connection, uid: u32, first: Data) {
    let Some(_window) = Slot::take(&WINDOWS, MAX_WINDOWS) else {
        log::warn!("Dropped a window of user {}: too many are connected", uid);
        return;
    };
    let mut asked = Some(first);
    while let Some(question) = asked.take() {
        if !admits(uid, console_uid()) {
            return;
        }
        let Some(answer) = answer_for_a_window(uid, question) else {
            return;
        };
        if conn.send(&answer).await.is_err() {
            return;
        }
        asked = conn.next_timeout(WINDOW_IDLE_MS).await.ok().flatten();
    }
}

pub struct HostStatus {
    pub online: i64,
    pub one_time_password: String,
}

pub async fn ask_host(host: &mut ipc::CaptureHost, new_password: bool) -> Option<HostStatus> {
    host.send(&Data::OnlineStatus(None)).await.ok()?;
    let Data::OnlineStatus(Some((online, _))) = host.next_timeout(HOST_ANSWER_MS).await.ok()?? else {
        return None;
    };
    let request = new_password.then(String::new);
    host.send(&Data::Config((ONE_TIME_PASSWORD.to_owned(), request))).await.ok()?;
    let Data::Config((_, Some(one_time_password))) = host.next_timeout(HOST_ANSWER_MS).await.ok()?? else {
        return None;
    };
    Some(HostStatus { online, one_time_password })
}

async fn admit(mut conn: ipc::Connection, handshake: Slot) {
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
    let kind = match conn.next_timeout(HELLO_TIMEOUT_MS).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::Hello { sid, .. }))) if sid == uid => LinkKind::Screen,
        Ok(Some(Data::SessionAgent(DataSessionAgent::FilesHello { sid }))) if sid == uid && uid != ROOT => LinkKind::Files,
        Ok(Some(Data::SessionAgent(DataSessionAgent::TerminalHello { sid }))) if sid == uid && uid != ROOT => LinkKind::Terminal,
        Ok(Some(Data::SessionAgent(DataSessionAgent::TunnelHello { sid }))) if sid == uid && uid != ROOT => LinkKind::Tunnel,
        Ok(Some(Data::SessionAgent(DataSessionAgent::WindowHello { sid }))) if sid == uid && uid != ROOT => LinkKind::Window,
        Ok(Some(Data::SessionAgent(DataSessionAgent::ToolsHello { sid }))) if sid == uid => LinkKind::Tools,
        Ok(Some(Data::ControlledSessionCount(_))) => {
            let count = crate::Connection::alive_conns().len();
            conn.send(&Data::ControlledSessionCount(count)).await.ok();
            return;
        }
        Ok(Some(Data::SessionAgent(DataSessionAgent::TicketHello { sid }))) if sid == uid && uid != ROOT => {
            drop(handshake);
            let Some(_call) = Slot::take(&TICKET_CALLS, MAX_TICKET_CALLS) else {
                log::warn!("Dropped a ticket request of user {}: too many are running", uid);
                return;
            };
            crate::shared_tickets::serve(conn, uid).await;
            return;
        }
        Ok(Some(Data::InstallUpdate { .. })) => {
            drop(handshake);
            answer_update_request(conn, uid).await;
            return;
        }
        Ok(Some(question @ (Data::OnlineStatus(_) | Data::Config(_)))) => {
            drop(handshake);
            serve_a_window(conn, uid, question).await;
            return;
        }
        _ => {
            log::warn!("Dropped a capture process of user {} that did not introduce itself", uid);
            return;
        }
    };
    let (claim, claimed) = oneshot::channel::<Handover>();
    if !park(uid, kind, claim) {
        log::warn!("Dropped a capture process of user {}: too many wait already", uid);
        return;
    }
    drop(handshake);
    log::info!("A {:?} link of user {} waits for a session", kind, uid);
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

async fn answer_update_request(mut conn: ipc::Connection, uid: u32) {
    log::info!("User {} asked the root service to update the app", uid);
    let answer = tokio::task::spawn_blocking(crate::mac_update::start_release_update)
        .await
        .unwrap_or_else(|_| Err("The update request failed".to_owned()));
    let (output, error) = match answer {
        Ok(output) => (Some(output), None),
        Err(error) => {
            log::warn!("Update for user {} refused: {}", uid, error);
            (None, Some(error))
        }
    };
    conn.send(&Data::InstallUpdate { request: String::new(), output, error }).await.ok();
}

async fn listen() {
    loop {
        match ipc::new_capture_host_listener() {
            Ok(mut incoming) => {
                while let Some(stream) = incoming.next().await {
                    match (stream, Slot::take(&HANDSHAKES, MAX_HANDSHAKES)) {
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

fn wait_for_an_administrator() -> ! {
    log::error!(
        "Shared Mac mode has no ID to use, so this Mac takes no connections. An administrator runs {} on again",
        COMMAND
    );
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

pub fn run_host() {
    log::info!("Shared Mac mode: this root service is the host of this Mac");
    let Some(id) = shared_id().filter(|_| own_settings_folder().is_some()) else {
        wait_for_an_administrator();
    };
    if Config::get_id() != id {
        log::warn!("Shared Mac mode: the stored settings hold another ID, going back to {}", id);
        Config::set_id(&id);
    }
    if !admin_password_is_set() {
        log::error!("Shared Mac mode: no administrator password is stored, only the one-time password opens this Mac");
    }
    crate::platform::keep_running_when_swap_runs_out();
    crate::common::set_server_running(true);
    std::thread::spawn(watch_the_console);
    std::thread::spawn(crate::dashboard::start);
    std::thread::spawn(crate::server::set_up_shared_printer);
    serve();
}

pub fn restart_host_soon() -> Result<String, String> {
    std::thread::spawn(|| {
        std::thread::sleep(HOST_RESTART_DELAY);
        if !launchctl(&["kickstart", "-k", &daemon_target()]) {
            log::error!("Shared Mac mode: the root service did not restart");
        }
    });
    Ok("Service restart requested".to_owned())
}

pub fn host_runtime() -> Option<tokio::runtime::Handle> {
    HOST_RUNTIME.get().cloned()
}

#[tokio::main]
async fn serve() {
    HOST_RUNTIME.set(tokio::runtime::Handle::current()).ok();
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

fn program_is_usable(program: &str, app_name: &str) -> bool {
    program.starts_with(&format!("/Applications/{}.app/", app_name)) && xml_safe(program)
}

pub(crate) fn installed_program() -> Option<String> {
    let program = std::env::current_exe().ok()?.canonicalize().ok()?.to_str()?.to_owned();
    program_is_usable(&program, &crate::get_app_name()).then_some(program)
}

fn host_needs_restoring(root: bool, marker: bool, agent_file: bool, daemon_file: bool) -> bool {
    root && marker && agent_file && !daemon_file
}

pub fn restore_missing_host() {
    let agent_file = std::path::Path::new(&crate::platform::macos::agent_plist_path()).exists();
    let daemon_file = std::path::Path::new(&crate::platform::macos::daemon_plist_path()).exists();
    if !host_needs_restoring(crate::platform::runs_as_root(), marker_is_set(), agent_file, daemon_file) {
        return;
    }
    let restored = installed_program()
        .ok_or_else(|| "the path of this app cannot be used".to_owned())
        .and_then(|program| start_daemon(&program));
    match restored {
        Ok(()) => log::info!("Shared Mac mode: the root service was missing and runs again"),
        Err(e) => log::error!("Shared Mac mode: the root service is missing and was not started again: {}", e),
    }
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

fn window_command_lines(program: &str) -> [String; 3] {
    [program.to_owned(), format!("{} --qs", program), format!("{} --noinstall", program)]
}

fn windows_to_close(processes: Vec<crate::mac_update::AppProcess>, program: &str, keep: Option<i32>) -> Vec<(i32, u32)> {
    let windows = window_command_lines(program);
    processes
        .into_iter()
        .filter(|p| windows.contains(&p.args) && Some(p.pid) != keep)
        .map(|p| (p.pid, p.uid))
        .collect()
}

struct KeptWindow {
    pid: i32,
    owner: u32,
}

fn kept_window(keep: Option<i32>) -> Option<KeptWindow> {
    let pid = keep?;
    let app = crate::mac_update::installed_app();
    let owner = crate::mac_update::app_processes(&app).into_iter().find(|p| p.pid == pid)?.uid;
    Some(KeptWindow { pid, owner })
}

fn gone_within(pid: i32, wait: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + wait;
    loop {
        if unsafe { hbb_common::libc::kill(pid, 0) } != 0 {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn close_app_windows(program: &str, kept: Option<&KeptWindow>) {
    let app = crate::mac_update::installed_app();
    let keep = kept.map(|window| window.pid);
    let mut owners: Vec<u32> = windows_to_close(crate::mac_update::app_processes(&app), program, keep)
        .into_iter()
        .filter(|(pid, _)| unsafe { hbb_common::libc::kill(*pid, hbb_common::libc::SIGTERM) } == 0)
        .map(|(_, uid)| uid)
        .collect();
    if let Some(window) = kept.filter(|window| gone_within(window.pid, KEPT_WINDOW_WAIT)) {
        owners.push(window.owner);
    }
    owners.sort_unstable();
    owners.dedup();
    if !owners.is_empty() {
        crate::mac_update::reopen_windows(&owners, &app, &crate::device_link::folder());
    }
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

fn handed_file(dir: &Path, name: &str, most: u64) -> Result<Option<zeroize::Zeroizing<String>>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let not_private = || format!("{} is not a private folder of one user", dir.display());
    let folder = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    if !folder.is_dir() || folder.uid() == ROOT || folder.mode() & 0o077 != 0 {
        return Err(not_private());
    }
    let path = dir.join(name);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(hbb_common::libc::O_NOFOLLOW | hbb_common::libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {}", path.display(), e)),
    };
    let meta = file.metadata().map_err(|e| format!("{}: {}", path.display(), e))?;
    if !meta.is_file() || meta.uid() != folder.uid() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
        return Err(not_private());
    }
    let mut text = zeroize::Zeroizing::new(String::new());
    file.take(most).read_to_string(&mut text).map_err(|e| format!("{}: {}", path.display(), e))?;
    Ok(Some(zeroize::Zeroizing::new(text.lines().next().unwrap_or("").to_owned())))
}

fn new_admin_password(from: Option<&Path>) -> Result<zeroize::Zeroizing<String>, String> {
    if let Some(dir) = from {
        let password = handed_file(dir, PASSWORD_FILE, MAX_PASSWORD_INPUT)?.unwrap_or_default();
        return usable_admin_password(password);
    }
    usable_admin_password(zeroize::Zeroizing::new(secret_line_from_stdin("New administrator password for remote access: ")))
        .and_then(|password| {
            if typed_at_a_terminal() {
                let again = zeroize::Zeroizing::new(secret_line_from_stdin("Type it again: "));
                if *again != *password {
                    return Err("the two entries are not the same".to_owned());
                }
            }
            Ok(password)
        })
}

fn usable_admin_password(password: zeroize::Zeroizing<String>) -> Result<zeroize::Zeroizing<String>, String> {
    if password.is_empty() {
        return Err("no password was given".to_owned());
    }
    if !crate::device_link::usable_password(&password) {
        return Err("this password is too long".to_owned());
    }
    Ok(password)
}

fn change_admin_password(from: Option<&Path>) -> Result<(), String> {
    crate::device_link::store_password(&new_admin_password(from)?)?;
    if !admin_password_is_set() {
        return Err("the password could not be stored".to_owned());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
struct KnownId {
    id: String,
    owner: String,
    account: Option<String>,
    folder: Option<PathBuf>,
}

fn account_in(options: &std::collections::HashMap<String, String>) -> Option<String> {
    options.get("dashboard_user_id").filter(|account| !account.is_empty()).cloned()
}

fn home_name(settings_dir: &Path) -> String {
    let home = settings_dir.strip_prefix("/Users").ok().and_then(|rest| rest.iter().next());
    format!("user {}", home.map_or_else(|| "?".into(), |name| name.to_string_lossy()))
}

fn ids_on_this_mac() -> Vec<KnownId> {
    let mut known: Vec<KnownId> = crate::platform::macos::prelogin_owner_config_dirs()
        .into_iter()
        .filter_map(|folder| {
            let id = usable_id(&Config::load_from_dir(&folder)?.id)?;
            let account = Config2::load_from_dir(&folder).and_then(|second| account_in(&second.options));
            Some(KnownId { id, owner: home_name(&folder), account, folder: Some(folder) })
        })
        .collect();
    if let Some(id) = usable_id(&Config::get_id()) {
        known.push(KnownId { id, owner: "the login window".to_owned(), account: None, folder: None });
    }
    known
}

fn id_an_administrator_enrolled() -> Option<KnownId> {
    let link = crate::device_link::pinned()?;
    Some(KnownId {
        id: usable_id(&link.device_id)?,
        owner: "the administrator's dashboard link".to_owned(),
        account: Some(link.account),
        folder: None,
    })
}

fn choose_id(known: &[KnownId], enrolled: Option<KnownId>, asked: Option<&str>) -> Result<KnownId, String> {
    if let Some(asked) = asked {
        return known
            .iter()
            .chain(enrolled.iter())
            .find(|entry| entry.id == asked)
            .cloned()
            .ok_or_else(|| format!("no user of this Mac has the ID {}", asked));
    }
    if let Some(enrolled) = enrolled {
        return Ok(enrolled);
    }
    let linked: Vec<&KnownId> = known.iter().filter(|entry| entry.account.is_some()).collect();
    if linked.iter().any(|entry| entry.account != linked[0].account) {
        let choices: String = linked.iter().map(|entry| format!("\n  {} ({})", entry.id, entry.owner)).collect();
        return Err(format!(
            "the users of this Mac are linked to different dashboard accounts. Pick the ID to keep, for example: {} on {}{}",
            COMMAND, linked[0].id, choices
        ));
    }
    linked.first().copied().or(known.first()).cloned().ok_or_else(|| "this Mac has no ID yet".to_owned())
}

enum SharedIdentity {
    Stored(String),
    New(KnownId),
}

impl SharedIdentity {
    fn id(&self) -> &str {
        match self {
            Self::Stored(id) => id,
            Self::New(from) => &from.id,
        }
    }

    fn find(asked: Option<&str>) -> Result<Self, String> {
        let stored = Some(own_folder())
            .filter(|dir| only_root_can_open(dir))
            .and_then(|dir| usable_id(&Config::load_from_dir(&dir)?.id));
        match stored {
            Some(id) if asked.map_or(true, |asked| asked == id) => Ok(Self::Stored(id)),
            _ => choose_id(&ids_on_this_mac(), id_an_administrator_enrolled(), asked).map(Self::New),
        }
    }
}

fn settings_not_taken_over(options: &std::collections::HashMap<String, String>) -> Vec<&str> {
    let mut names: Vec<&str> = options
        .iter()
        .filter(|(name, value)| !value.is_empty() && (crate::settings_file::is_allowed(name) || *name == "2fa"))
        .map(|(name, _)| if name == "2fa" { "two-factor sign-in" } else { name.as_str() })
        .filter(|name| *name != "unattended-access")
        .collect();
    names.sort_unstable();
    names
}

fn say_what_is_not_taken_over(from: &KnownId) {
    let Some(second) = from.folder.as_ref().and_then(|folder| Config2::load_from_dir(folder)) else {
        return;
    };
    let names = settings_not_taken_over(&second.options);
    if !names.is_empty() {
        println!("Settings of {} that this Mac does not take over: {}", from.owner, names.join(", "));
        println!("Set the ones you need with: --import-settings <file>");
    }
    if from.folder.as_ref().map_or(false, |folder| folder.join(NETWORK_FILE).exists()) {
        println!(
            "The private network of {} is not taken over. The dashboard link sets it again, or copy its {} to {}",
            from.owner,
            NETWORK_FILE,
            own_folder().display()
        );
    }
}

fn make_own_folder() -> Result<PathBuf, String> {
    let dir = own_folder();
    if std::fs::symlink_metadata(&dir).is_err() {
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    }
    if !only_root_can_open(&dir) {
        return Err(format!("{} is not a folder that only root can open", dir.display()));
    }
    Ok(dir)
}

fn clear_own_folder() -> Result<(), String> {
    let dir = own_folder();
    if !only_root_can_open(&dir) {
        return Ok(());
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))
}

fn store_identity(identity: &SharedIdentity, password: Option<&str>) -> Result<(), String> {
    let is_new = matches!(identity, SharedIdentity::New(_));
    if is_new {
        remove_if_there(&marker_path())?;
        clear_own_folder()?;
    }
    let dir = make_own_folder()?;
    if is_new {
        Config::write_new_identity(&dir, identity.id()).map_err(|e| format!("{}: {}", dir.display(), e))?;
    }
    crate::device_link::prepare_shared_mac_file(&dir, password, is_new)
}

fn turn_on(program: &str, identity: &SharedIdentity, password: Option<&str>, keep: Option<i32>) -> Result<(), String> {
    crate::platform::ensure_root_only_folder(&crate::device_link::folder())?;
    let kept = kept_window(keep);
    crate::device_link::keep_going_after_signals();
    stop_host();
    let started = store_identity(identity, password).and_then(|_| start_marked_daemon(program, identity.id()));
    if let Err(e) = started {
        turn_off(program, keep).ok();
        return Err(format!("{}. Shared Mac mode is off now", e));
    }
    restart_agents(program);
    close_app_windows(program, kept.as_ref());
    Ok(())
}

fn start_marked_daemon(program: &str, id: &str) -> Result<(), String> {
    let marker = marker_path();
    write_root_file(&marker, id).map_err(|e| format!("{}: {}", marker.display(), e))?;
    start_daemon(program)
}

pub fn with_host_stopped<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let program = installed_program().ok_or_else(|| "The path of this app cannot be used".to_owned())?;
    stop_host();
    let done = work();
    let started = start_host(&program);
    done.and_then(|value| started.map(|_| value))
}

fn start_daemon(program: &str) -> Result<(), String> {
    let plist = crate::platform::macos::daemon_plist_path();
    write_root_file(std::path::Path::new(&plist), &daemon_plist(program)).map_err(|e| format!("{}: {}", plist, e))?;
    crate::service_signer::pin_job(&plist);
    let target = daemon_target();
    launchctl(&["enable", &target]);
    stop_daemon(&target);
    if !launchctl(&["bootstrap", "system", &plist]) && !launchctl(&["kickstart", "-k", &target]) {
        return Err("the root service did not start".to_owned());
    }
    Ok(())
}

fn remove_if_there(path: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {}", path.display(), e)),
        _ => Ok(()),
    }
}

fn remove_daemon() -> Result<(), String> {
    stop_daemon(&daemon_target());
    remove_if_there(std::path::Path::new(&crate::platform::macos::daemon_plist_path()))?;
    ipc::remove_capture_host_socket();
    Ok(())
}

pub fn stop_host() {
    stop_daemon(&daemon_target());
}

pub fn start_host(program: &str) -> Result<(), String> {
    let started = start_daemon(program);
    restart_agents(program);
    started
}

fn turn_off(program: &str, keep: Option<i32>) -> Result<(), String> {
    let kept = kept_window(keep);
    remove_daemon()?;
    crate::platform::macos::remove_shared_printer();
    remove_if_there(&marker_path())?;
    restart_agents(program);
    close_app_windows(program, kept.as_ref());
    Ok(())
}

fn after_install(program: &str) -> i32 {
    crate::service_signer::pin_job(&crate::platform::macos::agent_plist_path());
    let changed_by_organization = managed_change_needed();
    if changed_by_organization {
        apply_managed_choice(program);
    }
    crate::login_window_watch::install(program);
    crate::login_window_watch::restart();
    if !marker_is_set() {
        return MODE_IS_OFF;
    }
    if changed_by_organization {
        return 0;
    }
    match start_daemon(program) {
        Ok(()) => {
            restart_agents(program);
            println!("Shared Mac mode is on: its root service runs this version");
        }
        Err(e) => println!("Shared Mac mode is on, but {}", e),
    }
    0
}

pub fn managed_change_needed() -> bool {
    change_wanted_by(managed_choice(), marker_is_set())
}

fn change_wanted_by(managed: Option<bool>, on: bool) -> bool {
    managed.map_or(false, |wanted| wanted != on)
}

fn apply_managed_choice(program: &str) -> i32 {
    match (managed_choice(), marker_is_set()) {
        (Some(true), false) => {
            if !std::path::Path::new(&crate::platform::macos::agent_plist_path()).exists() {
                println!("Shared Mac mode waits for the app's service");
                return 6;
            }
            let identity = match SharedIdentity::find(None) {
                Ok(identity) => identity,
                Err(e) => {
                    println!("Shared Mac mode was not turned on: {}", e);
                    return 6;
                }
            };
            say_which_id(&identity);
            match turn_on(program, &identity, None, None) {
                Ok(()) => {
                    println!("Shared Mac mode is on, as your organization set it");
                    say_the_id();
                    0
                }
                Err(e) => {
                    println!("Shared Mac mode could not be turned on: {}", e);
                    1
                }
            }
        }
        (Some(false), true) => match turn_off(program, None) {
            Ok(()) => {
                println!("Shared Mac mode is off, as your organization set it");
                0
            }
            Err(e) => {
                println!("Shared Mac mode could not be turned off: {}", e);
                1
            }
        },
        _ => 0,
    }
}

pub fn run_managed_choice() {
    let Some(program) = installed_program() else {
        return;
    };
    match std::process::Command::new(&program).args([COMMAND, MANAGED_ACTION]).output() {
        Ok(out) => log::info!(
            "Shared Mac mode as the organization set it: exit {:?}, {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).trim()
        ),
        Err(e) => log::error!("Shared Mac mode as the organization set it could not run: {}", e),
    }
}
fn after_uninstall() -> i32 {
    crate::login_window_watch::remove();
    match remove_daemon() {
        Ok(()) => 0,
        Err(e) => {
            println!("The root service of Shared Mac mode was not removed: {}", e);
            1
        }
    }
}

fn status_line(on: bool, daemon_file: bool, agent_file: bool) -> &'static str {
    match (on, daemon_file, agent_file) {
        (false, _, _) => "Shared Mac mode is off",
        (true, true, _) => "Shared Mac mode is on",
        (true, false, true) => {
            "Shared Mac mode is on, but its root service is not installed. It starts again at the next login window, or install the app again"
        }
        (true, false, false) => "Shared Mac mode is on, but its root service is not installed. Install the app again to start it",
    }
}

pub fn install_step() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_step = args.first().map(String::as_str) == Some(COMMAND)
        && matches!(args.get(1).map(String::as_str), Some(AFTER_INSTALL) | Some(AFTER_UNINSTALL));
    is_step.then(|| run_command(&args[1..]))
}

fn say_the_id() {
    if !marker_is_set() {
        return;
    }
    match shared_id() {
        Some(id) => println!("ID of this Mac for every user: {}", id),
        None => println!("This Mac has no shared ID yet. Turn the mode on again"),
    }
    if crate::platform::runs_as_root() {
        let linked = crate::device_link::link_stored_in(&own_folder());
        println!("Dashboard link: {}", if linked { "yes" } else { "no" });
    }
}

fn say_which_id(identity: &SharedIdentity) {
    match identity {
        SharedIdentity::Stored(id) => println!("This Mac keeps its shared ID {}", id),
        SharedIdentity::New(from) => println!("Every user of this Mac gets the ID {} ({})", from.id, from.owner),
    }
}

fn say_what_is_next(identity: &SharedIdentity, program: &str) {
    if let SharedIdentity::New(from) = identity {
        println!("The keys of this ID are new, and passwords from before do not open this Mac");
        say_what_is_not_taken_over(from);
    }
    if !crate::device_link::link_stored_in(&own_folder()) {
        println!("Link this Mac to the dashboard with: sudo \"{}\" --enroll < file-with-the-code", program);
        println!("A Mac that is already in the dashboard needs the code from Link again in that device's menu. A new Mac takes an invite code");
    }
}

struct ModeLock(std::fs::File);

impl Drop for ModeLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe { hbb_common::libc::flock(self.0.as_raw_fd(), hbb_common::libc::LOCK_UN) };
    }
}

fn lock_mode_changes(wait: bool) -> Result<Option<ModeLock>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let dir = crate::device_link::folder();
    crate::platform::ensure_root_only_folder(&dir)?;
    let path = dir.join(LOCK_FILE);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(hbb_common::libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("{}: {}", path.display(), e))?;
    let how = if wait { hbb_common::libc::LOCK_EX } else { hbb_common::libc::LOCK_EX | hbb_common::libc::LOCK_NB };
    if unsafe { hbb_common::libc::flock(file.as_raw_fd(), how) } != 0 {
        let e = std::io::Error::last_os_error();
        if !wait && e.raw_os_error() == Some(hbb_common::libc::EWOULDBLOCK) {
            return Ok(None);
        }
        return Err(format!("{}: {}", path.display(), e));
    }
    Ok(Some(ModeLock(file)))
}

#[derive(Debug, Default, PartialEq)]
struct Asked {
    id: Option<String>,
    from: Option<PathBuf>,
    keep_window: Option<i32>,
}

fn asked_in(rest: &[String]) -> Option<Asked> {
    let mut asked = Asked::default();
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            FROM_ARG if asked.from.is_none() => asked.from = Some(PathBuf::from(rest.next()?)),
            KEEP_WINDOW_ARG if asked.keep_window.is_none() => {
                asked.keep_window = Some(rest.next()?.parse().ok().filter(|pid: &i32| *pid > 0)?)
            }
            _ if asked.id.is_none() && !arg.starts_with('-') => asked.id = Some(arg.clone()),
            _ => return None,
        }
    }
    Some(asked)
}

fn tell_the_window(asked: &Asked, what: &str) {
    if asked.from.is_some() {
        println!("{}{}", RESULT_PREFIX, what);
    }
}

fn link_with_handed_code(program: &str, dir: &Path) -> Result<bool, String> {
    use std::io::Write;
    let Some(code) = handed_file(dir, CODE_FILE, MAX_CODE_INPUT)?.filter(|code| !code.trim().is_empty()) else {
        return Ok(false);
    };
    let mut child = std::process::Command::new(program)
        .arg("--enroll")
        .env("HOME", "/var/root")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(code.trim().as_bytes()).map_err(|e| e.to_string())?;
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(true)
    } else {
        Err(format!("the dashboard link was not made (exit {:?})", status.code()))
    }
}

fn link_from_window(program: &str, asked: &Asked) -> i32 {
    if !marker_is_set() {
        println!("Shared Mac mode is off");
        return 6;
    }
    let Some(dir) = &asked.from else {
        println!("Link this Mac with: sudo \"{}\" --enroll < file-with-the-code", program);
        return 2;
    };
    match link_with_handed_code(program, dir) {
        Ok(true) => {
            tell_the_window(asked, "linked");
            0
        }
        Ok(false) => {
            println!("No code was given");
            6
        }
        Err(e) => {
            println!("{}", e);
            tell_the_window(asked, "not-linked");
            1
        }
    }
}

pub fn run_command(args: &[String]) -> i32 {
    let action = args.first().map(String::as_str);
    let wanted = match action {
        Some("on") => true,
        Some("off") | Some("link") | Some(AFTER_INSTALL) | Some(AFTER_UNINSTALL) | Some(MANAGED_ACTION) => false,
        Some("password") => marker_is_set(),
        Some("status") => {
            let daemon_file = std::path::Path::new(&crate::platform::macos::daemon_plist_path()).exists();
            let agent_file = std::path::Path::new(&crate::platform::macos::agent_plist_path()).exists();
            println!("{}", status_line(marker_is_set(), daemon_file, agent_file));
            if let Some(managed) = managed_choice() {
                println!("Your organization set Shared Mac mode {}", if managed { "on" } else { "off" });
            }
            say_the_id();
            return 0;
        }
        _ => {
            println!("Usage: sudo {} on [ID]|off|password|link|status", COMMAND);
            return 2;
        }
    };
    let Some(asked) = asked_in(args.get(1..).unwrap_or_default()) else {
        println!("Usage: sudo {} on [ID]|off|password|link|status", COMMAND);
        return 2;
    };
    if !crate::platform::runs_as_root() {
        println!("Run this command with sudo");
        return 5;
    }
    if !crate::platform::is_installed() {
        println!("Run this command from the installed app in /Applications");
        return 6;
    }
    let Some(program) = installed_program() else {
        println!("The path of this app cannot be used");
        return 6;
    };
    let mode_in_play = match action {
        Some(AFTER_UNINSTALL) => false,
        Some(AFTER_INSTALL) => {
            marker_is_set()
                || managed_choice().is_some()
                || std::fs::symlink_metadata(crate::device_link::folder().join(LOCK_FILE)).is_ok()
        }
        _ => true,
    };
    let _one_change_at_a_time = if mode_in_play {
        match lock_mode_changes(action != Some(MANAGED_ACTION)) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => {
                println!("Another change of Shared Mac mode is running");
                return CHANGE_RUNNING;
            }
            Err(e) => {
                println!("Shared Mac mode cannot be changed now: {}", e);
                return 1;
            }
        }
    } else {
        None
    };
    match action {
        Some(AFTER_INSTALL) => return after_install(&program),
        Some(AFTER_UNINSTALL) => return after_uninstall(),
        Some(MANAGED_ACTION) => return apply_managed_choice(&program),
        _ => {}
    }
    if action == Some("link") {
        return link_from_window(&program, &asked);
    }
    let switching = matches!(action, Some("on") | Some("off"));
    if switching && managed_choice().is_some() {
        println!("Your organization manages Shared Mac mode on this Mac");
        tell_the_window(&asked, "managed");
        return MANAGED_BY_ORGANIZATION;
    }
    if wanted && !std::path::Path::new(&crate::platform::macos::agent_plist_path()).exists() {
        println!("Install the app's service first: the mode needs it");
        tell_the_window(&asked, "no-service");
        return 6;
    }
    if action == Some("password") && !wanted {
        println!("Shared Mac mode is off");
        return 6;
    }
    if action == Some("password") {
        return match change_admin_password(asked.from.as_deref()) {
            Ok(()) => {
                println!("The administrator password is set");
                0
            }
            Err(e) => {
                println!("The administrator password was not set: {}", e);
                6
            }
        };
    }
    let identity = if wanted {
        match SharedIdentity::find(asked.id.as_deref()) {
            Ok(identity) => {
                say_which_id(&identity);
                Some(identity)
            }
            Err(e) => {
                println!("Shared Mac mode was not turned on: {}", e);
                tell_the_window(&asked, "no-identity");
                return 6;
            }
        }
    } else {
        None
    };
    let done = match &identity {
        Some(identity) => match new_admin_password(asked.from.as_deref()) {
            Ok(password) => turn_on(&program, identity, Some(&password), asked.keep_window),
            Err(e) => {
                println!("The administrator password was not set: {}", e);
                return 6;
            }
        },
        None => turn_off(&program, asked.keep_window),
    };
    match done {
        Ok(()) => {
            println!("Shared Mac mode is {}", if wanted { "on" } else { "off" });
            if let Some(identity) = &identity {
                say_the_id();
                tell_the_window(&asked, &format!("id {}", identity.id()));
                if let Some(dir) = &asked.from {
                    match link_with_handed_code(&program, dir) {
                        Ok(true) => tell_the_window(&asked, "linked"),
                        Ok(false) if crate::device_link::link_stored_in(&own_folder()) => tell_the_window(&asked, "linked"),
                        Ok(false) => {}
                        Err(e) => {
                            println!("{}", e);
                            tell_the_window(&asked, "not-linked");
                        }
                    }
                }
                say_what_is_next(identity, &program);
            }
            0
        }
        Err(e) => {
            println!("Shared Mac mode could not be turned {}: {}", if wanted { "on" } else { "off" }, e);
            1
        }
    }
}


struct HandOver(PathBuf);

impl HandOver {
    fn new() -> Result<Self, String> {
        use std::os::unix::ffi::OsStringExt;
        let base = std::env::temp_dir().join("hoptodesk-shared-mac.XXXXXX");
        let mut template = base.into_os_string().into_vec();
        template.push(0);
        if unsafe { hbb_common::libc::mkdtemp(template.as_mut_ptr() as *mut hbb_common::libc::c_char) }.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        template.pop();
        Ok(Self(std::ffi::OsString::from_vec(template).into()))
    }

    fn write(&self, name: &str, text: &str) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = self.0.join(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(hbb_common::libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("{}: {}", path.display(), e))?;
        file.write_all(text.as_bytes()).map_err(|e| format!("{}: {}", path.display(), e))
    }
}

impl Drop for HandOver {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn apple_script_text(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn elevated_script(program: &str, action: &str, dir: &Path, window: u32, prompt: &str) -> String {
    let command = format!(
        "/usr/bin/env -i HOME=/var/root PATH=/usr/bin:/bin:/usr/sbin:/sbin {} {} {} {} {} {} {} 2>&1; echo \"{}exit $?\"",
        shell_word(program),
        COMMAND,
        action,
        FROM_ARG,
        shell_word(&dir.to_string_lossy()),
        KEEP_WINDOW_ARG,
        window,
        RESULT_PREFIX
    );
    format!(
        "do shell script \"{}\" with prompt \"{}\" with administrator privileges without altering line endings",
        apple_script_text(&command),
        apple_script_text(prompt)
    )
}

#[derive(Debug, Default, PartialEq, serde_derive::Serialize)]
struct WindowAnswer {
    canceled: bool,
    exit: Option<i32>,
    notes: Vec<String>,
    id: String,
    detail: String,
}

fn answer_from(output: &str) -> WindowAnswer {
    let mut answer = WindowAnswer::default();
    let mut detail = Vec::new();
    for line in output.split(['\n', '\r']).map(str::trim).filter(|line| !line.is_empty()) {
        match line.strip_prefix(RESULT_PREFIX) {
            Some(note) => match note.split_once(' ') {
                Some(("exit", code)) => answer.exit = code.trim().parse().ok(),
                Some(("id", id)) => answer.id = id.trim().to_owned(),
                _ => answer.notes.push(note.to_owned()),
            },
            None => detail.push(line),
        }
    }
    answer.detail = detail.join("\n").chars().take(1000).collect();
    answer
}

pub fn switch_from_window(action: &str, password: &str, code: &str, prompt: &str) -> String {
    let answer = match ask_root_from_window(action, password, code, prompt) {
        Ok(answer) => answer,
        Err(detail) => WindowAnswer { detail, ..Default::default() },
    };
    serde_json::to_string(&answer).unwrap_or_default()
}

fn ask_root_from_window(action: &str, password: &str, code: &str, prompt: &str) -> Result<WindowAnswer, String> {
    if !matches!(action, "on" | "off" | "password" | "link") {
        return Err(format!("unknown action {}", action));
    }
    let program = installed_program().ok_or_else(|| "The path of this app cannot be used".to_owned())?;
    let hand_over = HandOver::new()?;
    if !password.is_empty() {
        hand_over.write(PASSWORD_FILE, password)?;
    }
    if !code.trim().is_empty() {
        hand_over.write(CODE_FILE, code.trim())?;
    }
    unsafe { hbb_common::libc::setsid() };
    let script = elevated_script(&program, action, &hand_over.0, std::process::id(), prompt);
    let out = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        if error.contains("(-128)") {
            return Ok(WindowAnswer { canceled: true, ..Default::default() });
        }
        return Err(error.trim().to_owned());
    }
    Ok(answer_from(&String::from_utf8_lossy(&out.stdout)))
}

pub fn open_window_again() {
    let app = crate::mac_update::installed_app();
    let started = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 1; /usr/bin/open -n \"$0\"", &app.to_string_lossy()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(e) = started {
        log::error!("The window could not open again: {}", e);
        return;
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn the_window_hands_over_a_folder_and_its_own_pid() {
        let asked = asked_in(&strings(&["--from", "/tmp/x", "--keep-window", "4242"])).unwrap();
        assert_eq!(asked, Asked { id: None, from: Some(PathBuf::from("/tmp/x")), keep_window: Some(4242) });
        assert_eq!(asked_in(&strings(&["100000001"])).unwrap().id.as_deref(), Some("100000001"));
        assert_eq!(asked_in(&[]).unwrap(), Asked::default());
        assert!(asked_in(&strings(&["--keep-window", "0"])).is_none());
        assert!(asked_in(&strings(&["--keep-window", "-5"])).is_none());
        assert!(asked_in(&strings(&["--from"])).is_none());
        assert!(asked_in(&strings(&["--from", "/a", "--from", "/b"])).is_none());
        assert!(asked_in(&strings(&["100000001", "100000002"])).is_none());
        assert!(asked_in(&strings(&["--other"])).is_none());
    }

    #[test]
    fn the_organization_changes_the_mode_only_when_it_differs() {
        assert!(change_wanted_by(Some(true), false));
        assert!(change_wanted_by(Some(false), true));
        assert!(!change_wanted_by(Some(true), true));
        assert!(!change_wanted_by(Some(false), false));
        assert!(!change_wanted_by(None, true));
        assert!(!change_wanted_by(None, false));
    }

    #[test]
    fn only_app_windows_are_closed_and_the_asking_window_stays() {
        let program = "/Applications/Example.app/Contents/MacOS/example";
        let process = |pid: i32, uid: u32, args: &str| crate::mac_update::AppProcess { pid, uid, args: args.to_owned() };
        let processes = vec![
            process(10, 501, program),
            process(11, 502, &format!("{} --qs", program)),
            process(12, 501, &format!("{} --server", program)),
            process(13, 0, &format!("{} --service", program)),
            process(14, 503, &format!("{} --noinstall", program)),
            process(15, 501, &format!("{} --connect 100000001", program)),
        ];
        assert_eq!(windows_to_close(processes, program, Some(10)), vec![(11, 502), (14, 503)]);
    }

    #[test]
    fn the_window_reads_the_answer_of_root() {
        let output = "This Mac keeps its shared ID 100000001\n@shared-mac id 100000001\rDone!\n@shared-mac linked\n\n@shared-mac exit 0\n";
        let answer = answer_from(output);
        assert_eq!(answer.exit, Some(0));
        assert_eq!(answer.id, "100000001");
        assert_eq!(answer.notes, vec!["linked".to_owned()]);
        assert_eq!(answer.detail, "This Mac keeps its shared ID 100000001\nDone!");
        assert_eq!(answer_from("@shared-mac managed\n@shared-mac exit 8").exit, Some(MANAGED_BY_ORGANIZATION));
        assert_eq!(answer_from("no marker").exit, None);
    }

    #[test]
    fn the_elevated_script_keeps_paths_and_prompt_quoted() {
        let script = elevated_script(
            "/Applications/It's \"Example\".app/Contents/MacOS/example",
            "on",
            Path::new("/var/folders/x/T/hoptodesk-shared-mac.abc"),
            4242,
            "Say \"yes\" \\ now",
        );
        assert!(script.starts_with("do shell script \""));
        assert!(script.contains("'/Applications/It'\\\\''s \\\"Example\\\".app/Contents/MacOS/example' --shared-mac on --from '/var/folders/x/T/hoptodesk-shared-mac.abc' --keep-window 4242"));
        assert!(script.contains("HOME=/var/root"));
        assert!(script.ends_with("with prompt \"Say \\\"yes\\\" \\\\ now\" with administrator privileges without altering line endings"));
    }

    #[test]
    fn root_reads_only_private_files_of_one_user() {
        use std::os::unix::fs::PermissionsExt;
        if crate::platform::runs_as_root() {
            return;
        }
        let hand_over = HandOver::new().unwrap();
        let dir = hand_over.0.clone();
        assert_eq!(handed_file(&dir, PASSWORD_FILE, 64).unwrap(), None);
        hand_over.write(PASSWORD_FILE, "secret-one\nignored").unwrap();
        assert_eq!(handed_file(&dir, PASSWORD_FILE, 64).unwrap().as_deref().map(String::as_str), Some("secret-one"));
        assert!(hand_over.write(PASSWORD_FILE, "again").is_err());
        std::os::unix::fs::symlink(dir.join(PASSWORD_FILE), dir.join(CODE_FILE)).unwrap();
        assert!(handed_file(&dir, CODE_FILE, 64).is_err());
        std::fs::remove_file(dir.join(CODE_FILE)).unwrap();
        std::fs::hard_link(dir.join(PASSWORD_FILE), dir.join(CODE_FILE)).unwrap();
        assert!(handed_file(&dir, CODE_FILE, 64).is_err());
        std::fs::remove_file(dir.join(CODE_FILE)).unwrap();
        hand_over.write(CODE_FILE, "code").unwrap();
        std::fs::set_permissions(dir.join(CODE_FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(handed_file(&dir, CODE_FILE, 64).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(handed_file(&dir, PASSWORD_FILE, 64).is_err());
        drop(hand_over);
        assert!(!dir.exists());
    }

    #[test]
    fn a_print_job_belongs_to_the_user_cups_names_for_our_backend() {
        let backend = "/usr/libexec/cups/backend/hoptodesk";
        let line = |text: &str| job_user_of_backend(text, backend);
        assert_eq!(line("0 /bin/sh /usr/libexec/cups/backend/hoptodesk 12 user Untitled 1 opts").as_deref(), Some("user"));
        assert_eq!(line("501 /bin/sh /usr/libexec/cups/backend/hoptodesk 12 user Untitled 1 opts"), None);
        assert_eq!(line("0 /bin/sh /usr/libexec/cups/backend/other 12 user Untitled 1 opts"), None);
        assert_eq!(line("0 /bin/sh /usr/libexec/cups/backend/hoptodesk user Untitled 1 opts"), None);
        assert_eq!(line("0 /bin/sh /usr/libexec/cups/backend/hoptodesk 12"), None);
        assert_eq!(line("0 /usr/bin/nc -U /tmp/hoptodesk-printer.sock"), None);
    }

    #[test]
    fn each_user_has_its_own_window_socket_only_in_the_mode() {
        assert_eq!(window_postfix_for(false, 501), "_cm");
        assert_eq!(window_postfix_for(true, 501), "_cm_501");
        assert_ne!(window_postfix_for(true, 501), window_postfix_for(true, 502));
    }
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
            assert!(park(uid, LinkKind::Screen, claim));
            kept.push(claimed);
        }
        let (claim, _claimed) = oneshot::channel::<Handover>();
        assert!(!park(uid, LinkKind::Screen, claim));
        kept.clear();
        let (claim, _claimed) = oneshot::channel::<Handover>();
        assert!(park(uid, LinkKind::Screen, claim));
        assert!(take_idle(uid, LinkKind::Screen).is_some());
        assert!(take_idle(uid, LinkKind::Screen).is_none());
    }

    #[test]
    fn a_file_link_never_stands_in_for_a_screen() {
        let uid = 4_000_002;
        let (claim, _claimed) = oneshot::channel::<Handover>();
        assert!(park(uid, LinkKind::Files, claim));
        assert!(take_idle(uid, LinkKind::Screen).is_none());
        assert!(take_idle(uid, LinkKind::Files).is_some());
        let mut kept = Vec::new();
        for _ in 0..MAX_IDLE_PER_USER {
            let (claim, claimed) = oneshot::channel::<Handover>();
            assert!(park(uid, LinkKind::Files, claim));
            kept.push(claimed);
        }
        let (claim, _claimed) = oneshot::channel::<Handover>();
        assert!(!park(uid, LinkKind::Files, claim));
        let (claim, _screen) = oneshot::channel::<Handover>();
        assert!(park(uid, LinkKind::Screen, claim));
    }

    #[test]
    fn root_has_a_name() {
        assert_eq!(user_name_of(0).as_deref(), Some("root"));
        assert_eq!(user_name_of(4_000_003), None);
    }

    #[test]
    fn files_are_only_for_a_person_at_the_console() {
        assert_eq!(password_holder(Some(0)), None);
        assert_eq!(password_holder(None), None);
        assert_eq!(password_holder(Some(501)), Some(501));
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
    fn the_service_is_complete_only_with_the_files_the_mode_needs() {
        assert!(service_complete_for(false, true, false));
        assert!(!service_complete_for(false, true, true));
        assert!(service_complete_for(true, true, true));
        assert!(!service_complete_for(true, true, false));
        assert!(!service_complete_for(true, false, true));
        assert!(!service_complete_for(false, false, false));
    }

    #[test]
    fn status_names_a_missing_root_service() {
        assert_eq!(status_line(false, true, true), "Shared Mac mode is off");
        assert_eq!(status_line(true, true, true), "Shared Mac mode is on");
        assert!(status_line(true, false, true).contains("next login window"));
        assert!(status_line(true, false, false).ends_with("Install the app again to start it"));
    }

    #[test]
    fn only_root_in_the_mode_with_the_agent_installed_restores_a_missing_root_service() {
        assert!(host_needs_restoring(true, true, true, false));
        assert!(!host_needs_restoring(false, true, true, false));
        assert!(!host_needs_restoring(true, false, true, false));
        assert!(!host_needs_restoring(true, true, false, false));
        assert!(!host_needs_restoring(true, true, true, true));
    }

    #[test]
    fn root_starts_only_the_app_in_applications() {
        assert!(program_is_usable("/Applications/Example.app/Contents/MacOS/example", "Example"));
        assert!(!program_is_usable("/Users/example/Example.app/Contents/MacOS/example", "Example"));
        assert!(!program_is_usable("/Applications/Example.app2/Contents/MacOS/example", "Example"));
        assert!(!program_is_usable("/Applications/Example.app/Contents/MacOS/<example>", "Example"));
    }

    #[test]
    fn handshakes_are_capped() {
        static OPEN: AtomicUsize = AtomicUsize::new(0);
        let held: Vec<Slot> =
            std::iter::from_fn(|| Slot::take(&OPEN, MAX_HANDSHAKES)).take(MAX_HANDSHAKES * 2).collect();
        assert_eq!(held.len(), MAX_HANDSHAKES);
        drop(held);
        assert!(Slot::take(&OPEN, MAX_HANDSHAKES).is_some());
    }

    fn known(id: &str, account: Option<&str>) -> KnownId {
        KnownId { id: id.to_owned(), owner: format!("user {}", id), account: account.map(str::to_owned), folder: None }
    }

    #[test]
    fn a_linked_id_wins_over_a_newer_one_without_a_link() {
        let ids = [known("100000001", None), known("100000002", Some("account-1")), known("100000003", Some("account-1"))];
        assert_eq!(choose_id(&ids, None, None).unwrap().id, "100000002");
        assert_eq!(choose_id(&ids[..1], None, None).unwrap().id, "100000001");
        assert!(choose_id(&[], None, None).is_err());
    }

    #[test]
    fn two_dashboard_accounts_stop_the_command_until_the_administrator_picks_an_id() {
        let ids = [known("100000001", Some("account-1")), known("100000002", Some("account-2"))];
        let refusal = choose_id(&ids, None, None).unwrap_err();
        assert!(refusal.contains("100000001 (user 100000001)") && refusal.contains("100000002 (user 100000002)"));
        assert!(!refusal.contains("account-1"));
        assert_eq!(choose_id(&ids, None, Some("100000002")).unwrap().id, "100000002");
        assert!(choose_id(&ids, None, Some("100000009")).is_err());
    }

    #[test]
    fn the_id_an_administrator_enrolled_comes_first() {
        let ids = [known("100000001", Some("account-1")), known("100000002", Some("account-2"))];
        let enrolled = Some(known("100000003", Some("account-3")));
        assert_eq!(choose_id(&ids, enrolled.clone(), None).unwrap().id, "100000003");
        assert_eq!(choose_id(&ids, enrolled, Some("100000001")).unwrap().id, "100000001");
    }

    #[test]
    fn commands_that_change_the_host_need_its_settings() {
        let needs = |line: &str| {
            let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
            changes_the_settings_of_the_host(&args)
        };
        assert!(needs("--enroll") && needs("--unenroll") && needs("--import-settings file"));
        assert!(needs("--shared-mac password"));
        assert!(!needs("--shared-mac on") && !needs("--shared-mac off") && !needs("--shared-mac status"));
        assert!(!needs("--service") && !needs("--get-id"));
    }

    #[test]
    fn only_a_plain_id_is_used() {
        assert_eq!(usable_id("100000001\n").as_deref(), Some("100000001"));
        assert!(usable_id("").is_none());
        assert!(usable_id("100000001 100000002").is_none());
        assert!(usable_id("../100000001").is_none());
        assert!(usable_id(&"1".repeat(MAX_ID_CHARS + 1)).is_none());
    }

    #[test]
    fn the_one_time_password_belongs_to_a_person_at_the_console() {
        assert_eq!(password_holder(Some(501)), Some(501));
        assert_eq!(password_holder(Some(ROOT)), None);
        assert_eq!(password_holder(Some(248)), None);
        assert_eq!(password_holder(None), None);
    }

    #[test]
    fn the_command_names_the_settings_it_leaves_behind() {
        let options: std::collections::HashMap<String, String> = [
            ("whitelist", "192.0.2.1"),
            ("enable-terminal", ""),
            ("2fa", "secret"),
            ("unattended-access", "true"),
            ("dashboard_user_id", "account-1"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        assert_eq!(settings_not_taken_over(&options), ["two-factor sign-in", "whitelist"]);
    }

    #[test]
    fn the_owner_of_a_settings_folder_is_named_by_the_home_folder() {
        assert_eq!(home_name(Path::new("/Users/example/Library/Preferences/app")), "user example");
        assert_eq!(home_name(Path::new("/var/root")), "user ?");
    }

    #[test]
    fn a_folder_others_can_read_is_not_used() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("shared-mac-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!only_root_can_open(&dir));
        std::fs::remove_dir_all(dir).ok();
    }
}
