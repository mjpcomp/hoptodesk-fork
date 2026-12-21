use crate::custom_update;
use crate::ipc::Data;
use crate::platform::macos::{agent_target, daemon_target, gui_domain, launchctl};
use hbb_common::{log, tokio};
use std::{
    ffi::CString,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const SWAP_ARG: &str = "--update-swap";
const SWAP_PLIST: &str = "swap.plist";
const SYSTEM_DOMAIN: &str = "system";
const ROOT_STAGING: &str = "update";
const ROOT_REPLY_WAIT_MS: u64 = 10 * 60 * 1000;
const HOST_REPLY_WAIT_MS: u64 = 1000;
const RELEASE_REQUIREMENT: &str = "identifier \"com.hoptodesk.hoptodesk\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = \"3VXM3YR3QV\"";
pub(crate) const MANAGED_SETTINGS: &str = "/Library/Managed Preferences/com.hoptodesk.hoptodesk.plist";
const UPDATES_KEY: &str = "in_app_updates";
const OLDEST_TESTED_MACOS: u32 = 27;
const SESSION_WAIT: Duration = Duration::from_secs(12 * 3600);
const SERVICE_START_WAIT: Duration = Duration::from_secs(90);
const SERVICE_STABLE: Duration = Duration::from_secs(20);
const SESSION_PROCESS_ARGS: [&str; 6] = [
    "--connect",
    "--file-transfer",
    "--port-forward",
    "--view-camera",
    "--terminal",
    "--rdp",
];

pub fn installed_app() -> PathBuf {
    PathBuf::from(format!("/Applications/{}.app", crate::get_app_name()))
}

fn bundle_name() -> String {
    format!("{}.app", crate::get_app_name())
}

fn is_standard_release() -> bool {
    env!("CARGO_PKG_NAME") == ["hop", "todesk"].concat()
        && crate::get_app_name() == ["Hop", "To", "Desk"].concat()
        && hbb_common::config::custom_build_id().is_empty()
        && hbb_common::config::custom_owner().is_empty()
}

fn writable(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { hbb_common::libc::access(path.as_ptr(), hbb_common::libc::W_OK) == 0 }
}

pub(crate) fn version_parts(v: &str) -> Vec<u32> {
    let mut parts: Vec<u32> = v.trim().split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(3, 0);
    parts
}

pub(crate) fn macos_version() -> String {
    Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn switch_value(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Some(true),
        "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

pub(crate) fn managed_switch(file: &Path, key: &str) -> Option<bool> {
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || !crate::platform::writable_only_by(&meta, 0) {
        return None;
    }
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(file)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    switch_value(&String::from_utf8_lossy(&output.stdout))
}

pub fn updates_allowed() -> bool {
    managed_switch(Path::new(MANAGED_SETTINGS), UPDATES_KEY) != Some(false)
}

fn this_mac_takes_updates() -> bool {
    updates_allowed()
        && is_standard_release()
        && crate::platform::is_installed()
        && version_parts(&macos_version())[0] >= OLDEST_TESTED_MACOS
}

pub fn can_install_in_place() -> bool {
    if !this_mac_takes_updates() {
        return false;
    }
    if crate::shared_mac::still_on() {
        return crate::shared_mac::console_uid() == Some(unsafe { hbb_common::libc::getuid() });
    }
    let app = installed_app();
    writable(Path::new("/Applications"))
        && writable(&app)
        && !other_user_runs_app(&app)
        && designated_requirement(&app).is_ok()
}

fn designated_requirement(bundle: &Path) -> Result<String, String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["-d", "-r-"])
        .arg(bundle)
        .output()
        .map_err(|e| format!("Could not read the app signature: {}", e))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let requirement = text
        .lines()
        .find_map(|line| line.split_once("designated => ").map(|(_, r)| r.trim().to_string()))
        .unwrap_or_default();
    if !requirement.contains("anchor apple generic") || !requirement.contains("certificate leaf[subject.OU]") {
        return Err("This app is not signed with a Developer ID".to_string());
    }
    Ok(requirement)
}

fn verify_signature(bundle: &Path, requirement: &str) -> Result<(), String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "-R"])
        .arg(format!("={}", requirement))
        .arg(bundle)
        .output()
        .map_err(|e| format!("Could not check the update signature: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "The update is not signed by the same developer as this app: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn bundle_value(bundle: &Path, key: &str) -> String {
    Command::new("/usr/bin/defaults")
        .arg("read")
        .arg(bundle.join("Contents/Info"))
        .arg(key)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn check_bundle(bundle: &Path, requirement: &str, newer_than: &str) -> Result<String, String> {
    verify_signature(bundle, requirement)?;
    let version = bundle_value(bundle, "CFBundleShortVersionString");
    if !custom_update::is_version(&version) {
        return Err("The update has no version".to_string());
    }
    if version_parts(&version) <= version_parts(newer_than) {
        return Err(format!("The update holds version {}, not newer than {}", version, newer_than));
    }
    let minimum = bundle_value(bundle, "LSMinimumSystemVersion");
    if !minimum.is_empty() && version_parts(&macos_version()) < version_parts(&minimum) {
        return Err(format!("Version {} needs macOS {} or later", version, minimum));
    }
    Ok(version)
}

fn root_staging_dir() -> PathBuf {
    crate::device_link::folder().join(ROOT_STAGING)
}

fn installed_program() -> PathBuf {
    installed_app().join("Contents/MacOS").join(crate::get_app_name().to_lowercase())
}

fn staging_dir() -> Result<PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| "No home folder for the update".to_string())?;
    Ok(PathBuf::from(home)
        .join("Library/Caches")
        .join(format!("{}.update", crate::platform::macos::service_label())))
}

fn swap_label() -> String {
    format!("{}.update", crate::platform::macos::service_label())
}

fn job_status(target: &str) -> (bool, Option<u32>) {
    let Ok(output) = Command::new("/bin/launchctl").args(["print", target]).output() else {
        return (false, None);
    };
    if !output.status.success() {
        return (false, None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let running = text.lines().any(|l| l.trim() == "state = running");
    let pid = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("pid = ").and_then(|p| p.trim().parse().ok()));
    (running, pid)
}

fn swap_target() -> String {
    let domain = if crate::shared_mac::still_on() { SYSTEM_DOMAIN.to_string() } else { gui_domain() };
    format!("{}/{}", domain, swap_label())
}

pub fn swap_running() -> bool {
    job_status(&swap_target()).0
}

fn prepare_staging() -> Result<PathBuf, String> {
    clear_staging(staging_dir()?)
}

fn prepare_root_staging() -> Result<PathBuf, String> {
    let dir = root_staging_dir();
    if let Some(parent) = dir.parent() {
        crate::platform::ensure_root_only_folder(parent)?;
    }
    clear_staging(dir)
}

fn clear_staging(dir: PathBuf) -> Result<PathBuf, String> {
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if !meta.file_type().is_dir() || meta.uid() != unsafe { hbb_common::libc::getuid() } {
                return Err(format!("{} is not a folder of this user", dir.display()));
            }
        }
        Err(_) => std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {}", dir.display(), e))?,
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("Could not secure {}: {}", dir.display(), e))?;
    let mount = dir.join("mnt");
    if mount.exists() {
        let _ = Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount).arg("-force").output();
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let removed = match entry.file_type() {
                Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
                _ => std::fs::remove_file(&path),
            };
            if let Err(err) = removed {
                log::warn!("Update: could not clear {}: {}", path.display(), err);
            }
        }
    }
    Ok(dir)
}

