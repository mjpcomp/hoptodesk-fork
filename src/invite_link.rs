use crate::dashboard::{invite_code_digest, link_error_text, LinkState};
use hbb_common::log;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

const ASK_EVERY: Duration = Duration::from_millis(500);
const GIVE_UP_AFTER: Duration = Duration::from_secs(60);
const WINDOW_CATCHES_UP_WITHIN: Duration = Duration::from_secs(5);

static JOB: Mutex<Job> = Mutex::new(Job { run: 0, state: "", problem: String::new() });

struct Job {
    run: u64,
    state: &'static str,
    problem: String,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Linked,
    Refused(String),
    StillTrying,
}

fn outcome(state: &LinkState, code_digest: &str) -> Outcome {
    if state.linked {
        Outcome::Linked
    } else if state.code_digest == code_digest && !state.refusal.is_empty() {
        Outcome::Refused(state.refusal.clone())
    } else {
        Outcome::StillTrying
    }
}

fn wait_until_window_knows_the_link() {
    let begun = Instant::now();
    while begun.elapsed() < WINDOW_CATCHES_UP_WITHIN
        && crate::ui_interface::get_option("dashboard_user_id").is_empty()
    {
        std::thread::sleep(ASK_EVERY);
    }
}

fn link(run: u64, code: &str) -> Outcome {
    if let Err(e) = crate::dashboard::check_invite_code(code) {
        return Outcome::Refused(link_error_text(&e));
    }
    if let Err(e) = crate::ipc::set_data(&crate::ipc::Data::AllowDashboardLinkAttempt) {
        log::warn!("Dashboard: could not ask for a fresh link attempt: {}", e);
    }
    crate::ui_interface::set_option("invite_code".to_owned(), code.to_owned());
    crate::ipc::set_data(&crate::ipc::Data::DashboardRelinked).ok();
    let code_digest = invite_code_digest(code);
    let begun = Instant::now();
    while begun.elapsed() < GIVE_UP_AFTER && JOB.lock().unwrap().run == run {
        std::thread::sleep(ASK_EVERY);
        let Ok(state) = crate::ipc::dashboard_link_state() else {
            continue;
        };
        match outcome(&state, &code_digest) {
            Outcome::StillTrying => {}
            Outcome::Linked => {
                wait_until_window_knows_the_link();
                return Outcome::Linked;
            }
            settled => return settled,
        }
    }
    Outcome::StillTrying
}

pub fn start(code: String) {
    let run = {
        let mut job = JOB.lock().unwrap();
        job.run += 1;
        job.state = "linking";
        job.problem.clear();
        job.run
    };
    std::thread::spawn(move || {
        let (state, problem) = match link(run, &code) {
            Outcome::Linked => ("linked", String::new()),
            Outcome::Refused(problem) => ("failed", problem),
            Outcome::StillTrying => ("waiting", String::new()),
        };
        let mut job = JOB.lock().unwrap();
        if job.run == run {
            job.state = state;
            job.problem = problem;
        }
    });
}

pub fn status() -> String {
    let job = JOB.lock().unwrap();
    serde_json::json!({ "state": job.state, "problem": job.problem }).to_string()
}

pub fn last_refusal() -> String {
    match crate::ipc::dashboard_link_state() {
        Ok(state) if !state.linked => state.refusal,
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(linked: bool, code: &str, refusal: &str) -> LinkState {
        LinkState {
            linked,
            code_digest: invite_code_digest(code),
            refusal: refusal.to_owned(),
        }
    }

    #[test]
    fn a_refusal_counts_only_for_the_code_that_was_entered() {
        let entered = invite_code_digest("Bbbbbbbbbbbbbbbb");
        let older = state(false, "Aaaaaaaaaaaaaaaa", "Refused");
        assert_eq!(outcome(&older, &entered), Outcome::StillTrying);
        let current = state(false, "Bbbbbbbbbbbbbbbb", "Refused");
        assert_eq!(outcome(&current, &entered), Outcome::Refused("Refused".to_owned()));
    }

    #[test]
    fn a_linked_device_wins_over_an_old_refusal() {
        let entered = invite_code_digest("Bbbbbbbbbbbbbbbb");
        assert_eq!(outcome(&state(true, "Aaaaaaaaaaaaaaaa", "Refused"), &entered), Outcome::Linked);
    }

    #[test]
    fn nothing_known_yet_keeps_waiting() {
        let entered = invite_code_digest("Bbbbbbbbbbbbbbbb");
        assert_eq!(outcome(&LinkState::default(), &entered), Outcome::StillTrying);
    }
}
