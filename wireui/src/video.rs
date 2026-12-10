#![allow(non_camel_case_types)]

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialOrd, PartialEq)]
pub enum COLOR_SPACE {
    Unknown = 0,
    Yv12,
    Iyuv,
    Nv12,
    Yuy2,
    Rgb24,
    Rgb555,
    Rgb565,
    Rgb32,
}

pub type FrameWaker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub struct FrameData {
    pub width: i32,
    pub height: i32,
    pub rgba: Arc<Vec<u8>>,
    pub version: u64,
    pub streaming: bool,
    pub wake: Option<FrameWaker>,
    pub cached_image: Option<(u64, vello::peniko::Image)>,
    pub image_id: Option<u64>,
    pub announced: (i32, i32),
    pub unannounced: (i32, i32),
    pub unannounced_frames: u32,
}

pub const FRAMES_BEFORE_FOLLOWING_SIZE: u32 = 3;
pub const DECODER_PADDING_LIMIT: i32 = 64;

pub fn is_decoder_padding(announced: (i32, i32), frame: (i32, i32)) -> bool {
    announced.0 > 0
        && announced.1 > 0
        && frame != announced
        && frame.0 >= announced.0
        && frame.1 >= announced.1
        && frame.0 - announced.0 < DECODER_PADDING_LIMIT
        && frame.1 - announced.1 < DECODER_PADDING_LIMIT
}

fn writable(rgba: &mut Arc<Vec<u8>>) -> &mut Vec<u8> {
    if Arc::get_mut(rgba).is_none() {
        *rgba = Arc::new(Vec::new());
    }
    Arc::make_mut(rgba)
}

fn copy_top_left(dst: &mut Vec<u8>, src: &[u8], src_width: i32, size: (i32, i32)) {
    let src_row = src_width as usize * 4;
    let row = size.0 as usize * 4;
    dst.clear();
    dst.reserve_exact(row * size.1 as usize);
    if row == src_row {
        dst.extend_from_slice(&src[..row * size.1 as usize]);
    } else {
        for r in 0..size.1 as usize {
            dst.extend_from_slice(&src[r * src_row..r * src_row + row]);
        }
    }
}

impl FrameData {
    fn follow_size(&mut self, shown: (i32, i32)) -> Option<(i32, i32)> {
        if self.announced == shown || self.announced.0 <= 0 || self.announced.1 <= 0 {
            self.unannounced_frames = 0;
            return None;
        }
        if self.unannounced == shown {
            self.unannounced_frames += 1;
        } else {
            self.unannounced = shown;
            self.unannounced_frames = 1;
        }
        if self.unannounced_frames < FRAMES_BEFORE_FOLLOWING_SIZE {
            return None;
        }
        self.announced = shown;
        self.unannounced_frames = 0;
        Some(shown)
    }
}

pub type FrameSink = Arc<Mutex<FrameData>>;

pub fn new_frame_sink() -> FrameSink {
    Arc::new(Mutex::new(FrameData::default()))
}

pub struct video_source {
    _priv: (),
}

pub struct video_destination {
    refcount: AtomicUsize,
    sink: FrameSink,
}

impl video_destination {
    pub fn boxed(sink: FrameSink) -> *mut video_destination {
        Box::into_raw(Box::new(video_destination {
            refcount: AtomicUsize::new(0),
            sink,
        }))
    }

    pub fn is_alive(&self) -> bool {
        true
    }

    pub fn start_streaming(
        &mut self,
        frame_size: (i32, i32),
        _color_space: COLOR_SPACE,
        src: Option<&video_source>,
    ) -> Result<(), ()> {
        let _ = src;
        let wake = {
            let mut f = self.sink.lock().unwrap();
            f.width = frame_size.0;
            f.height = frame_size.1;
            f.announced = frame_size;
            f.unannounced_frames = 0;
            f.streaming = true;
            f.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
        Ok(())
    }

    pub fn stop_streaming(&mut self) -> Result<(), ()> {
        let wake = {
            let mut f = self.sink.lock().unwrap();
            f.streaming = false;
            f.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
        Ok(())
    }

    pub fn render_frame(&mut self, data: &[u8]) -> Result<(), ()> {
        let wake = {
            let mut f = self.sink.lock().unwrap();
            let rgba = writable(&mut f.rgba);
            rgba.clear();
            rgba.extend_from_slice(data);
            f.version = f.version.wrapping_add(1);
            f.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
        Ok(())
    }

    pub fn render_sized_frame(
        &mut self,
        data: &[u8],
        width: i32,
        height: i32,
    ) -> Option<(i32, i32)> {
        if width <= 0 || height <= 0 || data.len() < width as usize * height as usize * 4 {
            self.render_frame(data).ok();
            return None;
        }
        let size = (width, height);
        let (wake, follow) = {
            let mut f = self.sink.lock().unwrap();
            let shown = if is_decoder_padding(f.announced, size) {
                f.announced
            } else {
                size
            };
            copy_top_left(writable(&mut f.rgba), data, width, shown);
            f.width = shown.0;
            f.height = shown.1;
            f.version = f.version.wrapping_add(1);
            let follow = f.follow_size(shown);
            (f.wake.clone(), follow)
        };
        if let Some(w) = wake {
            w();
        }
        follow
    }

    pub fn render_frame_with_stride(&mut self, data: &[u8], stride: u32) -> Result<(), ()> {
        let _ = stride;
        self.render_frame(data)
    }
}

pub struct fragmented_video_destination {
    _priv: (),
}

pub trait Asset {
    /// # Safety
    /// `ptr` must be a valid pointer to this asset type or null.
    unsafe fn add_ref_ptr(ptr: *mut Self);
    /// # Safety
    /// `ptr` must be a valid pointer to this asset type or null.
    unsafe fn release_ptr(ptr: *mut Self);
}

impl Asset for video_destination {
    unsafe fn add_ref_ptr(ptr: *mut Self) {
        if !ptr.is_null() {
            (*ptr).refcount.fetch_add(1, Ordering::SeqCst);
        }
    }
    unsafe fn release_ptr(ptr: *mut Self) {
        if ptr.is_null() {
            return;
        }
        if (*ptr).refcount.fetch_sub(1, Ordering::SeqCst) == 1 {
            drop(Box::from_raw(ptr));
        }
    }
}

impl Asset for fragmented_video_destination {
    unsafe fn add_ref_ptr(_ptr: *mut Self) {}
    unsafe fn release_ptr(_ptr: *mut Self) {}
}

pub struct AssetPtr<T: Asset> {
    ptr: *mut T,
}

unsafe impl<T: Asset> Send for AssetPtr<T> {}

impl<T: Asset> AssetPtr<T> {
    pub fn adopt(lp: *mut T) -> Self {
        unsafe { T::add_ref_ptr(lp) };
        AssetPtr { ptr: lp }
    }
}

impl<T: Asset> From<*mut T> for AssetPtr<T> {
    fn from(lp: *mut T) -> Self {
        AssetPtr::adopt(lp)
    }
}

impl Deref for AssetPtr<video_destination> {
    type Target = video_destination;
    fn deref(&self) -> &video_destination {
        unsafe { &*self.ptr }
    }
}

impl DerefMut for AssetPtr<video_destination> {
    fn deref_mut(&mut self) -> &mut video_destination {
        unsafe { &mut *self.ptr }
    }
}

impl<T: Asset> Drop for AssetPtr<T> {
    fn drop(&mut self) {
        unsafe { T::release_ptr(self.ptr) };
    }
}
