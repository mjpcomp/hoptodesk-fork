use crate::CodecFormat;
use hbb_common::{
    bail, chrono,
    config::Config,
    log,
    message_proto::{message, video_frame, EncodedVideoFrame, Message, RecordingFinished},
    ResultType,
};
use std::{
    fs::{File, OpenOptions},
    io,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::Sender,
        Mutex,
    },
    time::Instant,
};
use webm::mux::{self, Segment, Track, VideoTrack, Writer};

const MIN_SECS: u64 = 1;

static OPEN_RECORDERS: AtomicUsize = AtomicUsize::new(0);
static FINISHED_OUTGOING: Mutex<Vec<(String, RecordingFinished)>> = Mutex::new(Vec::new());

pub fn open_recorders() -> usize {
    OPEN_RECORDERS.load(Ordering::SeqCst)
}

pub fn take_finished_outgoing(peer_id: &str) -> Vec<RecordingFinished> {
    let mut finished = FINISHED_OUTGOING.lock().unwrap();
    let (mine, rest): (Vec<_>, Vec<_>) = finished.drain(..).partition(|(id, _)| id == peer_id);
    *finished = rest;
    mine.into_iter().map(|(_, r)| r).collect()
}

#[derive(Debug, Clone)]
pub struct RecorderContext {
    pub server: bool,
    pub id: String,
    pub dir: String,
    pub display_idx: usize,
    pub camera: bool,
    pub label: String,
    pub technician_id: String,
    pub technician_name: String,
    pub tx: Option<Sender<RecordState>>,
}

#[derive(Debug, Clone)]
pub struct RecorderContext2 {
    pub filename: String,
    pub width: usize,
    pub height: usize,
    pub format: CodecFormat,
}

impl RecorderContext2 {
    pub fn set_filename(&mut self, ctx: &RecorderContext) -> ResultType<()> {
        if !PathBuf::from(&ctx.dir).exists() {
            std::fs::create_dir_all(&ctx.dir)?;
        }
        let part = |s: &str| -> String {
            let s: String = s
                .chars()
                .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                .take(32)
                .collect();
            if s.is_empty() { s } else { format!("_{s}") }
        };
        let peer: String = ctx
            .id
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
            .collect();
        let stem = if ctx.server { "incoming" } else { "outgoing" }.to_string()
            + "_"
            + &peer
            + &part(&ctx.label)
            + &part(&ctx.technician_id)
            + &part(&ctx.technician_name)
            + &chrono::Local::now().format("_%Y%m%d%H%M%S%3f_").to_string()
            + &format!(
                "{}{}_",
                if ctx.camera { "camera" } else { "display" },
                ctx.display_idx
            )
            + &self.format.to_string().to_lowercase();
        let extension = if self.format == CodecFormat::VP9 || self.format == CodecFormat::VP8 {
            ".webm"
        } else {
            ".mp4"
        };
        for copy in 0..MAX_SAME_NAME {
            let file = if copy == 0 {
                format!("{stem}{extension}")
            } else {
                format!("{stem}_{copy}{extension}")
            };
            let path = PathBuf::from(&ctx.dir).join(file);
            if std::fs::symlink_metadata(&path).is_err() {
                self.filename = path.to_string_lossy().to_string();
                return Ok(());
            }
        }
        bail!("no free recording file name")
    }
}

unsafe impl Send for Recorder {}
unsafe impl Sync for Recorder {}

pub trait RecorderApi {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self>
    where
        Self: Sized;
    fn write_video(&mut self, frame: &EncodedVideoFrame, pts: i64) -> bool;
}

#[derive(Debug)]
pub enum RecordState {
    NewFile(String),
    NewFrame,
    WriteTail,
    RemoveFile,
}

pub struct Recorder {
    pub inner: Option<Box<dyn RecorderApi>>,
    ctx: RecorderContext,
    ctx2: Option<RecorderContext2>,
    pts: Option<i64>,
    pts_offset: i64,
    failed_format: Option<CodecFormat>,
}

