use hbb_common::{
    config::Config,
    lanes::{self, Lane, LaneReads, LaneWrites, HANDSHAKE_WAIT, MAX_LANES, TOKEN_LEN, VERSION},
    log,
    message_proto::{LaneOffer, LaneStep, Message, Misc},
    socket_client,
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite},
        sync::{mpsc, oneshot},
        time::{sleep_until, timeout, Instant},
    },
};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::Mutex,
    time::Duration,
};
use turn::client::tcp::MaybeTlsStream;

pub const STEP_SWITCH: u32 = 1;
pub const STEP_ABANDON: u32 = 2;
const OFF_OPTION: &str = "disable-parallel-lanes";
const GATHER_WAIT: Duration = Duration::from_secs(10);
const SETTLE_WAIT: Duration = Duration::from_secs(2);
const SETTINGS_WAIT: Duration = Duration::from_secs(5);
const HOST_WAIT: Duration = Duration::from_secs(15);
const DIAL_WAIT_MS: u64 = 5_000;
const MIN_LANES: usize = 2;
const MAX_CHECKED: usize = 3 * MAX_LANES;
pub const SWITCH_WAIT_MS: u64 = 3_000;

type Source = mpsc::Receiver<MaybeTlsStream>;

lazy_static::lazy_static! {
    static ref VIEWER_SOURCES: Mutex<HashMap<SocketAddr, Source>> = Default::default();
}

pub fn built_in() -> bool {
    !cfg!(feature = "fips")
}

fn host_switched_on() -> bool {
    built_in() && Config::get_socks().is_none() && Config::get_option(OFF_OPTION) != "Y"
}

pub fn keep_viewer_source(local_addr: SocketAddr, source: Source) {
    let mut sources = VIEWER_SOURCES.lock().unwrap();
    sources.retain(|_, kept| !kept.is_closed());
    sources.insert(local_addr, source);
}

pub fn take_viewer_source(local_addr: SocketAddr) -> Option<Source> {
    VIEWER_SOURCES.lock().unwrap().remove(&local_addr)
}

