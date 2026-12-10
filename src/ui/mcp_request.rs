use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hbb_common::log;

pub const TAKE_WITHIN: Duration = Duration::from_secs(10);
pub const ANSWER_WITHIN: Duration = Duration::from_secs(12);

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[derive(Default)]
pub struct Queue(Vec<(u64, String)>);

impl Queue {
    pub fn push(&mut self, line: &str, now_ms: u64) {
        let mut parts = line.splitn(3, '|');
        let (Some(request_id), Some(sent_ms), Some(payload)) = (parts.next(), parts.next(), parts.next()) else {
            log::warn!("Ignored a malformed MCP request");
            return;
        };
        let sent_ms = sent_ms.parse().unwrap_or(now_ms);
        self.0.push((sent_ms + TAKE_WITHIN.as_millis() as u64, format!("{}|{}", request_id, payload)));
    }

    pub fn take(&mut self, now_ms: u64) -> Vec<String> {
        self.drop_stale(now_ms);
        std::mem::take(&mut self.0).into_iter().map(|(_, request)| request).collect()
    }

    pub fn next(&mut self, now_ms: u64, ready: impl Fn(&str) -> bool) -> Option<String> {
        self.drop_stale(now_ms);
        let at = self.0.iter().position(|(_, request)| ready(split(request).1))?;
        Some(self.0.remove(at).1)
    }

    fn drop_stale(&mut self, now_ms: u64) {
        let before = self.0.len();
        self.0.retain(|(deadline, _)| now_ms < *deadline);
        if self.0.len() < before {
            log::warn!("Dropped {} MCP requests the window did not take in time", before - self.0.len());
        }
    }
}

pub fn split(request: &str) -> (&str, &str) {
    request.split_once('|').unwrap_or(("", request))
}

pub fn parse_tunnel(payload: &str) -> Option<(i32, String, i32)> {
    let mut parts = payload.splitn(3, '|');
    let port = parts.next()?.parse().ok().filter(|p| (1..=65535).contains(p))?;
    let host = parts.next()?;
    let remote_port = parts.next()?.parse().ok().filter(|p| (1..=65535).contains(p))?;
    let host = if host.is_empty() { "localhost" } else { host };
    Some((port, host.to_owned(), remote_port))
}

#[derive(Debug, PartialEq)]
pub enum TunnelPlan {
    Add,
    AlreadyOpen,
    PortTaken(String),
}

pub fn plan_tunnel(existing: &[(i32, String, i32)], port: i32, host: &str, remote_port: i32) -> TunnelPlan {
    match existing.iter().find(|(p, _, _)| *p == port) {
        None => TunnelPlan::Add,
        Some((_, h, rp)) if h == host && *rp == remote_port => TunnelPlan::AlreadyOpen,
        Some((_, h, rp)) => TunnelPlan::PortTaken(format!(
            "Local port {} already forwards to {}:{} in this window. Pick another local port.",
            port,
            if h.is_empty() { "localhost" } else { h },
            rp
        )),
    }
}

#[derive(Default)]
pub struct TunnelWaits(Vec<(String, i32, u64)>);

impl TunnelWaits {
    pub fn add(&mut self, request_id: &str, port: i32, now_ms: u64) {
        self.0.push((request_id.to_owned(), port, now_ms + ANSWER_WITHIN.as_millis() as u64));
    }

    pub fn settle(
        &mut self,
        now_ms: u64,
        listen_result: impl Fn(i32) -> Option<Result<(), String>>,
    ) -> Vec<(String, i32, Result<(), String>)> {
        let mut settled = Vec::new();
        self.0.retain(|(request_id, port, deadline)| match listen_result(*port) {
            Some(result) => {
                settled.push((request_id.clone(), *port, result));
                false
            }
            None => now_ms < *deadline,
        });
        settled
    }
}

