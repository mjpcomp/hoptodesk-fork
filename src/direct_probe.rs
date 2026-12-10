use hbb_common::{
    config::{self, Config, PeerConfig},
    log,
    message_proto::{DirectAnswer, DirectOffer, Message, Misc},
    rand::{self, RngCore},
    sodiumoxide::crypto::auth,
    tokio::{
        self,
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
        net::UdpSocket,
        sync::mpsc,
        time::{interval, sleep_until, timeout, Instant},
    },
};
use crate::direct_rate::{self, Fate, Speed};
use crate::port_map::Lease;
use tokio_kcp::{KcpConfig, KcpNoDelayConfig, KcpStream};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    pin::Pin,
    task::{Context, Poll},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicU32, AtomicUsize, Ordering},
        Mutex,
    },
    time::Duration,
};

pub const OPTION: &str = "allow-direct-connections";

const VERSION: u32 = 2;
const STEP_READY_V4: u32 = 1;
const STEP_READY_V6: u32 = 2;
const STEP_LISTENING: u32 = 3;
pub const STEP_SWITCH: u32 = 4;
const HELLO: &[u8] = b"HTDP hello";
const HELLO_ACK: &[u8] = b"HTDP hello ack";
const CONV_LABEL: &[u8] = b"HTDP conversation";
const KCP_MTU: usize = 1200;
const KCP_WINDOW_MAX: u16 = 1024;
const RTT_UNKNOWN: Duration = Duration::from_millis(100);
const MAX_WRITE: usize = 32 * 1024;
const SEND_BUFFER: usize = 4 * 1024 * 1024;
const VIDEO_BACKLOG_LIMIT: usize = 32 * 1024;
pub const VIEWER_LINK_STALL: Duration = Duration::from_secs(15);
pub const HOST_LINK_STALL: Duration = Duration::from_secs(30);
const LARGE_SEND: usize = 1024 * 1024;
const SOCKET_BUFFER: usize = 4 * 1024 * 1024;
const FOUND_GRACE: Duration = Duration::from_millis(300);
const READY_WAIT: Duration = Duration::from_secs(8);
const STEP_WAIT: Duration = Duration::from_secs(5);
const REPORT_WAIT: Duration = Duration::from_secs(3);
const REPORT_POLL: Duration = Duration::from_millis(50);
const HELLO_WAIT: Duration = Duration::from_secs(3);
const QUIET_BEFORE_LINK: Duration = Duration::from_millis(150);
const GATE_ERROR_PAUSE: Duration = Duration::from_millis(10);
const SWITCH_WAIT: Duration = Duration::from_secs(10);
const DIRECT_PERCENT_OF_RELAY: u128 = 85;
const RETRY_AFTER: Duration = Duration::from_secs(600);
pub const SILENCE_LIMIT: Duration = Duration::from_secs(10);
pub const STALLED_LOOP: Duration = Duration::from_secs(3);
const MAGIC: &[u8; 4] = b"HTDP";
const PING: u8 = 1;
const PONG: u8 = 2;
const NONCE_LEN: usize = 8;
const SIGNED_LEN: usize = MAGIC.len() + 1 + NONCE_LEN;
const PACKET_LEN: usize = SIGNED_LEN + auth::TAGBYTES;
const MAX_CANDIDATES: usize = 8;
const MAX_TARGETS: usize = 12;
const MAX_STUN_SERVERS: usize = 8;
const MAX_HOST_CHECKS: usize = 4;
const STUN_MAGIC: u32 = 0x2112_A442;
const STUN_SENDS_MS: [u64; 3] = [0, 300, 800];
const SETTINGS_WAIT: Duration = Duration::from_secs(5);
const RELAY_LIST_WAIT: Duration = Duration::from_secs(4);
const RESOLVE_WAIT: Duration = Duration::from_secs(1);
const GATHER_WINDOW: Duration = Duration::from_millis(1500);
const ANSWER_WAIT: Duration = Duration::from_secs(10);
const CHECK_WINDOW: Duration = Duration::from_secs(5);
const PING_EVERY: Duration = Duration::from_millis(250);

static HOST_CHECKS: AtomicUsize = AtomicUsize::new(0);

lazy_static::lazy_static! {
    static ref MOVED_AND_ENDED: Mutex<HashMap<String, std::time::Instant>> = Default::default();
}

type Nonce = [u8; NONCE_LEN];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Nat {
    Unknown,
    Easy,
    Hard,
}

struct Gathered {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
    candidates: Vec<SocketAddr>,
    seen: Seen,
    lease: Option<Lease>,
}

#[derive(Clone, Copy)]
struct Seen {
    nat: Nat,
    port_gap: Option<u16>,
    router: &'static str,
}

#[derive(Debug)]
struct Path {
    addr: SocketAddr,
    rtt: Duration,
}

struct Checked {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
    found: Option<Path>,
    pinged_from_v4: Option<SocketAddr>,
    pinged_from_v6: Option<SocketAddr>,
    ready: Option<u32>,
}

pub struct Moved {
    stream: KcpStream,
    gate: Gate,
    lease: Option<Lease>,
}

struct Gate(tokio::task::JoinHandle<()>);

