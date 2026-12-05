//! CEF's accelerated-paint frames (dmabufs) as textures on GPUI's device.
//!
//! Adapted from the `cef` crate's `osr_texture_import` (dmabuf.rs and
//! vulkan.rs, MIT OR Apache-2.0), with these changes:
//! - It resolves CEF's implicit buffer layout (`DRM_FORMAT_MOD_INVALID`,
//!   reported on X11) into an explicit AMD modifier; see `resolve_modifier`.
//!   Without this the right/bottom edge blocks show garbage.
//! - Chromium renders into a small pool of buffers (5 at 4K here) and reuses
//!   a buffer only several frames after handing it to us (3 at the soonest,
//!   measured with `BROWSER_PROFILE=1`). Each buffer is imported once
//!   (recognized by its dmabuf inode), and GPUI draws the newest one directly
//!   at the next vsync, without a copy. The buffers are implicitly
//!   synchronized (GBM allocations on amdgpu): the kernel makes our draw wait
//!   for Chromium's write to the buffer, and Chromium's next write wait for
//!   our draw. So a draw always sees a complete frame, at worst a newer one
//!   than announced.
//! - `BROWSER_COPY_FRAMES=1` instead copies each frame (the region CEF
//!   reports changed) into a texture of our own, so nothing depends on how
//!   soon Chromium reuses buffers. That costs a full-frame GPU pass and a
//!   frame-sized texture per browser.

use crate::profile::{self, Counter};
use ash::vk;
use cef::{AcceleratedPaintInfo, sys::cef_color_type_t};
use gpui_wgpu::wgpu::{self, hal::api::Vulkan};
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};

const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
const DRM_FORMAT_MOD_LINEAR: u64 = 0;

const EXTERNAL_TEXTURE_STATE: wgpu::TextureUses =
    wgpu::TextureUses::COPY_SRC.union(wgpu::TextureUses::RESOURCE);

/// Chromium's pool holds a handful of buffers per browser; beyond this many,
/// the least recently used import is dropped.
const MAX_IMPORTS: usize = 8;

/// Chromium reuses each pooled buffer every few frames, and now and then
/// replaces one. An import unused for this many frames is dropped, so we don't
/// keep a replaced buffer's memory alive.
const STALE_AFTER_FRAMES: u64 = 30;

/// Identifies one of Chromium's buffers, and how it's laid out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImportKey {
    /// The dmabuf's inode: unique per buffer while the buffer exists, which
    /// our import ensures.
    inode: (u64, u64),
    offset: u64,
    stride: u32,
    modifier: u64,
}

struct Import {
    key: ImportKey,
    texture: wgpu::Texture,
    /// The explicit modifier it was imported with.
    modifier: u64,
    last_used: u64,
}

/// Turns one browser's frames into textures GPUI can draw.
pub struct FrameTexture {
    device: std::sync::Arc<wgpu::Device>,
    queue: std::sync::Arc<wgpu::Queue>,
    /// Size and format of the current frames.
    current: Option<(wgpu::Extent3d, wgpu::TextureFormat)>,
    /// Chromium's buffers, imported. All have the current size and format.
    imports: Vec<Import>,
    frames: u64,
    /// With `BROWSER_COPY_FRAMES=1`: our own copy of the frame.
    copy_target: Option<wgpu::Texture>,
    copy_frames: bool,
    /// Explicit modifier resolved for implicit-layout buffers, by
    /// (width, height, format).
    implicit_modifier: Option<((u32, u32, vk::Format), u64)>,
}

pub struct Frame {
    pub texture: wgpu::Texture,
    /// Visible part of the texture (width, height) from its top-left corner.
    pub content_size: (u32, u32),
    /// Chromium's buffer the frame is in, its size, its explicit modifier
    /// and its DRM format (opaque variant), for showing it elsewhere.
    pub key: ImportKey,
    pub size: (u32, u32),
    pub modifier: u64,
    pub drm_format: u32,
}

impl FrameTexture {
    pub fn new(device: std::sync::Arc<wgpu::Device>, queue: std::sync::Arc<wgpu::Queue>) -> Self {
        Self {
            device,
            queue,
            current: None,
            imports: Vec::new(),
            frames: 0,
            copy_target: None,
            copy_frames: std::env::var_os("BROWSER_COPY_FRAMES").is_some(),
            implicit_modifier: None,
        }
    }

