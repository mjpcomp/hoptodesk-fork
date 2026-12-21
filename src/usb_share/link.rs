use hbb_common::log;
use super::usbip::{Backend, ClassRights, DeviceRecord, Inbox, Needs, Outbox, Refusal, Server};
#[cfg(windows)]
use super::usbip::{self, Guard};
#[cfg(windows)]
use hbb_common::tokio::io::{AsyncReadExt, AsyncWriteExt};
use hbb_common::tokio::{self, sync::mpsc, task::JoinHandle};
use std::sync::Arc;
use std::time::Duration;

pub const MAX_DEVICES: usize = 4;
const QUEUE_LIMIT: usize = 1024 * 1024;
const ACCEPT_WAIT: Duration = Duration::from_secs(10);
const ATTACH_WAIT: Duration = Duration::from_secs(30);

pub const NEEDS_KEYBOARD: &str = "This USB device acts as a keyboard, mouse or other input device, which this session does not allow.";
pub const NEEDS_FILES: &str = "This USB device is a storage device, which needs File Transfer in this session.";
pub const NEEDS_TUNNEL: &str = "This USB device is a network adapter, which needs TCP Tunneling in this session.";
pub const LINK_ENDED: &str = "The USB device was disconnected.";

#[derive(Debug)]
pub enum ToPeer {
    Opened(u32),
    Data(u32, Vec<u8>),
    Window(u32, u32),
    Closed(u32, String),
}

#[derive(Debug)]
pub enum FromPeer {
    Data(Vec<u8>),
    Window(u32),
    Rights(Option<ClassRights>),
    Close,
}

pub type Emit = Arc<dyn Fn(ToPeer) + Send + Sync>;

pub fn refusal_text(refusal: &Refusal) -> &'static str {
    match refusal {
        Refusal::Needs(Needs::Input) => NEEDS_KEYBOARD,
        Refusal::Needs(Needs::Storage) => NEEDS_FILES,
        Refusal::Needs(Needs::Network) => NEEDS_TUNNEL,
        Refusal::Protocol(_) => LINK_ENDED,
    }
}

pub struct Link {
    pub to_task: mpsc::UnboundedSender<FromPeer>,
    task: JoinHandle<()>,
}

