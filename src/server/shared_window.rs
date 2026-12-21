use crate::ipc::{self, Data, DataSessionAgent};
use hbb_common::{
    log,
    tokio::{
        self,
        sync::mpsc,
        time::{interval, sleep, Duration},
    },
};
use std::sync::{atomic::Ordering, Arc};

const READY_MS: u64 = 10_000;
const WINDOW_RETRY: Duration = Duration::from_secs(2);
const CONSOLE_CHECK: Duration = Duration::from_secs(1);
const HOST_RETRY: Duration = Duration::from_secs(2);
const WINDOW_START_TRIES: usize = 20;
const WINDOW_START_PAUSE: Duration = Duration::from_millis(300);
const MAX_WINDOW_SESSIONS: usize = 8;
const MAX_WINDOW_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_WAITING_CHATS: usize = 50;
const SHORT_LIVED: Duration = Duration::from_secs(3);

pub const SWITCHES: [&str; 5] = ["keyboard", "clipboard", "audio", "file", "recording"];
const LOCKED_IN_WINDOW: [&str; 2] = ["restart", "block_input"];

pub fn takes(data: Data) -> Option<Data> {
    match data {
        Data::Close | Data::CloseWithReason(_) | Data::CmErr(_) => Some(Data::Close),
        Data::ChatMessage { .. } | Data::Authorize => Some(data),
        Data::SwitchPermission { .. } => Some(data),
        _ => None,
    }
}

pub fn shows(data: Data) -> Option<Data> {
    match data {
        Data::Login {
            id,
            is_file_transfer,
            is_view_camera,
            is_terminal,
            peer_id,
            name,
            authorized,
            port_forward,
            keyboard,
            clipboard,
            audio,
            file,
            file_transfer_enabled,
            restart: _,
            recording,
            block_input: _,
            from_switch,
            is_invite,
            password_to_connect_to_inviter: _,
            security_numbers,
            secured,
            avatar_image,
            guest_timeout,
            guest_auto_accept,
            countdown_by_policy,
            rights_locked,
            technician,
        } => Some(Data::Login {
            id,
            is_file_transfer,
            is_view_camera,
            is_terminal,
            peer_id,
            name,
            authorized,
            port_forward,
            keyboard,
            clipboard,
            audio,
            file,
            file_transfer_enabled,
            restart: false,
            recording,
            block_input: false,
            from_switch,
            is_invite,
            password_to_connect_to_inviter: String::new(),
            security_numbers,
            secured,
            avatar_image,
            guest_timeout,
            guest_auto_accept,
            countdown_by_policy,
            rights_locked: with_window_locks(rights_locked),
            technician,
        }),
        Data::ChatMessage { .. }
        | Data::Close
        | Data::Disconnected
        | Data::FileTransferLog(_)
        | Data::TechIdentity { .. }
        | Data::ClickTime(_) => Some(data),
        _ => None,
    }
}

fn with_window_locks(mut locked: Vec<String>) -> Vec<String> {
    for name in LOCKED_IN_WINDOW {
        if !locked.iter().any(|l| l == name) {
            locked.push(name.to_owned());
        }
    }
    locked
}

fn answers(data: &Data) -> Option<Data> {
    match data {
        Data::ClickTime(_) => Some(Data::ClickTime(crate::server::CLICK_TIME.load(Ordering::SeqCst))),
        _ => None,
    }
}

async fn open(conn_id: i32, hide: bool) -> Option<(u32, ipc::Connection)> {
    let (uid, mut link) = crate::shared_mac::claim_console_window().await?;
    let asked = Data::SessionAgent(DataSessionAgent::WindowFor { conn_id, hide });
    if link.send(&asked).await.is_err() {
        return None;
    }
    match link.next_timeout(READY_MS).await {
        Ok(Some(Data::SessionAgent(DataSessionAgent::WindowReady))) => {
            link.limit_frame_size(MAX_WINDOW_FRAME_BYTES);
            Some((uid, link))
        }
        _ => {
            log::warn!("#{} the connection window of user {} did not open", conn_id, uid);
            None
        }
    }
}

