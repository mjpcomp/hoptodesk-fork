use crate::{bail, tcp::TcpStreamTrait, ResultType};
use sodiumoxide::crypto::auth;
use std::{
    collections::BTreeMap,
    convert::TryInto,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, ReadHalf, WriteHalf},
    sync::{mpsc, watch, Mutex},
    task::{AbortHandle, JoinHandle},
};

pub const VERSION: u32 = 1;
pub const MAX_LANES: usize = 8;
pub const TOKEN_LEN: usize = auth::KEYBYTES;
pub const HANDSHAKE_WAIT: Duration = Duration::from_secs(5);
const MAGIC: &[u8; 4] = b"HTLN";
const CHALLENGE_LEN: usize = 16;
const ANSWER_LEN: usize = 1 + auth::TAGBYTES;
const CHUNK: usize = 64 * 1024;
const HEADER_LEN: usize = 12;
const REORDER_CHUNKS: u64 = 256;
const PIPE_BYTES: usize = 1024 * 1024;
const DRAIN_WAIT: Duration = Duration::from_secs(10);
const END_OF_LANE: u64 = u64::MAX;
const KEEPALIVE: u64 = u64::MAX - 1;
const KEEPALIVE_EVERY: Duration = Duration::from_secs(15);

pub type Lane = Box<dyn TcpStreamTrait + Send + Sync>;

pub fn new_token() -> Vec<u8> {
    auth::gen_key().0.to_vec()
}

fn signed(challenge: &[u8], index: u8) -> Vec<u8> {
    let mut signed = Vec::with_capacity(MAGIC.len() + 1 + challenge.len());
    signed.extend_from_slice(MAGIC);
    signed.push(index);
    signed.extend_from_slice(challenge);
    signed
}

fn token_key(token: &[u8]) -> ResultType<auth::Key> {
    match auth::Key::from_slice(token) {
        Some(key) => Ok(key),
        None => bail!("lane token has the wrong length"),
    }
}

pub async fn challenge<S: AsyncRead + AsyncWrite + Unpin>(lane: &mut S, token: &[u8]) -> ResultType<u8> {
    let key = token_key(token)?;
    let challenge = sodiumoxide::randombytes::randombytes(CHALLENGE_LEN);
    let mut hello = MAGIC.to_vec();
    hello.extend_from_slice(&challenge);
    lane.write_all(&hello).await?;
    lane.flush().await?;
    let mut answer = [0u8; ANSWER_LEN];
    lane.read_exact(&mut answer).await?;
    let index = answer[0];
    if index as usize >= MAX_LANES {
        bail!("lane index {} is out of range", index);
    }
    let Some(tag) = auth::Tag::from_slice(&answer[1..]) else {
        bail!("lane answer has the wrong length");
    };
    if !auth::verify(&tag, &signed(&challenge, index), &key) {
        bail!("lane answer does not match the session token");
    }
    Ok(index)
}

pub async fn answer<S: AsyncRead + AsyncWrite + Unpin>(lane: &mut S, token: &[u8], index: u8) -> ResultType<()> {
    let key = token_key(token)?;
    let mut hello = [0u8; MAGIC.len() + CHALLENGE_LEN];
    lane.read_exact(&mut hello).await?;
    if &hello[..MAGIC.len()] != MAGIC {
        bail!("lane hello has the wrong marker");
    }
    let tag = auth::authenticate(&signed(&hello[MAGIC.len()..], index), &key);
    let mut answer = Vec::with_capacity(ANSWER_LEN);
    answer.push(index);
    answer.extend_from_slice(&tag.0);
    lane.write_all(&answer).await?;
    lane.flush().await?;
    Ok(())
}

struct Shared {
    failed: AtomicBool,
    sending: StdMutex<Vec<AbortHandle>>,
    receiving: StdMutex<Vec<AbortHandle>>,
}

impl Shared {
    fn fail(&self, why: &str) {
        if !self.failed.swap(true, Ordering::SeqCst) {
            log::warn!("[lanes] {}, ending the session", why);
        }
        Self::abort(&self.sending);
        Self::abort(&self.receiving);
    }

    fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    fn abort(tasks: &StdMutex<Vec<AbortHandle>>) {
        for task in tasks.lock().unwrap().drain(..) {
            task.abort();
        }
    }

    fn track<T>(tasks: &StdMutex<Vec<AbortHandle>>, task: &JoinHandle<T>) {
        tasks.lock().unwrap().push(task.abort_handle());
    }
}

pub struct LaneReads {
    pipe: DuplexStream,
    shared: Arc<Shared>,
}

