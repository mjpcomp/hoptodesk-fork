use super::user_link::{self, UserLink};
use crate::{
    ipc::{self, Data, DataSessionAgent},
    shared_mac::LinkKind,
    terminal_service::TerminalServiceProxy,
};
use hbb_common::{
    log,
    message_proto::*,
    protobuf::Message as _,
    tokio::time::{interval, Duration},
};

const MAX_TERMINAL_SESSIONS: usize = 4;
const OUTPUT_POLL: Duration = Duration::from_millis(30);

pub type TerminalLink = UserLink;

pub async fn open(conn_id: i32, service_id: String) -> Result<TerminalLink, &'static str> {
    let asked = Data::SessionAgent(DataSessionAgent::Terminal { conn_id, service_id });
    let (uid, conn) = user_link::claim(conn_id, LinkKind::Terminal, asked, |answer| {
        matches!(answer, Data::SessionAgent(DataSessionAgent::TerminalReady))
    })
    .await?;
    log::info!("#{} the terminal runs as user {}", conn_id, uid);
    Ok(UserLink::start(conn_id, uid, conn, user_may_send, viewer_may_send))
}

pub fn user_may_send(msg: &Message) -> bool {
    matches!(msg.union, Some(message::Union::TerminalResponse(_)))
}

pub fn viewer_may_send(msg: &Message) -> bool {
    matches!(msg.union, Some(message::Union::TerminalAction(_)))
}

pub fn start_user_side(uid: u32) {
    std::thread::spawn(move || {
        user_link::run_user_side(
            uid,
            "Terminal",
            1,
            user_link::offer(
                uid,
                "a terminal",
                |sid| Data::SessionAgent(DataSessionAgent::TerminalHello { sid }),
                |asked| match asked {
                    Data::SessionAgent(DataSessionAgent::Terminal { conn_id, service_id }) => Some((conn_id, service_id)),
                    _ => None,
                },
                Some(|| Data::SessionAgent(DataSessionAgent::TerminalReady)),
                MAX_TERMINAL_SESSIONS,
                1,
                |conn, conn_id, service_id: String| serve_terminal(conn, conn_id, service_id),
            ),
        )
    });
}

async fn serve_terminal(mut conn: ipc::CaptureHost, conn_id: i32, service_id: String) {
    if service_id.is_empty() {
        return;
    }
    if let Err(e) = crate::terminal_service::get_or_create_service(service_id.clone(), false) {
        log::error!("The terminal for conn {} did not start: {}", conn_id, e);
        return;
    }
    let mut poll = interval(OUTPUT_POLL);
    loop {
        let replies = hbb_common::tokio::select! {
            res = conn.next_raw() => {
                let Ok(raw) = res else { break };
                let Ok(msg) = Message::parse_from_bytes(&raw) else { continue };
                let Some(message::Union::TerminalAction(action)) = msg.union else { continue };
                act(&service_id, &action)
            }
            _ = poll.tick() => TerminalServiceProxy::new(service_id.clone(), None, None).read_outputs(),
        };
        if !send_all(&mut conn, replies).await {
            break;
        }
    }
    TerminalServiceProxy::new(service_id, None, None).on_disconnect();
}

fn act(service_id: &str, action: &TerminalAction) -> Vec<TerminalResponse> {
    let mut proxy = TerminalServiceProxy::new(service_id.to_owned(), None, None);
    let mut replies = match proxy.handle_action(action) {
        Ok(reply) => reply.into_iter().collect(),
        Err(e) => {
            log::error!("Terminal action error: {}", e);
            Vec::new()
        }
    };
    replies.extend(proxy.read_outputs());
    replies
}

async fn send_all(conn: &mut ipc::CaptureHost, replies: Vec<TerminalResponse>) -> bool {
    for reply in replies {
        let mut msg = Message::new();
        msg.set_terminal_response(reply);
        let Ok(bytes) = msg.write_to_bytes() else {
            continue;
        };
        if conn.send_raw(bytes.into()).await.is_err() {
            return false;
        }
    }
    true
}
