//! Shows a web view's frames in a Wayland subsurface of GPUI's window.
//!
//! Drawing each page frame through GPUI means a full redraw of the window
//! for every frame: CPU time in GPUI and a full-window GPU pass, before the
//! compositor composites the window again. Instead, each of Chromium's
//! pooled frame buffers becomes a `wl_buffer` (once), and a new frame is just
//! an attach and commit on a subsurface placed over the page area. The
//! compositor reads the buffer directly, and GPUI redraws only when its own
//! content changes.
//!
//! - The subsurface sits above GPUI's surface, so whatever GPUI draws over
//!   the page (the context menu) would be hidden. GPUI's renderer reports
//!   when that happens (`external_texture::on_occlusion_change`); GPUI then
//!   draws the page in its next frame, and the subsurface goes away along
//!   with that frame (in synchronized mode, so the page doesn't blink). It
//!   comes back once the page is uncovered.
//! - While the subsurface shows the page, GPUI draws nothing under it (see
//!   `WebView::render`). A translucent window, such as an unfocused one with
//!   Hyprland's `inactive_opacity`, shows the desktop through the page as
//!   through other windows, not GPUI's copy of an older frame. The exception
//!   is the slivers Hyprland's rounding cuts from the subsurface's corners,
//!   where they aren't the window's: GPUI draws the page there (see
//!   `corners.rs`).
//! - It takes no input: its input region is empty, so the pointer goes to
//!   GPUI's surface underneath, as before.
//! - It's desynchronized, so frames show without a commit of GPUI's surface.
//!   Its position is applied with GPUI's next commit, which follows the
//!   prepaint that sets it.
//! - It shares GPUI's Wayland connection (libwayland), on an event queue of
//!   its own, dispatched here. Nothing here blocks on the compositor:
//!   setup waits for replies across frames instead of round trips.
//! - Buffer reuse and synchronization are as in `dmabuf.rs`: Chromium
//!   reuses a buffer only frames after handing it over, and the kernel
//!   orders the compositor's reads against Chromium's writes.

use std::{cell::RefCell, os::fd::BorrowedFd};

use crate::dmabuf::ImportKey;
use gpui_kit::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    delegate_noop,
    protocol::{
        wl_buffer::WlBuffer, wl_callback::WlCallback, wl_compositor::WlCompositor,
        wl_region::WlRegion, wl_registry::WlRegistry, wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface, wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

/// `DRM_FORMAT_XRGB8888` and `DRM_FORMAT_XBGR8888`: Chromium's BGRA and RGBA
/// frames, declared opaque so the compositor doesn't blend them.
pub const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
pub const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");

/// As in `dmabuf.rs`: how many of Chromium's buffers to keep, and when an
/// unused one is dropped.
const MAX_BUFFERS: usize = 8;
const STALE_AFTER_FRAMES: u64 = 30;

/// One frame from Chromium, valid during `on_accelerated_paint`.
pub struct Frame<'a> {
    /// Identifies the buffer.
    pub key: ImportKey,
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
    /// Explicit layout modifier (never `DRM_FORMAT_MOD_INVALID`).
    pub modifier: u64,
    pub format: u32,
    /// Buffer size, and the part of it that holds the page, in pixels.
    pub size: (u32, u32),
    pub content: (u32, u32),
    /// What changed since the previous frame (x, y, width, height), if known.
    pub damage: Option<(i32, i32, i32, i32)>,
}

impl Frame<'_> {
    /// Identifies the `wl_buffer` for this frame's buffer: the buffer, and
    /// the size and format the `wl_buffer` was created with.
    fn buffer_key(&self) -> BufferKey {
        (self.key, self.size, self.format)
    }
}

type BufferKey = (ImportKey, (u32, u32), u32);

/// Wayland objects shared by all page surfaces, on GPUI's connection.
struct Globals {
    conn: Connection,
    queue: RefCell<EventQueue<Registry>>,
    qh: QueueHandle<Registry>,
    registry: RefCell<Registry>,
}

#[derive(Default)]
struct Registry {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    viewporter: Option<WpViewporter>,
    /// (format, modifier) pairs the compositor imports.
    modifiers: Vec<(u32, u64)>,
    /// Globals bound and their initial events received.
    ready: bool,
}

/// The `wl_display.sync` sent once the globals are listed (and bound), and
/// the one sent after that, once the dmabuf global's formats are in.
#[derive(Clone, Copy)]
enum Sync {
    Listed,
    Bound,
}