impl Drop for LaneReads {
    fn drop(&mut self) {
        Shared::abort(&self.shared.receiving);
    }
}

impl AsyncRead for LaneReads {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.pipe).poll_read(cx, buf) {
            Poll::Ready(Ok(())) if buf.filled().len() == before && self.shared.failed() => {
                Poll::Ready(Err(io::Error::new(io::ErrorKind::ConnectionReset, "a parallel lane failed")))
            }
            other => other,
        }
    }
}

pub struct LaneWrites {
    pipe: Option<DuplexStream>,
    shared: Arc<Shared>,
    writers: Vec<JoinHandle<()>>,
}

impl AsyncWrite for LaneWrites {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        if self.shared.failed() {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::ConnectionReset, "a parallel lane failed")));
        }
        match self.pipe.as_mut() {
            Some(pipe) => Pin::new(pipe).poll_write(cx, buf),
            None => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.pipe.as_mut() {
            Some(pipe) => Pin::new(pipe).poll_shutdown(cx),
            None => Poll::Ready(Ok(())),
        }
    }
}

impl Drop for LaneWrites {
    fn drop(&mut self) {
        self.pipe.take();
        let writers = std::mem::take(&mut self.writers);
        let shared = self.shared.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let _ = tokio::time::timeout(DRAIN_WAIT, futures::future::join_all(writers)).await;
                    Shared::abort(&shared.sending);
                });
            }
            Err(_) => Shared::abort(&shared.sending),
        }
    }
}

enum Arrival {
    Chunk(u64, Vec<u8>),
    Closed,
    Failed(String),
}

pub fn join(lanes: Vec<Lane>) -> (LaneReads, LaneWrites) {
    let shared = Arc::new(Shared {
        failed: AtomicBool::new(false),
        sending: StdMutex::new(Vec::new()),
        receiving: StdMutex::new(Vec::new()),
    });
    let (outgoing, outgoing_source) = tokio::io::duplex(PIPE_BYTES);
    let (incoming_sink, incoming) = tokio::io::duplex(PIPE_BYTES);
    let (chunk_tx, chunk_rx) = mpsc::channel::<(u64, Vec<u8>)>(MAX_LANES);
    let chunk_rx = Arc::new(Mutex::new(chunk_rx));
    let (delivered_tx, delivered_rx) = watch::channel(0u64);
    let (arrival_tx, arrival_rx) = mpsc::unbounded_channel();
    let count = lanes.len();
    let mut writers = Vec::with_capacity(count);
    for lane in lanes {
        let (read_half, write_half) = tokio::io::split(lane);
        let reader = tokio::spawn(read_lane(read_half, delivered_rx.clone(), arrival_tx.clone()));
        Shared::track(&shared.receiving, &reader);
        let writer = tokio::spawn(write_lane(write_half, chunk_rx.clone(), shared.clone()));
        Shared::track(&shared.sending, &writer);
        writers.push(writer);
    }
    drop(arrival_tx);
    let splitter = tokio::spawn(split_into_chunks(outgoing_source, chunk_tx, shared.clone()));
    Shared::track(&shared.sending, &splitter);
    let assembler = tokio::spawn(reassemble(arrival_rx, count, delivered_tx, incoming_sink, shared.clone()));
    Shared::track(&shared.receiving, &assembler);
    (
        LaneReads { pipe: incoming, shared: shared.clone() },
        LaneWrites { pipe: Some(outgoing), shared, writers },
    )
}

async fn split_into_chunks(mut source: DuplexStream, chunks: mpsc::Sender<(u64, Vec<u8>)>, shared: Arc<Shared>) {
    let mut seq = 0u64;
    loop {
        let mut chunk = vec![0u8; CHUNK];
        let n = match source.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        chunk.truncate(n);
        if chunks.send((seq, chunk)).await.is_err() {
            shared.fail("no lane is left to send on");
            return;
        }
        seq += 1;
    }
}

fn marker(seq: u64) -> [u8; HEADER_LEN] {
    let mut marker = [0u8; HEADER_LEN];
    marker[..8].copy_from_slice(&seq.to_be_bytes());
    marker
}

