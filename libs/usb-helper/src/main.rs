#![no_std]
#![no_main]

use core::{ffi::c_void, ptr};

type Handle = *mut c_void;

const INVALID_HANDLE: Handle = -1isize as Handle;
const SPDRP_CLASSGUID: u32 = 8;
const DI_ENUMSINGLEINF: u32 = 0x10000;
const DI_FLAGSEX_ALLOWEXCLUDEDDRVS: u32 = 0x800;
const SPDIT_CLASSDRIVER: u32 = 1;
const DIF_REMOVE: u32 = 5;
const HEAP_ZERO_MEMORY: u32 = 8;
const DETAIL_SIZE: u32 = 8192;
const MAX_ID: usize = 400;

const DONE: u32 = 0;
const AT_RESTART: u32 = 1;
const BAD_ARGS: u32 = 2;
const OPEN: u32 = 3;
const CLASS: u32 = 4;
const REOPEN: u32 = 5;
const PARAMS: u32 = 6;
const SET_PARAMS: u32 = 7;
const DRIVER_LIST: u32 = 8;
const NO_WINUSB: u32 = 9;
const SELECT: u32 = 10;
const INSTALL: u32 = 11;
const IN_USE: u32 = 12;
const REMOVE: u32 = 13;
const MEMORY: u32 = 14;

const USB_DEVICE_CLASS: &[u8] = b"{88BAE032-5A81-49F0-BC3D-A4FF138216D6}";
const WINUSB_HARDWARE_ID: &[u8] = b"USB\\MS_COMP_WINUSB";
const WINUSB_INF: &[u8] = b"\\INF\\winusb.inf";

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct DevInfo {
    size: u32,
    class: Guid,
    dev_inst: u32,
    reserved: usize,
}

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

#[repr(C)]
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

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn GetCommandLineW() -> *const u16;
    fn ExitProcess(code: u32) -> !;
    fn GetLastError() -> u32;
    fn GetProcessHeap() -> Handle;
    fn HeapAlloc(heap: Handle, flags: u32, size: usize) -> *mut c_void;
    fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
}

#[link(name = "setupapi", kind = "raw-dylib")]
extern "system" {
    fn SetupDiCreateDeviceInfoList(class: *const Guid, parent: Handle) -> Handle;
    fn SetupDiDestroyDeviceInfoList(set: Handle) -> i32;
    fn SetupDiOpenDeviceInfoW(set: Handle, id: *const u16, parent: Handle, flags: u32, dev: *mut DevInfo) -> i32;
    fn SetupDiSetDeviceRegistryPropertyW(set: Handle, dev: *mut DevInfo, property: u32, buffer: *const u8, size: u32) -> i32;
    fn SetupDiGetDeviceInstallParamsW(set: Handle, dev: *const DevInfo, params: *mut InstallParams) -> i32;
    fn SetupDiSetDeviceInstallParamsW(set: Handle, dev: *const DevInfo, params: *const InstallParams) -> i32;
    fn SetupDiBuildDriverInfoList(set: Handle, dev: *mut DevInfo, kind: u32) -> i32;
    fn SetupDiEnumDriverInfoW(set: Handle, dev: *const DevInfo, kind: u32, index: u32, info: *mut DriverInfo) -> i32;
    fn SetupDiGetDriverInfoDetailW(
        set: Handle,
        dev: *const DevInfo,
        info: *const DriverInfo,
        detail: *mut DriverDetail,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn SetupDiSetSelectedDriverW(set: Handle, dev: *mut DevInfo, info: *mut DriverInfo) -> i32;
    fn SetupDiCallClassInstaller(function: u32, set: Handle, dev: *mut DevInfo) -> i32;
}

#[link(name = "newdev", kind = "raw-dylib")]
extern "system" {
    fn DiInstallDevice(parent: Handle, set: Handle, dev: *mut DevInfo, info: *mut DriverInfo, flags: u32, reboot: *mut i32) -> i32;
}

#[link(name = "cfgmgr32", kind = "raw-dylib")]
extern "system" {
    fn CM_Get_Parent(parent: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Reenumerate_DevNode(node: u32, flags: u32) -> u32;
}

fn failed(step: u32) -> u32 {
    (step << 24) | (unsafe { GetLastError() } & 0x00FF_FFFF)
}

fn lower(c: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&c) {
        c + 32
    } else {
        c
    }
}

fn same_text(wide: &[u16], text: &[u8]) -> bool {
    wide.len() == text.len() && wide.iter().zip(text).all(|(w, t)| lower(*w) == lower(*t as u16))
}

fn starts_with_text(wide: &[u16], text: &[u8]) -> bool {
    wide.len() >= text.len() && same_text(&wide[..text.len()], text)
}

struct Args {
    verb: [u16; 8],
    verb_len: usize,
    id: [u16; MAX_ID + 1],
}

unsafe fn read_args(args: &mut Args) -> bool {
    let line = GetCommandLineW();
    let mut len = 0;
    while *line.add(len) != 0 {
        len += 1;
    }
    let line = core::slice::from_raw_parts(line, len);
    let mut i = 0;
    if line.first() == Some(&(b'"' as u16)) {
        i = 1;
        while i < len && line[i] != b'"' as u16 {
            i += 1;
        }
        i += 1;
    } else {
        while i < len && line[i] != b' ' as u16 {
            i += 1;
        }
    }
    let mut tokens: [(usize, usize); 2] = [(0, 0); 2];
    for token in tokens.iter_mut() {
        while i < len && (line[i] == b' ' as u16 || line[i] == b'\t' as u16) {
            i += 1;
        }
        let quoted = i < len && line[i] == b'"' as u16;
        if quoted {
            i += 1;
        }
        let start = i;
        while i < len && line[i] != if quoted { b'"' } else { b' ' } as u16 {
            i += 1;
        }
        *token = (start, i);
        if quoted {
            i += 1;
        }
    }
    while i < len && line[i] == b' ' as u16 {
        i += 1;
    }
    if i != len {
        return false;
    }
    let verb = &line[tokens[0].0..tokens[0].1];
    let id = &line[tokens[1].0..tokens[1].1];
    if verb.is_empty() || verb.len() > args.verb.len() || id.len() > MAX_ID || !starts_with_text(id, b"USB\\") {
        return false;
    }
    if id.iter().any(|c| *c <= b' ' as u16 || *c == b'"' as u16) {
        return false;
    }
    args.verb[..verb.len()].copy_from_slice(verb);
    args.verb_len = verb.len();
    args.id[..id.len()].copy_from_slice(id);
    args.id[id.len()] = 0;
    true
}

struct Device {
    set: Handle,
    dev: DevInfo,
}

impl Device {
    unsafe fn open(id: *const u16, step: u32) -> Result<Self, u32> {
        let set = SetupDiCreateDeviceInfoList(ptr::null(), ptr::null_mut());
        if set == INVALID_HANDLE {
            return Err(failed(step));
        }
        let mut device = Device {
            set,
            dev: DevInfo {
                size: core::mem::size_of::<DevInfo>() as u32,
                class: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
                dev_inst: 0,
                reserved: 0,
            },
        };
        if SetupDiOpenDeviceInfoW(set, id, ptr::null_mut(), 0, &mut device.dev) == 0 {
            return Err(failed(step));
        }
        Ok(device)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.set) };
    }
}

