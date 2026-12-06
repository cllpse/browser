//! What the smart search field suggests while typing, from history,
//! after Chromium's omnibox (its HistoryURL and HistoryQuick providers, and
//! the search provider's past searches):
//!
//! - The first row is what Enter does. Usually that's what was typed: a
//!   search, or the address if it looks like one. When what's typed starts a
//!   site's address, and that site was typed before or visited 4 times in
//!   the last 3 days, the field completes it inline (selected, so typing on
//!   replaces it) and the first row goes there. Right after a deletion
//!   nothing completes, so Backspace takes a completion away.
//! - Next are past searches that start with what's typed, then pages from
//!   history. Every word typed must start a word of a page's address or
//!   title (or, from 3 letters, appear anywhere in its host). Pages rank by
//!   where the words matched (the host's start counts most, then a word in
//!   the host, the title, the path) times their frecency: their latest 10
//!   visits, newer ones counting more, and typed visits 20 times as much.
//! - Google's result pages show as their searches, not as pages.
//! - At most [`MAX_ROWS`]. Matched words are bold; in searches, the part
//!   not typed is.

use crate::{library::Visited, pages};
use std::{collections::HashMap, ops::Range};
use url::Url;

pub const SEARCH_URL: &str = "https://www.google.com/search";

pub const MAX_ROWS: usize = 8;
/// Past searches shown at most, above pages.
const MAX_SEARCHES: usize = 3;
/// How much more a typed visit counts than a visit from a link.
const TYPED_WEIGHT: f32 = 20.;
/// Between a page's title and its address in a row.
pub const SEPARATOR: &str = " — ";

const DAY: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Goes to what was typed, as an address.
    Address,
    /// Searches for what was typed.
    Search,
    /// A page from history.
    Page,
    /// A search from history.
    PastSearch,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub kind: Kind,
    /// Where it goes.
    pub url: String,
    /// What the field shows while it's selected.
    pub fill: String,
    /// The row's text. From `dim_from` on it's dimmed: a page's address
    /// after its title, or "Google Search".
    pub text: String,
    pub dim_from: usize,
    /// The bold parts of `text`, in order, not overlapping.
    pub bold: Vec<Range<usize>>,
    /// The history entries Shift+Delete removes.
    pub removes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Suggestions {
    pub rows: Vec<Suggestion>,
    /// What the field adds after what was typed, for the first row.
    pub completion: String,
}

/// The suggestions for `text`, completed inline if `complete` (not right
/// after a deletion, nor with the cursor before the end).
pub fn suggest(text: &str, complete: bool, history: &[Visited], now: u64) -> Suggestions {
    let typed = text.trim_start();
    if typed.trim().is_empty() {
        return Suggestions::default();
    }
    let query = typed.trim_end();
    let pages: Vec<Page> = history
        .iter()
        .filter(|entry| search_terms(&entry.url).is_none())
        .map(|entry| Page::new(entry, now))
        .collect();

    // What Enter does without suggestions.
    let address = address(query);
    let search = Suggestion {
        kind: Kind::Search,
        url: search_url(query),
        fill: text.to_string(),
        text: format!("{query}{SEPARATOR}Google Search"),
        dim_from: query.len(),
        bold: Vec::new(),
        removes: Vec::new(),
    };

    let mut completion = String::new();
    let mut first = None;
    if complete && !typed.contains(char::is_whitespace) {
        if let Some((rest, row)) = inline(typed, &pages, now) {
            completion = rest;
            first = Some(Suggestion {
                fill: format!("{text}{completion}"),
                ..row
            });
        }
    }
    let first = first.unwrap_or_else(|| match &address {
        // An address in history shows as its page.
        Some(url) => match pages.iter().find(|page| same_page(&page.entry.url, url)) {
            Some(page) => Suggestion {
                fill: text.to_string(),
                ..page.row(&[], &[])
            },
            None => Suggestion {
                kind: Kind::Address,
                url: url.clone(),
                fill: text.to_string(),
                text: query.to_string(),
                dim_from: query.len(),
                bold: Vec::new(),
                removes: Vec::new(),
            },
        },
        None => search.clone(),
    });

    let mut rows = vec![first];
    if rows[0].kind != Kind::Search {
        rows.push(search);
    }
    rows.extend(past_searches(typed, history, now));
    let terms = terms(query);
    let mut matches: Vec<(f32, Suggestion)> = pages
        .iter()
        .filter(|page| !rows.iter().any(|row| same_page(&row.url, &page.entry.url)))
        .filter_map(|page| page.matching(&terms))
        .collect();
    matches.sort_by(|(a, a_row), (b, b_row)| {
        b.total_cmp(a).then(a_row.url.len().cmp(&b_row.url.len()))
    });
    rows.extend(matches.into_iter().map(|(_, row)| row));
    rows.truncate(MAX_ROWS);
    Suggestions { rows, completion }
}

