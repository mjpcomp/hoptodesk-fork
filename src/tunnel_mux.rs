use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use hbb_common::{
    bail,
    bytes::{Bytes, BytesMut},
    config::Config,
    message_proto::*,
    protobuf::Message as _,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::{mpsc, Notify},
        task::JoinHandle,
        time::{Duration, Instant, Interval, MissedTickBehavior},
    },
    ResultType, Stream,
};

pub const OPTION_TUNNEL_STREAMS: &str = "tunnel-streams";
pub const OPTION_MAX_OPEN_STREAMS: &str = "tunnel-max-streams";
pub const OPTION_STREAM_IDLE_SECS: &str = "tunnel-stream-idle-secs";

pub const MAX_OPEN_STREAMS: usize = 64;
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(3600);
pub const HALF_CLOSED_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
pub const TUNNEL_IDLE_TIMEOUT: Duration = Duration::from_secs(3600);
pub const MAX_DATA_BYTES: usize = 16 * 1024;
pub const MAX_FRAME_BYTES: usize = MAX_DATA_BYTES + 1024;
pub const STREAM_WINDOW_BYTES: u32 = 512 * 1024;
pub const TARGET_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const PEER_SILENCE_TIMEOUT: Duration = Duration::from_secs(30);
pub const PROBE_AFTER_QUIET: Duration = Duration::from_secs(3);
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_OUTGOING_BACKLOG_FRAMES: usize = 1024;
pub const SEND_STALL_TIMEOUT: Duration = Duration::from_secs(120);
pub const TOO_MANY_STREAMS: &str = "Too many open connections in this tunnel";
pub const IDLE_TUNNEL_ENDED: &str = "auto disconnect";

const WINDOW_UPDATE_BYTES: u32 = STREAM_WINDOW_BYTES / 4;
const OUTGOING_QUEUE_FRAMES: usize = 4;
const TASK_QUEUE_FRAMES: usize = 4;
const TICK: Duration = Duration::from_secs(1);

pub async fn dial_target(address: &str, dial_as: Option<u32>) -> std::io::Result<TcpStream> {
    #[cfg(target_os = "macos")]
    match dial_as {
        Some(uid) => return crate::server::shared_tunnel::dial(uid, address).await,
        None if crate::shared_mac::is_host() && crate::shared_mac::person_at_console().is_some() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "a person signed in after the tunnel opened",
            ));
        }
        None => {}
    }
    let _ = dial_as;
    TcpStream::connect(address).await
}

pub fn enabled() -> bool {
    Config::get_option(OPTION_TUNNEL_STREAMS) != "N"
}

pub const OPTION_UPDATED_ONLY: &str = "tunnel-updated-only";
pub const NOT_SECURE: &str = "Connection not secure";
pub const UPDATE_THIS_APP: &str =
    "Update the app on this computer to use TCP Tunneling with the remote computer.";
pub const UPDATE_REMOTE_APP: &str = "Install or update the app on the remote computer to use this.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotSecure,
    PeerTooOld,
}

impl Refusal {
    pub fn from_host(self) -> &'static str {
        match self {
            Refusal::NotSecure => NOT_SECURE,
            Refusal::PeerTooOld => UPDATE_THIS_APP,
        }
    }

    pub fn from_viewer(self) -> &'static str {
        match self {
            Refusal::NotSecure => NOT_SECURE,
            Refusal::PeerTooOld => UPDATE_REMOTE_APP,
        }
    }
}

pub fn updated_only() -> bool {
    Config::get_option(OPTION_UPDATED_ONLY) == "Y"
}

pub fn refusal(secured: bool, streams: bool, framed: bool) -> Option<Refusal> {
    if !updated_only() {
        return None;
    }
    refusal_for(secured, streams, framed || cfg!(feature = "fips"))
}

fn refusal_for(secured: bool, streams: bool, framed: bool) -> Option<Refusal> {
    if !secured {
        Some(Refusal::NotSecure)
    } else if !streams && !framed {
        Some(Refusal::PeerTooOld)
    } else {
        None
    }
}

#[cfg(not(feature = "fips"))]
const MAX_LEFTOVER_FRAME_BYTES: usize = 64 * 1024;

pub struct LeftoverFrames(#[cfg(not(feature = "fips"))] Option<hbb_common::tcp::Encrypt>);

impl LeftoverFrames {
    pub fn none() -> Self {
        Self(
            #[cfg(not(feature = "fips"))]
            None,
        )
    }

    pub fn from_stream(_stream: &mut Stream) -> Self {
        Self(
            #[cfg(not(feature = "fips"))]
            _stream.take_cipher(),
        )
    }

    pub fn strip(&mut self, data: BytesMut) -> BytesMut {
        #[cfg(not(feature = "fips"))]
        let data = self.strip_sealed(data);
        data
    }

    #[cfg(not(feature = "fips"))]
    fn strip_sealed(&mut self, mut data: BytesMut) -> BytesMut {
        loop {
            let Some(cipher) = self.0.as_mut() else {
                break;
            };
            let Some((head, body)) = sealed_frame_bounds(&data) else {
                self.0 = None;
                break;
            };
            let mut sealed = BytesMut::from(&data[head..head + body]);
            if cipher.dec(&mut sealed).is_err() {
                self.0 = None;
                break;
            }
            hbb_common::log::info!(
                "tunnel dropped a {} byte message that the remote app sent before switching to raw data",
                head + body
            );
            let _ = data.split_to(head + body);
            if data.is_empty() {
                break;
            }
        }
        data
    }
}

#[cfg(not(feature = "fips"))]
fn sealed_frame_bounds(data: &[u8]) -> Option<(usize, usize)> {
    let head = (*data.first()? & 0x3) as usize + 1;
    if data.len() < head {
        return None;
    }
    let body = data[..head]
        .iter()
        .enumerate()
        .fold(0usize, |n, (i, byte)| n | (*byte as usize) << (8 * i))
        >> 2;
    let sealed_min = hbb_common::sodiumoxide::crypto::secretbox::MACBYTES + 1;
    if body < sealed_min || body > MAX_LEFTOVER_FRAME_BYTES || data.len() < head + body {
        return None;
    }
    Some((head, body))
}

pub fn settle(stream: &mut Stream, framed: bool) {
    if framed {
        stream.set_max_packet_length(MAX_FRAME_BYTES);
        stream.set_sealed_only();
    } else {
        stream.set_raw();
    }
}

pub async fn forward_data(stream: &mut Stream, data: Bytes, framed: bool) -> ResultType<()> {
    if !framed {
        return stream.send_bytes(data).await;
    }
    for chunk in data.chunks(MAX_DATA_BYTES) {
        stream.send_raw(chunk.to_vec()).await?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_open_streams: usize,
    pub stream_idle: Duration,
    pub tunnel_idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_open_streams: MAX_OPEN_STREAMS,
            stream_idle: STREAM_IDLE_TIMEOUT,
            tunnel_idle: TUNNEL_IDLE_TIMEOUT,
        }
    }
}

