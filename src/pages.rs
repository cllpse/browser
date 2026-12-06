//! The browser's own pages, at browser://history and browser://bookmarks:
//! tables of what `library.rs` keeps, whose rows can be selected (several
//! at once), opened and deleted.
//!
//! A page deletes rows by posting to its own `delete` address, with the
//! URLs as `url` parameters; only the page itself may (the request must
//! come from a frame showing it). Rows open with `window.open`, which the
//! browser turns into tabs.

use crate::library::{self, Library};
use cef::{wrapper::stream_resource_handler::StreamResourceHandler, *};
use std::{fmt::Write as _, sync::Mutex};

pub const SCHEME: &str = "browser";
pub const HISTORY_URL: &str = "browser://history/";
pub const BOOKMARKS_URL: &str = "browser://bookmarks/";

/// The pages' font: the toolbar's family and text size.
static FONT: Mutex<Option<(String, f32)>> = Mutex::new(None);

/// Sets the pages' font to the toolbar's: the system's UI font, at the tabs'
/// text size. Like every page, they're zoomed to 150% from there.
pub fn set_font(family: &str, size: gpui_kit::Pixels) {
    // A family name goes in quotes in the page's CSS.
    let family = family.chars().filter(|c| !"\\\"'<>{};".contains(*c)).collect();
    *FONT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some((family, size / gpui_kit::px(1.)));
}

/// The pages' root font: the toolbar's, or else the system's UI font.
fn font_css() -> String {
    match &*FONT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) {
        Some((family, size)) => format!(r#"{size}px "{family}", system-ui, sans-serif"#),
        None => "14px system-ui, sans-serif".into(),
    }
}

/// Registers the scheme, in every process (see `App::on_register_custom_schemes`).
pub fn register_scheme(registrar: &mut SchemeRegistrar) {
    // Standard, so each page (host) is its own origin; secure, like https;
    // fetch-enabled, so a page can post its deletions.
    let options = sys::cef_scheme_options_t::CEF_SCHEME_OPTION_STANDARD as i32
        | sys::cef_scheme_options_t::CEF_SCHEME_OPTION_SECURE as i32
        | sys::cef_scheme_options_t::CEF_SCHEME_OPTION_FETCH_ENABLED as i32;
    registrar.add_custom_scheme(Some(&SCHEME.into()), options);
}

/// Serves the pages. Call once CEF is initialized.
pub fn register_handlers() {
    let mut factory = PageFactory::new();
    register_scheme_handler_factory(Some(&SCHEME.into()), None, Some(&mut factory));
}

