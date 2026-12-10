use hbb_common::{config::Config, log};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const FILE_NAME: &str = "session_history.jsonl";
pub const IPC_NAME: &str = "session-history";
pub const OPTION_NEW_PASSWORD_AFTER_SESSION: &str = "allow-new-otp-after-session";
const KEEP_DAYS: i64 = 90;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_ROWS: usize = 500;
const TEXT_CHARS: usize = 64;

static LIVE: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: String,
    pub start: i64,
    #[serde(default)]
    pub end: i64,
    pub peer_id: String,
    #[serde(default)]
    pub peer_name: String,
    pub kind: String,
    pub approved: String,
    #[serde(default)]
    pub second_factor: bool,
    #[serde(default)]
    pub allowed: Vec<String>,
    #[serde(default)]
    pub ended_by: String,
    #[serde(default)]
    pub live: bool,
}

pub struct Open {
    session: Session,
    done: bool,
}

impl Open {
    pub fn start(conn_id: i32, peer_id: &str, peer_name: &str, kind: &str, approved: &str, second_factor: bool, allowed: Vec<String>) -> Self {
        let start = chrono::Utc::now().timestamp();
        let session = Session {
            id: format!("{}-{}", start, conn_id),
            start,
            end: 0,
            peer_id: clip(peer_id),
            peer_name: clip(peer_name),
            kind: kind.to_owned(),
            approved: approved.to_owned(),
            second_factor,
            allowed,
            ended_by: String::new(),
            live: false,
        };
        LIVE.lock().unwrap().get_or_insert_with(HashSet::new).insert(session.id.clone());
        append(&session);
        Self { session, done: false }
    }

    pub fn finish(&mut self, ended_by: &str, allowed: Vec<String>) {
        if self.done {
            return;
        }
        self.done = true;
        if let Some(live) = LIVE.lock().unwrap().as_mut() {
            live.remove(&self.session.id);
        }
        self.session.end = chrono::Utc::now().timestamp().max(self.session.start);
        self.session.ended_by = ended_by.to_owned();
        if !allowed.is_empty() || self.session.allowed.is_empty() {
            self.session.allowed = allowed;
        }
        append(&self.session);
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let allowed = self.session.allowed.clone();
        self.finish("other", allowed);
    }
}

fn clip(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(TEXT_CHARS).collect()
}

pub fn ended_by(reason: &str) -> &'static str {
    match crate::drop_history::incoming_end_reason(reason) {
        Some((_, true)) => "lost",
        Some(_) if reason == "Peer close" => "viewer",
        Some(_) if reason == "auto disconnect" => "inactivity",
        Some(_) => "host",
        None => "other",
    }
}

pub fn history_path() -> PathBuf {
    Config::log_path().join(FILE_NAME)
}

fn append(session: &Session) {
    let _guard = FILE_LOCK.lock().unwrap();
    let path = history_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    if std::fs::metadata(&path).map_or(false, |m| m.len() > MAX_FILE_BYTES) {
        let kept = merge(read_lines(&path, KEEP_DAYS));
        let newest_half = (kept.len() + 1) / 2;
        let body: String = kept[..newest_half]
            .iter()
            .rev()
            .filter_map(|s| serde_json::to_string(s).ok())
            .map(|line| line + "\n")
            .collect();
        std::fs::write(&path, body).ok();
    }
    let Ok(line) = serde_json::to_string(session) else {
        return;
    };
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(mut file) => {
            file.write_all(format!("{}\n", line).as_bytes()).ok();
        }
        Err(err) => log::warn!("session history not saved: {}", err),
    }
}

fn read_lines(path: &Path, days: i64) -> Vec<Session> {
    let since = chrono::Utc::now().timestamp() - days.clamp(1, KEEP_DAYS) * 86_400;
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    std::io::BufReader::new(file)
        .lines()
        .filter_map(|line| line.ok())
        .filter_map(|line| serde_json::from_str::<Session>(&line).ok())
        .filter(|s| s.start >= since)
        .collect()
}

pub fn merge(lines: Vec<Session>) -> Vec<Session> {
    let mut by_id: HashMap<String, Session> = HashMap::new();
    for session in lines {
        match by_id.get(&session.id) {
            Some(old) if old.end > 0 && session.end == 0 => {}
            _ => {
                by_id.insert(session.id.clone(), session);
            }
        }
    }
    let mut sessions: Vec<Session> = by_id.into_values().collect();
    sessions.sort_by(|a, b| b.start.cmp(&a.start).then_with(|| b.id.cmp(&a.id)));
    sessions
}

pub fn read_file(path: &Path, days: i64) -> Vec<Session> {
    let live = LIVE.lock().unwrap().clone().unwrap_or_default();
    let mut sessions = merge(read_lines(path, days));
    sessions.truncate(MAX_ROWS);
    for s in sessions.iter_mut() {
        s.live = s.end == 0 && live.contains(&s.id);
    }
    sessions
}

pub fn read(days: i64) -> Vec<Session> {
    read_file(&history_path(), days)
}

pub fn read_json(days: i64) -> String {
    serde_json::to_string(&read(days)).unwrap_or_else(|_| "[]".to_owned())
}

pub fn new_password_after_session() -> bool {
    Config::get_option(OPTION_NEW_PASSWORD_AFTER_SESSION) == "Y"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, start: i64, end: i64) -> Session {
        Session {
            id: id.to_owned(),
            start,
            end,
            peer_id: "100000001".to_owned(),
            kind: "remote_control".to_owned(),
            approved: "click".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn end_line_replaces_start_line_and_newest_comes_first() {
        let merged = merge(vec![row("10-1", 10, 0), row("20-2", 20, 0), row("10-1", 10, 15)]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "20-2");
        assert_eq!(merged[1].end, 15);
    }

    #[test]
    fn a_later_start_line_never_hides_an_end() {
        let merged = merge(vec![row("10-1", 10, 15), row("10-1", 10, 0)]);
        assert_eq!(merged[0].end, 15);
    }

    #[test]
    fn end_reasons_are_plain_keys() {
        assert_eq!(ended_by("Peer close"), "viewer");
        assert_eq!(ended_by("Close requested from connection manager"), "host");
        assert_eq!(ended_by("auto disconnect"), "inactivity");
        assert_eq!(ended_by("Timeout"), "lost");
        assert_eq!(ended_by("switch sides"), "other");
    }

    #[test]
    fn names_are_clipped_and_lose_control_characters() {
        assert_eq!(clip("demo\n@demo-pc"), "demo@demo-pc");
        assert_eq!(clip(&"x".repeat(200)).len(), TEXT_CHARS);
    }
}
