//! A simple browser: GPUI + GPUI Kit for the window and toolbar, Chromium
//! (CEF, off-screen rendering) for the pages. Runs natively on Wayland.
//!
//! Usage: `./run.sh [--start-fullscreen] [url or search]...`
//!
//!   BROWSER_CPU_FRAMES=1      take frames through the CPU instead of as GPU
//!                             textures (slower; for comparison/debugging)
//!   BROWSER_NO_SANDBOX=1      turn Chromium's sandbox off
//!   BROWSER_NO_ADBLOCK=1      don't block ads and trackers (see adblock.rs)
//!   BROWSER_NO_EXTENSIONS=1   don't install or load extensions (see
//!                             extensions.rs)
//!   BROWSER_CEF_SWITCHES=".." extra Chromium switches
//!   BROWSER_COPY_FRAMES=1     copy each GPU frame instead of drawing
//!                             Chromium's buffer directly (see dmabuf.rs)
//!   BROWSER_NO_SUBSURFACE=1   draw pages through GPUI instead of handing
//!                             frames to the compositor (see subsurface.rs)
//!   BROWSER_DEBUG=1           log how GPU frames are imported and shown
//!   BROWSER_PROFILE=1         print main-thread timing once a second

mod adblock;
mod audio;
mod browser;
mod cef_app;
mod client;
mod corners;
mod dmabuf;
mod extensions;
mod fades;
mod keys;
mod library;
mod menu;
mod motion;
mod pages;
mod profile;
mod subsurface;
mod suggest;
mod tab_widths;
mod theme;
mod toolbar;
mod webview;

use gpui_kit::*;

/// The app's name: its binary, Wayland app id (which the `.desktop` file and
/// icon go by), and the folders it keeps data and caches in.
pub const APP_ID: &str = env!("CARGO_PKG_NAME");

fn main() {
    let args = cef::args::Args::new();
    // CEF runs its helper processes (renderer, GPU, ...) from this binary.
    if let Some(code) = cef_app::execute_subprocess(&args) {
        std::process::exit(code);
    }
    let pump = cef_app::initialize(&args);
    adblock::start();
    extensions::start();
    corners::init();

    gpui_kit::application()
        .with_assets(toolbar::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // Each caret blink redraws the whole window. Like GTK, stop
            // blinking (caret shown) after 10 s without typing.
            let theme = gpui_kit::component::Theme::global_mut(cx);
            theme.cursor_blink = gpui_kit::base::input::CursorBlink::default()
                .with_idle_timeout(std::time::Duration::from_secs(10));
            gpui_kit::component::Theme::sync_base(cx);
            theme::init(cx);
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
            let fullscreen = std::env::args().any(|arg| arg == "--start-fullscreen");
            let (window, _) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(if fullscreen {
                        WindowBounds::Fullscreen(bounds)
                    } else {
                        WindowBounds::Windowed(bounds)
                    }),
                    app_id: Some(APP_ID.into()),
                    // Transparent where GPUI draws nothing: under the page
                    // while its subsurface shows it (see subsurface.rs).
                    window_background: WindowBackgroundAppearance::Transparent,
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| browser::BrowserWindow::new(window, cx)),
            )
            .expect("failed to open the browser window");
            // GPUI Kit paints the theme's background over the whole window,
            // the page's area included.
            window
                .update(cx, |_, window, cx| {
                    gpui_kit::base::Root::update(window, cx, |root, _, _| {
                        root.style().background = Some(transparent_black().into());
                    })
                })
                .expect("the browser window is open");
        });

    cef_app::shutdown();
}
