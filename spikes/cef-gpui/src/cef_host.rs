//! CEF side of the spike: app/client/handlers for one windowless browser.
//!
//! With `external_message_pump`, CEF's UI thread is the main thread (the one
//! that calls `initialize` and `do_message_loop_work`), so every handler here
//! runs on the same thread as GPUI and can share state through `Rc<RefCell>`.

use cef::{rc::Rc as _, *};
use std::{cell::RefCell, rc::Rc as StdRc, time::Instant};

/// A frame from CEF, waiting for the view to show it.
pub enum Frame {
    /// CPU path (`on_paint`): BGRA pixels, width, height.
    Cpu(Vec<u8>, u32, u32),
    /// GPU path (`on_accelerated_paint`): a texture on GPUI's device, and
    /// the visible part of it (width, height).
    Gpu(gpui_wgpu::wgpu::Texture, (u32, u32)),
}

/// State shared between CEF handlers and the GPUI view (main thread only).
pub struct Shared {
    /// Latest frame from CEF, taken by the view.
    pub frame: Option<Frame>,
    pub frame_seq: u64,
    /// View size in DIPs and the device scale factor, reported to CEF.
    pub size: (i32, i32),
    pub scale: f32,
    pub title: Option<String>,
    pub paints: u32,
    pub paint_copy_ns: u128,
    pub last_paint: Option<Instant>,
    pub import_failed: bool,
    /// GPU path: the texture CEF frames are copied into.
    pub frame_texture: Option<crate::dmabuf::FrameTexture>,
    pub copied_pixels: u64,
}

pub type SharedRef = StdRc<RefCell<Shared>>;

pub fn shared(size: (i32, i32), scale: f32) -> SharedRef {
    StdRc::new(RefCell::new(Shared {
        frame: None,
        frame_seq: 0,
        size,
        scale,
        title: None,
        paints: 0,
        paint_copy_ns: 0,
        last_paint: None,
        import_failed: false,
        frame_texture: None,
        copied_pixels: 0,
    }))
}

#[derive(Clone)]
pub struct SpikeApp;

wrap_app! {
    pub struct AppBuilder {
        app: SpikeApp,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(command_line) = command_line else {
                return;
            };
            command_line.append_switch(Some(&"no-startup-window".into()));
            command_line.append_switch(Some(&"noerrdialogs".into()));
            command_line.append_switch(Some(&"use-mock-keychain".into()));
            // Shared-texture (dmabuf) frames need Chromium's GPU process to
            // allocate native pixmaps. Its Wayland and headless backends fail
            // to ("Unable to allocate frame ... OOM?"); X11 (XWayland) works.
            // Only buffer allocation goes through X11: our window is native
            // Wayland. Override with CEF_SWITCHES="ozone-platform=...".
            command_line
                .append_switch_with_value(Some(&"ozone-platform".into()), Some(&"x11".into()));
            // Extra switches for experiments, e.g. CEF_SWITCHES="enable-gpu-rasterization".
            if let Ok(extra) = std::env::var("CEF_SWITCHES") {
                for switch in extra.split_whitespace() {
                    match switch.split_once('=') {
                        Some((name, value)) => command_line
                            .append_switch_with_value(Some(&name.into()), Some(&value.into())),
                        None => command_line.append_switch(Some(&switch.into())),
                    }
                }
            }
        }
    }
}

impl AppBuilder {
    pub fn build() -> cef::App {
        Self::new(SpikeApp)
    }
}

#[derive(Clone)]
pub struct Handlers {
    pub shared: SharedRef,
}

impl Handlers {
    fn frame_arrived(&self, frame: Frame, started: Instant) {
        let mut shared = self.shared.borrow_mut();
        shared.frame = Some(frame);
        shared.frame_seq += 1;
        shared.paints += 1;
        shared.paint_copy_ns += started.elapsed().as_nanos();
        shared.last_paint = Some(started);
    }
}

