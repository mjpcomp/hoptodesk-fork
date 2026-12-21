use hbb_common::{
    base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine},
    sodiumoxide::crypto::sign,
};
use serde_json::Value;

const BUILD_SEAL_PUBLIC_KEY: &str = "xDb1HyepQ8mgdw4Kyf_w2cUQXUeL1WsXmwtoKVGnAOs";
const UPDATE_HOSTS: [&str; 2] = ["dashboard.hoptodesk.com", "eu.dashboard.hoptodesk.com"];
const DOWNLOAD_PREFIX: &str = "/downloads/custom-builds/";
pub const RELEASE_HOST: &str = "dl.hoptodesk.com";
const RELEASE_SEAL_HOST: &str = "dashboard.hoptodesk.com";

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub host: String,
    pub path: String,
    pub sha256: String,
    pub build_id: u64,
    pub seal: String,
}

impl Package {
    pub fn parse(v: &Value) -> Result<Self, String> {
        let host = v["host"].as_str().unwrap_or_default().to_ascii_lowercase();
        let path = v["path"].as_str().unwrap_or_default().to_string();
        let sha256 = v["sha256"].as_str().unwrap_or_default().to_ascii_lowercase();
        let build_id = v["build_id"].as_u64().unwrap_or(0);
        let seal = v["seal"].as_str().unwrap_or_default().to_string();
        if !UPDATE_HOSTS.contains(&host.as_str()) {
            return Err(hbb_common::brand::text("The download host is not a HopToDesk dashboard").into_owned());
        }
        if !download_path_ok(&path) {
            return Err("The download path is not a custom build package".to_string());
        }
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("The package sha256 is invalid".to_string());
        }
        if build_id == 0 || seal.is_empty() {
            return Err("The package build_id and seal are required".to_string());
        }
        Ok(Self { host, path, sha256, build_id, seal })
    }

    pub fn url(&self) -> String {
        format!("https://{}{}", self.host, self.path)
    }

    fn sealed_for(&self, owner: &str) -> bool {
        seal_valid(
            &["custom-update", &self.host, &self.build_id.to_string(), owner],
            &self.sha256,
            &self.seal,
        )
    }
}

fn download_path_ok(path: &str) -> bool {
    let (file, query) = path.split_once('?').unwrap_or((path, ""));
    let file_ok = file.starts_with(DOWNLOAD_PREFIX)
        && file.ends_with(".deb")
        && !file.contains("..")
        && file.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c));
    let query_ok = query.is_empty()
        || query.split('&').all(|part| match part.split_once('=') {
            Some(("exp", v)) => !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()),
            Some(("sig", v)) => !v.is_empty() && v.chars().all(|c| c.is_ascii_hexdigit()),
            _ => false,
        });
    file_ok && query_ok
}

pub fn seal_valid(fields: &[&str], sha256: &str, seal: &str) -> bool {
    let Ok(key) = URL_SAFE_NO_PAD.decode(BUILD_SEAL_PUBLIC_KEY) else {
        return false;
    };
    let Some(key) = sign::PublicKey::from_slice(&key) else {
        return false;
    };
    let Ok(signature) = URL_SAFE_NO_PAD.decode(seal) else {
        return false;
    };
    let Ok(signature) = sign::Signature::from_bytes(&signature) else {
        return false;
    };
    let mut lines = vec!["hoptodesk-seal-v1"];
    lines.extend_from_slice(fields);
    lines.push(sha256);
    sign::verify_detached(&signature, lines.join("\n").as_bytes(), &key)
}

#[derive(Debug)]
pub struct UpdatePlan {
    pub new: Package,
    pub rollback: Package,
}

