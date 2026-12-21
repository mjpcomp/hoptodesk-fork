use hbb_common::log;
use super::win_ffi::*;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DRIVER_FILES: [(&str, &[u8]); 6] = [
    ("usbip2_ude.inf", include_bytes!("../../res/usbip/usbip2_ude.inf")),
    ("usbip2_ude.sys", include_bytes!("../../res/usbip/usbip2_ude.sys")),
    ("usbip2_ude.cat", include_bytes!("../../res/usbip/usbip2_ude.cat")),
    ("usbip2_filter.inf", include_bytes!("../../res/usbip/usbip2_filter.inf")),
    ("usbip2_filter.sys", include_bytes!("../../res/usbip/usbip2_filter.sys")),
    ("usbip2_filter.cat", include_bytes!("../../res/usbip/usbip2_filter.cat")),
];
const DRIVER_INFS: [&str; 2] = ["usbip2_filter.inf", "usbip2_ude.inf"];
const HARDWARE_ID: &str = "ROOT\\USBIP_WIN2\\UDE";
const ENUMERATOR: &str = "HopToDeskUsb";
const INSTANCE: &str = "VHCI";
const PARENT: &str = "HTREE\\ROOT\\0";
const ADMIN_ONLY: &str = "O:BAG:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)";
const VHCI_INTERFACE: Guid = Guid {
    data1: 0xB4030C06,
    data2: 0xDC5F,
    data3: 0x4FCC,
    data4: [0x87, 0xEB, 0xE5, 0x51, 0x5A, 0x09, 0x35, 0xC0],
};
const PLUGIN_ONCE: u32 = (0x22 << 16) | (3 << 14) | (0x806 << 2);
const PLUGOUT: u32 = (0x22 << 16) | (3 << 14) | (0x801 << 2);
const PLUGIN_LEN: usize = 1124;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_WAIT: Duration = Duration::from_secs(15);
pub const SYSTEM_PROCESS: u32 = 4;

pub const DRIVER_FAILED: &str = "Could not add the USB driver on the remote computer.";
pub const ATTACH_FAILED: &str = "Could not connect the USB device on the remote computer.";

struct Controller {
    _device: OwnedSwDevice,
    path: String,
    users: usize,
}

struct OwnedSwDevice(Handle);
unsafe impl Send for OwnedSwDevice {}

impl Drop for OwnedSwDevice {
    fn drop(&mut self) {
        if let Some(cfg) = Library::system("cfgmgr32.dll") {
            if let Some(close) = unsafe { cfg.get::<unsafe extern "system" fn(Handle)>("SwDeviceClose") } {
                unsafe { close(self.0) };
            }
        }
    }
}

static CONTROLLER: Mutex<Option<Controller>> = Mutex::new(None);
static DRIVER_STAGED: Mutex<bool> = Mutex::new(false);

pub struct ControllerUse {
    pub path: String,
}

impl Drop for ControllerUse {
    fn drop(&mut self) {
        let mut slot = CONTROLLER.lock().unwrap();
        if let Some(c) = slot.as_mut() {
            c.users = c.users.saturating_sub(1);
            if c.users == 0 {
                *slot = None;
                log::info!("USB sharing: removed the virtual USB controller");
            }
        }
    }
}

fn pnputil() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let sysnative = PathBuf::from(&root).join("Sysnative\\pnputil.exe");
    if sysnative.exists() {
        sysnative
    } else {
        PathBuf::from(&root).join("System32\\pnputil.exe")
    }
}

fn stage_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("no app folder")?.join("usbip-driver");
    Ok(dir)
}

