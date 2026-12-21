use crate::platform::macos::{agent_label, agent_plist_path, launchctl, service_label};
use hbb_common::log;
use std::path::Path;
use std::time::{Duration, Instant};

pub const ARG: &str = "--login-window-watch";
const CHECK_EVERY: Duration = Duration::from_secs(10);
const TRIES_PER_SESSION: u32 = 3;
const FIRST_MANAGED_RETRY: Duration = Duration::from_secs(60);
const LONGEST_MANAGED_RETRY: Duration = Duration::from_secs(3600);
const LOGIN_WINDOW: u32 = 0;
const FIRST_PERSON: u32 = 500;
const FILE_MODE: u32 = 0o644;

fn label() -> String {
    format!("{}_watch", service_label())
}

pub fn plist_path() -> String {
    format!("/Library/LaunchDaemons/{}.plist", label())
}

fn target() -> String {
    format!("system/{}", label())
}

fn plist(program: &str) -> String {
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
        <integer>30</integer>
        <key>RunAtLoad</key>
        <true />
        <key>ProcessType</key>
        <string>Background</string>
        <key>ProgramArguments</key>
        <array>
            <string>{program}</string>
            <string>{ARG}</string>
        </array>
    </dict>
</plist>
"#,
        label = label()
    )
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Job {
    NotLoaded,
    NeverStarted,
    Started,
}

fn print_field<'a>(printed: &'a str, name: &str) -> Option<&'a str> {
    printed
        .lines()
        .find_map(|line| line.trim().strip_prefix(name)?.trim_start().strip_prefix('='))
        .map(str::trim)
}

fn job_from_print(printed: Option<&str>) -> Job {
    let Some(printed) = printed else {
        return Job::NotLoaded;
    };
    let never_ran = print_field(printed, "runs") == Some("0");
    let running = print_field(printed, "state") == Some("running");
    if never_ran && !running {
        Job::NeverStarted
    } else {
        Job::Started
    }
}

fn domain_of(console: u32) -> Option<String> {
    match console {
        LOGIN_WINDOW => Some("loginwindow".to_owned()),
        uid if uid >= FIRST_PERSON => Some(format!("gui/{}", uid)),
        _ => None,
    }
}

fn job_in(domain: &str) -> Job {
    let printed = std::process::Command::new("/bin/launchctl")
        .args(["print", &format!("{}/{}", domain, agent_label())])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    job_from_print(printed.as_deref())
}

fn start_in(domain: &str, job: Job) {
    let started = match job {
        Job::NotLoaded => launchctl(&["bootstrap", domain, &agent_plist_path()]),
        Job::NeverStarted => launchctl(&["kickstart", &format!("{}/{}", domain, agent_label())]),
        Job::Started => return,
    };
    log::info!("The service in {} was {:?}, start requested: {}", domain, job, started);
}

#[derive(Default)]
struct Watch {
    last: Option<(u32, Job)>,
    tries_for: Option<u32>,
    tries: u32,
}

impl Watch {
    fn should_start(&mut self, console: u32, job: Job) -> bool {
        if self.tries_for != Some(console) {
            self.tries_for = Some(console);
            self.tries = 0;
        }
        let seen_twice = self.last == Some((console, job));
        self.last = Some((console, job));
        if job == Job::Started || !seen_twice || self.tries >= TRIES_PER_SESSION {
            return false;
        }
        self.tries += 1;
        true
    }
}

fn managed_file_stamp() -> Option<(i64, i64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(crate::mac_update::MANAGED_SETTINGS).ok()?;
    Some((meta.mtime(), meta.mtime_nsec(), meta.len()))
}

type ManagedTrigger = (Option<(i64, i64, u64)>, Option<u32>, bool);

#[derive(Default)]
struct ManagedRetry {
    seen: Option<ManagedTrigger>,
    wait: Duration,
    next: Option<Instant>,
}

impl ManagedRetry {
    fn should_try(&mut self, trigger: ManagedTrigger, needed: impl FnOnce() -> bool, now: Instant) -> bool {
        if self.seen != Some(trigger) {
            self.seen = Some(trigger);
            self.wait = FIRST_MANAGED_RETRY;
        } else if self.next.map_or(true, |at| now < at) {
            return false;
        }
        if !needed() {
            self.next = None;
            return false;
        }
        self.next = Some(now + self.wait);
        self.wait = (self.wait * 2).min(LONGEST_MANAGED_RETRY);
        true
    }
}

pub fn run() {
    log::info!("Login window watch started");
    let mut watch = Watch::default();
    let mut managed = ManagedRetry::default();
    loop {
        let console = crate::shared_mac::console_uid();
        let trigger = (managed_file_stamp(), console, Path::new(&agent_plist_path()).exists());
        if managed.should_try(trigger, crate::shared_mac::managed_change_needed, Instant::now()) {
            crate::shared_mac::run_managed_choice();
        }
        if let (true, Some(console)) = (Path::new(&agent_plist_path()).exists(), console) {
            if let Some(domain) = domain_of(console) {
                let job = job_in(&domain);
                if watch.should_start(console, job) {
                    start_in(&domain, job);
                }
            }
        }
        std::thread::sleep(CHECK_EVERY);
    }
}

