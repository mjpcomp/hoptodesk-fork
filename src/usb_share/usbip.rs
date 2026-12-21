use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{mpsc, Arc, Mutex};

pub const VERSION: u16 = 0x0111;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;
pub const CMD_SUBMIT: u32 = 1;
pub const CMD_UNLINK: u32 = 2;
pub const RET_SUBMIT: u32 = 3;
pub const RET_UNLINK: u32 = 4;
pub const HEADER_LEN: usize = 48;
pub const IMPORT_REQUEST_LEN: usize = 40;
pub const DEVICE_RECORD_LEN: usize = 312;
pub const IMPORT_REPLY_LEN: usize = 8 + DEVICE_RECORD_LEN;
pub const BUSID_LEN: usize = 32;
pub const MAX_TRANSFER_BYTES: u32 = 4 * 1024 * 1024;
pub const MAX_PENDING_REQUESTS: usize = 4096;
pub const DIR_OUT: u32 = 0;
pub const DIR_IN: u32 = 1;
pub const NOT_ISOCHRONOUS: u32 = 0xffff_ffff;

pub const EPIPE: i32 = -32;
pub const ENOENT: i32 = -2;
pub const ENODEV: i32 = -19;
pub const EINVAL: i32 = -22;
pub const EPROTO: i32 = -71;
pub const EOVERFLOW: i32 = -75;
pub const ETIMEDOUT: i32 = -110;
pub const ECONNRESET: i32 = -104;

pub const SPEED_LOW: u32 = 1;
pub const SPEED_FULL: u32 = 2;
pub const SPEED_HIGH: u32 = 3;
pub const SPEED_SUPER: u32 = 5;

pub const WINDOW_BYTES: u32 = 256 * 1024;
pub const CHUNK_BYTES: usize = 16 * 1024;
const WINDOW_UPDATE_BYTES: u32 = WINDOW_BYTES / 4;

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceRecord {
    pub speed: u32,
    pub vendor: u16,
    pub product: u16,
    pub bcd_device: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub configuration_value: u8,
    pub configurations: u8,
    pub interfaces: u8,
}

impl DeviceRecord {
    pub fn from_descriptors(device: &[u8], config: &[u8], speed: u32) -> Option<Self> {
        if device.len() < 18 || device[1] != 1 || config.len() < 9 || config[1] != 2 {
            return None;
        }
        Some(Self {
            speed,
            vendor: u16::from_le_bytes([device[8], device[9]]),
            product: u16::from_le_bytes([device[10], device[11]]),
            bcd_device: u16::from_le_bytes([device[12], device[13]]),
            class: device[4],
            subclass: device[5],
            protocol: device[6],
            configuration_value: config[5],
            configurations: device[17],
            interfaces: config[4],
        })
    }