impl Limits {
    pub fn from_options() -> Self {
        Self::lowered_by(
            &Config::get_option(OPTION_MAX_OPEN_STREAMS),
            &Config::get_option(OPTION_STREAM_IDLE_SECS),
        )
    }

    fn lowered_by(max_open_streams: &str, stream_idle_secs: &str) -> Self {
        let mut limits = Self::default();
        if let Ok(n) = max_open_streams.trim().parse::<usize>() {
            limits.max_open_streams = n.clamp(1, MAX_OPEN_STREAMS);
        }
        if let Ok(secs) = stream_idle_secs.trim().parse::<u64>() {
            limits.stream_idle = Duration::from_secs(secs.max(1)).min(STREAM_IDLE_TIMEOUT);
        }
        limits
    }
}

pub enum Role {
    Viewer,
    Host { target: String, target_label: String, dial_as: Option<u32> },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    StreamFailed(String),
    StreamOpened,
}

enum Source {
    Accepted(TcpStream),
    Target { address: String, label: String, dial_as: Option<u32> },
}

enum ToSocket {
    Data(Bytes),
    End,
}

enum FromTask {
    Opened(u32),
    Data(u32, Vec<u8>),
    End(u32),
    Written(u32, u32),
    WriterDone(u32),
    Failed(u32, String),
}

struct Credit {
    available: Mutex<u32>,
    changed: Notify,
}

impl Credit {
    fn new(bytes: u32) -> Self {
        Self {
            available: Mutex::new(bytes),
            changed: Notify::new(),
        }
    }

    async fn wait(&self) -> usize {
        loop {
            let available = *self.available.lock().unwrap();
            if available > 0 {
                return available as usize;
            }
            self.changed.notified().await;
        }
    }

    fn spend(&self, bytes: usize) {
        let mut available = self.available.lock().unwrap();
        *available = available.saturating_sub(bytes as u32);
    }

    fn add(&self, bytes: u32) -> bool {
        let mut available = self.available.lock().unwrap();
        match available.checked_add(bytes) {
            Some(total) if total <= STREAM_WINDOW_BYTES => {
                *available = total;
                drop(available);
                self.changed.notify_one();
                true
            }
            _ => false,
        }
    }
}

struct OpenStream {
    to_socket: mpsc::UnboundedSender<ToSocket>,
    send_credit: Arc<Credit>,
    receive_budget: u32,
    written_unreported: u32,
    last_active: Instant,
    local_ended: bool,
    peer_ended: bool,
    writer_done: bool,
    task: JoinHandle<()>,
}

pub struct Tunnel {
    role: Role,
    limits: Limits,
    streams: HashMap<u32, OpenStream>,
    last_id: u32,
    outgoing: VecDeque<Vec<u8>>,
    frames_queued: u64,
    frames_sent_at_last_tick: u64,
    last_send_progress: Instant,
    from_tasks_tx: mpsc::Sender<FromTask>,
    from_tasks_rx: mpsc::Receiver<FromTask>,
    ticker: Interval,
    last_received: Instant,
    last_keepalive: Instant,
    last_stream_change: Instant,
    probe_deadline: Option<Instant>,
    events: VecDeque<Event>,
    closed_by_peer: bool,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        for open in self.streams.values() {
            open.task.abort();
        }
    }
}

impl Tunnel {
    pub fn new(role: Role, limits: Limits) -> Self {
        let (from_tasks_tx, from_tasks_rx) = mpsc::channel(TASK_QUEUE_FRAMES);
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let now = Instant::now();
        Self {
            role,
            limits,
            streams: HashMap::new(),
            last_id: 0,
            outgoing: VecDeque::new(),
            frames_queued: 0,
            frames_sent_at_last_tick: 0,
            last_send_progress: now,
            from_tasks_tx,
            from_tasks_rx,
            ticker,
            last_received: now,
            last_keepalive: now,
            last_stream_change: now,
            probe_deadline: None,
            events: VecDeque::new(),
            closed_by_peer: false,
        }
    }

    pub fn open_streams(&self) -> usize {
        self.streams.len()
    }

    pub fn closed_by_peer(&self) -> bool {
        self.closed_by_peer
    }