wrap_scheme_handler_factory! {
    struct PageFactory;

    impl SchemeHandlerFactory {
        // Called on CEF's IO thread.
        fn create(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            let request = request?;
            let url = url::Url::parse(&CefString::from(&request.url()).to_string()).ok()?;
            let method = CefString::from(&request.method()).to_string();
            let from = frame.map(|frame| CefString::from(&frame.url()).to_string());
            let page = url.host_str().unwrap_or_default().to_string();
            let body = match (page.as_str(), url.path()) {
                ("history", "/") => history_page(&library::lock()),
                ("bookmarks", "/") => bookmarks_page(&library::lock()),
                ("history" | "bookmarks", "/delete")
                    if method == "POST"
                        && from.as_ref().is_some_and(|from| from.starts_with(&format!("{SCHEME}://{page}/"))) =>
                {
                    let urls: Vec<String> = url
                        .query_pairs()
                        .filter(|(key, _)| key == "url")
                        .map(|(_, value)| value.into_owned())
                        .collect();
                    let mut library = library::lock();
                    if page == "history" {
                        library.remove_history(&urls);
                    } else {
                        library.remove_bookmarks(&urls);
                    }
                    "ok".to_string()
                }
                _ => page_html("Not found", r#"<p class="empty">There's no such page.</p>"#, None),
            };
            let mut bytes = body.into_bytes();
            let stream = stream_reader_create_for_data(bytes.as_mut_ptr(), bytes.len())?;
            Some(StreamResourceHandler::new_with_stream("text/html".into(), stream))
        }
    }
}

/// A column: its heading, and whether it holds numbers (aligned right).
type Column = (&'static str, bool);

const HISTORY_COLUMNS: &[Column] = &[
    ("Title", false),
    ("Address", false),
    ("Site", false),
    ("Visits", true),
    ("First visited", false),
    ("Last visited", false),
];

const BOOKMARK_COLUMNS: &[Column] = &[
    ("Title", false),
    ("Address", false),
    ("Site", false),
    ("Added", false),
    ("Last visited", false),
    ("Visits", true),
];

/// A cell's content.
enum Cell<'a> {
    /// The page's title, linking to it.
    Title(&'a str, &'a str),
    Text(&'a str),
    Number(u32),
    /// A time, in milliseconds since the Unix epoch, shown in the reader's
    /// locale by the page's script.
    Time(Option<u64>),
}

fn history_page(library: &Library) -> String {
    let rows: Vec<_> = library
        .history
        .iter()
        .rev()
        .map(|entry| {
            (
                entry.url.as_str(),
                vec![
                    Cell::Title(&entry.title, &entry.url),
                    Cell::Text(&entry.url),
                    Cell::Text(site(&entry.url)),
                    Cell::Number(entry.visits),
                    Cell::Time(Some(entry.first)),
                    Cell::Time(Some(entry.last)),
                ],
            )
        })
        .collect();
    let table = table(HISTORY_COLUMNS, &rows, "No history yet.");
    page_html("History", &table, Some(ACTIONS))
}

fn bookmarks_page(library: &Library) -> String {
    let rows: Vec<_> = library
        .bookmarks
        .iter()
        .rev()
        .map(|bookmark| {
            let visited = library.visited(&bookmark.url);
            (
                bookmark.url.as_str(),
                vec![
                    Cell::Title(&bookmark.title, &bookmark.url),
                    Cell::Text(&bookmark.url),
                    Cell::Text(site(&bookmark.url)),
                    Cell::Time(Some(bookmark.added)),
                    Cell::Time(visited.map(|entry| entry.last)),
                    visited.map_or(Cell::Text(""), |entry| Cell::Number(entry.visits)),
                ],
            )
        })
        .collect();
    let table = table(BOOKMARK_COLUMNS, &rows, "No bookmarks yet.");
    page_html("Bookmarks", &table, Some(ACTIONS))
}

/// The host of `url`, without a leading "www.".
fn site(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host)
}

fn table(columns: &[Column], rows: &[(&str, Vec<Cell>)], empty: &str) -> String {
    let mut html = String::from(
        r#"<table><thead><tr><th class="pick"><input type="checkbox" id="all" aria-label="Select all"></th>"#,
    );
    for (heading, number) in columns {
        let class = if *number { r#" class="number""# } else { "" };
        let _ = write!(html, "<th{class}>{}</th>", escape(heading));
    }
    html.push_str("</tr></thead><tbody>");
    for (url, cells) in rows {
        let _ = write!(
            html,
            r#"<tr data-url="{}"><td class="pick"><input type="checkbox" aria-label="Select"></td>"#,
            escape(url)
        );
        for cell in cells {
            match cell {
                Cell::Title(title, url) => {
                    let title = if title.is_empty() { url } else { title };
                    let _ = write!(
                        html,
                        r#"<td class="text"><a href="{}">{}</a></td>"#,
                        escape(url),
                        escape(title)
                    );
                }
                Cell::Text(text) => {
                    let _ = write!(html, r#"<td class="text">{}</td>"#, escape(text));
                }
                Cell::Number(number) => {
                    let _ = write!(html, r#"<td class="number">{number}</td>"#);
                }
                Cell::Time(Some(ms)) => {
                    let _ = write!(html, r#"<td data-ms="{ms}"></td>"#);
                }
                Cell::Time(None) => html.push_str("<td></td>"),
            }
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table>");
    if rows.is_empty() {
        let _ = write!(html, r#"<p class="empty">{}</p>"#, escape(empty));
    }
    html
}

/// A page titled `title`, with `content`. A table's page has `actions`, its
/// script, and the buttons it uses.
fn page_html(title: &str, content: &str, actions: Option<&str>) -> String {
    let title = escape(title);
    let font = font_css();
    let (buttons, script) = match actions {
        Some(script) => (BUTTONS, script),
        None => ("", ""),
    };
    format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><title>{title}</title>
<style>:root {{ font: {font}; }}{STYLE}</style></head>
<body>
<header><h1>{title}</h1>{buttons}</header>
{content}
<script>{script}</script>
</body></html>"#
    )
}

const STYLE: &str = r#"
:root { color-scheme: light dark; }
body { margin: 0; }
header { display: flex; align-items: center; gap: 8px; padding: 16px; }
h1 { font-size: 1.4em; font-weight: 600; margin: 0 auto 0 0; }
#count { opacity: 0.7; margin-right: 8px; }
button, input { font: inherit; }
button { padding: 4px 12px; }
table { border-collapse: collapse; width: 100%; }
th, td { text-align: left; padding: 6px 12px; border-bottom: 1px solid #8883; white-space: nowrap; }
thead th { position: sticky; top: 0; background: Canvas; font-weight: 600; border-bottom-color: #8886; }
td.text { max-width: 30vw; overflow: hidden; text-overflow: ellipsis; }
.number { text-align: right; }
.pick { width: 1px; padding-right: 0; }
tbody tr { cursor: default; }
tbody tr:hover { background: #8881; }
tbody tr.selected { background: #3d7eff2e; }
a { color: inherit; }
.empty { padding: 0 16px; opacity: 0.7; }
"#;

const BUTTONS: &str = r#"<span id="count"></span><button id="open" disabled>Open</button><button id="delete" disabled>Delete</button>"#;

/// Selecting rows (click, Shift+click for a range, or the checkboxes), and
/// opening or deleting the selected ones (the buttons, Enter, Delete).
const ACTIONS: &str = r#"
const rows = [...document.querySelectorAll('tbody tr')];
const boxes = rows.map(row => row.querySelector('input'));
const all = document.getElementById('all');
const count = document.getElementById('count');
const open = document.getElementById('open');
const remove = document.getElementById('delete');
let anchor = null;
for (const cell of document.querySelectorAll('[data-ms]')) {
  cell.textContent = new Date(Number(cell.dataset.ms)).toLocaleString();
}
const selected = () => rows.filter((row, i) => boxes[i].checked).map(row => row.dataset.url);
function update() {
  const n = selected().length;
  rows.forEach((row, i) => row.classList.toggle('selected', boxes[i].checked));
  all.checked = n > 0 && n === rows.length;
  all.indeterminate = n > 0 && n < rows.length;
  all.disabled = rows.length === 0;
  count.textContent = n ? `${n} of ${rows.length} selected` : `${rows.length} in all`;
  open.disabled = remove.disabled = n === 0;
}
rows.forEach((row, i) => {
  row.addEventListener('mousedown', event => { if (event.shiftKey) event.preventDefault(); });
  row.addEventListener('click', event => {
    if (event.target.closest('a')) return;
    if (event.target !== boxes[i]) boxes[i].checked = !boxes[i].checked;
    if (event.shiftKey && anchor !== null) {
      const [from, to] = anchor < i ? [anchor, i] : [i, anchor];
      for (let j = from; j <= to; j++) boxes[j].checked = boxes[i].checked;
    }
    anchor = i;
    update();
  });
});
all.addEventListener('change', () => { boxes.forEach(box => box.checked = all.checked); update(); });
open.addEventListener('click', () => selected().forEach(url => window.open(url, '_blank')));
remove.addEventListener('click', async () => {
  const query = new URLSearchParams(selected().map(url => ['url', url]));
  await fetch('delete?' + query, { method: 'POST' });
  location.reload();
});
document.addEventListener('keydown', event => {
  if (event.target.closest('input:not([type=checkbox]), textarea')) return;
  if (event.key === 'Delete' && !remove.disabled) remove.click();
  if (event.key === 'Enter' && !open.disabled) open.click();
});
update();
"#;

/// `text` for HTML text and attribute values.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_page_text() {
        assert_eq!(escape(r#"<a href="x">Tom & 'Jerry'</a>"#), "&lt;a href=&quot;x&quot;&gt;Tom &amp; &#39;Jerry&#39;&lt;/a&gt;");
    }

    #[test]
    fn names_sites() {
        assert_eq!(site("https://www.example.com/a?b"), "example.com");
        assert_eq!(site("http://localhost:3000"), "localhost:3000");
    }

    #[test]
    fn lists_history_newest_first() {
        let mut library = Library::in_memory();
        library.visit("https://a.example/", "A <1>", false);
        library.visit("https://b.example/", "B", false);
        let page = history_page(&library);
        assert!(page.find("b.example").unwrap() < page.find("a.example").unwrap());
        assert!(page.contains("A &lt;1&gt;"));
        assert!(page.contains("<th>Last visited</th>"));
    }
}