async fn write_lane(mut lane: WriteHalf<Lane>, chunks: Arc<Mutex<mpsc::Receiver<(u64, Vec<u8>)>>>, shared: Arc<Shared>) {
    loop {
        let next = match tokio::time::timeout(KEEPALIVE_EVERY, async { chunks.lock().await.recv().await }).await {
            Ok(next) => next,
            Err(_) => {
                if let Err(err) = lane.write_all(&marker(KEEPALIVE)).await {
                    shared.fail(&format!("a lane could not send ({})", err));
                    return;
                }
                continue;
            }
        };
        let Some((seq, chunk)) = next else {
            if lane.write_all(&marker(END_OF_LANE)).await.is_ok() {
                let _ = lane.shutdown().await;
            }
            return;
        };
        let mut frame = Vec::with_capacity(HEADER_LEN + chunk.len());
        frame.extend_from_slice(&seq.to_be_bytes());
        frame.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
        frame.extend_from_slice(&chunk);
        if let Err(err) = lane.write_all(&frame).await {
            shared.fail(&format!("a lane could not send ({})", err));
            return;
        }
    }
}

async fn read_header(lane: &mut ReadHalf<Lane>, header: &mut [u8; HEADER_LEN]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < HEADER_LEN {
        let n = lane.read(&mut header[filled..]).await?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled += n;
    }
    Ok(true)
}

async fn read_lane(mut lane: ReadHalf<Lane>, mut delivered: watch::Receiver<u64>, arrivals: mpsc::UnboundedSender<Arrival>) {
    loop {
        let mut header = [0u8; HEADER_LEN];
        match read_header(&mut lane, &mut header).await {
            Ok(true) => {}
            Ok(false) => {
                arrivals.send(Arrival::Failed("a lane closed without its end marker".to_owned())).ok();
                return;
            }
            Err(err) => {
                arrivals.send(Arrival::Failed(format!("a lane could not receive ({})", err))).ok();
                return;
            }
        }
        let seq = u64::from_be_bytes(header[..8].try_into().unwrap());
        let len = u32::from_be_bytes(header[8..].try_into().unwrap()) as usize;
        if seq == END_OF_LANE && len == 0 {
            arrivals.send(Arrival::Closed).ok();
            return;
        }
        if seq == KEEPALIVE && len == 0 {
            continue;
        }
        if len == 0 || len > CHUNK {
            arrivals.send(Arrival::Failed(format!("a lane sent a chunk of {} bytes", len))).ok();
            return;
        }
        let mut chunk = vec![0u8; len];
        if let Err(err) = lane.read_exact(&mut chunk).await {
            arrivals.send(Arrival::Failed(format!("a lane could not receive ({})", err))).ok();
            return;
        }
        while seq >= *delivered.borrow() + REORDER_CHUNKS {
            if delivered.changed().await.is_err() {
                return;
            }
        }
        if arrivals.send(Arrival::Chunk(seq, chunk)).is_err() {
            return;
        }
    }
}