/// A page in history, ready to match.
struct Page<'a> {
    entry: &'a Visited,
    /// The address as shown: no scheme, "www." or trailing slash on a site's
    /// root, and its lowercase, and where its host ends.
    shown: Folded,
    host_end: usize,
    title: Folded,
    frecency: f32,
}

impl<'a> Page<'a> {
    fn new(entry: &'a Visited, now: u64) -> Self {
        let shown = shown_url(&entry.url);
        let host_end = shown.find('/').unwrap_or(shown.len());
        Self {
            entry,
            shown: Folded::new(&shown),
            host_end,
            title: Folded::new(entry.title.trim()),
            frecency: frecency(entry, now),
        }
    }

    fn host(&self) -> &str {
        &self.shown.lower[..self.host_end]
    }

    /// The score and the row when every term matches.
    fn matching(&self, terms: &[String]) -> Option<(f32, Suggestion)> {
        if terms.is_empty() {
            return None;
        }
        let (mut url_bold, mut title_bold) = (Vec::new(), Vec::new());
        let mut topicality = 0.;
        for term in terms {
            let mut best: f32 = 0.;
            for (at, _) in self.shown.lower.match_indices(term.as_str()) {
                let word = word_start(&self.shown.lower, at);
                let score = if at == 0 {
                    1.
                } else if at < self.host_end && word {
                    0.7
                } else if at < self.host_end && term.chars().count() >= 3 {
                    0.3
                } else if word {
                    0.4
                } else {
                    continue;
                };
                best = best.max(score);
                url_bold.push(self.shown.original(at..at + term.len()));
            }
            for (at, _) in self.title.lower.match_indices(term.as_str()) {
                if word_start(&self.title.lower, at) {
                    best = best.max(0.6);
                    title_bold.push(self.title.original(at..at + term.len()));
                }
            }
            if best == 0. {
                return None;
            }
            topicality += best;
        }
        topicality /= terms.len() as f32;
        // A site's root page before its deeper ones.
        let root = if self.host_end == self.shown.text.len() { 1.1 } else { 1. };
        Some((topicality * self.frecency * root, self.row(&url_bold, &title_bold)))
    }

    /// The page's row, with `url_bold` and `title_bold` in bold.
    fn row(&self, url_bold: &[Range<usize>], title_bold: &[Range<usize>]) -> Suggestion {
        let shown = &self.shown.text;
        let title = &self.title.text;
        let (text, dim_from, bold) = if title.is_empty() || title == shown {
            (shown.clone(), shown.len(), merge(url_bold.to_vec()))
        } else {
            let offset = title.len() + SEPARATOR.len();
            let mut bold = title_bold.to_vec();
            bold.extend(url_bold.iter().map(|range| range.start + offset..range.end + offset));
            (format!("{title}{SEPARATOR}{shown}"), title.len(), merge(bold))
        };
        Suggestion {
            kind: Kind::Page,
            url: self.entry.url.clone(),
            fill: shown.clone(),
            text,
            dim_from,
            bold,
            removes: vec![self.entry.url.clone()],
        }
    }
}

