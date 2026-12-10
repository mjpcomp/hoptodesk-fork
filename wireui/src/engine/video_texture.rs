use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use vello::peniko;

#[derive(Clone)]
pub struct VideoFrameRef {
    pub sink: Weak<Mutex<crate::video::FrameData>>,
    pub image: peniko::Image,
    pub version: u64,
}

struct VideoTexture {
    sink: Weak<Mutex<crate::video::FrameData>>,
    texture: Arc<wgpu::Texture>,
    width: u32,
    height: u32,
    version: u64,
}

static UPLOADS: AtomicU64 = AtomicU64::new(0);

pub fn uploads() -> u64 {
    UPLOADS.load(Ordering::Relaxed)
}

pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WIREUI_VIDEO_TEXTURE").map_or(true, |v| v != "0"))
}

fn image_with_id(id: u64) -> peniko::Image {
    let empty: Arc<Vec<u8>> = Arc::new(Vec::new());
    peniko::Image::new(peniko::Blob::from_raw_parts(empty, id), peniko::Format::Rgba8, 0, 0)
}

#[derive(Default)]
pub struct VideoTextures {
    by_image: HashMap<u64, VideoTexture>,
}

impl VideoTextures {
    pub fn len(&self) -> usize {
        self.by_image.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_image.is_empty()
    }

    pub fn sync(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut vello::Renderer,
        frames: &[VideoFrameRef],
    ) -> u32 {
        self.by_image.retain(|id, t| {
            let alive = t.sink.strong_count() > 0;
            if !alive {
                renderer.override_image(&image_with_id(*id), None);
            }
            alive
        });
        let mut written = 0;
        if !enabled() {
            return written;
        }
        for frame in frames {
            let id = frame.image.data.id();
            let (w, h) = (frame.image.width, frame.image.height);
            let bytes = (w as usize) * (h as usize) * 4;
            if w == 0 || h == 0 || frame.image.data.len() < bytes {
                continue;
            }
            let stale = self
                .by_image
                .get(&id)
                .map_or(true, |t| t.width != w || t.height != h);
            if stale {
                let texture = Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("wireui-video"),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                }));
                renderer.override_image(
                    &frame.image,
                    Some(wgpu::ImageCopyTextureBase {
                        texture: texture.clone(),
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    }),
                );
                self.by_image.insert(
                    id,
                    VideoTexture {
                        sink: frame.sink.clone(),
                        texture,
                        width: w,
                        height: h,
                        version: 0,
                    },
                );
            }
            let Some(t) = self.by_image.get_mut(&id) else {
                continue;
            };
            if t.version == frame.version {
                continue;
            }
            queue.write_texture(
                wgpu::ImageCopyTexture {
                    texture: &t.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &frame.image.data.data()[..bytes],
                wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: None,
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            t.version = frame.version;
            UPLOADS.fetch_add(1, Ordering::Relaxed);
            written += 1;
        }
        written
    }
}