impl Deref for Recorder {
    type Target = Option<Box<dyn RecorderApi>>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Recorder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl Recorder {
    pub fn new(ctx: RecorderContext) -> ResultType<Self> {
        Ok(Self {
            inner: None,
            ctx,
            ctx2: None,
            pts: None,
            pts_offset: 0,
            failed_format: None,
        })
    }

    fn check(&mut self, w: usize, h: usize, format: CodecFormat) -> ResultType<()> {
        match self.ctx2 {
            Some(ref ctx2) => {
                if ctx2.width != w || ctx2.height != h || ctx2.format != format {
                    let mut ctx2 = RecorderContext2 {
                        width: w,
                        height: h,
                        format,
                        filename: Default::default(),
                    };
                    ctx2.set_filename(&self.ctx)?;
                    self.ctx2 = Some(ctx2);
                    self.inner = None;
                }
            }
            None => {
                let mut ctx2 = RecorderContext2 {
                    width: w,
                    height: h,
                    format,
                    filename: Default::default(),
                };
                ctx2.set_filename(&self.ctx)?;
                self.ctx2 = Some(ctx2);
                self.inner = None;
            }
        }
        let Some(ctx2) = &self.ctx2 else {
            bail!("ctx2 is None");
        };
        if self.inner.is_none() {
            self.inner = match format {
                CodecFormat::VP8 | CodecFormat::VP9 => Some(Box::new(
                    WebmRecorder::new(self.ctx.clone(), (*ctx2).clone())?,
                )),
                _ => bail!("unsupported codec type"),
            };
            self.pts = None;
            self.pts_offset = 0;
            self.send_state(RecordState::NewFile(ctx2.filename.clone()));
        }
        Ok(())
    }

    pub fn write_message(&mut self, msg: &Message, w: usize, h: usize) {
        if let Some(message::Union::VideoFrame(vf)) = &msg.union {
            if let Some(frame) = &vf.union {
                self.write_frame(frame, w, h).ok();
            }
        }
    }

    pub fn write_frame(
        &mut self,
        frame: &video_frame::Union,
        w: usize,
        h: usize,
    ) -> ResultType<()> {
        let format = CodecFormat::from(frame);
        if format == CodecFormat::Unknown {
            bail!("unsupported frame type");
        }
        if self.failed_format == Some(format) {
            bail!("check failed");
        }
        self.failed_format = None;
        let res = self.check(w, h, format);
        if res.is_err() {
            self.failed_format = Some(format);
            log::error!("check failed: {:?}", res);
            res?;
        }
        match frame {
            video_frame::Union::Vp8s(vp8s) => {
                for f in vp8s.frames.iter() {
                    let pts = self.check_pts(f.pts, f.key)?;
                    self.write_video(f, pts)?;
                }
            }
            video_frame::Union::Vp9s(vp9s) => {
                for f in vp9s.frames.iter() {
                    let pts = self.check_pts(f.pts, f.key)?;
                    self.write_video(f, pts)?;
                }
            }
            video_frame::Union::Av1s(av1s) => {
                for f in av1s.frames.iter() {
                    let pts = self.check_pts(f.pts, f.key)?;
                    self.write_video(f, pts)?;
                }
            }
            #[cfg(feature = "nativecodec")]
            video_frame::Union::H264s(h264s) => {
                for f in h264s.frames.iter() {
                    let pts = self.check_pts(f.pts, f.key)?;
                    self.write_video(f, pts)?;
                }
            }
            #[cfg(feature = "nativecodec")]
            video_frame::Union::H265s(h265s) => {
                for f in h265s.frames.iter() {
                    let pts = self.check_pts(f.pts, f.key)?;
                    self.write_video(f, pts)?;
                }
            }
            _ => bail!("unsupported frame type"),
        }
        self.send_state(RecordState::NewFrame);
        Ok(())
    }

    pub fn started(&self) -> bool {
        self.pts.is_some()
    }

    fn write_video(&mut self, frame: &EncodedVideoFrame, pts: i64) -> ResultType<()> {
        if !self.as_mut().map_or(false, |x| x.write_video(frame, pts)) {
            bail!("the frame was not written");
        }
        Ok(())
    }

    fn check_pts(&mut self, raw_pts: i64, key: bool) -> ResultType<i64> {
        // https://stackoverflow.com/questions/76379101/how-to-create-one-playable-webm-file-from-two-different-video-tracks-with-same-c
        if self.pts.is_none() && !key {
            bail!("first frame is not key frame");
        }
        let mut pts = raw_pts + self.pts_offset;
        if let Some(last) = self.pts {
            if pts <= last {
                self.pts_offset = last + 1 - raw_pts;
                pts = last + 1;
                log::info!("pts went backwards ({raw_pts} after {last}), remapped to keep one file");
            }
        }
        self.pts = Some(pts);
        Ok(pts)
    }

    fn send_state(&self, state: RecordState) {
        self.ctx.tx.as_ref().map(|tx| tx.send(state));
    }
}

struct WebmRecorder {
    vt: VideoTrack,
    webm: Option<Segment<Writer<File>>>,
    ctx: RecorderContext,
    ctx2: RecorderContext2,
    key: bool,
    written: bool,
    announced: bool,
    start: Instant,
    started_at: chrono::DateTime<chrono::Local>,
    open_mark: Option<OpenMark>,
}

impl RecorderApi for WebmRecorder {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self> {
        let out = match {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&ctx2.filename)
        } {
            Ok(file) => file,
            Err(e) => return Err(e.into()),
        };
        let mut webm = match mux::Segment::new(mux::Writer::new(out)) {
            Some(v) => v,
            None => bail!("Failed to create webm mux"),
        };
        let vt = webm.add_video_track(
            ctx2.width as _,
            ctx2.height as _,
            None,
            if ctx2.format == CodecFormat::VP9 {
                mux::VideoCodecId::VP9
            } else if ctx2.format == CodecFormat::VP8 {
                mux::VideoCodecId::VP8
            } else {
                mux::VideoCodecId::VP9
            },
        );
        /*if ctx2.format == CodecFormat::AV1 {
            // [129, 8, 12, 0] in 3.6.0, but zero works
            let codec_private = vec![0, 0, 0, 0];
            if !webm.set_codec_private(vt.track_number(), &codec_private) {
                bail!("Failed to set codec private");
            }
        }*/
        OPEN_RECORDERS.fetch_add(1, Ordering::SeqCst);
        let open_mark = OpenMark::create(&open_marks_dir(), &Listing::of(&ctx, &ctx2));
        Ok(WebmRecorder {
            vt,
            webm: Some(webm),
            ctx,
            ctx2,
            key: false,
            written: false,
            announced: false,
            start: Instant::now(),
            started_at: chrono::Local::now(),
            open_mark,
        })
    }