/// The inline completion for `typed` (no whitespace), and its row: a site
/// whose host `typed` starts, or, once a path is typed, a page.
fn inline(typed: &str, pages: &[Page], now: u64) -> Option<(String, Suggestion)> {
    let lower = strip_prefixes(&typed.to_lowercase()).to_string();
    if lower.is_empty() {
        return None;
    }
    if !lower.contains('/') {
        // Sites, with their visits taken together.
        let mut sites: HashMap<&str, Site> = HashMap::new();
        for page in pages {
            let site = sites.entry(page.host()).or_default();
            site.typed += page.entry.typed;
            site.visits += page.entry.visits;
            site.last = site.last.max(page.entry.last);
            site.frecency += page.frecency;
            if page.host_end == page.shown.text.len() {
                site.root = Some(page);
            }
            if site.any.is_none_or(|any: &Page| any.frecency < page.frecency) {
                site.any = Some(page);
            }
        }
        let (host, site) = sites
            .into_iter()
            .filter(|(host, site)| host.starts_with(&lower) && site.promotable(now))
            .max_by(|(a_host, a), (b_host, b)| {
                a.frecency.total_cmp(&b.frecency).then(b_host.len().cmp(&a_host.len()))
            })?;
        let rest = host[lower.len()..].to_string();
        let row = match site.root {
            Some(root) => root.row(&[], &[]),
            // A site whose root wasn't visited: the root, as its pages' are.
            None => {
                let any = site.any?;
                let url = Url::parse(&any.entry.url).ok()?;
                let root = format!("{}://{}/", url.scheme(), url.host_str()?);
                Suggestion {
                    kind: Kind::Address,
                    url: root,
                    fill: String::new(),
                    text: host.to_string(),
                    dim_from: host.len(),
                    bold: Vec::new(),
                    removes: Vec::new(),
                }
            }
        };
        return Some((rest, row));
    }
    // A page whose address (with its trailing slash) starts with `typed`.
    let page = pages
        .iter()
        .filter(|page| {
            promotable(page.entry.typed, page.entry.visits, page.entry.last, now)
                && full_url(&page.entry.url).to_lowercase().starts_with(&lower)
        })
        .max_by(|a, b| {
            a.frecency
                .total_cmp(&b.frecency)
                .then(b.entry.url.len().cmp(&a.entry.url.len()))
        })?;
    let full = full_url(&page.entry.url);
    Some((full.get(lower.len()..)?.to_string(), page.row(&[], &[])))
}

#[derive(Default)]
struct Site<'a> {
    typed: u32,
    visits: u32,
    last: u64,
    frecency: f32,
    root: Option<&'a Page<'a>>,
    any: Option<&'a Page<'a>>,
}

impl Site<'_> {
    fn promotable(&self, now: u64) -> bool {
        promotable(self.typed, self.visits, self.last, now)
    }
}

/// Whether a site or page may complete inline: typed before, or visited 4
/// times and in the last 3 days (Chromium's rule).
fn promotable(typed: u32, visits: u32, last: u64, now: u64) -> bool {
    typed > 0 || (visits >= 4 && now.saturating_sub(last) < 3 * DAY)
}

