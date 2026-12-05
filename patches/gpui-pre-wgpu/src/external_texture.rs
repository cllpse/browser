//! Spike patch (not upstream): draw app-owned GPU textures through GPUI's
//! normal image path, without copying them through the CPU.
//!
//! The app registers a texture under the [`ImageId`] of a placeholder
//! `RenderImage` and paints that placeholder as usual (`window.paint_image`
//! or `img()`). For a registered id, the atlas skips uploading the
//! placeholder's pixels and hands out a tile that covers the registered
//! texture. Registering a new texture under the same id bumps a generation
//! counter, so the renderer rebuilds its bind group on the next frame.
//!
//! An app that also shows a texture's content another way, above the window
//! (a Wayland subsurface, say), can learn from [`on_occlusion_change`] when
//! GPUI draws something over the texture (a tooltip), and let GPUI draw the
//! texture meanwhile.

use gpui::{
    AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, ContentMask, DevicePixels, DrawOrder,
    ImageId, Point, PrimitiveBatch, ScaledPixels, Scene, Size, TileId,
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
    /// Whether the last drawn frame drew something over the texture.
    covered: bool,
    // Keeps the texture alive while it is registered.
    _texture: wgpu::Texture,
}

#[derive(Default)]
struct Registry {
    gpu: Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)>,
    entries: HashMap<ImageId, Entry>,
    next_index: u32,
    next_generation: u64,
    occlusion_hook: Option<fn(ImageId, bool)>,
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
    let (index, covered) = match registry.entries.get(&id) {
        Some(entry) => (entry.index, entry.covered),
        None => {
            let index = EXTERNAL_INDEX_BASE + registry.next_index;
            registry.next_index += 1;
            (index, false)
        }
    };
    registry.entries.insert(
        id,
        Entry {
            index,
            view,
            content_size,
            generation,
            covered,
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

/// Calls `hook(id, covered)` when a frame that draws the texture for `id`
/// starts or stops drawing something over it, such as a tooltip. Called
/// while rendering, just before that frame is presented, on the thread that
/// renders the window.
pub fn on_occlusion_change(hook: fn(ImageId, bool)) {
    REGISTRY.lock().occlusion_hook = Some(hook);
}

/// Checks, for each external texture `scene` draws, whether anything is
/// drawn over it, and reports changes to the occlusion hook.
pub(crate) fn update_occlusion(scene: &Scene) {
    let mut changes = Vec::new();
    let hook = {
        let mut registry = REGISTRY.lock();
        let Some(hook) = registry.occlusion_hook else {
            return;
        };
        for (ix, sprite) in scene.polychrome_sprites.iter().enumerate() {
            let index = sprite.tile.texture_id.index;
            if index < EXTERNAL_INDEX_BASE {
                continue;
            }
            let Some(shown) = visible(sprite.bounds, &sprite.content_mask) else {
                continue;
            };
            let covered = covered_after(scene, ix, sprite.order, shown);
            if let Some((id, entry)) = registry
                .entries
                .iter_mut()
                .find(|(_, entry)| entry.index == index)
                && entry.covered != covered
            {
                entry.covered = covered;
                changes.push((*id, covered));
            }
        }
        hook
    };
    for (id, covered) in changes {
        hook(id, covered);
    }
}

fn visible(
    bounds: Bounds<ScaledPixels>,
    mask: &ContentMask<ScaledPixels>,
) -> Option<Bounds<ScaledPixels>> {
    let bounds = bounds.intersect(&mask.bounds);
    (!bounds.is_empty()).then_some(bounds)
}

/// Whether anything drawn after polychrome sprite `sprite_ix` (of draw
/// order `order`) overlaps `target`.
fn covered_after(
    scene: &Scene,
    sprite_ix: usize,
    order: DrawOrder,
    target: Bounds<ScaledPixels>,
) -> bool {
    let over =
        |other: DrawOrder, bounds: Bounds<ScaledPixels>, mask: &ContentMask<ScaledPixels>| {
            other > order && visible(bounds, mask).is_some_and(|b| b.intersects(&target))
        };
    scene
        .shadows
        .iter()
        .any(|p| over(p.order, p.bounds, &p.content_mask))
        || scene
            .quads
            .iter()
            .any(|p| over(p.order, p.bounds, &p.content_mask))
        || scene
            .underlines
            .iter()
            .any(|p| over(p.order, p.bounds, &p.content_mask))
        || scene
            .monochrome_sprites
            .iter()
            .any(|p| over(p.order, p.bounds, &p.content_mask))
        || scene
            .subpixel_sprites
            .iter()
            .any(|p| over(p.order, p.bounds, &p.content_mask))
        || scene
            .polychrome_sprites
            .iter()
            .any(|p| over(p.order, p.bounds, &p.content_mask))
        || scene
            .surfaces
            .iter()
            .any(|p| over(p.order, p.bounds, &p.content_mask))
        || (!scene.paths.is_empty() && paths_after(scene, sprite_ix))
}

/// Paths don't expose their bounds, so any path batch drawn after the
/// sprite counts as covering it.
fn paths_after(scene: &Scene, sprite_ix: usize) -> bool {
    let mut seen = false;
    for batch in scene.batches() {
        match batch {
            PrimitiveBatch::PolychromeSprites { range, .. } if range.contains(&sprite_ix) => {
                seen = true
            }
            PrimitiveBatch::Paths(_) if seen => return true,
            _ => {}
        }
    }
    false
}