    fn write_video(&mut self, frame: &EncodedVideoFrame, pts: i64) -> bool {
        if frame.key {
            self.key = true;
        }
        if self.key {
            let ok = self
                .vt
                .add_frame(&frame.data, pts as u64 * 1_000_000, frame.key);
            if ok {
                self.written = true;
                self.announce_outgoing();
            }
            ok
        } else {
            false
        }
    }
}

impl WebmRecorder {
    fn announce_outgoing(&mut self) {
        if self.announced || self.ctx.server || self.start.elapsed().as_secs() < MIN_SECS {
            return;
        }
        self.announced = true;
        FINISHED_OUTGOING.lock().unwrap().push((
            self.ctx.id.clone(),
            RecordingFinished {
                file_name: Listing::of(&self.ctx, &self.ctx2).file_name(),
                session_start: self.started_at.to_rfc3339(),
                ..Default::default()
            },
        ));
    }
}

impl Drop for WebmRecorder {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed().as_secs();
        let _ = std::mem::replace(&mut self.webm, None).map_or(false, |webm| webm.finalize(None));
        let mut state = RecordState::WriteTail;
        if !self.written || (elapsed < MIN_SECS && !self.ctx.server) {
            std::fs::remove_file(&self.ctx2.filename).ok();
            state = RecordState::RemoveFile;
        } else {
            queue_recording_metadata(&self.ctx, &self.ctx2, elapsed);
        }
        if let Some(mark) = self.open_mark.take() {
            mark.clear();
        }
        self.ctx.tx.as_ref().map(|tx| tx.send(state));
        OPEN_RECORDERS.fetch_sub(1, Ordering::SeqCst);
    }
}

