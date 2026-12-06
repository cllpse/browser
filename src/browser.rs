//! The browser window, modelled on Safari's "Compact Mode" (see README.md):
//! one toolbar row with back/forward/reload, the tabs, and new tab,
//! bookmarks and history (see `toolbar.rs`; colors and font follow the
//! desktop's theme, see `theme.rs`). The active tab is
//! the smart search field: it shows the page's title, and its URL while
//! focused. Activating a tab focuses it with the URL selected. Inactive tabs
//! share the room equally, shrinking as more are opened, down to their
//! favicons (see `tab_widths.rs`). Tabs can be dragged into another order. Each tab owns a `WebView`; only the active one is
//! shown.
//!
//! `BrowserWindow` is the window's root: the toolbar above the active page.
//! The toolbar (`Browser`, which also owns the tabs) is a cached view, so the
//! page's frames (up to the display's refresh rate) don't rebuild it.

use crate::{
    cef_app,
    fades::Fades,
    library, pages,
    theme::Look,
    toolbar::{self, Icon, icon, icon_button, pill},
    menu::ContextMenu,
    suggest::{self, Kind, Suggestions, search_url, to_url},
    tab_widths::{self, Target},
    webview::{RightClick, WebView, WebViewEvent},
};
use gpui_kit::{
    component::{
        Icon as KitIcon, IconName,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{
    cell::Cell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

/// Between the tabs' pill and its tabs: as between the other pills and
/// their buttons, so tabs are as tall as the buttons.
pub(crate) const TAB_INSET: f32 = toolbar::PILL_PADDING;

/// The active tab's focus ring, around it in the inset.
const RING_WIDTH: f32 = 2.;

/// A tab's height, and the radius that rounds its ends.
pub(crate) const TAB_HEIGHT: f32 = toolbar::PILL_HEIGHT - 2. * TAB_INSET;
pub(crate) const TAB_RADIUS: f32 = TAB_HEIGHT / 2.;

/// Before a tab's favicon slot, and after the active tab's bookmark toggle,
/// so both sit as far from the tab's ends.
pub(crate) const TAB_PADDING: f32 = 10.;

/// Between tabs. A separator between inactive tabs is drawn in it, in the
/// middle; beside the active tab, its ring takes part of it.
const TAB_GAP: f32 = 8.;

/// The line between two inactive tabs.
const SEPARATOR_WIDTH: f32 = 2.;
const SEPARATOR_HEIGHT: f32 = 22.;

/// Between the window's edges and the pills, and between pills.
const TOOLBAR_PADDING: f32 = 10.;
const PILL_GAP: f32 = 20.;

/// How many closed tabs can be reopened.
const CLOSED_TABS_KEPT: usize = 25;

/// A search's text, as the page's context menu shows it.
const SEARCH_LABEL_CHARS: usize = 30;

/// Opened when the browser starts without a URL.
const HOME_URL: &str = "https://www.google.com/";

/// The key of the active tab's hover controls' fade: its id with this bit.
const ACTIVE_CONTROLS: u64 = 1 << 63;

/// How long CEF's heavy work waits after an animated frame (see
/// `cef_app::hold_pump`): until shortly after the animation's last frame.
const HOLD_AFTER_FRAME: Duration = Duration::from_millis(40);

/// The suggestions' widest and narrowest, their corners, and their rows'.
const SUGGESTIONS_MAX_WIDTH: f32 = 1000.;
const SUGGESTIONS_MIN_WIDTH: f32 = 600.;
const SUGGESTIONS_RADIUS: f32 = 12.;
const SUGGESTION_RADIUS: f32 = SUGGESTIONS_RADIUS - TAB_INSET;

actions!(
    browser,
    [
        NewTab,
        CloseTab,
        FocusAddress,
        Reload,
        GoBack,
        GoForward,
        NextTab,
        PreviousTab,
        MoveTabLeft,
        MoveTabRight,
        ToggleBookmark,
        ToggleFullscreen,
        ReopenTab,
        ResetZoom
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-shift-t", ReopenTab, None),
        KeyBinding::new("ctrl-l", FocusAddress, None),
        KeyBinding::new("ctrl-r", Reload, None),
        KeyBinding::new("f5", Reload, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-shift-pageup", MoveTabLeft, None),
        KeyBinding::new("ctrl-shift-pagedown", MoveTabRight, None),
        KeyBinding::new("ctrl-d", ToggleBookmark, None),
        KeyBinding::new("f11", ToggleFullscreen, None),
        KeyBinding::new("ctrl-0", ResetZoom, None),
    ]);
    // `BROWSER_DEBUG_KEYS=1`: prints the shortcuts the window receives, as
    // they arrive, and what they did. Only keys with Ctrl, Alt or Super, so
    // typed text (passwords) is never printed.
    if std::env::var_os("BROWSER_DEBUG_KEYS").is_some() {
        cx.observe_keystrokes(|event, _, _| {
            let keystroke = &event.keystroke;
            let modifiers = &keystroke.modifiers;
            if modifiers.control || modifiers.alt || modifiers.platform {
                eprintln!(
                    "keys: key {:?}, char {:?}, {:?} -> {}",
                    keystroke.key,
                    keystroke.key_char,
                    modifiers,
                    event.action.as_ref().map_or("no action", |action| action.name()),
                );
            }
        })
        .detach();
    }
}

struct Tab {
    /// Stays the same while the tab moves around.
    id: u64,
    /// `None` until the tab first navigates: a new tab has no browser.
    view: Option<Entity<WebView>>,
    /// The tab a link was opened from in this one, while next to it.
    opener: Option<u64>,
    /// The page last recorded in history for this tab.
    visited: Option<String>,
    /// Whether the tab's next page came from the smart search field, which
    /// history counts as typed.
    typed: bool,
    _subscription: Option<Subscription>,
}

impl Tab {
    fn title(&self, cx: &App) -> String {
        let Some(view) = &self.view else {
            return "New Tab".into();
        };
        let view = view.read(cx);
        let title = view.title();
        if !title.trim().is_empty() && !title.starts_with("http") {
            return title;
        }
        Url::parse(&view.url())
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or(title)
    }
}

pub struct BrowserWindow {
    browser: Entity<Browser>,
    _observe: Subscription,
}

impl BrowserWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let browser = cx.new(|cx| Browser::new(window, cx));
        // The active tab may have changed.
        let observe = cx.observe(&browser, |_, _, cx| cx.notify());
        Self {
            browser,
            _observe: observe,
        }
    }
}

/// An action handler that runs `f` on the browser.
fn forward<A: Action>(
    browser: &Entity<Browser>,
    f: fn(&mut Browser, &mut Window, &mut Context<Browser>),
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let browser = browser.downgrade();
    move |_, window, cx| {
        let _ = browser.update(cx, |browser, cx| f(browser, window, cx));
    }
}

impl Render for BrowserWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let browser = &self.browser;
        let bar = cx.global::<Look>().bar;
        let suggestions = browser.update(cx, |browser, cx| browser.render_suggestions(window, cx));
        let page = browser.read(cx).active_view().cloned();
        let context_menu = browser
            .read(cx)
            .context_menu
            .as_ref()
            .map(|shown| (shown.position, shown.menu.clone()));
        v_flex()
            .size_full()
            .on_action(forward::<NewTab>(browser, |b, window, cx| {
                b.open_tab(None, window, cx)
            }))
            .on_action(forward::<CloseTab>(browser, |b, window, cx| {
                b.close_tab(b.active, window, cx)
            }))
            .on_action(forward::<ReopenTab>(browser, Browser::reopen_tab))
            .on_action(forward::<FocusAddress>(browser, Browser::focus_address))
            .on_action(forward::<Reload>(browser, |b, _, cx| {
                b.with_active_view(cx, WebView::reload)
            }))
            .on_action(forward::<GoBack>(browser, |b, _, cx| {
                b.with_active_view(cx, WebView::go_back)
            }))
            .on_action(forward::<GoForward>(browser, |b, _, cx| {
                b.with_active_view(cx, WebView::go_forward)
            }))
            .on_action(forward::<ResetZoom>(browser, |b, _, cx| {
                b.with_active_view(cx, WebView::reset_zoom)
            }))
            .on_action(forward::<NextTab>(browser, |b, window, cx| {
                let next = (b.active + 1) % b.tabs.len().max(1);
                b.activate(next, window, cx)
            }))
            .on_action(forward::<PreviousTab>(browser, |b, window, cx| {
                let len = b.tabs.len().max(1);
                b.activate((b.active + len - 1) % len, window, cx)
            }))
            .on_action(forward::<MoveTabLeft>(browser, |b, _, cx| {
                if b.active > 0 {
                    b.move_tab(b.active, b.active - 1, cx)
                }
            }))
            .on_action(forward::<MoveTabRight>(browser, |b, _, cx| {
                b.move_tab(b.active, b.active + 1, cx)
            }))
            .on_action(forward::<ToggleBookmark>(browser, |b, _, cx| {
                b.toggle_bookmark(cx)
            }))
            .on_action(|_: &ToggleFullscreen, window, _| window.toggle_fullscreen())
            .child(
                browser.clone().cached(
                    StyleRefinement::default()
                        .w_full()
                        .h(px(toolbar::HEIGHT))
                        .flex_none(),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    // Shows while a tab has no page yet.
                    .bg(bar)
                    .when_some(page, |this, page| this.child(page)),
            )
            .children(suggestions)
            .when_some(context_menu, |this, (position, menu)| {
                this.child(deferred(
                    anchored()
                        .position(position)
                        .snap_to_window_with_margin(px(8.))
                        .child(menu),
                ))
            })
    }
}