impl Drop for Gate {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn with_room(socket: UdpSocket) -> Option<UdpSocket> {
    let socket = hbb_common::socket2::Socket::from(socket.into_std().ok()?);
    socket.set_recv_buffer_size(SOCKET_BUFFER).ok();
    socket.set_send_buffer_size(SOCKET_BUFFER).ok();
    UdpSocket::from_std(socket.into_udp_socket()).ok()
}

async fn gate(outside: UdpSocket, peer: SocketAddr, rtt: Duration, conv: u32) -> Option<(UdpSocket, SocketAddr, Gate)> {
    let outside = with_room(outside)?;
    let inside = with_room(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.ok()?)?;
    let link = with_room(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.ok()?)?;
    let (inside_addr, link_addr) = (inside.local_addr().ok()?, link.local_addr().ok()?);
    let task = tokio::spawn(async move {
        let mut speed = Speed::new(rtt, KCP_WINDOW_MAX, std::time::Instant::now());
        let mut resends: VecDeque<Vec<u8>> = VecDeque::new();
        let mut fresh: VecDeque<Vec<u8>> = VecDeque::new();
        let mut queued = 0usize;
        let mut queued_numbers: HashSet<u32> = HashSet::new();
        let mut latest: Option<(u16, u32)> = None;
        let mut from_peer = [0u8; 2048];
        let mut from_link = [0u8; 2048];
        loop {
            let pause = speed.wait_for_tokens();
            let holding = !resends.is_empty() || !fresh.is_empty();
            tokio::select! {
                got = outside.recv_from(&mut from_peer) => match got {
                    Ok((n, from)) if same_endpoint(&from, &peer) && from_peer[..n].starts_with(&conv.to_le_bytes()) => {
                        let datagram = &mut from_peer[..n];
                        speed.on_received(datagram, std::time::Instant::now());
                        direct_rate::limit_window(datagram, speed.window());
                        inside.send_to(datagram, link_addr).await.ok();
                    }
                    Ok(_) => {}
                    Err(_) => tokio::time::sleep(GATE_ERROR_PAUSE).await,
                },
                got = inside.recv_from(&mut from_link) => match got {
                    Ok((n, from)) if from == link_addr => {
                        let now = std::time::Instant::now();
                        let datagram = &from_link[..n];
                        latest = direct_rate::latest_state(datagram).or(latest);
                        let (control, data) = direct_rate::split(datagram);
                        if !control.is_empty() {
                            outside.send_to(&control, peer).await.ok();
                        }
                        let (mut again, mut new) = (Vec::new(), Vec::new());
                        for (sn, bytes) in data {
                            if queued_numbers.contains(&sn) {
                                continue;
                            }
                            match speed.fate(sn) {
                                Fate::Done => continue,
                                Fate::InFlight if speed.resend_too_early(sn, now) => continue,
                                Fate::InFlight | Fate::Missed => again.extend_from_slice(bytes),
                                Fate::New => new.extend_from_slice(bytes),
                            }
                            queued_numbers.insert(sn);
                        }
                        for (part, line) in [(again, &mut resends), (new, &mut fresh)] {
                            if !part.is_empty() {
                                queued += part.len();
                                line.push_back(part);
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(_) => tokio::time::sleep(GATE_ERROR_PAUSE).await,
                },
                _ = tokio::time::sleep(pause), if holding => {}
            }
            let now = std::time::Instant::now();
            loop {
                let line = if !resends.is_empty() { &mut resends } else { &mut fresh };
                let Some(front) = line.front() else {
                    break;
                };
                let mut datagram = direct_rate::keep_data(front, |sn| speed.fate(sn) != Fate::Done);
                if !datagram.is_empty() && !speed.may_send(datagram.len(), now) {
                    break;
                }
                let Some(held) = line.pop_front() else {
                    break;
                };
                queued = queued.saturating_sub(held.len());
                for sn in direct_rate::data_numbers(&held) {
                    queued_numbers.remove(&sn);
                }
                if datagram.is_empty() {
                    continue;
                }
                if let Some((wnd, una)) = latest {
                    direct_rate::refresh(&mut datagram, wnd, una);
                }
                speed.on_sent(&datagram, queued, now);
                outside.send_to(&datagram, peer).await.ok();
            }
        }
    });
    Some((link, inside_addr, Gate(task)))
}

pub struct Link {
    steps: mpsc::UnboundedSender<u32>,
    streams: mpsc::Receiver<Moved>,
}

impl Link {
    pub fn on_step(&self, step: u32) {
        self.steps.send(step).ok();
    }
}

pub async fn next_stream(link: &mut Option<Link>) -> Moved {
    match link {
        Some(link) => match link.streams.recv().await {
            Some(stream) => stream,
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

#[derive(Clone)]
pub struct Activity(std::sync::Arc<(Mutex<Instant>, std::sync::atomic::AtomicBool)>);

impl Activity {
    pub fn idle(&self) -> Duration {
        self.0 .0.lock().unwrap().elapsed()
    }

    pub fn link_ended(&self) -> bool {
        self.0 .1.load(Ordering::Relaxed)
    }

    fn seen(&self) {
        *self.0 .0.lock().unwrap() = Instant::now();
    }
}

pub fn idle(activity: &Option<Activity>) -> Duration {
    activity.as_ref().map_or(Duration::MAX, |activity| activity.idle())
}

pub struct Reads {
    half: tokio::io::ReadHalf<KcpStream>,
    activity: Activity,
}

impl Reads {
    pub fn activity(&self) -> Activity {
        self.activity.clone()
    }
}

impl AsyncRead for Reads {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.half).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.activity.seen();
        }
        read
    }
}

#[derive(Clone)]
pub struct Backlog(std::sync::Arc<(AtomicUsize, tokio::sync::Notify)>);

impl Backlog {
    pub fn has_room(&self) -> bool {
        self.0 .0.load(Ordering::Relaxed) < VIDEO_BACKLOG_LIMIT
    }

    pub async fn room(&self) {
        loop {
            let freed = self.0 .1.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if self.has_room() {
                return;
            }
            freed.await;
        }
    }
}

pub struct Writes {
    pipe: tokio::io::DuplexStream,
    backlog: Backlog,
    pump: tokio::task::JoinHandle<()>,
    _gate: Gate,
    _lease: Option<Lease>,
}

impl Writes {
    pub fn backlog(&self) -> Backlog {
        self.backlog.clone()
    }
}

impl Drop for Writes {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

impl AsyncWrite for Writes {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.pipe).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &written {
            self.backlog.0 .0.fetch_add(*n, Ordering::Relaxed);
        }
        written
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}

struct LinkWrites(tokio::io::WriteHalf<KcpStream>);

impl AsyncWrite for LinkWrites {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let part = &buf[..buf.len().min(MAX_WRITE)];
        Pin::new(&mut self.0).poll_write(cx, part)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub fn split(moved: Moved, stall: Duration) -> (Reads, Writes) {
    let (half, link) = tokio::io::split(moved.stream);
    let (pipe, waiting) = tokio::io::duplex(SEND_BUFFER);
    let backlog = Backlog(std::sync::Arc::new((AtomicUsize::new(0), tokio::sync::Notify::new())));
    let activity = Activity(std::sync::Arc::new((Mutex::new(Instant::now()), std::sync::atomic::AtomicBool::new(false))));
    let pump = tokio::spawn(pump(waiting, LinkWrites(link), backlog.clone(), activity.clone(), stall));
    (
        Reads { half, activity },
        Writes { pipe, backlog, pump, _gate: moved.gate, _lease: moved.lease },
    )
}

async fn pump(
    mut waiting: tokio::io::DuplexStream,
    mut link: LinkWrites,
    backlog: Backlog,
    activity: Activity,
    stall: Duration,
) {
    let mut chunk = vec![0u8; MAX_WRITE];
    let mut large: Option<(Instant, usize)> = None;
    while let Ok(n @ 1..) = waiting.read(&mut chunk).await {
        let write = async {
            link.write_all(&chunk[..n]).await?;
            link.flush().await
        };
        tokio::pin!(write);
        let written = loop {
            match timeout(stall, &mut write).await {
                Ok(written) => break written.is_ok(),
                Err(_) if activity.idle() >= stall => {
                    log::info!("[direct] the direct link took and gave no data for {}s, ending it", stall.as_secs());
                    break false;
                }
                Err(_) => {}
            }
        };
        if !written {
            activity.0 .1.store(true, Ordering::Relaxed);
            break;
        }
        let left = backlog.0 .0.fetch_sub(n, Ordering::Relaxed).saturating_sub(n);
        backlog.0 .1.notify_waiters();
        let (since, bytes) = large.get_or_insert((Instant::now(), 0));
        *bytes += n;
        if left == 0 {
            if *bytes >= LARGE_SEND {
                log::info!("[direct] sent {} KB over the direct link in {} ms", *bytes / 1024, since.elapsed().as_millis());
            }
            large = None;
        }
    }
}

pub struct Viewer {
    answers: mpsc::UnboundedSender<DirectAnswer>,
    relay_delay: std::sync::Arc<AtomicU32>,
    pub link: Option<Link>,
}

pub async fn next_viewer_stream(viewer: &mut Option<Viewer>) -> Moved {
    match viewer {
        Some(viewer) => next_stream(&mut viewer.link).await,
        None => std::future::pending().await,
    }
}

impl Viewer {
    pub fn on_relay_delay(&self, ms: u32) {
        if ms > 0 {
            let mut seen = self.relay_delay.load(Ordering::Relaxed);
            while seen == 0 || ms < seen {
                match self.relay_delay.compare_exchange_weak(seen, ms, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => break,
                    Err(now) => seen = now,
                }
            }
        }
    }

    pub fn on_answer(&self, answer: DirectAnswer) {
        self.answers.send(answer).ok();
    }
}

pub fn step_message(step: u32) -> Message {
    let mut misc = Misc::new();
    misc.set_direct_step(step);
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

pub fn moved_session_ended(peer_id: &str) {
    MOVED_AND_ENDED
        .lock()
        .unwrap()
        .insert(peer_id.to_owned(), std::time::Instant::now());
}

fn recently_moved_and_ended(peer_id: &str) -> bool {
    MOVED_AND_ENDED
        .lock()
        .unwrap()
        .get(peer_id)
        .map_or(false, |at| at.elapsed() < RETRY_AFTER)
}

struct HostSlot;

impl HostSlot {
    fn take() -> Option<Self> {
        if HOST_CHECKS.fetch_add(1, Ordering::SeqCst) >= MAX_HOST_CHECKS {
            HOST_CHECKS.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for HostSlot {
    fn drop(&mut self) {
        HOST_CHECKS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn blocker(has_proxy: bool, firewall_mode: bool) -> &'static str {
    if cfg!(feature = "fips") {
        "fips"
    } else if has_proxy {
        "proxy"
    } else if firewall_mode {
        "firewall"
    } else {
        ""
    }
}

fn allowed(has_proxy: bool, options: &HashMap<String, String>) -> bool {
    let is_on = |key: &str| options.get(key).map_or(false, |v| v == "Y");
    blocker(has_proxy, is_on("relay-443-only")).is_empty() && is_on(OPTION)
}

pub fn host_allowed() -> bool {
    allowed(Config::get_socks().is_some(), &Config::get_options())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn service_settings() -> Option<(bool, HashMap<String, String>)> {
    use crate::ipc::Data;
    let mut conn = crate::ipc::connect(1_000, "").await.ok()?;
    conn.send(&Data::Options(None)).await.ok()?;
    let options = match conn.next_timeout(1_000).await.ok()? {
        Some(Data::Options(Some(options))) => options,
        _ => return None,
    };
    conn.send(&Data::Socks(None)).await.ok()?;
    match conn.next_timeout(1_000).await.ok()? {
        Some(Data::Socks(socks)) => Some((socks.is_some(), options)),
        _ => None,
    }
}

pub async fn viewer_settings() -> (bool, HashMap<String, String>) {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Some(found) = service_settings().await {
        return found;
    }
    (Config::get_socks().is_some(), Config::get_options())
}

async fn viewer_allowed(peer_id: &str) -> bool {
    let (has_proxy, options) = viewer_settings().await;
    let always_relay = config::option2bool(
        "force-always-relay",
        PeerConfig::load(peer_id)
            .options
            .get("force-always-relay")
            .map(|x| x.as_str())
            .unwrap_or_default(),
    );
    allowed(has_proxy, &options) && !always_relay && !recently_moved_and_ended(peer_id)
}

pub fn start_viewer(peer_id: String, to_peer: mpsc::UnboundedSender<crate::client::Data>, relay_delay_seen: u32) -> Viewer {
    let (answers, answers_rx) = mpsc::unbounded_channel();
    let (steps, steps_rx) = mpsc::unbounded_channel();
    let (streams_tx, streams) = mpsc::channel(1);
    let relay_delay = std::sync::Arc::new(AtomicU32::new(relay_delay_seen));
    tokio::spawn(viewer_check(peer_id, to_peer, answers_rx, steps_rx, streams_tx, relay_delay.clone()));
    Viewer {
        answers,
        relay_delay,
        link: Some(Link { steps, streams }),
    }
}

async fn viewer_check(
    peer_id: String,
    to_peer: mpsc::UnboundedSender<crate::client::Data>,
    mut answers: mpsc::UnboundedReceiver<DirectAnswer>,
    mut steps: mpsc::UnboundedReceiver<u32>,
    streams: mpsc::Sender<Moved>,
    relay_delay: std::sync::Arc<AtomicU32>,
) {
    if !matches!(timeout(SETTINGS_WAIT, viewer_allowed(&peer_id)).await, Ok(true)) {
        return;
    }
    let (mut gathered, _) = tokio::join!(async { gather(stun_addrs().await).await }, first_relay_report(&relay_delay));
    if gathered.candidates.is_empty() {
        log::info!("[direct] check (viewer): possible=no, no local address found");
        return;
    }
    let key = new_key();
    let mut offer = DirectOffer::new();
    offer.version = VERSION;
    offer.key = key.0.to_vec().into();
    offer.candidates = gathered.candidates.iter().map(|a| a.to_string()).collect();
    let mut misc = Misc::new();
    misc.set_direct_offer(offer);
    let mut msg = Message::new();
    msg.set_misc(misc);
    if to_peer.send(crate::client::Data::Message(msg)).is_err() {
        return;
    }
    let answer = match timeout(ANSWER_WAIT, answers.recv()).await {
        Ok(Some(answer)) => answer,
        _ => {
            log::info!("[direct] check (viewer): possible=no, the other side did not answer");
            return;
        }
    };
    let peer = parse_candidates(&answer.candidates);
    if peer.is_empty() {
        log::info!("[direct] check (viewer): possible=no, the other side sent no address");
        return;
    }
    let (mine, theirs, seen) = (gathered.candidates.len(), peer.len(), gathered.seen);
    let lease = gathered.lease.take();
    let checked = check(gathered.v4, gathered.v6, peer, &key, CHECK_WINDOW, Some(FOUND_GRACE), None).await;
    log_result("viewer", &checked.found, seen, mine, theirs);
    let path = match checked.found {
        Some(path) if answer.version >= 2 => path,
        _ => return,
    };
    let (socket, ready) = if path.addr.is_ipv4() {
        (checked.v4, STEP_READY_V4)
    } else {
        (checked.v6, STEP_READY_V6)
    };
    let Some(socket) = socket else { return };
    let lease = lease.filter(|_| path.addr.is_ipv4());
    let asked = Instant::now();
    if to_peer.send(crate::client::Data::Message(step_message(ready))).is_err() {
        return;
    }
    if !matches!(timeout(STEP_WAIT, steps.recv()).await, Ok(Some(STEP_LISTENING))) {
        log::info!("[direct] move (viewer): the other side did not open the direct link");
        return;
    }
    let Some(relay_rtt) = relay_round_trip(asked.elapsed().saturating_sub(QUIET_BEFORE_LINK), relay_delay.load(Ordering::Relaxed)) else {
        log::info!("[direct] move (viewer): no delay report from the relay yet, staying on the relay");
        return;
    };
    drain(&socket).await;
    let Some((socket, link_addr, gate)) = gate(socket, path.addr, path.rtt, conv_of(&key)).await else { return };
    let hello = async {
        let mut stream = KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&key), socket, link_addr)
            .await
            .ok()?;
        stream.write_all(auth::authenticate(HELLO, &key).as_ref()).await.ok()?;
        stream.flush().await.ok()?;
        let mut ack = [0u8; auth::TAGBYTES];
        stream.read_exact(&mut ack).await.ok()?;
        auth::verify(&auth::Tag::from_slice(&ack)?, HELLO_ACK, &key).then_some(stream)
    };
    let stream = match timeout(HELLO_WAIT, hello).await {
        Ok(Some(stream)) => stream,
        _ => {
            log::info!("[direct] move (viewer): the direct link did not answer, staying on the relay");
            return;
        }
    };
    let direct_rtt = path.rtt;
    if !clearly_faster(direct_rtt, relay_rtt) {
        log::info!(
            "[direct] move (viewer): direct link not clearly faster than the relay ({}ms against {}ms), staying on the relay",
            direct_rtt.as_millis(),
            relay_rtt.as_millis()
        );
        return;
    }
    log::info!(
        "[direct] move (viewer): direct link ready ({}ms, relay {}ms)",
        direct_rtt.as_millis(),
        relay_rtt.as_millis()
    );
    streams.send(Moved { stream, gate, lease }).await.ok();
}

pub fn answer_offer(offer: DirectOffer, mut reply: impl FnMut(Message) + Send + 'static) -> Link {
    let (steps, mut steps_rx) = mpsc::unbounded_channel();
    let (streams_tx, streams) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut answer = DirectAnswer::new();
        answer.version = VERSION.min(offer.version);
        let peer = parse_candidates(&offer.candidates);
        let key = auth::Key::from_slice(&offer.key);
        let slot = HostSlot::take();
        let (key, _slot) = match (key, slot) {
            (Some(key), Some(slot)) if offer.version >= 1 && !peer.is_empty() && host_allowed() => {
                (key, slot)
            }
            _ => {
                reply(wrap(answer));
                return;
            }
        };
        let mut gathered = gather(stun_addrs().await).await;
        answer.candidates = gathered.candidates.iter().map(|a| a.to_string()).collect();
        reply(wrap(answer));
        if gathered.candidates.is_empty() {
            log::info!("[direct] check (host): possible=no, no local address found");
            return;
        }
        let (mine, theirs, seen) = (gathered.candidates.len(), peer.len(), gathered.seen);
        let lease = gathered.lease.take();
        let (window, ready) = if offer.version >= 2 {
            (READY_WAIT, Some(&mut steps_rx))
        } else {
            (CHECK_WINDOW, None)
        };
        let checked = check(gathered.v4, gathered.v6, peer, &key, window, None, ready).await;
        log_result("host", &checked.found, seen, mine, theirs);
        let found = checked.found.as_ref().map(|path| (path.addr.is_ipv4(), path.rtt));
        let (socket, viewer_addr) = match checked.ready {
            Some(STEP_READY_V4) => (checked.v4, checked.pinged_from_v4),
            Some(STEP_READY_V6) => (checked.v6, checked.pinged_from_v6),
            _ => return,
        };
        let (Some(socket), Some(viewer_addr)) = (socket, viewer_addr) else { return };
        let lease = lease.filter(|_| viewer_addr.is_ipv4());
        let rtt = found
            .filter(|(ipv4, _)| *ipv4 == viewer_addr.is_ipv4())
            .map_or(RTT_UNKNOWN, |(_, rtt)| rtt);
        drain(&socket).await;
        let Some((socket, link_addr, gate)) = gate(socket, viewer_addr, rtt, conv_of(&key)).await else { return };
        let Ok(mut stream) =
            KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&key), socket, link_addr).await
        else {
            return;
        };
        reply(step_message(STEP_LISTENING));
        let hello = async {
            let mut tag = [0u8; auth::TAGBYTES];
            stream.read_exact(&mut tag).await.ok()?;
            if !auth::verify(&auth::Tag::from_slice(&tag)?, HELLO, &key) {
                return None;
            }
            stream.write_all(auth::authenticate(HELLO_ACK, &key).as_ref()).await.ok()?;
            stream.flush().await.ok()?;
            Some(stream)
        };
        match timeout(HELLO_WAIT, hello).await {
            Ok(Some(stream)) => {
                log::info!("[direct] move (host): direct link ready");
                if streams_tx.send(Moved { stream, gate, lease: None }).await.is_err() {
                    return;
                }
                tokio::time::sleep(SWITCH_WAIT).await;
                if streams_tx.capacity() == 0 {
                    log::info!("[direct] move (host): the viewer did not move, closing the router port");
                    return;
                }
                streams_tx.closed().await;
                drop(lease);
            }
            _ => log::info!("[direct] move (host): the direct link did not answer, staying on the relay"),
        }
    });
    Link { steps, streams }
}

async fn drain(socket: &UdpSocket) {
    let mut buf = [0u8; 128];
    let until = Instant::now() + QUIET_BEFORE_LINK;
    while let Ok(Ok(_)) = tokio::time::timeout_at(until, socket.recv_from(&mut buf)).await {}
}

fn relay_round_trip(step: Duration, reported_ms: u32) -> Option<Duration> {
    match reported_ms {
        0 => None,
        ms => Some(step.min(Duration::from_millis(ms as u64))),
    }
}

async fn first_relay_report(relay_delay: &AtomicU32) {
    let until = Instant::now() + REPORT_WAIT;
    while relay_delay.load(Ordering::Relaxed) == 0 && Instant::now() < until {
        tokio::time::sleep(REPORT_POLL).await;
    }
}

fn clearly_faster(direct_rtt: Duration, relay_rtt: Duration) -> bool {
    direct_rtt.as_millis() * 100 <= relay_rtt.as_millis() * DIRECT_PERCENT_OF_RELAY
}

fn kcp_config() -> KcpConfig {
    KcpConfig {
        mtu: KCP_MTU,
        nodelay: KcpNoDelayConfig::fastest(),
        wnd_size: (KCP_WINDOW_MAX, KCP_WINDOW_MAX),
        session_expire: Duration::from_secs(20),
        stream: true,
        ..Default::default()
    }
}

fn conv_of(key: &auth::Key) -> u32 {
    let tag = auth::authenticate(CONV_LABEL, key);
    let bytes = tag.as_ref();
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).max(1)
}

fn wrap(answer: DirectAnswer) -> Message {
    let mut misc = Misc::new();
    misc.set_direct_answer(answer);
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

fn log_result(side: &str, found: &Option<Path>, seen: Seen, mine: usize, theirs: usize) {
    let gap = seen.port_gap.map(|gap| format!(" port_gap={}", gap)).unwrap_or_default();
    match found {
        Some(path) => log::info!(
            "[direct] check ({}): possible=yes path={} rtt={}ms nat={:?}{} router={}",
            side,
            path_kind(&path.addr),
            path.rtt.as_millis(),
            seen.nat,
            gap,
            seen.router
        ),
        None => log::info!(
            "[direct] check ({}): possible=no nat={:?}{} router={} local_addresses={} peer_addresses={}",
            side,
            seen.nat,
            gap,
            seen.router,
            mine,
            theirs
        ),
    }
}

fn path_kind(addr: &SocketAddr) -> &'static str {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() || is_shared(&ip) => "lan",
        IpAddr::V4(_) => "public-ipv4",
        IpAddr::V6(ip) if ip.segments()[0] & 0xe000 == 0x2000 => "public-ipv6",
        IpAddr::V6(_) => "lan",
    }
}

fn is_shared(ip: &Ipv4Addr) -> bool {
    ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64
}

fn same_endpoint(a: &SocketAddr, b: &SocketAddr) -> bool {
    a.ip() == b.ip() && a.port() == b.port()
}

async fn stun_addrs() -> Vec<String> {
    timeout(RELAY_LIST_WAIT, crate::turn_client::stun_addrs())
        .await
        .unwrap_or_default()
}

fn new_key() -> auth::Key {
    let mut bytes = [0u8; auth::KEYBYTES];
    rand::thread_rng().fill_bytes(&mut bytes);
    auth::Key(bytes)
}

fn new_nonce() -> Nonce {
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    nonce
}

fn usable(addr: &SocketAddr) -> bool {
    let ip_ok = match addr.ip() {
        IpAddr::V4(ip) => {
            !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast()
        }
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && ip.to_ipv4_mapped().is_none()
        }
    };
    ip_ok && addr.port() != 0
}

fn push_candidate(list: &mut Vec<SocketAddr>, addr: SocketAddr) {
    if usable(&addr) && !list.contains(&addr) && list.len() < MAX_CANDIDATES {
        list.push(addr);
    }
}

fn parse_candidates(raw: &[String]) -> Vec<SocketAddr> {
    let mut list = Vec::new();
    for item in raw.iter().take(MAX_CANDIDATES * 2) {
        if let Ok(addr) = item.parse::<SocketAddr>() {
            push_candidate(&mut list, addr);
        }
    }
    list
}

fn packet(kind: u8, nonce: &Nonce, key: &auth::Key) -> [u8; PACKET_LEN] {
    let mut out = [0u8; PACKET_LEN];
    out[..MAGIC.len()].copy_from_slice(MAGIC);
    out[MAGIC.len()] = kind;
    out[MAGIC.len() + 1..SIGNED_LEN].copy_from_slice(nonce);
    let tag = auth::authenticate(&out[..SIGNED_LEN], key);
    out[SIGNED_LEN..].copy_from_slice(tag.as_ref());
    out
}

fn parse_packet(data: &[u8], key: &auth::Key) -> Option<(u8, Nonce)> {
    if data.len() != PACKET_LEN || &data[..MAGIC.len()] != MAGIC {
        return None;
    }
    let kind = data[MAGIC.len()];
    if kind != PING && kind != PONG {
        return None;
    }
    let tag = auth::Tag::from_slice(&data[SIGNED_LEN..])?;
    if !auth::verify(&tag, &data[..SIGNED_LEN], key) {
        return None;
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&data[MAGIC.len() + 1..SIGNED_LEN]);
    Some((kind, nonce))
}

fn stun_request() -> ([u8; 20], [u8; 12]) {
    let mut txn = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut txn);
    let mut req = [0u8; 20];
    req[1] = 0x01;
    req[4..8].copy_from_slice(&STUN_MAGIC.to_be_bytes());
    req[8..].copy_from_slice(&txn);
    (req, txn)
}

fn stun_txn(data: &[u8]) -> Option<[u8; 12]> {
    if data.len() < 20 || data[..2] != [0x01, 0x01] || data[4..8] != STUN_MAGIC.to_be_bytes() {
        return None;
    }
    let mut txn = [0u8; 12];
    txn.copy_from_slice(&data[8..20]);
    Some(txn)
}

fn stun_mapped_addr(data: &[u8]) -> Option<SocketAddr> {
    let mut plain = None;
    let mut pos = 20;
    while pos + 4 <= data.len() {
        let kind = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        let value = data.get(pos + 4..pos + 4 + len)?;
        if (kind == 0x0020 || kind == 0x0001) && value.len() >= 8 && value[1] == 0x01 {
            let port = u16::from_be_bytes([value[2], value[3]]);
            let ip = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
            if kind == 0x0020 {
                return Some(SocketAddr::new(
                    Ipv4Addr::from(ip ^ STUN_MAGIC).into(),
                    port ^ (STUN_MAGIC >> 16) as u16,
                ));
            }
            plain = Some(SocketAddr::new(Ipv4Addr::from(ip).into(), port));
        }
        pos += 4 + len + (4 - len % 4) % 4;
    }
    plain
}

fn classify(mapped: &[SocketAddr]) -> Nat {
    match mapped {
        [first, rest @ ..] if !rest.is_empty() => {
            if rest.iter().all(|addr| addr == first) {
                Nat::Easy
            } else {
                Nat::Hard
            }
        }
        _ => Nat::Unknown,
    }
}

async fn resolve_v4(targets: &[String]) -> Vec<SocketAddr> {
    let lookups = targets.iter().map(|target| async move {
        match timeout(RESOLVE_WAIT, tokio::net::lookup_host(target.as_str())).await {
            Ok(Ok(mut addrs)) => addrs.find(|a| a.is_ipv4()),
            _ => None,
        }
    });
    let mut servers = Vec::new();
    for addr in futures::future::join_all(lookups).await.into_iter().flatten() {
        if !servers.contains(&addr) && servers.len() < MAX_STUN_SERVERS {
            servers.push(addr);
        }
    }
    servers
}

async fn stun_mapped(sock: &UdpSocket, servers: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut waiting: HashMap<[u8; 12], SocketAddr> = HashMap::new();
    let mut requests = Vec::new();
    for server in servers {
        let (req, txn) = stun_request();
        waiting.insert(txn, *server);
        requests.push((req, txn, *server));
    }
    let mut mapped = Vec::new();
    if requests.is_empty() {
        return mapped;
    }
    let start = Instant::now();
    let deadline = start + GATHER_WINDOW;
    let mut sends = STUN_SENDS_MS.iter().map(|ms| start + Duration::from_millis(*ms));
    let mut next_send = sends.next();
    let mut buf = [0u8; 512];
    while mapped.len() < 2 {
        let wake = next_send.unwrap_or(deadline).min(deadline);
        tokio::select! {
            _ = sleep_until(wake) => {
                if next_send.take().is_none() || wake >= deadline {
                    break;
                }
                for (req, txn, server) in &requests {
                    if waiting.contains_key(txn) {
                        sock.send_to(req, server).await.ok();
                    }
                }
                next_send = sends.next();
            }
            received = sock.recv_from(&mut buf) => {
                if let Ok((n, from)) = received {
                    let answered = stun_txn(&buf[..n]).filter(|txn| waiting.get(txn) == Some(&from));
                    if let Some(txn) = answered {
                        if let Some(addr) = stun_mapped_addr(&buf[..n]) {
                            waiting.remove(&txn);
                            mapped.push(addr);
                        }
                    }
                }
            }
        }
    }
    mapped
}

fn global_ipv6() -> Option<Ipv6Addr> {
    let sock = std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111), 53))
        .ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V6(ip) if ip.segments()[0] & 0xe000 == 0x2000 => Some(ip),
        _ => None,
    }
}