fn extract_app(dmg: &Path, dir: &Path) -> Result<PathBuf, String> {
    let mount = dir.join("mnt");
    let attached = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"])
        .arg(&mount)
        .arg(dmg)
        .status()
        .map_err(|e| format!("Could not open the update: {}", e))?;
    if !attached.success() {
        return Err("Could not open the update disk image".to_string());
    }
    let source = mount.join(bundle_name());
    let staged = dir.join(bundle_name());
    let copied = match std::fs::symlink_metadata(&source) {
        Ok(meta) if meta.file_type().is_dir() => Command::new("/usr/bin/ditto")
            .arg(&source)
            .arg(&staged)
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        _ => false,
    };
    let _ = Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount).arg("-force").output();
    if !copied {
        return Err("The update disk image does not hold the app".to_string());
    }
    Ok(staged)
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn write_job(dir: &Path, file: &str, label: &str, arguments: &[String]) -> Result<PathBuf, String> {
    let arguments: String = arguments
        .iter()
        .map(|a| format!("<string>{}</string>", xml_escape(a)))
        .collect();
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>{arguments}</array>
<key>AbandonProcessGroup</key><true/>
</dict></plist>
"#,
        label = xml_escape(label),
        arguments = arguments,
    );
    let path = dir.join(file);
    if std::fs::symlink_metadata(&path).is_ok() {
        std::fs::remove_file(&path).map_err(|e| format!("Could not replace the update job: {}", e))?;
    }
    hbb_common::fs::write_private_file(&path, plist.as_bytes())
        .map_err(|e| format!("Could not save the update job: {}", e))?;
    Ok(path)
}