pub async fn serve_session(
    mut rx_to_cm: mpsc::UnboundedReceiver<Data>,
    tx_from_cm: mpsc::UnboundedSender<Data>,
    conn_id: i32,
    hide: bool,
) {
    let mut kept = Kept::default();
    loop {
        let (uid, mut link) = loop {
            if tx_from_cm.is_closed() {
                return;
            }
            if let Some(opened) = open(conn_id, hide).await {
                break opened;
            }
            tokio::select! {
                data = rx_to_cm.recv() => match data {
                    Some(data) => kept.keep(data),
                    None => return,
                },
                _ = sleep(WINDOW_RETRY) => {}
            }
        };
        log::info!("#{} shows its connection window to user {}", conn_id, uid);
        let opened_at = std::time::Instant::now();
        let mut told = true;
        for shown in kept.to_tell() {
            if link.send(&shown).await.is_err() {
                told = false;
                break;
            }
        }
        if !told {
            sleep(WINDOW_RETRY).await;
            continue;
        }
        let mut console = interval(CONSOLE_CHECK);
        loop {
            tokio::select! {
                data = rx_to_cm.recv() => {
                    let Some(data) = data else {
                        return;
                    };
                    let Some(shown) = shows(data) else {
                        continue;
                    };
                    kept.remember_login(shown.clone());
                    if link.send(&shown).await.is_err() {
                        break;
                    }
                }
                asked = link.next() => {
                    let Ok(Some(data)) = asked else {
                        break;
                    };
                    if let Some(answer) = answers(&data).filter(|_| crate::shared_mac::console_uid() == Some(uid)) {
                        if link.send(&answer).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    match from_window(data, uid, crate::shared_mac::console_uid()) {
                        Some(taken) => {
                            let closing = matches!(taken, Data::Close);
                            if tx_from_cm.send(taken).is_err() || closing {
                                log::info!("#{} closed its connection window for user {}", conn_id, uid);
                                return;
                            }
                        }
                        None => log::debug!("#{} dropped a message from the connection window of user {}", conn_id, uid),
                    }
                }
                _ = console.tick() => {
                    if crate::shared_mac::console_uid() != Some(uid) {
                        break;
                    }
                }
            }
        }
        log::info!("#{} closed its connection window for user {}", conn_id, uid);
        if opened_at.elapsed() < SHORT_LIVED {
            sleep(WINDOW_RETRY).await;
        }
    }
}

#[derive(Default)]
struct Kept {
    login: Option<Data>,
    chats: std::collections::VecDeque<Data>,
}

impl Kept {
    fn keep(&mut self, data: Data) {
        match shows(data) {
            Some(shown @ Data::Login { .. }) => self.login = Some(shown),
            Some(chat @ Data::ChatMessage { .. }) => {
                if self.chats.len() == MAX_WAITING_CHATS {
                    self.chats.pop_front();
                }
                self.chats.push_back(chat);
            }
            _ => {}
        }
    }

    fn remember_login(&mut self, data: Data) {
        if let Some(shown @ Data::Login { .. }) = shows(data) {
            self.login = Some(shown);
        }
    }

    fn to_tell(&mut self) -> Vec<Data> {
        self.login.clone().into_iter().chain(self.chats.drain(..)).collect()
    }
}

fn from_window(data: Data, uid: u32, console: Option<u32>) -> Option<Data> {
    match takes(data)? {
        Data::Authorize if console == Some(uid) => Some(Data::SessionAgent(DataSessionAgent::WindowAccepted { uid })),
        Data::Authorize => None,
        taken => Some(taken),
    }
}

pub fn start_user_side(uid: u32) {
    std::thread::spawn(move || match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(offer_windows(uid)),
        Err(e) => log::error!("The connection window for user {} cannot start: {}", uid, e),
    });
}

