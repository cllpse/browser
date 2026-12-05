//! Spike: Chromium (CEF, off-screen rendering) inside a native Wayland GPUI
//! window. Answers: can CEF frames reach the screen through GPUI at the
//! monitor's refresh rate (165 Hz here)?
//!
//! Two frame paths:
//! - GPU (default): CEF `on_accelerated_paint` hands over a dmabuf. It is
//!   imported into GPUI's wgpu device, copied on the GPU into a texture we
//!   own, and drawn by GPUI's renderer via a patched-in external texture
//!   registry (patches/gpui-pre-wgpu). No pixels go through the CPU.
//! - CPU (`SPIKE_CPU=1`): CEF `on_paint` hands over a BGRA buffer, which
//!   becomes a GPUI `RenderImage` (uploaded to the GPU by GPUI's renderer).
//!
//! Usage: `cef-gpui [url]`
//!   SPIKE_CPU=1            use the CPU path
//!   SPIKE_FULLSCREEN=1     open fullscreen
//!   SPIKE_DEBUG=1          log each GPU frame's metadata and the resolved modifier
//!   CEF_FPS=165            windowless frame rate (internal begin-frames)
//!   CEF_EXTERNAL_BEGIN=1   drive Chromium frames from GPUI's frame loop
//!   CEF_SWITCHES="..."     extra Chromium switches

mod cef_host;
mod dmabuf;

use cef::{ImplBrowser as _, ImplBrowserHost as _};
use gpui_kit::{prelude::FluentBuilder as _, *};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

struct CefView {
    shared: cef_host::SharedRef,
    browser: Option<cef::Browser>,
    image: Option<Arc<RenderImage>>,
    /// GPU path: painted like an image; the patched atlas swaps in the
    /// registered CEF texture, so its own 1x1 pixel is never uploaded.
    placeholder: Arc<RenderImage>,
    showing_gpu_frame: bool,
    shown_seq: u64,
    external_begin_frame: bool,
    title: Option<String>,
    stats: Stats,
}

struct Stats {
    since: Instant,
    renders: u32,
    images: u32,
    image_ns: u128,
    last_image: Option<Instant>,
    intervals_ms: Vec<f32>,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            renders: 0,
            images: 0,
            image_ns: 0,
            last_image: None,
            intervals_ms: Vec::new(),
        }
    }
}

impl CefView {
    fn host(&self) -> Option<cef::BrowserHost> {
        self.browser.as_ref().and_then(|browser| browser.host())
    }

    fn mouse_event(&self, position: Point<Pixels>) -> cef::MouseEvent {
        cef::MouseEvent {
            x: f32::from(position.x) as i32,
            y: f32::from(position.y) as i32,
            modifiers: 0,
        }
    }

    fn sync_size(&mut self, window: &Window) {
        let size = window.viewport_size();
        let want = (f32::from(size.width) as i32, f32::from(size.height) as i32);
        let scale = window.scale_factor();
        let changed = {
            let mut shared = self.shared.borrow_mut();
            let changed = shared.size != want || shared.scale != scale;
            shared.size = want;
            shared.scale = scale;
            changed
        };
        if changed && let Some(host) = self.host() {
            host.notify_screen_info_changed();
            host.was_resized();
        }
    }

    fn report(&mut self) {
        let elapsed = self.stats.since.elapsed();
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let secs = elapsed.as_secs_f32();
        let (paints, copy_ns, copied_pixels) = {
            let mut shared = self.shared.borrow_mut();
            let out = (shared.paints, shared.paint_copy_ns, shared.copied_pixels);
            shared.paints = 0;
            shared.paint_copy_ns = 0;
            shared.copied_pixels = 0;
            out
        };
        let iv = &mut self.stats.intervals_ms;
        iv.sort_by(f32::total_cmp);
        let q = |f: f32| iv.get(((iv.len() as f32 * f) as usize).min(iv.len().saturating_sub(1))).copied().unwrap_or(0.);
        println!(
            "cef paints/s={:.0} (copy {:.2}ms, {:.2} MP/frame) | gpui renders/s={:.0} new images/s={:.0} (build {:.2}ms) interval p50={:.1} p95={:.1} max={:.1}",
            paints as f32 / secs,
            copy_ns as f64 / paints.max(1) as f64 / 1e6,
            copied_pixels as f64 / paints.max(1) as f64 / 1e6,
            self.stats.renders as f32 / secs,
            self.stats.images as f32 / secs,
            self.stats.image_ns as f64 / self.stats.images.max(1) as f64 / 1e6,
            q(0.5),
            q(0.95),
            q(1.0),
        );
        let last_image = self.stats.last_image;
        self.stats = Stats::new();
        self.stats.last_image = last_image;
    }
}

