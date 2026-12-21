use hbb_common::log;
use super::usbip::{self, Backend, Done};
use super::win_ffi::*;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Mutex;

const DIGCF_PRESENT: u32 = 2;
const DIGCF_ALLCLASSES: u32 = 4;
const DIGCF_DEVICEINTERFACE: u32 = 0x10;
const SPDRP_DEVICEDESC: u32 = 0;
const SPDRP_SERVICE: u32 = 4;
#[cfg(target_arch = "x86_64")]
const SPDRP_CLASSGUID: u32 = 8;
const SPDRP_FRIENDLYNAME: u32 = 0x0c;
const CM_DRP_COMPATIBLEIDS: u32 = 3;
const CM_DRP_SERVICE: u32 = 5;
#[cfg(target_arch = "x86_64")]
const DI_ENUMSINGLEINF: u32 = 0x10000;
#[cfg(target_arch = "x86_64")]
const DI_FLAGSEX_ALLOWEXCLUDEDDRVS: u32 = 0x800;
#[cfg(target_arch = "x86_64")]
const SPDIT_CLASSDRIVER: u32 = 1;
#[cfg(target_arch = "x86_64")]
const DIF_REMOVE: u32 = 5;
const AUTO_FLUSH: u32 = 6;
const DN_STARTED: u32 = 0x8;
const DN_NEED_RESTART: u32 = 0x100;
#[cfg(target_arch = "x86_64")]
const USB_DEVICE_CLASS: &str = "{88BAE032-5A81-49F0-BC3D-A4FF138216D6}";
#[cfg(target_arch = "x86_64")]
const WINUSB_HARDWARE_ID: &str = "USB\\MS_COMP_WINUSB";
pub const USB_DEVICE_INTERFACE: Guid = Guid {
    data1: 0xA5DCBF10,
    data2: 0x6530,
    data3: 0x11D2,
    data4: [0x90, 0x1F, 0x00, 0xC0, 0x4F, 0xB9, 0x51, 0xED],
};
const KEYBOARD_INTERFACE: Guid = Guid {
    data1: 0x884b96c3,
    data2: 0x56ef,
    data3: 0x11d1,
    data4: [0xbc, 0x8c, 0x00, 0xa0, 0xc9, 0x14, 0x05, 0xdd],
};
const MOUSE_INTERFACE: Guid = Guid {
    data1: 0x378de44c,
    data2: 0x56ef,
    data3: 0x11d1,
    data4: [0xbc, 0x8c, 0x00, 0xa0, 0xc9, 0x14, 0x05, 0xdd],
};
const BUS_REPORTED_DESCRIPTION: PropertyKey = PropertyKey {
    fmtid: Guid {
        data1: 0x540b947e,
        data2: 0x8b40,
        data3: 0x45bc,
        data4: [0xa8, 0xa2, 0x6a, 0x0b, 0x89, 0x4c, 0xbd, 0xa2],
    },
    pid: 4,
};

pub const NEEDS_64_BIT: &str = "Install the 64-bit HopToDesk app on this computer to share USB devices.";
#[cfg(target_arch = "x86")]
pub const NEEDS_64_BIT_WINDOWS: &str = "USB devices can be shared only from 64-bit Windows.";
pub const LAST_KEYBOARD: &str = "This is the only keyboard on this computer.";
pub const LAST_MOUSE: &str = "This is the only mouse on this computer.";
pub const NOT_SUPPORTED: &str = "Webcams and audio devices cannot be shared yet.";
pub const SWITCH_FAILED: &str = "Could not take this USB device from its driver.";
pub const IN_USE: &str = "Close the files and programs that use this USB device, then try again.";
pub const OPEN_FAILED: &str = "Could not open this USB device.";

#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyKey {
    fmtid: Guid,
    pid: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DevInfo {
    size: u32,
    class: Guid,
    dev_inst: u32,
    reserved: usize,
}

