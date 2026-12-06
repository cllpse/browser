//! Ad and tracker blocking, with Brave's adblock-rust engine and the filter
//! lists uBlock Origin turns on by default.
//!
//! - Requests: every request a page makes (its service workers' too) is
//!   checked before it goes out, and cancelled if a filter blocks it. The
//!   check runs on CEF's IO thread, through the request context every tab
//!   uses ([`request_context`]). Navigations are never blocked, but filters
//!   that strip tracking parameters (`$removeparam`) still apply to them: a
//!   page loads again from the clean address. Changing the address of a
//!   page's request as it goes out left some pages blank (YouTube videos
//!   for a signed-in user, whose service worker handles their loads).
//! - Elements: when a frame starts loading, a script hides what the lists
//!   name for that site ([`on_load_start`]). It also reports the classes and
//!   ids that appear on the page, through the console ([`on_console_message`]),
//!   and hides those that generic rules name (`##.ad-banner`).
//!
//! The lists are downloaded to `$XDG_CACHE_HOME/cllpse-browser/adblock`, and again
//! when they say they expire. The engine built from them is saved there too,
//! so starting doesn't parse them again. Until it's loaded (on the very first
//! start: until the lists are downloaded), nothing is blocked.
//!
//! Not supported yet: scriptlets (`##+js(...)`) and `$redirect` resources,
//! which need uBlock Origin's resource files; procedural filters other than
//! plain CSS selectors (`:has-text(...)`, ...); turning blocking off per site.
//!
//! `BROWSER_NO_ADBLOCK=1` turns it all off.

use ::adblock::{
    Engine, FilterSet,
    cosmetic_filter_cache::{ProceduralOrActionFilter, UrlSpecificResources},
    filters::cosmetic::{CosmeticFilterAction, CosmeticFilterOperator},
    lists::{FilterFormat, ParseOptions},
    request::Request as Check,
};
use cef::*;
use std::{
    cell::OnceCell,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant, SystemTime},
};

struct List {
    /// Its file in the cache directory.
    file: &'static str,
    url: &'static str,
    format: FilterFormat,
}

/// uBlock Origin's default lists. Its own lists come pre-processed
/// (`.min.txt`: `!#include`s resolved).
const LISTS: &[List] = &[
    List {
        file: "ublock-filters.txt",
        url: "https://ublockorigin.github.io/uAssets/filters/filters.min.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "ublock-badware.txt",
        url: "https://ublockorigin.github.io/uAssets/filters/badware.min.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "ublock-privacy.txt",
        url: "https://ublockorigin.github.io/uAssets/filters/privacy.min.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "ublock-quick-fixes.txt",
        url: "https://ublockorigin.github.io/uAssets/filters/quick-fixes.min.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "ublock-unbreak.txt",
        url: "https://ublockorigin.github.io/uAssets/filters/unbreak.min.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "easylist.txt",
        url: "https://easylist.to/easylist/easylist.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "easyprivacy.txt",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        format: FilterFormat::Standard,
    },
    List {
        file: "peter-lowe.txt",
        url: "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=hosts&showintro=1&mimetype=plaintext",
        format: FilterFormat::Hosts,
    },
];

/// How often to look for lists that expired.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How long a list that doesn't say (`! Expires: ...`) stays current.
const DEFAULT_EXPIRY: Duration = Duration::from_secs(4 * 24 * 60 * 60);
/// Starts the page script's messages on the console.
const MARKER: &str = "\u{1}browser-adblock:";

/// The engine in use; replaced whole when the lists change.
static ENGINE: RwLock<Option<Arc<Engine>>> = RwLock::new(None);

fn engine() -> Option<Arc<Engine>> {
    ENGINE.read().ok()?.clone()
}

fn enabled() -> bool {
    std::env::var_os("BROWSER_NO_ADBLOCK").is_none()
}

fn debug() -> bool {
    std::env::var_os("BROWSER_DEBUG").is_some()
}

/// Loads the saved engine, then keeps the lists (and the engine) up to date,
/// on a thread of its own.
pub fn start() {
    if !enabled() {
        return;
    }
    let dir = cache_dir();
    let _ = std::thread::Builder::new()
        .name("adblock".into())
        .spawn(move || keep_up_to_date(&dir));
}