/// Past searches starting with `typed`, most frecent first.
fn past_searches(typed: &str, history: &[Visited], now: u64) -> Vec<Suggestion> {
    let lower = typed.to_lowercase();
    // By their terms in lowercase: the terms as last searched, their
    // frecency together, their result pages.
    let mut searches: HashMap<String, (String, u64, f32, Vec<String>)> = HashMap::new();
    for entry in history {
        let Some(terms) = search_terms(&entry.url) else {
            continue;
        };
        let key = terms.to_lowercase();
        if !key.starts_with(&lower) || key == lower.trim_end() {
            continue;
        }
        let search = searches
            .entry(key)
            .or_insert_with(|| (terms.clone(), 0, 0., Vec::new()));
        if entry.last > search.1 {
            search.0 = terms;
            search.1 = entry.last;
        }
        search.2 += frecency(entry, now);
        search.3.push(entry.url.clone());
    }
    let mut searches: Vec<_> = searches.into_values().collect();
    searches.sort_by(|a, b| b.2.total_cmp(&a.2));
    searches
        .into_iter()
        .take(MAX_SEARCHES)
        .map(|(terms, _, _, urls)| {
            let folded = Folded::new(&terms);
            let typed_end = folded.original(0..lower.len().min(folded.lower.len())).end;
            Suggestion {
                kind: Kind::PastSearch,
                url: search_url(&terms),
                fill: terms.clone(),
                dim_from: terms.len(),
                bold: (typed_end < terms.len())
                    .then(|| typed_end..terms.len())
                    .into_iter()
                    .collect(),
                text: terms,
                removes: urls,
            }
        })
        .collect()
}

/// How often and how lately a page was visited.
fn frecency(entry: &Visited, now: u64) -> f32 {
    let visits = entry.visits.max(1) as f32;
    let typed = (entry.typed as f32).min(visits);
    let weight = (visits - typed + TYPED_WEIGHT * typed) / visits;
    let times = if entry.recent.is_empty() {
        std::slice::from_ref(&entry.last)
    } else {
        entry.recent.as_slice()
    };
    let recency =
        times.iter().map(|&time| recency(now.saturating_sub(time))).sum::<f32>() / times.len() as f32;
    // Visits beyond the latest ones count too, less and less.
    recency * weight * (1. + visits).ln()
}

/// How much a visit `age` ago counts (in buckets, as Chromium's).
fn recency(age: u64) -> f32 {
    match age / DAY {
        0..4 => 100.,
        4..8 => 70.,
        8..16 => 50.,
        16..32 => 30.,
        32..90 => 15.,
        _ => 5.,
    }
}

/// The words typed, lowercase, without a scheme or "www.".
fn terms(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split_whitespace()
        .map(|term| strip_prefixes(term).to_string())
        .filter(|term| !term.is_empty())
        .collect()
}

fn strip_prefixes(text: &str) -> &str {
    let text = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .unwrap_or(text);
    text.strip_prefix("www.").unwrap_or(text)
}

/// `url` without its scheme or "www.".
fn full_url(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.strip_prefix("www.").unwrap_or(rest)
}

/// `url` as shown: also without the slash of a site's root.
fn shown_url(url: &str) -> String {
    let full = full_url(url);
    match full.strip_suffix('/') {
        Some(host) if !host.contains('/') => host.to_string(),
        _ => full.to_string(),
    }
}

fn same_page(a: &str, b: &str) -> bool {
    shown_url(a) == shown_url(b)
}

fn word_start(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_none_or(|before| !before.is_alphanumeric())
}

/// Sorts `ranges` and joins those that touch.
fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Text and its lowercase, mapping offsets in one to the other.
struct Folded {
    text: String,
    lower: String,
    /// For each byte of `lower`, the offset of its character in `text`.
    offsets: Vec<usize>,
}

impl Folded {
    fn new(text: &str) -> Self {
        let mut lower = String::with_capacity(text.len());
        let mut offsets = Vec::with_capacity(text.len() + 1);
        for (at, ch) in text.char_indices() {
            for ch in ch.to_lowercase() {
                let before = lower.len();
                lower.push(ch);
                offsets.resize(offsets.len() + lower.len() - before, at);
            }
        }
        offsets.push(text.len());
        Self {
            text: text.to_string(),
            lower,
            offsets,
        }
    }