pub fn check_request(request: &Value, owner: &str, current_build: u64) -> Result<UpdatePlan, String> {
    if owner.is_empty() || current_build == 0 {
        return Err("This app is not a branded build that can update itself".to_string());
    }
    let new = Package::parse(&request["package"])?;
    let rollback = Package::parse(&request["rollback"])?;
    if new.host != rollback.host {
        return Err("The new and rollback packages come from different dashboards".to_string());
    }
    if new.build_id <= current_build {
        return Err(format!(
            "Build {} is not newer than this device's build {}",
            new.build_id, current_build
        ));
    }
    if rollback.build_id != current_build {
        return Err("The rollback package is not this device's current build".to_string());
    }
    if !new.sealed_for(owner) {
        return Err("The new package is not sealed for this company's app".to_string());
    }
    if !rollback.sealed_for(owner) {
        return Err("The rollback package is not sealed for this company's app".to_string());
    }
    Ok(UpdatePlan { new, rollback })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Installer {
    Deb,
    Rpm,
}

impl Installer {
    fn install_function(self) -> &'static str {
        match self {
            Installer::Deb => r#"install_pkg() {
  dpkg -i --force-confold --force-downgrade "$1" || {
    DEBIAN_FRONTEND=noninteractive apt-get -f install -y && dpkg -i --force-confold --force-downgrade "$1"
  }
}"#,
            Installer::Rpm => r#"install_pkg() {
  rpm -U --force --oldpackage "$1"
}"#,
        }
    }
}

pub fn release_file_name(installer: Installer, arch: &str) -> Option<&'static str> {
    match (installer, arch) {
        (Installer::Deb, "x86_64") => Some("hoptodesk.deb"),
        (Installer::Deb, "aarch64") => Some("hoptodesk-arm64.deb"),
        (Installer::Rpm, "x86_64") => Some("hoptodesk.rpm"),
        _ => None,
    }
}

