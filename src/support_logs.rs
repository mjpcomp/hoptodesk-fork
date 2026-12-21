use hbb_common::{
    config::Config,
    lazy_static::lazy_static,
    log,
    ResultType,
};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

const DAYS: u64 = 7;
const RAW_BUDGET: u64 = 60 * 1024 * 1024;
const FILE_TAIL: u64 = 15 * 1024 * 1024;
const MAX_ZIP: usize = 19 * 1024 * 1024;

lazy_static! {
    static ref JOB: Mutex<Job> = Mutex::new(Job::default());
}

#[derive(Default)]
struct Job {
    state: &'static str,
    code: String,
    path: String,
    error: String,
    zip: Option<Vec<u8>>,
}

pub use crate::log_scrub::scrub;

fn dos_time() -> (u16, u16) {
    use hbb_common::chrono::{Datelike, Local, Timelike};
    let now = Local::now();
    let time = ((now.hour() as u16) << 11) | ((now.minute() as u16) << 5) | ((now.second() as u16) / 2);
    let date = (((now.year().max(1980) - 1980) as u16) << 9) | ((now.month() as u16) << 5) | (now.day() as u16);
    (time, date)
}

pub fn unzip(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let u16_at = |i: usize| data.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |i: usize| data.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut entries = Vec::new();
    let mut at = 0;
    while u32_at(at) == Some(0x0403_4b50) {
        let (Some(packed_len), Some(name_len), Some(extra_len)) = (u32_at(at + 18), u16_at(at + 26), u16_at(at + 28)) else {
            break;
        };
        let name_start = at + 30;
        let data_start = name_start + name_len + extra_len;
        let (Some(name), Some(packed)) = (data.get(name_start..name_start + name_len), data.get(data_start..data_start + packed_len)) else {
            break;
        };
        let mut plain = Vec::new();
        if flate2::read::DeflateDecoder::new(packed).read_to_end(&mut plain).is_ok() {
            entries.push((String::from_utf8_lossy(name).to_string(), plain));
        }
        at = data_start + packed_len;
    }
    entries
}

pub fn zip(entries: &[(String, Vec<u8>)]) -> ResultType<Vec<u8>> {
    use flate2::{write::DeflateEncoder, Compression, Crc};
    let (time, date) = dos_time();
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let mut crc = Crc::new();
        crc.update(data);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data)?;
        let packed = encoder.finish()?;
        let offset = out.len() as u32;
        let head = |sig: u32, buf: &mut Vec<u8>, central: bool| {
            buf.extend_from_slice(&sig.to_le_bytes());
            if central {
                buf.extend_from_slice(&20u16.to_le_bytes());
            }
            for v in [20u16, 0x0800, 8, time, date] {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            for v in [crc.sum(), packed.len() as u32, data.len() as u32] {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
        };
        head(0x0403_4b50, &mut out, false);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        head(0x0201_4b50, &mut central, true);
        for v in [0u16, 0, 0] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = out.len() as u32;
    let central_len = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    for v in [0u16, 0, entries.len() as u16, entries.len() as u16] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&central_len.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

fn wanted(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    name.ends_with(".log") || name == crate::drop_history::FILE_NAME
}

fn walk(root: &Path, prefix: &str, depth: u8, since: SystemTime, found: &mut Vec<(String, PathBuf, SystemTime, u64)>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if depth < 3 {
                walk(&path, &format!("{}{}/", prefix, name), depth + 1, since, found);
            }
        } else if wanted(&path) {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if modified >= since {
                let entry_name = match name.strip_suffix(".jsonl") {
                    Some(stem) => format!("{}{}.json", prefix, stem),
                    None => format!("{}{}", prefix, name),
                };
                found.push((entry_name, path, modified, meta.len()));
            }
        }
    }
}

#[cfg(windows)]
pub fn roots(all_users: bool) -> Vec<(String, PathBuf)> {
    let mut roots = vec![(String::new(), Config::log_path())];
    if all_users && crate::platform::is_root() {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        if let Ok(users) = std::fs::read_dir(format!("{}\\Users", drive)) {
            for (i, user) in users.flatten().enumerate() {
                let dir = user.path().join("AppData").join("Roaming").join(crate::get_app_name()).join("log");
                if dir.is_dir() {
                    roots.push((format!("user{}/", i + 1), dir));
                }
            }
        }
    }
    roots
}

#[cfg(not(windows))]
pub fn roots(_all_users: bool) -> Vec<(String, PathBuf)> {
    vec![(String::new(), Config::log_path())]
}

fn read_tail(path: &Path, size: u64) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    if size > FILE_TAIL {
        file.seek(SeekFrom::Start(size - FILE_TAIL)).ok()?;
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    Some(data)
}

