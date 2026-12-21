use super::usbip::{self, Backend, Done};
use hbb_common::{libc, log};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub const LAST_KEYBOARD: &str = "This is the only keyboard on this computer.";
pub const LAST_MOUSE: &str = "This is the only mouse on this computer.";
pub const NOT_SUPPORTED: &str = "Webcams and audio devices cannot be shared yet.";
pub const SWITCH_FAILED: &str = "Could not take this USB device from its driver.";
pub const IN_USE: &str = "Close the files and programs that use this USB device, then try again.";
pub const OPEN_FAILED: &str = "Could not open this USB device.";

const SYS_DEVICES: &str = "/sys/bus/usb/devices";
const DRIVERS_PROBE: &str = "/sys/bus/usb/drivers_probe";
const INPUT_DEVICES: &str = "/proc/bus/input/devices";
const KEY_A: u32 = 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDevice {
    pub instance_id: String,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub classes: Vec<u8>,
    pub refusal: Option<&'static str>,
    pub input: bool,
}

pub fn valid_instance(instance: &str) -> bool {
    !instance.is_empty()
        && instance.len() <= 32
        && instance.contains('-')
        && instance.chars().all(|c| c.is_ascii_digit() || c == '-' || c == '.')
}

fn sys_path(instance: &str) -> PathBuf {
    Path::new(SYS_DEVICES).join(instance)
}

fn attr(path: &Path, name: &str) -> String {
    fs::read_to_string(path.join(name)).unwrap_or_default().trim().to_owned()
}

fn hex_u16(text: &str) -> u16 {
    u16::from_str_radix(text, 16).unwrap_or(0)
}

fn hex_u8(text: &str) -> Option<u8> {
    u8::from_str_radix(text, 16).ok()
}

