use crate::{
    ipc::{self, Data},
    shared_mac::LinkKind,
};
use hbb_common::{
    bytes::Bytes,
    log,
    message_proto::*,
    protobuf::Message as _,
    tokio::{
        self,
        sync::mpsc,
        time::{sleep, timeout, Duration, Instant},
    },
};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

const CLAIM_WAIT: Duration = Duration::from_secs(3);
const CLAIM_PAUSE: Duration = Duration::from_millis(300);
const READY_MS: u64 = 5_000;
const TO_USER_QUEUE: usize = 64;
const FROM_USER_QUEUE: usize = 64;
const HOST_RETRY: Duration = Duration::from_secs(2);

pub const NOBODY_SIGNED_IN: &str = "No user is signed in to this Mac";
pub const NO_USER_LINK: &str = "Connection failed";

pub async fn claim(
    conn_id: i32,
    kind: LinkKind,
    asked: Data,
    is_ready: fn(&Data) -> bool,
) -> Result<(u32, ipc::Connection), &'static str> {
    let (uid, mut conn) = claim_link(conn_id, kind).await?;
    if conn.send(&asked).await.is_err() {
        return Err(NO_USER_LINK);
    }
    match conn.next_timeout(READY_MS).await {
        Ok(Some(answer)) if is_ready(&answer) => Ok((uid, conn)),
        _ => {
            log::warn!("#{} the {:?} link of user {} did not answer", conn_id, kind, uid);
            Err(NO_USER_LINK)
        }
    }
}

pub async fn claim_link(conn_id: i32, kind: LinkKind) -> Result<(u32, ipc::Connection), &'static str> {
    let deadline = Instant::now() + CLAIM_WAIT;
    loop {
        if !kind.opens_at_the_login_window() && crate::shared_mac::person_at_console().is_none() {
            return Err(NOBODY_SIGNED_IN);
        }
        let parked = crate::shared_mac::link_parked();
        if let Some(claimed) = crate::shared_mac::claim_console(kind).await {
            return Ok(claimed);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log::info!("#{} no {:?} link of the signed-in user is free", conn_id, kind);
            return Err(NO_USER_LINK);
        }
        timeout(left.min(CLAIM_PAUSE), parked).await.ok();
    }
}

pub struct UserLink {
    pub uid: u32,
    to_user: mpsc::Sender<Bytes>,
    from_user: mpsc::Receiver<Message>,
    ended: Arc<AtomicBool>,
    viewer_may_send: fn(&Message) -> bool,
}

impl UserLink {
    pub fn start(
        conn_id: i32,
        uid: u32,
        mut conn: ipc::Connection,
        user_may_send: fn(&Message) -> bool,
        viewer_may_send: fn(&Message) -> bool,
    ) -> Self {
        conn.limit_frame_size(hbb_common::bytes_codec::MAX_PACKET_LENGTH);
        let (mut reader, mut writer) = conn.split();
        let (to_user, mut to_user_rx) = mpsc::channel::<Bytes>(TO_USER_QUEUE);
        let (from_user_tx, from_user) = mpsc::channel::<Message>(FROM_USER_QUEUE);
        let ended = Arc::new(AtomicBool::new(false));
        let writer_ended = ended.clone();
        tokio::spawn(async move {
            while let Some(raw) = to_user_rx.recv().await {
                if writer.send_raw(raw).await.is_err() {
                    break;
                }
            }
            writer_ended.store(true, Ordering::SeqCst);
        });
        let reader_ended = ended.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = from_user_tx.closed() => break,
                    res = reader.next_raw() => {
                        let Ok(raw) = res else { break };
                        let Some(msg) = Message::parse_from_bytes(&raw).ok().filter(user_may_send) else {
                            log::warn!("#{} dropped a message from the link of user {}", conn_id, uid);
                            continue;
                        };
                        if from_user_tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                }
            }
            reader_ended.store(true, Ordering::SeqCst);
        });
        Self {
            uid,
            to_user,
            from_user,
            ended,
            viewer_may_send,
        }
    }

    pub async fn forward(&self, msg: &Message) -> bool {
        if !(self.viewer_may_send)(msg) {
            return true;
        }
        let Ok(bytes) = msg.write_to_bytes() else {
            return true;
        };
        self.to_user.send(bytes.into()).await.is_ok()
    }

    pub fn try_forward(&self, msg: Message) {
        if let Ok(bytes) = msg.write_to_bytes() {
            self.to_user.try_send(bytes.into()).ok();
        }
    }

    pub async fn next(&mut self) -> Option<Message> {
        self.from_user.recv().await
    }

    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    pub fn left_the_console(&self) -> bool {
        crate::shared_mac::console_uid() != Some(self.uid)
    }
}

pub async fn next_from(link: &mut Option<UserLink>) -> Option<Message> {
    match link {
        Some(link) => link.next().await,
        None => std::future::pending().await,
    }
}

pub fn run_user_side<F: Future<Output = ()>>(uid: u32, what: &'static str, workers: usize, offer: F) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build();
    match runtime {
        Ok(runtime) => runtime.block_on(offer),
        Err(e) => log::error!("{} for user {} cannot start: {}", what, uid, e),
    }
}

pub async fn offer<A, S, Fut>(
    uid: u32,
    what: &'static str,
    hello: fn(u32) -> Data,
    asked: fn(Data) -> Option<(i32, A)>,
    ready: Option<fn() -> Data>,
    max_sessions: usize,
    ready_links: usize,
    serve: S,
) where
    A: Send + 'static,
    S: Fn(ipc::CaptureHost, i32, A) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let sessions = Arc::new(tokio::sync::Semaphore::new(max_sessions));
    let serve = &serve;
    let waiting = (0..ready_links.max(1))
        .map(|_| keep_a_link_ready(uid, what, hello, asked, ready, sessions.clone(), serve));
    hbb_common::futures::future::join_all(waiting).await;
}

async fn keep_a_link_ready<A, S, Fut>(
    uid: u32,
    what: &'static str,
    hello: fn(u32) -> Data,
    asked: fn(Data) -> Option<(i32, A)>,
    ready: Option<fn() -> Data>,
    sessions: Arc<tokio::sync::Semaphore>,
    serve: &S,
) where
    A: Send + 'static,
    S: Fn(ipc::CaptureHost, i32, A) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    loop {
        let Ok(slot) = sessions.clone().acquire_owned().await else {
            return;
        };
        let Ok(mut conn) = ipc::connect_capture_host(1000).await else {
            sleep(HOST_RETRY).await;
            continue;
        };
        if conn.send(&hello(uid)).await.is_err() {
            sleep(HOST_RETRY).await;
            continue;
        }
        let Some((conn_id, request)) = conn.next().await.ok().flatten().and_then(asked) else {
            sleep(HOST_RETRY).await;
            continue;
        };
        if let Some(ready) = ready {
            if conn.send(&ready()).await.is_err() {
                continue;
            }
        }
        log::info!("User {} serves {} for conn {}", uid, what, conn_id);
        let served = serve(conn, conn_id, request);
        tokio::spawn(async move {
            served.await;
            log::info!("User {} ended {} for conn {}", uid, what, conn_id);
            drop(slot);
        });
    }
}