pub fn mac_release_file_name(arch: &str) -> &'static str {
    if arch == "aarch64" {
        "HopToDesk-silicon.dmg"
    } else {
        "HopToDesk.dmg"
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_PACKAGE_BYTES: usize = 300 * 1024 * 1024;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const DOWNLOAD_STALL: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn fetch_limited(url: &str, max_bytes: usize, what: &str, stall: std::time::Duration) -> Result<Vec<u8>, String> {
    use hbb_common::tokio::time::timeout;
    let url = url.to_string();
    let label = what.to_string();
    std::thread::spawn(move || {
        let what = label;
        let failed = |e: &dyn std::fmt::Display| format!("Could not download the {}: {}", what, e);
        let stalled = || format!("The {} download stalled", what);
        let too_large = || format!("The {} is too large", what);
        let rt = hbb_common::tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
        rt.block_on(async {
            let mut response = timeout(stall, crate::common::make_http_client().get(&url).send())
                .await
                .map_err(|_| stalled())?
                .map_err(|e| failed(&e))?;
            if !response.status().is_success() {
                return Err(failed(&format!("HTTP {}", response.status())));
            }
            let announced = response.content_length().unwrap_or(0);
            if announced > max_bytes as u64 {
                return Err(too_large());
            }
            let mut body = Vec::with_capacity(announced as usize);
            while let Some(chunk) = timeout(stall, response.chunk()).await.map_err(|_| stalled())?.map_err(|e| failed(&e))? {
                if body.len() + chunk.len() > max_bytes {
                    return Err(too_large());
                }
                body.extend_from_slice(&chunk);
            }
            Ok(body)
        })
    })
    .join()
    .map_err(|_| format!("The {} download thread failed", what))?
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn fetch_manifest(url: &str) -> Result<Value, String> {
    let bytes = fetch_limited(url, MAX_MANIFEST_BYTES, "update list", DOWNLOAD_STALL)?;
    serde_json::from_slice(&bytes).map_err(|e| format!("The update list is not valid: {}", e))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn fetch_checked(url: &str, sha256: &str, what: &str, label: &str) -> Result<Vec<u8>, String> {
    use sha2::{Digest, Sha256};
    let bytes = fetch_limited(url, MAX_PACKAGE_BYTES, what, DOWNLOAD_STALL)?;
    if format!("{:x}", Sha256::digest(&bytes)) != sha256 {
        return Err(format!("{} does not match its sealed checksum", label));
    }
    Ok(bytes)
}

pub fn is_version(v: &str) -> bool {
    !v.is_empty() && v.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

pub fn release_manifest_url(version: Option<&str>) -> String {
    match version {
        Some(version) => format!("https://{}/releases/{}/manifest.json", RELEASE_HOST, version),
        None => format!("https://{}/latest.json", RELEASE_HOST),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseFile {
    pub name: String,
    pub version: String,
    pub build: u64,
    pub sha256: String,
    seal: String,
}

impl ReleaseFile {
    fn from_manifest(manifest: &Value, name: &str) -> Result<Self, String> {
        let entry = &manifest["files"][name];
        let version = entry["version"].as_str().unwrap_or_default().to_string();
        let build = entry["build"].as_u64().unwrap_or(0);
        let sha256 = entry["sha256"].as_str().unwrap_or_default().to_ascii_lowercase();
        let seal = entry["seal"].as_str().unwrap_or_default().to_string();
        if !is_version(&version) || build == 0 {
            return Err(format!("{} is not published with a version and build", name));
        }
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("{} {} has no valid sha256", name, version));
        }
        if seal.is_empty() {
            return Err(format!("{} {} is not sealed", name, version));
        }
        Ok(Self { name: name.to_string(), version, build, sha256, seal })
    }

    fn sealed(&self) -> bool {
        seal_valid(&["release-build", RELEASE_SEAL_HOST, &self.build.to_string()], &self.sha256, &self.seal)
    }

    pub fn url(&self) -> String {
        format!("https://{}/releases/{}/{}", RELEASE_HOST, self.version, self.name)
    }
}

#[derive(Debug)]
pub struct ReleasePlan {
    pub new: ReleaseFile,
    pub rollback: ReleaseFile,
}

pub fn check_new_release(latest: &Value, name: &str, current_version: &str) -> Result<ReleaseFile, String> {
    let new = ReleaseFile::from_manifest(latest, name)?;
    if hbb_common::get_version_number(&new.version) <= hbb_common::get_version_number(current_version) {
        return Err(format!("This app is already on the latest version ({})", current_version));
    }
    if !new.sealed() {
        return Err(format!("{} {} is not sealed by the HopToDesk build", name, new.version));
    }
    Ok(new)
}

pub fn check_release(latest: &Value, current: &Value, name: &str, current_version: &str) -> Result<ReleasePlan, String> {
    let rollback = ReleaseFile::from_manifest(current, name)?;
    if rollback.version != current_version {
        return Err("The rollback package is not this app's version".to_string());
    }
    let new = check_new_release(latest, name, current_version)?;
    if !rollback.sealed() {
        return Err(format!("{} {} is not sealed by the HopToDesk build", name, rollback.version));
    }
    Ok(ReleasePlan { new, rollback })
}

fn safe_label(label: &str) -> bool {
    !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '.')
}

pub fn update_script(
    new_path: &std::path::Path,
    rollback_path: &std::path::Path,
    new_label: &str,
    old_label: &str,
    app: &str,
    installer: Installer,
) -> Result<String, String> {
    if app.is_empty() || !app.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        return Err(format!("The app name '{}' cannot name a Linux service", app));
    }
    if !safe_label(new_label) || !safe_label(old_label) {
        return Err("The update labels must be plain text".to_string());
    }
    Ok(format!(
        r#"#!/bin/sh
set -u
NEW='{new}'
OLD='{old}'
log() {{ logger -t hoptodesk-update "$*" 2>/dev/null; echo "$*"; }}
{install}
running() {{
  systemctl is-active --quiet {app} && /usr/bin/{app} --version >/dev/null 2>&1
}}
healthy() {{
  i=0
  while [ "$i" -lt 18 ]; do
    sleep 5
    if running; then
      pid=$(systemctl show -p MainPID --value {app})
      sleep 30
      if [ "$pid" != "0" ] && running && [ "$(systemctl show -p MainPID --value {app})" = "$pid" ]; then
        return 0
      fi
    fi
    i=$((i + 1))
  done
  return 1
}}
log "installing {new_label}"
if install_pkg "$NEW" && healthy; then
  log "{new_label} installed"
  rm -f "$NEW" "$OLD"
  exit 0
fi
log "{new_label} failed, rolling back to {old_label}"
install_pkg "$OLD"
systemctl restart {app}
log "rolled back to {old_label}"
rm -f "$NEW"
exit 1
"#,
        new = new_path.display(),
        old = rollback_path.display(),
        install = installer.install_function(),
        new_label = new_label,
        old_label = old_label,
        app = app,
    ))
}

#[cfg(target_os = "linux")]
pub mod linux {
    use super::{check_request, Installer};
    use hbb_common::log;
    use serde_json::Value;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const PARENT_DIR: &str = "/var/cache/hoptodesk";
    const UPDATE_DIR: &str = "/var/cache/hoptodesk/update";
    const UPDATE_UNIT: &str = "hoptodesk-update";

    pub fn update_running() -> bool {
        Command::new("systemctl")
            .args(["is-active", "--quiet", UPDATE_UNIT])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    pub fn install_as_root(request: &Value) -> Result<String, String> {
        if !crate::platform::is_root() {
            return Err("Only the root service installs updates".to_string());
        }
        if request["release"].as_bool() == Some(true) {
            return install_release();
        }
        let owner = hbb_common::config::custom_owner();
        let current = hbb_common::config::custom_build_id().parse::<u64>().unwrap_or(0);
        let plan = check_request(request, &owner, current)?;
        for tool in ["dpkg", "systemd-run", "systemctl"] {
            if !tool_exists(tool) {
                return Err(format!("This Linux has no {}, so the app cannot update itself", tool));
            }
        }
        if update_running() {
            return Err("An update is already running on this device".to_string());
        }
        prepare_dir()?;
        let new_path = download_checked(&plan.new.url(), &plan.new.sha256, &format!("Build {}", plan.new.build_id), "new.pkg")?;
        let rollback_path = download_checked(
            &plan.rollback.url(),
            &plan.rollback.sha256,
            &format!("Build {}", plan.rollback.build_id),
            "rollback.pkg",
        )?;
        start_script(
            &new_path,
            &rollback_path,
            &format!("build {}", plan.new.build_id),
            &format!("build {}", plan.rollback.build_id),
            Installer::Deb,
        )?;
        log::info!(
            "Custom update: build {} started, rollback build {}",
            plan.new.build_id,
            plan.rollback.build_id
        );
        Ok(format!("Update to build {} started", plan.new.build_id))
    }

    fn install_release() -> Result<String, String> {
        if !hbb_common::config::custom_build_id().is_empty()
            || !hbb_common::config::custom_owner().is_empty()
            || crate::get_app_name() != ["Hop", "To", "Desk"].concat()
        {
            return Err("This app does not update from the public download".to_string());
        }
        let installer = installed_with().ok_or_else(|| {
            "This app was not installed from a deb or rpm package, so it cannot update itself".to_string()
        })?;
        for tool in ["systemd-run", "systemctl"] {
            if !tool_exists(tool) {
                return Err(format!("This Linux has no {}, so the app cannot update itself", tool));
            }
        }
        let name = super::release_file_name(installer, std::env::consts::ARCH)
            .ok_or_else(|| "No update package is published for this Linux".to_string())?;
        if update_running() {
            return Err("An update is already running on this device".to_string());
        }
        let latest = super::fetch_manifest(&super::release_manifest_url(None))?;
        let current = super::fetch_manifest(&super::release_manifest_url(Some(crate::VERSION)))?;
        let plan = super::check_release(&latest, &current, name, crate::VERSION)?;
        prepare_dir()?;
        let new_label = format!("version {}", plan.new.version);
        let old_label = format!("version {}", plan.rollback.version);
        let new_path = download_checked(&plan.new.url(), &plan.new.sha256, &new_label, "new.pkg")?;
        let rollback_path = download_checked(&plan.rollback.url(), &plan.rollback.sha256, &old_label, "rollback.pkg")?;
        for (path, version) in [(&new_path, &plan.new.version), (&rollback_path, &plan.rollback.version)] {
            let found = package_version(installer, path)?;
            if &found != version {
                return Err(format!("The package for {} holds version {}", version, found));
            }
        }
        start_script(&new_path, &rollback_path, &new_label, &old_label, installer)?;
        log::info!("Release update: {} started, rollback {}", new_label, old_label);
        Ok(format!("Update to {} started", new_label))
    }

    fn start_script(new_path: &Path, rollback_path: &Path, new_label: &str, old_label: &str, installer: Installer) -> Result<(), String> {
        let script = super::update_script(new_path, rollback_path, new_label, old_label, &crate::get_app_name_lower(), installer)?;
        let script = write_private("update.sh", script.as_bytes())?;
        let status = Command::new("systemd-run")
            .arg(format!("--unit={}", UPDATE_UNIT))
            .args(["--collect", "--quiet", "/bin/sh"])
            .arg(&script)
            .status()
            .map_err(|e| format!("Could not start the update: {}", e))?;
        if !status.success() {
            return Err("Could not start the update job".to_string());
        }
        Ok(())
    }

    fn installed_with() -> Option<Installer> {
        let deb = tool_exists("dpkg")
            && Command::new("dpkg-query")
                .args(["-W", "-f=${Status}", "hoptodesk"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains("ok installed"))
                .unwrap_or(false);
        if deb {
            return Some(Installer::Deb);
        }
        let rpm = tool_exists("rpm")
            && Command::new("rpm")
                .args(["-q", "--quiet", "hoptodesk"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        rpm.then_some(Installer::Rpm)
    }

    fn package_version(installer: Installer, path: &Path) -> Result<String, String> {
        let output = match installer {
            Installer::Deb => Command::new("dpkg-deb").arg("-f").arg(path).arg("Version").output(),
            Installer::Rpm => Command::new("rpm").args(["-qp", "--queryformat", "%{VERSION}"]).arg(path).output(),
        }
        .map_err(|e| format!("Could not read the package version: {}", e))?;
        let version = String::from_utf8_lossy(&output.stdout)
            .trim()
            .split('-')
            .next()
            .unwrap_or_default()
            .to_string();
        if !output.status.success() || !super::is_version(&version) {
            return Err(format!("Could not read the version of {}", path.display()));
        }
        Ok(version)
    }

    fn tool_exists(name: &str) -> bool {
        ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
            .iter()
            .any(|dir| Path::new(dir).join(name).exists())
    }

    fn prepare_dir() -> Result<(), String> {
        for dir in [PARENT_DIR, UPDATE_DIR] {
            match std::fs::symlink_metadata(dir) {
                Ok(meta) => {
                    if !meta.file_type().is_dir() || meta.uid() != 0 {
                        return Err(format!("{} is not a directory owned by root", dir));
                    }
                }
                Err(_) => std::fs::create_dir(dir).map_err(|e| format!("Could not create {}: {}", dir, e))?,
            }
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("Could not secure {}: {}", dir, e))?;
        }
        for name in ["new.deb", "rollback.deb", "new.pkg", "rollback.pkg", "update.sh"] {
            let path = Path::new(UPDATE_DIR).join(name);
            if std::fs::symlink_metadata(&path).is_ok() {
                std::fs::remove_file(&path).map_err(|e| format!("Could not clear {}: {}", path.display(), e))?;
            }
        }
        Ok(())
    }

    fn write_private(name: &str, contents: &[u8]) -> Result<PathBuf, String> {
        let path = Path::new(UPDATE_DIR).join(name);
        hbb_common::fs::write_private_file(&path, contents)
            .map_err(|e| format!("Could not save {}: {}", path.display(), e))?;
        Ok(path)
    }

    fn download_checked(url: &str, sha256: &str, label: &str, name: &str) -> Result<PathBuf, String> {
        let bytes = super::fetch_checked(url, sha256, "package", label)?;
        write_private(name, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(build_id: u64) -> Value {
        serde_json::json!({
            "host": UPDATE_HOSTS[0],
            "path": format!("/downloads/custom-builds/42/{}/remotedesk.deb", build_id),
            "sha256": "a".repeat(64),
            "build_id": build_id,
            "seal": "AAAA",
        })
    }

    #[test]
    fn refuses_unbranded_downgrade_and_foreign_hosts() {
        let ok = serde_json::json!({ "package": package(11), "rollback": package(10) });
        assert!(check_request(&ok, "", 10).is_err());
        let older = serde_json::json!({ "package": package(9), "rollback": package(10) });
        assert!(check_request(&older, "u_example", 10).unwrap_err().contains("not newer"));
        let mut foreign = package(11);
        foreign["host"] = serde_json::json!("example.com");
        let req = serde_json::json!({ "package": foreign, "rollback": package(10) });
        assert!(check_request(&req, "u_example", 10).unwrap_err().contains("host"));
        let mut traversal = package(11);
        traversal["path"] = serde_json::json!("/downloads/custom-builds/../x.deb");
        assert!(Package::parse(&traversal).is_err());
        assert!(download_path_ok("/downloads/custom-builds/42/11/remotedesk.deb?exp=1893456000&sig=0a1b2c"));
        assert!(!download_path_ok("/downloads/custom-builds/42/11/remotedesk.deb?exp=1&next=https://example.com"));
        assert!(!download_path_ok("/downloads/custom-builds/42/11/remotedesk.exe"));
        assert!(check_request(&ok, "u_example", 10).unwrap_err().contains("not sealed"));
    }

    #[test]
    fn update_script_is_valid_shell() {
        for (installer, tool) in [(Installer::Deb, "dpkg -i"), (Installer::Rpm, "rpm -U")] {
            let script = update_script(
                std::path::Path::new("/var/cache/hoptodesk/update/new.pkg"),
                std::path::Path::new("/var/cache/hoptodesk/update/rollback.pkg"),
                "build 11",
                "build 10",
                "remotedesk",
                installer,
            )
            .unwrap();
            let path = std::env::temp_dir().join(format!("hoptodesk-update-test-{}.sh", std::process::id()));
            std::fs::write(&path, &script).unwrap();
            let status = std::process::Command::new("sh").arg("-n").arg(&path).status().unwrap();
            std::fs::remove_file(&path).ok();
            assert!(status.success());
            assert!(script.contains(tool));
            assert!(script.contains("installing build 11") && script.contains("rolling back to build 10"));
            assert!(script.contains("systemctl is-active --quiet remotedesk && /usr/bin/remotedesk --version"));
            assert!(script.contains("systemctl restart remotedesk"));
            assert!(!script.contains("--value hoptodesk") && !script.contains("restart hoptodesk"));
        }
    }

    #[test]
    fn update_script_refuses_unsafe_app_names() {
        let new = std::path::Path::new("/var/cache/hoptodesk/update/new.deb");
        let old = std::path::Path::new("/var/cache/hoptodesk/update/rollback.deb");
        let deb = Installer::Deb;
        assert!(update_script(new, old, "build 11", "build 10", "", deb).is_err());
        assert!(update_script(new, old, "build 11", "build 10", "remote desk", deb).is_err());
        assert!(update_script(new, old, "build 11", "build 10", "x;reboot", deb).is_err());
        assert!(update_script(new, old, "build 11\"; reboot", "build 10", "hoptodesk", deb).is_err());
        assert!(update_script(new, old, "version 1.46.97", "version 1.46.96", "hoptodesk", deb).is_ok());
    }

    fn release_entry(version: &str, build: u64, seal: &str) -> Value {
        serde_json::json!({ "version": version, "build": build, "sha256": "a".repeat(64), "seal": seal })
    }

    fn manifest(name: &str, entry: Value) -> Value {
        serde_json::json!({ "files": { name: entry } })
    }

    #[test]
    fn release_checks_version_rollback_and_seal() {
        let name = "hoptodesk.deb";
        let current = manifest(name, release_entry("1.46.96", 4213, "AAAA"));
        let same = manifest(name, release_entry("1.46.96", 4213, "AAAA"));
        assert!(check_release(&same, &current, name, "1.46.96").unwrap_err().contains("latest version"));
        let older = manifest(name, release_entry("1.46.95", 4100, "AAAA"));
        assert!(check_release(&older, &current, name, "1.46.96").unwrap_err().contains("latest version"));
        let newer = manifest(name, release_entry("1.46.97", 4300, "AAAA"));
        let wrong_rollback = manifest(name, release_entry("1.46.95", 4100, "AAAA"));
        assert!(check_release(&newer, &wrong_rollback, name, "1.46.96").unwrap_err().contains("rollback"));
        assert!(check_release(&newer, &current, name, "1.46.96").unwrap_err().contains("not sealed"));
        let unsealed = manifest(name, release_entry("1.46.97", 4300, ""));
        assert!(check_release(&unsealed, &current, name, "1.46.96").unwrap_err().contains("not sealed"));
        assert!(check_release(&newer, &serde_json::json!({}), name, "1.46.96").is_err());
        assert!(check_release(&newer, &current, "hoptodesk.rpm", "1.46.96").is_err());
        let mut bad_hash = release_entry("1.46.97", 4300, "AAAA");
        bad_hash["sha256"] = serde_json::json!("zz");
        assert!(check_release(&manifest(name, bad_hash), &current, name, "1.46.96").unwrap_err().contains("sha256"));
        let mut bad_version = release_entry("1.46.97;x", 4300, "AAAA");
        bad_version["version"] = serde_json::json!("1.46.97;x");
        assert!(check_release(&manifest(name, bad_version), &current, name, "1.46.96").is_err());
    }

    #[test]
    fn release_files_and_urls() {
        assert_eq!(release_file_name(Installer::Deb, "x86_64"), Some("hoptodesk.deb"));
        assert_eq!(release_file_name(Installer::Deb, "aarch64"), Some("hoptodesk-arm64.deb"));
        assert_eq!(release_file_name(Installer::Rpm, "x86_64"), Some("hoptodesk.rpm"));
        assert_eq!(release_file_name(Installer::Rpm, "aarch64"), None);
        assert_eq!(release_manifest_url(None), "https://dl.hoptodesk.com/latest.json");
        assert_eq!(release_manifest_url(Some("1.46.96")), "https://dl.hoptodesk.com/releases/1.46.96/manifest.json");
        let file = ReleaseFile::from_manifest(&manifest("hoptodesk.deb", release_entry("1.46.97", 4300, "AAAA")), "hoptodesk.deb").unwrap();
        assert_eq!(file.url(), "https://dl.hoptodesk.com/releases/1.46.97/hoptodesk.deb");
    }

    #[test]
    fn seal_rejects_garbage() {
        assert!(!seal_valid(&["custom-update", UPDATE_HOSTS[0], "11", "u_example"], &"a".repeat(64), "AAAA"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn serve_chunks_without_a_size(chunks: Vec<Vec<u8>>, then_hold: std::time::Duration) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            stream.read(&mut request).ok();
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n").ok();
            for chunk in chunks {
                stream.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).ok();
                stream.write_all(&chunk).ok();
                stream.write_all(b"\r\n").ok();
            }
            stream.flush().ok();
            std::thread::sleep(then_hold);
            stream.write_all(b"0\r\n\r\n").ok();
        });
        url
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_download_without_a_size_stops_at_the_limit_without_reading_to_the_end() {
        let url = serve_chunks_without_a_size(vec![vec![7u8; 3000]; 2], std::time::Duration::from_secs(30));
        let started = std::time::Instant::now();
        let refused = fetch_limited(&url, 4096, "package", std::time::Duration::from_secs(20)).unwrap_err();
        assert!(refused.contains("too large"), "{}", refused);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_download_under_the_limit_returns_every_byte() {
        let url = serve_chunks_without_a_size(vec![b"abc".to_vec(), b"def".to_vec()], std::time::Duration::ZERO);
        assert_eq!(fetch_limited(&url, 4096, "package", std::time::Duration::from_secs(20)).unwrap(), b"abcdef");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_download_with_another_checksum_is_refused() {
        let url = serve_chunks_without_a_size(vec![b"not the release".to_vec()], std::time::Duration::ZERO);
        let refused = fetch_checked(&url, &"0".repeat(64), "update", "Version 1.0.1").unwrap_err();
        assert!(refused.contains("does not match"), "{}", refused);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_download_that_stops_sending_gives_up() {
        let url = serve_chunks_without_a_size(vec![b"abc".to_vec()], std::time::Duration::from_secs(30));
        let refused = fetch_limited(&url, 4096, "package", std::time::Duration::from_millis(300)).unwrap_err();
        assert!(refused.contains("stalled"), "{}", refused);
    }
}