/// The tabs and the toolbar that shows them.
pub struct Browser {
    tabs: Vec<Tab>,
    active: usize,
    /// The smart search field, shown in place of the active tab.
    address: Entity<InputState>,
    /// What the browser last put in the smart search field.
    address_text: String,
    /// Whether the user started editing the field (typed, or clicked into
    /// it). Until then, the active tab can be dragged like any other.
    editing: bool,
    /// Closed tabs' places and pages, the last closed last, to reopen.
    closed: Vec<(usize, String)>,
    /// Whether the pointer is over the active tab, and over its grab area
    /// (which hides the rest of the tab from the pointer).
    active_hovered: bool,
    grab_hovered: bool,
    /// The inactive tab under the pointer, whose separators are hidden.
    hovered_tab: Option<usize>,
    /// The smart search field's suggestions.
    omnibox: Omnibox,
    /// Where the active tab was last drawn: suggestions show under it.
    active_tab_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The tabs' favicons by host, for suggestions.
    favicons: HashMap<String, Arc<RenderImage>>,
    next_tab_id: u64,
    /// The page's context menu, while it's open.
    context_menu: Option<ShownMenu>,
    /// The tabs' widths over time, and the widths they last headed for.
    tab_widths: tab_widths::Animator,
    /// The hover controls' fades.
    fades: Fades,
    tab_target: Target,
    /// Widths kept after a tab was closed with the pointer, until the
    /// pointer leaves the tabs.
    frozen_widths: Option<Target>,
    _subscriptions: Vec<Subscription>,
}

/// What the smart search field suggests while it's edited (see `suggest.rs`).
#[derive(Default)]
struct Omnibox {
    /// What was typed: the field's text without the inline completion.
    typed: String,
    suggestions: Suggestions,
    /// The row Enter opens.
    selected: usize,
    /// Whether the key being handled deletes text, so nothing is completed
    /// after it.
    deleting: bool,
}

/// An open menu, and where its top-left corner is in the window.
struct ShownMenu {
    position: Point<Pixels>,
    menu: Entity<ContextMenu>,
    _dismissed: Subscription,
}

