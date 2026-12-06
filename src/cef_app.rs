//! Process-wide CEF setup: subprocess dispatch, initialization, the message
//! pump, and shutdown.
//!
//! CEF runs with `external_message_pump`, so its UI thread is our main
//! thread. CEF says when it has work through `on_schedule_message_pump_work`
//! (called on any thread). Those requests go over a channel to a task on
//! GPUI's main-thread executor, which calls `do_message_loop_work`. Every CEF
//! handler callback runs inside that call.

use cef::*;
use futures::{FutureExt as _, StreamExt as _, channel::mpsc};
use std::{
    cell::Cell,
    path::PathBuf,
    sync::{OnceLock, atomic::Ordering},
    time::{Duration, Instant},
};

/// Unpacked extensions to load (browser process only; see extensions.rs).
static EXTENSIONS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Pump requests from `on_schedule_message_pump_work`: delay in ms.
static PUMP_REQUESTS: OnceLock<mpsc::UnboundedSender<i64>> = OnceLock::new();

/// The longest the pump sleeps without a request, as in CEF's own
/// external-pump sample (cefclient).
const MAX_PUMP_DELAY: Duration = Duration::from_millis(1000 / 30);

/// CEF runs work for at most 10 ms per `do_message_loop_work` and doesn't
/// ask for another call if work is left over (its scheduler believes a call
/// is coming). A pump that ran about that long gets a quick follow-up, after
/// GPUI had a turn.
const LONG_PUMP: Duration = Duration::from_millis(8);
const FOLLOW_UP: Duration = Duration::from_millis(1);

/// A pump can run 10 ms, longer than a frame at 165 Hz, so pumping while the
/// toolbar animates drops frames. While CEF has a lot to do (it just ran a
/// long pump, or a page started loading), its work waits for the toolbar's
/// animations, up to `MAX_HOLD` (a bit over the longest, `motion::OPEN`).
/// Otherwise pumps are short (a playing video's frames) and go on as usual.
const MAX_HOLD: Duration = Duration::from_millis(150);
/// How long after a long pump CEF counts as busy.
const BUSY_FOR: Duration = Duration::from_millis(1000);

thread_local! {
    /// Until when the toolbar animates.
    static ANIMATING_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
    /// When CEF last had a lot to do.
    static BUSY_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// The toolbar animates until `until`: CEF's work waits, if it's heavy.
pub fn hold_pump(until: Instant) {
    ANIMATING_UNTIL.set(Some(ANIMATING_UNTIL.get().map_or(until, |at| at.max(until))));
}

/// A page starts loading: CEF has a lot to do soon.
pub fn expect_busy() {
    BUSY_AT.set(Some(Instant::now()));
}

/// When a pump due at `at` runs: later while the toolbar animates and CEF
/// is busy, by `MAX_HOLD` at most.
fn held(at: Instant) -> Instant {
    let busy = BUSY_AT.get().is_some_and(|busy| busy.elapsed() < BUSY_FOR);
    match ANIMATING_UNTIL.get() {
        Some(until) if busy => at.max(until.min(at + MAX_HOLD)),
        _ => at,
    }
}

wrap_browser_process_handler! {
    struct PumpScheduler;

    impl BrowserProcessHandler {
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            if let Some(requests) = PUMP_REQUESTS.get() {
                let _ = requests.unbounded_send(delay_ms);
            }
        }
    }
}

wrap_app! {
    struct BrowserApp;

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(command_line) = command_line else {
                return;
            };
            let switch = |name: &str, value: Option<&str>| match value {
                Some(value) => command_line
                    .append_switch_with_value(Some(&name.into()), Some(&value.into())),
                None => command_line.append_switch(Some(&name.into())),
            };
            switch("no-startup-window", None);
            switch("noerrdialogs", None);
            // Don't ask the desktop keyring for a password store.
            switch("password-store", Some("basic"));
            // GPU frames (dmabufs) need Chromium's GPU process to allocate
            // native pixmaps. Its Wayland and headless backends fail to;
            // X11 (XWayland) works. Only buffer allocation goes through X11:
            // our window is native Wayland.
            switch("ozone-platform", Some("x11"));
            // Extra switches for experiments: BROWSER_CEF_SWITCHES="a b=c".
            if let Ok(extra) = std::env::var("BROWSER_CEF_SWITCHES") {
                for item in extra.split_whitespace() {
                    match item.split_once('=') {
                        Some((name, value)) => switch(name, Some(value)),
                        None => switch(item, None),
                    }
                }
            }
            // Adds to a list switch, after anything given already: a second
            // copy of the switch would replace the first rather than add.
            let add_to_list = |name: &str, item: &str| {
                let key: CefString = name.into();
                let mut list = CefString::from(&command_line.switch_value(Some(&key))).to_string();
                if !list.split(',').any(|existing| existing == item) {
                    if !list.is_empty() {
                        list.push(',');
                    }
                    list.push_str(item);
                    switch(name, Some(&list));
                }
            };
            // Overlay scrollbars: thin, and shown only while scrolling (like
            // macOS), instead of a 15 px scrollbar always beside the page.
            add_to_list("enable-features", "OverlayScrollbar");
            // Installed extensions (see extensions.rs).
            for extension in EXTENSIONS.get().into_iter().flatten() {
                add_to_list("load-extension", &extension.to_string_lossy());
            }
        }

        // In every process: the renderer needs to know the scheme too.
        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            if let Some(registrar) = registrar {
                crate::pages::register_scheme(registrar);
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(PumpScheduler::new())
        }
    }
}