fn keep_up_to_date(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let saved = dir.join("engine.dat");
    if let Some(engine) = load_engine(&saved) {
        install(engine);
    }
    loop {
        let downloaded = refresh_lists(dir);
        // Also rebuilds when a download landed but the engine wasn't saved.
        let lists_newer = LISTS
            .iter()
            .filter_map(|list| modified(&dir.join(list.file)))
            .max()
            .is_some_and(|newest| modified(&saved).is_none_or(|saved| newest > saved));
        if (engine().is_none() || downloaded || lists_newer)
            && let Some(engine) = build_engine(dir)
        {
            save_engine(&engine, &saved);
            install(engine);
        }
        std::thread::sleep(CHECK_EVERY);
    }
}

fn install(engine: Engine) {
    if let Ok(mut slot) = ENGINE.write() {
        *slot = Some(Arc::new(engine));
    }
}

/// `$XDG_CACHE_HOME/cllpse-browser/adblock`, or `~/.cache/cllpse-browser/adblock`.
fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::APP_ID)
        .join("adblock")
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Downloads the lists that are missing or expired. Returns whether any
/// was. A list that fails to download stays as it was, until the next try.
fn refresh_lists(dir: &Path) -> bool {
    let mut downloaded = false;
    for list in LISTS {
        let path = dir.join(list.file);
        let current = std::fs::read_to_string(&path).ok().is_some_and(|text| {
            modified(&path)
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age < expiry(&text))
        });
        if current {
            continue;
        }
        match download(list.url) {
            Ok(text) if text.lines().nth(10).is_some() => {
                let partial = path.with_extension("part");
                if std::fs::write(&partial, text).is_ok()
                    && std::fs::rename(&partial, &path).is_ok()
                {
                    downloaded = true;
                }
            }
            Ok(_) => eprintln!("adblock: {} came back (nearly) empty", list.url),
            Err(error) => eprintln!("adblock: couldn't download {}: {error}", list.url),
        }
    }
    downloaded
}

fn download(url: &str) -> Result<String, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    agent
        .get(url)
        .call()?
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_string()
}

/// How long a list stays current, from its `! Expires: 4 days` header.
fn expiry(list: &str) -> Duration {
    list.lines()
        .take(50)
        .find_map(|line| {
            let value = line.strip_prefix("! Expires:")?.trim();
            let mut words = value.split_whitespace();
            let count: u64 = words.next()?.parse().ok()?;
            let unit = match words.next()? {
                unit if unit.starts_with("hour") => 60 * 60,
                unit if unit.starts_with("day") => 24 * 60 * 60,
                _ => return None,
            };
            Some(Duration::from_secs(count * unit))
        })
        .filter(|expiry| !expiry.is_zero())
        .unwrap_or(DEFAULT_EXPIRY)
}

fn build_engine(dir: &Path) -> Option<Engine> {
    let started = Instant::now();
    let mut set = FilterSet::new(false);
    let mut lists = 0;
    for list in LISTS {
        if let Ok(text) = std::fs::read_to_string(dir.join(list.file)) {
            let options = ParseOptions {
                format: list.format,
                ..Default::default()
            };
            set.add_filter_list(text, options);
            lists += 1;
        }
    }
    if lists == 0 {
        return None;
    }
    let engine = Engine::new_with_filter_set(set);
    if debug() {
        eprintln!(
            "adblock: built the engine from {lists} lists in {:.1?}",
            started.elapsed()
        );
    }
    Some(engine)
}

fn load_engine(path: &Path) -> Option<Engine> {
    let bytes = std::fs::read(path).ok()?;
    let mut engine = Engine::default();
    // Fails for an engine saved by another version of adblock-rust; it's
    // then built again from the lists.
    engine.deserialize(&bytes).ok()?;
    Some(engine)
}

fn save_engine(engine: &Engine, path: &Path) {
    let partial = path.with_extension("part");
    if std::fs::write(&partial, engine.serialize()).is_ok() {
        let _ = std::fs::rename(&partial, path);
    }
}