fn start_job(domain: &str, dir: &Path, file: &str, label: &str) -> Result<(), String> {
    let target = format!("{}/{}", domain, label);
    launchctl(&["bootout", &target]);
    let plist = dir.join(file).to_string_lossy().into_owned();
    if !launchctl(&["bootstrap", domain, &plist]) || !launchctl(&["kickstart", &target]) {
        return Err(format!("Could not start the job {}", label));
    }
    Ok(())
}

fn submit_swap(domain: &str, dir: &Path, exe: &Path, staged: &Path) -> Result<(), String> {
    let label = swap_label();
    write_job(
        dir,
        SWAP_PLIST,
        &label,
        &[exe.to_string_lossy().into_owned(), SWAP_ARG.to_string(), staged.to_string_lossy().into_owned()],
    )?;
    start_job(domain, dir, SWAP_PLIST, &label).map_err(|_| "Could not start the update job".to_string())
}

fn download_release(prepare: fn() -> Result<PathBuf, String>) -> Result<(PathBuf, PathBuf, String), String> {
    let name = custom_update::mac_release_file_name(std::env::consts::ARCH);
    let latest = custom_update::fetch_manifest(&custom_update::release_manifest_url(None))?;
    let release = custom_update::check_new_release(&latest, name, crate::VERSION)?;
    let dir = prepare()?;
    let dmg_bytes = custom_update::fetch_checked(
        &release.url(),
        &release.sha256,
        "update",
        &format!("Version {}", release.version),
    )?;
    let dmg = dir.join("update.dmg");
    hbb_common::fs::write_private_file(&dmg, &dmg_bytes).map_err(|e| format!("Could not save the update: {}", e))?;
    drop(dmg_bytes);
    let staged = extract_app(&dmg, &dir)?;
    let _ = std::fs::remove_file(&dmg);
    Ok((dir, staged, release.version))
}

fn same_version(found: String, expected: &str) -> Result<String, String> {
    if found != expected {
        return Err(format!("The update for {} holds version {}", expected, found));
    }
    Ok(found)
}

struct StartLock(PathBuf);

impl StartLock {
    fn take() -> Result<Self, String> {
        let path = staging_dir()?.with_extension("lock");
        let stale = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map(|t| t.elapsed().map_or(false, |age| age > Duration::from_secs(30 * 60)))
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| "An update is already running on this Mac".to_string())?;
        Ok(Self(path))
    }
}

impl Drop for StartLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

static ROOT_UPDATE_RUNNING: AtomicBool = AtomicBool::new(false);

struct RootUpdateLock;

impl RootUpdateLock {
    fn take() -> Result<Self, String> {
        if ROOT_UPDATE_RUNNING.swap(true, Ordering::SeqCst) {
            return Err("An update is already running on this Mac".to_string());
        }
        Ok(Self)
    }
}

impl Drop for RootUpdateLock {
    fn drop(&mut self) {
        ROOT_UPDATE_RUNNING.store(false, Ordering::SeqCst);
    }
}

fn started_message(version: &str) -> String {
    format!("Update to version {} started. It installs when no session is open.", version)
}

pub fn start_release_update() -> Result<String, String> {
    if crate::shared_mac::still_on() {
        return if crate::platform::runs_as_root() { start_root_update() } else { ask_root_to_update() };
    }
    if !can_install_in_place() {
        return Err("This Mac cannot install the update by itself".to_string());
    }
    let _lock = StartLock::take()?;
    if swap_running() {
        return Err("An update is already running on this Mac".to_string());
    }
    let (dir, staged, expected) = download_release(prepare_staging)?;
    let requirement = designated_requirement(&installed_app())?;
    let version = same_version(check_bundle(&staged, &requirement, crate::VERSION)?, &expected)?;
    let exe = std::env::current_exe().map_err(|e| format!("Could not find this app: {}", e))?;
    submit_swap(&gui_domain(), &dir, &exe, &staged)?;
    log::info!("Update: version {} staged, the swap job starts when no session is open", version);
    Ok(started_message(&version))
}

