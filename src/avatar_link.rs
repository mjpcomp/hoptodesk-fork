use hbb_common::{lazy_static::lazy_static, log, tokio};
use std::{sync::Mutex, time::{Duration, Instant}};

const POLL_EVERY: Duration = Duration::from_secs(2);
const GIVE_UP_AFTER: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

lazy_static! {
    static ref JOB: Mutex<Job> = Mutex::new(Job::default());
}

#[derive(Default)]
struct Job {
    run: u64,
    state: &'static str,
    code: String,
    url: String,
    name: String,
}

fn set_state(run: u64, state: &'static str) {
    let mut job = JOB.lock().unwrap();
    if job.run == run {
        job.state = state;
    }
}

fn is_hex(s: &str, min: usize, max: usize) -> bool {
    s.len() >= min && s.len() <= max && s.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn post(client: &reqwest::Client, action: &str, body: serde_json::Value) -> Option<serde_json::Value> {
    let url = format!("{}?action={}", crate::dashboard::dashboard_api_base(), action);
    let resp = tokio::time::timeout(REQUEST_TIMEOUT, client.post(&url).json(&body).send()).await.ok()?.ok()?;
    resp.json::<serde_json::Value>().await.ok()
}

async fn run_link(run: u64) -> Option<(String, String)> {
    let client = crate::common::make_http_client();
    let device_name = crate::common::hostname();
    let started = match post(&client, "avatarLinkStart", serde_json::json!({ "device_name": device_name })).await {
        Some(v) if v["success"].as_bool() == Some(true) => v,
        _ => {
            set_state(run, "failed");
            return None;
        }
    };
    let link_id = started["link_id"].as_str().unwrap_or("").to_string();
    let poll_secret = started["poll_secret"].as_str().unwrap_or("").to_string();
    let code = started["user_code"].as_str().unwrap_or("").to_string();
    if !is_hex(&link_id, 32, 32) || !is_hex(&poll_secret, 32, 32) || code.is_empty() {
        set_state(run, "failed");
        return None;
    }
    {
        let mut job = JOB.lock().unwrap();
        if job.run != run {
            return None;
        }
        job.state = "waiting";
        job.code = code;
        job.url = format!("{}/avatar-link?l={}", crate::dashboard::web_base_url(), link_id);
    }
    let begun = Instant::now();
    while begun.elapsed() < GIVE_UP_AFTER {
        tokio::time::sleep(POLL_EVERY).await;
        if JOB.lock().unwrap().run != run {
            return None;
        }
        let Some(v) = post(&client, "avatarLinkPoll", serde_json::json!({ "l": link_id, "poll_secret": poll_secret })).await else {
            continue;
        };
        match v["state"].as_str().unwrap_or("") {
            "pending" | "" => continue,
            "approved" => {
                let secret = v["mint_secret"].as_str().unwrap_or("").to_lowercase();
                if !is_hex(&secret, 32, 128) {
                    set_state(run, "failed");
                    return None;
                }
                let name: String = v["display_name"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(64).collect();
                return Some((secret, name));
            }
            "denied" => {
                set_state(run, "denied");
                return None;
            }
            _ => {
                set_state(run, "expired");
                return None;
            }
        }
    }
    set_state(run, "expired");
    None
}

fn save_approved(run: u64, secret: String, name: String) {
    if JOB.lock().unwrap().run != run {
        return;
    }
    crate::ui_interface::set_option("avatar-mint-secret".to_owned(), secret);
    crate::ui_interface::set_local_option("avatar-identity-name".to_owned(), name.clone());
    let mut job = JOB.lock().unwrap();
    if job.run == run {
        job.name = name;
        job.state = "done";
    }
}

pub fn start() {
    let run = {
        let mut job = JOB.lock().unwrap();
        job.run += 1;
        job.state = "starting";
        job.code.clear();
        job.url.clear();
        job.name.clear();
        job.run
    };
    std::thread::spawn(move || {
        match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => {
                let approved = rt.block_on(run_link(run));
                drop(rt);
                if let Some((secret, name)) = approved {
                    save_approved(run, secret, name);
                }
            }
            Err(e) => {
                log::warn!("avatar link: runtime failed: {}", e);
                set_state(run, "failed");
            }
        }
    });
}

pub fn cancel() {
    let mut job = JOB.lock().unwrap();
    job.run += 1;
    job.state = "";
}

pub fn status() -> String {
    let job = JOB.lock().unwrap();
    serde_json::json!({
        "state": if job.state.is_empty() { "idle" } else { job.state },
        "code": job.code,
        "url": job.url,
        "name": job.name,
    })
    .to_string()
}

pub fn turn_off() {
    cancel();
    crate::ui_interface::set_option("avatar-mint-secret".to_owned(), String::new());
    crate::ui_interface::set_local_option("avatar-identity-name".to_owned(), String::new());
}
