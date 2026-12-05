//! The browser window, modelled on Safari's "Compact Mode" (see README.md):
//! one toolbar row with back/forward/reload, the tabs, and a new-tab button.
//! The active tab is the smart search field; inactive tabs shrink toward
//! their favicons. Each tab owns a `WebView`; only the active one is shown.

use crate::webview::{WebView, WebViewEvent};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use url::Url;

const HOME_URL: &str = "https://duckduckgo.com/";
const SEARCH_URL: &str = "https://duckduckgo.com/";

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
        ToggleFullscreen
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-l", FocusAddress, None),
        KeyBinding::new("ctrl-r", Reload, None),
        KeyBinding::new("f5", Reload, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("f11", ToggleFullscreen, None),
    ]);
}

struct Tab {
    /// `None` until the tab first navigates: a new tab has no browser.
    view: Option<Entity<WebView>>,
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

pub struct Browser {
    tabs: Vec<Tab>,
    active: usize,
    /// The smart search field, shown in place of the active tab.
    address: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl Browser {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter website name"));
        let subscriptions = vec![cx.subscribe_in(&address, window, Self::on_address_event)];
        let mut browser = Self {
            tabs: Vec::new(),
            active: 0,
            address,
            _subscriptions: subscriptions,
        };
        // `browser <url or search>` opens that instead of the home page.
        let start = std::env::args()
            .skip(1)
            .find(|arg| !arg.starts_with("--"))
            .map(|arg| to_url(&arg))
            .unwrap_or_else(|| HOME_URL.into());
        browser.open_tab(Some(start), window, cx);
        browser
    }

    fn active_view(&self) -> Option<&Entity<WebView>> {
        self.tabs.get(self.active)?.view.as_ref()
    }

    /// Opens a tab after the active one. `None` opens a blank tab with the
    /// smart search field focused.
    fn open_tab(&mut self, url: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let ix = if self.tabs.is_empty() { 0 } else { self.active + 1 };
        self.tabs.insert(
            ix,
            Tab {
                view: None,
                _subscription: None,
            },
        );
        self.activate(ix, window, cx);
        match url {
            Some(url) => self.navigate(url, window, cx),
            None => self.address.update(cx, |state, cx| state.focus(window, cx)),
        }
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
        match self.active_view() {
            Some(view) => window.focus(&view.read(cx).focus_handle(), cx),
            None => self.address.update(cx, |state, cx| state.focus(window, cx)),
        }
        self.sync_address(window, cx);
        cx.notify();
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        // Dropping the view closes its browser.
        self.tabs.remove(ix);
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

    fn navigate(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let view = match &tab.view {
            Some(view) => {
                view.read(cx).load_url(&url);
                view.clone()
            }
            None => {
                let view = cx.new(|cx| WebView::new(&url, window, cx));
                tab._subscription = Some(cx.subscribe_in(&view, window, Self::on_webview_event));
                tab.view = Some(view.clone());
                view
            }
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

    /// Shows the active tab's URL in the smart search field, and its title
    /// as the window title.
    fn sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self
            .active_view()
            .map(|view| view.read(cx).url())
            .unwrap_or_default();
        self.address
            .update(cx, |state, cx| state.set_value(url, window, cx));
        self.sync_window_title(window, cx);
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
            InputEvent::PressEnter { .. } => {
                let text = state.read(cx).value().to_string();
                if !text.trim().is_empty() {
                    self.navigate(to_url(&text), window, cx);
                }
            }
            InputEvent::Focus => state.update(cx, |state, cx| state.select_all(window, cx)),
            InputEvent::Blur => self.sync_address(window, cx),
            _ => {}
        }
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
                if self.active_view() == Some(view) {
                    if !self.address_focused(window, cx) {
                        self.sync_address(window, cx);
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
        }
    }

    fn render_tab(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        if ix == self.active {
            // The active tab is the smart search field.
            return div()
                .flex_1()
                .min_w(px(240.))
                .child(
                    Input::new(&self.address).small().suffix(
                        Button::new("close-tab")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Close tab")
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx)),
                            ),
                    ),
                )
                .into_any_element();
        }
        let tab = &self.tabs[ix];
        let theme = cx.theme();
        let (bg, hover_bg, muted) = (theme.secondary, theme.secondary_hover, theme.muted_foreground);
        let favicon = tab.view.as_ref().and_then(|view| view.read(cx).favicon());
        let globe = move || {
            Icon::new(IconName::Globe)
                .small()
                .text_color(muted)
                .into_any_element()
        };
        // Inactive tabs shrink as more are opened, down to the favicon.
        h_flex()
            .id(("tab", ix))
            .flex_shrink(1.)
            .flex_basis(px(160.))
            .min_w(px(32.))
            .h(px(28.))
            .px_2()
            .gap_1p5()
            .overflow_hidden()
            .rounded_md()
            .bg(bg)
            .hover(move |style| style.bg(hover_bg))
            .text_sm()
            .child(
                div()
                    .flex_none()
                    .size_4()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match favicon {
                        Some(image) => img(ImageSource::Render(image)).size_4().into_any_element(),
                        None => globe(),
                    }),
            )
            .child(div().min_w_0().truncate().child(tab.title(cx)))
            .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx)),
            )
            .into_any_element()
    }
}

