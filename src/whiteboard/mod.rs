use serde_derive::{Deserialize, Serialize};

mod client;
mod server;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
mod win_linux;

#[cfg(target_os = "windows")]
use windows::create_event_loop;
#[cfg(target_os = "macos")]
use macos::create_event_loop;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub use linux::is_supported;

pub use client::*;
pub use server::*;

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t", content = "c")]
pub enum CustomEvent {
    Cursor(Cursor),
    Shape(Shape),
    Undo,
    Clear,
    Exit,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t")]
pub struct Shape {
    pub kind: i32,
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub argb: u32,
    #[serde(default)]
    pub width: f32,
    #[serde(default)]
    pub points: Vec<f32>,
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub ttl_ms: u32,
    #[serde(skip)]
    pub born: Option<std::time::Instant>,
}

pub(crate) const MAX_SHAPES_PER_PEER: usize = 500;
pub(crate) const MAX_SHAPE_POINT_VALUES: usize = 8192;
pub(crate) const MAX_TTL_MS: u32 = 10_000;
const FADE_MS: f32 = 400.0;

impl Shape {
    pub(crate) fn opacity(&self) -> Option<f32> {
        if self.ttl_ms == 0 {
            return Some(1.0);
        }
        let age = self.born.map_or(0.0, |b| b.elapsed().as_secs_f32() * 1000.0);
        let left = self.ttl_ms as f32 - age;
        (left > 0.0).then(|| (left / FADE_MS).min(1.0))
    }

    pub(crate) fn stroke_width(&self) -> f32 {
        if self.width > 0.0 {
            self.width
        } else {
            3.0
        }
    }

    pub(crate) fn arrow_head(&self) -> f32 {
        8.0 + 3.0 * self.stroke_width()
    }
}

pub fn shape_of(s: &hbb_common::message_proto::DrawShape) -> Shape {
    Shape {
        kind: s.kind,
        x1: s.x1 as f32,
        y1: s.y1 as f32,
        x2: s.x2 as f32,
        y2: s.y2 as f32,
        argb: if s.argb == 0 { DEFAULT_ARGB } else { s.argb },
        width: s.width as f32,
        points: s.points.iter().take(MAX_SHAPE_POINT_VALUES).map(|v| *v as f32).collect(),
        id: s.shape_id,
        ttl_ms: s.ttl_ms.min(MAX_TTL_MS),
        born: None,
    }
}

const DEFAULT_ARGB: u32 = 0xFFFF3B30;

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "t")]
pub struct Cursor {
    pub x: f32,
    pub y: f32,
    pub argb: u32,
    pub btns: i32,
    pub text: String,
}