    /// Lets go of Chromium's buffers, so a hidden browser doesn't keep them
    /// alive. They're imported again when frames resume.
    pub fn release_imports(&mut self) {
        self.imports.clear();
    }

    /// Makes CEF's new frame drawable.
    ///
    /// # Safety
    /// Call inside `on_accelerated_paint`, while CEF keeps `info` valid. CEF
    /// and GPUI must use the same GPU and Vulkan driver.
    pub unsafe fn update(&mut self, info: &AcceleratedPaintInfo) -> Result<Frame, String> {
        let width = info.extra.coded_size.width.max(0) as u32;
        let height = info.extra.coded_size.height.max(0) as u32;
        if width == 0 || height == 0 || info.plane_count != 1 {
            return Err(format!(
                "unsupported frame: {width}x{height}, {} planes",
                info.plane_count
            ));
        }
        let format = match *info.format.as_ref() {
            cef_color_type_t::CEF_COLOR_TYPE_BGRA_8888 => {
                (wgpu::TextureFormat::Bgra8Unorm, vk::Format::B8G8R8A8_UNORM)
            }
            cef_color_type_t::CEF_COLOR_TYPE_RGBA_8888 => {
                (wgpu::TextureFormat::Rgba8Unorm, vk::Format::R8G8B8A8_UNORM)
            }
            other => return Err(format!("unsupported format {other:?}")),
        };
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        // A new size or format means a new pool of buffers.
        if self.current != Some((size, format.0)) {
            self.current = Some((size, format.0));
            self.imports.clear();
            self.copy_target = None;
        }

        let visible = &info.extra.visible_rect;
        let content_size = (
            ((visible.x + visible.width).max(1) as u32).min(width),
            ((visible.y + visible.height).max(1) as u32).min(height),
        );
        let (source, key, modifier) = profile::measure(Counter::Import, || unsafe {
            self.imported(info, size, format)
        })?;
        let drm_format = match format.0 {
            wgpu::TextureFormat::Rgba8Unorm => crate::subsurface::DRM_FORMAT_XBGR8888,
            _ => crate::subsurface::DRM_FORMAT_XRGB8888,
        };
        let frame = |texture| Frame {
            texture,
            content_size,
            key,
            size: (width, height),
            modifier,
            drm_format,
        };
        if !self.copy_frames {
            return Ok(frame(source));
        }

        // Copy mode. A new texture needs a full copy; after that, only the
        // region that changed since the previous frame (all of which we
        // received).
        let fresh = self.copy_target.is_none();
        let target = self
            .copy_target
            .get_or_insert_with(|| {
                self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("CEF frame copy"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: format.0,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            })
            .clone();
        let region = if fresh || info.extra.has_capture_update_rect == 0 {
            (0, 0, width, height)
        } else {
            let r = &info.extra.capture_update_rect;
            let x = (r.x.max(0) as u32).min(width);
            let y = (r.y.max(0) as u32).min(height);
            (
                x,
                y,
                (r.width.max(0) as u32).min(width - x),
                (r.height.max(0) as u32).min(height - y),
            )
        };
        if region.2 > 0
            && region.3 > 0
            && let Err(error) = unsafe { self.copy(&source, &target, region) }
        {
            // Our texture missed this update; start over with a full copy.
            self.copy_target = None;
            return Err(error);
        }
        Ok(frame(target))
    }

    /// CEF's dmabuf as a wgpu texture, imported now or on an earlier frame,
    /// with its key and explicit modifier.
    unsafe fn imported(
        &mut self,
        info: &AcceleratedPaintInfo,
        size: wgpu::Extent3d,
        format: (wgpu::TextureFormat, vk::Format),
    ) -> Result<(wgpu::Texture, ImportKey, u64), String> {
        let plane = &info.planes[0];
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(plane.fd, &mut stat) } != 0 {
            return Err(format!("fstat dmabuf: {}", std::io::Error::last_os_error()));
        }
        let key = ImportKey {
            inode: (stat.st_dev, stat.st_ino),
            offset: plane.offset,
            stride: plane.stride,
            modifier: info.modifier,
        };
        self.frames += 1;
        let frames = self.frames;
        self.imports
            .retain(|import| frames - import.last_used <= STALE_AFTER_FRAMES);
        let pool = self.imports.len();
        if let Some(import) = self.imports.iter_mut().find(|import| import.key == key) {
            profile::buffer_reuse(self.frames - import.last_used, pool);
            import.last_used = self.frames;
            return Ok((import.texture.clone(), key, import.modifier));
        }
        let modifier = self.resolve_modifier(info, (size.width, size.height, format.1))?;
        let texture = unsafe { self.import(info, size, format, modifier) }?;
        if self.imports.len() >= MAX_IMPORTS
            && let Some(oldest) = (0..self.imports.len()).min_by_key(|&i| self.imports[i].last_used)
        {
            self.imports.swap_remove(oldest);
        }
        self.imports.push(Import {
            key,
            texture: texture.clone(),
            modifier,
            last_used: self.frames,
        });
        Ok((texture, key, modifier))
    }