impl Browser {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search Google or type a URL"));
        let this = cx.entity().downgrade();
        let subscriptions = vec![
            cx.subscribe_in(&address, window, Self::on_address_event),
            // Before the field's own key bindings.
            cx.intercept_keystrokes(move |event, window, cx| {
                let _ = this.update(cx, |this, cx| this.intercept_key(event, window, cx));
            }),
        ];
        let mut browser = Self {
            tabs: Vec::new(),
            active: 0,
            address,
            address_text: String::new(),
            editing: false,
            closed: Vec::new(),
            active_hovered: false,
            grab_hovered: false,
            hovered_tab: None,
            omnibox: Omnibox::default(),
            active_tab_bounds: Rc::default(),
            favicons: HashMap::new(),
            next_tab_id: 0,
            context_menu: None,
            tab_widths: tab_widths::Animator::default(),
            fades: Fades::default(),
            tab_target: tab_widths::target(0., 0, 0.),
            frozen_widths: None,
            _subscriptions: subscriptions,
        };
        // `browser [url or search]...` opens a tab for each, the first one
        // active, instead of the home page.
        let mut start: Vec<String> = std::env::args()
            .skip(1)
            .filter(|arg| !arg.starts_with("--"))
            .map(|arg| to_url(&arg))
            .collect();
        if start.is_empty() {
            start.push(HOME_URL.into());
        }
        for url in start {
            browser.open_tab(Some(url), window, cx);
        }
        browser.activate(0, window, cx);
        browser
    }

    fn active_view(&self) -> Option<&Entity<WebView>> {
        self.tabs.get(self.active)?.view.as_ref()
    }

    /// Opens a tab after the active one. `None` opens a blank tab with the
    /// smart search field focused.
    fn open_tab(&mut self, url: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let ix = if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.next_tab_id += 1;
        self.tabs.insert(
            ix,
            Tab {
                id: self.next_tab_id,
                view: None,
                opener: None,
                visited: None,
                typed: false,
                _subscription: None,
            },
        );
        if let Some(url) = url {
            self.create_view(ix, &url, window, cx);
        }
        self.activate(ix, window, cx);
    }

    /// Opens `url` in a new tab right of the active one, which stays in front.
    /// Links opened one after another from the same tab line up in order.
    fn open_link_tab(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(opener) = self.tabs.get(self.active).map(|tab| tab.id) else {
            return;
        };
        let mut ix = self.active + 1;
        while self.tabs.get(ix).is_some_and(|tab| tab.opener == Some(opener)) {
            ix += 1;
        }
        self.next_tab_id += 1;
        self.tabs.insert(
            ix,
            Tab {
                id: self.next_tab_id,
                view: None,
                opener: Some(opener),
                visited: None,
                typed: false,
                _subscription: None,
            },
        );
        let view = self.create_view(ix, &url, window, cx);
        view.update(cx, |view, _| view.set_hidden(true));
        cx.notify();
    }

    /// Handles a right-click in the page: a link opens in a new tab right
    /// away; selected text gets a menu to copy it or search for it. Nothing
    /// happens for anything else.
    fn on_right_click(
        &mut self,
        view: &Entity<WebView>,
        click: &RightClick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(link) = &click.link {
            self.open_link_tab(link.clone(), window, cx);
            return;
        }
        let search = click.selection.split_whitespace().collect::<Vec<_>>().join(" ");
        if search.is_empty() {
            return;
        }
        let this = cx.entity().downgrade();
        let copy = click.clone();
        let label = format!(
            "Search Google for “{}”",
            ellipsize(&search, SEARCH_LABEL_CHARS)
        );
        let menu = cx.new(|cx| {
            ContextMenu::new(cx)
                .item("Copy", move |_, _| copy.copy())
                .item(label, move |window, cx| {
                    let url = search_url(&search);
                    let _ = this.update(cx, |this, cx| this.open_tab(Some(url), window, cx));
                })
        });
        menu.focus_handle(cx).focus(window, cx);
        let page = view.read(cx).focus_handle();
        let dismissed = cx.subscribe_in(&menu, window, move |this, menu, _: &DismissEvent, window, cx| {
            // The page gets the keyboard back, unless the menu's command
            // moved it on (to a new tab).
            if menu.focus_handle(cx).is_focused(window) {
                window.focus(&page, cx);
            }
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some(ShownMenu {
            position: click.position,
            menu,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    fn create_view(
        &mut self,
        ix: usize,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<WebView> {
        // Loading the page keeps CEF busy for a while.
        cef_app::expect_busy();
        let view = cx.new(|cx| WebView::new(url, window, cx));
        let tab = &mut self.tabs[ix];
        tab._subscription = Some(cx.subscribe_in(&view, window, Self::on_webview_event));
        tab.view = Some(view.clone());
        view
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Some(view) = &tab.view {
                view.update(cx, |view, _| view.set_hidden(i != ix));
            }
        }
        self.active = ix;
        // A tab with a page gives the page focus, as if clicked; a new tab
        // waits in the field for something to search or open.
        match &self.tabs[ix].view {
            Some(view) => {
                self.editing = false;
                window.focus(&view.read(cx).focus_handle(), cx);
                self.sync_address(window, cx);
                cx.notify();
            }
            None => self.focus_address(window, cx),
        }
    }

    /// Focuses the smart search field with the URL selected, to type over.
    fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = false;
        self.address.update(cx, |state, cx| state.focus(window, cx));
        self.sync_address(window, cx);
        self.address
            .update(cx, |state, cx| state.select_all(window, cx));
        cx.notify();
    }

    /// A click on the active tab's grab area. While the field isn't focused,
    /// it focuses it like activating the tab. While it is, editing starts:
    /// the grab area goes away, and the click goes on to the field (once it
    /// has been drawn without the grab area) to place the caret.
    fn click_address(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.address_focused(window, cx) {
            self.focus_address(window, cx);
            return;
        }
        self.editing = true;
        self.grab_hovered = false;
        cx.notify();
        let (position, modifiers) = (event.position(), event.modifiers());
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers,
                        click_count: 1,
                    }),
                    cx,
                );
            });
        });
    }

    /// Moves the tab at `from` to `to`; the active tab stays active.
    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let active = self.tabs[self.active].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self
            .tabs
            .iter()
            .position(|tab| tab.id == active)
            .unwrap_or(0);
        cx.notify();
    }

    /// While a tab is dragged over the tab at `ix`: moves it there once the
    /// pointer passes the middle of that tab, so that tabs of different
    /// widths don't swap back and forth.
    fn drag_over_tab(
        &mut self,
        ix: usize,
        event: &DragMoveEvent<DraggedTab>,
        cx: &mut Context<Self>,
    ) {
        let (bounds, x) = (event.bounds, event.event.position.x);
        if x < bounds.left() || x >= bounds.right() {
            return;
        }
        let id = event.drag(cx).id;
        let Some(from) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let middle = bounds.left() + bounds.size.width / 2.;
        if (ix > from && x > middle) || (ix < from && x < middle) {
            self.move_tab(from, ix, cx);
        }
    }

    /// What tab `ix` shows before its title (see `TabIcon`).
    fn tab_icon(&self, ix: usize, cx: &App) -> TabIcon {
        TabIcon(self.tabs[ix].view.as_ref().and_then(|view| view.read(cx).favicon()))
    }

    /// Whether inactive tab `ix` shows a speaker beside its icon: its page
    /// is playing sound.
    fn tab_audible(&self, ix: usize, cx: &App) -> bool {
        ix != self.active
            && self.tabs[ix].view.as_ref().is_some_and(|view| view.read(cx).is_audible())
    }

    fn dragged_tab(&self, ix: usize, look: &Look, cx: &App) -> DraggedTab {
        let tab = &self.tabs[ix];
        DraggedTab {
            id: tab.id,
            icon: self.tab_icon(ix, cx),
            audible: self.tab_audible(ix, cx),
            title: tab.title(cx).into(),
            look: look.clone(),
            shift: px(0.),
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        // Dropping the view closes its browser, which keeps CEF busy.
        let tab = self.tabs.remove(ix);
        if tab.view.is_some() {
            cef_app::expect_busy();
        }
        self.hovered_tab = None;
        let now = Instant::now();
        if let Some(width) = self.tab_widths.current(tab.id, now) {
            let before = self.tabs.get(ix).map(|tab| tab.id);
            self.tab_widths.closed(tab.id, width + TAB_GAP, before, now);
        }
        if let Some(url) = tab.view.map(|view| view.read(cx).url()).filter(|url| !url.is_empty()) {
            if self.closed.len() == CLOSED_TABS_KEPT {
                self.closed.remove(0);
            }
            self.closed.push((ix, url));
        }
        if self.tabs.is_empty() {
            // Like Safari: closing the last tab closes the window.
            window.remove_window();
            return;
        }
        let active = if ix < self.active || self.active == self.tabs.len() {
            self.active - 1
        } else {
            self.active
        };
        self.activate(active, window, cx);
    }

    /// Keeps the tabs' widths until the pointer leaves them, so closing one
    /// with the pointer brings the next one's close button under it.
    fn freeze_tab_widths(&mut self) {
        self.frozen_widths.get_or_insert(self.tab_target);
    }

    /// Opens the tab closed last again, where it was, at the page it showed.
    fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ix, url)) = self.closed.pop() else {
            return;
        };
        let ix = ix.min(self.tabs.len());
        self.next_tab_id += 1;
        self.tabs.insert(
            ix,
            Tab {
                id: self.next_tab_id,
                view: None,
                opener: None,
                visited: None,
                typed: false,
                _subscription: None,
            },
        );
        self.create_view(ix, &url, window, cx);
        self.activate(ix, window, cx);
    }

    /// Shows one of the browser's pages (`pages.rs`): in the tab that has it
    /// already, reloaded, or else in a new tab.
    fn show_page(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let showing = self.tabs.iter().position(|tab| {
            tab.view.as_ref().is_some_and(|view| view.read(cx).url().starts_with(url))
        });
        match showing {
            Some(ix) => {
                if let Some(view) = &self.tabs[ix].view {
                    view.read(cx).reload();
                }
                self.activate(ix, window, cx);
            }
            None => self.open_tab(Some(url.to_string()), window, cx),
        }
    }

    /// Records the page `view` shows in history: a visit when it's a new
    /// one, else its title, which comes in after the address.
    fn record_visit(&mut self, view: &Entity<WebView>, cx: &App) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.view.as_ref() == Some(view)) else {
            return;
        };
        let (url, title) = {
            let view = view.read(cx);
            (view.url(), view.title())
        };
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let mut library = library::lock();
        if tab.visited.as_deref() == Some(url.as_str()) {
            library.retitle(&url, &title);
        } else {
            // The title may still be the last page's; it's updated when the
            // new one's comes.
            library.visit(&url, if title == url { "" } else { &title }, tab.typed);
            tab.visited = Some(url);
            tab.typed = false;
        }
    }

    fn navigate(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let view = match &tab.view {
            Some(view) => {
                view.read(cx).load_url(&url);
                view.clone()
            }
            None => self.create_view(self.active, &url, window, cx),
        };
        // Typing goes to the page from here on.
        window.focus(&view.read(cx).focus_handle(), cx);
        self.sync_address(window, cx);
        cx.notify();
    }

    fn with_active_view(&self, cx: &App, f: impl FnOnce(&WebView)) {
        if let Some(view) = self.active_view() {
            f(view.read(cx));
        }
    }

    fn address_focused(&self, window: &Window, cx: &App) -> bool {
        self.address.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Shows the active tab's title in the smart search field, or its URL
    /// while focused, and the title as the window title. Returns whether the
    /// field's text changed (which leaves the caret at its end).
    fn sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = match self.active_view() {
            Some(view) if self.address_focused(window, cx) => view.read(cx).url(),
            Some(_) => self.tabs[self.active].title(cx),
            None => String::new(),
        };
        self.sync_window_title(window, cx);
        if *self.address.read(cx).value() == *text {
            return false;
        }
        self.address_text = text.clone();
        self.address
            .update(cx, |state, cx| state.set_value(text, window, cx));
        true
    }

    fn active_url(&self, cx: &App) -> Option<String> {
        self.active_view()
            .map(|view| view.read(cx).url())
            .filter(|url| !url.is_empty())
    }

    fn toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.active_url(cx) {
            let title = self.active_view().map(|view| view.read(cx).title()).unwrap_or_default();
            library::lock().toggle_bookmark(&url, &title);
        }
        cx.notify();
    }

    fn sync_window_title(&self, window: &mut Window, cx: &App) {
        let title = self.tabs.get(self.active).map(|tab| tab.title(cx));
        window.set_window_title(title.as_deref().unwrap_or("Browser"));
    }

    fn on_address_event(
        &mut self,
        state: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { secondary, .. } => {
                let text = state.read(cx).value().to_string();
                if text.trim().is_empty() {
                    return;
                }
                if *secondary {
                    // What was typed, without the inline completion.
                    let typed = if self.omnibox.typed.is_empty() { &text } else { &self.omnibox.typed };
                    self.go(suggest::to_com_url(typed), false, window, cx);
                } else if self.suggestions_shown(window, cx) {
                    self.open_suggestion(self.omnibox.selected, false, window, cx);
                } else {
                    self.go(to_url(&text), false, window, cx);
                }
            }
            InputEvent::Focus => {
                if !self.editing {
                    self.sync_address(window, cx);
                    state.update(cx, |state, cx| state.select_all(window, cx));
                }
                cx.notify();
            }
            InputEvent::Blur => {
                self.editing = false;
                self.omnibox = Omnibox::default();
                self.sync_address(window, cx);
                cx.notify();
            }
            InputEvent::Change => {
                // Typing starts editing (setting the text doesn't).
                if !self.editing && *state.read(cx).value() != *self.address_text {
                    self.editing = true;
                    self.grab_hovered = false;
                    cx.notify();
                }
                if self.editing {
                    self.suggest(window, cx);
                }
            }
        }
    }

    /// Suggests for the field's text, completing it inline unless the text
    /// was just deleted from or the cursor isn't at its end.
    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.address.read(cx);
        let text = state.value().to_string();
        let selection = state.selected_range();
        let complete = selection.is_empty()
            && selection.end == text.len()
            && !state.is_composing()
            && !std::mem::take(&mut self.omnibox.deleting);
        let suggestions = {
            let library = library::lock();
            suggest::suggest(&text, complete, &library.history, library::now())
        };
        let completion = suggestions.completion.clone();
        self.omnibox = Omnibox {
            typed: text.clone(),
            suggestions,
            ..Omnibox::default()
        };
        if !completion.is_empty() {
            let full = format!("{text}{completion}");
            self.address.update(cx, |state, cx| {
                state.set_value(full.clone(), window, cx);
                state.set_selected_range(text.len()..full.len(), cx);
            });
        }
        cx.notify();
    }

    fn suggestions_shown(&self, window: &Window, cx: &App) -> bool {
        self.editing
            && !self.omnibox.suggestions.rows.is_empty()
            && self.address_focused(window, cx)
    }

    /// Selects suggestion `ix`, which the field then shows: what was typed
    /// and its completion for the first, the suggestion's text for others.
    fn select_suggestion(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.omnibox.suggestions.rows.get(ix) else {
            return;
        };
        self.omnibox.selected = ix;
        let (text, selection) = if ix == 0 {
            let typed = &self.omnibox.typed;
            let full = format!("{typed}{}", self.omnibox.suggestions.completion);
            (full.clone(), typed.len()..full.len())
        } else {
            (row.fill.clone(), row.fill.len()..row.fill.len())
        };
        self.address.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(selection, cx);
        });
        cx.notify();
    }

    fn open_suggestion(&mut self, ix: usize, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.omnibox.suggestions.rows.get(ix) {
            let url = row.url.clone();
            self.go(url, new_tab, window, cx);
        }
    }

    /// Goes to `url` from the smart search field, in the active tab or a
    /// new one: a typed visit, for history.
    fn go(&mut self, url: String, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.omnibox = Omnibox::default();
        if new_tab {
            self.editing = false;
            self.sync_address(window, cx);
            self.open_tab(Some(url), window, cx);
        } else {
            self.navigate(url, window, cx);
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.typed = true;
        }
    }

    /// Shift+Delete: removes the selected suggestion's pages from history.
    fn remove_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let selected = self.omnibox.selected;
        let Some(row) = self.omnibox.suggestions.rows.get(selected) else {
            return false;
        };
        if row.removes.is_empty() {
            return false;
        }
        let completing = !self.omnibox.suggestions.completion.is_empty();
        let typed = self.omnibox.typed.clone();
        let suggestions = {
            let mut library = library::lock();
            library.remove_history(&row.removes);
            suggest::suggest(&typed, completing, &library.history, library::now())
        };
        let rows = suggestions.rows.len();
        self.omnibox.suggestions = suggestions;
        self.select_suggestion(selected.min(rows.saturating_sub(1)), window, cx);
        true
    }

    /// Escape while editing: back to the page's address, all selected.
    fn revert_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.omnibox = Omnibox::default();
        self.editing = false;
        self.sync_address(window, cx);
        self.address.update(cx, |state, cx| state.select_all(window, cx));
        cx.notify();
    }

    /// Keys for the smart search field's suggestions, ahead of the field's
    /// own: Up and Down (or Tab and Shift+Tab) select, Escape goes back to
    /// what was typed, then to the page's address, Shift+Delete removes a
    /// suggestion from history and Alt+Enter opens one in a new tab.
    fn intercept_key(&mut self, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.address_focused(window, cx) {
            return;
        }
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let modifiers = &keystroke.modifiers;
        let only = |shift: bool, alt: bool| {
            modifiers.shift == shift
                && modifiers.alt == alt
                && !modifiers.control
                && !modifiers.platform
                && !modifiers.function
        };
        self.omnibox.deleting = !modifiers.alt
            && !modifiers.platform
            && (matches!(key, "backspace" | "delete") || (modifiers.control && key == "x"));
        if !self.editing {
            return;
        }
        let shown = self.suggestions_shown(window, cx);
        let rows = self.omnibox.suggestions.rows.len();
        let selected = self.omnibox.selected;
        match key {
            "down" if shown && only(false, false) => {
                self.select_suggestion((selected + 1).min(rows - 1), window, cx)
            }
            "tab" if shown && only(false, false) => {
                self.select_suggestion((selected + 1).min(rows - 1), window, cx)
            }
            "up" if shown && only(false, false) => {
                self.select_suggestion(selected.saturating_sub(1), window, cx)
            }
            "tab" if shown && only(true, false) => {
                self.select_suggestion(selected.saturating_sub(1), window, cx)
            }
            "escape" if only(false, false) => {
                if shown && selected > 0 {
                    self.select_suggestion(0, window, cx)
                } else {
                    self.revert_address(window, cx)
                }
            }
            "delete" if shown && only(true, false) => {
                if !self.remove_suggestion(window, cx) {
                    return;
                }
            }
            "enter" if shown && only(false, true) => {
                self.open_suggestion(selected, true, window, cx)
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The suggestions under the active tab, while the field is edited.
    fn render_suggestions(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.suggestions_shown(window, cx) {
            return None;
        }
        let look = cx.global::<Look>().clone();
        let tab = self.active_tab_bounds.get();
        let width = (tab.size.width / px(1.)).clamp(SUGGESTIONS_MIN_WIDTH, SUGGESTIONS_MAX_WIDTH);
        // Dimmed text: the text mixed into the pill.
        let dim = look.pill.blend(look.text.opacity(0.6));
        let rows = self.omnibox.suggestions.rows.iter().enumerate().map(|(ix, row)| {
            let selected = ix == self.omnibox.selected;
            let host = url::Url::parse(&row.url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string));
            let favicon = host.as_ref().and_then(|host| self.favicons.get(host)).cloned();
            let row_group = SharedString::from(format!("suggestion-{ix}"));
            let title_color = if selected {
                TitleColor::plain(look.text_strong)
            } else {
                TitleColor::hovered(look.text, row_group.clone(), look.text_strong)
            };
            let icon_slot = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(toolbar::TAB_ICON))
                .child(match (row.kind, favicon) {
                    (Kind::Search, _) => KitIcon::new(IconName::Search)
                        .size(px(toolbar::FAVICON))
                        .text_color(look.text)
                        .into_any_element(),
                    (Kind::PastSearch, _) => icon(Icon::History, toolbar::FAVICON)
                        .text_color(look.text)
                        .into_any_element(),
                    (_, Some(favicon)) => img(favicon)
                        .size(px(toolbar::FAVICON))
                        .into_any_element(),
                    // As big as on a tab.
                    (_, None) => title_color
                        .paint(icon(Icon::NoFavicon, toolbar::TAB_ICON))
                        .into_any_element(),
                });
            // The main part (a title, a search) and the dimmed rest (an
            // address), each cut short; the main part leaves the rest room.
            let (main, rest) = row.text.split_at(row.dim_from.min(row.text.len()));
            let main = StyledText::new(main.to_string())
                .with_highlights(bold_styles(&row.bold, 0..main.len()));
            let rest = (!rest.is_empty()).then(|| {
                let text = StyledText::new(rest.to_string())
                    .with_highlights(bold_styles(&row.bold, row.dim_from..row.text.len()));
                div().flex_1().min_w_0().truncate().text_color(dim).child(text)
            });
            div()
                .id(("suggestion", ix))
                .group(row_group)
                .flex()
                .items_center()
                .gap(px(TAB_PADDING))
                .h(px(TAB_HEIGHT))
                .px(px(TAB_PADDING))
                .rounded(px(SUGGESTION_RADIUS))
                .cursor_pointer()
                .when(selected, |this| {
                    this.bg(look.tab).text_color(look.text_strong).shadow(active_tab_shadow())
                })
                .when(!selected, |this| {
                    let (hover, strong) = (look.hover, look.text_strong);
                    this.hover(move |style| style.bg(hover).text_color(strong))
                })
                // On press: the field keeps the keyboard until then.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let new_tab = event.modifiers.control || event.modifiers.alt;
                        this.open_suggestion(ix, new_tab, window, cx);
                    }),
                )
                .child(icon_slot)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .when(rest.is_some(), |this| this.max_w(relative(0.65)))
                                .truncate()
                                .child(main),
                        )
                        .children(rest),
                )
                .into_any_element()
        });
        let popup = div()
            .id("suggestions")
            .occlude()
            .w(px(width))
            .flex()
            .flex_col()
            .p(px(TAB_INSET))
            .gap(px(toolbar::PILL_PADDING))
            .rounded(px(SUGGESTIONS_RADIUS))
            .bg(look.pill)
            .shadow_md()
            .font_family(look.font_family.clone())
            .text_size(toolbar::text_size(&look))
            .text_color(look.text)
            .children(rows);
        Some(
            deferred(
                anchored()
                    .position(point(tab.left(), tab.bottom() + px(2. * TAB_INSET)))
                    .snap_to_window_with_margin(px(8.))
                    .child(popup),
            )
            .into_any_element(),
        )
    }

    fn on_webview_event(
        &mut self,
        view: &Entity<WebView>,
        event: &WebViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WebViewEvent::Changed => {
                self.record_visit(view, cx);
                if self.active_view() == Some(view) {
                    // Shows a redirect or a new title, unless typed over.
                    if !self.editing {
                        if self.sync_address(window, cx) && self.address_focused(window, cx) {
                            self.address
                                .update(cx, |state, cx| state.select_all(window, cx));
                        }
                    } else {
                        self.sync_window_title(window, cx);
                    }
                }
                cx.notify();
            }
            WebViewEvent::OpenTab(url) => {
                let url = url.clone();
                self.open_tab(Some(url), window, cx);
            }
            WebViewEvent::RightClick(click) => self.on_right_click(view, click, window, cx),
        }
    }

    /// The active tab: its favicon and the smart search field. While the tab
    /// is hovered, a close button takes the favicon's place, as on inactive
    /// tabs, and a bookmark toggle shows over the end of the field. While the field has focus, a ring in the
    /// accent color goes around it; hovering only brightens its text. Until
    /// editing starts, a grab area over the field lets the tab
    /// be dragged (and hands clicks to the field, see `click_address`).
    fn render_active_tab(
        &self,
        width: f32,
        controls: f32,
        look: &Look,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused = self.address_focused(window, cx);
        let strong = focused || self.active_hovered || self.grab_hovered;
        let text = if strong { look.text_strong } else { look.text };
        let accent = look.accent;
        let url = self.active_url(cx);
        let bookmarked = url.as_ref().is_some_and(|url| library::lock().is_bookmarked(url));
        let bookmark = div()
            .id("bookmark")
            .group("bookmark")
            .flex_none()
            .size(px(toolbar::TAB_ICON))
            .child(
                icon(
                    if bookmarked {
                        Icon::BookmarkFilled
                    } else {
                        Icon::Bookmark
                    },
                    toolbar::TAB_ICON,
                )
                .text_color(match (url.is_some(), bookmarked) {
                    (false, _) => look.disabled,
                    (true, true) => accent,
                    (true, false) => text,
                })
                .when(url.is_some(), |this| {
                    this.group_hover("bookmark", |style| style.text_color(accent))
                }),
            )
            .when(url.is_some(), |this| {
                this.cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_bookmark(cx)))
            });
        let active = self.active;
        // Unless it's being edited, the field's title is cut short with an
        // ellipsis, as inactive tabs' are: shown over the field, which keeps
        // the focus and the clicks.
        let title = (!focused)
            .then(|| self.address.read(cx).value().to_string())
            .filter(|title| !title.is_empty());
        // Shown while the tab is hovered (`controls` is their opacity).
        let close = div()
            .id("close-active-tab")
            .group("close-active-tab")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .opacity(controls)
            .cursor_pointer()
            .child(
                icon(Icon::Close, toolbar::TAB_ICON)
                    .text_color(text)
                    .group_hover("close-active-tab", |style| style.text_color(accent)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.freeze_tab_widths();
                this.close_tab(active, window, cx)
            }));
        let ix = self.active;
        let grab = (!self.editing).then(|| {
            div()
                .id("grab-tab")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                // Keeps the pointer from the field underneath, and shows a
                // hand as over inactive tabs, not the field's text cursor.
                .occlude()
                .cursor_pointer()
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if this.grab_hovered != *hovered {
                        this.grab_hovered = *hovered;
                        cx.notify();
                    }
                }))
                .on_drag(self.dragged_tab(ix, look, cx), |tab, offset, _, cx| {
                    cx.new(|_| tab.grabbed_at(offset))
                })
                .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                    this.click_address(event, window, cx)
                }))
        });
        div()
            .id("active-tab")
            .relative()
            .flex_none()
            .w(px(width))
            .h_full()
            .rounded(px(TAB_RADIUS))
            .bg(look.tab)
            .shadow(active_tab_shadow())
            .child({
                // Suggestions follow the tab: once it moved, the window
                // draws them again.
                let bounds = self.active_tab_bounds.clone();
                let suggesting = self.suggestions_shown(window, cx);
                canvas(
                    move |tab, window, _| {
                        if bounds.replace(tab) != tab && suggesting {
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
            })
            // A hand, as over inactive tabs; the field shows a text cursor
            // once it's being edited.
            .cursor_pointer()
            // Escape leaves the field for the page, which puts the title back.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && let Some(view) = this.active_view()
                {
                    let page = view.read(cx).focus_handle();
                    window.focus(&page, cx);
                    cx.stop_propagation();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.active_hovered != *hovered {
                    this.active_hovered = *hovered;
                    cx.notify();
                }
            }))
            // Dragging from the tab's ends (the field has the grab area).
            .when(!self.editing, |this| {
                this.on_drag(self.dragged_tab(ix, look, cx), |tab, offset, _, cx| {
                    cx.new(|_| tab.grabbed_at(offset))
                })
            })
            .on_drag_move(cx.listener(move |this, event, _, cx| this.drag_over_tab(ix, event, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .size_full()
                    .px(px(TAB_PADDING))
                    .gap(px(TAB_PADDING))
                    // The close button crossfades with the favicon.
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(
                                self.tab_icon(ix, cx)
                                    .render(&TitleColor::plain(text))
                                    .opacity(1. - controls),
                            )
                            .when(controls > 0., |this| this.child(close)),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div().when(title.is_some(), |this| this.invisible()).child(
                                    Input::new(&self.address)
                                        .appearance(false)
                                        .px_0()
                                        .py_0()
                                        .text_size(toolbar::text_size(look))
                                        .text_color(text),
                                ),
                            )
                            .children(title.map(|title| {
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .text_size(toolbar::text_size(look))
                                    .text_color(text)
                                    .child(div().min_w_0().truncate().child(title))
                            }))
                            .children(grab),
                    )
            )
            // Over the end of the title while the tab is hovered: as tall as
            // the tab and rounded like its end, solid from a quarter of the
            // way in, so the text fades out underneath. Its icon is as far
            // from the tab's end as the favicon from its start.
            .when(controls > 0., |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .opacity(controls)
                        .flex()
                        .items_center()
                        .justify_center()
                        .h_full()
                        .w(px(2. * TAB_PADDING + toolbar::TAB_ICON))
                        .rounded_r(px(TAB_RADIUS))
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(look.tab.opacity(0.), 0.),
                            linear_color_stop(look.tab, 0.25),
                        ))
                        .child(bookmark),
                )
            })
            .when(focused, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(-RING_WIDTH))
                        .bottom(px(-RING_WIDTH))
                        .left(px(-RING_WIDTH))
                        .right(px(-RING_WIDTH))
                        .rounded(px(TAB_RADIUS + RING_WIDTH))
                        .border(px(RING_WIDTH))
                        .border_color(accent),
                )
            })
            .into_any_element()
    }

    /// An inactive tab: its favicon and title, cut short with an ellipsis
    /// where it doesn't fit. While hovered, a close button takes the
    /// favicon's place. A narrow tab shows just its favicon, as a click
    /// there should switch to it, not close it (a middle click does).
    fn render_tab(
        &self,
        ix: usize,
        width: f32,
        close: f32,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &self.tabs[ix];
        let (hover, strong, accent) = (look.hover, look.text_strong, look.accent);
        let narrow = width < tab_widths::TITLED_MIN;
        let tab_group = SharedString::from(format!("tab-{ix}"));
        let title_color = TitleColor::hovered(look.text, tab_group.clone(), strong);
        let base = div()
            .id(("tab", ix))
            .group(tab_group)
            .relative()
            .flex_none()
            .w(px(width))
            .h_full()
            .rounded(px(TAB_RADIUS))
            .overflow_hidden()
            .cursor_pointer()
            .text_color(look.text)
            .hover(move |style| style.bg(hover).text_color(strong))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let now = match (*hovered, this.hovered_tab) {
                    (true, _) => Some(ix),
                    (false, Some(was)) if was == ix => None,
                    (false, was) => was,
                };
                if now != this.hovered_tab {
                    this.hovered_tab = now;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    this.freeze_tab_widths();
                    this.close_tab(ix, window, cx)
                }),
            )
            .on_drag(self.dragged_tab(ix, look, cx), |tab, _, _, cx| {
                cx.new(|_| tab.clone())
            })
            .on_drag_move(cx.listener(move |this, event, _, cx| this.drag_over_tab(ix, event, cx)));
        let tab_icon = self.tab_icon(ix, cx);
        let audible = self.tab_audible(ix, cx);
        if narrow {
            // Room for one icon, or both: the speaker over the favicon.
            let both = width >= 2. * toolbar::TAB_ICON + SOUND_GAP + TAB_PADDING;
            return base
                .flex()
                .items_center()
                .justify_center()
                .child(if audible && !both {
                    sound_icon(&title_color)
                } else {
                    tab_icon.render_with_sound(audible, &title_color)
                })
                .into_any_element();
        }
        let close_group = SharedString::from(format!("close-tab-{ix}"));
        base.flex()
            .items_center()
            .pl(px(TAB_PADDING))
            .pr(px(TAB_PADDING + 5.))
            .gap(px(TAB_PADDING))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(SOUND_GAP))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            // Crossfading with the close button while hovered.
                            .child(tab_icon.render(&title_color).opacity(1. - close))
                            .when(close > 0., |this| {
                                this.child(
                                    div()
                                        .id(("close-tab", ix))
                                        .group(close_group.clone())
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .opacity(close)
                                        .child(
                                            // The title's color while the tab
                                            // isn't hovered; the accent over
                                            // the button, as on the active tab.
                                            icon(Icon::Close, toolbar::TAB_ICON)
                                                .text_color(look.text)
                                                .group_hover(close_group, move |style| {
                                                    style.text_color(accent)
                                                }),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.freeze_tab_widths();
                                            this.close_tab(ix, window, cx)
                                        })),
                                )
                            }),
                    )
                    .when(audible, |this| this.child(sound_icon(&title_color))),
            )
            .child(div().min_w_0().truncate().child(tab.title(cx)))
            .into_any_element()
    }
}