fn misc_message(misc: Misc) -> Message {
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

pub fn offer_message(token: &[u8]) -> Message {
    let mut misc = Misc::new();
    misc.set_lane_offer(LaneOffer {
        version: VERSION,
        token: token.to_vec().into(),
        count: MAX_LANES as u32,
        ..Default::default()
    });
    misc_message(misc)
}

pub fn step_message(step: u32, lanes: u32) -> Message {
    let mut misc = Misc::new();
    misc.set_lane_step(LaneStep { step, lanes, ..Default::default() });
    misc_message(misc)
}

pub enum Outcome {
    Moved(LaneReads, LaneWrites, u32),
    Abandon,
    Skip,
}

pub struct Viewer {
    ready: oneshot::Receiver<Outcome>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn start_viewer(source: Source, to_peer: mpsc::UnboundedSender<crate::client::Data>) -> Viewer {
    let (tx, ready) = oneshot::channel();
    let task = tokio::spawn(async move {
        tx.send(run_viewer(source, to_peer).await).ok();
    });
    Viewer { ready, task }
}

pub async fn next_viewer_outcome(viewer: &mut Option<Viewer>) -> Outcome {
    match viewer {
        Some(viewer) => (&mut viewer.ready).await.unwrap_or(Outcome::Abandon),
        None => std::future::pending().await,
    }
}

async fn viewer_switched_off() -> bool {
    match timeout(SETTINGS_WAIT, crate::direct_probe::viewer_settings()).await {
        Ok((has_proxy, options)) => has_proxy || options.get(OFF_OPTION).map_or(false, |v| v == "Y"),
        Err(_) => true,
    }
}

async fn run_viewer(source: Source, to_peer: mpsc::UnboundedSender<crate::client::Data>) -> Outcome {
    if viewer_switched_off().await {
        return Outcome::Skip;
    }
    let token = lanes::new_token();
    if to_peer.send(crate::client::Data::Message(offer_message(&token))).is_err() {
        return Outcome::Abandon;
    }
    match gather(source, token).await {
        Some((reads, writes, mask)) => Outcome::Moved(reads, writes, mask),
        None => Outcome::Abandon,
    }
}

async fn check_lane<S>(stream: S, token: Vec<u8>) -> Option<(u8, Lane)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let mut lane: Lane = Box::new(stream);
    match timeout(HANDSHAKE_WAIT, lanes::challenge(&mut lane, &token)).await {
        Ok(Ok(index)) => Some((index, lane)),
        Ok(Err(err)) => {
            log::info!("[lanes] dropped a relay connection that failed the lane check: {}", err);
            None
        }
        Err(_) => {
            log::info!("[lanes] dropped a relay connection that did not answer the lane check");
            None
        }
    }
}

async fn gather<S>(mut source: mpsc::Receiver<S>, token: Vec<u8>) -> Option<(LaneReads, LaneWrites, u32)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let started = Instant::now();
    let deadline = started + GATHER_WAIT;
    let mut stop_at = deadline;
    let mut checks = tokio::task::JoinSet::new();
    let mut checked = 0;
    let mut found: BTreeMap<u8, Lane> = BTreeMap::new();
    let mut source_open = true;
    while found.len() < MAX_LANES {
        let can_receive = source_open && checked < MAX_CHECKED;
        if !can_receive && checks.is_empty() {
            break;
        }
        tokio::select! {
            incoming = source.recv(), if can_receive => match incoming {
                Some(stream) => {
                    checked += 1;
                    checks.spawn(check_lane(stream, token.clone()));
                }
                None => source_open = false,
            },
            Some(done) = checks.join_next(), if !checks.is_empty() => {
                if let Ok(Some((index, lane))) = done {
                    found.entry(index).or_insert(lane);
                    if found.len() >= MIN_LANES {
                        stop_at = deadline.min(Instant::now() + SETTLE_WAIT);
                    }
                }
            }
            _ = sleep_until(stop_at) => break,
        }
    }
    drop(source);
    checks.abort_all();
    if found.len() < MIN_LANES {
        log::info!("[lanes] only {} lane(s) came up in {} ms, staying on one connection", found.len(), started.elapsed().as_millis());
        return None;
    }
    let mask = found.keys().fold(0u32, |mask, index| mask | (1 << index));
    log::info!("[lanes] {} lanes ready in {} ms", found.len(), started.elapsed().as_millis());
    let (reads, writes) = lanes::join(found.into_values().collect());
    Some((reads, writes, mask))
}