async fn reassemble(
    mut arrivals: mpsc::UnboundedReceiver<Arrival>,
    lanes: usize,
    delivered: watch::Sender<u64>,
    mut sink: DuplexStream,
    shared: Arc<Shared>,
) {
    let mut next = 0u64;
    let mut held: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut closed = 0;
    while let Some(arrival) = arrivals.recv().await {
        match arrival {
            Arrival::Chunk(seq, chunk) => {
                if seq < next || held.insert(seq, chunk).is_some() {
                    shared.fail("a lane repeated a chunk");
                    return;
                }
                while let Some(chunk) = held.remove(&next) {
                    if sink.write_all(&chunk).await.is_err() {
                        return;
                    }
                    next += 1;
                }
                delivered.send_replace(next);
            }
            Arrival::Closed => {
                closed += 1;
                if closed == lanes {
                    if held.is_empty() {
                        let _ = sink.shutdown().await;
                    } else {
                        shared.fail("the lanes closed with data missing");
                    }
                    return;
                }
            }
            Arrival::Failed(why) => {
                shared.fail(&why);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::Future, time::Instant};
    use tokio::net::{TcpListener, TcpStream};

    struct Throttled<S> {
        inner: S,
        bytes_per_sec: usize,
        window_start: Instant,
        sent_in_window: usize,
        sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    }

    impl<S> Throttled<S> {
        fn new(inner: S, bytes_per_sec: usize) -> Self {
            Self { inner, bytes_per_sec, window_start: Instant::now(), sent_in_window: 0, sleep: None }
        }
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Throttled<S> {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Throttled<S> {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            let tick = Duration::from_millis(20);
            let per_tick = (self.bytes_per_sec / 50).max(1);
            loop {
                if let Some(sleep) = self.sleep.as_mut() {
                    if sleep.as_mut().poll(cx).is_pending() {
                        return Poll::Pending;
                    }
                    self.sleep = None;
                }
                if self.window_start.elapsed() >= tick {
                    self.window_start = Instant::now();
                    self.sent_in_window = 0;
                }
                if self.sent_in_window < per_tick {
                    break;
                }
                let wake_at = tokio::time::Instant::from_std(self.window_start + tick);
                self.sleep = Some(Box::pin(tokio::time::sleep_until(wake_at)));
            }
            let room = per_tick - self.sent_in_window;
            let part = &buf[..buf.len().min(room)];
            match Pin::new(&mut self.inner).poll_write(cx, part) {
                Poll::Ready(Ok(n)) => {
                    self.sent_in_window += n;
                    Poll::Ready(Ok(n))
                }
                other => other,
            }
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    struct Counted<S> {
        inner: S,
        received: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            let before = buf.filled().len();
            let result = Pin::new(&mut self.inner).poll_read(cx, buf);
            self.received.fetch_add(buf.filled().len() - before, Ordering::SeqCst);
            result
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.inner).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_lanes_keep_talking_and_still_carry_data() {
        let lanes = 4;
        let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut left: Vec<Lane> = Vec::new();
        let mut right: Vec<Lane> = Vec::new();
        for _ in 0..lanes {
            let (a, b) = tokio::io::duplex(256 * 1024);
            left.push(Box::new(a));
            right.push(Box::new(Counted { inner: b, received: received.clone() }));
        }
        let (_left_reads, mut left_writes) = join(left);
        let (mut right_reads, _right_writes) = join(right);
        tokio::time::sleep(KEEPALIVE_EVERY * 4 + Duration::from_secs(1)).await;
        assert!(received.load(Ordering::SeqCst) >= lanes * 3 * HEADER_LEN);
        left_writes.write_all(b"after a quiet minute").await.unwrap();
        let mut got = [0u8; 20];
        right_reads.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"after a quiet minute");
    }

    async fn tcp_pairs(count: usize) -> Vec<(TcpStream, TcpStream)> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut pairs = Vec::new();
        for _ in 0..count {
            let dial = TcpStream::connect(addr);
            let (dialed, accepted) = tokio::join!(dial, listener.accept());
            pairs.push((dialed.unwrap(), accepted.unwrap().0));
        }
        pairs
    }

    async fn throttled_lanes(count: usize, rates: &[usize]) -> (Vec<Lane>, Vec<Lane>) {
        let mut left: Vec<Lane> = Vec::new();
        let mut right: Vec<Lane> = Vec::new();
        for (i, (a, b)) in tcp_pairs(count).await.into_iter().enumerate() {
            let rate = rates[i % rates.len()];
            left.push(Box::new(Throttled::new(a, rate)));
            right.push(Box::new(Throttled::new(b, rate)));
        }
        (left, right)
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| ((i * 31 + seed as usize * 7) % 251) as u8).collect()
    }

    async fn send_and_receive(left: Vec<Lane>, right: Vec<Lane>, payload: Vec<u8>) -> (Vec<u8>, Duration) {
        let (_left_reads, mut left_writes) = join(left);
        let (mut right_reads, _right_writes) = join(right);
        let started = Instant::now();
        let sender = tokio::spawn(async move {
            left_writes.write_all(&payload).await.unwrap();
            drop(left_writes);
        });
        let mut received = Vec::new();
        right_reads.read_to_end(&mut received).await.unwrap();
        sender.await.unwrap();
        (received, started.elapsed())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn bytes_arrive_whole_and_in_order() {
        let (left, right) = throttled_lanes(MAX_LANES, &[usize::MAX / 4]).await;
        let payload = pattern(20 * 1024 * 1024 + 17, 3);
        let (received, _) = send_and_receive(left, right, payload.clone()).await;
        assert_eq!(received.len(), payload.len());
        assert!(received == payload);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn both_directions_at_once() {
        let (left, right) = throttled_lanes(4, &[usize::MAX / 4]).await;
        let (mut left_reads, mut left_writes) = join(left);
        let (mut right_reads, mut right_writes) = join(right);
        let one = pattern(5 * 1024 * 1024, 1);
        let two = pattern(7 * 1024 * 1024 + 3, 2);
        let (one_sent, two_sent) = (one.clone(), two.clone());
        let a = tokio::spawn(async move {
            left_writes.write_all(&one_sent).await.unwrap();
            drop(left_writes);
        });
        let b = tokio::spawn(async move {
            right_writes.write_all(&two_sent).await.unwrap();
            drop(right_writes);
        });
        let mut at_right = Vec::new();
        let mut at_left = Vec::new();
        let (r1, r2) = tokio::join!(right_reads.read_to_end(&mut at_right), left_reads.read_to_end(&mut at_left));
        r1.unwrap();
        r2.unwrap();
        a.await.unwrap();
        b.await.unwrap();
        assert!(at_right == one);
        assert!(at_left == two);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn eight_capped_lanes_beat_one_by_five_times() {
        let rate = 512 * 1024;
        let payload = pattern(2 * 1024 * 1024, 5);
        let (left, right) = throttled_lanes(1, &[rate]).await;
        let (one_received, one_lane) = send_and_receive(left, right, payload.clone()).await;
        let (left, right) = throttled_lanes(MAX_LANES, &[rate]).await;
        let (eight_received, eight_lanes) = send_and_receive(left, right, payload.clone()).await;
        assert!(one_received == payload && eight_received == payload);
        println!("one lane {:?}, eight lanes {:?}", one_lane, eight_lanes);
        assert!(one_lane.as_secs_f64() > 5.0 * eight_lanes.as_secs_f64());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slow_lane_does_not_break_the_order() {
        let rates = [64 * 1024, 4 * 1024 * 1024, 4 * 1024 * 1024, 4 * 1024 * 1024];
        let (left, right) = throttled_lanes(4, &rates).await;
        let payload = pattern(6 * 1024 * 1024, 9);
        let (received, _) = send_and_receive(left, right, payload.clone()).await;
        assert!(received == payload);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dead_lane_ends_the_stream_with_an_error() {
        let pairs = tcp_pairs(4).await;
        let mut left: Vec<Lane> = Vec::new();
        let mut right: Vec<Lane> = Vec::new();
        let mut doomed = None;
        for (i, (a, b)) in pairs.into_iter().enumerate() {
            left.push(Box::new(a));
            if i == 2 {
                let std_b = b.into_std().unwrap();
                let killer = std_b.try_clone().unwrap();
                doomed = Some(killer);
                right.push(Box::new(TcpStream::from_std(std_b).unwrap()));
            } else {
                right.push(Box::new(b));
            }
        }
        let (_left_reads, mut left_writes) = join(left);
        let (mut right_reads, _right_writes) = join(right);
        let sender = tokio::spawn(async move {
            let block = pattern(1024 * 1024, 4);
            for _ in 0..200 {
                if left_writes.write_all(&block).await.is_err() {
                    return;
                }
            }
        });
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0usize;
        let mut killed = false;
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match right_reads.read(&mut buf).await {
                    Ok(0) => return Err(io::Error::new(io::ErrorKind::Other, "clean end, expected an error")),
                    Ok(n) => {
                        total += n;
                        if !killed && total > 4 * 1024 * 1024 {
                            killed = true;
                            doomed.take().unwrap().shutdown(std::net::Shutdown::Both).unwrap();
                        }
                    }
                    Err(err) => return Ok(err),
                }
            }
        })
        .await;
        sender.abort();
        let err = result.expect("the reader hung after a lane died").expect("the reader saw a clean end");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_last_bytes_arrive_when_the_writer_closes_at_once() {
        for round in 0..5u8 {
            let (left, right) = throttled_lanes(MAX_LANES, &[2 * 1024 * 1024]).await;
            let payload = pattern(3 * 1024 * 1024 + round as usize, round);
            let (_left_reads, mut left_writes) = join(left);
            let (mut right_reads, _right_writes) = join(right);
            left_writes.write_all(&payload).await.unwrap();
            drop(left_writes);
            let mut received = Vec::new();
            tokio::time::timeout(Duration::from_secs(20), right_reads.read_to_end(&mut received))
                .await
                .unwrap()
                .unwrap();
            assert!(received == payload, "round {} lost data", round);
        }
    }

    #[tokio::test]
    async fn the_handshake_proves_the_token() {
        sodiumoxide::init().ok();
        let token = new_token();
        let mut pairs = tcp_pairs(2).await;
        let (mut viewer_side, mut host_side) = pairs.remove(0);
        let host_token = token.clone();
        let host = tokio::spawn(async move { answer(&mut host_side, &host_token, 5).await });
        assert_eq!(challenge(&mut viewer_side, &token).await.unwrap(), 5);
        host.await.unwrap().unwrap();

        let (mut viewer_side, mut host_side) = pairs.remove(0);
        let wrong = new_token();
        let host = tokio::spawn(async move { answer(&mut host_side, &wrong, 1).await });
        assert!(challenge(&mut viewer_side, &token).await.is_err());
        host.await.unwrap().unwrap();
    }
}
