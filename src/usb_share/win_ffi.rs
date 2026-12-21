use std::ffi::{c_void, CString};

pub type Handle = *mut c_void;
pub const INVALID_HANDLE: Handle = -1isize as Handle;
pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const FILE_SHARE_READ_WRITE: u32 = 3;
pub const OPEN_EXISTING: u32 = 3;
pub const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(name: *const u16, file: Handle, flags: u32) -> Handle;
    fn GetProcAddress(module: Handle, name: *const i8) -> *mut c_void;
    pub fn GetLastError() -> u32;
    pub fn CloseHandle(handle: Handle) -> i32;
    pub fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    pub fn DeviceIoControl(
        device: Handle,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    pub fn CreateEventW(security: *mut c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
    pub fn SetEvent(event: Handle) -> i32;
    pub fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    pub fn LocalFree(memory: *mut c_void) -> *mut c_void;
    pub fn IsWow64Process(process: Handle, wow64: *mut i32) -> i32;
    pub fn GetCurrentProcess() -> Handle;
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_multi(items: &[&str]) -> Vec<u16> {
    let mut out = Vec::new();
    for item in items {
        out.extend(item.encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn split_multi(buf: &[u16]) -> Vec<String> {
    buf.split(|c| *c == 0)
        .take_while(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

pub fn is_wow64() -> bool {
    let mut wow = 0;
    unsafe { IsWow64Process(GetCurrentProcess(), &mut wow) != 0 && wow != 0 }
}

pub struct Library(Handle);

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    pub fn system(name: &str) -> Option<Self> {
        let name = wide(name);
        let module = unsafe {
            LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            None
        } else {
            Some(Self(module))
        }
    }

    pub unsafe fn get<T: Copy>(&self, name: &str) -> Option<T> {
        let name = CString::new(name).ok()?;
        let symbol = GetProcAddress(self.0, name.as_ptr());
        if symbol.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&symbol))
        }
    }
}

pub struct OwnedHandle(pub Handle);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

pub fn open_device(path: &str, overlapped: bool) -> Result<OwnedHandle, u32> {
    let path = wide(path);
    let flags = if overlapped { FILE_FLAG_OVERLAPPED } else { 0 };
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE {
        Err(last_error())
    } else {
        Ok(OwnedHandle(handle))
    }
}

type InterfaceListSize = unsafe extern "system" fn(*mut u32, *const Guid, *const u16, u32) -> u32;
type InterfaceList = unsafe extern "system" fn(*const Guid, *const u16, *mut u16, u32, u32) -> u32;

pub fn interface_paths(class: &Guid, instance: Option<&str>) -> Vec<String> {
    let Some(cfg) = Library::system("cfgmgr32.dll") else {
        return Vec::new();
    };
    let (Some(size_of), Some(list)) = (unsafe {
        (
            cfg.get::<InterfaceListSize>("CM_Get_Device_Interface_List_SizeW"),
            cfg.get::<InterfaceList>("CM_Get_Device_Interface_ListW"),
        )
    }) else {
        return Vec::new();
    };
    let instance = instance.map(wide);
    let instance_ptr = instance.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());
    for _ in 0..3 {
        let mut len = 0u32;
        if unsafe { size_of(&mut len, class, instance_ptr, 0) } != 0 || len < 2 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        match unsafe { list(class, instance_ptr, buf.as_mut_ptr(), len, 0) } {
            0 => return split_multi(&buf),
            0x1a => continue,
            _ => return Vec::new(),
        }
    }
    Vec::new()
}