fn answer_path(request_id: &str) -> Option<PathBuf> {
    let valid = !request_id.is_empty()
        && request_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| {
        hbb_common::fs::private_temp_dir().join(format!("hoptodesk-mcp-request-{}", request_id))
    })
}

pub fn new_request() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let request_id = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    if let Some(path) = answer_path(&request_id) {
        let _ = std::fs::remove_file(path);
    }
    request_id
}

pub fn answer(request_id: &str, outcome: Result<&str, &str>) {
    let Some(path) = answer_path(request_id) else {
        return;
    };
    let text = match outcome {
        Ok(detail) => format!("ok:{}", detail),
        Err(problem) => format!("error:{}", problem),
    };
    let staging = path.with_extension("part");
    let _ = std::fs::remove_file(&staging);
    let written = hbb_common::fs::create_private_file(&staging)
        .and_then(|mut file| std::io::Write::write_all(&mut file, text.as_bytes()));
    if written.is_ok() {
        let _ = std::fs::rename(&staging, &path);
    }
}

fn parse_answer(text: &str) -> Option<Result<String, String>> {
    match text.strip_prefix("ok:") {
        Some(detail) => Some(Ok(detail.to_owned())),
        None => text.strip_prefix("error:").map(|problem| Err(problem.to_owned())),
    }
}