fn port_gap(mapped: &[SocketAddr]) -> Option<u16> {
    match mapped {
        [first, second, ..] if first.ip() == second.ip() && first.port() != second.port() => {
            Some(first.port().abs_diff(second.port()))
        }
        _ => None,
    }
}

async fn open_router_port(lan: Option<IpAddr>, port: u16) -> Option<Lease> {
    match lan {
        Some(IpAddr::V4(ip)) => crate::port_map::open(ip, port, crate::get_app_name()).await,
        _ => None,
    }
}

async fn gather(relays: Vec<String>) -> Gathered {
    let mut candidates = Vec::new();
    let mut seen = Seen {
        nat: Nat::Unknown,
        port_gap: None,
        router: "none",
    };
    let mut lease = None;
    let v4 = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok();
    if let Some(sock) = &v4 {
        let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
        let lan = hbb_common::socket_client::get_lan_ipv4().ok();
        if let Some(ip) = lan {
            push_candidate(&mut candidates, SocketAddr::new(ip, port));
        }
        let (mapped, opened) = tokio::join!(
            async { stun_mapped(sock, &resolve_v4(&relays).await).await },
            open_router_port(lan, port)
        );
        seen.nat = classify(&mapped);
        seen.port_gap = port_gap(&mapped);
        for addr in mapped {
            push_candidate(&mut candidates, addr);
        }
        if let Some(opened) = opened {
            seen.router = opened.kind();
            push_candidate(&mut candidates, SocketAddr::V4(opened.external));
            lease = Some(opened);
        }
    }
    let mut v6 = None;
    if let Some(ip) = global_ipv6() {
        if let Ok(sock) = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).await {
            if let Ok(local) = sock.local_addr() {
                push_candidate(&mut candidates, SocketAddr::new(ip.into(), local.port()));
                v6 = Some(sock);
            }
        }
    }
    Gathered {
        v4,
        v6,
        candidates,
        seen,
        lease,
    }
}