    /// The range of `text` that `range` of `lower` came from.
    fn original(&self, range: Range<usize>) -> Range<usize> {
        self.offsets[range.start]..self.offsets[range.end]
    }
}

/// The address `text` stands for, if it looks like one.
pub fn address(text: &str) -> Option<String> {
    let text = text.trim();
    if let Ok(url) = Url::parse(text)
        && matches!(
            url.scheme(),
            "http" | "https" | "file" | "about" | "chrome" | "data" | pages::SCHEME
        )
    {
        return Some(url.into());
    }
    if text.contains(char::is_whitespace) {
        return None;
    }
    let localhost = text.starts_with("localhost");
    let scheme = if localhost { "http" } else { "https" };
    if !(text.contains('.') || localhost) {
        return None;
    }
    Url::parse(&format!("{scheme}://{text}")).ok().map(Into::into)
}

/// Where Enter takes `text`: its address, or a search for it.
pub fn to_url(text: &str) -> String {
    address(text).unwrap_or_else(|| search_url(text.trim()))
}

/// Ctrl+Enter's: a single word as a .com site, as in Chromium.
pub fn to_com_url(text: &str) -> String {
    let word = text.trim();
    if !word.is_empty() && !word.contains(|ch: char| ch.is_whitespace() || ".:/".contains(ch)) {
        return format!("https://www.{word}.com/");
    }
    to_url(text)
}

/// A search for `text`.
pub fn search_url(text: &str) -> String {
    let mut url = Url::parse(SEARCH_URL).expect("valid search URL");
    url.query_pairs_mut().append_pair("q", text);
    url.into()
}