fn tidy(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn interface_names(instance: &str) -> Vec<String> {
    let prefix = format!("{}:", instance);
    let mut names: Vec<String> = fs::read_dir(SYS_DEVICES)
        .map(|dir| {
            dir.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.starts_with(&prefix))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn class_codes(instance: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let device = sys_path(instance);
    if let Some(code) = hex_u8(&attr(&device, "bDeviceClass")).filter(|c| *c != 0) {
        out.push(code);
    }
    for name in interface_names(instance) {
        if let Some(code) = hex_u8(&attr(&sys_path(&name), "bInterfaceClass")) {
            if !out.contains(&code) {
                out.push(code);
            }
        }
    }
    out
}

fn device_name(path: &Path, vendor: u16, product: u16) -> String {
    let maker = tidy(&attr(path, "manufacturer"));
    let model = tidy(&attr(path, "product"));
    let name = if model.is_empty() {
        maker
    } else if maker.is_empty() || model.to_lowercase().contains(&maker.to_lowercase()) {
        model
    } else {
        format!("{} {}", maker, model)
    };
    if name.is_empty() {
        format!("USB {:04x}:{:04x}", vendor, product)
    } else {
        super::clean_name(&name)
    }
}

pub fn parse_input_devices(text: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut keyboards = Vec::new();
    let mut mice = Vec::new();
    for block in text.split("\n\n") {
        let mut sysfs = None;
        let mut handlers = Vec::new();
        let mut has_letters = false;
        for line in block.lines() {
            if let Some(path) = line.strip_prefix("S: Sysfs=") {
                sysfs = Some(PathBuf::from(format!("/sys{}", path.trim())));
            } else if let Some(list) = line.strip_prefix("H: Handlers=") {
                handlers = list.split_whitespace().map(str::to_owned).collect();
            } else if let Some(bits) = line.strip_prefix("B: KEY=") {
                has_letters = bits
                    .split_whitespace()
                    .last()
                    .and_then(|w| u64::from_str_radix(w, 16).ok())
                    .map_or(false, |w| (w >> KEY_A) & 1 == 1);
            }
        }
        let Some(path) = sysfs else { continue };
        if handlers.iter().any(|h| h == "kbd") && has_letters {
            keyboards.push(path.clone());
        }
        if handlers.iter().any(|h| h.starts_with("mouse")) {
            mice.push(path);
        }
    }
    (keyboards, mice)
}

fn input_devices() -> (Vec<PathBuf>, Vec<PathBuf>) {
    parse_input_devices(&fs::read_to_string(INPUT_DEVICES).unwrap_or_default())
}

pub fn refusal_for(classes: &[u8], under: &Path, keyboards: &[PathBuf], mice: &[PathBuf]) -> Option<&'static str> {
    let only = |all: &[PathBuf]| !all.is_empty() && all.iter().all(|p| p.starts_with(under));
    if classes.iter().any(|c| *c == 0x01 || *c == 0x0e) {
        Some(NOT_SUPPORTED)
    } else if only(keyboards) {
        Some(LAST_KEYBOARD)
    } else if only(mice) {
        Some(LAST_MOUSE)
    } else {
        None
    }
}

pub fn list_devices() -> Vec<LocalDevice> {
    let Ok(dir) = fs::read_dir(SYS_DEVICES) else {
        return Vec::new();
    };
    let (keyboards, mice) = input_devices();
    let shared: Vec<String> = journal().into_iter().map(|e| e.instance).collect();
    let mut out = Vec::new();
    for entry in dir.flatten() {
        let Ok(instance) = entry.file_name().into_string() else { continue };
        if !valid_instance(&instance) {
            continue;
        }
        let path = sys_path(&instance);
        let classes = class_codes(&instance);
        if classes.contains(&0x09) {
            continue;
        }
        let real = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let input = keyboards.iter().chain(mice.iter()).any(|p| p.starts_with(&real));
        let refusal = if shared.contains(&instance) {
            None
        } else {
            refusal_for(&classes, &real, &keyboards, &mice)
        };
        let vendor = hex_u16(&attr(&path, "idVendor"));
        let product = hex_u16(&attr(&path, "idProduct"));
        out.push(LocalDevice {
            name: device_name(&path, vendor, product),
            vendor,
            product,
            classes,
            refusal,
            input,
            instance_id: instance,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn node_of(instance: &str) -> Option<PathBuf> {
    let path = sys_path(instance);
    let bus: u32 = attr(&path, "busnum").parse().ok()?;
    let dev: u32 = attr(&path, "devnum").parse().ok()?;
    Some(PathBuf::from(format!("/dev/bus/usb/{:03}/{:03}", bus, dev)))
}

fn storage_in_use(instance: &str) -> bool {
    let Ok(device) = fs::canonicalize(sys_path(instance)) else {
        return false;
    };
    let mut names = Vec::new();
    for disk in fs::read_dir("/sys/block").map(|d| d.flatten().collect::<Vec<_>>()).unwrap_or_default() {
        let Ok(real) = fs::canonicalize(disk.path()) else { continue };
        if !real.starts_with(&device) {
            continue;
        }
        let Ok(disk_name) = disk.file_name().into_string() else { continue };
        let mut parts = vec![(disk_name.clone(), disk.path())];
        for part in fs::read_dir(disk.path()).map(|d| d.flatten().collect::<Vec<_>>()).unwrap_or_default() {
            if let Ok(name) = part.file_name().into_string() {
                if name.starts_with(&disk_name) {
                    parts.push((name, part.path()));
                }
            }
        }
        for (name, path) in parts {
            let held = fs::read_dir(path.join("holders")).map_or(false, |mut d| d.next().is_some());
            if held {
                return true;
            }
            names.push(name);
        }
    }
    if names.is_empty() {
        return false;
    }
    let sources = ["/proc/mounts", "/proc/swaps"]
        .iter()
        .map(|f| fs::read_to_string(f).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    sources.lines().any(|line| {
        let source = line.split_whitespace().next().unwrap_or_default();
        if !source.starts_with("/dev/") {
            return false;
        }
        let real = fs::canonicalize(source).unwrap_or_else(|_| PathBuf::from(source));
        real.file_name()
            .and_then(|n| n.to_str())
            .map_or(false, |n| names.iter().any(|m| m == n))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalEntry {
    pub instance: String,
    pub node: String,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl JournalEntry {
    pub fn line(&self) -> String {
        format!("{}\t{}\t{}\t{}\t{:o}", self.instance, self.node, self.uid, self.gid, self.mode)
    }

    pub fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split('\t');
        let entry = Self {
            instance: parts.next()?.to_owned(),
            node: parts.next()?.to_owned(),
            uid: parts.next()?.parse().ok()?,
            gid: parts.next()?.parse().ok()?,
            mode: u32::from_str_radix(parts.next()?, 8).ok()?,
        };
        (valid_instance(&entry.instance) && entry.node.starts_with("/dev/bus/usb/")).then_some(entry)
    }
}

static JOURNAL_LOCK: Mutex<()> = Mutex::new(());

fn journal_path() -> PathBuf {
    let app: String = crate::get_app_name()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    PathBuf::from(format!("/run/{}-usb-shared", app))
}

pub fn journal() -> Vec<JournalEntry> {
    fs::read_to_string(journal_path())
        .unwrap_or_default()
        .lines()
        .filter_map(JournalEntry::parse)
        .collect()
}

fn write_journal(entries: &[JournalEntry]) {
    let path = journal_path();
    if entries.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    let text: String = entries.iter().map(|e| e.line() + "\n").collect();
    let temp = path.with_extension("new");
    if fs::write(&temp, text).is_ok() {
        let _ = fs::set_permissions(&temp, fs::Permissions::from_mode(0o600));
        let _ = fs::rename(&temp, &path);
    }
}

fn chown(path: &str, uid: u32, gid: u32) -> bool {
    let Ok(c) = std::ffi::CString::new(path) else {
        return false;
    };
    unsafe { libc::chown(c.as_ptr(), uid, gid) == 0 }
}

pub fn take_device(instance: &str, peer_uid: Option<u32>) -> Result<(), String> {
    let Some(uid) = peer_uid else {
        return Err(SWITCH_FAILED.to_owned());
    };
    if !valid_instance(instance) || !sys_path(instance).exists() {
        return Err(OPEN_FAILED.to_owned());
    }
    let device = list_devices()
        .into_iter()
        .find(|d| d.instance_id == instance)
        .ok_or_else(|| OPEN_FAILED.to_owned())?;
    if let Some(refusal) = device.refusal {
        return Err(refusal.to_owned());
    }
    if storage_in_use(instance) {
        return Err(IN_USE.to_owned());
    }
    let node = node_of(instance).ok_or_else(|| OPEN_FAILED.to_owned())?;
    let node_text = node.to_string_lossy().into_owned();
    let meta = fs::metadata(&node).map_err(|_| OPEN_FAILED.to_owned())?;
    {
        let _lock = JOURNAL_LOCK.lock().unwrap();
        let mut entries = journal();
        if !entries.iter().any(|e| e.instance == instance) {
            entries.push(JournalEntry {
                instance: instance.to_owned(),
                node: node_text.clone(),
                uid: meta.uid(),
                gid: meta.gid(),
                mode: meta.mode() & 0o7777,
            });
            write_journal(&entries);
        }
    }
    if !chown(&node_text, uid, meta.gid()) || fs::set_permissions(&node, fs::Permissions::from_mode(0o600)).is_err() {
        give_back(instance);
        return Err(SWITCH_FAILED.to_owned());
    }
    log::info!("USB sharing: {} opened to user {} for sharing", instance, uid);
    Ok(())
}

fn reattach_drivers(instance: &str) {
    for name in interface_names(instance) {
        if sys_path(&name).join("driver").exists() {
            continue;
        }
        if let Err(e) = fs::write(DRIVERS_PROBE, &name) {
            log::debug!("USB sharing: driver probe for {} failed: {}", name, e);
        }
    }
}

pub fn give_back(instance: &str) {
    let _lock = JOURNAL_LOCK.lock().unwrap();
    let mut entries = journal();
    let Some(entry) = entries.iter().find(|e| e.instance == instance).cloned() else {
        return;
    };
    if node_of(instance).map(|n| n.to_string_lossy().into_owned()).as_deref() == Some(entry.node.as_str()) {
        chown(&entry.node, entry.uid, entry.gid);
        let _ = fs::set_permissions(&entry.node, fs::Permissions::from_mode(entry.mode));
        reattach_drivers(instance);
    }
    entries.retain(|e| e.instance != instance);
    write_journal(&entries);
    log::info!("USB sharing: gave back {}", instance);
}

pub fn give_back_all() {
    for entry in journal() {
        give_back(&entry.instance);
    }
}

#[repr(C)]
struct Urb {
    kind: u8,
    endpoint: u8,
    status: i32,
    flags: u32,
    buffer: *mut c_void,
    buffer_length: i32,
    actual_length: i32,
    start_frame: i32,
    number_of_packets: i32,
    error_count: i32,
    signr: u32,
    usercontext: *mut c_void,
}

#[repr(C)]
struct CtrlTransfer {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut c_void,
}

#[repr(C)]
struct SetInterface {
    interface: u32,
    alternate: u32,
}

#[repr(C)]
struct DisconnectClaim {
    interface: u32,
    flags: u32,
    driver: [u8; 256],
}

#[repr(C)]
struct IoctlRequest {
    interface: i32,
    code: i32,
    data: *mut c_void,
}

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (0x55 << 8) | nr
}

const USBDEVFS_CONTROL: u32 = ioc(IOC_READ | IOC_WRITE, 0, std::mem::size_of::<CtrlTransfer>());
const USBDEVFS_SETINTERFACE: u32 = ioc(IOC_READ, 4, std::mem::size_of::<SetInterface>());
const USBDEVFS_SUBMITURB: u32 = ioc(IOC_READ, 10, std::mem::size_of::<Urb>());
const USBDEVFS_DISCARDURB: u32 = ioc(IOC_NONE, 11, 0);
const USBDEVFS_REAPURBNDELAY: u32 = ioc(IOC_WRITE, 13, std::mem::size_of::<*mut c_void>());
const USBDEVFS_RELEASEINTERFACE: u32 = ioc(IOC_READ, 16, std::mem::size_of::<u32>());
const USBDEVFS_IOCTL: u32 = ioc(IOC_READ | IOC_WRITE, 18, std::mem::size_of::<IoctlRequest>());
const USBDEVFS_CLEAR_HALT: u32 = ioc(IOC_READ, 21, std::mem::size_of::<u32>());
const USBDEVFS_CONNECT: u32 = ioc(IOC_NONE, 23, 0);
const USBDEVFS_DISCONNECT_CLAIM: u32 = ioc(IOC_READ, 27, std::mem::size_of::<DisconnectClaim>());
const USBDEVFS_GET_SPEED: u32 = ioc(IOC_NONE, 31, 0);

const URB_TYPE_INTERRUPT: u8 = 1;
const URB_TYPE_BULK: u8 = 3;
const CONTROL_TIMEOUT_MS: u32 = 5000;
const CONTROL_MAX_BYTES: usize = 4096;

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

fn usbip_status(code: i32) -> i32 {
    match code {
        libc::EPIPE => usbip::EPIPE,
        libc::ETIMEDOUT => usbip::ETIMEDOUT,
        libc::EOVERFLOW => usbip::EOVERFLOW,
        libc::ENOENT | libc::ECONNRESET => usbip::ENOENT,
        libc::ENODEV | libc::ESHUTDOWN => usbip::ENODEV,
        libc::EINVAL => usbip::EINVAL,
        _ => usbip::EPROTO,
    }
}

unsafe fn ioctl<T>(fd: i32, request: u32, arg: *mut T) -> i32 {
    libc::ioctl(fd, request as _, arg)
}

struct Pending {
    urb: Box<Urb>,
    buffer: Vec<u8>,
    endpoint: u8,
    reply: mpsc::Sender<(i32, i32, Vec<u8>)>,
}

unsafe impl Send for Pending {}

struct Inner {
    fd: OwnedFd,
    pending: Mutex<HashMap<usize, Pending>>,
    stop: AtomicBool,
    gone: AtomicBool,
}

pub struct LinuxUsbDevice {
    inner: Arc<Inner>,
    reaper: Option<std::thread::JoinHandle<()>>,
    endpoints: HashMap<u8, u8>,
    interfaces: Vec<u8>,
    speed: u32,
}

pub type Device = LinuxUsbDevice;

pub fn parse_config(config: &[u8]) -> (Vec<u8>, HashMap<u8, u8>) {
    let mut interfaces = Vec::new();
    let mut endpoints = HashMap::new();
    let mut at = 0;
    while at + 2 <= config.len() {
        let length = config[at] as usize;
        if length < 2 || at + length > config.len() {
            break;
        }
        let d = &config[at..at + length];
        match d[1] {
            4 if length >= 9 => {
                if !interfaces.contains(&d[2]) {
                    interfaces.push(d[2]);
                }
            }
            5 if length >= 7 => {
                endpoints.insert(d[2], d[3] & 3);
            }
            _ => {}
        }
        at += length;
    }
    (interfaces, endpoints)
}

pub fn speed_from_sysfs(text: &str) -> u32 {
    match text.split('.').next().and_then(|n| n.parse::<u32>().ok()) {
        Some(1) => usbip::SPEED_LOW,
        Some(480) => usbip::SPEED_HIGH,
        Some(n) if n >= 5000 => usbip::SPEED_SUPER,
        _ => usbip::SPEED_FULL,
    }
}

fn reap(inner: &Inner) {
    let fd = inner.fd.as_raw_fd();
    let mut stop_since: Option<Instant> = None;
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            let since = *stop_since.get_or_insert_with(Instant::now);
            if inner.pending.lock().unwrap().is_empty() || since.elapsed() > Duration::from_secs(2) {
                return;
            }
        }
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        unsafe { libc::poll(&mut poll, 1, 100) };
        loop {
            let mut done: *mut Urb = std::ptr::null_mut();
            if unsafe { ioctl(fd, USBDEVFS_REAPURBNDELAY, &mut done) } < 0 {
                let code = errno();
                if code == libc::ENODEV {
                    inner.gone.store(true, Ordering::Relaxed);
                    let mut pending = inner.pending.lock().unwrap();
                    for (_, p) in pending.iter_mut() {
                        let _ = p.reply.send((-libc::ENODEV, 0, Vec::new()));
                    }
                    if !inner.stop.load(Ordering::Relaxed) {
                        drop(pending);
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
                break;
            }
            let pending = inner.pending.lock().unwrap().remove(&(done as usize));
            if let Some(p) = pending {
                let _ = p.reply.send((p.urb.status, p.urb.actual_length, p.buffer));
            }
        }
    }
}

impl LinuxUsbDevice {
    pub fn open(instance: &str) -> Result<Self, String> {
        let node = node_of(instance).ok_or_else(|| OPEN_FAILED.to_owned())?;
        let c_node = std::ffi::CString::new(node.to_string_lossy().as_bytes()).map_err(|_| OPEN_FAILED.to_owned())?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let raw = loop {
            let raw = unsafe { libc::open(c_node.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if raw >= 0 {
                break raw;
            }
            if Instant::now() >= deadline {
                log::error!("USB sharing: open {} failed {}", node.display(), errno());
                return Err(OPEN_FAILED.to_owned());
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let speed = match unsafe { libc::ioctl(raw, USBDEVFS_GET_SPEED as _) } {
            1 => usbip::SPEED_LOW,
            2 => usbip::SPEED_FULL,
            3 => usbip::SPEED_HIGH,
            5 | 6 => usbip::SPEED_SUPER,
            _ => speed_from_sysfs(&attr(&sys_path(instance), "speed")),
        };
        let mut device = Self {
            inner: Arc::new(Inner {
                fd,
                pending: Mutex::new(HashMap::new()),
                stop: AtomicBool::new(false),
                gone: AtomicBool::new(false),
            }),
            reaper: None,
            endpoints: HashMap::new(),
            interfaces: Vec::new(),
            speed,
        };
        let (_, config) = usbip::read_descriptors(&device).map_err(|_| OPEN_FAILED.to_owned())?;
        let (interfaces, endpoints) = parse_config(&config);
        device.endpoints = endpoints;
        for number in interfaces {
            let mut claim = DisconnectClaim {
                interface: number as u32,
                flags: 0,
                driver: [0; 256],
            };
            if unsafe { ioctl(raw, USBDEVFS_DISCONNECT_CLAIM, &mut claim) } < 0 {
                log::error!("USB sharing: claim of interface {} on {} failed {}", number, instance, errno());
                return Err(SWITCH_FAILED.to_owned());
            }
            device.interfaces.push(number);
        }
        let inner = device.inner.clone();
        device.reaper = Some(std::thread::spawn(move || reap(&inner)));
        Ok(device)
    }

    fn fd(&self) -> i32 {
        self.inner.fd.as_raw_fd()
    }
}

impl Drop for LinuxUsbDevice {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        {
            let pending = self.inner.pending.lock().unwrap();
            for key in pending.keys() {
                unsafe { ioctl(self.fd(), USBDEVFS_DISCARDURB, *key as *mut Urb) };
            }
        }
        if let Some(reaper) = self.reaper.take() {
            let _ = reaper.join();
        }
        let fd = self.fd();
        for number in &self.interfaces {
            let mut n = *number as u32;
            unsafe { ioctl(fd, USBDEVFS_RELEASEINTERFACE, &mut n) };
            let mut request = IoctlRequest {
                interface: *number as i32,
                code: USBDEVFS_CONNECT as i32,
                data: std::ptr::null_mut(),
            };
            unsafe { ioctl(fd, USBDEVFS_IOCTL, &mut request) };
        }
    }
}

impl Backend for LinuxUsbDevice {
    fn speed(&self) -> u32 {
        self.speed
    }

    fn control(&self, setup: [u8; 8], out: &[u8]) -> Result<Vec<u8>, i32> {
        let length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let is_in = setup[0] & 0x80 != 0;
        if !is_in && out.len() > CONTROL_MAX_BYTES {
            return Err(usbip::EINVAL);
        }
        let mut buf = if is_in { vec![0u8; length.min(CONTROL_MAX_BYTES)] } else { out.to_vec() };
        let mut transfer = CtrlTransfer {
            request_type: setup[0],
            request: setup[1],
            value: u16::from_le_bytes([setup[2], setup[3]]),
            index: u16::from_le_bytes([setup[4], setup[5]]),
            length: buf.len() as u16,
            timeout: CONTROL_TIMEOUT_MS,
            data: if buf.is_empty() { std::ptr::null_mut() } else { buf.as_mut_ptr() as *mut c_void },
        };
        let moved = unsafe { ioctl(self.fd(), USBDEVFS_CONTROL, &mut transfer) };
        if moved < 0 {
            return Err(usbip_status(errno()));
        }
        if is_in {
            buf.truncate(moved as usize);
            Ok(buf)
        } else {
            Ok(Vec::new())
        }
    }

    fn transfer(&self, endpoint: u8, out: &[u8], in_len: u32) -> Result<Done, i32> {
        if self.inner.gone.load(Ordering::Relaxed) {
            return Err(usbip::ENODEV);
        }
        let kind = match self.endpoints.get(&endpoint) {
            Some(2) => URB_TYPE_BULK,
            Some(3) => URB_TYPE_INTERRUPT,
            Some(_) => return Err(usbip::EINVAL),
            None => return Err(usbip::EPIPE),
        };
        let is_in = endpoint & 0x80 != 0;
        let mut buffer = if is_in { vec![0u8; in_len as usize] } else { out.to_vec() };
        let mut urb = Box::new(Urb {
            kind,
            endpoint,
            status: 0,
            flags: 0,
            buffer: if buffer.is_empty() { std::ptr::null_mut() } else { buffer.as_mut_ptr() as *mut c_void },
            buffer_length: buffer.len() as i32,
            actual_length: 0,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            signr: 0,
            usercontext: std::ptr::null_mut(),
        });
        let (reply, answer) = mpsc::channel();
        {
            let mut pending = self.inner.pending.lock().unwrap();
            let urb_ptr: *mut Urb = &mut *urb;
            if unsafe { ioctl(self.fd(), USBDEVFS_SUBMITURB, urb_ptr) } < 0 {
                return Err(usbip_status(errno()));
            }
            pending.insert(
                urb_ptr as usize,
                Pending {
                    urb,
                    buffer,
                    endpoint,
                    reply,
                },
            );
        }
        let (status, actual, mut data) = answer.recv().map_err(|_| usbip::ENODEV)?;
        if status != 0 {
            return Err(usbip_status(-status));
        }
        let actual = actual.max(0) as u32;
        if is_in {
            data.truncate(actual as usize);
            Ok(Done { length: actual, data })
        } else {
            Ok(Done {
                length: actual,
                data: Vec::new(),
            })
        }
    }

    fn abort(&self, endpoint: u8) {
        let pending = self.inner.pending.lock().unwrap();
        for (key, p) in pending.iter() {
            if p.endpoint == endpoint {
                unsafe { ioctl(self.fd(), USBDEVFS_DISCARDURB, *key as *mut Urb) };
            }
        }
    }

    fn select_alternate(&self, interface: u8, alternate: u8) -> Result<(), i32> {
        let mut request = SetInterface {
            interface: interface as u32,
            alternate: alternate as u32,
        };
        if unsafe { ioctl(self.fd(), USBDEVFS_SETINTERFACE, &mut request) } < 0 {
            return Err(usbip_status(errno()));
        }
        Ok(())
    }

    fn clear_halt(&self, endpoint: u8) -> Result<(), i32> {
        let mut number = endpoint as u32;
        if unsafe { ioctl(self.fd(), USBDEVFS_CLEAR_HALT, &mut number) } < 0 {
            return Err(usbip_status(errno()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_header() {
        if cfg!(target_pointer_width = "64") {
            assert_eq!(USBDEVFS_CONTROL, 0xc018_5500);
            assert_eq!(USBDEVFS_SUBMITURB, 0x8038_550a);
            assert_eq!(USBDEVFS_REAPURBNDELAY, 0x4008_550d);
            assert_eq!(USBDEVFS_IOCTL, 0xc010_5512);
        }
        assert_eq!(USBDEVFS_SETINTERFACE, 0x8008_5504);
        assert_eq!(USBDEVFS_DISCARDURB, 0x0000_550b);
        assert_eq!(USBDEVFS_RELEASEINTERFACE, 0x8004_5510);
        assert_eq!(USBDEVFS_CLEAR_HALT, 0x8004_5515);
        assert_eq!(USBDEVFS_CONNECT, 0x0000_5517);
        assert_eq!(USBDEVFS_DISCONNECT_CLAIM, 0x8108_551b);
        assert_eq!(USBDEVFS_GET_SPEED, 0x0000_551f);
    }

    #[test]
    fn speed_from_the_sysfs_text() {
        assert_eq!(speed_from_sysfs("1.5"), usbip::SPEED_LOW);
        assert_eq!(speed_from_sysfs("12"), usbip::SPEED_FULL);
        assert_eq!(speed_from_sysfs("480"), usbip::SPEED_HIGH);
        assert_eq!(speed_from_sysfs("5000"), usbip::SPEED_SUPER);
        assert_eq!(speed_from_sysfs("10000"), usbip::SPEED_SUPER);
        assert_eq!(speed_from_sysfs(""), usbip::SPEED_FULL);
    }

    #[test]
    fn instance_names() {
        assert!(valid_instance("1-2"));
        assert!(valid_instance("3-1.4.2"));
        assert!(!valid_instance("usb1"));
        assert!(!valid_instance("1-2:1.0"));
        assert!(!valid_instance("../1-2"));
        assert!(!valid_instance(""));
    }

    #[test]
    fn journal_line_round_trip() {
        let entry = JournalEntry {
            instance: "1-2.3".to_owned(),
            node: "/dev/bus/usb/001/007".to_owned(),
            uid: 0,
            gid: 0,
            mode: 0o664,
        };
        assert_eq!(JournalEntry::parse(&entry.line()), Some(entry));
        assert_eq!(JournalEntry::parse("1-2\t/etc/passwd\t0\t0\t664"), None);
        assert_eq!(JournalEntry::parse("x\t/dev/bus/usb/001/007\t0\t0\t664"), None);
    }

    #[test]
    fn config_parse_finds_interfaces_and_endpoints() {
        let config = [
            9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 8, 6, 80, 0, 7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x02, 2, 0, 2, 0,
        ];
        let (interfaces, endpoints) = parse_config(&config);
        assert_eq!(interfaces, vec![0]);
        assert_eq!(endpoints.get(&0x81), Some(&2));
        assert_eq!(endpoints.get(&0x02), Some(&2));
    }

    #[test]
    fn input_devices_and_last_keyboard() {
        let text = "I: Bus=0019\nN: Name=\"Power Button\"\nS: Sysfs=/devices/LNXSYSTM:00/input/input0\nH: Handlers=kbd event0\nB: KEY=10000000000000 0\n\nI: Bus=0003\nN: Name=\"Example Keyboard\"\nS: Sysfs=/devices/pci0000:00/usb1/1-2/1-2:1.0/0003:1234:5678.0001/input/input3\nH: Handlers=sysrq kbd event3 leds\nB: KEY=1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe\n\nI: Bus=0003\nN: Name=\"Example Mouse\"\nS: Sysfs=/devices/pci0000:00/usb1/1-3/1-3:1.0/0003:1234:9999.0002/input/input4\nH: Handlers=mouse0 event4\nB: KEY=1f0000 0 0 0 0\n";
        let (keyboards, mice) = parse_input_devices(text);
        assert_eq!(keyboards.len(), 1);
        assert_eq!(mice.len(), 1);
        let keyboard = Path::new("/sys/devices/pci0000:00/usb1/1-2");
        let mouse = Path::new("/sys/devices/pci0000:00/usb1/1-3");
        assert_eq!(refusal_for(&[3], keyboard, &keyboards, &mice), Some(LAST_KEYBOARD));
        assert_eq!(refusal_for(&[3], mouse, &keyboards, &mice), Some(LAST_MOUSE));
        assert_eq!(refusal_for(&[8], Path::new("/sys/devices/pci0000:00/usb1/1-4"), &keyboards, &mice), None);
        assert_eq!(refusal_for(&[1, 3], Path::new("/sys/devices/pci0000:00/usb1/1-4"), &keyboards, &mice), Some(NOT_SUPPORTED));
    }
}