async fn recv_on(sock: &Option<UdpSocket>, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    match sock {
        Some(sock) => sock.recv_from(buf).await.ok(),
        None => std::future::pending().await,
    }
}

async fn send_on(v4: &Option<UdpSocket>, v6: &Option<UdpSocket>, data: &[u8], to: SocketAddr) {
    let sock = if to.is_ipv4() { v4 } else { v6 };
    if let Some(sock) = sock {
        sock.send_to(data, to).await.ok();
    }
}

async fn check(
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
    peer: Vec<SocketAddr>,
    key: &auth::Key,
    window: Duration,
    stop_after_found: Option<Duration>,
    mut ready: Option<&mut mpsc::UnboundedReceiver<u32>>,
) -> Checked {
    let mut targets = peer;
    let mut sent: HashMap<Nonce, (SocketAddr, Instant)> = HashMap::new();
    let mut found = None;
    let mut got_ready = None;
    let (mut pinged_from_v4, mut pinged_from_v6) = (None, None);
    let mut deadline = Instant::now() + window;
    let mut ticker = interval(PING_EVERY);
    let mut buf4 = [0u8; 128];
    let mut buf6 = [0u8; 128];
    loop {
        let (data, from) = tokio::select! {
            _ = sleep_until(deadline) => break,
            step = next_step(&mut ready) => {
                got_ready = step;
                break;
            }
            _ = ticker.tick() => {
                for target in targets.clone() {
                    let nonce = new_nonce();
                    sent.insert(nonce, (target, Instant::now()));
                    send_on(&v4, &v6, &packet(PING, &nonce, key), target).await;
                }
                continue;
            }
            received = recv_on(&v4, &mut buf4) => match received {
                Some((n, from)) => (&buf4[..n], from),
                None => continue,
            },
            received = recv_on(&v6, &mut buf6) => match received {
                Some((n, from)) => (&buf6[..n], from),
                None => continue,
            },
        };
        match parse_packet(data, key) {
            Some((PING, nonce)) => {
                send_on(&v4, &v6, &packet(PONG, &nonce, key), from).await;
                if from.is_ipv4() {
                    pinged_from_v4 = Some(from);
                } else {
                    pinged_from_v6 = Some(from);
                }
                if !targets.iter().any(|t| same_endpoint(t, &from)) && targets.len() < MAX_TARGETS {
                    targets.push(from);
                }
            }
            Some((PONG, nonce)) => {
                if let Some((target, at)) = sent.get(&nonce) {
                    let rtt = at.elapsed();
                    if let Some(path) = found.as_mut().filter(|path: &&mut Path| same_endpoint(&path.addr, &from)) {
                        path.rtt = path.rtt.min(rtt);
                    } else if same_endpoint(target, &from) && found.is_none() {
                        found = Some(Path { addr: from, rtt });
                        if let Some(grace) = stop_after_found {
                            deadline = deadline.min(Instant::now() + grace);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Checked {
        v4,
        v6,
        found,
        pinged_from_v4,
        pinged_from_v6,
        ready: got_ready,
    }
}

async fn next_step(ready: &mut Option<&mut mpsc::UnboundedReceiver<u32>>) -> Option<u32> {
    match ready {
        Some(steps) => match steps.recv().await {
            Some(step) => Some(step),
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> auth::Key {
        auth::Key([7u8; auth::KEYBYTES])
    }

    async fn local_socket() -> (UdpSocket, SocketAddr) {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = sock.local_addr().unwrap();
        (sock, addr)
    }

    #[test]
    fn a_packet_is_read_back_with_the_same_key_only() {
        let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
        let ping = packet(PING, &nonce, &key());
        assert_eq!(parse_packet(&ping, &key()), Some((PING, nonce)));
        assert_eq!(parse_packet(&ping, &auth::Key([8u8; auth::KEYBYTES])), None);
    }

    #[test]
    fn a_changed_or_cut_packet_is_refused() {
        let nonce = [9u8; NONCE_LEN];
        let mut pong = packet(PONG, &nonce, &key());
        assert_eq!(parse_packet(&pong[..PACKET_LEN - 1], &key()), None);
        pong[MAGIC.len()] = PING;
        assert_eq!(parse_packet(&pong, &key()), None);
    }

    #[test]
    fn candidates_drop_unusable_addresses_and_stop_at_the_cap() {
        let raw: Vec<String> = [
            "192.0.2.10:4000",
            "192.0.2.10:4000",
            "0.0.0.0:4000",
            "127.0.0.1:4000",
            "192.0.2.11:0",
            "224.0.0.1:4000",
            "not an address",
            "[::ffff:127.0.0.1]:4000",
            "[2001:db8::1]:4000",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_candidates(&raw);
        assert_eq!(
            parsed,
            vec![
                "192.0.2.10:4000".parse::<SocketAddr>().unwrap(),
                "[2001:db8::1]:4000".parse().unwrap()
            ]
        );
        let many: Vec<String> = (1..=40).map(|n| format!("192.0.2.{}:4000", n)).collect();
        assert_eq!(parse_candidates(&many).len(), MAX_CANDIDATES);
    }

    #[test]
    fn a_stun_answer_gives_the_mapped_address() {
        let (_, txn) = stun_request();
        let mapped: SocketAddr = "192.0.2.33:40001".parse().unwrap();
        let mut answer = vec![0x01, 0x01, 0x00, 0x0c];
        answer.extend_from_slice(&STUN_MAGIC.to_be_bytes());
        answer.extend_from_slice(&txn);
        answer.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
        answer.extend_from_slice(&(mapped.port() ^ (STUN_MAGIC >> 16) as u16).to_be_bytes());
        let ip = match mapped.ip() {
            IpAddr::V4(ip) => u32::from(ip),
            IpAddr::V6(_) => unreachable!(),
        };
        answer.extend_from_slice(&(ip ^ STUN_MAGIC).to_be_bytes());
        assert_eq!(stun_txn(&answer), Some(txn));
        assert_eq!(stun_mapped_addr(&answer), Some(mapped));
        assert_eq!(stun_txn(&answer[..19]), None);
    }

    #[test]
    fn private_and_carrier_addresses_are_not_called_public() {
        let kind = |s: &str| path_kind(&s.parse().unwrap());
        assert_eq!(kind("192.168.1.20:4000"), "lan");
        assert_eq!(kind("100.64.0.9:4000"), "lan");
        assert_eq!(kind("100.128.0.9:4000"), "public-ipv4");
        assert_eq!(kind("192.0.2.10:4000"), "public-ipv4");
        assert_eq!(kind("[2001:db8::1]:4000"), "public-ipv6");
        assert_eq!(kind("[fd00::1]:4000"), "lan");
    }

    #[test]
    fn one_port_for_all_servers_is_easy_and_a_new_port_per_server_is_hard() {
        let a: SocketAddr = "192.0.2.33:40001".parse().unwrap();
        let b: SocketAddr = "192.0.2.33:40002".parse().unwrap();
        assert_eq!(classify(&[]), Nat::Unknown);
        assert_eq!(classify(&[a]), Nat::Unknown);
        assert_eq!(classify(&[a, a]), Nat::Easy);
        assert_eq!(classify(&[a, b]), Nat::Hard);
    }

    #[test]
    fn the_port_gap_is_reported_only_when_the_ports_differ() {
        let a: SocketAddr = "203.0.113.5:40000".parse().unwrap();
        let near: SocketAddr = "203.0.113.5:40003".parse().unwrap();
        let elsewhere: SocketAddr = "203.0.113.9:40003".parse().unwrap();
        assert_eq!(port_gap(&[a, near]), Some(3));
        assert_eq!(port_gap(&[near, a]), Some(3));
        assert_eq!(port_gap(&[a, a]), None);
        assert_eq!(port_gap(&[a, elsewhere]), None);
        assert_eq!(port_gap(&[a]), None);
    }

    #[test]
    fn the_setting_is_off_by_default_and_blocked_by_proxy_and_firewall_mode() {
        let mut options = HashMap::new();
        assert!(!allowed(false, &options));
        options.insert(OPTION.to_owned(), "Y".to_owned());
        assert_eq!(allowed(false, &options), !cfg!(feature = "fips"));
        assert!(!allowed(true, &options));
        options.insert("relay-443-only".to_owned(), "Y".to_owned());
        assert!(!allowed(false, &options));
    }

    #[tokio::test]
    async fn two_sides_that_reach_each_other_both_find_the_path() {
        let (a, a_addr) = local_socket().await;
        let (b, b_addr) = local_socket().await;
        let window = Duration::from_millis(900);
        let k = key();
        let (from_a, from_b) = tokio::join!(
            check(Some(a), None, vec![b_addr], &k, window, None, None),
            check(Some(b), None, vec![a_addr], &k, window, None, None),
        );
        assert_eq!(from_a.found.unwrap().addr, b_addr);
        assert_eq!(from_b.found.unwrap().addr, a_addr);
    }

    #[tokio::test]
    async fn a_side_told_the_wrong_port_learns_the_real_one_from_the_first_ping() {
        let (a, a_addr) = local_socket().await;
        let (b, b_addr) = local_socket().await;
        let (unused, wrong_addr) = local_socket().await;
        let window = Duration::from_millis(900);
        let k = key();
        let (from_a, from_b) = tokio::join!(
            check(Some(a), None, vec![b_addr], &k, window, None, None),
            check(Some(b), None, vec![wrong_addr], &k, window, None, None),
        );
        drop(unused);
        assert_eq!(from_a.found.unwrap().addr, b_addr);
        assert_eq!(from_b.found.unwrap().addr, a_addr);
    }

    #[tokio::test]
    async fn two_sides_with_the_same_key_carry_ordered_data_over_the_direct_link() {
        let (a, a_addr) = local_socket().await;
        let (b, b_addr) = local_socket().await;
        let k = key();
        let (a, a_link, a_gate) = gate(a, b_addr, Duration::from_millis(1), conv_of(&k)).await.unwrap();
        let (b, b_link, b_gate) = gate(b, a_addr, Duration::from_millis(1), conv_of(&k)).await.unwrap();
        let stranger = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut forged = [0u8; 24];
        forged[..4].copy_from_slice(&9u32.to_le_bytes());
        forged[4] = 82;
        forged[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        let one = KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&k), a, a_link)
            .await
            .unwrap();
        let two = KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&k), b, b_link)
            .await
            .unwrap();
        for _ in 0..20 {
            stranger.send_to(&forged, a_addr).await.unwrap();
            stranger.send_to(&forged, b_addr).await.unwrap();
        }
        let (mut one_reads, mut one_writes) = split(Moved { stream: one, gate: a_gate, lease: None }, VIEWER_LINK_STALL);
        let (mut two_reads, mut two_writes) = split(Moved { stream: two, gate: b_gate, lease: None }, VIEWER_LINK_STALL);
        let sent: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        let copy = sent.clone();
        let writer = tokio::spawn(async move {
            one_writes.write_all(&copy).await.unwrap();
            one_writes.flush().await.unwrap();
            one_writes
        });
        let mut got = vec![0u8; sent.len()];
        timeout(Duration::from_secs(20), two_reads.read_exact(&mut got)).await.unwrap().unwrap();
        assert!(got == sent);
        two_writes.write_all(b"back").await.unwrap();
        two_writes.flush().await.unwrap();
        let _keep = writer.await.unwrap();
        let mut back = [0u8; 4];
        timeout(Duration::from_secs(5), one_reads.read_exact(&mut back)).await.unwrap().unwrap();
        assert_eq!(&back, b"back");
    }

    #[test]
    fn a_move_needs_the_direct_link_clearly_faster_than_the_relay() {
        let ms = Duration::from_millis;
        assert!(clearly_faster(ms(20), ms(80)));
        assert!(clearly_faster(ms(85), ms(100)));
        assert!(!clearly_faster(ms(86), ms(100)));
        assert!(!clearly_faster(ms(246), ms(250)));
        assert!(!clearly_faster(ms(10), ms(0)));
    }

    #[tokio::test]
    async fn the_check_waits_a_short_time_for_the_first_relay_report() {
        let seen = AtomicU32::new(0);
        let started = Instant::now();
        first_relay_report(&seen).await;
        assert!(started.elapsed() >= REPORT_WAIT);
        let seen = std::sync::Arc::new(AtomicU32::new(0));
        let later = seen.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            later.store(215, Ordering::Relaxed);
        });
        let started = Instant::now();
        first_relay_report(&seen).await;
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn the_relay_round_trip_is_the_lowest_one_seen() {
        let ms = Duration::from_millis;
        assert_eq!(relay_round_trip(ms(543), 0), None);
        assert_eq!(relay_round_trip(ms(543), 221), Some(ms(221)));
        assert_eq!(relay_round_trip(ms(90), 221), Some(ms(90)));
        let (answers, _) = mpsc::unbounded_channel();
        let viewer = Viewer { answers, relay_delay: std::sync::Arc::new(AtomicU32::new(0)), link: None };
        viewer.on_relay_delay(0);
        assert_eq!(viewer.relay_delay.load(Ordering::Relaxed), 0);
        viewer.on_relay_delay(240);
        viewer.on_relay_delay(221);
        viewer.on_relay_delay(300);
        viewer.on_relay_delay(0);
        assert_eq!(viewer.relay_delay.load(Ordering::Relaxed), 221);
        assert!(!clearly_faster(ms(222), relay_round_trip(ms(836), 221).unwrap()));
    }

    struct Wire {
        one_way: Duration,
        loss_per_mille: u64,
        bytes_per_sec: Option<f64>,
        buffer: usize,
    }

    #[derive(Default)]
    struct WireCount {
        sent: u64,
        dropped: u64,
    }

    async fn wire(
        from: std::sync::Arc<UdpSocket>,
        to: std::sync::Arc<UdpSocket>,
        dest: SocketAddr,
        wire: Wire,
        count: std::sync::Arc<Mutex<WireCount>>,
        mut seed: u64,
    ) {
        let mut queue = std::collections::VecDeque::<(Instant, Vec<u8>)>::new();
        let mut free_at = Instant::now();
        let mut buf = [0u8; 2048];
        loop {
            let due = queue.front().map(|(at, _)| *at);
            tokio::select! {
                got = from.recv_from(&mut buf) => {
                    let Ok((n, _)) = got else { continue };
                    let now = Instant::now();
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let leaves = {
                        let mut count = count.lock().unwrap();
                        count.sent += 1;
                        let leaves = if seed % 1000 < wire.loss_per_mille {
                            None
                        } else if let Some(rate) = wire.bytes_per_sec {
                            let start = free_at.max(now);
                            if (start - now).as_secs_f64() * rate + n as f64 > wire.buffer as f64 {
                                None
                            } else {
                                free_at = start + Duration::from_secs_f64(n as f64 / rate);
                                Some(free_at)
                            }
                        } else {
                            Some(now)
                        };
                        if leaves.is_none() {
                            count.dropped += 1;
                        }
                        leaves
                    };
                    if let Some(leaves) = leaves {
                        queue.push_back((leaves + wire.one_way, buf[..n].to_vec()));
                    }
                }
                _ = async {
                    match due {
                        Some(at) => sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let now = Instant::now();
                    while queue.front().map_or(false, |(at, _)| *at <= now) {
                        let (_, packet) = queue.pop_front().unwrap();
                        to.send_to(&packet, dest).await.ok();
                    }
                }
            }
        }
    }

    async fn linked_over_wires(rtt: Duration, down: Wire, up: Wire) -> (Moved, Moved, std::sync::Arc<Mutex<WireCount>>) {
        let (host, viewer, down_count, _) = linked_over_counted_wires(rtt, down, up).await;
        (host, viewer, down_count)
    }

    async fn linked_over_counted_wires(
        rtt: Duration,
        down: Wire,
        up: Wire,
    ) -> (Moved, Moved, std::sync::Arc<Mutex<WireCount>>, std::sync::Arc<Mutex<WireCount>>) {
        let (a, a_addr) = local_socket().await;
        let (b, b_addr) = local_socket().await;
        let a_side = std::sync::Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
        let b_side = std::sync::Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
        let (a_side_addr, b_side_addr) = (a_side.local_addr().unwrap(), b_side.local_addr().unwrap());
        let down_count = std::sync::Arc::new(Mutex::new(WireCount::default()));
        let up_count = std::sync::Arc::new(Mutex::new(WireCount::default()));
        tokio::spawn(wire(a_side.clone(), b_side.clone(), b_addr, down, down_count.clone(), 0x9e37_79b9_7f4a_7c15));
        tokio::spawn(wire(b_side, a_side, a_addr, up, up_count.clone(), 0x85eb_ca6b_c2b2_ae35));
        let k = key();
        let (a, a_link, a_gate) = gate(a, a_side_addr, rtt, conv_of(&k)).await.unwrap();
        let (b, b_link, b_gate) = gate(b, b_side_addr, rtt, conv_of(&k)).await.unwrap();
        let host = KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&k), a, a_link)
            .await
            .unwrap();
        let viewer = KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&k), b, b_link)
            .await
            .unwrap();
        (
            Moved { stream: host, gate: a_gate, lease: None },
            Moved { stream: viewer, gate: b_gate, lease: None },
            down_count,
            up_count,
        )
    }

    struct Bulk {
        bytes_per_sec: f64,
        wire_bytes: f64,
        dropped: f64,
    }

    async fn bulk_from_viewer(one_way_ms: u64, link_bytes_per_sec: f64, buffer: usize, total: usize) -> Bulk {
        let up = Wire {
            one_way: Duration::from_millis(one_way_ms),
            loss_per_mille: 0,
            bytes_per_sec: Some(link_bytes_per_sec),
            buffer,
        };
        let down = Wire { one_way: Duration::from_millis(one_way_ms), loss_per_mille: 0, bytes_per_sec: None, buffer: 0 };
        let (host, viewer, _, up_count) =
            linked_over_counted_wires(Duration::from_millis(one_way_ms * 2), down, up).await;
        let (mut host_reads, _host_writes) = split(host, VIEWER_LINK_STALL);
        let (_viewer_reads, mut viewer_writes) = split(viewer, VIEWER_LINK_STALL);
        let start = Instant::now();
        tokio::spawn(async move {
            viewer_writes.write_all(&vec![1u8; total]).await.ok();
            tokio::time::sleep(Duration::from_secs(120)).await;
        });
        let mut buf = vec![0u8; 64 * 1024];
        let mut got = 0usize;
        while got < total {
            match timeout(Duration::from_secs(60), host_reads.read(&mut buf)).await {
                Ok(Ok(n @ 1..)) => got += n,
                _ => break,
            }
        }
        let secs = start.elapsed().as_secs_f64();
        let count = up_count.lock().unwrap();
        Bulk {
            bytes_per_sec: got as f64 / secs,
            wire_bytes: count.sent as f64 * KCP_MTU as f64,
            dropped: count.dropped as f64 / count.sent.max(1) as f64,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn speed_on_simulated_routes() {
        for (one_way, rate, buffer, mb) in [
            (115u64, 750_000.0, 64 * 1024, 6usize),
            (115, 750_000.0, 256 * 1024, 6),
            (115, 2_500_000.0, 128 * 1024, 12),
            (115, 6_000_000.0, 512 * 1024, 30),
            (20, 250_000.0, 128 * 1024, 2),
            (20, 2_500_000.0, 64 * 1024, 12),
            (2, 20_000_000.0, 256 * 1024, 40),
        ] {
            let total = mb * 1024 * 1024;
            let bulk = bulk_from_viewer(one_way, rate, buffer, total).await;
            println!(
                "rtt={}ms link={:.0}KB/s buffer={}KB: {:.0} KB/s = {:.0}% of link, wire {:.2}x, dropped {:.1}%",
                one_way * 2, rate / 1000.0, buffer / 1024, bulk.bytes_per_sec / 1000.0,
                100.0 * bulk.bytes_per_sec / rate, bulk.wire_bytes / total as f64, bulk.dropped * 100.0
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_bulk_send_on_a_narrow_long_route_neither_floods_nor_crawls() {
        let total = 6 * 1024 * 1024;
        let bulk = bulk_from_viewer(115, 750_000.0, 64 * 1024, total).await;
        assert!(bulk.bytes_per_sec > 0.65 * 750_000.0, "{:.0} bytes per second", bulk.bytes_per_sec);
        assert!(bulk.wire_bytes < 1.25 * total as f64, "{:.0} bytes on the wire", bulk.wire_bytes);
        assert!(bulk.dropped < 0.08, "{:.0}% dropped", bulk.dropped * 100.0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_bulk_send_on_a_wide_long_route_fills_it() {
        let total = 12 * 1024 * 1024;
        let bulk = bulk_from_viewer(115, 2_500_000.0, 128 * 1024, total).await;
        assert!(bulk.bytes_per_sec > 0.6 * 2_500_000.0, "{:.0} bytes per second", bulk.bytes_per_sec);
        assert!(bulk.wire_bytes < 1.25 * total as f64, "{:.0} bytes on the wire", bulk.wire_bytes);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frames_cross_a_long_lossy_path_without_piling_up() {
        let long = || Wire { one_way: Duration::from_millis(115), loss_per_mille: 20, bytes_per_sec: None, buffer: 0 };
        let path = Path { addr: "203.0.113.7:4000".parse().unwrap(), rtt: Duration::from_millis(230) };
        let (host, viewer, _) = linked_over_wires(path.rtt, long(), long()).await;
        let (_host_reads, mut host_writes) = split(host, VIEWER_LINK_STALL);
        let (mut viewer_reads, _viewer_writes) = split(viewer, VIEWER_LINK_STALL);
        let start = Instant::now();
        let frames = 150u32;
        let writer = tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(33));
            for n in 0..frames {
                tick.tick().await;
                let size: usize = if n % 60 == 0 { 120 * 1024 } else { 10 * 1024 };
                let mut frame = vec![0u8; size];
                frame[..8].copy_from_slice(&(start.elapsed().as_micros() as u64).to_le_bytes());
                frame[8..12].copy_from_slice(&(size as u32).to_le_bytes());
                host_writes.write_all(&frame).await.unwrap();
                host_writes.flush().await.unwrap();
            }
            host_writes
        });
        let mut worst = Duration::ZERO;
        let mut head = [0u8; 12];
        let mut body = vec![0u8; 120 * 1024];
        for _ in 0..frames {
            timeout(Duration::from_secs(15), viewer_reads.read_exact(&mut head)).await.unwrap().unwrap();
            let size = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
            viewer_reads.read_exact(&mut body[..size - 12]).await.unwrap();
            let sent = Duration::from_micros(u64::from_le_bytes(head[..8].try_into().unwrap()));
            worst = worst.max(start.elapsed().saturating_sub(sent));
        }
        let _host_writes = writer.await.unwrap();
        assert!(worst < Duration::from_millis(1_500), "worst frame delay {:?}", worst);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_narrow_uplink_is_used_without_flooding_it() {
        let narrow = Wire {
            one_way: Duration::from_millis(20),
            loss_per_mille: 0,
            bytes_per_sec: Some(250_000.0),
            buffer: 128 * 1024,
        };
        let back = Wire { one_way: Duration::from_millis(20), loss_per_mille: 0, bytes_per_sec: None, buffer: 0 };
        let path = Path { addr: "203.0.113.7:4000".parse().unwrap(), rtt: Duration::from_millis(40) };
        let (host, viewer, count) = linked_over_wires(path.rtt, narrow, back).await;
        let (_host_reads, mut host_writes) = split(host, VIEWER_LINK_STALL);
        let (mut viewer_reads, _viewer_writes) = split(viewer, VIEWER_LINK_STALL);
        let writer = tokio::spawn(async move {
            let chunk = vec![7u8; 32 * 1024];
            while host_writes.write_all(&chunk).await.is_ok() {}
        });
        let until = Instant::now() + Duration::from_secs(5);
        let mut got = 0usize;
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(Ok(n @ 1..)) = tokio::time::timeout_at(until, viewer_reads.read(&mut buf)).await {
            got += n;
        }
        writer.abort();
        let count = count.lock().unwrap();
        assert!(got > 500_000, "only {} bytes in 5 s", got);
        assert!(count.dropped * 4 < count.sent, "{} of {} packets dropped", count.dropped, count.sent);
    }

    async fn worst_input_delay(frame: usize, burst: usize, secs: u64) -> (Duration, usize) {
        let long = || Wire { one_way: Duration::from_millis(115), loss_per_mille: 10, bytes_per_sec: None, buffer: 0 };
        let path = Path { addr: "203.0.113.7:4000".parse().unwrap(), rtt: Duration::from_millis(230) };
        let (host, viewer, _) = linked_over_wires(path.rtt, long(), long()).await;
        let (mut host_reads, mut host_writes) = split(host, VIEWER_LINK_STALL);
        let (mut viewer_reads, mut viewer_writes) = split(viewer, VIEWER_LINK_STALL);
        let backlog = host_writes.backlog();
        let start = Instant::now();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(1..) = viewer_reads.read(&mut buf).await {}
        });
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(50));
            loop {
                tick.tick().await;
                let mut event = [0u8; 16];
                event[..8].copy_from_slice(&(start.elapsed().as_micros() as u64).to_le_bytes());
                if viewer_writes.write_all(&event).await.is_err() {
                    break;
                }
            }
        });
        let mut worst = Duration::ZERO;
        let mut most_waiting = 0usize;
        let mut tick = interval(Duration::from_millis(33));
        let mut frames = 0u64;
        let mut event = [0u8; 16];
        let mut have = 0usize;
        while start.elapsed() < Duration::from_secs(secs) {
            tokio::select! {
                _ = tick.tick(), if backlog.has_room() => {
                    frames += 1;
                    let size = if frames == 30 && burst > 0 { burst } else { frame };
                    host_writes.write_all(&vec![0u8; size]).await.unwrap();
                    most_waiting = most_waiting.max(backlog.0 .0.load(Ordering::Relaxed));
                }
                _ = backlog.room(), if !backlog.has_room() => {}
                got = host_reads.read(&mut event[have..]) => {
                    have += got.unwrap();
                    if have == event.len() {
                        have = 0;
                        let sent = Duration::from_micros(u64::from_le_bytes(event[..8].try_into().unwrap()));
                        worst = worst.max(start.elapsed().saturating_sub(sent));
                    }
                }
            }
        }
        (worst, most_waiting)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_large_burst_from_the_host_does_not_hold_back_input() {
        let (worst, _) = worst_input_delay(10 * 1024, 3 * 1024 * 1024, 6).await;
        assert!(worst < Duration::from_millis(700), "worst input delay {:?}", worst);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn video_faster_than_the_link_neither_piles_up_nor_holds_back_input() {
        let (worst, most_waiting) = worst_input_delay(100 * 1024, 0, 6).await;
        assert!(worst < Duration::from_millis(700), "worst input delay {:?}", worst);
        assert!(most_waiting < 300 * 1024, "{} bytes of video waiting", most_waiting);
    }

    async fn large_send_from_the_viewer(one_way_ms: u64, rtt_ms: u64, loss: u64, bytes: usize) -> (bool, usize, usize) {
        let wires = || Wire { one_way: Duration::from_millis(one_way_ms), loss_per_mille: loss, bytes_per_sec: None, buffer: 0 };
        let path = Path { addr: "203.0.113.7:4000".parse().unwrap(), rtt: Duration::from_millis(rtt_ms) };
        let (host, viewer, _) = linked_over_wires(path.rtt, wires(), wires()).await;
        let (mut host_reads, mut host_writes) = split(host, VIEWER_LINK_STALL);
        let (mut viewer_reads, mut viewer_writes) = split(viewer, VIEWER_LINK_STALL);
        let backlog = host_writes.backlog();
        let got = std::sync::Arc::new(AtomicUsize::new(0));
        let host_got = got.clone();
        tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(33));
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                tokio::select! {
                    _ = tick.tick(), if backlog.has_room() => {
                        if host_writes.write_all(&vec![0u8; 20 * 1024]).await.is_err() { break; }
                    }
                    _ = backlog.room(), if !backlog.has_room() => {}
                    read = host_reads.read(&mut buf) => match read {
                        Ok(n @ 1..) => { host_got.fetch_add(n, Ordering::Relaxed); }
                        _ => break,
                    },
                }
            }
        });
        let frames = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = frames.clone();
        let viewer = tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            let until = Instant::now() + Duration::from_secs(1);
            while let Ok(Ok(n @ 1..)) = tokio::time::timeout_at(until, viewer_reads.read(&mut buf)).await {
                seen.fetch_add(n, Ordering::Relaxed);
            }
            viewer_writes.write_all(&vec![1u8; bytes]).await.unwrap();
            let before = seen.load(Ordering::Relaxed);
            let until = Instant::now() + Duration::from_secs(20);
            while let Ok(Ok(n @ 1..)) = tokio::time::timeout_at(until, viewer_reads.read(&mut buf)).await {
                seen.fetch_add(n, Ordering::Relaxed);
                if seen.load(Ordering::Relaxed) > before + 2 * 1024 * 1024 { break; }
            }
            seen.load(Ordering::Relaxed) - before
        });
        let done = timeout(Duration::from_secs(60), viewer).await;
        let after = done.as_ref().ok().and_then(|r| r.as_ref().ok()).copied().unwrap_or(0);
        tokio::time::sleep(Duration::from_secs(2)).await;
        (done.is_ok(), got.load(Ordering::Relaxed), after)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_large_send_from_a_viewer_that_cannot_read_meanwhile_gets_through() {
        let (finished, host_got, video_after) = large_send_from_the_viewer(115, 230, 10, 13 * 1024 * 1024).await;
        assert!(finished, "the viewer never finished its send");
        assert!(host_got > 8 * 1024 * 1024, "the host got only {} bytes", host_got);
        assert!(video_after > 2 * 1024 * 1024, "video did not come back after the send");
    }

    #[tokio::test]
    async fn writes_fail_once_a_link_is_dead_in_both_directions() {
        let (a, _) = local_socket().await;
        let (gone, gone_addr) = local_socket().await;
        drop(gone);
        let (a, a_link, a_gate) = gate(a, gone_addr, Duration::from_millis(100), conv_of(&key())).await.unwrap();
        let stream = KcpStream::connect_with_socket_conv(&kcp_config(), conv_of(&key()), a, a_link)
            .await
            .unwrap();
        let (reads, mut writes) = split(Moved { stream, gate: a_gate, lease: None }, VIEWER_LINK_STALL);
        let activity = reads.activity();
        let chunk = vec![0u8; 256 * 1024];
        let failed = timeout(Duration::from_secs(120), async {
            while writes.write_all(&chunk).await.is_ok() {}
        })
        .await;
        assert!(failed.is_ok(), "writes to a dead link never failed");
        assert!(activity.idle() >= VIEWER_LINK_STALL);
        assert!(activity.link_ended());
    }

    #[test]
    fn a_pair_whose_moved_session_ended_waits_before_trying_again() {
        assert!(!recently_moved_and_ended("100000001"));
        moved_session_ended("100000001");
        assert!(recently_moved_and_ended("100000001"));
        assert!(!recently_moved_and_ended("100000002"));
    }

    #[tokio::test]
    async fn a_silent_or_wrong_key_peer_gives_no_path() {
        let (a, a_addr) = local_socket().await;
        let (b, b_addr) = local_socket().await;
        let (silent, silent_addr) = local_socket().await;
        let window = Duration::from_millis(700);
        let k = key();
        let other_key = auth::Key([8u8; auth::KEYBYTES]);
        let (from_a, from_b) = tokio::join!(
            check(Some(a), None, vec![b_addr, silent_addr], &k, window, None, None),
            check(Some(b), None, vec![a_addr], &other_key, window, None, None),
        );
        drop(silent);
        assert!(from_a.found.is_none());
        assert!(from_b.found.is_none());
    }
}