/// The terms of a Google search's result page.
pub fn search_terms(url: &str) -> Option<String> {
    if !url.contains("/search?") {
        return None;
    }
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    if !host.starts_with("google.") || url.path() != "/search" {
        return None;
    }
    let (_, terms) = url.query_pairs().find(|(key, _)| key == "q")?;
    let terms = terms.trim();
    (!terms.is_empty()).then(|| terms.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn visited(url: &str, title: &str, visits: u32, typed: u32, days_ago: u64) -> Visited {
        let last = NOW - days_ago * DAY;
        Visited {
            url: url.into(),
            title: title.into(),
            first: last,
            last,
            visits,
            typed,
            recent: vec![last; visits.min(10) as usize],
        }
    }

    fn urls(suggestions: &Suggestions) -> Vec<&str> {
        suggestions.rows.iter().map(|row| row.url.as_str()).collect()
    }

    #[test]
    fn interprets_what_is_typed() {
        assert_eq!(to_url("example.com"), "https://example.com/");
        assert_eq!(to_url("localhost:3000"), "http://localhost:3000/");
        assert_eq!(
            to_url("rust & gpui"),
            "https://www.google.com/search?q=rust+%26+gpui"
        );
        assert_eq!(to_com_url("github"), "https://www.github.com/");
        assert_eq!(to_com_url("example.org"), "https://example.org/");
        assert_eq!(
            search_terms("https://www.google.com/search?q=rust+gpui&sca_esv=1").as_deref(),
            Some("rust gpui")
        );
        assert_eq!(search_terms("https://example.com/search?q=x"), None);
    }

    #[test]
    fn completes_typed_sites_to_their_root() {
        let history = [
            visited("https://github.com/rust-lang/rust", "rust-lang/rust", 3, 0, 1),
            visited("https://github.com/", "GitHub", 2, 1, 1),
            visited("https://www.gitlab.com/", "GitLab", 1, 0, 1),
        ];
        let suggestions = suggest("Git", true, &history, NOW);
        assert_eq!(suggestions.completion, "hub.com");
        assert_eq!(suggestions.rows[0].url, "https://github.com/");
        assert_eq!(suggestions.rows[0].fill, "Github.com");
        // Then the search, then the other pages.
        assert_eq!(suggestions.rows[1].kind, Kind::Search);
        assert_eq!(
            urls(&suggestions)[2..],
            ["https://github.com/rust-lang/rust", "https://www.gitlab.com/"]
        );
        // Not right after a deletion.
        let deleted = suggest("git", false, &history, NOW);
        assert_eq!(deleted.completion, "");
        assert_eq!(deleted.rows[0].kind, Kind::Search);
    }

    #[test]
    fn completes_only_sites_typed_or_visited_often_lately() {
        let seldom = [visited("https://example.com/", "Example", 3, 0, 0)];
        assert_eq!(suggest("exa", true, &seldom, NOW).completion, "");
        let often = [visited("https://example.com/a", "Example", 4, 0, 1)];
        let suggestions = suggest("exa", true, &often, NOW);
        assert_eq!(suggestions.completion, "mple.com");
        // The site's root, though only a page on it was visited.
        assert_eq!(suggestions.rows[0].url, "https://example.com/");
        let long_ago = [visited("https://example.com/", "Example", 9, 0, 5)];
        assert_eq!(suggest("exa", true, &long_ago, NOW).completion, "");
    }

    #[test]
    fn completes_paths() {
        let history = [visited("https://github.com/rust-lang/rust", "Rust", 2, 1, 0)];
        let suggestions = suggest("github.com/rust-lang/r", true, &history, NOW);
        assert_eq!(suggestions.completion, "ust");
        assert_eq!(suggestions.rows[0].url, "https://github.com/rust-lang/rust");
    }

    #[test]
    fn matches_words_and_ranks_by_frecency() {
        let history = [
            visited("https://docs.rs/gpui", "gpui - Rust", 1, 0, 100),
            visited("https://zed.dev/blog/gpui", "Zed's GPUI framework", 30, 0, 1),
            // Inside a word of a title doesn't count.
            visited("https://example.com/", "Mygpui", 50, 5, 0),
        ];
        let suggestions = suggest("gpui", true, &history, NOW);
        assert_eq!(
            urls(&suggestions)[1..],
            ["https://zed.dev/blog/gpui", "https://docs.rs/gpui"]
        );
        let zed = &suggestions.rows[1];
        assert_eq!(zed.text, "Zed's GPUI framework — zed.dev/blog/gpui");
        let bold: Vec<&str> = zed.bold.iter().map(|range| &zed.text[range.clone()]).collect();
        assert_eq!(bold, ["GPUI", "gpui"]);
        // Every word must match.
        assert_eq!(suggest("gpui blog", true, &history, NOW).rows.len(), 2);
    }

    #[test]
    fn shows_past_searches_not_their_pages() {
        let history = [
            visited("https://www.google.com/search?q=rust+gpui", "rust gpui - Google Search", 2, 2, 0),
            visited("https://www.google.com/search?q=Rust+Borrow&ei=1", "", 1, 1, 0),
            visited("https://www.rust-lang.org/", "Rust", 1, 0, 0),
        ];
        let suggestions = suggest("rust", true, &history, NOW);
        let kinds: Vec<Kind> = suggestions.rows.iter().map(|row| row.kind).collect();
        assert_eq!(kinds, [Kind::Search, Kind::PastSearch, Kind::PastSearch, Kind::Page]);
        let past = &suggestions.rows[1];
        assert_eq!((past.text.as_str(), &past.text[past.bold[0].clone()]), ("rust gpui", " gpui"));
        assert_eq!(past.url, search_url("rust gpui"));
    }

    #[test]
    fn shows_a_typed_address_in_history_as_its_page() {
        let history = [visited("https://example.com/", "Example Domain", 1, 0, 0)];
        let suggestions = suggest("example.com", false, &history, NOW);
        assert_eq!(suggestions.rows[0].kind, Kind::Page);
        assert_eq!(suggestions.rows[0].text, "Example Domain — example.com");
        assert_eq!(suggestions.rows.len(), 2);
    }
}