thread_local! {
    /// Never dropped: GPUI disconnects from the display before thread-local
    /// destructors run at exit, and destroying our proxies then crashes.
    static GLOBALS: RefCell<Option<&'static Globals>> = const { RefCell::new(None) };
}

impl Globals {
    /// The globals for `display`, starting setup on first use.
    fn get(display: *mut std::ffi::c_void) -> &'static Globals {
        GLOBALS.with_borrow_mut(|globals| {
            *globals.get_or_insert_with(|| {
                // SAFETY: `display` is GPUI's live wl_display, which outlives
                // every window and so every use of these globals.
                let backend = unsafe { Backend::from_foreign_display(display.cast()) };
                let conn = Connection::from_backend(backend);
                let queue = conn.new_event_queue();
                let qh = queue.handle();
                let wl_display = conn.display();
                wl_display.get_registry(&qh, ());
                wl_display.sync(&qh, Sync::Listed);
                let _ = conn.flush();
                Box::leak(Box::new(Globals {
                    conn,
                    queue: RefCell::new(queue),
                    qh,
                    registry: RefCell::new(Registry::default()),
                }))
            })
        })
    }

    /// Handles events GPUI's event loop has read for our queue.
    fn dispatch(&self) {
        let (Ok(mut queue), Ok(mut registry)) =
            (self.queue.try_borrow_mut(), self.registry.try_borrow_mut())
        else {
            return;
        };
        if let Err(error) = queue.dispatch_pending(&mut registry) {
            eprintln!("browser: wayland dispatch: {error}");
        }
    }

    fn flush(&self) {
        let _ = self.conn.flush();
    }
}