fn collect(all_users: bool, budget: u64) -> Vec<(String, Vec<u8>, u64)> {
    let since = SystemTime::now() - Duration::from_secs(DAYS * 86_400);
    let mut found = Vec::new();
    for (prefix, root) in roots(all_users) {
        walk(&root, &prefix, 0, since, &mut found);
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.2));
    let mut used = 0u64;
    let mut entries = Vec::new();
    for (name, path, _, size) in found {
        let take = size.min(FILE_TAIL);
        if used + take > budget && !entries.is_empty() {
            continue;
        }
        if let Some(data) = read_tail(&path, size) {
            used += data.len() as u64;
            let raw = data.len() as u64;
            entries.push((name, scrub(&String::from_utf8_lossy(&data)).into_bytes(), raw));
        }
    }
    entries
}

pub fn bundle(all_users: bool, extra: Vec<(String, Vec<u8>)>) -> ResultType<Vec<u8>> {
    sized(all_users, extra, RAW_BUDGET, MAX_ZIP)
}

fn sized(all_users: bool, extra: Vec<(String, Vec<u8>)>, mut budget: u64, max_zip: usize) -> ResultType<Vec<u8>> {
    let collected = collect(all_users, budget);
    loop {
        let mut used = 0u64;
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, data, raw) in &collected {
            if used + raw > budget && !entries.is_empty() {
                continue;
            }
            used += raw;
            entries.push((name.clone(), data.clone()));
        }
        entries.extend(extra.iter().cloned());
        let packed = zip(&entries)?;
        if packed.len() <= max_zip || budget < 2 * 1024 * 1024 {
            return Ok(packed);
        }
        budget /= 2;
    }
}

#[cfg(windows)]
fn service_part() -> Vec<(String, Vec<u8>)> {
    if crate::platform::is_root() || !crate::platform::is_installed() {
        return Vec::new();
    }
    let fetched = std::thread::spawn(|| {
        hbb_common::tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(async {
                let mut conn = crate::ipc::connect(2000, "").await.ok()?;
                conn.send(&crate::ipc::Data::SupportLogBundle(None)).await.ok()?;
                match conn.next_timeout(30_000).await {
                    Ok(Some(crate::ipc::Data::SupportLogBundle(Some(encoded)))) => crate::decode64(encoded).ok(),
                    _ => None,
                }
            })
    })
    .join()
    .ok()
    .flatten();
    match fetched {
        Some(data) if !data.is_empty() => unzip(&data)
            .into_iter()
            .map(|(name, plain)| (format!("service/{}", name), plain))
            .collect(),
        _ => {
            log::info!("support logs: no service logs from the service");
            Vec::new()
        }
    }
}

#[cfg(not(windows))]
fn service_part() -> Vec<(String, Vec<u8>)> {
    Vec::new()
}

pub fn service_bundle_for_ipc() -> Option<String> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap();
        if last.map_or(false, |t| t.elapsed() < Duration::from_secs(20)) {
            return Some(String::new());
        }
        *last = Some(Instant::now());
    }
    match sized(false, Vec::new(), RAW_BUDGET / 2, MAX_ZIP / 2) {
        Ok(data) => Some(crate::encode64(data)),
        Err(err) => {
            log::warn!("support logs: service bundle failed: {}", err);
            Some(String::new())
        }
    }
}

pub fn send_now(all_users: bool) -> ResultType<String> {
    let data = bundle(all_users, Vec::new())?;
    crate::dashboard::upload_support_logs(data)
}

fn set_job(state: &'static str, code: String, path: String, error: String, zip: Option<Vec<u8>>) {
    let mut job = JOB.lock().unwrap();
    job.state = state;
    job.code = code;
    job.path = path;
    job.error = error;
    if zip.is_some() {
        job.zip = zip;
    }
}

pub fn start_send() {
    if JOB.lock().unwrap().state == "working" {
        return;
    }
    set_job("working", String::new(), String::new(), String::new(), None);
    std::thread::spawn(|| {
        let data = match bundle(false, service_part()) {
            Ok(data) => data,
            Err(err) => {
                set_job("failed", String::new(), String::new(), err.to_string(), None);
                return;
            }
        };
        match crate::dashboard::upload_support_logs(data.clone()) {
            Ok(code) => set_job("sent", code, String::new(), String::new(), Some(data)),
            Err(err) => {
                log::warn!("support logs: upload failed: {}", err);
                set_job("failed", String::new(), String::new(), err.to_string(), Some(data));
            }
        }
    });
}