fn start_root_update() -> Result<String, String> {
    if !updates_allowed() {
        return Err("An administrator turned off in-app updates on this Mac".to_string());
    }
    if !is_standard_release() {
        return Err("Branded Mac apps are updated by installing the new build by hand".to_string());
    }
    if !this_mac_takes_updates() {
        return Err("This Mac cannot install the update by itself".to_string());
    }
    let _lock = RootUpdateLock::take()?;
    if swap_running() {
        return Err("An update is already running on this Mac".to_string());
    }
    let (dir, staged, expected) = download_release(prepare_root_staging)?;
    give_to_root(&staged)?;
    let version = same_version(check_root_bundle(&staged)?, &expected)?;
    submit_swap(SYSTEM_DOMAIN, &dir, &installed_program(), &staged)?;
    log::info!("Update: version {} staged by the root service, it installs when no session is open", version);
    Ok(started_message(&version))
}

fn give_to_root(bundle: &Path) -> Result<(), String> {
    let owned = Command::new("/usr/sbin/chown").args(["-R", "0:0"]).arg(bundle).status().map_or(false, |s| s.success());
    let locked = Command::new("/bin/chmod").args(["-R", "go-w"]).arg(bundle).status().map_or(false, |s| s.success());
    if !owned || !locked {
        return Err("Could not make the update root's own".to_string());
    }
    Ok(())
}

fn check_root_bundle(staged: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(staged).map_err(|e| format!("{}: {}", staged.display(), e))?;
    if !meta.is_dir() || !crate::platform::writable_only_by(&meta, 0) {
        return Err("The update is not root's own".to_string());
    }
    check_bundle(staged, RELEASE_REQUIREMENT, crate::VERSION)
}

fn ask_root_to_update() -> Result<String, String> {
    std::thread::spawn(send_update_request)
        .join()
        .map_err(|_| "The update request failed".to_string())?
}

#[tokio::main(flavor = "current_thread")]
async fn send_update_request() -> Result<String, String> {
    let mut host = crate::ipc::connect_capture_host(HOST_REPLY_WAIT_MS)
        .await
        .map_err(|e| format!("The root service is not reachable: {}", e))?;
    host.send(&Data::InstallUpdate { request: String::new(), output: None, error: None })
        .await
        .map_err(|e| format!("The update request failed: {}", e))?;
    match host.next_timeout(ROOT_REPLY_WAIT_MS).await {
        Ok(Some(Data::InstallUpdate { output: Some(output), .. })) => Ok(output),
        Ok(Some(Data::InstallUpdate { error: Some(error), .. })) => Err(error),
        _ => Err("No answer from the root service".to_string()),
    }
}

fn host_session_count() -> Option<usize> {
    std::thread::spawn(ask_host_session_count).join().ok().flatten()
}

#[tokio::main(flavor = "current_thread")]
async fn ask_host_session_count() -> Option<usize> {
    let mut host = crate::ipc::connect_capture_host(HOST_REPLY_WAIT_MS).await.ok()?;
    host.send(&Data::ControlledSessionCount(0)).await.ok()?;
    match host.next_timeout(HOST_REPLY_WAIT_MS).await.ok()? {
        Some(Data::ControlledSessionCount(count)) => Some(count),
        _ => None,
    }
}

pub(crate) struct AppProcess {
    pub(crate) pid: i32,
    pub(crate) uid: u32,
    pub(crate) args: String,
}

pub(crate) fn app_processes(app: &Path) -> Vec<AppProcess> {
    let prefix = format!("{}/Contents/MacOS/", app.display());
    let own = std::process::id() as i32;
    let Ok(output) = Command::new("/bin/ps").args(["-axww", "-o", "pid=,uid=,args="]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| parse_ps_line(line, &prefix))
        .filter(|p| p.pid != own)
        .collect()
}