wrap_render_handler! {
    pub struct RenderHandlerBuilder {
        handler: Handlers,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                let (w, h) = self.handler.shared.borrow().size;
                rect.width = w.max(1);
                rect.height = h.max(1);
            }
        }

        fn screen_info(
            &self,
            _browser: Option<&mut Browser>,
            screen_info: Option<&mut ScreenInfo>,
        ) -> ::std::os::raw::c_int {
            if let Some(screen_info) = screen_info {
                screen_info.device_scale_factor = self.handler.shared.borrow().scale;
                return true as _;
            }
            false as _
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            // Popup widgets (<select> menus) are ignored in this spike.
            if type_ != PaintElementType::default() || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let started = Instant::now();
            let len = width as usize * height as usize * 4;
            // SAFETY: CEF guarantees `buffer` holds width*height BGRA pixels
            // for the duration of this call.
            let bgra = unsafe { std::slice::from_raw_parts(buffer, len) }.to_vec();
            self.handler
                .frame_arrived(Frame::Cpu(bgra, width as u32, height as u32), started);
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            let Some(info) = info else { return };
            if type_ != PaintElementType::default() {
                return;
            }
            let Some((device, queue)) = gpui_wgpu::external_texture::device() else {
                return;
            };
            if std::env::var_os("SPIKE_DEBUG").is_some() {
                let e = &info.extra;
                let r = |r: &Rect| format!("{}x{}+{}+{}", r.width, r.height, r.x, r.y);
                eprintln!(
                    "accel: planes={} modifier={:#x} format={:?} strides={:?} offsets={:?} coded={}x{} visible={} content={} update={}{} counter={}",
                    info.plane_count,
                    info.modifier,
                    info.format,
                    info.planes[..info.plane_count as usize].iter().map(|p| p.stride).collect::<Vec<_>>(),
                    info.planes[..info.plane_count as usize].iter().map(|p| p.offset).collect::<Vec<_>>(),
                    e.coded_size.width,
                    e.coded_size.height,
                    r(&e.visible_rect),
                    r(&e.content_rect),
                    if e.has_capture_update_rect != 0 { "" } else { "(none) " },
                    r(&e.capture_update_rect),
                    e.capture_counter,
                );
            }
            let started = Instant::now();
            // The dmabuf is only valid during this callback, so its updated
            // region is copied (on the GPU) into a texture we keep.
            let result = {
                let mut shared = self.handler.shared.borrow_mut();
                let frame_texture = shared
                    .frame_texture
                    .get_or_insert_with(|| crate::dmabuf::FrameTexture::new(device, queue));
                // SAFETY: called inside on_accelerated_paint; CEF and GPUI use
                // the same GPU and Vulkan driver (single AMD GPU here).
                unsafe { frame_texture.update(info) }
            };
            match result {
                Ok(copied) => {
                    self.handler.shared.borrow_mut().copied_pixels += copied.copied_pixels;
                    self.handler
                        .frame_arrived(Frame::Gpu(copied.texture, copied.content_size), started);
                }
                Err(error) => {
                    let mut shared = self.handler.shared.borrow_mut();
                    if !shared.import_failed {
                        shared.import_failed = true;
                        eprintln!("accelerated paint import failed: {error:?}");
                    }
                }
            }
        }
    }
}

wrap_display_handler! {
    pub struct DisplayHandlerBuilder {
        handler: Handlers,
    }

    impl DisplayHandler {
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            if let Some(title) = title {
                self.handler.shared.borrow_mut().title = Some(title.to_string());
            }
        }
    }
}

wrap_client! {
    pub struct ClientBuilder {
        render_handler: RenderHandler,
        display_handler: DisplayHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<cef::RenderHandler> {
            Some(self.render_handler.clone())
        }

        fn display_handler(&self) -> Option<cef::DisplayHandler> {
            Some(self.display_handler.clone())
        }
    }
}

/// Runs CEF's subprocess logic. Returns `Some(exit code)` when this process
/// is a CEF helper (renderer, GPU, …) and must exit.
pub fn execute_subprocess(args: &args::Args) -> Option<i32> {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = AppBuilder::build();
    let code = execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
    (code >= 0).then_some(code)
}

pub fn initialize_browser_process(args: &args::Args) {
    let cache = std::env::temp_dir().join("cef-gpui-spike");
    let settings = Settings {
        no_sandbox: true as _,
        windowless_rendering_enabled: true as _,
        external_message_pump: true as _,
        root_cache_path: cache.to_string_lossy().as_ref().into(),
        log_severity: LogSeverity::WARNING,
        ..Default::default()
    };
    let mut app = AppBuilder::build();
    assert_eq!(
        initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()),
        1,
        "CEF failed to initialize"
    );
}

pub fn create_browser(
    shared: SharedRef,
    url: &str,
    frame_rate: i32,
    external_begin_frame: bool,
    shared_texture: bool,
) -> Option<cef::Browser> {
    let window_info = WindowInfo {
        windowless_rendering_enabled: true as _,
        shared_texture_enabled: shared_texture as _,
        external_begin_frame_enabled: external_begin_frame as _,
        ..Default::default()
    };
    let settings = BrowserSettings {
        windowless_frame_rate: frame_rate,
        ..Default::default()
    };
    let handlers = Handlers { shared };
    let mut client = ClientBuilder::new(
        RenderHandlerBuilder::new(handlers.clone()),
        DisplayHandlerBuilder::new(handlers),
    );
    browser_host_create_browser_sync(
        Some(&window_info),
        Some(&mut client),
        Some(&url.into()),
        Some(&settings),
        None,
        None,
    )
}