const MAX_SAME_NAME: usize = 100;

pub fn recording_outbox_path() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = tests::state_dir() {
        return dir.join("recordings-outbox.jsonl");
    }
    Config::path("recordings-outbox.jsonl")
}

fn open_marks_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = tests::state_dir() {
        return dir.join("recordings-open");
    }
    Config::path("recordings-open")
}

#[cfg(windows)]
const FILE_SHARE_DELETE: u32 = 4;

fn open_unshared(path: &Path, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(create);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(FILE_SHARE_DELETE);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use hbb_common::libc::{flock, LOCK_EX, LOCK_NB};
        use std::os::unix::io::AsRawFd;
        if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(file)
}

struct Listing {
    server: bool,
    file_path: String,
    peer_id: String,
    peer_name: String,
    technician: String,
}

impl Listing {
    fn of(ctx: &RecorderContext, ctx2: &RecorderContext2) -> Self {
        Self {
            server: ctx.server,
            file_path: ctx2.filename.clone(),
            peer_id: if ctx.server && !ctx.technician_id.is_empty() {
                ctx.technician_id.clone()
            } else {
                ctx.id.clone()
            },
            peer_name: ctx.label.clone(),
            technician: ctx.technician_name.clone(),
        }
    }

    fn file_name(&self) -> String {
        PathBuf::from(&self.file_path)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    fn append_to(
        &self,
        outbox: &Path,
        file_size: u64,
        duration_secs: u64,
        session_end: chrono::DateTime<chrono::Local>,
    ) -> (String, String) {
        let session_start =
            (session_end - chrono::Duration::seconds(duration_secs as i64)).to_rfc3339();
        let session_end = session_end.to_rfc3339();
        let line = format!(
            "{{\"direction\":\"{}\",\"file_name\":\"{}\",\"file_path\":\"{}\",\"file_size\":{},\"duration_seconds\":{},\"peer_id\":\"{}\",\"peer_name\":\"{}\",\"technician\":\"{}\",\"session_start\":\"{}\",\"session_end\":\"{}\"}}\n",
            if self.server { "incoming" } else { "outgoing" },
            json_escape(&self.file_name()),
            json_escape(&self.file_path),
            file_size,
            duration_secs,
            json_escape(&self.peer_id),
            json_escape(&self.peer_name),
            json_escape(&self.technician),
            session_start,
            session_end,
        );
        match OpenOptions::new().create(true).append(true).open(outbox) {
            Ok(mut f) => {
                use std::io::Write;
                if let Err(e) = f.write_all(line.as_bytes()) {
                    log::warn!("failed to queue recording metadata: {}", e);
                }
            }
            Err(e) => log::warn!("failed to open recording outbox: {}", e),
        }
        (session_start, session_end)
    }
}

struct OpenMark {
    path: PathBuf,
    _held: File,
}

impl OpenMark {
    fn create(dir: &Path, listing: &Listing) -> Option<Self> {
        use std::io::Write;
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join(listing.file_name() + ".json");
        let mut held = open_unshared(&path, true).ok()?;
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let text = hbb_common::serde_json::json!({
            "server": listing.server,
            "file_path": listing.file_path,
            "peer_id": listing.peer_id,
            "peer_name": listing.peer_name,
            "technician": listing.technician,
            "started": started,
        })
        .to_string();
        if held.write_all(text.as_bytes()).and_then(|_| held.flush()).is_err() {
            std::fs::remove_file(&path).ok();
            return None;
        }
        Some(Self { path, _held: held })
    }