fn nav_button(id: &'static str, icon: IconName, tooltip: &'static str) -> Button {
    Button::new(id).ghost().small().icon(icon).tooltip(tooltip)
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_go_back, can_go_forward, loading) = self
            .active_view()
            .map(|view| {
                let view = view.read(cx);
                (view.can_go_back(), view.can_go_forward(), view.is_loading())
            })
            .unwrap_or_default();
        let tabs: Vec<_> = (0..self.tabs.len()).map(|ix| self.render_tab(ix, cx)).collect();

        let toolbar = h_flex()
            .h(px(44.))
            .flex_none()
            .px_2()
            .gap_1()
            .bg(cx.theme().title_bar)
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .child(
                nav_button("back", IconName::ArrowLeft, "Back")
                    .disabled(!can_go_back)
                    .on_click(cx.listener(|this, _, _, cx| this.with_active_view(cx, WebView::go_back))),
            )
            .child(
                nav_button("forward", IconName::ArrowRight, "Forward")
                    .disabled(!can_go_forward)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.with_active_view(cx, WebView::go_forward)),
                    ),
            )
            .child(if loading {
                nav_button("stop", IconName::Close, "Stop loading")
                    .on_click(cx.listener(|this, _, _, cx| this.with_active_view(cx, WebView::stop)))
            } else {
                nav_button("reload", IconName::RotateCw, "Reload page")
                    .on_click(cx.listener(|this, _, _, cx| this.with_active_view(cx, WebView::reload)))
            })
            .child(h_flex().flex_1().min_w_0().gap_1().children(tabs))
            .child(
                nav_button("new-tab", IconName::Plus, "New tab")
                    .on_click(cx.listener(|this, _, window, cx| this.open_tab(None, window, cx))),
            );

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.open_tab(None, window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_tab(this.active, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| {
                this.address.update(cx, |state, cx| state.focus(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Reload, _, cx| this.with_active_view(cx, WebView::reload)))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.with_active_view(cx, WebView::go_back)))
            .on_action(
                cx.listener(|this, _: &GoForward, _, cx| this.with_active_view(cx, WebView::go_forward)),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                let next = (this.active + 1) % this.tabs.len().max(1);
                this.activate(next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                let len = this.tabs.len().max(1);
                this.activate((this.active + len - 1) % len, window, cx)
            }))
            .on_action(|_: &ToggleFullscreen, window, _| window.toggle_fullscreen())
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when_some(self.active_view().cloned(), |this, view| this.child(view)),
            )
    }
}

/// Turns smart search field text into a URL: a full URL, a bare host
/// ("example.com", "localhost:3000"), or otherwise a search.
fn to_url(text: &str) -> String {
    let text = text.trim();
    if let Ok(url) = Url::parse(text)
        && matches!(url.scheme(), "http" | "https" | "file" | "about" | "chrome" | "data")
    {
        return url.into();
    }
    if !text.contains(char::is_whitespace) {
        let scheme = if text.starts_with("localhost") { "http" } else { "https" };
        if (text.contains('.') || text.starts_with("localhost"))
            && let Ok(url) = Url::parse(&format!("{scheme}://{text}"))
        {
            return url.into();
        }
    }
    let mut url = Url::parse(SEARCH_URL).expect("valid search URL");
    url.query_pairs_mut().append_pair("q", text);
    url.into()
}