fn parse_ps_line(line: &str, prefix: &str) -> Option<AppProcess> {
    let line = line.trim_start();
    let (pid, rest) = line.split_once(char::is_whitespace)?;
    let rest = rest.trim_start();
    let (uid, args) = rest.split_once(char::is_whitespace)?;
    let args = args.trim();
    if !args.starts_with(prefix) {
        return None;
    }
    Some(AppProcess {
        pid: pid.parse().ok()?,
        uid: uid.parse().ok()?,
        args: args.to_string(),
    })
}

fn other_user_runs_app(app: &Path) -> bool {
    let uid = unsafe { hbb_common::libc::getuid() };
    app_processes(app).iter().any(|p| p.uid != uid)
}

fn first_arg(process: &AppProcess) -> &str {
    process.args.split_whitespace().nth(1).unwrap_or("")
}

fn session_open(app: &Path) -> bool {
    let outgoing = app_processes(app)
        .iter()
        .any(|p| SESSION_PROCESS_ARGS.contains(&first_arg(p)));
    if outgoing {
        return true;
    }
    if crate::shared_mac::still_on() {
        return host_session_count().map_or_else(|| job_status(&daemon_target()).0, |count| count > 0);
    }
    match crate::ipc::controlled_session_count() {
        Some(count) => count > 0,
        None => job_status(&agent_target()).0,
    }
}

fn wait_until_no_session(app: &Path) -> Result<(), String> {
    let waiting_since = Instant::now();
    let mut logged = false;
    while session_open(app) {
        if waiting_since.elapsed() > SESSION_WAIT {
            return Err("A session stayed open, the update was not installed".to_string());
        }
        if !logged {
            log::info!("Update: a session is open, waiting for it to end");
            logged = true;
        }
        std::thread::sleep(Duration::from_secs(10));
    }
    Ok(())
}

pub fn session_open_now() -> bool {
    session_open(&installed_app())
}