pub struct Host {
    ready: mpsc::UnboundedReceiver<(u8, Lane)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Host {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

pub fn host_can_dial(lane_dial: Option<SocketAddr>) -> bool {
    lane_dial.is_some() && host_switched_on() && !crate::turn_client::relay_443_only()
}

pub fn start_host(addr: SocketAddr, offer: &LaneOffer) -> Option<Host> {
    let count = offer.count as usize;
    if offer.version != VERSION || offer.token.len() != TOKEN_LEN || count == 0 || count > MAX_LANES {
        log::warn!("[lanes] ignored a lane offer the host cannot use");
        return None;
    }
    let (tx, ready) = mpsc::unbounded_channel();
    let tasks = (0..count as u8)
        .map(|index| {
            let tx = tx.clone();
            let token = offer.token.to_vec();
            tokio::spawn(async move {
                match timeout(HOST_WAIT, dial(addr, &token, index)).await {
                    Ok(Ok(lane)) => {
                        tx.send((index, lane)).ok();
                    }
                    Ok(Err(err)) => log::info!("[lanes] lane {} did not come up: {}", index, err),
                    Err(_) => log::info!("[lanes] lane {} did not come up in time", index),
                }
            })
        })
        .collect();
    Some(Host { ready, tasks })
}

async fn dial(addr: SocketAddr, token: &[u8], index: u8) -> hbb_common::ResultType<Lane> {
    let stream = socket_client::connect_tcp(addr, DIAL_WAIT_MS).await?;
    let mut lane: Lane = Box::new(stream.into_byte_stream());
    lanes::answer(&mut lane, token, index).await?;
    Ok(lane)
}

impl Host {
    pub async fn take(&mut self, mask: u32) -> Option<Vec<Lane>> {
        let wanted = (0..MAX_LANES as u8).filter(|index| mask & (1 << index) != 0).count();
        if wanted < MIN_LANES || mask >> MAX_LANES != 0 {
            return None;
        }
        let mut found: BTreeMap<u8, Lane> = BTreeMap::new();
        while found.len() < wanted {
            let (index, lane) = self.ready.recv().await?;
            if mask & (1 << index) != 0 {
                found.insert(index, lane);
            }
        }
        Some(found.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio::net::{TcpListener, TcpStream};

    async fn tcp_pairs(count: usize) -> Vec<(TcpStream, TcpStream)> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut pairs = Vec::new();
        for _ in 0..count {
            let (dialed, accepted) = tokio::join!(TcpStream::connect(addr), listener.accept());
            pairs.push((dialed.unwrap(), accepted.unwrap().0));
        }
        pairs
    }

    fn offer(version: u32, token_len: usize, count: u32) -> LaneOffer {
        LaneOffer { version, token: vec![7u8; token_len].into(), count, ..Default::default() }
    }

    #[tokio::test]
    async fn gather_keeps_only_lanes_that_prove_the_token() {
        let token = lanes::new_token();
        let stranger = lanes::new_token();
        let (tx, source) = mpsc::channel(8);
        let mut hosts = Vec::new();
        for ((viewer_side, mut host_side), (index, key)) in tcp_pairs(4).await.into_iter().zip([(0u8, &token), (1, &stranger), (2, &token), (5, &token)]) {
            let key = key.clone();
            hosts.push(tokio::spawn(async move {
                let _ = lanes::answer(&mut host_side, &key, index).await;
                host_side
            }));
            tx.send(viewer_side).await.unwrap();
        }
        drop(tx);
        let started = Instant::now();
        let (_reads, _writes, mask) = gather(source, token).await.unwrap();
        assert_eq!(mask, 0b10_0101);
        assert!(started.elapsed() < SETTLE_WAIT);
        drop(hosts);
    }

    #[tokio::test]
    async fn gather_gives_up_below_two_lanes() {
        let token = lanes::new_token();
        let (tx, source) = mpsc::channel(8);
        let (viewer_side, mut host_side) = tcp_pairs(1).await.pop().unwrap();
        let key = token.clone();
        let host = tokio::spawn(async move {
            let _ = lanes::answer(&mut host_side, &key, 0).await;
            host_side
        });
        tx.send(viewer_side).await.unwrap();
        drop(tx);
        let started = Instant::now();
        assert!(gather(source, token).await.is_none());
        assert!(started.elapsed() < SETTLE_WAIT);
        drop(host);
    }

    #[tokio::test]
    async fn take_returns_only_the_masked_lanes() {
        let (tx, ready) = mpsc::unbounded_channel();
        let mut host = Host { ready, tasks: Vec::new() };
        let mut ends = Vec::new();
        for (index, (a, b)) in [3u8, 0, 6].into_iter().zip(tcp_pairs(3).await) {
            tx.send((index, Box::new(a) as Lane)).unwrap();
            ends.push(b);
        }
        assert_eq!(host.take(0b1001).await.map(|lanes| lanes.len()), Some(2));
    }

    #[tokio::test]
    async fn take_refuses_masks_it_cannot_use() {
        let (_tx, ready) = mpsc::unbounded_channel();
        let mut host = Host { ready, tasks: Vec::new() };
        assert!(host.take(0b1).await.is_none());
        assert!(host.take(1 << MAX_LANES | 0b11).await.is_none());
        let (tx, ready) = mpsc::unbounded_channel::<(u8, Lane)>();
        drop(tx);
        let mut ended = Host { ready, tasks: Vec::new() };
        assert!(ended.take(0b11).await.is_none());
    }

    #[tokio::test]
    async fn start_host_refuses_bad_offers() {
        let addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
        assert!(start_host(addr, &offer(VERSION + 1, TOKEN_LEN, 4)).is_none());
        assert!(start_host(addr, &offer(VERSION, TOKEN_LEN - 1, 4)).is_none());
        assert!(start_host(addr, &offer(VERSION, TOKEN_LEN, 0)).is_none());
        assert!(start_host(addr, &offer(VERSION, TOKEN_LEN, MAX_LANES as u32 + 1)).is_none());
    }
}
