use crate::platform::macos::{agent_plist_path, daemon_plist_path};
use hbb_common::log;
use std::{
    path::Path,
    process::Command,
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

const OLDEST_TESTED_MACOS: u32 = if cfg!(target_arch = "aarch64") { 14 } else { 27 };
const CONSTRAINT_KEY: &str = "SpawnConstraint";
const SERVICE_FILE_MODE: u32 = 0o644;

#[derive(Debug, PartialEq)]
struct Signer {
    team: String,
    identifier: String,
}

impl Signer {
    fn requirement(&self) -> String {
        format!(
            "=identifier \"{}\" and anchor apple generic and certificate leaf[subject.OU] = \"{}\"",
            self.identifier, self.team
        )
    }

    fn constraint(&self) -> serde_json::Value {
        serde_json::json!({ "team-identifier": self.team, "signing-identifier": self.identifier })
    }
}

fn field<'a>(codesign_output: &'a str, name: &str) -> Option<&'a str> {
    codesign_output
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        .map(str::trim)
}

fn parse_signer(codesign_output: &str) -> Option<Signer> {
    let team = field(codesign_output, "TeamIdentifier")?;
    let identifier = field(codesign_output, "Identifier")?;
    let team_is_valid = team.len() == 10 && team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    let identifier_is_valid =
        !identifier.is_empty() && identifier.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    (team_is_valid && identifier_is_valid).then(|| Signer {
        team: team.to_owned(),
        identifier: identifier.to_owned(),
    })
}

fn shown_signature(pid: &str) -> Option<String> {
    let shown = Command::new("/usr/bin/codesign").args(["-dv", pid]).output().ok()?;
    Some(format!("{}\n{}", String::from_utf8_lossy(&shown.stdout), String::from_utf8_lossy(&shown.stderr)))
}

fn read_own_signer() -> Option<Signer> {
    let macos = crate::mac_update::version_parts(&crate::mac_update::macos_version())[0];
    if macos < OLDEST_TESTED_MACOS {
        return None;
    }
    let pid = std::process::id().to_string();
    let signer = parse_signer(&shown_signature(&pid)?)?;
    let verified = Command::new("/usr/bin/codesign")
        .args(["--verify", "-R", &signer.requirement(), &pid])
        .output()
        .ok()?;
    verified.status.success().then_some(signer)
}

fn own_signer() -> Option<&'static Signer> {
    static OWN: OnceLock<Option<Signer>> = OnceLock::new();
    OWN.get_or_init(read_own_signer).as_ref()
}

fn shown_own_signer() -> Option<&'static Option<Signer>> {
    static SHOWN: OnceLock<Option<Option<Signer>>> = OnceLock::new();
    SHOWN
        .get_or_init(|| shown_signature(&std::process::id().to_string()).map(|text| parse_signer(&text)))
        .as_ref()
}

fn current_constraint(path: &Path) -> Option<serde_json::Value> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", CONSTRAINT_KEY, "json", "-o", "-"])
        .arg(path)
        .output()
        .ok()?;
    output.status.success().then(|| serde_json::from_slice(&output.stdout).ok()).flatten()
}

fn pin(path: &Path) -> Result<bool, String> {
    if !crate::platform::runs_as_root() || !path.exists() {
        return Ok(false);
    }
    let Some(signer) = own_signer() else {
        return Ok(false);
    };
    let wanted = signer.constraint();
    if current_constraint(path).as_ref() == Some(&wanted) {
        return Ok(false);
    }
    let edited = Command::new("/usr/bin/plutil")
        .args(["-replace", CONSTRAINT_KEY, "-json", &wanted.to_string(), "-o", "-"])
        .arg(path)
        .output()
        .map_err(|e| e.to_string())?;
    if !edited.status.success() || edited.stdout.is_empty() {
        return Err(String::from_utf8_lossy(&edited.stderr).trim().to_owned());
    }
    hbb_common::fs::replace_file(path, &edited.stdout, SERVICE_FILE_MODE).map_err(|e| e.to_string())?;
    Ok(true)
}