pub fn install(program: &str) {
    let path = plist_path();
    if !Path::new(&path).exists() {
        if let Err(e) = hbb_common::fs::replace_file(Path::new(&path), plist(program).as_bytes(), FILE_MODE) {
            log::error!("Could not write {}: {}", path, e);
            return;
        }
        crate::service_signer::pin_job(&path);
    }
    if !launchctl(&["print", &target()]) {
        let started = launchctl(&["bootstrap", "system", &path]);
        log::info!("Login window watch loaded: {}", started);
    }
}

pub fn restart() {
    if launchctl(&["print", &target()]) {
        launchctl(&["kickstart", "-k", &target()]);
    }
}

pub fn install_from_root_host() {
    if !crate::platform::runs_as_root() || !Path::new(&agent_plist_path()).exists() {
        return;
    }
    if let Some(program) = crate::shared_mac::installed_program() {
        install(&program);
    }
}

pub fn remove() {
    launchctl(&["bootout", &target()]);
    let path = plist_path();
    if let Err(e) = std::fs::remove_file(&path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::error!("Could not remove {}: {}", path, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELD_BACK: &str = "gui/501/com.example.app_server = {\n\tactive count = 0\n\tpath = /Library/LaunchAgents/com.example.app_server.plist\n\ttype = LaunchAgent\n\tstate = not running\n\truns = 0\n\tpended nondemand spawn = speculative\n\tlast exit code = (never exited)\n\tjob state = uninitialized\n}\n";

    #[test]
    fn a_loaded_job_that_never_ran_is_held_back() {
        assert_eq!(job_from_print(Some(HELD_BACK)), Job::NeverStarted);
    }

    #[test]
    fn a_running_or_finished_job_is_left_alone() {
        let running = HELD_BACK.replace("state = not running", "state = running").replace("runs = 0", "runs = 1");
        assert_eq!(job_from_print(Some(&running)), Job::Started);
        let exited = HELD_BACK.replace("runs = 0", "runs = 4");
        assert_eq!(job_from_print(Some(&exited)), Job::Started);
        let starting = HELD_BACK.replace("state = not running", "state = running");
        assert_eq!(job_from_print(Some(&starting)), Job::Started);
    }

    #[test]
    fn a_missing_job_is_not_loaded() {
        assert_eq!(job_from_print(None), Job::NotLoaded);
    }

    #[test]
    fn the_job_state_line_is_not_read_as_the_state() {
        let only_job_state = HELD_BACK.replace("\tstate = not running\n", "");
        assert_eq!(print_field(&only_job_state, "state"), None);
    }

    #[test]
    fn only_the_login_window_and_people_have_a_session() {
        assert_eq!(domain_of(0).as_deref(), Some("loginwindow"));
        assert_eq!(domain_of(501).as_deref(), Some("gui/501"));
        assert_eq!(domain_of(88), None);
    }

    #[test]
    fn starts_after_the_second_look_and_gives_up_after_three_tries() {
        let mut watch = Watch::default();
        assert!(!watch.should_start(0, Job::NeverStarted));
        assert!(watch.should_start(0, Job::NeverStarted));
        assert!(watch.should_start(0, Job::NeverStarted));
        assert!(watch.should_start(0, Job::NeverStarted));
        assert!(!watch.should_start(0, Job::NeverStarted));
        assert!(!watch.should_start(501, Job::NeverStarted));
        assert!(watch.should_start(501, Job::NeverStarted));
    }

    #[test]
    fn the_organization_choice_is_tried_again_until_it_holds() {
        let mut retry = ManagedRetry::default();
        let start = Instant::now();
        let fresh = (Some((1, 0, 10)), Some(0), true);
        assert!(retry.should_try(fresh, || true, start));
        assert!(!retry.should_try(fresh, || true, start + Duration::from_secs(30)));
        assert!(retry.should_try(fresh, || true, start + Duration::from_secs(61)));
        assert!(!retry.should_try(fresh, || true, start + Duration::from_secs(150)));
        assert!(retry.should_try(fresh, || true, start + Duration::from_secs(190)));
        let signed_in = (Some((1, 0, 10)), Some(501), true);
        assert!(retry.should_try(signed_in, || true, start + Duration::from_secs(191)));
        assert!(!retry.should_try(signed_in, || false, start + Duration::from_secs(260)));
        assert!(!retry.should_try(signed_in, || true, start + Duration::from_secs(4000)));
        assert!(!retry.should_try((None, Some(501), true), || false, start + Duration::from_secs(4001)));
    }

    #[test]
    fn a_started_job_is_never_started_again() {
        let mut watch = Watch::default();
        assert!(!watch.should_start(0, Job::Started));
        assert!(!watch.should_start(0, Job::Started));
    }

    #[test]
    fn the_watch_runs_the_installed_app_as_a_root_job() {
        let text = plist("/Applications/Example.app/Contents/MacOS/example");
        assert!(text.contains("<string>/Applications/Example.app/Contents/MacOS/example</string>"));
        assert!(text.contains(&format!("<string>{}</string>", ARG)));
        assert!(text.contains(&format!("<string>{}</string>", label())));
        assert!(!text.contains("UserName"));
    }
}