pub fn wait_for_answer(request_id: &str, within: Duration) -> Option<Result<String, String>> {
    let path = answer_path(request_id)?;
    let deadline = Instant::now() + within;
    loop {
        let outcome = std::fs::read_to_string(&path).ok().and_then(|text| parse_answer(&text));
        if outcome.is_some() || Instant::now() >= deadline {
            let _ = std::fs::remove_file(&path);
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000_000;

    #[test]
    fn a_burst_inside_one_poll_keeps_every_request_in_order() {
        let mut queue = Queue::default();
        for i in 1..=10 {
            queue.push(&format!("r{i}|{T}|0|C:\\pipetest\\photo20.jpg|/Users/example/d{i}.jpg"), T);
        }
        let taken = queue.take(T + 300);
        assert_eq!(taken.len(), 10);
        assert_eq!(taken[0], "r1|0|C:\\pipetest\\photo20.jpg|/Users/example/d1.jpg");
        assert!(taken.iter().enumerate().all(|(i, r)| r.starts_with(&format!("r{}|0|", i + 1))));
        assert!(queue.take(T + 600).is_empty());
    }

    #[test]
    fn next_hands_out_one_request_at_a_time_in_order() {
        let mut queue = Queue::default();
        for i in 1..=5 {
            queue.push(&format!("c{i}|{T}|\"line one\\nline {i}\""), T);
        }
        let taken: Vec<_> = std::iter::from_fn(|| queue.next(T + 300, |_| true)).collect();
        assert_eq!(taken.len(), 5);
        assert_eq!(taken[0], "c1|\"line one\\nline 1\"");
        assert_eq!(taken[4], "c5|\"line one\\nline 5\"");
    }

    #[test]
    fn next_skips_requests_the_window_is_not_ready_for() {
        let mut queue = Queue::default();
        queue.push(&format!("a|{T}|display:shrink"), T);
        queue.push(&format!("b|{T}|windows-session:2"), T);
        let login_time = |payload: &str| payload.starts_with("windows-session:");
        assert_eq!(queue.next(T + 1, login_time).as_deref(), Some("b|windows-session:2"));
        assert_eq!(queue.next(T + 1, login_time), None);
        assert_eq!(queue.next(T + 2, |_| true).as_deref(), Some("a|display:shrink"));
    }

    #[test]
    fn the_time_limit_counts_from_when_the_tool_sent_the_request() {
        let mut queue = Queue::default();
        let limit = TAKE_WITHIN.as_millis() as u64;
        queue.push(&format!("late|{T}|0|a|b"), T + limit - 1);
        queue.push(&format!("fresh|{}|0|a|b", T + 1), T + limit - 1);
        assert_eq!(queue.take(T + limit), vec!["fresh|0|a|b".to_owned()]);
        queue.push(&format!("late|{T}|x"), T);
        assert_eq!(queue.next(T + limit, |_| true), None);
        assert!(TAKE_WITHIN < ANSWER_WITHIN);
    }

    #[test]
    fn an_older_app_request_without_a_send_time_counts_from_arrival() {
        let mut queue = Queue::default();
        queue.push("||0|a|b", T);
        queue.push("broken", T);
        assert_eq!(queue.take(T + 1), vec!["|0|a|b".to_owned()]);
        assert_eq!(split("|chat"), ("", "chat"));
    }

    #[test]
    fn tunnel_requests_are_read_and_checked() {
        assert_eq!(parse_tunnel("15101|localhost|22"), Some((15101, "localhost".to_owned(), 22)));
        assert_eq!(parse_tunnel("15101||22"), Some((15101, "localhost".to_owned(), 22)));
        assert_eq!(parse_tunnel("0|localhost|22"), None);
        assert_eq!(parse_tunnel("15101|localhost|70000"), None);
        assert_eq!(parse_tunnel("15101|localhost"), None);
    }

    #[test]
    fn a_tunnel_on_a_taken_local_port_is_refused() {
        let existing = vec![(15101, "localhost".to_owned(), 22), (15102, "".to_owned(), 80)];
        assert_eq!(plan_tunnel(&existing, 15103, "localhost", 22), TunnelPlan::Add);
        assert_eq!(plan_tunnel(&existing, 15101, "localhost", 22), TunnelPlan::AlreadyOpen);
        assert_eq!(
            plan_tunnel(&existing, 15102, "localhost", 22),
            TunnelPlan::PortTaken(
                "Local port 15102 already forwards to localhost:80 in this window. Pick another local port.".to_owned()
            )
        );
    }

    #[test]
    fn a_tunnel_is_answered_once_its_listener_reports() {
        let mut waits = TunnelWaits::default();
        waits.add("t1", 15101, T);
        waits.add("t2", 15102, T);
        waits.add("t3", 15103, T);
        let results = |port: i32| match port {
            15101 => Some(Ok(())),
            15102 => Some(Err("address in use".to_owned())),
            _ => None,
        };
        let settled = waits.settle(T + 300, results);
        assert_eq!(
            settled,
            vec![("t1".to_owned(), 15101, Ok(())), ("t2".to_owned(), 15102, Err("address in use".to_owned()))]
        );
        assert!(waits.settle(T + 600, results).is_empty());
        assert!(waits.settle(T + ANSWER_WITHIN.as_millis() as u64, results).is_empty());
        assert!(waits.settle(T + 1, |_| Some(Ok(()))).is_empty());
    }

    #[test]
    fn the_caller_hears_the_outcome_only_after_the_window_acted() {
        let request_id = new_request();
        assert_eq!(wait_for_answer(&request_id, Duration::from_millis(120)), None);
        answer(&request_id, Ok("42"));
        assert_eq!(wait_for_answer(&request_id, Duration::from_millis(120)), Some(Ok("42".to_owned())));
        assert_eq!(wait_for_answer(&request_id, Duration::from_millis(60)), None);
        answer(&request_id, Err("Button 'x' is not in the toolbar."));
        assert_eq!(
            wait_for_answer(&request_id, Duration::from_millis(120)),
            Some(Err("Button 'x' is not in the toolbar.".to_owned()))
        );
        assert_ne!(new_request(), request_id);
        assert_eq!(parse_answer(""), None);
        assert_eq!(parse_answer("ok"), None);
    }

    #[test]
    fn a_request_id_cannot_name_another_file() {
        assert!(answer_path("").is_none());
        assert!(answer_path("../x").is_none());
        assert!(answer_path("1-2\\x").is_none());
        assert!(answer_path("1.part").is_none());
        answer("../x", Ok(""));
        assert!(answer_path("123-4").is_some());
    }
}