#[inline(never)]
unsafe fn set_usb_class(id: *const u16) -> u32 {
    let mut device = match Device::open(id, OPEN) {
        Ok(device) => device,
        Err(code) => return code,
    };
    let mut class = [0u16; 39];
    for (w, b) in class.iter_mut().zip(USB_DEVICE_CLASS) {
        *w = *b as u16;
    }
    if SetupDiSetDeviceRegistryPropertyW(device.set, &mut device.dev, SPDRP_CLASSGUID, class.as_ptr() as *const u8, 78) == 0 {
        return failed(CLASS);
    }
    DONE
}

#[inline(never)]
unsafe fn limit_to_winusb_inf(device: &Device) -> u32 {
    let mut params: InstallParams = core::mem::zeroed();
    params.size = core::mem::size_of::<InstallParams>() as u32;
    if SetupDiGetDeviceInstallParamsW(device.set, &device.dev, &mut params) == 0 {
        return failed(PARAMS);
    }
    params.flags |= DI_ENUMSINGLEINF;
    params.flags_ex |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
    let room = params.driver_path.len() - WINUSB_INF.len() - 1;
    let root = GetSystemWindowsDirectoryW(params.driver_path.as_mut_ptr(), room as u32) as usize;
    if root == 0 || root >= room {
        return failed(PARAMS);
    }
    for (i, b) in WINUSB_INF.iter().enumerate() {
        params.driver_path[root + i] = *b as u16;
    }
    params.driver_path[root + WINUSB_INF.len()] = 0;
    if SetupDiSetDeviceInstallParamsW(device.set, &device.dev, &params) == 0 {
        return failed(SET_PARAMS);
    }
    DONE
}

#[inline(never)]
unsafe fn is_winusb(device: &Device, info: &DriverInfo, detail: *mut DriverDetail) -> bool {
    ptr::write_bytes(detail as *mut u8, 0, DETAIL_SIZE as usize);
    (*detail).size = core::mem::size_of::<DriverDetail>() as u32;
    if SetupDiGetDriverInfoDetailW(device.set, &device.dev, info, detail, DETAIL_SIZE, ptr::null_mut()) == 0 {
        return false;
    }
    let start = ptr::addr_of!((*detail).hardware_id) as *const u16;
    let room = (DETAIL_SIZE as usize - (start as usize - detail as usize)) / 2;
    let ids = core::slice::from_raw_parts(start, room);
    let end = ids.iter().position(|c| *c == 0).unwrap_or(room);
    same_text(&ids[..end], WINUSB_HARDWARE_ID)
}