fn string(value: &CefStringUserfree) -> String {
    CefString::from(value).to_string()
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// What to do with a request.
#[derive(Debug, PartialEq)]
enum Verdict {
    Allow,
    Block,
    /// Load this URL instead (tracking parameters removed).
    Rewrite(String),
}

/// `kind` is adblock-rust's name for the request type; `None` for a page
/// navigation, which is never blocked.
fn verdict(engine: &Engine, url: &str, source: &str, kind: Option<&str>, method: &str) -> Verdict {
    let Ok(check) = Check::new(url, source, kind.unwrap_or("document"), method) else {
        return Verdict::Allow;
    };
    let result = engine.check_network_request(&check);
    if kind.is_some() && result.should_block() {
        Verdict::Block
    } else if let Some(rewritten) = result.rewritten_url.filter(|rewritten| rewritten != url) {
        Verdict::Rewrite(rewritten)
    } else {
        Verdict::Allow
    }
}

/// adblock-rust's name for a CEF resource type; `None` for a page
/// navigation.
fn request_kind(kind: ResourceType) -> Option<&'static str> {
    Some(match kind {
        ResourceType::MAIN_FRAME | ResourceType::NAVIGATION_PRELOAD_MAIN_FRAME => return None,
        ResourceType::SUB_FRAME | ResourceType::NAVIGATION_PRELOAD_SUB_FRAME => "sub_frame",
        ResourceType::STYLESHEET => "stylesheet",
        ResourceType::SCRIPT
        | ResourceType::WORKER
        | ResourceType::SHARED_WORKER
        | ResourceType::SERVICE_WORKER => "script",
        ResourceType::IMAGE | ResourceType::FAVICON => "image",
        ResourceType::FONT_RESOURCE => "font",
        ResourceType::OBJECT | ResourceType::PLUGIN_RESOURCE => "object",
        ResourceType::MEDIA => "media",
        ResourceType::XHR => "xmlhttprequest",
        ResourceType::PING => "ping",
        ResourceType::CSP_REPORT => "csp_report",
        _ => "other",
    })
}

wrap_resource_request_handler! {
    struct BlockRequest;

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CANCEL
        }
    }
}

wrap_resource_request_handler! {
    struct RewriteRequest {
        url: String,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            if let Some(request) = request {
                request.set_url(Some(&self.url.as_str().into()));
            }
            ReturnValue::CONTINUE
        }
    }
}

// A page's request with tracking parameters: cancelled, and the page loaded
// again from the clean address.
wrap_resource_request_handler! {
    struct ReloadClean {
        url: String,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            match frame {
                // CEF takes the load to its UI thread.
                Some(frame) => {
                    frame.load_url(Some(&self.url.as_str().into()));
                    ReturnValue::CANCEL
                }
                None => ReturnValue::CONTINUE,
            }
        }
    }
}

wrap_request_context_handler! {
    struct RequestChecker;

    impl RequestContextHandler {
        // Called on CEF's IO thread, for every request.
        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            let request = request?;
            let engine = engine()?;
            let url = string(&request.url());
            if !is_web(&url) {
                return None;
            }
            let kind = request_kind(request.resource_type());
            // Requests count as from the tab's page (like Brave), else from
            // whoever made them (a service worker's site).
            let source = match kind {
                None => url.clone(),
                Some(_) => browser
                    .and_then(|browser| browser.main_frame())
                    .map(|frame| string(&frame.url()))
                    .filter(|url| is_web(url))
                    .or_else(|| request_initiator.map(|origin| origin.to_string()))
                    .unwrap_or_default(),
            };
            let method = string(&request.method()).to_ascii_lowercase();
            match verdict(&engine, &url, &source, kind, &method) {
                Verdict::Allow => None,
                Verdict::Block => Some(BlockRequest::new()),
                // Loading a page again would drop a form's data.
                Verdict::Rewrite(url) if kind.is_none() && method == "get" => {
                    Some(ReloadClean::new(url))
                }
                Verdict::Rewrite(url) => Some(RewriteRequest::new(url)),
            }
        }
    }
}

thread_local! {
    static CONTEXT: OnceCell<Option<RequestContext>> = const { OnceCell::new() };
}

