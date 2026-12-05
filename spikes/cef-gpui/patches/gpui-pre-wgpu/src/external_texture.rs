//! Spike patch (not upstream): draw app-owned GPU textures through GPUI's
//! normal image path, without copying them through the CPU.
//!
//! The app registers a texture under the [`ImageId`] of a placeholder
//! `RenderImage` and paints that placeholder as usual (`window.paint_image`
//! or `img()`). For a registered id, the atlas skips uploading the
//! placeholder's pixels and hands out a tile that covers the registered
//! texture. Registering a new texture under the same id bumps a generation
//! counter, so the renderer rebuilds its bind group on the next frame.

use gpui::{
    AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, DevicePixels, ImageId, Point, Size,
    TileId,
};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

/// Atlas texture indices at or above this value refer to external textures.
/// Regular atlas textures are numbered from 0, so the ranges never meet.
pub(crate) const EXTERNAL_INDEX_BASE: u32 = 0x8000_0000;

struct Entry {
    index: u32,
    view: wgpu::TextureView,
    content_size: Size<DevicePixels>,
    generation: u64,
    // Keeps the texture alive while it is registered.
    _texture: wgpu::Texture,
}

#[derive(Default)]
struct Registry {
    gpu: Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)>,
    entries: HashMap<ImageId, Entry>,
    next_index: u32,
    next_generation: u64,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

/// The device and queue GPUI renders with. Textures passed to [`set`] must
/// be created on this device. `None` until the first window has a renderer.
pub fn device() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)> {
    REGISTRY.lock().gpu.clone()
}

/// Shows `texture` wherever the image `id` is painted, from the next frame
/// on. `content_size` is the part of the texture to show, measured from its
/// top-left corner (CEF pads some frames beyond their visible size).
pub fn set(id: ImageId, texture: wgpu::Texture, content_size: (u32, u32)) {
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let content_size = Size {
        width: DevicePixels(content_size.0.min(texture.width()) as i32),
        height: DevicePixels(content_size.1.min(texture.height()) as i32),
    };
    let mut registry = REGISTRY.lock();
    let generation = registry.next_generation;
    registry.next_generation += 1;
    let index = match registry.entries.get(&id) {
        Some(entry) => entry.index,
        None => {
            let index = EXTERNAL_INDEX_BASE + registry.next_index;
            registry.next_index += 1;
            index
        }
    };
    registry.entries.insert(
        id,
        Entry {
            index,
            view,
            content_size,
            generation,
            _texture: texture,
        },
    );
}

/// Stops showing a texture for `id`.
pub fn remove(id: ImageId) {
    REGISTRY.lock().entries.remove(&id);
}

pub(crate) fn set_device(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) {
    let mut registry = REGISTRY.lock();
    let same = registry
        .gpu
        .as_ref()
        .is_some_and(|(current, _)| Arc::ptr_eq(current, &device));
    if !same {
        // Textures from another (for example lost) device can't be drawn.
        registry.entries.clear();
        registry.gpu = Some((device, queue));
    }
}

pub(crate) fn tile(id: ImageId) -> Option<AtlasTile> {
    let registry = REGISTRY.lock();
    let entry = registry.entries.get(&id)?;
    Some(AtlasTile {
        texture_id: AtlasTextureId {
            index: entry.index,
            kind: AtlasTextureKind::Polychrome,
        },
        tile_id: TileId(0),
        padding: 0,
        bounds: Bounds {
            origin: Point::default(),
            size: entry.content_size,
        },
    })
}

pub(crate) fn view(id: AtlasTextureId) -> Option<(wgpu::TextureView, u64)> {
    let registry = REGISTRY.lock();
    registry
        .entries
        .values()
        .find(|entry| entry.index == id.index)
        .map(|entry| (entry.view.clone(), entry.generation))
}
