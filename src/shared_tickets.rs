use crate::{
    dashboard,
    ipc::{self, Data, DataSessionAgent},
};
use hbb_common::{
    base64::{engine::general_purpose::STANDARD, Engine},
    bail, log,
    tokio::{self, sync::oneshot, time::timeout},
    ResultType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

pub const MAX_ATTACHMENT_BYTES: usize = 30 * 1024 * 1024;
pub const MAX_LOGS_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_FRAME_BYTES: usize = 41 * 1024 * 1024;
const MAX_FILE_NAME_CHARS: usize = 200;
const HOST_WAIT_MS: u64 = 1000;
const CALL_WAIT_MS: u64 = 5_000;
const OWN_TICKETS_FRESH: Duration = Duration::from_secs(60);

static OWN_TICKETS: Mutex<Option<HashMap<String, (Instant, Vec<i64>)>>> = Mutex::new(None);
const ANSWER_SECS: u64 = 330;

const NO_ANSWER: &str = "HopToDesk did not answer, try again in a few seconds";
const NOT_YOURS: &str = "This ticket belongs to another user of this Mac";
const TOO_BIG: &str = "The file is too big to send";

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub enum Ask {
    Submit { email: String, subject: String, description: String, priority: String },
    Destination,
    List,
    Conversation { ticket_id: i64 },
    Attachments { ticket_id: i64 },
    Reply { ticket_id: i64, message: String },
    Upload { ticket_id: i64, file_name: String, content: String },
    Logs { zip: String },
}

pub fn window_asks_root() -> bool {
    crate::shared_mac::mode_on() && !crate::shared_mac::is_host() && unsafe { hbb_common::libc::geteuid() } != 0
}

#[tokio::main(flavor = "current_thread")]
pub async fn ask_root(ask: Ask) -> ResultType<Value> {
    let uid = unsafe { hbb_common::libc::geteuid() };
    let mut host = ipc::connect_capture_host(HOST_WAIT_MS).await?;
    host.send(&Data::SessionAgent(DataSessionAgent::TicketHello { sid: uid })).await?;
    host.send(&Data::SessionAgent(DataSessionAgent::TicketCall { call: serde_json::to_string(&ask)? })).await?;
    match timeout(Duration::from_secs(ANSWER_SECS), host.next()).await {
        Ok(Ok(Some(Data::SessionAgent(DataSessionAgent::TicketAnswer { answer: Some(answer), .. })))) => {
            Ok(serde_json::from_str(&answer)?)
        }
        Ok(Ok(Some(Data::SessionAgent(DataSessionAgent::TicketAnswer { error: Some(error), .. })))) => bail!("{}", error),
        _ => bail!("{}", NO_ANSWER),
    }
}

pub fn upload_from_window(ticket_id: i64, file_path: &str) -> ResultType<()> {
    let path = std::path::Path::new(file_path);
    if std::fs::metadata(path)?.len() > MAX_ATTACHMENT_BYTES as u64 {
        bail!("{}", TOO_BIG);
    }
    let content = STANDARD.encode(std::fs::read(path)?);
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    ask_root(Ask::Upload { ticket_id, file_name, content }).map(|_| ())
}

pub fn logs_from_window(zip: Vec<u8>) -> ResultType<String> {
    if zip.len() > MAX_LOGS_BYTES {
        bail!("{}", TOO_BIG);
    }
    let code = ask_root(Ask::Logs { zip: STANDARD.encode(zip) })?;
    Ok(code.as_str().unwrap_or_default().to_owned())
}

pub async fn serve(mut conn: ipc::Connection, uid: u32) {
    conn.limit_frame_size(MAX_FRAME_BYTES);
    let ask = match conn.next_timeout(CALL_WAIT_MS).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::TicketCall { call }))) => serde_json::from_str::<Ask>(&call).ok(),
        _ => None,
    };
    let (Some(ask), Some(name)) = (ask, crate::shared_mac::user_name_of(uid)) else {
        log::warn!("Dropped a ticket request of user {} that could not be read", uid);
        return;
    };
    let (done, answered) = oneshot::channel();
    std::thread::spawn(move || {
        done.send(answer_as_root(&name, ask)).ok();
    });
    let (answer, error) = match answered.await {
        Ok(Ok(value)) => (Some(value.to_string()), None),
        Ok(Err(e)) => (None, Some(e.to_string())),
        Err(_) => (None, Some(NO_ANSWER.to_owned())),
    };
    if conn.send(&Data::SessionAgent(DataSessionAgent::TicketAnswer { answer, error })).await.is_err() {
        log::warn!("The ticket answer did not reach the window of user {}", uid);
    }
}

fn answer_as_root(name: &str, ask: Ask) -> ResultType<Value> {
    match ask {
        Ask::Submit { email, subject, description, priority } => {
            let (ticket_id, ticket_number) = dashboard::submit_ticket_as(name, &email, &subject, &description, &priority)?;
            Ok(json!({ "ticket_id": ticket_id, "ticket_number": ticket_number }))
        }
        Ask::Destination => {
            let (linked, contact) = dashboard::ticket_destination();
            Ok(json!({ "linked": linked, "contact": contact }))
        }
        Ask::List => Ok(Value::Array(own_tickets(name)?)),
        Ask::Conversation { ticket_id } => {
            check_own(name, ticket_id)?;
            dashboard::get_conversation(ticket_id)
        }
        Ask::Attachments { ticket_id } => {
            check_own(name, ticket_id)?;
            dashboard::get_attachments(ticket_id)
        }
        Ask::Reply { ticket_id, message } => {
            check_own(name, ticket_id)?;
            Ok(json!(dashboard::add_reply(ticket_id, &message)?))
        }
        Ask::Upload { ticket_id, file_name, content } => {
            check_own(name, ticket_id)?;
            let content = decoded(&content, MAX_ATTACHMENT_BYTES)?;
            dashboard::upload_attachment_bytes(ticket_id, &plain_file_name(&file_name), content)?;
            Ok(Value::Null)
        }
        Ask::Logs { zip } => Ok(json!(dashboard::upload_support_logs(decoded(&zip, MAX_LOGS_BYTES)?)?)),
    }
}

