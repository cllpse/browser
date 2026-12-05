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
    path::PathBuf,
    sync::{OnceLock, atomic::Ordering},
    time::{Duration, Instant},
};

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
            let wait = due
                .map_or(MAX_PUMP_DELAY, |due| due.saturating_duration_since(Instant::now()))
                .min(MAX_PUMP_DELAY);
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
            }
            if let Some(due) = due {
                crate::profile::lateness(due.elapsed());
            }
            let started = Instant::now();
            crate::profile::measure(crate::profile::Counter::Pump, do_message_loop_work);
            due = (started.elapsed() >= LONG_PUMP).then(|| Instant::now() + FOLLOW_UP);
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

/// `$XDG_DATA_HOME/browser`, or `~/.local/share/browser`.
fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("browser")
}