fn stage_driver() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let mut staged = DRIVER_STAGED.lock().unwrap();
    if *staged {
        return Ok(());
    }
    let dir = stage_dir()?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (name, bytes) in DRIVER_FILES {
        std::fs::write(dir.join(name), bytes).map_err(|e| e.to_string())?;
    }
    let mut result = Ok(());
    for inf in DRIVER_INFS {
        let started = Instant::now();
        let output = std::process::Command::new(pnputil())
            .arg("/add-driver")
            .arg(dir.join(inf))
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match output {
            Ok(o) if o.status.code() == Some(0) => {
                log::info!("USB sharing: staged {} in {} ms", inf, started.elapsed().as_millis());
            }
            Ok(o) => {
                log::error!(
                    "USB sharing: pnputil {} exit {:?}: {}",
                    inf,
                    o.status.code(),
                    String::from_utf8_lossy(&o.stdout).trim()
                );
                result = Err(DRIVER_FAILED.to_owned());
            }
            Err(e) => {
                log::error!("USB sharing: pnputil did not start: {}", e);
                result = Err(DRIVER_FAILED.to_owned());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    if result.is_ok() {
        *staged = true;
    }
    result
}

#[repr(C)]
struct SwCreateInfo {
    size: u32,
    instance_id: *const u16,
    hardware_ids: *const u16,
    compatible_ids: *const u16,
    container_id: *const Guid,
    capabilities: u32,
    description: *const u16,
    location: *const u16,
    security: *const c_void,
}

struct CreateResult {
    event: Handle,
    result: Mutex<Option<i32>>,
}

unsafe extern "system" fn on_created(_device: Handle, result: i32, context: *mut c_void, _instance: *const u16) {
    let ctx = &*(context as *const CreateResult);
    *ctx.result.lock().unwrap() = Some(result);
    SetEvent(ctx.event);
}

type SwDeviceCreate = unsafe extern "system" fn(
    *const u16,
    *const u16,
    *const SwCreateInfo,
    u32,
    *const c_void,
    unsafe extern "system" fn(Handle, i32, *mut c_void, *const u16),
    *mut c_void,
    *mut Handle,
) -> i32;
type ConvertSddl = unsafe extern "system" fn(*const u16, u32, *mut *mut c_void, *mut u32) -> i32;

fn create_controller() -> Result<Controller, String> {
    let cfg = Library::system("cfgmgr32.dll").ok_or(DRIVER_FAILED)?;
    let advapi = Library::system("advapi32.dll").ok_or(DRIVER_FAILED)?;
    let create = unsafe { cfg.get::<SwDeviceCreate>("SwDeviceCreate") }.ok_or(DRIVER_FAILED)?;
    let convert = unsafe {
        advapi.get::<ConvertSddl>("ConvertStringSecurityDescriptorToSecurityDescriptorW")
    }
    .ok_or(DRIVER_FAILED)?;
    let sddl = wide(ADMIN_ONLY);
    let mut security: *mut c_void = std::ptr::null_mut();
    if unsafe { convert(sddl.as_ptr(), 1, &mut security, std::ptr::null_mut()) } == 0 {
        return Err(DRIVER_FAILED.to_owned());
    }
    let instance = wide(INSTANCE);
    let hardware = wide_multi(&[HARDWARE_ID]);
    let description = wide("HopToDesk USB devices");
    let enumerator = wide(ENUMERATOR);
    let parent = wide(PARENT);
    let info = SwCreateInfo {
        size: std::mem::size_of::<SwCreateInfo>() as u32,
        instance_id: instance.as_ptr(),
        hardware_ids: hardware.as_ptr(),
        compatible_ids: std::ptr::null(),
        container_id: std::ptr::null(),
        capabilities: 2 | 8,
        description: description.as_ptr(),
        location: std::ptr::null(),
        security,
    };
    let event = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
    let waiting = Box::new(CreateResult {
        event,
        result: Mutex::new(None),
    });
    let mut device: Handle = std::ptr::null_mut();
    let started = Instant::now();
    let hr = unsafe {
        create(
            enumerator.as_ptr(),
            parent.as_ptr(),
            &info,
            0,
            std::ptr::null(),
            on_created,
            waiting.as_ref() as *const CreateResult as *mut c_void,
            &mut device,
        )
    };
    unsafe { LocalFree(security) };
    if hr < 0 {
        unsafe { CloseHandle(event) };
        log::error!("USB sharing: SwDeviceCreate failed 0x{:08x}", hr as u32);
        return Err(DRIVER_FAILED.to_owned());
    }
    let device = OwnedSwDevice(device);
    unsafe { WaitForSingleObject(event, CREATE_WAIT.as_millis() as u32) };
    unsafe { CloseHandle(event) };
    let result = *waiting.result.lock().unwrap();
    if result != Some(0) {
        log::error!("USB sharing: controller callback {:?}", result.map(|r| format!("0x{:08x}", r as u32)));
        std::mem::forget(waiting);
        return Err(DRIVER_FAILED.to_owned());
    }
    let instance_id = format!("SWD\\{}\\{}", ENUMERATOR, INSTANCE);
    let deadline = Instant::now() + CREATE_WAIT;
    loop {
        if let Some(path) = interface_paths(&VHCI_INTERFACE, Some(&instance_id)).into_iter().next() {
            log::info!("USB sharing: controller ready in {} ms", started.elapsed().as_millis());
            return Ok(Controller {
                _device: device,
                path,
                users: 0,
            });
        }
        if Instant::now() > deadline {
            log::error!("USB sharing: the controller did not start");
            return Err(DRIVER_FAILED.to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn use_controller() -> Result<ControllerUse, String> {
    stage_driver()?;
    let mut slot = CONTROLLER.lock().unwrap();
    if slot.is_none() {
        *slot = Some(create_controller()?);
    }
    let c = slot.as_mut().unwrap();
    c.users += 1;
    Ok(ControllerUse { path: c.path.clone() })
}

fn put_str(buf: &mut [u8], at: usize, max: usize, s: &[u8]) {
    let n = s.len().min(max - 1);
    buf[at..at + n].copy_from_slice(&s[..n]);
}

pub fn attach(controller: &ControllerUse, listen_port: u16, busid: &[u8; 32]) -> Result<i32, String> {
    let handle = open_device(&controller.path, false).map_err(|e| {
        log::error!("USB sharing: could not open the controller: {}", e);
        ATTACH_FAILED.to_owned()
    })?;
    let mut request = [0u8; PLUGIN_LEN];
    request[0..4].copy_from_slice(&(PLUGIN_LEN as u32).to_le_bytes());
    let busid_len = busid.iter().position(|b| *b == 0).unwrap_or(32);
    put_str(&mut request, 12, 32, &busid[..busid_len]);
    put_str(&mut request, 44, 32, listen_port.to_string().as_bytes());
    put_str(&mut request, 76, 1025, b"127.0.0.1");
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            PLUGIN_ONCE,
            request.as_ptr() as *const c_void,
            PLUGIN_LEN as u32,
            request.as_mut_ptr() as *mut c_void,
            PLUGIN_LEN as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let code = last_error();
        log::error!("USB sharing: attach failed 0x{:08x}", code);
        return Err(ATTACH_FAILED.to_owned());
    }
    Ok(i32::from_le_bytes([request[4], request[5], request[6], request[7]]))
}

pub fn detach(controller: &ControllerUse, port: i32) {
    let Ok(handle) = open_device(&controller.path, false) else {
        return;
    };
    let mut request = [0u8; 8];
    request[0..4].copy_from_slice(&8u32.to_le_bytes());
    request[4..8].copy_from_slice(&port.to_le_bytes());
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            PLUGOUT,
            request.as_ptr() as *const c_void,
            8,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        log::info!("USB sharing: detach port {} returned 0x{:08x}", port, last_error());
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TcpRow {
    state: u32,
    local_addr: u32,
    local_port: u32,
    remote_addr: u32,
    remote_port: u32,
    owning_pid: u32,
}

type GetExtendedTcpTable = unsafe extern "system" fn(*mut c_void, *mut u32, i32, u32, u32, u32) -> u32;

pub fn owning_pid(local_port: u16, remote_port: u16) -> Option<u32> {
    let lib = Library::system("iphlpapi.dll")?;
    let get = unsafe { lib.get::<GetExtendedTcpTable>("GetExtendedTcpTable") }?;
    let mut size = 0u32;
    unsafe { get(std::ptr::null_mut(), &mut size, 0, 2, 5, 0) };
    for _ in 0..4 {
        let mut buf = vec![0u32; size as usize / 4 + 64];
        let mut len = (buf.len() * 4) as u32;
        let rc = unsafe { get(buf.as_mut_ptr() as *mut c_void, &mut len, 0, 2, 5, 0) };
        if rc == 122 {
            size = len;
            continue;
        }
        if rc != 0 {
            return None;
        }
        let count = buf[0] as usize;
        let rows = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1) as *const TcpRow, count) };
        let port = |p: u32| u16::from_be(p as u16);
        return rows
            .iter()
            .find(|r| {
                r.local_addr == u32::from_ne_bytes([127, 0, 0, 1])
                    && port(r.local_port) == local_port
                    && port(r.remote_port) == remote_port
            })
            .map(|r| r.owning_pid);
    }
    None
}