/// A web view's subsurface.
pub struct PageSurface {
    globals: &'static Globals,
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    buffers: Vec<Buffer>,
    frames: u64,
    /// The view's position in the window and size, in logical pixels, and
    /// the window's scale factor.
    view: Option<View>,
    /// Source size (pixels) and destination size (logical) last set.
    viewport_size: Option<((u32, u32), (i32, i32))>,
    /// The newest frame: its buffer and content size, to show again after
    /// the subsurface was unmapped.
    last: Option<(BufferKey, (u32, u32))>,
    visible: bool,
    covered: bool,
    mapped: bool,
    /// In synchronized mode: its last change waits for GPUI's next commit.
    synced: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct View {
    origin: (i32, i32),
    size: (f32, f32),
    scale: f32,
}

struct Buffer {
    key: BufferKey,
    buffer: WlBuffer,
    last_used: u64,
}

impl PageSurface {
    /// A subsurface over `window`, or `Ok(None)` while setup is still waiting
    /// for the compositor. Errs if `window` isn't a Wayland window or the
    /// compositor lacks what this needs.
    pub fn new(window: &Window) -> Result<Option<Self>, String> {
        let RawDisplayHandle::Wayland(display) =
            window.display_handle().map_err(|e| e.to_string())?.as_raw()
        else {
            return Err("not a Wayland window".into());
        };
        let RawWindowHandle::Wayland(parent) = HasWindowHandle::window_handle(window)
            .map_err(|e| e.to_string())?
            .as_raw()
        else {
            return Err("not a Wayland window".into());
        };
        let globals = Globals::get(display.display.as_ptr());
        globals.dispatch();
        let registry = globals.registry.borrow();
        if !registry.ready {
            return Ok(None);
        }
        let (Some(compositor), Some(subcompositor), Some(_), Some(viewporter)) = (
            &registry.compositor,
            &registry.subcompositor,
            &registry.dmabuf,
            &registry.viewporter,
        ) else {
            return Err("the compositor lacks subsurfaces, dmabufs or viewports".into());
        };
        // SAFETY: GPUI's window surface, alive while the window is.
        let parent =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), parent.surface.as_ptr().cast()) }
                .and_then(|id| WlSurface::from_id(&globals.conn, id))
                .map_err(|_| "can't use GPUI's wl_surface".to_string())?;

        let qh = &globals.qh;
        let surface = compositor.create_surface(qh, ());
        let subsurface = subcompositor.get_subsurface(&surface, &parent, qh, ());
        subsurface.set_desync();
        let viewport = viewporter.get_viewport(&surface, qh, ());
        // Input goes to GPUI's surface underneath.
        let empty = compositor.create_region(qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        surface.commit();
        drop(registry);
        globals.flush();
        Ok(Some(Self {
            globals,
            surface,
            subsurface,
            viewport,
            buffers: Vec::new(),
            frames: 0,
            view: None,
            viewport_size: None,
            last: None,
            visible: true,
            covered: false,
            mapped: false,
            synced: false,
        }))
    }

    /// Places the subsurface over the view: `origin` and `size` in logical
    /// pixels within the window. Call while GPUI prepaints, so the new
    /// position comes with GPUI's next commit.
    pub fn set_view(&mut self, origin: (f32, f32), size: (f32, f32), scale: f32) {
        self.globals.dispatch();
        let view = View {
            origin: (origin.0.round() as i32, origin.1.round() as i32),
            size,
            scale,
        };
        let old = self.view.replace(view);
        if old.map(|old| old.origin) != Some(view.origin) {
            self.subsurface.set_position(view.origin.0, view.origin.1);
        }
        // Crop the shown frame to the new size now, rather than at the next
        // frame: a subsurface isn't clipped to its window.
        if self.mapped && old != Some(view) {
            self.show_last();
        }
        // Covered: GPUI draws the page in the frame this prepaint is for
        // (`shows_page` is false). Unmapped with that frame's commit.
        if self.covered && self.mapped {
            if !self.synced {
                self.subsurface.set_sync();
                self.synced = true;
            }
            self.unmap();
        }
    }

    /// Hidden (a background tab): unmapped, and its buffers released.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if !visible {
            self.unmap();
            self.last = None;
            for buffer in self.buffers.drain(..) {
                buffer.buffer.destroy();
            }
            self.globals.flush();
        }
    }

    /// GPUI draws something over the page: GPUI shows the page meanwhile.
    /// The subsurface stays until GPUI draws a frame with the page (see
    /// `set_view`).
    pub fn set_covered(&mut self, covered: bool) {
        if covered == self.covered {
            return;
        }
        self.covered = covered;
        if !covered {
            self.show_last();
        }
    }

    /// Whether the subsurface shows the page, so GPUI must not draw it.
    pub fn shows_page(&self) -> bool {
        self.mapped && !self.covered
    }

    /// Shows `frame` if the subsurface is in use; returns whether it did. Else
    /// GPUI must draw the frame. Call during `on_accelerated_paint`.
    pub fn present(&mut self, frame: &Frame) -> bool {
        self.globals.dispatch();
        self.frames += 1;
        let frames = self.frames;
        let last_key = self.last.map(|(key, _)| key);
        self.buffers.retain(|buffer| {
            let keep =
                frames - buffer.last_used <= STALE_AFTER_FRAMES || Some(buffer.key) == last_key;
            if !keep {
                buffer.buffer.destroy();
            }
            keep
        });
        let key = frame.buffer_key();
        if !self.buffers.iter().any(|buffer| buffer.key == key) {
            let Some(buffer) = self.create_buffer(frame) else {
                // GPUI draws this frame, so stop showing an older one over it.
                self.unmap();
                self.last = None;
                return false;
            };
            if self.buffers.len() >= MAX_BUFFERS
                && let Some(oldest) = (0..self.buffers.len())
                    .filter(|&i| Some(self.buffers[i].key) != last_key)
                    .min_by_key(|&i| self.buffers[i].last_used)
            {
                self.buffers.swap_remove(oldest).buffer.destroy();
            }
            self.buffers.push(Buffer {
                key,
                buffer,
                last_used: frames,
            });
        }
        if let Some(buffer) = self.buffers.iter_mut().find(|buffer| buffer.key == key) {
            buffer.last_used = frames;
        }
        self.last = Some((key, frame.content));
        if !self.visible || self.covered || self.view.is_none() {
            return false;
        }
        // Damage is relative to the previous frame, which is what's shown
        // only if we were showing frames already.
        let damage = frame.damage.filter(|_| self.mapped);
        self.attach_last(damage);
        crate::profile::add(crate::profile::Counter::Present, Default::default());
        true
    }

    fn create_buffer(&self, frame: &Frame) -> Option<WlBuffer> {
        let registry = self.globals.registry.borrow();
        let dmabuf = registry.dmabuf.as_ref()?;
        if !registry.modifiers.contains(&(frame.format, frame.modifier)) {
            if std::env::var_os("BROWSER_DEBUG").is_some() {
                eprintln!(
                    "browser: compositor can't import format {:#x} modifier {:#018x}; GPUI draws the page",
                    frame.format, frame.modifier
                );
            }
            return None;
        }
        let params = dmabuf.create_params(&self.globals.qh, ());
        params.add(
            frame.fd,
            0,
            frame.offset,
            frame.stride,
            (frame.modifier >> 32) as u32,
            frame.modifier as u32,
        );
        let buffer = params.create_immed(
            frame.size.0 as i32,
            frame.size.1 as i32,
            frame.format,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &self.globals.qh,
            (),
        );
        params.destroy();
        Some(buffer)
    }

    /// Shows the newest frame again, entirely (after unmapping or a resize).
    fn show_last(&mut self) {
        if self.visible && !self.covered {
            self.attach_last(None);
        }
    }

    /// Attaches the newest frame, cropped to the view; `damage: None` means
    /// all of it changed.
    fn attach_last(&mut self, damage: Option<(i32, i32, i32, i32)>) {
        let (Some((key, content)), Some(view)) = (self.last, self.view) else {
            return;
        };
        let Some(buffer) = self.buffers.iter().find(|buffer| buffer.key == key) else {
            return;
        };
        let scale = view.scale.max(0.1);
        let source = (
            content.0.min((view.size.0 * scale).round() as u32).max(1),
            content.1.min((view.size.1 * scale).round() as u32).max(1),
        );
        let destination = (
            ((source.0 as f32 / scale).round() as i32).max(1),
            ((source.1 as f32 / scale).round() as i32).max(1),
        );
        let mut damage = damage;
        if self.viewport_size != Some((source, destination)) {
            self.viewport_size = Some((source, destination));
            self.viewport
                .set_source(0., 0., source.0 as f64, source.1 as f64);
            self.viewport.set_destination(destination.0, destination.1);
            let registry = self.globals.registry.borrow();
            if let Some(compositor) = &registry.compositor {
                let opaque = compositor.create_region(&self.globals.qh, ());
                opaque.add(0, 0, destination.0, destination.1);
                self.surface.set_opaque_region(Some(&opaque));
                opaque.destroy();
            }
            damage = None;
        }
        if self.synced {
            self.subsurface.set_desync();
            self.synced = false;
        }
        self.surface.attach(Some(&buffer.buffer), 0, 0);
        let (x, y, w, h) = damage.unwrap_or((0, 0, i32::MAX, i32::MAX));
        self.surface.damage_buffer(x, y, w, h);
        self.surface.commit();
        self.mapped = true;
        self.globals.flush();
    }

    fn unmap(&mut self) {
        if self.mapped {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
            self.mapped = false;
            self.globals.flush();
        }
    }
}