fn decoded(text: &str, most: usize) -> ResultType<Vec<u8>> {
    if text.len() > most / 3 * 4 + 4 {
        bail!("{}", TOO_BIG);
    }
    Ok(STANDARD.decode(text)?)
}

fn plain_file_name(asked: &str) -> String {
    let name: String = asked.rsplit(['/', '\\']).next().unwrap_or_default().chars().take(MAX_FILE_NAME_CHARS).collect();
    if name.is_empty() || name == "." || name == ".." {
        "file".to_owned()
    } else {
        name
    }
}

fn belongs_to(ticket: &Value, name: &str) -> bool {
    match ticket["submitted_by_name"].as_str().filter(|sender| !sender.is_empty()) {
        Some(sender) => sender == name,
        None => ticket["customer_name"].as_str() == Some(name),
    }
}

fn own_tickets(name: &str) -> ResultType<Vec<Value>> {
    let all = dashboard::get_my_tickets()?;
    let own: Vec<Value> = all.as_array().into_iter().flatten().filter(|ticket| belongs_to(ticket, name)).cloned().collect();
    let ids = own.iter().filter_map(|ticket| ticket["id"].as_i64()).collect();
    OWN_TICKETS.lock().unwrap().get_or_insert_with(HashMap::new).insert(name.to_owned(), (Instant::now(), ids));
    Ok(own)
}

fn known_as_own(name: &str, ticket_id: i64) -> bool {
    OWN_TICKETS.lock().unwrap().as_ref().and_then(|known| known.get(name)).map_or(false, |(at, ids)| {
        at.elapsed() < OWN_TICKETS_FRESH && ids.contains(&ticket_id)
    })
}

fn check_own(name: &str, ticket_id: i64) -> ResultType<()> {
    if known_as_own(name, ticket_id) {
        return Ok(());
    }
    if own_tickets(name)?.iter().any(|ticket| ticket["id"].as_i64() == Some(ticket_id)) {
        return Ok(());
    }
    bail!("{}", NOT_YOURS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_belongs_to_the_user_who_sent_it() {
        let sent = json!({ "customer_name": "Example Contact", "submitted_by_name": "usera" });
        assert!(belongs_to(&sent, "usera"));
        assert!(!belongs_to(&sent, "userb"));
        assert!(!belongs_to(&sent, "Example Contact"));
        let plain = json!({ "customer_name": "usera", "submitted_by_name": null });
        assert!(belongs_to(&plain, "usera"));
        assert!(!belongs_to(&plain, "userb"));
        let empty = json!({ "customer_name": "usera", "submitted_by_name": "" });
        assert!(belongs_to(&empty, "usera"));
        assert!(!belongs_to(&json!({}), "usera"));
    }

    #[test]
    fn a_known_ticket_is_only_known_to_its_user_for_a_while() {
        let mut known = HashMap::new();
        known.insert("usera".to_owned(), (Instant::now(), vec![7]));
        let old = Instant::now().checked_sub(OWN_TICKETS_FRESH * 2);
        if let Some(old) = old {
            known.insert("userc".to_owned(), (old, vec![9]));
        }
        *OWN_TICKETS.lock().unwrap() = Some(known);
        assert!(known_as_own("usera", 7));
        assert!(!known_as_own("usera", 8));
        assert!(!known_as_own("userb", 7));
        assert!(!known_as_own("userc", 9));
    }

    #[test]
    fn a_file_name_keeps_no_folder() {
        assert_eq!(plain_file_name("/Users/example/report.pdf"), "report.pdf");
        assert_eq!(plain_file_name("..\\..\\x.txt"), "x.txt");
        assert_eq!(plain_file_name(".."), "file");
        assert_eq!(plain_file_name(""), "file");
        assert_eq!(plain_file_name(&"a".repeat(500)).len(), MAX_FILE_NAME_CHARS);
    }

    #[test]
    fn oversized_uploads_are_refused_before_decoding() {
        let big = "A".repeat(MAX_LOGS_BYTES / 3 * 4 + 8);
        assert_eq!(decoded(&big, MAX_LOGS_BYTES).unwrap_err().to_string(), TOO_BIG);
        assert_eq!(decoded(&STANDARD.encode(b"zip"), MAX_LOGS_BYTES).unwrap(), b"zip");
    }

    #[test]
    fn every_ask_fits_in_a_frame() {
        let content = STANDARD.encode(vec![0u8; MAX_ATTACHMENT_BYTES]);
        let call = serde_json::to_string(&Ask::Upload { ticket_id: 1, file_name: "f".repeat(MAX_FILE_NAME_CHARS), content }).unwrap();
        let frame = serde_json::to_vec(&Data::SessionAgent(DataSessionAgent::TicketCall { call })).unwrap();
        assert!(frame.len() < MAX_FRAME_BYTES);
    }
}