pub fn pin_job(path: &str) -> bool {
    match pin(Path::new(path)) {
        Ok(true) => {
            log::info!("{} now starts only a build signed like this one", path);
            true
        }
        Ok(false) => true,
        Err(e) => {
            log::error!("Could not limit {} to this app's signer: {}", path, e);
            false
        }
    }
}

fn refuses(constraint: Option<&serde_json::Value>, signer: Option<&Signer>) -> bool {
    constraint.is_some_and(|wanted| signer.map(Signer::constraint).as_ref() != Some(wanted))
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub fn agent_refuses_this_build() -> bool {
    static LAST: Mutex<Option<((SystemTime, u64), bool)>> = Mutex::new(None);
    let path = agent_plist_path();
    let path = Path::new(&path);
    let Some(stamp) = file_stamp(path) else {
        return false;
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((seen, answer)) = *last {
        if seen == stamp {
            return answer;
        }
    }
    let Some(signer) = shown_own_signer() else {
        return false;
    };
    let answer = refuses(current_constraint(path).as_ref(), signer.as_ref());
    if answer {
        log::info!("{} starts only another signer's build, so this app offers Install", path.display());
    }
    *last = Some((stamp, answer));
    answer
}

pub fn pin_installed_jobs() -> bool {
    let agent = pin_job(&agent_plist_path());
    let daemon = pin_job(&daemon_plist_path());
    let watch = pin_job(&crate::login_window_watch::plist_path());
    agent && daemon && watch
}

pub fn run_step() -> i32 {
    if pin_installed_jobs() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGNED: &str = "Executable=/Applications/Example.app/Contents/MacOS/example\nIdentifier=com.example.app\nFormat=app bundle with Mach-O universal (x86_64 arm64)\nTeamIdentifier=ABCDE12345\n";

    #[test]
    fn reads_the_team_and_identifier_of_a_developer_id_build() {
        assert_eq!(
            parse_signer(SIGNED),
            Some(Signer {
                team: "ABCDE12345".to_owned(),
                identifier: "com.example.app".to_owned()
            })
        );
    }

    #[test]
    fn an_ad_hoc_or_odd_signature_pins_nothing() {
        assert_eq!(parse_signer(&SIGNED.replace("ABCDE12345", "not set")), None);
        assert_eq!(parse_signer(&SIGNED.replace("TeamIdentifier=ABCDE12345\n", "")), None);
        assert_eq!(parse_signer(&SIGNED.replace("ABCDE12345", "ABCDE1234\"")), None);
        assert_eq!(parse_signer(&SIGNED.replace("com.example.app", "com.example.app\" or true")), None);
        assert_eq!(parse_signer(&SIGNED.replace("Identifier=com.example.app\n", "")), None);
    }

    #[test]
    fn only_a_file_pinned_to_another_signer_refuses_this_build() {
        let ours = parse_signer(SIGNED).unwrap();
        let other_team = parse_signer(&SIGNED.replace("ABCDE12345", "ZYXWV98765")).unwrap();
        let other_identifier = parse_signer(&SIGNED.replace("com.example.app", "com.example.other")).unwrap();
        assert!(!refuses(None, Some(&ours)));
        assert!(!refuses(None, None));
        assert!(!refuses(Some(&ours.constraint()), Some(&ours)));
        assert!(refuses(Some(&ours.constraint()), None));
        assert!(refuses(Some(&other_team.constraint()), Some(&ours)));
        assert!(refuses(Some(&other_identifier.constraint()), Some(&ours)));
    }

    #[test]
    fn the_constraint_and_requirement_name_the_same_signer() {
        let signer = parse_signer(SIGNED).unwrap();
        assert_eq!(
            signer.constraint(),
            serde_json::json!({ "signing-identifier": "com.example.app", "team-identifier": "ABCDE12345" })
        );
        assert_eq!(
            signer.requirement(),
            "=identifier \"com.example.app\" and anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\""
        );
    }
}
