//! A simple browser: GPUI + GPUI Kit for the window and toolbar, Chromium
//! (CEF, off-screen rendering) for the pages. Runs natively on Wayland.
//!
//! Usage: `./run.sh [url or search]`
//!
//!   BROWSER_CPU_FRAMES=1      take frames through the CPU instead of as GPU
//!                             textures (slower; for comparison/debugging)
//!   BROWSER_NO_SANDBOX=1      turn Chromium's sandbox off
//!   BROWSER_CEF_SWITCHES=".." extra Chromium switches
//!   BROWSER_DEBUG=1           log how GPU frames are imported

mod browser;
mod cef_app;
mod client;
mod dmabuf;
mod keys;
mod webview;

use gpui_kit::*;

fn main() {
    let args = cef::args::Args::new();
    // CEF runs its helper processes (renderer, GPU, ...) from this binary.
    if let Some(code) = cef_app::execute_subprocess(&args) {
        std::process::exit(code);
    }
    let pump = cef_app::initialize(&args);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            browser::init(cx);
            cef_app::start_pump(pump, webview::flush_all, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    webview::close_all(cx);
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1280.), px(860.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    app_id: Some("browser".into()),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| browser::Browser::new(window, cx)),
            )
            .expect("failed to open the browser window");
        });

    cef_app::shutdown();
}