/// The request context for tabs: the global one (same profile, cookies and
/// cache), with requests checked against the lists. `None` (use the global
/// one) when blocking is off. Call on CEF's UI thread.
pub fn request_context() -> Option<RequestContext> {
    if !enabled() {
        return None;
    }
    CONTEXT.with(|context| {
        context
            .get_or_init(|| {
                let mut global = request_context_get_global_context()?;
                let mut checker = RequestChecker::new();
                request_context_cef_create_context_shared(Some(&mut global), Some(&mut checker))
            })
            .clone()
    })
}

/// The script for a page (or frame) that starts loading: hides what the
/// lists name for it, and watches it for generic hiding rules. Takes
/// `(marker, frame, actions, generic, css)`.
const PAGE_SCRIPT: &str = r#"(marker, frame, actions, generic, css) => {
  const key = Symbol.for(marker);
  if (window[key]) return;
  const send = console.debug.bind(console);
  const style = document.createElement('style');
  style.textContent = css;
  const attach = () => {
    const parent = document.head || document.documentElement;
    if (parent && style.parentNode !== parent) parent.appendChild(style);
    return !!parent;
  };
  window[key] = { add(css) { style.textContent += css; attach(); } };
  const seen = new Set();
  let classes = [], ids = [];
  const collect = (el) => {
    if (el.id && !seen.has('#' + el.id)) { seen.add('#' + el.id); ids.push(el.id); }
    for (const name of el.classList || []) {
      if (!seen.has('.' + name)) { seen.add('.' + name); classes.push(name); }
    }
  };
  const scan = (root) => {
    collect(root);
    for (const el of root.querySelectorAll('[id],[class]')) collect(el);
  };
  const act = () => {
    for (const [selector, action, arg] of actions) {
      let found = [];
      try { found = document.querySelectorAll(selector); } catch (_) {}
      for (const el of found) {
        if (action === 'remove') el.remove();
        else if (action === 'remove-attr') el.removeAttribute(arg);
        else if (action === 'remove-class') el.classList.remove(arg);
      }
    }
  };
  let pending = false;
  const update = () => {
    pending = false;
    const attached = attach();
    if (actions.length) act();
    if (classes.length || ids.length) {
      send(marker + JSON.stringify({ frame, classes, ids }));
      classes = [];
      ids = [];
    }
    if (attached && !generic && !actions.length) observer.disconnect();
  };
  const observer = new MutationObserver((records) => {
    if (generic) {
      for (const record of records) {
        if (record.type === 'attributes') collect(record.target);
        else for (const node of record.addedNodes) if (node.nodeType === 1) scan(node);
      }
    }
    if (!pending) { pending = true; setTimeout(update, 50); }
  });
  observer.observe(document, generic
    ? { childList: true, subtree: true, attributes: true, attributeFilter: ['class', 'id'] }
    : { childList: true, subtree: true });
  if (generic && document.documentElement) scan(document.documentElement);
  update();
}"#;

/// A rule hiding what `selector` matches. One rule per selector: a selector
/// the browser doesn't understand (like uBlock Origin's `:has-text(...)`)
/// voids only its own rule. Selectors with braces are skipped: they'd
/// write rules of their own.
fn hide(selector: &str) -> String {
    if selector.contains(['{', '}']) {
        return String::new();
    }
    format!("{selector}{{display:none!important}}\n")
}

/// What to do on a page: CSS for what can be done in CSS, and the actions
/// (remove an element, an attribute or a class) the script has to do.
fn page_rules(resources: &UrlSpecificResources) -> (String, Vec<[String; 3]>) {
    let mut css: String = resources.hide_selectors.iter().map(|s| hide(s)).collect();
    let mut actions = Vec::new();
    for json in &resources.procedural_actions {
        let Ok(filter) = serde_json::from_str::<ProceduralOrActionFilter>(json) else {
            continue;
        };
        // Operators like `:upward()` need uBlock Origin's procedural engine;
        // plain selectors don't.
        let [CosmeticFilterOperator::CssSelector(selector)] = filter.selector.as_slice() else {
            continue;
        };
        let selector = selector.clone();
        match filter.action {
            None => css += &hide(&selector),
            Some(CosmeticFilterAction::Style(style)) => css += &format!("{selector}{{{style}}}\n"),
            Some(CosmeticFilterAction::Remove) => {
                actions.push([selector, "remove".into(), String::new()])
            }
            Some(CosmeticFilterAction::RemoveAttr(name)) => {
                actions.push([selector, "remove-attr".into(), name])
            }
            Some(CosmeticFilterAction::RemoveClass(name)) => {
                actions.push([selector, "remove-class".into(), name])
            }
        }
    }
    (css, actions)
}