    /// Wraps CEF's dmabuf in a wgpu texture (no copy).
    unsafe fn import(
        &mut self,
        info: &AcceleratedPaintInfo,
        size: wgpu::Extent3d,
        format: (wgpu::TextureFormat, vk::Format),
        modifier: u64,
    ) -> Result<wgpu::Texture, String> {
        let plane = &info.planes[0];
        let hal_texture = {
            let hal_device = unsafe { self.device.as_hal::<Vulkan>() }
                .ok_or("GPUI's device is not using Vulkan")?;
            let device = hal_device.raw_device();
            let layouts = [vk::SubresourceLayout {
                offset: plane.offset,
                row_pitch: u64::from(plane.stride),
                ..Default::default()
            }];
            let mut modifier_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(modifier)
                .plane_layouts(&layouts);
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let image_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format.1)
                .extent(vk::Extent3D {
                    width: size.width,
                    height: size.height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .push_next(&mut modifier_info)
                .push_next(&mut external);
            let image = unsafe { device.create_image(&image_info, None) }
                .map_err(|e| format!("create dmabuf image: {e:?}"))?;
            let requirements = unsafe { device.get_image_memory_requirements(image) };

            let fd = unsafe { BorrowedFd::borrow_raw(plane.fd) }
                .try_clone_to_owned()
                .map_err(|e| format!("dup dmabuf fd: {e}"))?;
            let external_fd = ash::khr::external_memory_fd::Device::new(
                hal_device.shared_instance().raw_instance(),
                device,
            );
            let mut fd_properties = vk::MemoryFdPropertiesKHR::default();
            let memory_type = unsafe {
                external_fd.get_memory_fd_properties(
                    vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                    fd.as_raw_fd(),
                    &mut fd_properties,
                )
            }
            .ok()
            .and_then(|()| {
                let bits = requirements.memory_type_bits & fd_properties.memory_type_bits;
                (0..32).find(|i| bits & (1 << i) != 0)
            });
            let Some(memory_type) = memory_type else {
                unsafe { device.destroy_image(image, None) };
                return Err("no memory type for dmabuf".into());
            };
            let mut import_fd = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
                .fd(fd.as_raw_fd());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type)
                .push_next(&mut import_fd)
                .push_next(&mut dedicated);
            let memory = match unsafe { device.allocate_memory(&allocate, None) } {
                Ok(memory) => memory,
                Err(e) => {
                    unsafe { device.destroy_image(image, None) };
                    return Err(format!("import dmabuf memory: {e:?}"));
                }
            };
            // Vulkan owns the fd once the import succeeded.
            let _ = fd.into_raw_fd();
            if let Err(e) = unsafe { device.bind_image_memory(image, memory, 0) } {
                unsafe {
                    device.destroy_image(image, None);
                    device.free_memory(memory, None);
                }
                return Err(format!("bind dmabuf memory: {e:?}"));
            }
            // wgpu destroys the image and frees the memory when dropped.
            unsafe {
                hal_device.texture_from_raw(
                    image,
                    &wgpu::hal::TextureDescriptor {
                        label: Some("CEF dmabuf"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: format.0,
                        usage: wgpu::TextureUses::COPY_SRC | wgpu::TextureUses::RESOURCE,
                        memory_flags: wgpu::hal::MemoryFlags::empty(),
                        view_formats: vec![],
                    },
                    None,
                    wgpu::hal::vulkan::TextureMemory::Dedicated(memory),
                )
            }
        };
        Ok(unsafe {
            self.device.create_texture_from_hal::<Vulkan>(
                hal_texture,
                &wgpu::TextureDescriptor {
                    label: Some("CEF dmabuf"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: format.0,
                    usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                EXTERNAL_TEXTURE_STATE,
            )
        })
    }

    /// The modifier to import CEF's buffer with.
    ///
    /// On X11, CEF reports `DRM_FORMAT_MOD_INVALID`: Chromium's GL driver
    /// (radeonsi) chose the layout itself and recorded it only in the
    /// buffer's amdgpu kernel metadata. Passing INVALID to Vulkan is invalid
    /// usage; RADV then guesses a layout of its own (with DCC), which
    /// differs in the right/bottom edge blocks and shows stale garbage
    /// there. So translate the metadata into the matching explicit AMD
    /// modifier, as Mesa does for its own implicit-layout imports.
    fn resolve_modifier(
        &mut self,
        info: &AcceleratedPaintInfo,
        key: (u32, u32, vk::Format),
    ) -> Result<u64, String> {
        if info.modifier != DRM_FORMAT_MOD_INVALID {
            return Ok(info.modifier);
        }
        if let Some((cached, modifier)) = self.implicit_modifier
            && cached == key
        {
            return Ok(modifier);
        }
        let tiling = amdgpu_tiling_info(info.planes[0].fd)?;
        let swizzle_mode = tiling & 0x1f;
        let dcc_offset_256b = (tiling >> 5) & 0xff_ffff;
        if dcc_offset_256b != 0 {
            return Err(format!("implicit-layout buffer with DCC (tiling_info {tiling:#x})"));
        }
        let modifier = if swizzle_mode == 0 {
            DRM_FORMAT_MOD_LINEAR
        } else {
            // AMD modifiers: vendor 0x02 in bits 56..63, TILE (the GFX9+
            // swizzle mode) in bits 8..12, DCC flag in bit 13.
            supported_modifiers(&self.device, key.2)
                .into_iter()
                .find(|&(m, planes)| {
                    planes == 1 && m >> 56 == 0x02 && (m >> 8) & 0x1f == swizzle_mode && (m >> 13) & 1 == 0
                })
                .map(|(m, _)| m)
                .ok_or_else(|| format!("no RADV modifier for swizzle mode {swizzle_mode}"))?
        };
        if std::env::var_os("BROWSER_DEBUG").is_some() {
            eprintln!(
                "implicit layout {}x{}: amdgpu tiling_info={tiling:#x} (swizzle mode {swizzle_mode}) -> modifier {modifier:#018x}",
                key.0, key.1
            );
        }
        self.implicit_modifier = Some((key, modifier));
        Ok(modifier)
    }

    /// Copies `region` (x, y, width, height) from the dmabuf to our texture.
    /// Doesn't wait for the GPU; see the module docs.
    unsafe fn copy(
        &self,
        source: &wgpu::Texture,
        target: &wgpu::Texture,
        region: (u32, u32, u32, u32),
    ) -> Result<(), String> {
        let submit_cpu = profile::thread_cpu();
        let (raw_device, local_family, foreign_family, image) = unsafe {
            let hal_device = self.device.as_hal::<Vulkan>().ok_or("not Vulkan")?;
            let hal_texture = source.as_hal::<Vulkan>().ok_or("not Vulkan")?;
            let foreign = if hal_device
                .enabled_device_extensions()
                .contains(&ash::ext::queue_family_foreign::NAME)
            {
                vk::QUEUE_FAMILY_FOREIGN_EXT
            } else {
                vk::QUEUE_FAMILY_EXTERNAL
            };
            (
                hal_device.raw_device().clone(),
                hal_device.queue_family_index(),
                foreign,
                hal_texture.raw_handle(),
            )
        };
        let acquire = self.ownership_transfer(&raw_device, image, foreign_family, local_family, true)?;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("CEF frame copy"),
            });
        let origin = wgpu::Origin3d {
            x: region.0,
            y: region.1,
            z: 0,
        };
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: source,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: region.2,
                height: region.3,
                depth_or_array_layers: 1,
            },
        );
        encoder.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::TextureTransition {
                texture: source,
                selector: None,
                state: EXTERNAL_TEXTURE_STATE,
            }),
        );
        let release = self.ownership_transfer(&raw_device, image, local_family, foreign_family, false)?;
        self.queue.submit([acquire, encoder.finish(), release]);
        profile::add(Counter::Submit, profile::thread_cpu().saturating_sub(submit_cpu));
        Ok(())
    }

    fn ownership_transfer(
        &self,
        raw_device: &ash::Device,
        image: vk::Image,
        from_family: u32,
        to_family: u32,
        acquire: bool,
    ) -> Result<wgpu::CommandBuffer, String> {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("CEF dmabuf ownership"),
            });
        let barrier = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })
            .src_queue_family_index(from_family)
            .dst_queue_family_index(to_family)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_access_mask(if acquire {
                vk::AccessFlags::empty()
            } else {
                vk::AccessFlags::MEMORY_READ
            })
            .dst_access_mask(if acquire {
                vk::AccessFlags::MEMORY_READ
            } else {
                vk::AccessFlags::empty()
            });
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|hal_encoder| {
                let hal_encoder = hal_encoder.ok_or("record ownership transfer")?;
                raw_device.cmd_pipeline_barrier(
                    hal_encoder.raw_handle(),
                    if acquire {
                        vk::PipelineStageFlags::TOP_OF_PIPE
                    } else {
                        vk::PipelineStageFlags::ALL_COMMANDS
                    },
                    if acquire {
                        vk::PipelineStageFlags::ALL_COMMANDS
                    } else {
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE
                    },
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                Ok::<_, &str>(())
            })?;
        }
        Ok(encoder.finish())
    }
}