    pub async fn next(&mut self, stream: &mut Stream) -> ResultType<Event> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            tokio::select! {
                received = stream.next_while_sending(&mut self.outgoing) => match received {
                    Some(Ok(bytes)) => self.on_frame(&bytes)?,
                    Some(Err(err)) => bail!("Connection closed: {}", err),
                    None => bail!("Connection lost"),
                },
                Some(from_task) = self.from_tasks_rx.recv(), if self.outgoing.len() < OUTGOING_QUEUE_FRAMES => {
                    self.on_task(from_task);
                }
                _ = self.ticker.tick() => self.on_tick()?,
            }
        }
    }

    pub fn open(&mut self, socket: TcpStream, early_data: Vec<u8>) {
        if self.streams.len() >= self.limits.max_open_streams {
            self.events
                .push_back(Event::StreamFailed(TOO_MANY_STREAMS.to_owned()));
            return;
        }
        let now = Instant::now();
        if self.probe_deadline.is_none()
            && now.duration_since(self.last_received) >= PROBE_AFTER_QUIET
        {
            self.probe_deadline = Some(now + PROBE_TIMEOUT);
            let mut probe = Message::new();
            probe.set_test_delay(TestDelay {
                from_client: true,
                ..Default::default()
            });
            self.queue(probe);
        }
        let id = self.unused_id();
        self.queue_stream_frame(id, tunnel_stream::Union::Open(TunnelOpen::new()));
        self.start_stream(id, Source::Accepted(socket), early_data);
    }

    fn unused_id(&mut self) -> u32 {
        loop {
            self.last_id = self.last_id.wrapping_add(1);
            if self.last_id != 0 && !self.streams.contains_key(&self.last_id) {
                return self.last_id;
            }
        }
    }

    fn start_stream(&mut self, id: u32, source: Source, early_data: Vec<u8>) {
        let (to_socket, from_tunnel) = mpsc::unbounded_channel();
        let send_credit = Arc::new(Credit::new(STREAM_WINDOW_BYTES));
        let task = tokio::spawn(run_stream(
            id,
            source,
            early_data,
            send_credit.clone(),
            from_tunnel,
            self.from_tasks_tx.clone(),
        ));
        let now = Instant::now();
        self.streams.insert(
            id,
            OpenStream {
                to_socket,
                send_credit,
                receive_budget: STREAM_WINDOW_BYTES,
                written_unreported: 0,
                last_active: now,
                local_ended: false,
                peer_ended: false,
                writer_done: false,
                task,
            },
        );
        self.last_stream_change = now;
    }

    fn queue(&mut self, message: Message) {
        if let Ok(bytes) = message.write_to_bytes() {
            self.outgoing.push_back(bytes);
            self.frames_queued += 1;
        }
    }

    fn queue_stream_frame(&mut self, id: u32, union: tunnel_stream::Union) {
        let mut message = Message::new();
        message.set_tunnel_stream(TunnelStream {
            id,
            union: Some(union),
            ..Default::default()
        });
        self.queue(message);
    }

    fn queue_close(&mut self, id: u32, error: &str) {
        self.queue_stream_frame(
            id,
            tunnel_stream::Union::Close(TunnelClose {
                error: error.to_owned(),
                ..Default::default()
            }),
        );
    }

    fn reset(&mut self, id: u32) -> bool {
        match self.streams.remove(&id) {
            Some(open) => {
                open.task.abort();
                self.last_stream_change = Instant::now();
                true
            }
            None => false,
        }
    }

    fn forget_if_finished(&mut self, id: u32) {
        let finished = self
            .streams
            .get(&id)
            .is_some_and(|open| open.local_ended && open.writer_done);
        if finished {
            self.streams.remove(&id);
            self.last_stream_change = Instant::now();
        }
    }

    fn is_host(&self) -> bool {
        matches!(self.role, Role::Host { .. })
    }

    fn on_frame(&mut self, bytes: &[u8]) -> ResultType<()> {
        self.last_received = Instant::now();
        self.probe_deadline = None;
        self.on_message(Message::parse_from_bytes(bytes)?)?;
        if self.outgoing.len() > MAX_OUTGOING_BACKLOG_FRAMES {
            bail!("Tunnel protocol error: the peer sends but does not read");
        }
        Ok(())
    }

    fn on_message(&mut self, message: Message) -> ResultType<()> {
        match message.union {
            Some(message::Union::TunnelStream(frame)) => self.on_stream_frame(frame),
            Some(message::Union::TestDelay(test_delay)) => {
                if test_delay.from_client == self.is_host() {
                    let mut echo = Message::new();
                    echo.set_test_delay(test_delay);
                    self.queue(echo);
                }
                Ok(())
            }
            Some(message::Union::Misc(misc)) => match misc.union {
                Some(misc::Union::CloseReason(reason)) => {
                    self.closed_by_peer = true;
                    bail!("{}", reason)
                }
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    fn on_stream_frame(&mut self, frame: TunnelStream) -> ResultType<()> {
        let id = frame.id;
        match frame.union {
            Some(tunnel_stream::Union::Open(_)) => self.on_open(id),
            Some(tunnel_stream::Union::Data(data)) => self.on_data(id, data),
            Some(tunnel_stream::Union::Window(bytes)) => self.on_window(id, bytes),
            Some(tunnel_stream::Union::End(_)) => self.on_end(id),
            Some(tunnel_stream::Union::Opened(_)) => {
                if self.is_host() {
                    bail!("Tunnel protocol error: opened from the viewer");
                }
                if self.streams.contains_key(&id) {
                    self.events.push_back(Event::StreamOpened);
                }
                Ok(())
            }
            Some(tunnel_stream::Union::Close(close)) => {
                if self.reset(id) && !close.error.is_empty() && !self.is_host() {
                    self.events.push_back(Event::StreamFailed(close.error));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn on_open(&mut self, id: u32) -> ResultType<()> {
        let source = match &self.role {
            Role::Host {
                target,
                target_label,
                dial_as,
            } => Source::Target {
                address: target.clone(),
                label: target_label.clone(),
                dial_as: *dial_as,
            },
            Role::Viewer => bail!("Tunnel protocol error: open from the host"),
        };
        if id == 0 || self.streams.contains_key(&id) {
            bail!("Tunnel protocol error: stream id in use");
        }
        if self.streams.len() >= self.limits.max_open_streams {
            self.queue_close(id, TOO_MANY_STREAMS);
            return Ok(());
        }
        self.start_stream(id, source, Vec::new());
        Ok(())
    }

    fn on_data(&mut self, id: u32, data: Bytes) -> ResultType<()> {
        if data.len() > MAX_DATA_BYTES {
            bail!("Tunnel protocol error: data message too large");
        }
        let Some(open) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if open.peer_ended {
            bail!("Tunnel protocol error: data after end");
        }
        let len = data.len() as u32;
        if len > open.receive_budget {
            bail!("Tunnel protocol error: flow control window exceeded");
        }
        open.receive_budget -= len;
        open.last_active = Instant::now();
        open.to_socket.send(ToSocket::Data(data)).ok();
        Ok(())
    }

    fn on_window(&mut self, id: u32, bytes: u32) -> ResultType<()> {
        let Some(open) = self.streams.get(&id) else {
            return Ok(());
        };
        if !open.send_credit.add(bytes) {
            bail!("Tunnel protocol error: flow control window overflow");
        }
        Ok(())
    }

    fn on_end(&mut self, id: u32) -> ResultType<()> {
        if let Some(open) = self.streams.get_mut(&id) {
            if !open.peer_ended {
                open.peer_ended = true;
                open.last_active = Instant::now();
                open.to_socket.send(ToSocket::End).ok();
            }
        }
        Ok(())
    }

    fn on_task(&mut self, from_task: FromTask) {
        match from_task {
            FromTask::Opened(id) => {
                if self.streams.contains_key(&id) {
                    self.queue_stream_frame(id, tunnel_stream::Union::Opened(true));
                }
            }
            FromTask::Data(id, data) => {
                if let Some(open) = self.streams.get_mut(&id) {
                    open.last_active = Instant::now();
                    self.queue_stream_frame(id, tunnel_stream::Union::Data(data.into()));
                }
            }
            FromTask::End(id) => {
                if let Some(open) = self.streams.get_mut(&id) {
                    open.local_ended = true;
                    open.last_active = Instant::now();
                    self.queue_stream_frame(id, tunnel_stream::Union::End(true));
                    self.forget_if_finished(id);
                }
            }
            FromTask::Written(id, bytes) => {
                let Some(open) = self.streams.get_mut(&id) else {
                    return;
                };
                open.last_active = Instant::now();
                open.written_unreported += bytes;
                if open.written_unreported >= WINDOW_UPDATE_BYTES {
                    let credit = open.written_unreported;
                    open.written_unreported = 0;
                    open.receive_budget += credit;
                    self.queue_stream_frame(id, tunnel_stream::Union::Window(credit));
                }
            }
            FromTask::WriterDone(id) => {
                if let Some(open) = self.streams.get_mut(&id) {
                    open.writer_done = true;
                    self.forget_if_finished(id);
                }
            }
            FromTask::Failed(id, error) => {
                if self.reset(id) {
                    self.queue_close(id, &error);
                }
            }
        }
    }

    fn on_tick(&mut self) -> ResultType<()> {
        let now = Instant::now();
        if now.duration_since(self.last_received) >= PEER_SILENCE_TIMEOUT
            || self.probe_deadline.is_some_and(|deadline| now >= deadline)
        {
            bail!("Timeout");
        }
        let frames_sent = self.frames_queued - self.outgoing.len() as u64;
        if self.outgoing.is_empty() || frames_sent != self.frames_sent_at_last_tick {
            self.frames_sent_at_last_tick = frames_sent;
            self.last_send_progress = now;
        } else if now.duration_since(self.last_send_progress) >= SEND_STALL_TIMEOUT {
            bail!("Timeout");
        }
        if self.is_host() && now.duration_since(self.last_keepalive) >= KEEPALIVE_INTERVAL {
            self.last_keepalive = now;
            let mut keepalive = Message::new();
            keepalive.set_test_delay(TestDelay::new());
            self.queue(keepalive);
        }
        let stream_idle = self.limits.stream_idle;
        let idle: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, open)| {
                let allowed = if open.local_ended || open.peer_ended {
                    stream_idle.min(HALF_CLOSED_IDLE_TIMEOUT)
                } else {
                    stream_idle
                };
                now.duration_since(open.last_active) >= allowed
            })
            .map(|(id, _)| *id)
            .collect();
        for id in idle {
            self.reset(id);
            self.queue_close(id, "");
        }
        if self.streams.is_empty()
            && now.duration_since(self.last_stream_change) >= self.limits.tunnel_idle
        {
            bail!(IDLE_TUNNEL_ENDED);
        }
        Ok(())
    }
}

async fn run_stream(
    id: u32,
    source: Source,
    early_data: Vec<u8>,
    send_credit: Arc<Credit>,
    mut from_tunnel: mpsc::UnboundedReceiver<ToSocket>,
    to_tunnel: mpsc::Sender<FromTask>,
) {
    let socket = match source {
        Source::Accepted(socket) => socket,
        Source::Target { address, label, dial_as } => {
            match tokio::time::timeout(TARGET_CONNECT_TIMEOUT, dial_target(&address, dial_as)).await {
                Ok(Ok(socket)) => {
                    if to_tunnel.send(FromTask::Opened(id)).await.is_err() {
                        return;
                    }
                    socket
                }
                _ => {
                    let error = format!(
                        "Could not connect to {}. Make sure the service is running on that port.",
                        label
                    );
                    to_tunnel.send(FromTask::Failed(id, error)).await.ok();
                    return;
                }
            }
        }
    };
    socket.set_nodelay(true).ok();
    let (mut read_half, mut write_half) = socket.into_split();

    let reads = async {
        let mut sent = 0;
        while sent < early_data.len() {
            let len = send_credit
                .wait()
                .await
                .min(MAX_DATA_BYTES)
                .min(early_data.len() - sent);
            send_credit.spend(len);
            let chunk = early_data[sent..sent + len].to_vec();
            if to_tunnel.send(FromTask::Data(id, chunk)).await.is_err() {
                return;
            }
            sent += len;
        }
        let mut buffer = vec![0u8; MAX_DATA_BYTES];
        loop {
            let allowed = send_credit.wait().await.min(MAX_DATA_BYTES);
            match read_half.read(&mut buffer[..allowed]).await {
                Ok(0) => {
                    to_tunnel.send(FromTask::End(id)).await.ok();
                    return;
                }
                Ok(len) => {
                    send_credit.spend(len);
                    let chunk = buffer[..len].to_vec();
                    if to_tunnel.send(FromTask::Data(id, chunk)).await.is_err() {
                        return;
                    }
                }
                Err(_) => {
                    to_tunnel
                        .send(FromTask::Failed(id, String::new()))
                        .await
                        .ok();
                    return;
                }
            }
        }
    };

    let writes = async {
        while let Some(to_socket) = from_tunnel.recv().await {
            match to_socket {
                ToSocket::Data(data) => {
                    if write_half.write_all(&data).await.is_err() {
                        to_tunnel
                            .send(FromTask::Failed(id, String::new()))
                            .await
                            .ok();
                        return;
                    }
                    let written = FromTask::Written(id, data.len() as u32);
                    if to_tunnel.send(written).await.is_err() {
                        return;
                    }
                }
                ToSocket::End => {
                    write_half.shutdown().await.ok();
                    to_tunnel.send(FromTask::WriterDone(id)).await.ok();
                    return;
                }
            }
        }
    };

    tokio::join!(reads, writes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{
        futures::future::join_all,
        tokio::{
            io::{AsyncRead, AsyncWrite, DuplexStream},
            net::TcpListener,
        },
    };
    use std::net::SocketAddr;

    const FLOOD_BYTES: usize = 6 * 1024 * 1024;
    const PATIENCE: Duration = Duration::from_secs(20);

    fn secured(viewer_end: DuplexStream, host_end: DuplexStream) -> (Stream, Stream) {
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mut viewer = Stream::from(viewer_end, addr);
        let mut host = Stream::from(host_end, addr);
        #[cfg(not(feature = "fips"))]
        {
            use hbb_common::sodiumoxide::crypto::secretbox::Key;
            viewer.set_key(Key([1u8; 32]), Key([2u8; 32]));
            host.set_key(Key([2u8; 32]), Key([1u8; 32]));
        }
        (viewer, host)
    }

    fn pipe(buffer_bytes: usize) -> (Stream, Stream) {
        let (one, two) = tokio::io::duplex(buffer_bytes);
        let (mut viewer, mut host) = secured(one, two);
        viewer.set_max_packet_length(MAX_FRAME_BYTES);
        host.set_max_packet_length(MAX_FRAME_BYTES);
        (viewer, host)
    }

    fn serve_target(listener: TcpListener) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut mode = [0u8; 1];
                    if socket.read_exact(&mut mode).await.is_err() {
                        return;
                    }
                    match mode[0] {
                        b'E' => {
                            let (mut reader, mut writer) = socket.split();
                            tokio::io::copy(&mut reader, &mut writer).await.ok();
                        }
                        b'F' => {
                            let chunk = vec![7u8; 64 * 1024];
                            for _ in 0..FLOOD_BYTES / chunk.len() {
                                if socket.write_all(&chunk).await.is_err() {
                                    return;
                                }
                            }
                        }
                        b'H' => {
                            let mut all = Vec::new();
                            socket.read_to_end(&mut all).await.ok();
                            let reply = format!("total={}", all.len());
                            socket.write_all(reply.as_bytes()).await.ok();
                        }
                        _ => tokio::time::sleep(Duration::from_secs(600)).await,
                    }
                });
            }
        })
    }

    async fn target() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        serve_target(listener);
        addr
    }

    struct Rig {
        local: SocketAddr,
        events: mpsc::UnboundedReceiver<Event>,
        viewer: JoinHandle<String>,
        host: JoinHandle<String>,
    }

    async fn rig(target: SocketAddr, host_limits: Limits, pipe_bytes: usize) -> Rig {
        let (mut viewer_stream, mut host_stream) = pipe(pipe_bytes);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        let (events_tx, events) = mpsc::unbounded_channel();
        let host = tokio::spawn(async move {
            let role = Role::Host {
                target: target.to_string(),
                target_label: target.to_string(),
                dial_as: None,
            };
            let mut tunnel = Tunnel::new(role, host_limits);
            loop {
                if let Err(err) = tunnel.next(&mut host_stream).await {
                    return err.to_string();
                }
            }
        });
        let viewer = tokio::spawn(async move {
            let mut tunnel = Tunnel::new(Role::Viewer, Limits::default());
            loop {
                tokio::select! {
                    Ok((socket, _)) = listener.accept() => tunnel.open(socket, Vec::new()),
                    event = tunnel.next(&mut viewer_stream) => match event {
                        Ok(event) => {
                            events_tx.send(event).ok();
                        }
                        Err(err) => return err.to_string(),
                    },
                }
            }
        });
        Rig {
            local,
            events,
            viewer,
            host,
        }
    }

    async fn app(rig: &Rig, mode: u8) -> TcpStream {
        let mut socket = TcpStream::connect(rig.local).await.unwrap();
        socket.write_all(&[mode]).await.unwrap();
        socket
    }

    fn pattern(seed: u8, len: usize) -> Vec<u8> {
        (0..len).map(|n| (n as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    async fn echo(socket: TcpStream, payload: Vec<u8>) -> TcpStream {
        let (mut reader, mut writer) = socket.into_split();
        let sent = payload.clone();
        let writing = tokio::spawn(async move {
            writer.write_all(&sent).await.unwrap();
            writer
        });
        let mut back = vec![0u8; payload.len()];
        reader.read_exact(&mut back).await.unwrap();
        assert!(back == payload, "echo differs from what was sent");
        reader.reunite(writing.await.unwrap()).unwrap()
    }

    async fn closed_by_tunnel(socket: &mut TcpStream) -> bool {
        let mut rest = Vec::new();
        matches!(
            tokio::time::timeout(PATIENCE, socket.read_to_end(&mut rest)).await,
            Ok(_)
        )
    }

    fn stream_frame(id: u32, union: tunnel_stream::Union) -> TunnelStream {
        TunnelStream {
            id,
            union: Some(union),
            ..Default::default()
        }
    }

    fn unreachable_host() -> Tunnel {
        let role = Role::Host {
            target: "127.0.0.1:9".to_owned(),
            target_label: "127.0.0.1:9".to_owned(),
            dial_as: None,
        };
        Tunnel::new(role, Limits::default())
    }

    #[tokio::test]
    async fn ten_connections_share_one_tunnel() {
        let rig = rig(target().await, Limits::default(), 64 * 1024).await;
        let rig_ref = &rig;
        let apps = (0..10u8).map(|seed| async move {
            let socket = app(rig_ref, b'E').await;
            echo(socket, pattern(seed, 300_000 + seed as usize)).await;
        });
        tokio::time::timeout(PATIENCE, join_all(apps))
            .await
            .expect("ten streams did not finish");
        assert!(!rig.viewer.is_finished());
        assert!(!rig.host.is_finished());
    }

    #[tokio::test]
    async fn a_closed_target_fails_that_stream_and_the_tunnel_stays() {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = reserved.local_addr().unwrap();
        drop(reserved);
        let mut rig = rig(target, Limits::default(), 64 * 1024).await;

        let mut refused = app(&rig, b'E').await;
        assert!(closed_by_tunnel(&mut refused).await);
        let event = tokio::time::timeout(PATIENCE, rig.events.recv()).await.unwrap();
        match event {
            Some(Event::StreamFailed(error)) => assert!(error.starts_with("Could not connect to")),
            other => panic!("unexpected event {:?}", other),
        }

        serve_target(TcpListener::bind(target).await.unwrap());
        let socket = app(&rig, b'E').await;
        tokio::time::timeout(PATIENCE, echo(socket, pattern(3, 50_000)))
            .await
            .expect("tunnel did not survive the failed stream");
        assert_eq!(rig.events.recv().await, Some(Event::StreamOpened));
    }

    #[tokio::test]
    async fn the_stream_cap_refuses_one_more_and_frees_up_again() {
        let limits = Limits {
            max_open_streams: 2,
            ..Default::default()
        };
        let mut rig = rig(target().await, limits, 64 * 1024).await;
        let first = echo(app(&rig, b'E').await, pattern(1, 1000)).await;
        let second = echo(app(&rig, b'E').await, pattern(2, 1000)).await;
        while let Ok(event) = rig.events.try_recv() {
            assert_eq!(event, Event::StreamOpened);
        }

        let mut third = app(&rig, b'E').await;
        assert!(closed_by_tunnel(&mut third).await);
        let event = tokio::time::timeout(PATIENCE, rig.events.recv()).await.unwrap();
        assert_eq!(event, Some(Event::StreamFailed(TOO_MANY_STREAMS.to_owned())));

        let first = echo(first, pattern(4, 1000)).await;
        echo(second, pattern(5, 1000)).await;

        drop(first);
        let reopened = async {
            loop {
                let mut socket = app(&rig, b'E').await;
                socket.write_all(b"ping").await.unwrap();
                let mut back = [0u8; 4];
                if socket.read_exact(&mut back).await.is_ok() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(PATIENCE, reopened)
            .await
            .expect("the freed slot was not usable");
    }

    #[tokio::test]
    async fn an_idle_stream_is_closed_and_the_tunnel_stays() {
        let limits = Limits {
            stream_idle: Duration::from_millis(300),
            ..Default::default()
        };
        let rig = rig(target().await, limits, 64 * 1024).await;
        let mut idle = echo(app(&rig, b'E').await, pattern(1, 1000)).await;
        assert!(closed_by_tunnel(&mut idle).await);
        let socket = app(&rig, b'E').await;
        tokio::time::timeout(PATIENCE, echo(socket, pattern(2, 1000)))
            .await
            .expect("tunnel did not survive the idle close");
        assert!(!rig.host.is_finished());
    }

    #[tokio::test]
    async fn a_half_closed_request_still_gets_its_reply() {
        let rig = rig(target().await, Limits::default(), 64 * 1024).await;
        let mut socket = app(&rig, b'H').await;
        socket.write_all(&pattern(9, 700_000)).await.unwrap();
        socket.shutdown().await.unwrap();
        let mut reply = Vec::new();
        tokio::time::timeout(PATIENCE, socket.read_to_end(&mut reply))
            .await
            .expect("no reply after the half close")
            .unwrap();
        assert_eq!(reply, b"total=700000");
    }

    #[tokio::test]
    async fn bulk_data_both_ways_through_a_tiny_pipe_does_not_stall() {
        let rig = rig(target().await, Limits::default(), 512).await;
        let rig_ref = &rig;
        let apps = (0..3u8).map(|seed| async move {
            echo(app(rig_ref, b'E').await, pattern(seed, 2 * 1024 * 1024)).await;
        });
        tokio::time::timeout(Duration::from_secs(60), join_all(apps))
            .await
            .expect("the two sides blocked each other");
    }

    #[tokio::test]
    async fn a_reader_that_stops_does_not_hold_up_other_streams() {
        let rig = rig(target().await, Limits::default(), 64 * 1024).await;
        let mut stalled = app(&rig, b'F').await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        let socket = app(&rig, b'E').await;
        tokio::time::timeout(PATIENCE, echo(socket, pattern(6, 400_000)))
            .await
            .expect("a stalled stream blocked another stream");

        let mut flood = Vec::new();
        tokio::time::timeout(PATIENCE, stalled.read_to_end(&mut flood))
            .await
            .expect("the stalled stream did not resume")
            .unwrap();
        assert_eq!(flood.len(), FLOOD_BYTES);
        assert!(flood.iter().all(|byte| *byte == 7));
    }

    #[tokio::test]
    async fn the_host_end_closing_the_tunnel_closes_every_stream() {
        let rig = rig(target().await, Limits::default(), 64 * 1024).await;
        let mut one = echo(app(&rig, b'E').await, pattern(1, 1000)).await;
        let mut two = echo(app(&rig, b'E').await, pattern(2, 1000)).await;
        rig.host.abort();
        assert!(closed_by_tunnel(&mut one).await);
        assert!(closed_by_tunnel(&mut two).await);
        let ended = tokio::time::timeout(PATIENCE, rig.viewer).await.unwrap().unwrap();
        assert_eq!(ended, "Connection lost");
    }

    #[tokio::test]
    async fn a_viewer_refuses_an_open_from_the_host() {
        let mut viewer = Tunnel::new(Role::Viewer, Limits::default());
        let open = stream_frame(1, tunnel_stream::Union::Open(TunnelOpen::new()));
        assert!(viewer.on_stream_frame(open).is_err());
    }

    #[tokio::test]
    async fn a_host_refuses_a_stream_id_that_is_in_use() {
        let mut host = unreachable_host();
        let open = || stream_frame(1, tunnel_stream::Union::Open(TunnelOpen::new()));
        assert!(host.on_stream_frame(open()).is_ok());
        assert!(host.on_stream_frame(open()).is_err());
    }

    #[tokio::test]
    async fn data_over_the_size_cap_ends_the_tunnel() {
        let mut host = unreachable_host();
        let open = stream_frame(1, tunnel_stream::Union::Open(TunnelOpen::new()));
        host.on_stream_frame(open).unwrap();
        let fits = vec![0u8; MAX_DATA_BYTES];
        let too_big = vec![0u8; MAX_DATA_BYTES + 1];
        assert!(host
            .on_stream_frame(stream_frame(1, tunnel_stream::Union::Data(fits.into())))
            .is_ok());
        assert!(host
            .on_stream_frame(stream_frame(1, tunnel_stream::Union::Data(too_big.into())))
            .is_err());
    }

    #[tokio::test]
    async fn data_past_the_window_ends_the_tunnel() {
        let mut host = unreachable_host();
        let open = stream_frame(1, tunnel_stream::Union::Open(TunnelOpen::new()));
        host.on_stream_frame(open).unwrap();
        let chunk = || stream_frame(1, tunnel_stream::Union::Data(vec![0u8; MAX_DATA_BYTES].into()));
        for _ in 0..STREAM_WINDOW_BYTES as usize / MAX_DATA_BYTES {
            assert!(host.on_stream_frame(chunk()).is_ok());
        }
        assert!(host.on_stream_frame(chunk()).is_err());
    }

    #[tokio::test]
    async fn credit_past_the_window_ends_the_tunnel() {
        let mut host = unreachable_host();
        let open = stream_frame(1, tunnel_stream::Union::Open(TunnelOpen::new()));
        host.on_stream_frame(open).unwrap();
        assert!(host
            .on_stream_frame(stream_frame(1, tunnel_stream::Union::Window(1)))
            .is_err());
    }

    #[tokio::test]
    async fn frames_for_a_stream_that_is_gone_are_dropped() {
        let mut host = unreachable_host();
        let frames = [
            tunnel_stream::Union::Data(vec![1u8; 10].into()),
            tunnel_stream::Union::Window(10),
            tunnel_stream::Union::End(true),
            tunnel_stream::Union::Close(TunnelClose::new()),
        ];
        for union in frames {
            assert!(host.on_stream_frame(stream_frame(77, union)).is_ok());
        }
        assert_eq!(host.open_streams(), 0);
        assert!(host.outgoing.is_empty());
    }

    #[tokio::test]
    async fn a_silent_peer_ends_the_tunnel() {
        let mut host = unreachable_host();
        assert!(host.on_tick().is_ok());
        host.last_received = Instant::now() - PEER_SILENCE_TIMEOUT;
        assert_eq!(host.on_tick().unwrap_err().to_string(), "Timeout");
    }

    #[tokio::test]
    async fn a_tunnel_with_no_streams_for_too_long_ends() {
        let limits = Limits {
            tunnel_idle: Duration::from_secs(5),
            ..Default::default()
        };
        let mut viewer = Tunnel::new(Role::Viewer, limits);
        assert!(viewer.on_tick().is_ok());
        viewer.last_stream_change = Instant::now() - Duration::from_secs(5);
        assert_eq!(viewer.on_tick().unwrap_err().to_string(), IDLE_TUNNEL_ENDED);
    }

    #[tokio::test]
    async fn only_the_host_sends_keepalives_and_only_the_viewer_echoes_them() {
        let mut host = unreachable_host();
        host.last_keepalive = Instant::now() - KEEPALIVE_INTERVAL;
        host.on_tick().unwrap();
        assert_eq!(host.outgoing.len(), 1);
        let keepalive = host.outgoing.pop_front().unwrap();

        let mut viewer = Tunnel::new(Role::Viewer, Limits::default());
        viewer.last_keepalive = Instant::now() - KEEPALIVE_INTERVAL;
        viewer.on_tick().unwrap();
        assert!(viewer.outgoing.is_empty());
        viewer.on_frame(&keepalive).unwrap();
        assert_eq!(viewer.outgoing.len(), 1);
        let echo = viewer.outgoing.pop_front().unwrap();

        host.on_frame(&echo).unwrap();
        assert!(host.outgoing.is_empty());
    }

    #[tokio::test]
    async fn a_close_reason_from_the_peer_ends_the_tunnel_with_that_text() {
        let mut viewer = Tunnel::new(Role::Viewer, Limits::default());
        let mut misc = Misc::new();
        misc.set_close_reason("The remote partner has closed the session.".to_owned());
        let mut message = Message::new();
        message.set_misc(misc);
        let ended = viewer.on_frame(&message.write_to_bytes().unwrap()).unwrap_err();
        assert_eq!(ended.to_string(), "The remote partner has closed the session.");
        assert!(viewer.closed_by_peer());
    }

    #[tokio::test]
    async fn a_peer_that_sends_but_never_reads_ends_the_tunnel() {
        let mut host = unreachable_host();
        let mut probe = Message::new();
        probe.set_test_delay(TestDelay {
            from_client: true,
            ..Default::default()
        });
        let probe = probe.write_to_bytes().unwrap();
        for _ in 0..MAX_OUTGOING_BACKLOG_FRAMES {
            assert!(host.on_frame(&probe).is_ok());
        }
        assert!(host.on_frame(&probe).is_err());
    }

    #[tokio::test]
    async fn a_half_closed_stream_gets_the_short_idle_limit() {
        let mut host = unreachable_host();
        let open = stream_frame(1, tunnel_stream::Union::Open(TunnelOpen::new()));
        host.on_stream_frame(open).unwrap();
        let quiet_since = Instant::now() - HALF_CLOSED_IDLE_TIMEOUT;
        host.streams.get_mut(&1).unwrap().last_active = quiet_since;
        host.on_tick().unwrap();
        assert_eq!(host.open_streams(), 1);

        host.on_stream_frame(stream_frame(1, tunnel_stream::Union::End(true)))
            .unwrap();
        host.streams.get_mut(&1).unwrap().last_active = quiet_since;
        host.on_tick().unwrap();
        assert_eq!(host.open_streams(), 0);
    }

    #[tokio::test]
    async fn a_new_stream_after_a_quiet_spell_probes_the_peer() {
        let mut viewer = Tunnel::new(Role::Viewer, Limits::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (socket, _) = listener.accept().await.unwrap();

        viewer.last_received = Instant::now() - PROBE_AFTER_QUIET;
        viewer.open(socket, Vec::new());
        assert_eq!(viewer.outgoing.len(), 2);
        assert!(viewer.on_tick().is_ok());

        viewer.probe_deadline = Some(Instant::now());
        viewer.last_received = Instant::now();
        assert_eq!(viewer.on_tick().unwrap_err().to_string(), "Timeout");

        let mut answered = Tunnel::new(Role::Viewer, Limits::default());
        answered.probe_deadline = Some(Instant::now());
        let mut keepalive = Message::new();
        keepalive.set_test_delay(TestDelay::new());
        answered.on_frame(&keepalive.write_to_bytes().unwrap()).unwrap();
        assert!(answered.on_tick().is_ok());
        drop(app);
    }

    #[tokio::test]
    async fn a_host_refuses_an_opened_frame_from_the_viewer() {
        let mut host = unreachable_host();
        let opened = stream_frame(1, tunnel_stream::Union::Opened(true));
        assert!(host.on_stream_frame(opened).is_err());
    }

    #[test]
    fn options_can_only_lower_the_limits() {
        let limits = Limits::lowered_by("10", "5");
        assert_eq!(limits.max_open_streams, 10);
        assert_eq!(limits.stream_idle, Duration::from_secs(5));
        let limits = Limits::lowered_by("9999", "999999");
        assert_eq!(limits.max_open_streams, MAX_OPEN_STREAMS);
        assert_eq!(limits.stream_idle, STREAM_IDLE_TIMEOUT);
        let limits = Limits::lowered_by("0", "0");
        assert_eq!(limits.max_open_streams, 1);
        assert_eq!(limits.stream_idle, Duration::from_secs(1));
        let limits = Limits::lowered_by("", "many");
        assert_eq!(limits.max_open_streams, MAX_OPEN_STREAMS);
        assert_eq!(limits.stream_idle, STREAM_IDLE_TIMEOUT);
    }

    const TO_HOST: &[u8] = b"marker from the viewer side 0123456789";
    const TO_VIEWER: &[u8] = b"marker from the host side 9876543210";
    const WIRE_BYTES: usize = 1024 * 1024;

    struct Tapped {
        viewer: Stream,
        host: Stream,
        wire: Arc<Mutex<Vec<u8>>>,
    }

    async fn tap(
        mut from: impl AsyncRead + Unpin,
        mut to: impl AsyncWrite + Unpin,
        wire: Arc<Mutex<Vec<u8>>>,
    ) {
        let mut chunk = vec![0u8; 64 * 1024];
        while let Ok(n) = from.read(&mut chunk).await {
            if n == 0 {
                return;
            }
            wire.lock().unwrap().extend_from_slice(&chunk[..n]);
            if to.write_all(&chunk[..n]).await.is_err() {
                return;
            }
        }
    }

    fn tapped_pipe() -> Tapped {
        let (viewer_end, viewer_side) = tokio::io::duplex(WIRE_BYTES);
        let (host_side, host_end) = tokio::io::duplex(WIRE_BYTES);
        let wire = Arc::new(Mutex::new(Vec::new()));
        let (from_viewer, to_viewer) = tokio::io::split(viewer_side);
        let (from_host, to_host) = tokio::io::split(host_side);
        tokio::spawn(tap(from_viewer, to_host, wire.clone()));
        tokio::spawn(tap(from_host, to_viewer, wire.clone()));
        let (viewer, host) = secured(viewer_end, host_end);
        Tapped { viewer, host, wire }
    }

    async fn received(stream: &mut Stream, len: usize) -> Vec<u8> {
        let mut all = Vec::new();
        while all.len() < len {
            let frame = tokio::time::timeout(PATIENCE, stream.next())
                .await
                .expect("data arrives in time")
                .expect("the tunnel is open")
                .expect("the frame is valid");
            all.extend_from_slice(&frame);
        }
        all
    }

    fn on_the_wire(tapped: &Tapped, needle: &[u8]) -> bool {
        tapped
            .wire
            .lock()
            .unwrap()
            .windows(needle.len())
            .any(|window| window == needle)
    }

    async fn markers_cross(tapped: &mut Tapped, framed: bool) {
        settle(&mut tapped.viewer, framed);
        settle(&mut tapped.host, framed);
        forward_data(&mut tapped.viewer, Bytes::from_static(TO_HOST), framed)
            .await
            .unwrap();
        forward_data(&mut tapped.host, Bytes::from_static(TO_VIEWER), framed)
            .await
            .unwrap();
        assert_eq!(received(&mut tapped.host, TO_HOST.len()).await, TO_HOST);
        assert_eq!(received(&mut tapped.viewer, TO_VIEWER.len()).await, TO_VIEWER);
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn a_framed_tunnel_keeps_both_directions_sealed_on_the_wire() {
        let mut tapped = tapped_pipe();
        markers_cross(&mut tapped, true).await;
        assert!(tapped.wire.lock().unwrap().len() > TO_HOST.len() + TO_VIEWER.len());
        assert!(!on_the_wire(&tapped, TO_HOST));
        assert!(!on_the_wire(&tapped, TO_VIEWER));
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn an_end_that_did_not_agree_on_frames_gets_the_bytes_as_before() {
        let mut tapped = tapped_pipe();
        markers_cross(&mut tapped, false).await;
        let wire = tapped.wire.lock().unwrap();
        assert_eq!(wire.len(), TO_HOST.len() + TO_VIEWER.len());
    }

    #[tokio::test]
    async fn a_large_first_write_is_split_to_fit_the_frame_cap() {
        let (mut viewer, mut host) = pipe(4 * 1024 * 1024);
        settle(&mut viewer, true);
        settle(&mut host, true);
        let payload = pattern(3, 300 * 1024);
        forward_data(&mut viewer, payload.clone().into(), true)
            .await
            .unwrap();
        assert!(received(&mut host, payload.len()).await == payload);
    }

    #[tokio::test]
    async fn one_frame_over_the_cap_ends_a_framed_tunnel() {
        let (mut viewer, mut host) = pipe(4 * 1024 * 1024);
        settle(&mut host, true);
        viewer
            .send_raw(vec![7u8; MAX_FRAME_BYTES + 1])
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(PATIENCE, host.next()).await,
            Ok(Some(Err(_)))
        ));
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn a_frame_changed_on_the_way_ends_a_framed_tunnel() {
        let (viewer_end, mut leaving) = tokio::io::duplex(WIRE_BYTES);
        let (mut arriving, host_end) = tokio::io::duplex(WIRE_BYTES);
        let (mut viewer, mut host) = secured(viewer_end, host_end);
        settle(&mut viewer, true);
        settle(&mut host, true);
        forward_data(&mut viewer, Bytes::from_static(TO_HOST), true)
            .await
            .unwrap();
        drop(viewer);
        let mut frame = Vec::new();
        leaving.read_to_end(&mut frame).await.unwrap();
        *frame.last_mut().unwrap() ^= 1;
        arriving.write_all(&frame).await.unwrap();
        assert!(matches!(
            tokio::time::timeout(PATIENCE, host.next()).await,
            Ok(Some(Err(_)))
        ));
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn bytes_slipped_in_between_frames_end_a_framed_tunnel() {
        for slipped in [&[0x04u8, b'X'][..], &[0x00u8][..]] {
            let (viewer_end, mut leaving) = tokio::io::duplex(WIRE_BYTES);
            let (mut arriving, host_end) = tokio::io::duplex(WIRE_BYTES);
            let (mut viewer, mut host) = secured(viewer_end, host_end);
            settle(&mut viewer, true);
            settle(&mut host, true);
            forward_data(&mut viewer, Bytes::from_static(TO_HOST), true)
                .await
                .unwrap();
            drop(viewer);
            let mut frame = Vec::new();
            leaving.read_to_end(&mut frame).await.unwrap();
            arriving.write_all(slipped).await.unwrap();
            arriving.write_all(&frame).await.unwrap();
            assert!(matches!(
                tokio::time::timeout(PATIENCE, host.next()).await,
                Ok(Some(Err(_)))
            ));
        }
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn a_one_byte_write_still_crosses_a_framed_tunnel() {
        let (mut viewer, mut host) = pipe(WIRE_BYTES);
        settle(&mut viewer, true);
        settle(&mut host, true);
        forward_data(&mut viewer, Bytes::from_static(b"X"), true)
            .await
            .unwrap();
        assert_eq!(received(&mut host, 1).await, b"X");
    }

    #[test]
    fn updated_only_refuses_a_tunnel_that_an_older_end_would_run() {
        assert_eq!(refusal_for(true, true, false), None);
        assert_eq!(refusal_for(true, false, true), None);
        assert_eq!(refusal_for(true, true, true), None);
        assert_eq!(refusal_for(true, false, false), Some(Refusal::PeerTooOld));
        assert_eq!(refusal_for(false, true, true), Some(Refusal::NotSecure));
        assert_eq!(refusal_for(false, false, false), Some(Refusal::NotSecure));
    }

    #[test]
    fn a_refusal_names_the_app_that_needs_the_update() {
        assert_eq!(Refusal::PeerTooOld.from_host(), UPDATE_THIS_APP);
        assert_eq!(Refusal::PeerTooOld.from_viewer(), UPDATE_REMOTE_APP);
        assert_eq!(Refusal::NotSecure.from_host(), NOT_SECURE);
        assert_eq!(Refusal::NotSecure.from_viewer(), NOT_SECURE);
    }

    #[cfg(not(feature = "fips"))]
    mod leftover {
        use super::super::*;
        use hbb_common::{sodiumoxide::crypto::secretbox::Key, tcp::Encrypt};

        fn host_and_viewer() -> (Encrypt, LeftoverFrames) {
            (
                Encrypt::new(Key([7u8; 32]), Key([8u8; 32])),
                LeftoverFrames(Some(Encrypt::new(Key([8u8; 32]), Key([7u8; 32])))),
            )
        }

        fn framed(body: &[u8]) -> Vec<u8> {
            let n = body.len() << 2;
            let mut out = if body.len() <= 0x3f {
                vec![n as u8]
            } else {
                vec![(n | 1) as u8, (n >> 8) as u8]
            };
            out.extend_from_slice(body);
            out
        }

        fn sealed(host: &mut Encrypt, plain: &[u8]) -> Vec<u8> {
            framed(&host.enc(plain))
        }

        fn chunk(parts: &[&[u8]]) -> BytesMut {
            BytesMut::from(&parts.concat()[..])
        }

        const GREETING: &[u8] = b"SSH-2.0-OpenSSH_for_Windows_9.5\r\n";

        #[test]
        fn a_sealed_message_before_the_data_is_dropped() {
            let (mut host, mut viewer) = host_and_viewer();
            let stray = sealed(&mut host, &[0xa2, 0x01, 0x02, 0x0a, 0x00]);
            assert_eq!(stray.len(), 22);
            assert_eq!(stray[0], 0x54);
            assert_eq!(&viewer.strip(chunk(&[&stray, GREETING]))[..], GREETING);
        }

        #[test]
        fn two_sealed_messages_in_two_reads_are_dropped() {
            let (mut host, mut viewer) = host_and_viewer();
            let first = sealed(&mut host, b"one");
            let second = sealed(&mut host, &[9u8; 300]);
            assert!(viewer.strip(chunk(&[&first])).is_empty());
            assert_eq!(&viewer.strip(chunk(&[&second, GREETING]))[..], GREETING);
        }

        #[test]
        fn plain_data_passes_and_ends_the_check() {
            let (mut host, mut viewer) = host_and_viewer();
            assert_eq!(&viewer.strip(chunk(&[GREETING]))[..], GREETING);
            let late = sealed(&mut host, b"late");
            assert_eq!(&viewer.strip(chunk(&[&late]))[..], &late[..]);
        }

        #[test]
        fn a_frame_that_does_not_open_passes_unchanged() {
            let (_, mut viewer) = host_and_viewer();
            let mut stranger = Encrypt::new(Key([1u8; 32]), Key([2u8; 32]));
            let forged = sealed(&mut stranger, b"forged");
            let data = chunk(&[&forged, GREETING]);
            assert_eq!(viewer.strip(data.clone()), data);
        }

        #[test]
        fn a_partial_sealed_message_passes_unchanged() {
            let (mut host, mut viewer) = host_and_viewer();
            let stray = sealed(&mut host, b"clip");
            let data = chunk(&[&stray[..10]]);
            assert_eq!(viewer.strip(data.clone()), data);
        }

        #[test]
        fn short_frames_are_never_treated_as_sealed() {
            for first in [0x00u8, 0x04, 0x40] {
                let (_, mut viewer) = host_and_viewer();
                let data = chunk(&[&[first], &[0u8; 20]]);
                assert_eq!(viewer.strip(data.clone()), data);
            }
        }

        #[test]
        fn no_cipher_passes_everything() {
            let mut viewer = LeftoverFrames::none();
            assert_eq!(&viewer.strip(chunk(&[GREETING]))[..], GREETING);
        }
    }
}