pub fn save_to_desktop() {
    let cached = JOB.lock().unwrap().zip.clone();
    set_job("working", String::new(), String::new(), String::new(), None);
    std::thread::spawn(move || {
        let data = match cached {
            Some(data) => Ok(data),
            None => bundle(false, service_part()),
        };
        let dir = hbb_common::directories_next::UserDirs::new()
            .and_then(|u| u.desktop_dir().map(|d| d.to_path_buf()).or_else(|| Some(u.home_dir().to_path_buf())))
            .unwrap_or_else(std::env::temp_dir);
        let name = format!(
            "{}-logs-{}.zip",
            crate::get_app_name(),
            hbb_common::chrono::Local::now().format("%Y%m%d-%H%M")
        );
        let path = dir.join(name);
        match data.and_then(|d| std::fs::write(&path, &d).map(|_| d).map_err(Into::into)) {
            Ok(d) => set_job("saved", String::new(), path.to_string_lossy().to_string(), String::new(), Some(d)),
            Err(err) => set_job("failed", String::new(), String::new(), err.to_string(), None),
        }
    });
}

pub fn status() -> String {
    let job = JOB.lock().unwrap();
    hbb_common::serde_json::json!({
        "state": if job.state.is_empty() { "idle" } else { job.state },
        "code": job.code,
        "path": job.path,
        "error": job.error,
    })
    .to_string()
}

pub fn reset() {
    let mut job = JOB.lock().unwrap();
    job.state = "";
    job.code.clear();
    job.path.clear();
    job.error.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_removes_names_secrets_and_address_ends() {
        let line = r#"handle_peer_info :PeerInfo { username: "demo", hostname: "DESKTOP-EXAMPLE", platform: "Windows" } from 203.0.113.45:21116 and [2001:db8:85a3::8a2e:370:7334]:443 device_key=abc123 user@example.com at 12:34:56 127.0.0.1"#;
        let out = scrub(line);
        assert!(!out.contains("demo\""));
        assert!(!out.contains("DESKTOP-EXAMPLE"));
        assert!(out.contains("platform: \"Windows\""));
        assert!(out.contains("203.0.113.x:21116"));
        assert!(!out.contains("203.0.113.45"));
        assert!(out.contains("2001:db8:85a3::x"));
        assert!(!out.contains("7334"));
        assert!(!out.contains("abc123"));
        assert!(!out.contains("user@example.com"));
        assert!(out.contains("12:34:56"));
        assert!(out.contains("127.0.0.1"));
        assert_eq!(scrub("envs of user demo: [(\"KEY\", \"v\")]\n"), "(line removed)\n");
        assert!(scrub("version 1.46.85 build 10.0.19045.1").contains("1.46.85"));
        let paths = scrub("config C:\\Users\\demo\\AppData\\Roaming and /Users/example/Library and /home/demo/.local; start --server with user demo\n");
        assert!(!paths.contains("demo") && !paths.contains("example"), "{}", paths);
        assert!(paths.contains("C:\\Users\\(user)\\AppData") && paths.contains("/home/(user)/.local"));
        let sessions = scrub(r#"sessions: [WindowsSession { sid: 1, name: "RDP: demo (running)", special_fields: x }]"#);
        assert!(!sessions.contains("demo") && sessions.contains("sid: 1, name: (removed)"), "{}", sessions);
    }

    #[test]
    fn upload_sends_a_content_length_and_reads_the_code() {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                headers.push(line.trim().to_lowercase());
            }
            let length: usize = headers
                .iter()
                .find_map(|h| h.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                .unwrap_or(0);
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            let reply = r#"{"success":true,"code":"K7Q2-9DWM"}"#;
            let mut stream = stream;
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            (headers, body)
        });
        let packed = zip(&[("a.log".to_owned(), b"hello".to_vec())]).unwrap();
        let code = crate::dashboard::upload_support_logs_to(
            &format!("http://127.0.0.1:{}/api?action=uploadSupportLogs", port),
            "100000001".to_owned(),
            String::new(),
            "mac",
            packed.clone(),
        )
        .unwrap();
        let (headers, body) = server.join().unwrap();
        assert_eq!(code, "K7Q2-9DWM");
        assert!(headers.iter().any(|h| h.starts_with("content-length:")));
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"device_id\"") && text.contains("100000001"));
        assert!(body.windows(packed.len()).any(|w| w == packed.as_slice()));
    }

    #[test]
    fn zip_round_trips_and_has_an_end_record() {
        let entries = vec![("a.log".to_owned(), b"hello".to_vec()), ("b/c.log".to_owned(), vec![b'x'; 5000])];
        let packed = zip(&entries).unwrap();
        assert_eq!(&packed[..4], &[0x50, 0x4b, 0x03, 0x04]);
        let end = packed.len() - 22;
        assert_eq!(&packed[end..end + 4], &[0x50, 0x4b, 0x05, 0x06]);
        assert_eq!(u16::from_le_bytes([packed[end + 10], packed[end + 11]]), 2);
        assert_eq!(unzip(&packed), entries);
    }
}