/// Reads a dmabuf's amdgpu kernel tiling metadata: the layout the producer
/// chose. Returns `tiling_info` (see `AMDGPU_TILING_*` in amdgpu_drm.h).
/// Spike shortcut: assumes the GPU is /dev/dri/renderD128.
fn amdgpu_tiling_info(dmabuf_fd: i32) -> Result<u64, String> {
    use std::{fs::OpenOptions, os::fd::AsRawFd};

    #[repr(C)]
    struct PrimeHandle {
        handle: u32,
        flags: u32,
        fd: i32,
    }
    #[repr(C)]
    struct GemMetadata {
        handle: u32,
        op: u32,
        flags: u64,
        tiling_info: u64,
        data_size_bytes: u32,
        data: [u32; 64],
    }
    #[repr(C)]
    struct GemClose {
        handle: u32,
        pad: u32,
    }
    const fn iowr(nr: u64, size: usize) -> u64 {
        (3 << 30) | ((size as u64) << 16) | ((b'd' as u64) << 8) | nr
    }
    const fn iow(nr: u64, size: usize) -> u64 {
        (1 << 30) | ((size as u64) << 16) | ((b'd' as u64) << 8) | nr
    }
    const PRIME_FD_TO_HANDLE: u64 = iowr(0x2e, std::mem::size_of::<PrimeHandle>());
    const AMDGPU_GEM_METADATA: u64 = iowr(0x40 + 0x06, std::mem::size_of::<GemMetadata>());
    const GEM_CLOSE: u64 = iow(0x09, std::mem::size_of::<GemClose>());
    const GET_METADATA: u32 = 2;

    let node = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
        .map_err(|e| format!("open render node: {e}"))?;
    let mut prime = PrimeHandle {
        handle: 0,
        flags: 0,
        fd: dmabuf_fd,
    };
    if unsafe { libc::ioctl(node.as_raw_fd(), PRIME_FD_TO_HANDLE as _, &mut prime) } != 0 {
        return Err(format!("PRIME_FD_TO_HANDLE: {}", std::io::Error::last_os_error()));
    }
    let mut meta = GemMetadata {
        handle: prime.handle,
        op: GET_METADATA,
        flags: 0,
        tiling_info: 0,
        data_size_bytes: 0,
        data: [0; 64],
    };
    let result = unsafe { libc::ioctl(node.as_raw_fd(), AMDGPU_GEM_METADATA as _, &mut meta) };
    let error = std::io::Error::last_os_error();
    let mut close = GemClose {
        handle: prime.handle,
        pad: 0,
    };
    unsafe { libc::ioctl(node.as_raw_fd(), GEM_CLOSE as _, &mut close) };
    if result != 0 {
        return Err(format!("AMDGPU_GEM_METADATA: {error}"));
    }
    Ok(meta.tiling_info)
}

/// The DRM format modifiers the Vulkan driver supports for `format`, with
/// their memory plane counts.
fn supported_modifiers(device: &wgpu::Device, format: vk::Format) -> Vec<(u64, u32)> {
    unsafe {
        let Some(hal) = device.as_hal::<Vulkan>() else {
            return Vec::new();
        };
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        instance.get_physical_device_format_properties2(physical, format, &mut props);
        let count = list.drm_format_modifier_count as usize;
        let mut entries = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut entries);
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        instance.get_physical_device_format_properties2(physical, format, &mut props);
        entries
            .iter()
            .map(|e| (e.drm_format_modifier, e.drm_format_modifier_plane_count))
            .collect()
    }
}