async fn offer_windows(uid: u32) {
    let sessions = Arc::new(tokio::sync::Semaphore::new(MAX_WINDOW_SESSIONS));
    loop {
        let Ok(slot) = sessions.clone().acquire_owned().await else {
            return;
        };
        let Ok(mut root) = ipc::connect_capture_host(1000).await else {
            sleep(HOST_RETRY).await;
            continue;
        };
        if root
            .send(&Data::SessionAgent(DataSessionAgent::WindowHello { sid: uid }))
            .await
            .is_err()
        {
            sleep(HOST_RETRY).await;
            continue;
        }
        match root.next().await {
            Ok(Some(Data::SessionAgent(DataSessionAgent::WindowFor { conn_id, hide }))) => {
                let Some(window) = local_window(hide).await else {
                    log::warn!("User {} could not open the connection window for conn {}", uid, conn_id);
                    continue;
                };
                if root
                    .send(&Data::SessionAgent(DataSessionAgent::WindowReady))
                    .await
                    .is_err()
                {
                    continue;
                }
                tokio::spawn(async move {
                    pass_between(root, window).await;
                    drop(slot);
                });
            }
            _ => sleep(HOST_RETRY).await,
        }
    }
}

async fn local_window(hide: bool) -> Option<ipc::ClientLink> {
    let postfix = crate::shared_mac::window_postfix();
    if let Ok(window) = ipc::connect(1000, &postfix).await {
        return Some(window);
    }
    let mut args = vec!["--cm"];
    if hide {
        args.push("--hide");
    }
    match crate::run_me(args) {
        Ok(child) => super::CHILD_PROCESS.lock().unwrap().push(child),
        Err(e) => {
            log::error!("The connection window did not start: {}", e);
            return None;
        }
    }
    for _ in 0..WINDOW_START_TRIES {
        sleep(WINDOW_START_PAUSE).await;
        if let Ok(window) = ipc::connect(1000, &postfix).await {
            return Some(window);
        }
    }
    None
}