impl DevInfo {
    fn new() -> Self {
        Self {
            size: std::mem::size_of::<Self>() as u32,
            class: Guid::default(),
            dev_inst: 0,
            reserved: 0,
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct InstallParams {
    size: u32,
    flags: u32,
    flags_ex: u32,
    parent: Handle,
    handler: *mut c_void,
    context: *mut c_void,
    queue: *mut c_void,
    class_reserved: usize,
    reserved: u32,
    driver_path: [u16; 260],
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Clone, Copy)]
struct DriverInfo {
    size: u32,
    driver_type: u32,
    reserved: usize,
    description: [u16; 256],
    manufacturer: [u16; 256],
    provider: [u16; 256],
    date: [u32; 2],
    version: u64,
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct DriverDetail {
    size: u32,
    date: [u32; 2],
    compat_offset: u32,
    compat_length: u32,
    reserved: usize,
    section: [u16; 256],
    inf: [u16; 260],
    description: [u16; 256],
    hardware_id: [u16; 1],
}

type DevSet = Handle;

struct SetupApi {
    _lib: Library,
    _cfg: Library,
    _newdev: Library,
    get_class_devs: unsafe extern "system" fn(*const Guid, *const u16, Handle, u32) -> DevSet,
    create_list: unsafe extern "system" fn(*const Guid, Handle) -> DevSet,
    destroy_list: unsafe extern "system" fn(DevSet) -> i32,
    open_info: unsafe extern "system" fn(DevSet, *const u16, Handle, u32, *mut DevInfo) -> i32,
    enum_info: unsafe extern "system" fn(DevSet, u32, *mut DevInfo) -> i32,
    instance_id: unsafe extern "system" fn(DevSet, *const DevInfo, *mut u16, u32, *mut u32) -> i32,
    get_property: unsafe extern "system" fn(DevSet, *const DevInfo, u32, *mut u32, *mut u8, u32, *mut u32) -> i32,
    #[cfg(target_arch = "x86_64")]
    set_property: unsafe extern "system" fn(DevSet, *mut DevInfo, u32, *const u8, u32) -> i32,
    get_devprop: unsafe extern "system" fn(DevSet, *const DevInfo, *const PropertyKey, *mut u32, *mut u8, u32, *mut u32, u32) -> i32,
    #[cfg(target_arch = "x86_64")]
    get_params: unsafe extern "system" fn(DevSet, *const DevInfo, *mut InstallParams) -> i32,
    #[cfg(target_arch = "x86_64")]
    set_params: unsafe extern "system" fn(DevSet, *const DevInfo, *const InstallParams) -> i32,
    #[cfg(target_arch = "x86_64")]
    build_drivers: unsafe extern "system" fn(DevSet, *mut DevInfo, u32) -> i32,
    #[cfg(target_arch = "x86_64")]
    enum_drivers: unsafe extern "system" fn(DevSet, *const DevInfo, u32, u32, *mut DriverInfo) -> i32,
    #[cfg(target_arch = "x86_64")]
    driver_detail: unsafe extern "system" fn(DevSet, *const DevInfo, *const DriverInfo, *mut DriverDetail, u32, *mut u32) -> i32,
    #[cfg(target_arch = "x86_64")]
    select_driver: unsafe extern "system" fn(DevSet, *mut DevInfo, *mut DriverInfo) -> i32,
    #[cfg(target_arch = "x86_64")]
    call_installer: unsafe extern "system" fn(u32, DevSet, *mut DevInfo) -> i32,
    #[cfg(target_arch = "x86_64")]
    install_device: unsafe extern "system" fn(Handle, DevSet, *mut DevInfo, *mut DriverInfo, u32, *mut i32) -> i32,
    cm_parent: unsafe extern "system" fn(*mut u32, u32, u32) -> u32,
    cm_child: unsafe extern "system" fn(*mut u32, u32, u32) -> u32,
    cm_sibling: unsafe extern "system" fn(*mut u32, u32, u32) -> u32,
    cm_device_id: unsafe extern "system" fn(u32, *mut u16, u32, u32) -> u32,
    cm_registry: unsafe extern "system" fn(u32, u32, *mut u32, *mut u8, *mut u32, u32) -> u32,
    #[cfg(target_arch = "x86_64")]
    cm_reenumerate: unsafe extern "system" fn(u32, u32) -> u32,
    cm_locate: unsafe extern "system" fn(*mut u32, *const u16, u32) -> u32,
    cm_status: unsafe extern "system" fn(*mut u32, *mut u32, u32, u32) -> u32,
}

unsafe impl Send for SetupApi {}
unsafe impl Sync for SetupApi {}

macro_rules! sym {
    ($lib:expr, $name:literal) => {
        unsafe { $lib.get($name)? }
    };
}

impl SetupApi {
    fn load() -> Option<Self> {
        let lib = Library::system("setupapi.dll")?;
        let cfg = Library::system("cfgmgr32.dll")?;
        let newdev = Library::system("newdev.dll")?;
        Some(Self {
            get_class_devs: sym!(lib, "SetupDiGetClassDevsW"),
            create_list: sym!(lib, "SetupDiCreateDeviceInfoList"),
            destroy_list: sym!(lib, "SetupDiDestroyDeviceInfoList"),
            open_info: sym!(lib, "SetupDiOpenDeviceInfoW"),
            enum_info: sym!(lib, "SetupDiEnumDeviceInfo"),
            instance_id: sym!(lib, "SetupDiGetDeviceInstanceIdW"),
            get_property: sym!(lib, "SetupDiGetDeviceRegistryPropertyW"),
            #[cfg(target_arch = "x86_64")]
            set_property: sym!(lib, "SetupDiSetDeviceRegistryPropertyW"),
            get_devprop: sym!(lib, "SetupDiGetDevicePropertyW"),
            #[cfg(target_arch = "x86_64")]
            get_params: sym!(lib, "SetupDiGetDeviceInstallParamsW"),
            #[cfg(target_arch = "x86_64")]
            set_params: sym!(lib, "SetupDiSetDeviceInstallParamsW"),
            #[cfg(target_arch = "x86_64")]
            build_drivers: sym!(lib, "SetupDiBuildDriverInfoList"),
            #[cfg(target_arch = "x86_64")]
            enum_drivers: sym!(lib, "SetupDiEnumDriverInfoW"),
            #[cfg(target_arch = "x86_64")]
            driver_detail: sym!(lib, "SetupDiGetDriverInfoDetailW"),
            #[cfg(target_arch = "x86_64")]
            select_driver: sym!(lib, "SetupDiSetSelectedDriverW"),
            #[cfg(target_arch = "x86_64")]
            call_installer: sym!(lib, "SetupDiCallClassInstaller"),
            #[cfg(target_arch = "x86_64")]
            install_device: sym!(newdev, "DiInstallDevice"),
            cm_parent: sym!(cfg, "CM_Get_Parent"),
            cm_child: sym!(cfg, "CM_Get_Child"),
            cm_sibling: sym!(cfg, "CM_Get_Sibling"),
            cm_device_id: sym!(cfg, "CM_Get_Device_IDW"),
            cm_registry: sym!(cfg, "CM_Get_DevNode_Registry_PropertyW"),
            #[cfg(target_arch = "x86_64")]
            cm_reenumerate: sym!(cfg, "CM_Reenumerate_DevNode"),
            cm_locate: sym!(cfg, "CM_Locate_DevNodeW"),
            cm_status: sym!(cfg, "CM_Get_DevNode_Status"),
            _lib: lib,
            _cfg: cfg,
            _newdev: newdev,
        })
    }

    fn string_property(&self, set: DevSet, dev: &DevInfo, property: u32) -> String {
        let mut buf = [0u16; 512];
        let mut needed = 0;
        let ok = unsafe {
            (self.get_property)(set, dev, property, std::ptr::null_mut(), buf.as_mut_ptr() as *mut u8, 1020, &mut needed)
        };
        if ok == 0 {
            String::new()
        } else {
            from_wide(&buf)
        }
    }

    fn device_name(&self, set: DevSet, dev: &DevInfo) -> String {
        let mut buf = [0u16; 512];
        let mut kind = 0;
        let mut needed = 0;
        let ok = unsafe {
            (self.get_devprop)(set, dev, &BUS_REPORTED_DESCRIPTION, &mut kind, buf.as_mut_ptr() as *mut u8, 1020, &mut needed, 0)
        };
        let reported = if ok != 0 { from_wide(&buf) } else { String::new() };
        [reported, self.string_property(set, dev, SPDRP_FRIENDLYNAME), self.string_property(set, dev, SPDRP_DEVICEDESC)]
            .into_iter()
            .map(|s| tidy(&s))
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "USB device".to_owned())
    }

    fn storage_name(&self, node: u32) -> Option<String> {
        for child in self.children(node) {
            if let Some(name) = disk_name(&self.node_id(child)) {
                return Some(name);
            }
            for grandchild in self.children(child) {
                if let Some(name) = disk_name(&self.node_id(grandchild)) {
                    return Some(name);
                }
            }
        }
        None
    }

    fn node_id(&self, node: u32) -> String {
        let mut buf = [0u16; 512];
        if unsafe { (self.cm_device_id)(node, buf.as_mut_ptr(), 511, 0) } != 0 {
            return String::new();
        }
        from_wide(&buf)
    }

    fn node_multi(&self, node: u32, property: u32) -> Vec<String> {
        let mut buf = [0u16; 2048];
        let mut len = 4000u32;
        if unsafe { (self.cm_registry)(node, property, std::ptr::null_mut(), buf.as_mut_ptr() as *mut u8, &mut len, 0) } != 0 {
            return Vec::new();
        }
        split_multi(&buf)
    }

    fn children(&self, node: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut child = 0;
        if unsafe { (self.cm_child)(&mut child, node, 0) } != 0 {
            return out;
        }
        out.push(child);
        loop {
            let mut next = 0;
            if unsafe { (self.cm_sibling)(&mut next, child, 0) } != 0 {
                return out;
            }
            out.push(next);
            child = next;
        }
    }

    fn is_under(&self, mut node: u32, ancestor: u32) -> bool {
        for _ in 0..32 {
            if node == ancestor {
                return true;
            }
            let mut parent = 0;
            if unsafe { (self.cm_parent)(&mut parent, node, 0) } != 0 {
                return false;
            }
            node = parent;
        }
        false
    }

    fn interface_devices(&self, class: &Guid) -> Vec<u32> {
        let set = unsafe { (self.get_class_devs)(class, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) };
        if set == INVALID_HANDLE {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut dev = DevInfo::new();
        let mut i = 0;
        while unsafe { (self.enum_info)(set, i, &mut dev) } != 0 {
            out.push(dev.dev_inst);
            i += 1;
        }
        unsafe { (self.destroy_list)(set) };
        out
    }

    fn open(&self, instance: &str) -> Option<(DevSet, DevInfo)> {
        let set = unsafe { (self.create_list)(std::ptr::null(), std::ptr::null_mut()) };
        if set == INVALID_HANDLE {
            return None;
        }
        let id = wide(instance);
        let mut dev = DevInfo::new();
        if unsafe { (self.open_info)(set, id.as_ptr(), std::ptr::null_mut(), 0, &mut dev) } == 0 {
            unsafe { (self.destroy_list)(set) };
            return None;
        }
        Some((set, dev))
    }
}

fn api() -> Option<&'static SetupApi> {
    static API: std::sync::OnceLock<Option<SetupApi>> = std::sync::OnceLock::new();
    API.get_or_init(SetupApi::load).as_ref()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDevice {
    pub instance_id: String,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub classes: Vec<u8>,
    pub service: String,
    pub refusal: Option<&'static str>,
    pub input: bool,
}

static NAMES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn tidy(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn disk_name(id: &str) -> Option<String> {
    if !id.to_ascii_uppercase().starts_with("USBSTOR\\") {
        return None;
    }
    let part = |key: &str| {
        id.split(|c| c == '&' || c == '\\')
            .find_map(|p| p.get(..key.len()).filter(|head| head.eq_ignore_ascii_case(key)).map(|_| &p[key.len()..]))
            .map(|v| v.replace('_', " "))
            .unwrap_or_default()
    };
    let name = tidy(&format!("{} {}", part("VEN_"), part("PROD_")));
    (!name.is_empty()).then_some(name)
}

fn remembered_name(instance: &str, found: Option<String>) -> Option<String> {
    let mut names = NAMES.lock().unwrap();
    if let Some(name) = found {
        names.retain(|(i, _)| !i.eq_ignore_ascii_case(instance));
        names.push((instance.to_owned(), name.clone()));
        return Some(name);
    }
    names.iter().find(|(i, _)| i.eq_ignore_ascii_case(instance)).map(|(_, n)| n.clone())
}

fn hex_after(id: &str, key: &str) -> u16 {
    id.find(key)
        .and_then(|at| id.get(at + key.len()..at + key.len() + 4))
        .and_then(|h| u16::from_str_radix(h, 16).ok())
        .unwrap_or(0)
}

fn class_codes(ids: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for id in ids {
        let upper = id.to_ascii_uppercase();
        if let Some(at) = upper.find("CLASS_") {
            if let Some(code) = upper.get(at + 6..at + 8).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                if !out.contains(&code) {
                    out.push(code);
                }
            }
        }
    }
    out
}

pub fn list_devices() -> Vec<LocalDevice> {
    let Some(api) = api() else {
        return Vec::new();
    };
    let usb = wide("USB");
    let set = unsafe { (api.get_class_devs)(std::ptr::null(), usb.as_ptr(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_ALLCLASSES) };
    if set == INVALID_HANDLE {
        return Vec::new();
    }
    let keyboards = api.interface_devices(&KEYBOARD_INTERFACE);
    let mice = api.interface_devices(&MOUSE_INTERFACE);
    let shared = journal();
    let mut out = Vec::new();
    let mut dev = DevInfo::new();
    let mut i = 0;
    while unsafe { (api.enum_info)(set, i, &mut dev) } != 0 {
        i += 1;
        let mut buf = [0u16; 512];
        if unsafe { (api.instance_id)(set, &dev, buf.as_mut_ptr(), 511, std::ptr::null_mut()) } == 0 {
            continue;
        }
        let instance_id = from_wide(&buf);
        let upper = instance_id.to_ascii_uppercase();
        if !upper.starts_with("USB\\VID_") || upper.contains("&MI_") {
            continue;
        }
        let compatible = api.node_multi(dev.dev_inst, CM_DRP_COMPATIBLEIDS);
        let service = api.string_property(set, &dev, SPDRP_SERVICE);
        let is_hub = service.to_ascii_lowercase().starts_with("usbhub")
            || compatible.iter().any(|id| id.to_ascii_uppercase().contains("HUB"));
        let mut classes = class_codes(&compatible);
        if is_hub || classes.contains(&0x09) {
            continue;
        }
        for child in api.children(dev.dev_inst) {
            if !api.node_id(child).to_ascii_uppercase().contains("&MI_") {
                continue;
            }
            for code in class_codes(&api.node_multi(child, CM_DRP_COMPATIBLEIDS)) {
                if !classes.contains(&code) {
                    classes.push(code);
                }
            }
        }
        let only = |all: &[u32]| !all.is_empty() && all.iter().all(|n| api.is_under(*n, dev.dev_inst));
        let input = keyboards.iter().chain(mice.iter()).any(|n| api.is_under(*n, dev.dev_inst));
        let is_shared = shared.iter().any(|s| s.eq_ignore_ascii_case(&instance_id));
        let refusal = if is_shared {
            None
        } else if classes.iter().any(|c| *c == 0x01 || *c == 0x0e) {
            Some(NOT_SUPPORTED)
        } else if only(&keyboards) {
            Some(LAST_KEYBOARD)
        } else if only(&mice) {
            Some(LAST_MOUSE)
        } else {
            None
        };
        out.push(LocalDevice {
            name: remembered_name(&instance_id, api.storage_name(dev.dev_inst))
                .unwrap_or_else(|| api.device_name(set, &dev)),
            vendor: hex_after(&upper, "VID_"),
            product: hex_after(&upper, "PID_"),
            classes,
            service,
            refusal,
            instance_id,
            input,
        });
    }
    unsafe { (api.destroy_list)(set) };
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn journal_path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("usb-shared.txt"))
}

static JOURNAL_LOCK: Mutex<()> = Mutex::new(());

pub fn journal() -> Vec<String> {
    let Some(path) = journal_path() else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn write_journal(entries: &[String]) {
    if let Some(path) = journal_path() {
        if entries.is_empty() {
            let _ = std::fs::remove_file(path);
        } else {
            let _ = std::fs::write(path, entries.join("\r\n") + "\r\n");
        }
    }
}

fn journal_add(instance: &str) {
    let _l = JOURNAL_LOCK.lock().unwrap();
    let mut entries = journal();
    if !entries.iter().any(|e| e.eq_ignore_ascii_case(instance)) {
        entries.push(instance.to_owned());
        write_journal(&entries);
    }
}

fn journal_remove(instance: &str) {
    let _l = JOURNAL_LOCK.lock().unwrap();
    let entries: Vec<String> = journal().into_iter().filter(|e| !e.eq_ignore_ascii_case(instance)).collect();
    write_journal(&entries);
}

pub fn take_device(instance: &str) -> Result<(), String> {
    if let Some(refusal) = switch_refusal() {
        return Err(refusal.to_owned());
    }
    let device = list_devices()
        .into_iter()
        .find(|d| d.instance_id.eq_ignore_ascii_case(instance))
        .ok_or(SWITCH_FAILED)?;
    if let Some(refusal) = device.refusal {
        return Err(refusal.to_owned());
    }
    if device.service.eq_ignore_ascii_case("WINUSB") {
        return Ok(());
    }
    journal_add(instance);
    let started = std::time::Instant::now();
    match switch_to_winusb(instance) {
        Ok(()) => {
            if !wait_for_driver(instance, true) {
                give_back(instance);
                return Err(SWITCH_FAILED.to_owned());
            }
            log::info!("USB sharing: took {} from {} in {} ms", instance, device.service, started.elapsed().as_millis());
            Ok(())
        }
        Err(step) => {
            log::error!("USB sharing: switch of {} failed at {}: {}", instance, step, last_error());
            give_back(instance);
            Err(if step == "in use" { IN_USE } else { SWITCH_FAILED }.to_owned())
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn switch_refusal() -> Option<&'static str> {
    is_wow64().then_some(NEEDS_64_BIT)
}

#[cfg(target_arch = "x86")]
fn switch_refusal() -> Option<&'static str> {
    if !is_wow64() {
        Some(NEEDS_64_BIT_WINDOWS)
    } else if !super::helper::available() {
        Some(NEEDS_64_BIT)
    } else {
        None
    }
}

#[cfg(target_arch = "x86")]
fn switch_to_winusb(instance: &str) -> Result<(), &'static str> {
    match super::helper::run("take", instance) {
        Some(0) => Ok(()),
        Some(super::helper::IN_USE) => Err("in use"),
        _ => Err("helper"),
    }
}

#[cfg(target_arch = "x86_64")]
fn switch_to_winusb(instance: &str) -> Result<(), &'static str> {
    let api = api().ok_or("setupapi")?;
    let (set, mut dev) = api.open(instance).ok_or("open")?;
    let result = (|| {
        let class = wide(USB_DEVICE_CLASS);
        if unsafe { (api.set_property)(set, &mut dev, SPDRP_CLASSGUID, class.as_ptr() as *const u8, (class.len() * 2) as u32) } == 0 {
            return Err("class");
        }
        Ok(())
    })();
    unsafe { (api.destroy_list)(set) };
    result?;
    let (set, mut dev) = api.open(instance).ok_or("reopen")?;
    let result = (|| {
        let mut params: InstallParams = unsafe { std::mem::zeroed() };
        params.size = std::mem::size_of::<InstallParams>() as u32;
        if unsafe { (api.get_params)(set, &dev, &mut params) } == 0 {
            return Err("params");
        }
        params.flags |= DI_ENUMSINGLEINF;
        params.flags_ex |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
        let inf = wide(&format!("{}\\INF\\winusb.inf", root));
        params.driver_path[..inf.len().min(259)].copy_from_slice(&inf[..inf.len().min(259)]);
        if unsafe { (api.set_params)(set, &dev, &params) } == 0 {
            return Err("set params");
        }
        if unsafe { (api.build_drivers)(set, &mut dev, SPDIT_CLASSDRIVER) } == 0 {
            return Err("driver list");
        }
        let mut chosen = None;
        let mut index = 0;
        loop {
            let mut info: DriverInfo = unsafe { std::mem::zeroed() };
            info.size = std::mem::size_of::<DriverInfo>() as u32;
            if unsafe { (api.enum_drivers)(set, &dev, SPDIT_CLASSDRIVER, index, &mut info) } == 0 {
                break;
            }
            index += 1;
            let mut detail = vec![0u64; 1024];
            let head = detail.as_mut_ptr() as *mut DriverDetail;
            unsafe { (*head).size = std::mem::size_of::<DriverDetail>() as u32 };
            let ok = unsafe { (api.driver_detail)(set, &dev, &info, head, 8192, std::ptr::null_mut()) };
            if ok == 0 {
                continue;
            }
            let ids = unsafe {
                let start = std::ptr::addr_of!((*head).hardware_id) as *const u16;
                let available = (8192 - (start as usize - head as usize)) / 2;
                std::slice::from_raw_parts(start, available)
            };
            if from_wide(ids).eq_ignore_ascii_case(WINUSB_HARDWARE_ID) {
                chosen = Some(info);
                break;
            }
        }
        let mut info = chosen.ok_or("no WinUSB driver")?;
        if unsafe { (api.select_driver)(set, &mut dev, &mut info) } == 0 {
            return Err("select");
        }
        let mut reboot = 0;
        if unsafe { (api.install_device)(std::ptr::null_mut(), set, &mut dev, &mut info, 0, &mut reboot) } == 0 {
            return Err("install");
        }
        if reboot != 0 {
            return Err("in use");
        }
        Ok(())
    })();
    unsafe { (api.destroy_list)(set) };
    result
}

enum Restore {
    Done,
    AtRestart,
    Failed,
}

#[cfg(target_arch = "x86")]
fn reinstall_best_driver(instance: &str) -> Restore {
    match super::helper::run("restore", instance) {
        Some(0) if wait_for_driver(instance, false) => Restore::Done,
        Some(super::helper::AT_RESTART) => Restore::AtRestart,
        _ => Restore::Failed,
    }
}

#[cfg(target_arch = "x86_64")]
fn reinstall_best_driver(instance: &str) -> Restore {
    let Some(api) = api() else {
        return Restore::Failed;
    };
    let Some((set, mut dev)) = api.open(instance) else {
        return Restore::Failed;
    };
    let mut reboot = 0;
    let ok = unsafe { (api.install_device)(std::ptr::null_mut(), set, &mut dev, std::ptr::null_mut(), 0, &mut reboot) } != 0;
    unsafe { (api.destroy_list)(set) };
    if !ok {
        log::warn!("USB sharing: reinstall of {} failed: {}", instance, last_error());
        return Restore::Failed;
    }
    if reboot != 0 {
        return Restore::AtRestart;
    }
    if wait_for_driver(instance, false) {
        Restore::Done
    } else {
        Restore::Failed
    }
}

#[cfg(target_arch = "x86")]
fn remove_and_rescan(instance: &str) {
    if super::helper::run("remove", instance) != Some(0) {
        give_back_with_pnputil(instance);
    }
}

#[cfg(target_arch = "x86_64")]
fn remove_and_rescan(instance: &str) {
    let removed = api().and_then(|api| {
        let (set, mut dev) = api.open(instance)?;
        let mut parent = 0;
        unsafe { (api.cm_parent)(&mut parent, dev.dev_inst, 0) };
        let removed = unsafe { (api.call_installer)(DIF_REMOVE, set, &mut dev) } != 0;
        unsafe { (api.destroy_list)(set) };
        if !removed {
            log::error!("USB sharing: could not remove {}: {}", instance, last_error());
            return None;
        }
        if parent != 0 {
            unsafe { (api.cm_reenumerate)(parent, 1) };
        }
        Some(())
    });
    if removed.is_none() {
        give_back_with_pnputil(instance);
    }
}

pub fn give_back(instance: &str) {
    if !is_taken(instance) {
        return;
    }
    match reinstall_best_driver(instance) {
        Restore::Done => {}
        Restore::AtRestart => {
            log::warn!("USB sharing: {} gets its driver back at the next restart", instance);
            return;
        }
        Restore::Failed => {
            let on_winusb = service_of(instance).eq_ignore_ascii_case("WINUSB");
            if !(on_winusb && running_cleanly(instance)) {
                log::error!("USB sharing: left {} as it is, it is in use", instance);
                return;
            }
            remove_and_rescan(instance);
        }
    }
    journal_remove(instance);
    log::info!("USB sharing: gave {} back to its driver", instance);
}

fn give_back_with_pnputil(instance: &str) {
    use std::os::windows::process::CommandExt;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let mut exe = PathBuf::from(&root).join("Sysnative\\pnputil.exe");
    if !exe.exists() {
        exe = PathBuf::from(&root).join("System32\\pnputil.exe");
    }
    for args in [vec!["/remove-device", instance], vec!["/scan-devices"]] {
        let _ = std::process::Command::new(&exe).args(args).creation_flags(0x0800_0000).output();
    }
}

pub fn give_back_all() {
    for instance in journal() {
        give_back(&instance);
    }
}

pub fn is_taken(instance: &str) -> bool {
    journal().iter().any(|e| e.eq_ignore_ascii_case(instance))
}

fn running_cleanly(instance: &str) -> bool {
    let Some(api) = api() else {
        return false;
    };
    let id = wide(instance);
    let mut node = 0;
    if unsafe { (api.cm_locate)(&mut node, id.as_ptr(), 0) } != 0 {
        return false;
    }
    let mut status = 0;
    let mut problem = 0;
    if unsafe { (api.cm_status)(&mut status, &mut problem, node, 0) } != 0 {
        return false;
    }
    status & DN_STARTED != 0 && status & DN_NEED_RESTART == 0 && problem == 0
}

fn wait_for_driver(instance: &str, want_winusb: bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let service = service_of(instance);
        let on_winusb = service.eq_ignore_ascii_case("WINUSB");
        if !service.is_empty() && on_winusb == want_winusb && running_cleanly(instance) {
            return true;
        }
        if std::time::Instant::now() > deadline {
            log::warn!("USB sharing: {} is on [{}] and not running cleanly", instance, service);
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

pub fn service_of(instance: &str) -> String {
    let Some(api) = api() else {
        return String::new();
    };
    let Some((set, dev)) = api.open(instance) else {
        return String::new();
    };
    let node = dev.dev_inst;
    unsafe { (api.destroy_list)(set) };
    api.node_multi(node, CM_DRP_SERVICE).into_iter().next().unwrap_or_default()
}

type WinUsbHandle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct SetupPacket {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InterfaceDescriptor {
    length: u8,
    descriptor_type: u8,
    number: u8,
    alternate: u8,
    endpoints: u8,
    class: u8,
    subclass: u8,
    protocol: u8,
    name: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PipeInfo {
    pipe_type: i32,
    pipe_id: u8,
    max_packet: u16,
    interval: u8,
}

struct WinUsbApi {
    _lib: Library,
    initialize: unsafe extern "system" fn(Handle, *mut WinUsbHandle) -> i32,
    free: unsafe extern "system" fn(WinUsbHandle) -> i32,
    associated: unsafe extern "system" fn(WinUsbHandle, u8, *mut WinUsbHandle) -> i32,
    query_interface: unsafe extern "system" fn(WinUsbHandle, u8, *mut InterfaceDescriptor) -> i32,
    query_pipe: unsafe extern "system" fn(WinUsbHandle, u8, u8, *mut PipeInfo) -> i32,
    query_info: unsafe extern "system" fn(WinUsbHandle, u32, *mut u32, *mut c_void) -> i32,
    control: unsafe extern "system" fn(WinUsbHandle, SetupPacket, *mut u8, u32, *mut u32, *mut c_void) -> i32,
    read: unsafe extern "system" fn(WinUsbHandle, u8, *mut u8, u32, *mut u32, *mut c_void) -> i32,
    write: unsafe extern "system" fn(WinUsbHandle, u8, *const u8, u32, *mut u32, *mut c_void) -> i32,
    abort: unsafe extern "system" fn(WinUsbHandle, u8) -> i32,
    reset: unsafe extern "system" fn(WinUsbHandle, u8) -> i32,
    set_alternate: unsafe extern "system" fn(WinUsbHandle, u8) -> i32,
    set_policy: unsafe extern "system" fn(WinUsbHandle, u8, u32, u32, *const c_void) -> i32,
}

impl WinUsbApi {
    fn load() -> Option<Self> {
        let lib = Library::system("winusb.dll")?;
        Some(Self {
            initialize: sym!(lib, "WinUsb_Initialize"),
            free: sym!(lib, "WinUsb_Free"),
            associated: sym!(lib, "WinUsb_GetAssociatedInterface"),
            query_interface: sym!(lib, "WinUsb_QueryInterfaceSettings"),
            query_pipe: sym!(lib, "WinUsb_QueryPipe"),
            query_info: sym!(lib, "WinUsb_QueryDeviceInformation"),
            control: sym!(lib, "WinUsb_ControlTransfer"),
            read: sym!(lib, "WinUsb_ReadPipe"),
            write: sym!(lib, "WinUsb_WritePipe"),
            abort: sym!(lib, "WinUsb_AbortPipe"),
            reset: sym!(lib, "WinUsb_ResetPipe"),
            set_alternate: sym!(lib, "WinUsb_SetCurrentAlternateSetting"),
            set_policy: sym!(lib, "WinUsb_SetPipePolicy"),
            _lib: lib,
        })
    }
}

struct Interface {
    number: u8,
    handle: WinUsbHandle,
    endpoints: Vec<(u8, i32, u16)>,
}

pub type Device = WinUsbDevice;

pub struct WinUsbDevice {
    api: WinUsbApi,
    _file: OwnedHandle,
    interfaces: Mutex<Vec<Interface>>,
    speed: u32,
}

unsafe impl Send for WinUsbDevice {}
unsafe impl Sync for WinUsbDevice {}

fn status_of(code: u32) -> i32 {
    log::debug!("USB sharing: WinUSB error {}", code);
    match code {
        31 => usbip::EPIPE,
        121 => usbip::ETIMEDOUT,
        23 => usbip::EOVERFLOW,
        995 => usbip::ENOENT,
        2 | 22 | 433 | 1167 => usbip::ENODEV,
        _ => usbip::EPROTO,
    }
}

impl WinUsbDevice {
    pub fn open(instance: &str) -> Result<Self, String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match Self::open_once(instance) {
                Err(e) if std::time::Instant::now() < deadline => {
                    log::info!("USB sharing: open {} not ready yet: {}", instance, e);
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                result => return result,
            }
        }
    }

    fn open_once(instance: &str) -> Result<Self, String> {
        let api = WinUsbApi::load().ok_or(OPEN_FAILED)?;
        let path = interface_paths(&USB_DEVICE_INTERFACE, Some(instance))
            .into_iter()
            .next()
            .ok_or(OPEN_FAILED)?;
        let file = open_device(&path, true).map_err(|e| {
            log::error!("USB sharing: open {} failed {}", instance, e);
            OPEN_FAILED.to_owned()
        })?;
        let mut first: WinUsbHandle = std::ptr::null_mut();
        if unsafe { (api.initialize)(file.0, &mut first) } == 0 {
            log::error!("USB sharing: WinUsb_Initialize failed {}", last_error());
            return Err(OPEN_FAILED.to_owned());
        }
        let mut handles = vec![first];
        for index in 0..32u8 {
            let mut next: WinUsbHandle = std::ptr::null_mut();
            if unsafe { (api.associated)(first, index, &mut next) } == 0 {
                break;
            }
            handles.push(next);
        }
        let mut interfaces = Vec::new();
        for handle in handles {
            let mut descriptor = InterfaceDescriptor::default();
            unsafe { (api.query_interface)(handle, 0, &mut descriptor) };
            let mut interface = Interface {
                number: descriptor.number,
                handle,
                endpoints: Vec::new(),
            };
            load_endpoints(&api, &mut interface, 0);
            interfaces.push(interface);
        }
        let mut device = Self {
            api,
            _file: file,
            interfaces: Mutex::new(interfaces),
            speed: usbip::SPEED_FULL,
        };
        device.speed = device.find_speed();
        Ok(device)
    }

    fn find_speed(&self) -> u32 {
        let handle = self.interfaces.lock().unwrap()[0].handle;
        let mut speed = 0u8;
        let mut len = 1u32;
        unsafe { (self.api.query_info)(handle, 1, &mut len, &mut speed as *mut u8 as *mut c_void) };
        let descriptor = self.control([0x80, 6, 0, 1, 0, 0, 18, 0], &[]).unwrap_or_default();
        if descriptor.len() >= 8 && descriptor[3] >= 3 && descriptor[7] == 9 {
            return usbip::SPEED_SUPER;
        }
        let only_small_interrupts = self
            .interfaces
            .lock()
            .unwrap()
            .iter()
            .all(|i| i.endpoints.iter().all(|(_, kind, size)| *kind == 3 && *size <= 8));
        match speed {
            3 => usbip::SPEED_HIGH,
            1 if descriptor.len() >= 8 && descriptor[7] == 8 && only_small_interrupts => usbip::SPEED_LOW,
            _ => usbip::SPEED_FULL,
        }
    }

    fn handle_for_interface(&self, number: u8) -> Option<WinUsbHandle> {
        let interfaces = self.interfaces.lock().unwrap();
        interfaces.iter().find(|i| i.number == number).map(|i| i.handle)
    }

    fn handle_for_endpoint(&self, endpoint: u8) -> Option<(WinUsbHandle, i32)> {
        let interfaces = self.interfaces.lock().unwrap();
        interfaces.iter().find_map(|i| {
            i.endpoints
                .iter()
                .find(|(e, _, _)| *e == endpoint)
                .map(|(_, kind, _)| (i.handle, *kind))
        })
    }

    fn first_handle(&self) -> WinUsbHandle {
        self.interfaces.lock().unwrap()[0].handle
    }
}

fn load_endpoints(api: &WinUsbApi, interface: &mut Interface, alternate: u8) {
    let mut descriptor = InterfaceDescriptor::default();
    if unsafe { (api.query_interface)(interface.handle, alternate, &mut descriptor) } == 0 {
        return;
    }
    interface.endpoints.clear();
    for index in 0..descriptor.endpoints {
        let mut pipe = PipeInfo::default();
        if unsafe { (api.query_pipe)(interface.handle, alternate, index, &mut pipe) } != 0 {
            if pipe.pipe_id & 0x80 != 0 {
                let on = 1u8;
                unsafe { (api.set_policy)(interface.handle, pipe.pipe_id, AUTO_FLUSH, 1, &on as *const u8 as *const c_void) };
            }
            interface.endpoints.push((pipe.pipe_id, pipe.pipe_type, pipe.max_packet));
        }
    }
}

impl Drop for WinUsbDevice {
    fn drop(&mut self) {
        let interfaces = self.interfaces.lock().unwrap();
        for interface in interfaces.iter().skip(1) {
            unsafe { (self.api.free)(interface.handle) };
        }
        if let Some(first) = interfaces.first() {
            unsafe { (self.api.free)(first.handle) };
        }
    }
}

impl Backend for WinUsbDevice {
    fn speed(&self) -> u32 {
        self.speed
    }

    fn control(&self, setup: [u8; 8], out: &[u8]) -> Result<Vec<u8>, i32> {
        let packet = SetupPacket {
            request_type: setup[0],
            request: setup[1],
            value: u16::from_le_bytes([setup[2], setup[3]]),
            index: u16::from_le_bytes([setup[4], setup[5]]),
            length: u16::from_le_bytes([setup[6], setup[7]]),
        };
        let handle = match setup[0] & 0x1f {
            1 => self.handle_for_interface(setup[4]),
            2 => self.handle_for_endpoint(setup[4]).map(|(h, _)| h),
            _ => None,
        }
        .unwrap_or_else(|| self.first_handle());
        let is_in = setup[0] & 0x80 != 0;
        let mut buf = if is_in { vec![0u8; packet.length as usize] } else { out.to_vec() };
        let mut moved = 0u32;
        let ok = unsafe {
            (self.api.control)(handle, packet, buf.as_mut_ptr(), buf.len() as u32, &mut moved, std::ptr::null_mut())
        };
        if ok == 0 {
            return Err(status_of(last_error()));
        }
        if is_in {
            buf.truncate(moved as usize);
            Ok(buf)
        } else {
            Ok(Vec::new())
        }
    }

    fn transfer(&self, endpoint: u8, out: &[u8], in_len: u32) -> Result<Done, i32> {
        let (handle, kind) = self.handle_for_endpoint(endpoint).ok_or(usbip::EPIPE)?;
        if kind == 1 {
            return Err(usbip::EINVAL);
        }
        let mut moved = 0u32;
        if endpoint & 0x80 != 0 {
            let mut buf = vec![0u8; in_len as usize];
            let ok = unsafe { (self.api.read)(handle, endpoint, buf.as_mut_ptr(), in_len, &mut moved, std::ptr::null_mut()) };
            if ok == 0 {
                return Err(status_of(last_error()));
            }
            buf.truncate(moved as usize);
            Ok(Done { length: moved, data: buf })
        } else {
            let ok = unsafe { (self.api.write)(handle, endpoint, out.as_ptr(), out.len() as u32, &mut moved, std::ptr::null_mut()) };
            if ok == 0 {
                return Err(status_of(last_error()));
            }
            Ok(Done { length: moved, data: Vec::new() })
        }
    }

    fn abort(&self, endpoint: u8) {
        if let Some((handle, _)) = self.handle_for_endpoint(endpoint) {
            unsafe { (self.api.abort)(handle, endpoint) };
        }
    }

    fn select_alternate(&self, interface: u8, alternate: u8) -> Result<(), i32> {
        let mut interfaces = self.interfaces.lock().unwrap();
        let target = interfaces.iter_mut().find(|i| i.number == interface).ok_or(usbip::EPIPE)?;
        if unsafe { (self.api.set_alternate)(target.handle, alternate) } == 0 {
            return Err(status_of(last_error()));
        }
        load_endpoints(&self.api, target, alternate);
        Ok(())
    }

    fn clear_halt(&self, endpoint: u8) -> Result<(), i32> {
        let (handle, _) = self.handle_for_endpoint(endpoint).ok_or(usbip::EPIPE)?;
        if unsafe { (self.api.reset)(handle, endpoint) } == 0 {
            return Err(status_of(last_error()));
        }
        Ok(())
    }
}
