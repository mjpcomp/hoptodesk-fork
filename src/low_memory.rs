use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

const RETRIES: u32 = 10;
const RETRY_WAIT_MS: u32 = 50;
const NOTE_FILE: &str = "out-of-memory.txt";

const FILE_APPEND_DATA: u32 = 0x0004;
const FILE_SHARE_READ: u32 = 0x0001;
const OPEN_ALWAYS: u32 = 4;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

#[repr(C)]
#[derive(Default)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn Sleep(ms: u32);
    fn GetLocalTime(time: *mut SystemTime);
    fn GetCurrentProcessId() -> u32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    fn WriteFile(
        file: *mut c_void,
        buffer: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

static NOTE_PATH: OnceLock<Vec<u16>> = OnceLock::new();
static NOTE_WRITTEN: AtomicBool = AtomicBool::new(false);

pub struct PatientAllocator;

unsafe impl GlobalAlloc for PatientAllocator {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if p.is_null() {
            return wait_and_retry(layout.size(), || System.alloc(layout));
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if p.is_null() {
            return wait_and_retry(layout.size(), || System.alloc_zeroed(layout));
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new_size);
        if p.is_null() {
            return wait_and_retry(new_size, || System.realloc(ptr, layout, new_size));
        }
        p
    }
}

#[cold]
#[inline(never)]
unsafe fn wait_and_retry(size: usize, attempt: impl Fn() -> *mut u8) -> *mut u8 {
    for _ in 0..RETRIES {
        Sleep(RETRY_WAIT_MS);
        let p = attempt();
        if !p.is_null() {
            return p;
        }
    }
    leave_note(size);
    std::ptr::null_mut()
}

struct StackText {
    bytes: [u8; 128],
    len: usize,
}

impl std::fmt::Write for StackText {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = self.bytes.len() - self.len;
        let take = s.len().min(room);
        self.bytes[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

unsafe fn leave_note(size: usize) {
    let Some(path) = NOTE_PATH.get() else {
        return;
    };
    if NOTE_WRITTEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut now = SystemTime::default();
    GetLocalTime(&mut now);
    let mut text = StackText {
        bytes: [0; 128],
        len: 0,
    };
    let _ = write!(
        text,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} process {} could not get {} bytes of memory\r\n",
        now.year,
        now.month,
        now.day,
        now.hour,
        now.minute,
        now.second,
        GetCurrentProcessId(),
        size
    );
    let file = CreateFileW(
        path.as_ptr(),
        FILE_APPEND_DATA,
        FILE_SHARE_READ,
        std::ptr::null_mut(),
        OPEN_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        std::ptr::null_mut(),
    );
    if file == INVALID_HANDLE_VALUE {
        return;
    }
    let mut written = 0u32;
    WriteFile(
        file,
        text.bytes.as_ptr(),
        text.len as u32,
        &mut written,
        std::ptr::null_mut(),
    );
    CloseHandle(file);
}

fn note_path(log_dir: &Path) -> PathBuf {
    log_dir.join(NOTE_FILE)
}

pub fn watch(log_dir: &Path) {
    let path = note_path(log_dir);
    if let Ok(text) = std::fs::read_to_string(&path) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            hbb_common::log::error!("An earlier run ended because Windows had no memory left: {}", line);
        }
        let _ = std::fs::remove_file(&path);
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let _ = NOTE_PATH.set(wide);
}