/// What a tab shows before its title: its page's favicon, or a dotted circle
/// while it has none (or no page yet).
#[derive(Clone)]
struct TabIcon(Option<Arc<RenderImage>>);

impl TabIcon {
    /// Centered in a slot as big as the tab's other icons. With
    /// `TAB_PADDING` before the slot, its center is as far from the tab's
    /// start as the active tab's bookmark toggle's from its end.
    fn render(&self, color: &TitleColor) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(toolbar::TAB_ICON))
            .child(match &self.0 {
                Some(image) => img(ImageSource::Render(image.clone()))
                    .size(px(toolbar::FAVICON))
                    .into_any_element(),
                None => color
                    .paint(icon(Icon::NoFavicon, toolbar::TAB_ICON))
                    .into_any_element(),
            })
    }

    /// The icon, and beside it a speaker if `audible`, in the title's color.
    fn render_with_sound(&self, audible: bool, color: &TitleColor) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SOUND_GAP))
            .child(self.render(color))
            .when(audible, |this| this.child(sound_icon(color)))
    }
}

/// The color of the title an icon goes with. GPUI draws an SVG in its own
/// color, not the text color it's in, so where the title brightens on hover
/// the icon has to follow by group.
#[derive(Clone)]
struct TitleColor {
    color: Hsla,
    /// While the group is hovered: this color.
    hover: Option<(SharedString, Hsla)>,
}