async fn pass_between(mut root: ipc::CaptureHost, mut window: ipc::ClientLink) {
    loop {
        tokio::select! {
            from_root = root.next_raw() => {
                let Ok(bytes) = from_root else {
                    return;
                };
                if window.send_raw(bytes.freeze()).await.is_err() {
                    return;
                }
            }
            from_window = window.next_raw() => {
                let Ok(bytes) = from_window else {
                    return;
                };
                if root.send_raw(bytes.freeze()).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login() -> Data {
        Data::Login {
            id: 1,
            is_file_transfer: false,
            is_view_camera: false,
            is_terminal: false,
            peer_id: "100000001".to_owned(),
            name: "user@example".to_owned(),
            authorized: true,
            port_forward: String::new(),
            keyboard: true,
            clipboard: true,
            audio: true,
            file: true,
            file_transfer_enabled: true,
            restart: false,
            recording: false,
            block_input: false,
            from_switch: false,
            is_invite: true,
            password_to_connect_to_inviter: "invite-secret".to_owned(),
            security_numbers: String::new(),
            secured: true,
            avatar_image: String::new(),
            guest_timeout: 0,
            guest_auto_accept: false,
            countdown_by_policy: false,
            rights_locked: Vec::new(),
            technician: String::new(),
        }
    }

    #[test]
    fn the_window_learns_no_invite_password() {
        let Some(Data::Login { password_to_connect_to_inviter, peer_id, .. }) = shows(login()) else {
            panic!("the window was not told about the session");
        };
        assert!(password_to_connect_to_inviter.is_empty());
        assert_eq!(peer_id, "100000001");
    }

    #[test]
    fn the_window_is_shown_only_the_session_itself() {
        for data in [
            Data::ChatMessage { text: "hi".to_owned() },
            Data::Close,
            Data::Disconnected,
            Data::ClickTime(0),
        ] {
            assert!(shows(data).is_some());
        }
        for data in [
            Data::StartVoiceCall,
            Data::VoiceCallIncoming,
            Data::LinkDashboardTimeout,
            Data::ClipboardFileEnabled(true),
            Data::Authorize,
        ] {
            assert!(shows(data).is_none());
        }
    }

    #[test]
    fn the_window_shows_restart_and_block_input_locked() {
        let Some(Data::Login { rights_locked, restart, block_input, .. }) = shows(login()) else {
            panic!("the window was not told about the session");
        };
        assert!(!restart && !block_input);
        assert_eq!(rights_locked, vec!["restart".to_owned(), "block_input".to_owned()]);
        assert_eq!(with_window_locks(vec!["restart".to_owned(), "file".to_owned()]).len(), 3);
    }

    #[test]
    fn the_window_learns_when_the_viewer_last_clicked() {
        crate::server::CLICK_TIME.store(1_234, Ordering::SeqCst);
        assert!(matches!(answers(&Data::ClickTime(0)), Some(Data::ClickTime(1_234))));
        assert!(answers(&Data::ChatMessage { text: "hi".to_owned() }).is_none());
        assert!(from_window(Data::ClickTime(0), 501, Some(501)).is_none());
    }

    #[test]
    fn the_window_may_only_close_accept_chat_and_ask_root_to_switch() {
        for data in [Data::CloseWithReason("x".to_owned()), Data::CmErr("x".to_owned())] {
            assert!(matches!(takes(data), Some(Data::Close)));
        }
        assert!(takes(Data::ChatMessage { text: "hi".to_owned() }).is_some());
        assert!(matches!(takes(Data::Authorize), Some(Data::Authorize)));
        for name in ["keyboard", "file", "restart", "block_input", "camera"] {
            let switch = Data::SwitchPermission { name: name.to_owned(), enabled: true };
            assert!(takes(switch).is_some());
        }
        for data in [
            Data::RawMessage(Default::default()),
            Data::SessionIssue("x".to_owned()),
            Data::SwitchSidesBack,
            Data::VoiceCallResponse(true),
            Data::LinkDashboardResponse(true),
            Data::InviteResponse { id: 1, accepted: true },
            Data::FileOffer { path: String::new(), name: String::new(), size: 0 },
        ] {
            assert!(takes(data).is_none());
        }
    }

    #[test]
    fn an_accept_names_the_user_whose_window_sent_it() {
        let accepted = from_window(Data::Authorize, 501, Some(501));
        assert!(matches!(
            accepted,
            Some(Data::SessionAgent(DataSessionAgent::WindowAccepted { uid: 501 }))
        ));
        assert!(from_window(Data::Authorize, 501, Some(502)).is_none());
        assert!(from_window(Data::Authorize, 501, None).is_none());
        let sent = Data::SessionAgent(DataSessionAgent::WindowAccepted { uid: 502 });
        assert!(from_window(sent, 501, Some(501)).is_none());
        assert!(matches!(from_window(Data::Close, 501, Some(502)), Some(Data::Close)));
    }

    #[test]
    fn a_new_window_is_told_the_session_without_secrets_then_the_waiting_chat() {
        let mut kept = Kept::default();
        kept.keep(Data::ChatMessage { text: "hi".to_owned() });
        kept.keep(Data::StartVoiceCall);
        kept.keep(login());
        let told = kept.to_tell();
        assert_eq!(told.len(), 2);
        let Data::Login { password_to_connect_to_inviter, restart, block_input, .. } = &told[0] else {
            panic!("the session was not kept for the next window");
        };
        assert!(password_to_connect_to_inviter.is_empty());
        assert!(!restart && !block_input);
        assert!(matches!(told[1], Data::ChatMessage { .. }));
        assert_eq!(kept.to_tell().len(), 1);
        for _ in 0..MAX_WAITING_CHATS + 5 {
            kept.keep(Data::ChatMessage { text: "hi".to_owned() });
        }
        assert_eq!(kept.chats.len(), MAX_WAITING_CHATS);
    }
}