fn json(value: impl serde::Serialize) -> String {
    serde_json::to_string(&value).unwrap_or_else(|_| "null".into())
}

/// Hides what the lists say to on the page `frame` started loading. Call
/// from `on_load_start`.
pub fn on_load_start(frame: &mut Frame) {
    let Some(engine) = engine() else {
        return;
    };
    let url = string(&frame.url());
    if !is_web(&url) {
        return;
    }
    let resources = engine.url_cosmetic_resources(&url);
    let (css, actions) = page_rules(&resources);
    if debug() {
        eprintln!(
            "adblock: {url}: {} hide selectors, {} actions, generic hiding {}",
            resources.hide_selectors.len(),
            actions.len(),
            !resources.generichide
        );
    }
    let generic = !resources.generichide;
    let mut script = resources.injected_script.clone();
    if !css.is_empty() || !actions.is_empty() || generic {
        script += &format!(
            "\n({PAGE_SCRIPT})({}, {}, {}, {generic}, {});\n",
            json(MARKER),
            json(string(&frame.identifier())),
            json(&actions),
            json(&css),
        );
    }
    if !script.is_empty() {
        frame.execute_java_script(Some(&script.as_str().into()), Some(&url.as_str().into()), 0);
    }
}

/// Answers the page script: hides the elements generic rules name, among
/// the classes and ids it reports. Returns whether `message` was the
/// script's (and so shouldn't be logged). Call from `on_console_message`.
pub fn on_console_message(browser: &mut Browser, message: &str) -> bool {
    let Some(report) = message.strip_prefix(MARKER) else {
        return false;
    };
    let (Some(engine), Ok(report)) = (engine(), serde_json::from_str::<serde_json::Value>(report))
    else {
        return true;
    };
    let names = |key: &str| {
        report[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    };
    let Some(frame) = report["frame"]
        .as_str()
        .and_then(|id| browser.frame_by_identifier(Some(&id.into())))
    else {
        return true;
    };
    let resources = engine.url_cosmetic_resources(&string(&frame.url()));
    if resources.generichide {
        return true;
    }
    let selectors =
        engine.hidden_class_id_selectors(names("classes"), names("ids"), &resources.exceptions);
    if !selectors.is_empty() {
        let css: String = selectors.iter().map(|s| hide(s)).collect();
        let script = format!("window[Symbol.for({})]?.add({})", json(MARKER), json(css));
        frame.execute_java_script(Some(&script.as_str().into()), None, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        Engine, FilterSet, ParseOptions, Verdict, build_engine, expiry, load_engine, page_rules,
        refresh_lists, save_engine, verdict,
    };
    use std::time::{Duration, Instant};

    fn engine(rules: &str) -> Engine {
        let mut set = FilterSet::new(false);
        set.add_filter_list(rules.into(), ParseOptions::default());
        Engine::new_with_filter_set(set)
    }

    #[test]
    fn reads_list_expiry() {
        let hours = "[Adblock Plus 2.0]\n! Title: x\n! Expires: 12 hours\n";
        assert_eq!(expiry(hours), Duration::from_secs(12 * 60 * 60));
        let days = "! Expires: 4 days (update frequency)\n";
        assert_eq!(expiry(days), Duration::from_secs(4 * 24 * 60 * 60));
        assert_eq!(expiry("! no header\n"), super::DEFAULT_EXPIRY);
    }

    #[test]
    fn blocks_requests_but_not_navigations() {
        let engine = engine("||ads.example^\n@@||ads.example/allowed.js\n");
        let page = "https://news.example/";
        let check = |url, kind| verdict(&engine, url, page, kind, "get");
        assert_eq!(
            check("https://ads.example/a.js", Some("script")),
            Verdict::Block
        );
        assert_eq!(
            check("https://ads.example/allowed.js", Some("script")),
            Verdict::Allow
        );
        assert_eq!(
            check("https://cdn.example/a.js", Some("script")),
            Verdict::Allow
        );
        assert_eq!(check("https://ads.example/", None), Verdict::Allow);
    }

    #[test]
    fn strips_tracking_parameters() {
        let engine = engine("*$removeparam=utm_source\n");
        let url = "https://news.example/story?id=1&utm_source=feed";
        assert_eq!(
            verdict(&engine, url, url, None, "get"),
            Verdict::Rewrite("https://news.example/story?id=1".into())
        );
    }

    #[test]
    fn turns_site_rules_into_css_and_actions() {
        let engine = engine(
            "news.example##.sponsored\n\
             news.example##.banner:style(height: 0)\n\
             news.example##.popup:remove()\n\
             news.example##.teaser:has-text(Advertisement)\n",
        );
        let resources = engine.url_cosmetic_resources("https://news.example/");
        let (css, actions) = page_rules(&resources);
        assert!(css.contains(".sponsored{display:none!important}"), "{css}");
        assert!(css.contains(".banner{height: 0}"), "{css}");
        assert_eq!(
            actions,
            [[".popup".to_string(), "remove".into(), String::new()]]
        );
        // Procedural selectors come as hide selectors: a rule of their own,
        // which the browser ignores.
        assert!(
            css.lines()
                .any(|rule| rule == ".teaser:has-text(Advertisement){display:none!important}"),
            "{css}"
        );
    }

    #[test]
    fn skips_selectors_that_would_write_rules() {
        let engine = engine("news.example##div}body{display:none\n");
        let resources = engine.url_cosmetic_resources("https://news.example/");
        let (css, _) = page_rules(&resources);
        assert!(!css.contains("body"), "{css}");
    }

    /// Downloads the real lists (needs the network):
    /// `cargo test --release adblock -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_lists_block_common_ads() {
        let dir = std::env::temp_dir().join(format!("browser-adblock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(refresh_lists(&dir));
        let started = Instant::now();
        let engine = build_engine(&dir).unwrap();
        let built = started.elapsed();
        let saved = dir.join("engine.dat");
        save_engine(&engine, &saved);
        let started = Instant::now();
        let engine = load_engine(&saved).unwrap();
        eprintln!(
            "built in {built:.1?}, loaded in {:.1?}, {} MB saved",
            started.elapsed(),
            std::fs::metadata(&saved).unwrap().len() / 1_000_000
        );
        let page = "https://www.theverge.com/";
        for url in [
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            "https://www.googletagmanager.com/gtm.js?id=GTM-1234",
            "https://static.criteo.net/js/ld/publishertag.js",
        ] {
            let verdict = verdict(&engine, url, page, Some("script"), "get");
            assert_eq!(verdict, Verdict::Block, "{url}");
        }
        let own = "https://www.theverge.com/_next/static/chunks/main.js";
        assert_eq!(
            verdict(&engine, own, page, Some("script"), "get"),
            Verdict::Allow
        );
        let resources = engine.url_cosmetic_resources(page);
        let (css, _) = page_rules(&resources);
        eprintln!(
            "{} hide selectors, {} kB of CSS for {page}",
            resources.hide_selectors.len(),
            css.len() / 1000
        );
        let generic = engine.hidden_class_id_selectors(
            ["ADBox", "story"],
            [] as [&str; 0],
            &resources.exceptions,
        );
        assert_eq!(generic, [".ADBox"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn finds_generic_rules_by_class() {
        let engine = engine("##.ad-banner\n");
        let resources = engine.url_cosmetic_resources("https://news.example/");
        assert!(!resources.generichide);
        let selectors = engine.hidden_class_id_selectors(
            ["ad-banner", "story"],
            [] as [&str; 0],
            &resources.exceptions,
        );
        assert_eq!(selectors, [".ad-banner"]);
    }
}