impl TitleColor {
    fn plain(color: Hsla) -> Self {
        Self { color, hover: None }
    }

    fn hovered(color: Hsla, group: SharedString, hover: Hsla) -> Self {
        Self {
            color,
            hover: Some((group, hover)),
        }
    }

    fn paint(&self, svg: Svg) -> Svg {
        let svg = svg.text_color(self.color);
        match self.hover.clone() {
            Some((group, hover)) => svg.group_hover(group, move |style| style.text_color(hover)),
            None => svg,
        }
    }
}

/// Between a tab's icon and its speaker: their slots' margins make the
/// space between them look like the title's gap.
const SOUND_GAP: f32 = 4.;

/// A speaker, on an inactive tab playing sound, in a slot like the icon's.
fn sound_icon(color: &TitleColor) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(toolbar::TAB_ICON))
        .child(color.paint(icon(Icon::Sound, toolbar::TAB_ICON)))
}

/// A tab being dragged, and how it looks under the pointer meanwhile.
#[derive(Clone)]
struct DraggedTab {
    id: u64,
    icon: TabIcon,
    audible: bool,
    title: SharedString,
    look: Look,
    /// How far right of where the tab started to draw it.
    shift: Pixels,
}

impl DraggedTab {
    /// GPUI draws the dragged tab where the grabbed element started. The
    /// active tab is wider than this one can be, so where it's grabbed far
    /// in, this one moves along to stay under the pointer.
    fn grabbed_at(&self, offset: Point<Pixels>) -> Self {
        Self {
            shift: (offset.x - px(60.)).max(px(0.)),
            ..self.clone()
        }
    }
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let look = &self.look;
        div().pl(self.shift).child(
            div()
                .flex()
                .items_center()
                .h(px(TAB_HEIGHT))
                .max_w(px(tab_widths::MAX))
                .pl(px(TAB_PADDING))
                .pr(px(TAB_PADDING + 5.))
                .gap(px(TAB_PADDING))
                .rounded(px(TAB_RADIUS))
                .bg(look.hover)
                .shadow_md()
                .font_family(look.font_family.clone())
                .text_size(toolbar::text_size(look))
                .text_color(look.text_strong)
                .child(
                    self.icon
                        .render_with_sound(self.audible, &TitleColor::plain(look.text_strong)),
                )
                .child(div().min_w_0().truncate().child(self.title.clone())),
        )
    }
}