fn stop_processes(app: &Path) {
    let processes = app_processes(app);
    for process in &processes {
        unsafe { hbb_common::libc::kill(process.pid, hbb_common::libc::SIGTERM) };
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !app_processes(app).is_empty() {
        std::thread::sleep(Duration::from_millis(200));
    }
    for process in app_processes(app) {
        unsafe { hbb_common::libc::kill(process.pid, hbb_common::libc::SIGKILL) };
    }
}

fn start_agent() {
    let plist = crate::platform::macos::agent_plist_path();
    if !Path::new(&plist).exists() {
        return;
    }
    for _ in 0..5 {
        if launchctl(&["bootstrap", &gui_domain(), &plist]) {
            return;
        }
        if job_status(&agent_target()).0 || launchctl(&["kickstart", &agent_target()]) {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    log::error!("Update: could not start the service again");
}

fn reports_version(program: &Path, version: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == version)
        .unwrap_or(false)
}

fn app_runs(app: &Path, version: &str) -> bool {
    let plist = crate::platform::macos::agent_plist_path();
    if !Path::new(&plist).exists() {
        return reports_version(&app.join("Contents/MacOS").join(crate::get_app_name().to_lowercase()), version);
    }
    stays_running(&agent_target())
}

fn stays_running(target: &str) -> bool {
    let deadline = Instant::now() + SERVICE_START_WAIT;
    let mut stable_pid = None;
    let mut stable_since = Instant::now();
    while Instant::now() < deadline {
        let (running, pid) = job_status(target);
        let pid = if running { pid } else { None };
        if pid.is_some() && pid == stable_pid {
            if stable_since.elapsed() >= SERVICE_STABLE {
                return true;
            }
        } else {
            stable_pid = pid;
            stable_since = Instant::now();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    false
}

fn open_window(app: &Path, dir: &Path) {
    let label = format!("{}.open", swap_label());
    let started = write_job(dir, "open.plist", &label, &open_arguments(app))
        .map(|_| ())
        .and_then(|_| start_job(&gui_domain(), dir, "open.plist", &label));
    let deadline = Instant::now() + Duration::from_secs(15);
    while started.is_ok() && Instant::now() < deadline {
        if app_processes(app).iter().any(|p| !first_arg(p).starts_with("--")) {
            log::info!("Update: window opened again");
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    log::warn!("Update: the window did not open again: {}", started.err().unwrap_or_default());
}

fn open_arguments(app: &Path) -> [String; 3] {
    ["/usr/bin/open".to_string(), "-n".to_string(), app.to_string_lossy().into_owned()]
}

fn window_owners(app: &Path) -> Vec<u32> {
    let mut owners: Vec<u32> = app_processes(app)
        .iter()
        .filter(|p| !first_arg(p).starts_with("--"))
        .map(|p| p.uid)
        .collect();
    owners.sort_unstable();
    owners.dedup();
    owners
}

pub(crate) fn reopen_windows(owners: &[u32], app: &Path, dir: &Path) {
    let label = format!("{}.open", swap_label());
    for uid in owners {
        let file = format!("open-{}.plist", uid);
        let opened = write_job(dir, &file, &label, &open_arguments(app))
            .and_then(|path| {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                    .map_err(|e| format!("Could not share the window job: {}", e))
            })
            .and_then(|_| start_job(&format!("gui/{}", uid), dir, &file, &label));
        if let Err(err) = opened {
            log::warn!("Update: the window of user {} did not open again: {}", uid, err);
        }
    }
}

fn remove_quietly(path: &Path) {
    if path.exists() {
        if let Err(err) = std::fs::remove_dir_all(path) {
            log::warn!("Update: could not remove {}: {}", path.display(), err);
        }
    }
}

pub fn run_swap(staged: &str) -> Result<String, String> {
    if crate::platform::runs_as_root() && crate::shared_mac::still_on() {
        return run_root_swap(staged);
    }
    let app = installed_app();
    let dir = staging_dir()?;
    let staged = PathBuf::from(staged);
    if staged != dir.join(bundle_name()) {
        return Err("The update is not in this app's update folder".to_string());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if !exe.starts_with(&app) {
        return Err("Only the installed app can replace itself".to_string());
    }
    let requirement = designated_requirement(&app)?;
    let current = crate::VERSION;
    let version = check_bundle(&staged, &requirement, current)?;
    wait_until_no_session(&app)?;
    if other_user_runs_app(&app) {
        return Err("Another user on this Mac is running the app, the update was not installed".to_string());
    }
    check_bundle(&staged, &requirement, current)?;
    let running = app_processes(&app);
    let window_was_open = running.iter().any(|p| !first_arg(p).starts_with("--"));
    log::info!("Update: stopping {} app processes, window open: {}", running.len(), window_was_open);
    launchctl(&["bootout", &agent_target()]);
    stop_processes(&app);
    let previous = dir.join(format!("previous-{}.app", current));
    remove_quietly(&previous);
    std::fs::rename(&app, &previous).map_err(|e| {
        start_agent();
        if window_was_open {
            open_window(&app, &dir);
        }
        format!("Could not move the old app aside: {}", e)
    })?;
    if let Err(err) = std::fs::rename(&staged, &app) {
        let restored = std::fs::rename(&previous, &app);
        start_agent();
        if window_was_open {
            open_window(&app, &dir);
        }
        return Err(format!("Could not put the new app in place: {} (old app restored: {})", err, restored.is_ok()));
    }
    start_agent();
    if app_runs(&app, &version) {
        if window_was_open {
            open_window(&app, &dir);
        }
        remove_quietly(&previous);
        return Ok(format!("Updated from {} to {}", current, version));
    }
    log::error!("Update: version {} did not start, restoring {}", version, current);
    launchctl(&["bootout", &agent_target()]);
    stop_processes(&app);
    let failed = dir.join(format!("failed-{}.app", version));
    remove_quietly(&failed);
    let restored = std::fs::rename(&app, &failed).and_then(|_| std::fs::rename(&previous, &app));
    start_agent();
    if window_was_open {
        open_window(&app, &dir);
    }
    Err(format!(
        "Version {} did not start, version {} {}",
        version,
        current,
        if restored.is_ok() { "is back" } else { "could not be restored" }
    ))
}

fn run_root_swap(staged: &str) -> Result<String, String> {
    let app = installed_app();
    let dir = root_staging_dir();
    let staged = PathBuf::from(staged);
    if staged != dir.join(bundle_name()) {
        return Err("The update is not in the update folder of the root service".to_string());
    }
    let program = installed_program();
    let program_text = program.to_string_lossy().into_owned();
    let current = crate::VERSION;
    check_root_bundle(&staged)?;
    wait_until_no_session(&app)?;
    let version = check_root_bundle(&staged)?;
    let windows = window_owners(&app);
    log::info!("Update: installing version {} for the root service, windows open for users {:?}", version, windows);
    crate::shared_mac::stop_host();
    stop_processes(&app);
    let previous = dir.join(format!("previous-{}.app", current));
    remove_quietly(&previous);
    let swapped = std::fs::rename(&app, &previous)
        .map_err(|e| format!("Could not move the old app aside: {}", e))
        .and_then(|_| {
            std::fs::rename(&staged, &app).map_err(|e| {
                let restored = std::fs::rename(&previous, &app);
                format!("Could not put the new app in place: {} (old app restored: {})", e, restored.is_ok())
            })
        });
    if let Err(err) = swapped {
        restart_host_with_windows(&program_text, &windows, &app, &dir);
        return Err(err);
    }
    if crate::shared_mac::start_host(&program_text).is_ok() && reports_version(&program, &version) && stays_running(&daemon_target()) {
        reopen_windows(&windows, &app, &dir);
        remove_quietly(&previous);
        return Ok(format!("Updated from {} to {}", current, version));
    }
    log::error!("Update: version {} did not start for the root service, restoring {}", version, current);
    crate::shared_mac::stop_host();
    stop_processes(&app);
    let failed = dir.join(format!("failed-{}.app", version));
    remove_quietly(&failed);
    let restored = std::fs::rename(&app, &failed).and_then(|_| std::fs::rename(&previous, &app));
    restart_host_with_windows(&program_text, &windows, &app, &dir);
    Err(format!(
        "Version {} did not start, version {} {}",
        version,
        current,
        if restored.is_ok() { "is back" } else { "could not be restored" }
    ))
}

fn restart_host_with_windows(program: &str, windows: &[u32], app: &Path, dir: &Path) {
    if let Err(err) = crate::shared_mac::start_host(program) {
        log::error!("Update: the root service did not start again: {}", err);
    }
    reopen_windows(windows, app, dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_parts() {
        assert!(version_parts("1.46.97") > version_parts("1.46.96"));
        assert!(version_parts("1.47") > version_parts("1.46.99"));
        assert!(version_parts("10.13") < version_parts("10.13.6"));
        assert!(version_parts("27.0.1") >= version_parts("10.13"));
        assert_eq!(version_parts("27")[0], 27);
    }

    #[test]
    fn ps_lines_parse_with_padded_columns() {
        let prefix = "/Applications/HopToDesk.app/Contents/MacOS/";
        let p = parse_ps_line("18226   501 /Applications/HopToDesk.app/Contents/MacOS/hoptodesk", prefix).unwrap();
        assert_eq!((p.pid, p.uid, first_arg(&p)), (18226, 501, ""));
        let p = parse_ps_line("  930   502 /Applications/HopToDesk.app/Contents/MacOS/hoptodesk --connect 100000001", prefix).unwrap();
        assert_eq!((p.pid, p.uid, first_arg(&p)), (930, 502, "--connect"));
        assert!(parse_ps_line("  77   501 /usr/bin/ssh mini", prefix).is_none());
    }

    #[test]
    fn managed_switch_values() {
        assert_eq!(switch_value("false\n"), Some(false));
        assert_eq!(switch_value("0"), Some(false));
        assert_eq!(switch_value("TRUE"), Some(true));
        assert_eq!(switch_value(""), None);
        assert_eq!(switch_value("maybe"), None);
    }

    #[test]
    fn a_managed_file_others_can_change_is_ignored() {
        let dir = std::env::temp_dir().join(format!("mac-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("managed.plist");
        std::fs::write(&file, "<plist><dict><key>in_app_updates</key><false/></dict></plist>").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(managed_switch(&file, UPDATES_KEY), None);
        assert_eq!(managed_switch(&dir.join("missing.plist"), UPDATES_KEY), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_root_service_stages_in_its_own_folder() {
        assert_eq!(root_staging_dir(), crate::device_link::folder().join("update"));
        assert!(RELEASE_REQUIREMENT.contains("certificate leaf[subject.OU] = \"3VXM3YR3QV\""));
    }

    #[test]
    fn plist_values_are_escaped() {
        assert_eq!(xml_escape("/Users/a&b/<x>\""), "/Users/a&amp;b/&lt;x&gt;&quot;");
    }
}