impl Link {
    pub fn send(&self, message: FromPeer) -> bool {
        self.to_task.send(message).is_ok()
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

fn flush(id: u32, outbox: &mut Outbox, emit: &Emit) {
    for chunk in outbox.ready() {
        emit(ToPeer::Data(id, chunk));
    }
}

fn received(id: u32, inbox: &mut Inbox, bytes: usize, emit: &Emit) {
    if let Some(grant) = inbox.consume(bytes) {
        emit(ToPeer::Window(id, grant));
    }
}

pub async fn run_share(
    id: u32,
    backend: Arc<dyn Backend>,
    record: DeviceRecord,
    emit: &Emit,
    mut from_peer: mpsc::UnboundedReceiver<FromPeer>,
) -> String {
    let (frames_tx, mut frames) = mpsc::unbounded_channel::<Vec<u8>>();
    let mut server = Server::new(
        backend,
        record,
        Box::new(move |frame| {
            let _ = frames_tx.send(frame);
        }),
    );
    let mut outbox = Outbox::new();
    let mut inbox = Inbox::default();
    let reason = loop {
        tokio::select! {
            Some(frame) = frames.recv() => {
                outbox.push(frame);
                flush(id, &mut outbox, emit);
            }
            message = from_peer.recv() => match message {
                Some(FromPeer::Data(bytes)) => {
                    if !inbox.receive(bytes.len()) {
                        break LINK_ENDED.to_owned();
                    }
                    if let Err(e) = server.feed(&bytes) {
                        log::warn!("USB sharing: stream {} protocol error: {}", id, e);
                        break LINK_ENDED.to_owned();
                    }
                    received(id, &mut inbox, bytes.len(), emit);
                }
                Some(FromPeer::Window(bytes)) => {
                    if !outbox.grant(bytes) {
                        break LINK_ENDED.to_owned();
                    }
                    flush(id, &mut outbox, emit);
                }
                Some(FromPeer::Rights(_)) => {}
                Some(FromPeer::Close) | None => break String::new(),
            }
        }
    };
    server.shutdown();
    reason
}

#[cfg(windows)]
pub fn start_host(id: u32, rights: ClassRights, emit: Emit) -> Link {
    let (to_task, from_peer) = mpsc::unbounded_channel::<FromPeer>();
    let task = tokio::spawn(async move {
        let reason = match run_host(id, rights, &emit, from_peer).await {
            Ok(()) => String::new(),
            Err(reason) => reason,
        };
        emit(ToPeer::Closed(id, reason));
    });
    Link { to_task, task }
}

#[cfg(windows)]
fn random_busid() -> [u8; usbip::BUSID_LEN] {
    let mut busid = [0u8; usbip::BUSID_LEN];
    let random: [u8; 12] = hbb_common::rand::random();
    let text = format!(
        "hop-{}",
        random.iter().map(|b| format!("{:02x}", b)).collect::<String>()
    );
    busid[..text.len()].copy_from_slice(text.as_bytes());
    busid
}

#[cfg(windows)]
async fn accept_driver(
    listener: &tokio::net::TcpListener,
    listen_port: u16,
) -> Result<tokio::net::TcpStream, String> {
    use super::win_host::{owning_pid, ATTACH_FAILED, SYSTEM_PROCESS};
    let deadline = tokio::time::Instant::now() + ACCEPT_WAIT;
    loop {
        let accepted = tokio::time::timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| ATTACH_FAILED.to_owned())?;
        let Ok((socket, peer)) = accepted else {
            continue;
        };
        let pid = tokio::task::spawn_blocking(move || owning_pid(peer.port(), listen_port))
            .await
            .ok()
            .flatten();
        if pid == Some(SYSTEM_PROCESS) {
            return Ok(socket);
        }
        log::warn!("USB sharing: refused a local connection from process {:?}", pid);
    }
}

#[cfg(windows)]
async fn run_host(
    id: u32,
    rights: ClassRights,
    emit: &Emit,
    mut from_peer: mpsc::UnboundedReceiver<FromPeer>,
) -> Result<(), String> {
    use super::win_host::{self, ATTACH_FAILED};
    let controller = tokio::task::spawn_blocking(win_host::use_controller)
        .await
        .map_err(|_| win_host::DRIVER_FAILED.to_owned())??;
    let controller = Arc::new(controller);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| ATTACH_FAILED.to_owned())?;
    let listen_port = listener.local_addr().map_err(|_| ATTACH_FAILED.to_owned())?.port();
    let busid = random_busid();
    let attach_controller = controller.clone();
    let mut attach = tokio::task::spawn_blocking(move || win_host::attach(&attach_controller, listen_port, &busid));
    let mut socket = tokio::select! {
        accepted = accept_driver(&listener, listen_port) => accepted?,
        result = &mut attach => {
            let _ = result;
            return Err(ATTACH_FAILED.to_owned());
        }
    };
    drop(listener);
    let _ = socket.set_nodelay(true);
    let mut guard = Guard::new(busid, rights);
    let mut outbox = Outbox::new();
    let mut inbox = Inbox::default();
    let mut port: Option<i32> = None;
    let mut attaching = true;
    let attach_deadline = tokio::time::sleep(ATTACH_WAIT);
    tokio::pin!(attach_deadline);
    let mut buf = vec![0u8; 64 * 1024];
    let result = loop {
        tokio::select! {
            result = &mut attach, if attaching => {
                attaching = false;
                match result {
                    Ok(Ok(p)) => {
                        port = Some(p);
                        log::info!("USB sharing: stream {} attached on port {}", id, p);
                        emit(ToPeer::Opened(id));
                    }
                    _ => break Err(ATTACH_FAILED.to_owned()),
                }
            }
            _ = &mut attach_deadline, if attaching => break Err(ATTACH_FAILED.to_owned()),
            read = socket.read(&mut buf), if outbox.queued_bytes() < QUEUE_LIMIT => match read {
                Ok(0) | Err(_) => break Err(LINK_ENDED.to_owned()),
                Ok(n) => match guard.driver_bytes(&buf[..n]) {
                    Ok(bytes) => {
                        if !bytes.is_empty() {
                            outbox.push(bytes);
                            flush(id, &mut outbox, emit);
                        }
                    }
                    Err(refusal) => break Err(refusal_text(&refusal).to_owned()),
                },
            },
            message = from_peer.recv() => match message {
                Some(FromPeer::Data(bytes)) => {
                    if !inbox.receive(bytes.len()) {
                        break Err(LINK_ENDED.to_owned());
                    }
                    match guard.viewer_bytes(&bytes) {
                        Ok(checked) => {
                            if !checked.is_empty() && socket.write_all(&checked).await.is_err() {
                                break Err(LINK_ENDED.to_owned());
                            }
                            received(id, &mut inbox, bytes.len(), emit);
                        }
                        Err(refusal) => {
                            log::warn!("USB sharing: stream {} refused: {:?}", id, refusal);
                            break Err(refusal_text(&refusal).to_owned());
                        }
                    }
                }
                Some(FromPeer::Window(bytes)) => {
                    if !outbox.grant(bytes) {
                        break Err(LINK_ENDED.to_owned());
                    }
                    flush(id, &mut outbox, emit);
                }
                Some(FromPeer::Rights(None)) => break Err(super::NOT_ALLOWED.to_owned()),
                Some(FromPeer::Rights(Some(rights))) => {
                    if let Err(refusal) = guard.set_rights(rights) {
                        break Err(refusal_text(&refusal).to_owned());
                    }
                }
                Some(FromPeer::Close) | None => break Ok(()),
            },
        }
    };
    drop(socket);
    if let Some(p) = port {
        let c = controller.clone();
        let _ = tokio::task::spawn_blocking(move || win_host::detach(&c, p)).await;
    } else if attaching {
        let _ = tokio::time::timeout(Duration::from_secs(5), attach).await;
    }
    result
}