/// Lifts the active tab off its pill a little: shadows evenly all round, not
/// offset, and crisp: they darken the first pixel around the tab by about
/// 6%, the second by 1%, and leave the rest of `TAB_INSET` (blur radii are
/// Gaussian sigmas).
fn active_tab_shadow() -> Vec<BoxShadow> {
    let shadow = |alpha, blur| BoxShadow {
        color: hsla(0., 0., 0., alpha),
        offset: point(px(0.), px(0.)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    };
    vec![shadow(0.13, 1.), shadow(0.14, 0.5)]
}

/// The gap between tabs `left` and `right`. Between two inactive tabs, a
/// line is drawn in it, hidden while either is hovered: the hovered tab's
/// background would all but touch it.
fn tab_gap(
    active: usize,
    hovered: Option<usize>,
    left: usize,
    right: usize,
    look: &Look,
) -> Div {
    let line = left != active && right != active;
    let hidden = hovered.is_some_and(|ix| ix == left || ix == right);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(TAB_GAP))
        .h_full()
        .when(line, |this| {
            this.child(
                div()
                    .flex_none()
                    .w(px(SEPARATOR_WIDTH))
                    .h(px(SEPARATOR_HEIGHT))
                    .rounded_full()
                    .bg(look.separator)
                    .when(hidden, |this| this.invisible()),
            )
        })
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = cx.global::<Look>().clone();
        for tab in &self.tabs {
            let Some(view) = &tab.view else { continue };
            let view = view.read(cx);
            if let Some(favicon) = view.favicon()
                && let Some(host) = Url::parse(&view.url())
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
            {
                self.favicons.insert(host, favicon);
            }
        }
        let (can_go_back, can_go_forward, loading) = self
            .active_view()
            .map(|view| {
                let view = view.read(cx);
                (view.can_go_back(), view.can_go_forward(), view.is_loading())
            })
            .unwrap_or_default();
        // Inactive tabs share what the active tab leaves of the middle pill.
        let middle = window.viewport_size().width / px(1.)
            - 2. * TOOLBAR_PADDING
            - 2. * toolbar::BUTTON_PILL_WIDTH
            - 2. * PILL_GAP
            - 2. * TAB_INSET;
        let now = Instant::now();
        self.tab_target = tab_widths::target(middle, self.tabs.len(), TAB_GAP);
        let target = self.frozen_widths.unwrap_or(self.tab_target);
        self.tab_widths.begin(middle, cx.reduce_motion());
        self.fades.begin(cx.reduce_motion());
        // The space closed tabs leave, shrinking away.
        let closing = |space: f32| {
            (space > 0.).then(|| div().flex_none().w(px(space)).into_any_element())
        };
        let mut tabs = Vec::with_capacity(self.tabs.len() * 2 + 1);
        for ix in 0..self.tabs.len() {
            let id = self.tabs[ix].id;
            if ix > 0 {
                tabs.push(tab_gap(self.active, self.hovered_tab, ix - 1, ix, &look).into_any_element());
            }
            tabs.extend(closing(self.tab_widths.closing_before(Some(id), now)));
            let to = if ix == self.active { target.active } else { target.inactive };
            let width = self.tab_widths.width(id, to, now);
            tabs.push(if ix == self.active {
                let hovered = self.active_hovered || self.grab_hovered;
                let controls = self.fades.opacity(id | ACTIVE_CONTROLS, hovered, now);
                self.render_active_tab(width, controls, &look, window, cx)
            } else {
                // Narrow tabs have no close button.
                let hovered = self.hovered_tab == Some(ix) && width >= tab_widths::TITLED_MIN;
                let close = self.fades.opacity(id, hovered, now);
                self.render_tab(ix, width, close, &look, cx)
            });
        }
        tabs.extend(closing(self.tab_widths.closing_before(None, now)));
        let ids: Vec<u64> = self.tabs.iter().map(|tab| tab.id).collect();
        let resizing = self.tab_widths.end(&ids, now);
        let fading = self.fades.end(now);
        if resizing || fading {
            window.request_animation_frame();
            cef_app::hold_pump(now + HOLD_AFTER_FRAME);
        }

        div()
            .flex()
            .items_center()
            .size_full()
            .px(px(TOOLBAR_PADDING))
            .gap(px(PILL_GAP))
            .bg(look.bar)
            .font_family(look.font_family.clone())
            .text_size(toolbar::text_size(&look))
            .child(
                pill(&look)
                    .px(px(toolbar::PILL_PADDING))
                    .gap(px(toolbar::PILL_PADDING))
                    .child(
                        icon_button("back", Icon::Back, can_go_back, &look)
                            .when(can_go_back, |this| {
                                this.on_click(cx.listener(|this, _, _, cx| {
                                    this.with_active_view(cx, WebView::go_back)
                                }))
                            }),
                    )
                    .child(
                        icon_button("forward", Icon::Forward, can_go_forward, &look)
                            .when(can_go_forward, |this| {
                                this.on_click(cx.listener(|this, _, _, cx| {
                                    this.with_active_view(cx, WebView::go_forward)
                                }))
                            }),
                    )
                    .child(if loading {
                        icon_button("stop", Icon::Stop, true, &look)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.with_active_view(cx, WebView::stop)
                            }))
                    } else {
                        icon_button("reload", Icon::Reload, self.active_view().is_some(), &look)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.with_active_view(cx, WebView::reload)
                            }))
                    }),
            )
            .child(
                pill(&look)
                    .id("tabs")
                    .flex_1()
                    .min_w_0()
                    .p(px(TAB_INSET))
                    .overflow_hidden()
                    // Widths kept after closing a tab follow the room again.
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.frozen_widths.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .children(tabs),
            )
            .child(
                pill(&look)
                    .px(px(toolbar::PILL_PADDING))
                    .gap(px(toolbar::PILL_PADDING))
                    .child(
                        icon_button("new-tab", Icon::NewTab, true, &look)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_tab(None, window, cx)),
                            ),
                    )
                    .child(
                        icon_button("bookmarks", Icon::Bookmarks, true, &look)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_page(pages::BOOKMARKS_URL, window, cx)
                            })),
                    )
                    .child(
                        icon_button("history", Icon::History, true, &look)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_page(pages::HISTORY_URL, window, cx)
                            })),
                    ),
            )
    }
}

/// Bold for the parts of `bold` in `within`, relative to its start.
fn bold_styles(bold: &[Range<usize>], within: Range<usize>) -> Vec<(Range<usize>, HighlightStyle)> {
    bold.iter()
        .map(|range| range.start.max(within.start)..range.end.min(within.end))
        .filter(|range| range.start < range.end)
        .map(|range| {
            let style = HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                ..Default::default()
            };
            (range.start - within.start..range.end - within.start, style)
        })
        .collect()
}

/// `text`, cut to `max` characters with an ellipsis if longer.
fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's prelude has a `test` macro of its own.
    use super::ellipsize;

    #[test]
    fn shortens_long_searches_for_the_menu() {
        assert_eq!(ellipsize("short", 30), "short");
        assert_eq!(ellipsize("exactly ten", 11), "exactly ten");
        assert_eq!(ellipsize("one two three four", 9), "one two…");
        assert_eq!(ellipsize("æøå æøå æøå", 5), "æøå…");
    }
}