    fn encode(&self, busid: &[u8; BUSID_LEN], out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + DEVICE_RECORD_LEN, 0);
        out[start + 256..start + 256 + BUSID_LEN].copy_from_slice(busid);
        let mut tail = Vec::with_capacity(24);
        put32(&mut tail, 1);
        put32(&mut tail, 2);
        put32(&mut tail, self.speed);
        tail.extend_from_slice(&self.vendor.to_be_bytes());
        tail.extend_from_slice(&self.product.to_be_bytes());
        tail.extend_from_slice(&self.bcd_device.to_be_bytes());
        tail.extend_from_slice(&[
            self.class,
            self.subclass,
            self.protocol,
            self.configuration_value,
            self.configurations,
            self.interfaces,
        ]);
        out[start + 288..start + 312].copy_from_slice(&tail);
    }

    fn decode(b: &[u8]) -> Self {
        Self {
            speed: be32(&b[296..]),
            vendor: be16(&b[300..]),
            product: be16(&b[302..]),
            bcd_device: be16(&b[304..]),
            class: b[306],
            subclass: b[307],
            protocol: b[308],
            configuration_value: b[309],
            configurations: b[310],
            interfaces: b[311],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submit {
    pub seqnum: u32,
    pub direction: u32,
    pub ep: u32,
    pub length: u32,
    pub setup: [u8; 8],
    pub data: Vec<u8>,
}

impl Submit {
    pub fn endpoint_address(&self) -> u8 {
        let number = (self.ep & 0x0f) as u8;
        if number != 0 && self.direction == DIR_IN {
            number | 0x80
        } else {
            number
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Submit(Submit),
    Unlink { seqnum: u32, victim: u32 },
}

pub fn import_request(busid: &[u8; BUSID_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(IMPORT_REQUEST_LEN);
    out.extend_from_slice(&VERSION.to_be_bytes());
    out.extend_from_slice(&OP_REQ_IMPORT.to_be_bytes());
    put32(&mut out, 0);
    out.extend_from_slice(busid);
    out
}

pub fn import_reply(busid: &[u8; BUSID_LEN], record: &DeviceRecord) -> Vec<u8> {
    let mut out = Vec::with_capacity(IMPORT_REPLY_LEN);
    out.extend_from_slice(&VERSION.to_be_bytes());
    out.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
    put32(&mut out, 0);
    record.encode(busid, &mut out);
    out
}

pub fn submit_command(s: &Submit) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + s.data.len());
    for v in [CMD_SUBMIT, s.seqnum, 0, s.direction, s.ep, 0, s.length, 0, NOT_ISOCHRONOUS, 0] {
        put32(&mut out, v);
    }
    out.extend_from_slice(&s.setup);
    out.extend_from_slice(&s.data);
    out
}

pub fn unlink_command(seqnum: u32, victim: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    for v in [CMD_UNLINK, seqnum, 0, 0, 0, victim] {
        put32(&mut out, v);
    }
    out.resize(HEADER_LEN, 0);
    out
}

pub fn ret_submit(seqnum: u32, status: i32, actual_length: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + data.len());
    for v in [RET_SUBMIT, seqnum, 0, 0, 0, status as u32, actual_length, 0, NOT_ISOCHRONOUS, 0] {
        put32(&mut out, v);
    }
    out.resize(HEADER_LEN, 0);
    out.extend_from_slice(data);
    out
}

pub fn ret_unlink(seqnum: u32, status: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    for v in [RET_UNLINK, seqnum, 0, 0, 0, status as u32] {
        put32(&mut out, v);
    }
    out.resize(HEADER_LEN, 0);
    out
}

fn take_busid(buf: &mut Vec<u8>) -> Result<Option<[u8; BUSID_LEN]>, &'static str> {
    if buf.len() < IMPORT_REQUEST_LEN {
        return Ok(None);
    }
    if be16(buf) != VERSION || be16(&buf[2..]) != OP_REQ_IMPORT || be32(&buf[4..]) != 0 {
        return Err("not a USB/IP import request");
    }
    let mut busid = [0u8; BUSID_LEN];
    busid.copy_from_slice(&buf[8..IMPORT_REQUEST_LEN]);
    buf.drain(..IMPORT_REQUEST_LEN);
    Ok(Some(busid))
}

fn take_command(buf: &mut Vec<u8>) -> Result<Option<Command>, &'static str> {
    if buf.len() < HEADER_LEN {
        return Ok(None);
    }
    match be32(buf) {
        CMD_SUBMIT => {
            let direction = be32(&buf[12..]);
            let length = be32(&buf[24..]);
            let packets = be32(&buf[32..]);
            if direction > DIR_IN || length > MAX_TRANSFER_BYTES {
                return Err("USB/IP request out of range");
            }
            if packets != 0 && packets != NOT_ISOCHRONOUS {
                return Err("isochronous transfers are not supported");
            }
            let payload = if direction == DIR_OUT { length as usize } else { 0 };
            if buf.len() < HEADER_LEN + payload {
                return Ok(None);
            }
            let mut setup = [0u8; 8];
            setup.copy_from_slice(&buf[40..48]);
            let submit = Submit {
                seqnum: be32(&buf[4..]),
                direction,
                ep: be32(&buf[16..]),
                length,
                setup,
                data: buf[HEADER_LEN..HEADER_LEN + payload].to_vec(),
            };
            buf.drain(..HEADER_LEN + payload);
            Ok(Some(Command::Submit(submit)))
        }
        CMD_UNLINK => {
            let command = Command::Unlink {
                seqnum: be32(&buf[4..]),
                victim: be32(&buf[20..]),
            };
            buf.drain(..HEADER_LEN);
            Ok(Some(command))
        }
        _ => Err("unknown USB/IP command"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    Input,
    Storage,
    Network,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassRights {
    pub input: bool,
    pub storage: bool,
    pub network: bool,
}

impl ClassRights {
    fn allows(&self, needs: Needs) -> bool {
        match needs {
            Needs::Input => self.input,
            Needs::Storage => self.storage,
            Needs::Network => self.network,
        }
    }
}

pub fn needs_for_class(class: u8, subclass: u8, protocol: u8) -> Option<Needs> {
    match (class, subclass, protocol) {
        (0x03, _, _) => Some(Needs::Input),
        (0x06, _, _) | (0x08, _, _) => Some(Needs::Storage),
        (0xe0, _, _) => Some(Needs::Network),
        (0xef, 0x04, _) => Some(Needs::Network),
        (0x02, 0x06 | 0x07 | 0x0c | 0x0d | 0x0e, _) => Some(Needs::Network),
        (0x02, 0x02, 0xff) => Some(Needs::Network),
        _ => None,
    }
}

pub fn descriptor_classes(bytes: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut classes = Vec::new();
    let mut at = 0;
    while at + 2 <= bytes.len() {
        let length = bytes[at] as usize;
        if length < 2 || at + length > bytes.len() {
            break;
        }
        let d = &bytes[at..at + length];
        match d[1] {
            4 if length >= 9 => classes.push((d[5], d[6], d[7])),
            11 if length >= 8 => classes.push((d[4], d[5], d[6])),
            _ => {}
        }
        at += length;
    }
    classes
}

fn vendor_reply_needs(bytes: &[u8]) -> Option<Needs> {
    if bytes.windows(5).any(|w| w == b"RNDIS") || bytes.windows(8).any(|w| w == b"BLUTUTH\0") {
        return Some(Needs::Network);
    }
    if bytes.windows(8).any(|w| w == b"MTP\0\0\0\0\0" || w == b"PTP\0\0\0\0\0") {
        return Some(Needs::Storage);
    }
    None
}

#[cfg(test)]
pub fn summary_needs(device_class: (u8, u8, u8), classes: &[(u8, u8, u8)]) -> Vec<Needs> {
    let mut needs = Vec::new();
    for (c, s, p) in std::iter::once(device_class).chain(classes.iter().copied()) {
        if let Some(n) = needs_for_class(c, s, p) {
            if !needs.contains(&n) {
                needs.push(n);
            }
        }
    }
    needs
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Protocol(&'static str),
    Needs(Needs),
}

struct Pending {
    direction: u32,
    length: u32,
    setup: Option<[u8; 8]>,
}

pub struct Guard {
    busid: [u8; BUSID_LEN],
    rights: ClassRights,
    from_driver: Vec<u8>,
    from_viewer: Vec<u8>,
    request_seen: bool,
    reply_seen: bool,
    pending: HashMap<u32, Pending>,
    unlinks: HashMap<u32, u32>,
    seen: Vec<Needs>,
    pub device: Option<DeviceRecord>,
}

impl Guard {
    pub fn new(busid: [u8; BUSID_LEN], rights: ClassRights) -> Self {
        Self {
            busid,
            rights,
            from_driver: Vec::new(),
            from_viewer: Vec::new(),
            request_seen: false,
            reply_seen: false,
            pending: HashMap::new(),
            unlinks: HashMap::new(),
            seen: Vec::new(),
            device: None,
        }
    }

    fn need(&mut self, needs: Needs) -> Result<(), Refusal> {
        if !self.rights.allows(needs) {
            return Err(Refusal::Needs(needs));
        }
        if !self.seen.contains(&needs) {
            self.seen.push(needs);
        }
        Ok(())
    }

    fn check(&mut self, class: (u8, u8, u8)) -> Result<(), Refusal> {
        match needs_for_class(class.0, class.1, class.2) {
            Some(needs) => self.need(needs),
            None => Ok(()),
        }
    }

    pub fn set_rights(&mut self, rights: ClassRights) -> Result<(), Refusal> {
        self.rights = rights;
        match self.seen.iter().find(|needs| !rights.allows(**needs)) {
            Some(needs) => Err(Refusal::Needs(*needs)),
            None => Ok(()),
        }
    }

    pub fn driver_bytes(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        self.from_driver.extend_from_slice(bytes);
        let mut out = Vec::new();
        if !self.request_seen {
            match take_busid(&mut self.from_driver).map_err(Refusal::Protocol)? {
                None => return Ok(out),
                Some(busid) if busid == self.busid => {
                    self.request_seen = true;
                    out.extend_from_slice(&import_request(&busid));
                }
                Some(_) => return Err(Refusal::Protocol("unexpected bus ID")),
            }
        }
        while let Some(command) = take_command(&mut self.from_driver).map_err(Refusal::Protocol)? {
            if self.pending.len() + self.unlinks.len() >= MAX_PENDING_REQUESTS {
                return Err(Refusal::Protocol("too many USB requests"));
            }
            match command {
                Command::Submit(s) => {
                    let setup = if s.ep == 0 { Some(s.setup) } else { None };
                    let pending = Pending {
                        direction: s.direction,
                        length: s.length,
                        setup,
                    };
                    if self.pending.insert(s.seqnum, pending).is_some() {
                        return Err(Refusal::Protocol("repeated USB request number"));
                    }
                    out.extend_from_slice(&submit_command(&s));
                }
                Command::Unlink { seqnum, victim } => {
                    self.unlinks.insert(seqnum, victim);
                    out.extend_from_slice(&unlink_command(seqnum, victim));
                }
            }
        }
        Ok(out)
    }

    pub fn viewer_bytes(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        self.from_viewer.extend_from_slice(bytes);
        let mut out = Vec::new();
        if !self.reply_seen {
            if !self.request_seen {
                return Err(Refusal::Protocol("USB data before the import request"));
            }
            if self.from_viewer.len() < 8 {
                return Ok(out);
            }
            let b = &self.from_viewer;
            if be16(b) != VERSION || be16(&b[2..]) != OP_REP_IMPORT || be32(&b[4..]) != 0 {
                return Err(Refusal::Protocol("the USB device could not be shared"));
            }
            if b.len() < IMPORT_REPLY_LEN {
                return Ok(out);
            }
            let record = DeviceRecord::decode(&b[8..IMPORT_REPLY_LEN]);
            self.check((record.class, record.subclass, record.protocol))?;
            out.extend_from_slice(&import_reply(&self.busid, &record));
            self.device = Some(record);
            self.from_viewer.drain(..IMPORT_REPLY_LEN);
            self.reply_seen = true;
        }
        while self.from_viewer.len() >= HEADER_LEN {
            let b = &self.from_viewer;
            let seqnum = be32(&b[4..]);
            match be32(b) {
                RET_SUBMIT => {
                    let Some(pending) = self.pending.get(&seqnum) else {
                        return Err(Refusal::Protocol("reply to an unknown USB request"));
                    };
                    let (length, direction, setup) = (pending.length, pending.direction, pending.setup);
                    let status = be32(&b[20..]) as i32;
                    let actual = be32(&b[24..]);
                    let packets = be32(&b[32..]);
                    if actual > length || (packets != 0 && packets != NOT_ISOCHRONOUS) {
                        return Err(Refusal::Protocol("USB reply out of range"));
                    }
                    let payload = if direction == DIR_IN { actual as usize } else { 0 };
                    if b.len() < HEADER_LEN + payload {
                        break;
                    }
                    if status == 0 {
                        if let Some(setup) = setup {
                            let data = b[HEADER_LEN..HEADER_LEN + payload].to_vec();
                            self.inspect_control_reply(setup, &data)?;
                        }
                    }
                    self.pending.remove(&seqnum);
                    out.extend_from_slice(&self.from_viewer[..HEADER_LEN + payload]);
                    self.from_viewer.drain(..HEADER_LEN + payload);
                }
                RET_UNLINK => {
                    let Some(victim) = self.unlinks.remove(&seqnum) else {
                        return Err(Refusal::Protocol("reply to an unknown USB cancel"));
                    };
                    if be32(&b[20..]) != 0 {
                        self.pending.remove(&victim);
                    }
                    out.extend_from_slice(&self.from_viewer[..HEADER_LEN]);
                    self.from_viewer.drain(..HEADER_LEN);
                }
                _ => return Err(Refusal::Protocol("unknown USB/IP reply")),
            }
        }
        Ok(out)
    }

    fn inspect_control_reply(&mut self, setup: [u8; 8], data: &[u8]) -> Result<(), Refusal> {
        let request_type = setup[0];
        let request = setup[1];
        let descriptor_type = setup[3];
        if request_type & 0x80 == 0 {
            return Ok(());
        }
        if request_type & 0x60 == 0x40 {
            if let Some(needs) = vendor_reply_needs(data) {
                self.need(needs)?;
            }
        }
        if request_type != 0x80 || request != 6 {
            return Ok(());
        }
        match descriptor_type {
            1 if data.len() >= 7 => self.check((data[4], data[5], data[6])),
            2 | 7 => {
                for class in descriptor_classes(data) {
                    self.check(class)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

pub struct Done {
    pub data: Vec<u8>,
    pub length: u32,
}

pub trait Backend: Send + Sync + 'static {
    fn speed(&self) -> u32;
    fn control(&self, setup: [u8; 8], out: &[u8]) -> Result<Vec<u8>, i32>;
    fn transfer(&self, endpoint: u8, out: &[u8], in_len: u32) -> Result<Done, i32>;
    fn abort(&self, endpoint: u8);
    fn select_alternate(&self, interface: u8, alternate: u8) -> Result<(), i32>;
    fn clear_halt(&self, endpoint: u8) -> Result<(), i32>;
}

pub fn read_descriptors(backend: &dyn Backend) -> Result<(Vec<u8>, Vec<u8>), i32> {
    let device = backend.control([0x80, 6, 0, 1, 0, 0, 18, 0], &[])?;
    let head = backend.control([0x80, 6, 0, 2, 0, 0, 9, 0], &[])?;
    if device.len() < 18 || head.len() < 4 {
        return Err(EPROTO);
    }
    let total = u16::from_le_bytes([head[2], head[3]]);
    let [lo, hi] = total.to_le_bytes();
    let config = backend.control([0x80, 6, 0, 2, 0, 0, lo, hi], &[])?;
    Ok((device, config))
}

type Output = Box<dyn Fn(Vec<u8>) + Send + Sync>;

#[derive(Default)]
struct Book {
    waiting: HashMap<u32, u8>,
    running: HashMap<u8, u32>,
    cancelled: HashSet<u32>,
    closed: bool,
}

struct Shared {
    book: Mutex<Book>,
    output: Output,
}

pub struct Server {
    backend: Arc<dyn Backend>,
    record: DeviceRecord,
    shared: Arc<Shared>,
    input: Vec<u8>,
    imported: bool,
    lanes: HashMap<u8, mpsc::Sender<Submit>>,
}

impl Server {
    pub fn new(backend: Arc<dyn Backend>, record: DeviceRecord, output: Output) -> Self {
        Self {
            backend,
            record,
            shared: Arc::new(Shared {
                book: Mutex::new(Book::default()),
                output,
            }),
            input: Vec::new(),
            imported: false,
            lanes: HashMap::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        self.input.extend_from_slice(bytes);
        if !self.imported {
            let Some(busid) = take_busid(&mut self.input)? else {
                return Ok(());
            };
            self.imported = true;
            (self.shared.output)(import_reply(&busid, &self.record));
        }
        while let Some(command) = take_command(&mut self.input)? {
            match command {
                Command::Submit(s) => self.submit(s),
                Command::Unlink { seqnum, victim } => self.unlink(seqnum, victim),
            }
        }
        Ok(())
    }

    fn submit(&mut self, s: Submit) {
        let lane = s.endpoint_address();
        self.shared.book.lock().unwrap().waiting.insert(s.seqnum, lane);
        let sender = self.lanes.entry(lane).or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<Submit>();
            let backend = self.backend.clone();
            let shared = self.shared.clone();
            std::thread::spawn(move || run_lane(lane, backend, shared, rx));
            tx
        });
        let _ = sender.send(s);
    }

    fn unlink(&mut self, seqnum: u32, victim: u32) {
        let mut book = self.shared.book.lock().unwrap();
        let status = match book.waiting.remove(&victim) {
            Some(lane) => {
                book.cancelled.insert(victim);
                if book.running.get(&lane) == Some(&victim) && lane != 0 {
                    self.backend.abort(lane);
                }
                ECONNRESET
            }
            None => 0,
        };
        (self.shared.output)(ret_unlink(seqnum, status));
    }

    pub fn shutdown(&mut self) {
        let running: Vec<u8> = {
            let mut book = self.shared.book.lock().unwrap();
            book.closed = true;
            book.running.keys().copied().collect()
        };
        self.lanes.clear();
        for lane in running.into_iter().filter(|l| *l != 0) {
            self.backend.abort(lane);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_lane(lane: u8, backend: Arc<dyn Backend>, shared: Arc<Shared>, rx: mpsc::Receiver<Submit>) {
    while let Ok(s) = rx.recv() {
        {
            let mut book = shared.book.lock().unwrap();
            if book.closed {
                return;
            }
            if book.cancelled.remove(&s.seqnum) {
                continue;
            }
            book.running.insert(lane, s.seqnum);
        }
        let result = perform(backend.as_ref(), &s);
        let mut book = shared.book.lock().unwrap();
        book.running.remove(&lane);
        if book.closed {
            return;
        }
        if book.cancelled.remove(&s.seqnum) {
            continue;
        }
        book.waiting.remove(&s.seqnum);
        let frame = match result {
            Ok(done) => ret_submit(s.seqnum, 0, done.length, &done.data),
            Err(status) => ret_submit(s.seqnum, status, 0, &[]),
        };
        (shared.output)(frame);
    }
}

fn perform(backend: &dyn Backend, s: &Submit) -> Result<Done, i32> {
    let lane = s.endpoint_address();
    if lane != 0 {
        return backend.transfer(lane, &s.data, s.length);
    }
    let setup = s.setup;
    let value = u16::from_le_bytes([setup[2], setup[3]]);
    let index = u16::from_le_bytes([setup[4], setup[5]]);
    let written = Done {
        data: Vec::new(),
        length: s.data.len() as u32,
    };
    match (setup[0], setup[1]) {
        (0x00, 9) => Ok(written),
        (0x01, 11) => backend
            .select_alternate(index as u8, value as u8)
            .map(|_| written),
        (0x02, 1) if value == 0 => backend.clear_halt(index as u8).map(|_| written),
        _ => {
            let data = backend.control(setup, &s.data)?;
            if setup[0] & 0x80 != 0 {
                let mut data = data;
                data.truncate(s.length as usize);
                Ok(Done {
                    length: data.len() as u32,
                    data,
                })
            } else {
                Ok(written)
            }
        }
    }
}

#[derive(Default)]
pub struct Outbox {
    queue: VecDeque<Vec<u8>>,
    queued_bytes: usize,
    credit: u32,
}

impl Outbox {
    pub fn new() -> Self {
        Self {
            credit: WINDOW_BYTES,
            ..Default::default()
        }
    }

    pub fn push(&mut self, mut bytes: Vec<u8>) {
        while bytes.len() > CHUNK_BYTES {
            let rest = bytes.split_off(CHUNK_BYTES);
            self.queued_bytes += bytes.len();
            self.queue.push_back(bytes);
            bytes = rest;
        }
        if !bytes.is_empty() {
            self.queued_bytes += bytes.len();
            self.queue.push_back(bytes);
        }
    }

    pub fn grant(&mut self, bytes: u32) -> bool {
        match self.credit.checked_add(bytes) {
            Some(total) if total <= WINDOW_BYTES => {
                self.credit = total;
                true
            }
            _ => false,
        }
    }

    pub fn ready(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(front) = self.queue.front_mut() {
            if self.credit == 0 {
                break;
            }
            let take = front.len().min(self.credit as usize);
            let chunk = if take == front.len() {
                self.queue.pop_front().unwrap()
            } else {
                let rest = front.split_off(take);
                std::mem::replace(front, rest)
            };
            self.credit -= chunk.len() as u32;
            self.queued_bytes -= chunk.len();
            out.push(chunk);
        }
        out
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }
}

#[derive(Default)]
pub struct Inbox {
    outstanding: u32,
    consumed: u32,
}

impl Inbox {
    pub fn receive(&mut self, bytes: usize) -> bool {
        match self.outstanding.checked_add(bytes as u32) {
            Some(total) if total <= WINDOW_BYTES => {
                self.outstanding = total;
                true
            }
            _ => false,
        }
    }

    pub fn consume(&mut self, bytes: usize) -> Option<u32> {
        let bytes = (bytes as u32).min(self.outstanding);
        self.outstanding -= bytes;
        self.consumed += bytes;
        if self.consumed >= WINDOW_UPDATE_BYTES || self.outstanding == 0 && self.consumed > 0 {
            Some(std::mem::take(&mut self.consumed))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const BUSID: [u8; BUSID_LEN] = *b"hop-1234567890abcdef\0\0\0\0\0\0\0\0\0\0\0\0";

    const KEYBOARD_DEVICE: [u8; 18] = [18, 1, 0, 2, 0, 0, 0, 8, 0x27, 0x06, 0x01, 0, 0, 1, 1, 2, 3, 1];
    const KEYBOARD_CONFIG: [u8; 34] = [
        9, 2, 34, 0, 1, 1, 0, 0xa0, 50, 9, 4, 0, 0, 1, 3, 1, 1, 0, 9, 0x21, 0x11, 1, 0, 1, 0x22, 63,
        0, 7, 5, 0x81, 3, 8, 0, 10,
    ];
    const SERIAL_CONFIG: [u8; 32] = [
        9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 0xff, 0xff, 0xff, 0, 7, 5, 0x81, 2, 64, 0, 0,
        7, 5, 0x02, 2, 64, 0, 0,
    ];

    fn record() -> DeviceRecord {
        DeviceRecord::from_descriptors(&KEYBOARD_DEVICE, &KEYBOARD_CONFIG, SPEED_FULL).unwrap()
    }

    fn control_in(seqnum: u32, setup: [u8; 8], length: u32) -> Vec<u8> {
        submit_command(&Submit {
            seqnum,
            direction: DIR_IN,
            ep: 0,
            length,
            setup,
            data: Vec::new(),
        })
    }

    fn guard(rights: ClassRights) -> Guard {
        let mut g = Guard::new(BUSID, rights);
        let forwarded = g.driver_bytes(&import_request(&BUSID)).unwrap();
        assert_eq!(forwarded.len(), IMPORT_REQUEST_LEN);
        let serial = DeviceRecord {
            class: 0,
            ..record()
        };
        let reply = g.viewer_bytes(&import_reply(&BUSID, &serial)).unwrap();
        assert_eq!(reply.len(), IMPORT_REPLY_LEN);
        g
    }

    #[test]
    fn record_round_trip() {
        let r = record();
        let bytes = import_reply(&BUSID, &r);
        assert_eq!(bytes.len(), IMPORT_REPLY_LEN);
        assert_eq!(DeviceRecord::decode(&bytes[8..]), r);
        assert_eq!((r.vendor, r.product, r.interfaces), (0x0627, 1, 1));
    }

    #[test]
    fn guard_refuses_a_wrong_bus_id() {
        let mut g = Guard::new(BUSID, ClassRights::default());
        let mut other = BUSID;
        other[0] = b'x';
        assert_eq!(
            g.driver_bytes(&import_request(&other)),
            Err(Refusal::Protocol("unexpected bus ID"))
        );
    }

    #[test]
    fn guard_waits_for_whole_frames() {
        let mut g = Guard::new(BUSID, ClassRights::default());
        let req = import_request(&BUSID);
        assert!(g.driver_bytes(&req[..10]).unwrap().is_empty());
        assert_eq!(g.driver_bytes(&req[10..]).unwrap().len(), IMPORT_REQUEST_LEN);
    }

    #[test]
    fn guard_refuses_a_keyboard_without_the_input_right() {
        let mut g = guard(ClassRights::default());
        g.driver_bytes(&control_in(7, [0x80, 6, 0, 2, 0, 0, 34, 0], 34)).unwrap();
        let reply = ret_submit(7, 0, 34, &KEYBOARD_CONFIG);
        assert!(g.viewer_bytes(&reply[..50]).unwrap().is_empty());
        assert_eq!(g.viewer_bytes(&reply[50..]), Err(Refusal::Needs(Needs::Input)));
    }

    #[test]
    fn guard_passes_a_keyboard_with_the_input_right() {
        let mut g = guard(ClassRights {
            input: true,
            ..Default::default()
        });
        g.driver_bytes(&control_in(7, [0x80, 6, 0, 2, 0, 0, 34, 0], 34)).unwrap();
        let reply = ret_submit(7, 0, 34, &KEYBOARD_CONFIG);
        assert_eq!(g.viewer_bytes(&reply).unwrap(), reply);
    }

    #[test]
    fn guard_closes_a_keyboard_when_the_input_right_goes() {
        let mut g = guard(ClassRights {
            input: true,
            storage: true,
            ..Default::default()
        });
        g.driver_bytes(&control_in(7, [0x80, 6, 0, 2, 0, 0, 34, 0], 34)).unwrap();
        g.viewer_bytes(&ret_submit(7, 0, 34, &KEYBOARD_CONFIG)).unwrap();
        assert!(g
            .set_rights(ClassRights {
                input: true,
                ..Default::default()
            })
            .is_ok());
        assert!(matches!(
            g.set_rights(ClassRights::default()),
            Err(Refusal::Needs(Needs::Input))
        ));
    }

    #[test]
    fn guard_passes_a_vendor_serial_adapter() {
        let mut g = guard(ClassRights::default());
        g.driver_bytes(&control_in(3, [0x80, 6, 0, 2, 0, 0, 32, 0], 255)).unwrap();
        let reply = ret_submit(3, 0, 32, &SERIAL_CONFIG);
        assert_eq!(g.viewer_bytes(&reply).unwrap(), reply);
    }

    #[test]
    fn guard_refuses_a_reply_longer_than_asked() {
        let mut g = guard(ClassRights::default());
        g.driver_bytes(&control_in(3, [0x80, 6, 0, 1, 0, 0, 18, 0], 18)).unwrap();
        let reply = ret_submit(3, 0, 64, &[0u8; 64]);
        assert_eq!(
            g.viewer_bytes(&reply),
            Err(Refusal::Protocol("USB reply out of range"))
        );
    }

    #[test]
    fn guard_refuses_unknown_replies_and_rndis_hints() {
        let mut g = guard(ClassRights::default());
        assert!(g.viewer_bytes(&ret_submit(99, 0, 0, &[])).is_err());
        let mut g = guard(ClassRights::default());
        g.driver_bytes(&control_in(4, [0xc0, 0x20, 0, 0, 4, 0, 40, 0], 40)).unwrap();
        let mut compat = vec![0u8; 40];
        compat[18..23].copy_from_slice(b"RNDIS");
        assert_eq!(
            g.viewer_bytes(&ret_submit(4, 0, 40, &compat)),
            Err(Refusal::Needs(Needs::Network))
        );
    }

    #[test]
    fn guard_counts_phones_and_cameras_as_storage() {
        assert_eq!(needs_for_class(0x06, 0x01, 0x01), Some(Needs::Storage));
        let mut g = guard(ClassRights {
            input: true,
            network: true,
            ..Default::default()
        });
        g.driver_bytes(&control_in(5, [0xc0, 0x20, 0, 0, 4, 0, 40, 0], 40)).unwrap();
        let mut compat = vec![0u8; 40];
        compat[18..21].copy_from_slice(b"MTP");
        assert_eq!(
            g.viewer_bytes(&ret_submit(5, 0, 40, &compat)),
            Err(Refusal::Needs(Needs::Storage))
        );
    }

    #[test]
    fn guard_refuses_a_storage_device_record_without_file_rights() {
        let mut g = Guard::new(BUSID, ClassRights::default());
        g.driver_bytes(&import_request(&BUSID)).unwrap();
        let storage = DeviceRecord {
            class: 8,
            ..record()
        };
        assert_eq!(
            g.viewer_bytes(&import_reply(&BUSID, &storage)),
            Err(Refusal::Needs(Needs::Storage))
        );
    }

    #[test]
    fn guard_tracks_cancelled_requests() {
        let mut g = guard(ClassRights::default());
        g.driver_bytes(&submit_command(&Submit {
            seqnum: 10,
            direction: DIR_IN,
            ep: 1,
            length: 8,
            setup: [0; 8],
            data: Vec::new(),
        }))
        .unwrap();
        g.driver_bytes(&unlink_command(11, 10)).unwrap();
        g.viewer_bytes(&ret_unlink(11, ECONNRESET)).unwrap();
        assert!(g.viewer_bytes(&ret_submit(10, 0, 0, &[])).is_err());
    }

    #[test]
    fn guard_refuses_isochronous_requests() {
        let mut g = guard(ClassRights::default());
        let mut frame = submit_command(&Submit {
            seqnum: 1,
            direction: DIR_IN,
            ep: 1,
            length: 8,
            setup: [0; 8],
            data: Vec::new(),
        });
        frame[32..36].copy_from_slice(&4u32.to_be_bytes());
        assert!(g.driver_bytes(&frame).is_err());
    }

    #[test]
    fn classes_from_descriptors() {
        assert_eq!(descriptor_classes(&KEYBOARD_CONFIG), vec![(3, 1, 1)]);
        assert_eq!(descriptor_classes(&KEYBOARD_CONFIG[..9]), vec![]);
        assert_eq!(descriptor_classes(&KEYBOARD_CONFIG[..20]), vec![(3, 1, 1)]);
        assert_eq!(
            summary_needs((0, 0, 0), &[(8, 6, 0x50), (3, 0, 0)]),
            vec![Needs::Storage, Needs::Input]
        );
        assert_eq!(needs_for_class(0x02, 0x02, 0x01), None);
    }

    struct FakeDevice {
        interrupt_gate: Mutex<mpsc::Receiver<()>>,
        aborted: Mutex<Vec<u8>>,
    }

    impl Backend for FakeDevice {
        fn speed(&self) -> u32 {
            SPEED_FULL
        }

        fn control(&self, setup: [u8; 8], _out: &[u8]) -> Result<Vec<u8>, i32> {
            match (setup[0], setup[1], setup[3]) {
                (0x80, 6, 1) => Ok(KEYBOARD_DEVICE.to_vec()),
                (0x80, 6, 2) => Ok(KEYBOARD_CONFIG.to_vec()),
                (0x21, 0x0a, _) => Ok(Vec::new()),
                _ => Err(EPIPE),
            }
        }

        fn transfer(&self, endpoint: u8, _out: &[u8], in_len: u32) -> Result<Done, i32> {
            if endpoint == 0x81 {
                return match self.interrupt_gate.lock().unwrap().recv_timeout(Duration::from_secs(5)) {
                    Ok(()) => Ok(Done {
                        data: vec![1; in_len.min(8) as usize],
                        length: in_len.min(8),
                    }),
                    Err(_) => Err(ENOENT),
                };
            }
            Err(EPIPE)
        }

        fn abort(&self, endpoint: u8) {
            self.aborted.lock().unwrap().push(endpoint);
        }

        fn select_alternate(&self, _interface: u8, _alternate: u8) -> Result<(), i32> {
            Ok(())
        }

        fn clear_halt(&self, _endpoint: u8) -> Result<(), i32> {
            Ok(())
        }
    }

    fn server() -> (Server, mpsc::Receiver<Vec<u8>>, mpsc::Sender<()>, Arc<FakeDevice>) {
        let (gate_tx, gate_rx) = mpsc::channel();
        let device = Arc::new(FakeDevice {
            interrupt_gate: Mutex::new(gate_rx),
            aborted: Mutex::new(Vec::new()),
        });
        let (device_desc, config) = read_descriptors(device.as_ref()).unwrap();
        let record = DeviceRecord::from_descriptors(&device_desc, &config, device.speed()).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let s = Server::new(
            device.clone(),
            record,
            Box::new(move |frame| {
                let _ = tx.lock().unwrap().send(frame);
            }),
        );
        (s, rx, gate_tx, device)
    }

    fn next(rx: &mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    #[test]
    fn server_imports_and_answers_through_a_guard() {
        let (mut s, rx, _gate, _dev) = server();
        let mut g = guard_without_import(ClassRights {
            input: true,
            ..Default::default()
        });
        let to_viewer = g.driver_bytes(&import_request(&BUSID)).unwrap();
        s.feed(&to_viewer).unwrap();
        let reply = next(&rx);
        assert_eq!(g.viewer_bytes(&reply).unwrap(), reply);
        let cmd = g.driver_bytes(&control_in(1, [0x80, 6, 0, 1, 0, 0, 18, 0], 18)).unwrap();
        s.feed(&cmd).unwrap();
        let ret = next(&rx);
        assert_eq!(be32(&ret[24..]), 18);
        assert_eq!(&ret[HEADER_LEN..], &KEYBOARD_DEVICE);
        assert_eq!(g.viewer_bytes(&ret).unwrap(), ret);
        s.feed(&control_in(2, [0x80, 6, 0, 3, 0, 0, 255, 0], 255)).unwrap();
        assert_eq!(be32(&next(&rx)[20..]) as i32, EPIPE);
        s.feed(&submit_command(&Submit {
            seqnum: 3,
            direction: DIR_OUT,
            ep: 0,
            length: 0,
            setup: [0, 9, 1, 0, 0, 0, 0, 0],
            data: Vec::new(),
        }))
        .unwrap();
        assert_eq!(be32(&next(&rx)[20..]), 0);
    }

    fn guard_without_import(rights: ClassRights) -> Guard {
        Guard::new(BUSID, rights)
    }

    #[test]
    fn server_cancels_a_waiting_interrupt_read() {
        let (mut s, rx, gate, dev) = server();
        s.feed(&import_request(&BUSID)).unwrap();
        next(&rx);
        s.feed(&submit_command(&Submit {
            seqnum: 5,
            direction: DIR_IN,
            ep: 1,
            length: 8,
            setup: [0; 8],
            data: Vec::new(),
        }))
        .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        s.feed(&unlink_command(6, 5)).unwrap();
        let ret = next(&rx);
        assert_eq!((be32(&ret), be32(&ret[20..]) as i32), (RET_UNLINK, ECONNRESET));
        assert_eq!(dev.aborted.lock().unwrap().as_slice(), &[0x81]);
        gate.send(()).unwrap();
        s.feed(&submit_command(&Submit {
            seqnum: 7,
            direction: DIR_IN,
            ep: 1,
            length: 8,
            setup: [0; 8],
            data: Vec::new(),
        }))
        .unwrap();
        gate.send(()).unwrap();
        let ret = next(&rx);
        assert_eq!((be32(&ret), be32(&ret[4..])), (RET_SUBMIT, 7));
        s.feed(&unlink_command(8, 7)).unwrap();
        assert_eq!(be32(&next(&rx)[20..]), 0);
    }

    #[test]
    fn outbox_respects_the_window() {
        let mut o = Outbox::new();
        o.push(vec![0; WINDOW_BYTES as usize + 100]);
        let sent: usize = o.ready().iter().map(|c| c.len()).sum();
        assert_eq!(sent, WINDOW_BYTES as usize);
        assert!(o.ready().is_empty());
        assert!(o.grant(100));
        assert_eq!(o.ready().iter().map(|c| c.len()).sum::<usize>(), 100);
        assert!(o.ready().iter().all(|c| c.len() <= CHUNK_BYTES));
        assert!(!o.grant(WINDOW_BYTES + 1));
    }

    #[test]
    fn inbox_grants_back_what_was_used() {
        let mut i = Inbox::default();
        assert!(i.receive(WINDOW_BYTES as usize));
        assert!(!i.receive(1));
        assert_eq!(i.consume(1000), None);
        assert_eq!(i.consume(WINDOW_UPDATE_BYTES as usize), Some(WINDOW_UPDATE_BYTES + 1000));
        assert!(i.receive(1));
    }
}