impl Drop for PageSurface {
    fn drop(&mut self) {
        for buffer in self.buffers.drain(..) {
            buffer.buffer.destroy();
        }
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
        self.globals.flush();
    }
}

impl Dispatch<WlRegistry, ()> for Registry {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_registry::Event;
        let Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" if version >= 4 => {
                state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
            }
            "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
            // Version 3 announces the supported modifiers as events.
            "zwp_linux_dmabuf_v1" if version >= 3 => {
                state.dmabuf = Some(registry.bind(name, 3, qh, ()));
            }
            "wp_viewporter" => state.viewporter = Some(registry.bind(name, 1, qh, ())),
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, Sync> for Registry {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        sync: &Sync,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match sync {
            Sync::Listed => {
                conn.display().sync(qh, Sync::Bound);
                let _ = conn.flush();
            }
            Sync::Bound => {
                state.ready = true;
                if std::env::var_os("BROWSER_DEBUG").is_some() {
                    eprintln!(
                        "browser: subsurfaces ready; compositor imports {} dmabuf format/modifier pairs",
                        state.modifiers.len()
                    );
                }
            }
        }
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for Registry {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
        {
            state.modifiers.push((
                format,
                (u64::from(modifier_hi) << 32) | u64::from(modifier_lo),
            ));
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for Registry {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_buffer_params_v1::Event::Failed = event {
            eprintln!("browser: the compositor couldn't import a frame buffer");
        }
    }
}

delegate_noop!(Registry: WlCompositor);
delegate_noop!(Registry: WlSubcompositor);
delegate_noop!(Registry: WlSubsurface);
delegate_noop!(Registry: WlRegion);
delegate_noop!(Registry: WpViewporter);
delegate_noop!(Registry: WpViewport);
delegate_noop!(Registry: ignore WlSurface);
delegate_noop!(Registry: ignore WlBuffer);