/// Runs CEF's subprocess logic. Returns `Some(exit code)` when this process
/// is a CEF helper (renderer, GPU, ...) and must exit.
pub fn execute_subprocess(args: &args::Args) -> Option<i32> {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = BrowserApp::new();
    let code = execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
    (code >= 0).then_some(code)
}

/// Initializes CEF in the browser process. Returns the pump requests for
/// [`start_pump`].
pub fn initialize(args: &args::Args) -> mpsc::UnboundedReceiver<i64> {
    let (requests, receiver) = mpsc::unbounded();
    let _ = EXTENSIONS.set(crate::extensions::installed());
    PUMP_REQUESTS
        .set(requests)
        .expect("CEF is initialized once");

    // Cookies, history and caches persist here.
    let root = data_dir();
    let settings = Settings {
        // Chromium's sandbox needs a setuid helper or unprivileged user
        // namespaces. BROWSER_NO_SANDBOX=1 turns it off if neither works.
        no_sandbox: std::env::var_os("BROWSER_NO_SANDBOX").is_some() as _,
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        root_cache_path: root.to_string_lossy().as_ref().into(),
        cache_path: root.join("profile").to_string_lossy().as_ref().into(),
        persist_session_cookies: 1,
        log_severity: LogSeverity::WARNING,
        ..Default::default()
    };
    let mut app = BrowserApp::new();
    let ok = cef::initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    assert_eq!(ok, 1, "CEF failed to initialize");
    crate::pages::register_handlers();
    receiver
}

/// Runs CEF's work on GPUI's main thread whenever CEF asks for it, then calls
/// `after_work` so views can pick up what the handlers changed.
pub fn start_pump(
    mut requests: mpsc::UnboundedReceiver<i64>,
    after_work: fn(&mut gpui_kit::App),
    cx: &mut gpui_kit::App,
) {
    cx.spawn(async move |cx| {
        let mut due = Some(Instant::now());
        loop {
            let now = Instant::now();
            let base = due.map_or(now + MAX_PUMP_DELAY, |due| due.min(now + MAX_PUMP_DELAY));
            let wait = held(base).saturating_duration_since(now);
            if !wait.is_zero() {
                let mut timer = cx.background_executor().timer(wait).fuse();
                futures::select! {
                    request = requests.next() => {
                        let Some(delay_ms) = request else { break };
                        crate::profile::request(delay_ms);
                        let at = Instant::now() + Duration::from_millis(delay_ms.max(0) as u64);
                        due = Some(due.map_or(at, |due| due.min(at)));
                        continue;
                    }
                    _ = timer => {}
                }
                // The toolbar started animating meanwhile: the pump waits,
                // still `MAX_HOLD` at most from when it was due.
                if held(base) > Instant::now() {
                    due = Some(base);
                    continue;
                }
            }
            if let Some(due) = due {
                crate::profile::lateness(due.elapsed());
            }
            let started = Instant::now();
            crate::profile::measure(crate::profile::Counter::Pump, do_message_loop_work);
            let long = started.elapsed() >= LONG_PUMP;
            if long {
                BUSY_AT.set(Some(Instant::now()));
            }
            due = long.then(|| Instant::now() + FOLLOW_UP);
            cx.update(after_work);
            crate::profile::report();
        }
    })
    .detach();
}

/// Waits (briefly) for closing browsers to finish, then shuts CEF down.
/// Call after the GPUI app has quit and every browser was asked to close.
pub fn shutdown() {
    let deadline = Instant::now() + Duration::from_secs(2);
    while crate::client::OPEN_BROWSERS.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        do_message_loop_work();
        std::thread::sleep(Duration::from_millis(5));
    }
    cef::shutdown();
}

/// `$XDG_DATA_HOME/cllpse-browser`, or `~/.local/share/cllpse-browser`.
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::APP_ID)
}
