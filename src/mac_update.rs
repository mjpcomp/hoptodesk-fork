use crate::custom_update;
use crate::platform::macos::{agent_label, agent_target, gui_domain, launchctl};
use hbb_common::log;
use std::{
    ffi::CString,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub const SWAP_ARG: &str = "--update-swap";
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

fn version_parts(v: &str) -> Vec<u32> {
    let mut parts: Vec<u32> = v.trim().split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(3, 0);
    parts
}

fn macos_version() -> String {
    Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn can_install_in_place() -> bool {
    let app = installed_app();
    is_standard_release()
        && crate::platform::is_installed()
        && version_parts(&macos_version())[0] >= OLDEST_TESTED_MACOS
        && writable(Path::new("/Applications"))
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

fn staging_dir() -> Result<PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| "No home folder for the update".to_string())?;
    Ok(PathBuf::from(home)
        .join("Library/Caches")
        .join(format!("{}.update", crate::platform::macos::service_label())))
}

fn swap_label() -> String {
    format!("{}.update", crate::platform::macos::service_label())
}

fn job_status(label: &str) -> (bool, Option<u32>) {
    let target = format!("{}/{}", gui_domain(), label);
    let Ok(output) = Command::new("/bin/launchctl").args(["print", &target]).output() else {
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

pub fn swap_running() -> bool {
    job_status(&swap_label()).0
}

fn prepare_staging() -> Result<PathBuf, String> {
    let dir = staging_dir()?;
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

fn start_job(dir: &Path, file: &str, label: &str) -> Result<(), String> {
    let domain = gui_domain();
    let target = format!("{}/{}", domain, label);
    launchctl(&["bootout", &target]);
    let plist = dir.join(file).to_string_lossy().into_owned();
    if !launchctl(&["bootstrap", &domain, &plist]) || !launchctl(&["kickstart", &target]) {
        return Err(format!("Could not start the job {}", label));
    }
    Ok(())
}

fn submit_swap(dir: &Path, staged: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not find this app: {}", e))?;
    let label = swap_label();
    write_job(
        dir,
        "swap.plist",
        &label,
        &[exe.to_string_lossy().into_owned(), SWAP_ARG.to_string(), staged.to_string_lossy().into_owned()],
    )?;
    start_job(dir, "swap.plist", &label).map_err(|_| "Could not start the update job".to_string())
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

pub fn start_release_update() -> Result<String, String> {
    if !can_install_in_place() {
        return Err("This Mac cannot install the update by itself".to_string());
    }
    let _lock = StartLock::take()?;
    if swap_running() {
        return Err("An update is already running on this Mac".to_string());
    }
    let name = custom_update::mac_release_file_name(std::env::consts::ARCH);
    let latest = custom_update::fetch_manifest(&custom_update::release_manifest_url(None))?;
    let release = custom_update::check_new_release(&latest, name, crate::VERSION)?;
    let dir = prepare_staging()?;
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
    let requirement = designated_requirement(&installed_app())?;
    let version = check_bundle(&staged, &requirement, crate::VERSION)?;
    if version != release.version {
        return Err(format!("The update for {} holds version {}", release.version, version));
    }
    submit_swap(&dir, &staged)?;
    log::info!("Update: version {} staged, the swap job starts when no session is open", version);
    Ok(format!("Update to version {} started. It installs when no session is open.", version))
}

struct AppProcess {
    pid: i32,
    uid: u32,
    args: String,
}

fn app_processes(app: &Path) -> Vec<AppProcess> {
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
    match crate::ipc::controlled_session_count() {
        Some(count) => count > 0,
        None => job_status(&agent_label()).0,
    }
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
        if job_status(&agent_label()).0 || launchctl(&["kickstart", &agent_target()]) {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    log::error!("Update: could not start the service again");
}

fn app_runs(app: &Path, version: &str) -> bool {
    let plist = crate::platform::macos::agent_plist_path();
    if !Path::new(&plist).exists() {
        let output = Command::new(app.join("Contents/MacOS").join(crate::get_app_name().to_lowercase()))
            .arg("--version")
            .output();
        return output.map(|o| String::from_utf8_lossy(&o.stdout).trim() == version).unwrap_or(false);
    }
    let label = agent_label();
    let deadline = Instant::now() + SERVICE_START_WAIT;
    let mut stable_pid = None;
    let mut stable_since = Instant::now();
    while Instant::now() < deadline {
        let (running, pid) = job_status(&label);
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
    let started = write_job(dir, "open.plist", &label, &["/usr/bin/open".to_string(), "-n".to_string(), app.to_string_lossy().into_owned()])
        .map(|_| ())
        .and_then(|_| start_job(dir, "open.plist", &label));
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

fn remove_quietly(path: &Path) {
    if path.exists() {
        if let Err(err) = std::fs::remove_dir_all(path) {
            log::warn!("Update: could not remove {}: {}", path.display(), err);
        }
    }
}

pub fn run_swap(staged: &str) -> Result<String, String> {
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
    let waiting_since = Instant::now();
    let mut logged = false;
    while session_open(&app) {
        if waiting_since.elapsed() > SESSION_WAIT {
            return Err("A session stayed open, the update was not installed".to_string());
        }
        if !logged {
            log::info!("Update: a session is open, waiting for it to end");
            logged = true;
        }
        std::thread::sleep(Duration::from_secs(10));
    }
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
    fn plist_values_are_escaped() {
        assert_eq!(xml_escape("/Users/a&b/<x>\""), "/Users/a&amp;b/&lt;x&gt;&quot;");
    }
}