    fn clear(self) {
        std::fs::remove_file(&self.path).ok();
    }
}

fn interrupted_span(file_path: &str, started: u64) -> Option<(u64, u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(file_path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let last_write = meta.modified().ok()?;
    let ended = last_write
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let duration = ended.checked_sub(started)?;
    if duration < MIN_SECS {
        return None;
    }
    Some((meta.len(), duration, last_write))
}

fn list_interrupted_in(marks: &Path, outbox: &Path) -> usize {
    use std::io::Read;
    let Ok(entries) = std::fs::read_dir(marks) else {
        return 0;
    };
    let mut listed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().map_or(true, |e| e != "json") {
            continue;
        }
        let Ok(mut held) = open_unshared(&path, false) else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        let mut text = String::new();
        held.read_to_string(&mut text).ok();
        let mark: hbb_common::serde_json::Value =
            hbb_common::serde_json::from_str(&text).unwrap_or_default();
        let listing = Listing {
            server: mark["server"].as_bool().unwrap_or(true),
            file_path: mark["file_path"].as_str().unwrap_or_default().to_owned(),
            peer_id: mark["peer_id"].as_str().unwrap_or_default().to_owned(),
            peer_name: mark["peer_name"].as_str().unwrap_or_default().to_owned(),
            technician: mark["technician"].as_str().unwrap_or_default().to_owned(),
        };
        let started = mark["started"].as_u64().unwrap_or(0);
        if started > 0 && !listing.file_path.is_empty() {
            if let Some((size, duration, last_write)) =
                interrupted_span(&listing.file_path, started)
            {
                listing.append_to(outbox, size, duration, last_write.into());
                log::info!(
                    "listed an interrupted recording: {} ({} s)",
                    listing.file_name(),
                    duration
                );
                listed += 1;
            }
        }
        std::fs::remove_file(&path).ok();
    }
    listed
}

pub fn list_interrupted_recordings() -> usize {
    list_interrupted_in(&open_marks_dir(), &recording_outbox_path())
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn queue_recording_metadata(ctx: &RecorderContext, ctx2: &RecorderContext2, duration_secs: u64) {
    let listing = Listing::of(ctx, ctx2);
    let file_name = listing.file_name();
    let file_size = std::fs::metadata(&ctx2.filename).map(|m| m.len()).unwrap_or(0);
    let (session_start, session_end) = listing.append_to(
        &recording_outbox_path(),
        file_size,
        duration_secs,
        chrono::Local::now(),
    );
    if !ctx.server {
        FINISHED_OUTGOING.lock().unwrap().push((
            ctx.id.clone(),
            RecordingFinished {
                file_name,
                file_size,
                duration_seconds: duration_secs,
                session_start,
                session_end,
                ..Default::default()
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::message_proto::EncodedVideoFrames;

    pub(super) fn state_dir() -> Option<PathBuf> {
        let dir = std::env::temp_dir().join(format!("htd-record-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        Some(dir)
    }

    fn outbox_lines_naming(outbox: &Path, needle: &str) -> Vec<hbb_common::serde_json::Value> {
        std::fs::read_to_string(outbox)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(needle))
            .map(|l| hbb_common::serde_json::from_str(l).expect("every outbox line is valid JSON"))
            .collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("htd-record-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn listing_for(file: &Path) -> Listing {
        Listing {
            server: true,
            file_path: file.to_string_lossy().to_string(),
            peer_id: "100000001".to_owned(),
            peer_name: "DESKTOP-EXAMPLE demo".to_owned(),
            technician: "user@example".to_owned(),
        }
    }

    fn backdate_mark(mark: &Path, secs: u64) {
        let text = std::fs::read_to_string(mark).unwrap();
        let mut v: hbb_common::serde_json::Value = hbb_common::serde_json::from_str(&text).unwrap();
        v["started"] = (v["started"].as_u64().unwrap() - secs).into();
        std::fs::write(mark, v.to_string()).unwrap();
    }

    #[test]
    fn a_clean_close_lists_once_and_leaves_no_mark() {
        let dir = scratch("clean");
        let mut r = recorder(&dir);
        r.write_frame(&vp9(100, true), 1920, 1080).unwrap();
        r.write_frame(&vp9(133, false), 1920, 1080).unwrap();
        let file = PathBuf::from(r.ctx2.as_ref().unwrap().filename.clone());
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        let mark = open_marks_dir().join(name.clone() + ".json");
        assert!(mark.exists(), "an open recording leaves a mark");
        assert_eq!(list_interrupted_recordings(), 0, "a live recording is not listed");
        assert!(mark.exists(), "the sweep leaves a live recording's mark alone");

        std::thread::sleep(std::time::Duration::from_millis(1100));
        drop(r);
        assert!(!mark.exists());
        assert_eq!(outbox_lines_naming(&recording_outbox_path(), &name).len(), 1);
        list_interrupted_recordings();
        assert_eq!(outbox_lines_naming(&recording_outbox_path(), &name).len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn context_in(dir: &Path) -> RecorderContext {
        RecorderContext {
            server: true,
            id: "100000001".to_owned(),
            dir: dir.to_string_lossy().to_string(),
            display_idx: 0,
            camera: false,
            label: "DESKTOP-EXAMPLE demo".to_owned(),
            technician_id: "100000002".to_owned(),
            technician_name: "user@example".to_owned(),
            tx: None,
        }
    }

    #[test]
    fn a_new_recording_never_empties_an_existing_file() {
        let dir = scratch("same-name");
        let ctx = context_in(&dir);
        let mut first = RecorderContext2 { width: 64, height: 64, format: CodecFormat::VP9, filename: String::new() };
        first.set_filename(&ctx).unwrap();
        std::fs::write(&first.filename, b"kept").unwrap();
        assert!(WebmRecorder::new(ctx.clone(), RecorderContext2 { filename: first.filename.clone(), ..first.clone() }).is_err());
        assert_eq!(std::fs::read(&first.filename).unwrap(), b"kept");
        let mut second = RecorderContext2 { width: 64, height: 64, format: CodecFormat::VP9, filename: String::new() };
        second.set_filename(&ctx).unwrap();
        assert_ne!(second.filename, first.filename);
        assert!(second.filename.ends_with(".webm"));
        assert!(Path::new(&second.filename).file_name().unwrap().to_string_lossy().starts_with("incoming_"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_short_incoming_recording_with_frames_is_kept_and_listed() {
        let dir = scratch("short");
        let mut r = Recorder::new(RecorderContext {
            server: true,
            id: "100000001".to_owned(),
            dir: dir.to_string_lossy().to_string(),
            display_idx: 0,
            camera: false,
            label: "DESKTOP-EXAMPLE demo".to_owned(),
            technician_id: "100000002".to_owned(),
            technician_name: "user@example".to_owned(),
            tx: None,
        })
        .unwrap();
        r.write_frame(&vp9(100, true), 1920, 1080).unwrap();
        let file = PathBuf::from(r.ctx2.as_ref().unwrap().filename.clone());
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        drop(r);
        assert!(file.exists(), "an incoming recording with frames stays on disk");
        let lines = outbox_lines_naming(&recording_outbox_path(), &name);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["direction"], "incoming");
        assert_eq!(lines[0]["peer_id"], "100000002");

        let mut outgoing = recorder(&dir);
        outgoing.write_frame(&vp9(100, true), 1920, 1080).unwrap();
        let short = PathBuf::from(outgoing.ctx2.as_ref().unwrap().filename.clone());
        drop(outgoing);
        assert!(!short.exists(), "a short outgoing recording is still removed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_recording_whose_recorder_died_is_listed_once() {
        let dir = scratch("died");
        let marks = dir.join("marks");
        let outbox = dir.join("outbox.jsonl");
        let file = dir.join("incoming_100000001_died.webm");
        std::fs::write(&file, vec![0u8; 4096]).unwrap();

        let held = OpenMark::create(&marks, &listing_for(&file)).unwrap();
        let mark = held.path.clone();
        assert_eq!(list_interrupted_in(&marks, &outbox), 0);
        drop(held);
        backdate_mark(&mark, 30);

        assert_eq!(list_interrupted_in(&marks, &outbox), 1);
        assert!(!mark.exists());
        let lines = outbox_lines_naming(&outbox, "died.webm");
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert_eq!(line["direction"], "incoming");
        assert_eq!(line["file_name"], "incoming_100000001_died.webm");
        assert_eq!(line["file_size"], 4096);
        assert_eq!(line["peer_id"], "100000001");
        assert_eq!(line["peer_name"], "DESKTOP-EXAMPLE demo");
        assert_eq!(line["technician"], "user@example");
        let duration = line["duration_seconds"].as_u64().unwrap();
        assert!((29..=32).contains(&duration), "duration was {}", duration);

        assert_eq!(list_interrupted_in(&marks, &outbox), 0);
        assert_eq!(outbox_lines_naming(&outbox, "died.webm").len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_mark_with_no_usable_file_is_dropped_without_a_line() {
        let dir = scratch("nofile");
        let marks = dir.join("marks");
        let outbox = dir.join("outbox.jsonl");

        let gone = dir.join("incoming_100000001_gone.webm");
        let mark_gone = OpenMark::create(&marks, &listing_for(&gone)).unwrap().path.clone();
        backdate_mark(&mark_gone, 30);

        let empty = dir.join("incoming_100000001_empty.webm");
        std::fs::write(&empty, b"").unwrap();
        let mark_empty = OpenMark::create(&marks, &listing_for(&empty)).unwrap().path.clone();
        backdate_mark(&mark_empty, 30);

        let brief = dir.join("incoming_100000001_brief.webm");
        std::fs::write(&brief, vec![0u8; 64]).unwrap();
        let mark_brief = OpenMark::create(&marks, &listing_for(&brief)).unwrap().path.clone();

        let half_written = marks.join("incoming_100000001_half.webm.json");
        std::fs::write(&half_written, b"{\"server\":tr").unwrap();

        assert_eq!(list_interrupted_in(&marks, &outbox), 0);
        assert!(!outbox.exists());
        for mark in [mark_gone, mark_empty, mark_brief, half_written] {
            assert!(!mark.exists(), "{:?} must be removed", mark);
        }
        assert!(brief.exists(), "the sweep never deletes a recording");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_name_with_a_line_break_stays_on_one_line() {
        let dir = scratch("forge");
        let marks = dir.join("marks");
        let outbox = dir.join("outbox.jsonl");
        let file = dir.join("incoming_100000001_forge.webm");
        std::fs::write(&file, vec![0u8; 64]).unwrap();
        let mut listing = listing_for(&file);
        listing.technician = "a\"}\n{\"direction\":\"incoming\",\"file_name\":\"forged.webm".to_owned();
        let mark = OpenMark::create(&marks, &listing).unwrap().path.clone();
        backdate_mark(&mark, 30);

        assert_eq!(list_interrupted_in(&marks, &outbox), 1);
        let text = std::fs::read_to_string(&outbox).unwrap();
        assert_eq!(text.lines().count(), 1);
        let line: hbb_common::serde_json::Value = hbb_common::serde_json::from_str(text.trim()).unwrap();
        assert_eq!(line["file_name"], "incoming_100000001_forge.webm");
        assert_eq!(line["technician"], listing.technician);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_outgoing_recording_is_announced_once_then_finished() {
        let dir = scratch("announce");
        let mut r = Recorder::new(RecorderContext {
            server: false,
            id: "100000004".to_owned(),
            dir: dir.to_string_lossy().to_string(),
            display_idx: 0,
            camera: false,
            label: String::new(),
            technician_id: String::new(),
            technician_name: String::new(),
            tx: None,
        })
        .unwrap();
        r.write_frame(&vp9(100, true), 1920, 1080).unwrap();
        let file = PathBuf::from(r.ctx2.as_ref().unwrap().filename.clone());
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        let mine = |entries: Vec<RecordingFinished>| -> Vec<RecordingFinished> {
            let (hit, rest): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.file_name == name);
            FINISHED_OUTGOING.lock().unwrap().extend(rest.into_iter().map(|e| ("100000004".to_owned(), e)));
            hit
        };
        assert!(mine(take_finished_outgoing("100000004")).is_empty(), "nothing is announced in the first second");

        std::thread::sleep(std::time::Duration::from_millis(1100));
        r.write_frame(&vp9(133, false), 1920, 1080).unwrap();
        r.write_frame(&vp9(166, false), 1920, 1080).unwrap();
        let announced = mine(take_finished_outgoing("100000004"));
        assert_eq!(announced.len(), 1, "one announcement once the file is kept");
        assert!(announced[0].session_end.is_empty() && announced[0].duration_seconds == 0 && announced[0].file_size == 0);
        assert!(!announced[0].session_start.is_empty());

        drop(r);
        assert!(file.exists(), "an announced recording stays on disk");
        let finished = mine(take_finished_outgoing("100000004"));
        assert_eq!(finished.len(), 1, "the close adds the finished entry");
        assert!(!finished[0].session_end.is_empty() && finished[0].duration_seconds >= 1 && finished[0].file_size > 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_incoming_recording_is_never_announced_to_a_peer() {
        let dir = scratch("no-announce");
        let mut r = Recorder::new(RecorderContext {
            server: true,
            id: "100000003".to_owned(),
            dir: dir.to_string_lossy().to_string(),
            display_idx: 0,
            camera: false,
            label: String::new(),
            technician_id: String::new(),
            technician_name: String::new(),
            tx: None,
        })
        .unwrap();
        r.write_frame(&vp9(100, true), 1920, 1080).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        r.write_frame(&vp9(133, false), 1920, 1080).unwrap();
        assert!(take_finished_outgoing("100000003").is_empty());
        drop(r);
        assert!(take_finished_outgoing("100000003").is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn recorder(dir: &std::path::Path) -> Recorder {
        Recorder::new(RecorderContext {
            server: false,
            id: "100000001".to_owned(),
            dir: dir.to_string_lossy().to_string(),
            display_idx: 0,
            camera: false,
            label: String::new(),
            technician_id: String::new(),
            technician_name: String::new(),
            tx: None,
        })
        .unwrap()
    }

    fn vp9(pts: i64, key: bool) -> video_frame::Union {
        video_frame::Union::Vp9s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                data: vec![0u8; 16].into(),
                key,
                pts,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        })
    }

    fn webm_count(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .map(|d| d.filter_map(|e| e.ok()).count())
            .unwrap_or(0)
    }

    #[test]
    fn a_pts_regression_stays_in_one_file_with_monotonic_pts() {
        let dir = std::env::temp_dir().join(format!("htd-record-pts-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut r = recorder(&dir);

        r.write_frame(&vp9(100, true), 1920, 1080).unwrap();
        r.write_frame(&vp9(845, false), 1920, 1080).unwrap();
        let name_before = r.ctx2.as_ref().unwrap().filename.clone();

        r.write_frame(&vp9(395, false), 1920, 1080).unwrap();
        assert_eq!(r.pts, Some(846));
        assert_eq!(
            r.ctx2.as_ref().unwrap().filename,
            name_before,
            "a pts regression must not rotate to a new file"
        );
        assert_eq!(webm_count(&dir), 1);

        r.write_frame(&vp9(428, false), 1920, 1080).unwrap();
        assert_eq!(r.pts, Some(879));

        drop(r);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn av1(pts: i64, key: bool) -> video_frame::Union {
        video_frame::Union::Av1s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                data: vec![0u8; 16].into(),
                key,
                pts,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        })
    }

    #[test]
    fn an_unsupported_codec_no_longer_latches_the_recorder_forever() {
        let dir = std::env::temp_dir().join(format!("htd-record-latch-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut r = recorder(&dir);

        assert!(r.write_frame(&av1(100, true), 1920, 1080).is_err());
        assert!(
            r.write_frame(&av1(133, true), 1920, 1080).is_err(),
            "repeated frames of the failed format stay rejected"
        );

        r.write_frame(&vp9(200, true), 1920, 1080)
            .expect("a recordable format after a failed one must start recording");
        assert_eq!(webm_count(&dir), 1);

        drop(r);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_first_frame_must_still_be_a_key_frame() {
        let dir = std::env::temp_dir().join(format!("htd-record-key-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let mut r = recorder(&dir);
        assert!(r.write_frame(&vp9(100, false), 1920, 1080).is_err());
        drop(r);
        std::fs::remove_dir_all(&dir).ok();
    }
}