#[inline(never)]
unsafe fn take(id: *const u16) -> u32 {
    let result = set_usb_class(id);
    if result != DONE {
        return result;
    }
    let mut device = match Device::open(id, REOPEN) {
        Ok(device) => device,
        Err(code) => return code,
    };
    let result = limit_to_winusb_inf(&device);
    if result != DONE {
        return result;
    }
    if SetupDiBuildDriverInfoList(device.set, &mut device.dev, SPDIT_CLASSDRIVER) == 0 {
        return failed(DRIVER_LIST);
    }
    let detail = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, DETAIL_SIZE as usize) as *mut DriverDetail;
    if detail.is_null() {
        return failed(MEMORY);
    }
    let mut info: DriverInfo = core::mem::zeroed();
    let mut index = 0;
    loop {
        info.size = core::mem::size_of::<DriverInfo>() as u32;
        if SetupDiEnumDriverInfoW(device.set, &device.dev, SPDIT_CLASSDRIVER, index, &mut info) == 0 {
            return failed(NO_WINUSB);
        }
        index += 1;
        if is_winusb(&device, &info, detail) {
            break;
        }
    }
    if SetupDiSetSelectedDriverW(device.set, &mut device.dev, &mut info) == 0 {
        return failed(SELECT);
    }
    let mut reboot = 0;
    if DiInstallDevice(ptr::null_mut(), device.set, &mut device.dev, &mut info, 0, &mut reboot) == 0 {
        return failed(INSTALL);
    }
    if reboot != 0 {
        return IN_USE << 24;
    }
    DONE
}

#[inline(never)]
unsafe fn restore(id: *const u16) -> u32 {
    let mut device = match Device::open(id, OPEN) {
        Ok(device) => device,
        Err(code) => return code,
    };
    let mut reboot = 0;
    if DiInstallDevice(ptr::null_mut(), device.set, &mut device.dev, ptr::null_mut(), 0, &mut reboot) == 0 {
        return failed(INSTALL);
    }
    if reboot != 0 {
        AT_RESTART
    } else {
        DONE
    }
}

#[inline(never)]
unsafe fn remove(id: *const u16) -> u32 {
    let mut device = match Device::open(id, OPEN) {
        Ok(device) => device,
        Err(code) => return code,
    };
    let mut parent = 0;
    CM_Get_Parent(&mut parent, device.dev.dev_inst, 0);
    if SetupDiCallClassInstaller(DIF_REMOVE, device.set, &mut device.dev) == 0 {
        return failed(REMOVE);
    }
    if parent != 0 {
        CM_Reenumerate_DevNode(parent, 1);
    }
    DONE
}

unsafe fn run() -> u32 {
    let mut args = Args { verb: [0; 8], verb_len: 0, id: [0; MAX_ID + 1] };
    if !read_args(&mut args) {
        return BAD_ARGS << 24;
    }
    let verb = &args.verb[..args.verb_len];
    let id = args.id.as_ptr();
    if same_text(verb, b"take") {
        take(id)
    } else if same_text(verb, b"restore") {
        restore(id)
    } else if same_text(verb, b"remove") {
        remove(id)
    } else {
        BAD_ARGS << 24
    }
}

#[no_mangle]
pub extern "system" fn start() -> ! {
    unsafe { ExitProcess(run()) }
}

#[no_mangle]
unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    for i in 0..len {
        ptr::write_volatile(dst.add(i), ptr::read_volatile(src.add(i)));
    }
    dst
}

#[no_mangle]
unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, len: usize) -> *mut u8 {
    if (dst as usize) <= (src as usize) {
        return memcpy(dst, src, len);
    }
    for i in (0..len).rev() {
        ptr::write_volatile(dst.add(i), ptr::read_volatile(src.add(i)));
    }
    dst
}

#[no_mangle]
unsafe extern "C" fn memset(dst: *mut u8, value: i32, len: usize) -> *mut u8 {
    for i in 0..len {
        ptr::write_volatile(dst.add(i), value as u8);
    }
    dst
}

#[no_mangle]
unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, len: usize) -> i32 {
    for i in 0..len {
        let (x, y) = (ptr::read_volatile(a.add(i)), ptr::read_volatile(b.add(i)));
        if x != y {
            return x as i32 - y as i32;
        }
    }
    0
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(BAD_ARGS << 24) }
}