impl Render for CefView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_size(window);
        self.stats.renders += 1;

        // Take the newest CEF frame, if any, and turn it into a GPUI image.
        let frame = {
            let mut shared = self.shared.borrow_mut();
            if shared.frame_seq != self.shown_seq {
                self.shown_seq = shared.frame_seq;
                shared.frame.take()
            } else {
                None
            }
        };
        if let Some(frame) = frame {
            let started = Instant::now();
            match frame {
                cef_host::Frame::Cpu(bgra, width, height) => {
                    let buffer =
                        image::RgbaImage::from_raw(width, height, bgra).expect("frame size");
                    let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                    if let Some(old) = self.image.replace(image) {
                        // Free the previous frame's atlas texture.
                        let _ = window.drop_image(old);
                    }
                }
                cef_host::Frame::Gpu(texture, content_size) => {
                    gpui_wgpu::external_texture::set(self.placeholder.id, texture, content_size);
                    self.showing_gpu_frame = true;
                }
            }
            self.stats.images += 1;
            self.stats.image_ns += started.elapsed().as_nanos();
            if let Some(last) = self.stats.last_image.replace(started) {
                self.stats.intervals_ms.push(last.elapsed().as_secs_f32() * 1000.);
            }
        }

        let title = self.shared.borrow().title.clone();
        if title.is_some() && title != self.title {
            if let Some(title) = &title {
                println!("title: {title}");
                window.set_window_title(title);
            }
            self.title = title;
        }

        if self.external_begin_frame {
            // One Chromium frame per GPUI frame, paced by the display.
            if let Some(host) = self.host() {
                host.send_external_begin_frame();
            }
            window.request_animation_frame();
        }
        self.report();

        let placeholder = self.placeholder.clone();
        div()
            .size_full()
            .bg(gpui::white())
            .when(self.showing_gpu_frame, |this| {
                this.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let _ = window.paint_image(
                                bounds,
                                bounds,
                                Corners::default(),
                                placeholder,
                                0,
                                false,
                            );
                        },
                    )
                    .size_full(),
                )
            })
            .when_some(self.image.clone().filter(|_| !self.showing_gpu_frame), |this, image| {
                this.child(img(ImageSource::Render(image)).size_full())
            })
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                let delta = event.delta.pixel_delta(px(40.));
                if let Some(host) = this.host() {
                    host.send_mouse_wheel_event(
                        Some(&this.mouse_event(event.position)),
                        f32::from(delta.x) as i32,
                        f32::from(delta.y) as i32,
                    );
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                if let Some(host) = this.host() {
                    host.send_mouse_move_event(Some(&this.mouse_event(event.position)), 0);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    if let Some(host) = this.host() {
                        host.set_focus(1);
                        host.send_mouse_click_event(
                            Some(&this.mouse_event(event.position)),
                            cef::MouseButtonType::LEFT,
                            0,
                            event.click_count as i32,
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, _| {
                    if let Some(host) = this.host() {
                        host.send_mouse_click_event(
                            Some(&this.mouse_event(event.position)),
                            cef::MouseButtonType::LEFT,
                            1,
                            event.click_count as i32,
                        );
                    }
                }),
            )
    }
}

fn main() {
    let args = cef::args::Args::new();
    if let Some(code) = cef_host::execute_subprocess(&args) {
        std::process::exit(code);
    }
    cef_host::initialize_browser_process(&args);

    let url = std::env::args()
        .skip(1)
        .find(|arg| !arg.starts_with("--"))
        .unwrap_or_else(|| "https://duckduckgo.com/".into());
    let frame_rate: i32 = std::env::var("CEF_FPS").ok().and_then(|v| v.parse().ok()).unwrap_or(165);
    let external_begin_frame = std::env::var_os("CEF_EXTERNAL_BEGIN").is_some();
    let shared_texture = std::env::var_os("SPIKE_CPU").is_none();
    println!(
        "url={url} windowless_frame_rate={frame_rate} external_begin_frame={external_begin_frame} path={}",
        if shared_texture { "gpu" } else { "cpu" }
    );

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let shared = cef_host::shared((1400, 1000), 1.0);
        let (_, view) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some({
                    let bounds = Bounds::centered(None, size(px(1400.), px(1000.)), cx);
                    // SPIKE_FULLSCREEN=1: worst case, a full 4K frame per paint.
                    if std::env::var_os("SPIKE_FULLSCREEN").is_some() {
                        WindowBounds::Fullscreen(bounds)
                    } else {
                        WindowBounds::Windowed(bounds)
                    }
                }),
                app_id: Some("cef-gpui".into()),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|_| {
                    let mut view = CefView {
                        shared: shared.clone(),
                        browser: None,
                        image: None,
                        placeholder: Arc::new(RenderImage::new(vec![image::Frame::new(
                            image::RgbaImage::new(1, 1),
                        )])),
                        showing_gpu_frame: false,
                        shown_seq: 0,
                        external_begin_frame,
                        title: None,
                        stats: Stats::new(),
                    };
                    view.sync_size(window);
                    view.browser = cef_host::create_browser(
                        shared.clone(),
                        &url,
                        frame_rate,
                        external_begin_frame,
                        shared_texture,
                    );
                    view
                })
            },
        )
        .expect("failed to open window");

        // Pump CEF's message loop on the main thread and redraw when a new
        // frame or title arrives.
        let view = view.downgrade();
        cx.spawn(async move |cx| {
            let mut seen = (0, None);
            loop {
                cef::do_message_loop_work();
                let now = {
                    let shared = shared.borrow();
                    (shared.frame_seq, shared.title.clone())
                };
                if now != seen {
                    seen = now;
                    if view.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(Duration::from_millis(1)).await;
            }
        })
        .detach();
    });
}
