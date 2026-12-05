//! A minimal browser modelled on Safari's "Compact Mode" (see README.md).
//!
//! * The chrome (navigation buttons, tabs, smart search field) is GPUI with
//!   GPUI Kit components, rendered into a Tauri window by tauri-plugin-gpui.
//! * Every tab owns a Tauri child webview (the system WebKitGTK webview).
//!   Only the active tab's webview is placed with `webview_frame`; the plugin
//!   hides any webview whose frame is not painted.
//!
//! Tauri calls are never made inside a GPUI update. GPUI-side code hands them
//! to `off_main`, and Tauri callbacks reach GPUI through `update_browser`.

use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use tauri::{Manager as _, Url, Wry, webview::NewWindowResponse};
use tauri_plugin_gpui::{GpuiConfig, GpuiOptions, GpuiWindowExt as _, webview_frame};

const HOME_URL: &str = "https://duckduckgo.com/";
const SEARCH_URL: &str = "https://duckduckgo.com/";

actions!(browser, [NewTab, CloseTab, FocusAddress, Reload]);

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(0);

enum TabView {
    /// A new tab that has not navigated anywhere: no webview yet. (A webview
    /// left on about:blank never paints, so its area would show black.)
    Blank,
    /// Tauri is creating the webview.
    Creating,
    Ready(tauri::Webview<Wry>),
}

struct Tab {
    /// Label of the tab's Tauri webview; unique for the life of the app.
    label: String,
    view: TabView,
    /// Empty for a blank tab.
    url: String,
    title: String,
}

impl Tab {
    fn webview(&self) -> Option<&tauri::Webview<Wry>> {
        match &self.view {
            TabView::Ready(webview) => Some(webview),
            _ => None,
        }
    }

    fn display_title(&self) -> String {
        if !self.title.trim().is_empty() {
            return self.title.clone();
        }
        Url::parse(&self.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| "New Tab".into())
    }
}

struct Browser {
    app: tauri::AppHandle,
    tabs: Vec<Tab>,
    active: usize,
    /// The smart search field, shown in place of the active tab.
    address: Entity<InputState>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Browser {
    fn new(app: tauri::AppHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter website name"));
        let subscriptions = vec![cx.subscribe_in(&address, window, Self::on_address_event)];
        let mut browser = Self {
            app,
            tabs: Vec::new(),
            active: 0,
            address,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        browser.open_tab(Some(Url::parse(HOME_URL).unwrap()), window, cx);
        browser
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn tab_mut(&mut self, label: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.label == label)
    }

    /// Opens a tab next to the active one. `None` opens a blank tab with the
    /// smart search field focused.
    fn open_tab(&mut self, url: Option<Url>, window: &mut Window, cx: &mut Context<Self>) {
        let label = format!("tab-{}", NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed));
        let ix = if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.tabs.insert(
            ix,
            Tab {
                label,
                view: TabView::Blank,
                url: String::new(),
                title: String::new(),
            },
        );
        self.active = ix;
        match url {
            Some(url) => self.navigate(url, cx),
            None => self.address.update(cx, |state, cx| state.focus(window, cx)),
        }
        self.sync_address(window, cx);
        cx.notify();
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.active = ix;
            self.sync_address(window, cx);
            cx.notify();
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        // A webview still being created is closed when it arrives
        // (see `on_webview_created`).
        if let TabView::Ready(webview) = self.tabs.remove(ix).view {
            off_main(move || {
                let _ = webview.close();
            });
        }
        if self.tabs.is_empty() {
            // Like Safari: closing the last tab closes the window.
            let app = self.app.clone();
            off_main(move || app.exit(0));
            return;
        }
        if ix < self.active || self.active == self.tabs.len() {
            self.active -= 1;
        }
        self.sync_address(window, cx);
        cx.notify();
    }

    fn with_active_webview(&self, f: impl FnOnce(tauri::Webview<Wry>) + Send + 'static) {
        if let Some(webview) = self.active_tab().and_then(Tab::webview).cloned() {
            off_main(move || f(webview));
        }
    }

    fn navigate(&mut self, url: Url, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.url = url.to_string();
        tab.title.clear();
        match &tab.view {
            TabView::Blank => {
                tab.view = TabView::Creating;
                create_webview(self.app.clone(), tab.label.clone(), url);
            }
            // Picks up `tab.url` when it arrives (see `on_webview_created`).
            TabView::Creating => {}
            TabView::Ready(webview) => {
                let webview = webview.clone();
                off_main(move || {
                    let _ = webview.navigate(url);
                });
            }
        }
        cx.notify();
    }

    fn address_focused(&self, window: &Window, cx: &App) -> bool {
        self.address.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Shows the active tab's URL in the smart search field.
    fn sync_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self
            .active_tab()
            .map(|tab| tab.url.clone())
            .unwrap_or_default();
        self.address
            .update(cx, |state, cx| state.set_value(url, window, cx));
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
                if text.trim().is_empty() {
                    return;
                }
                self.navigate(to_url(&text), cx);
                // Leave the field so it shows the page's URL again.
                self.focus.focus(window, cx);
            }
            InputEvent::Focus => state.update(cx, |state, cx| state.select_all(window, cx)),
            InputEvent::Blur => self.sync_address(window, cx),
            _ => {}
        }
    }

    // Tauri webview callbacks, delivered through `update_browser`.

    fn on_webview_created(
        &mut self,
        label: &str,
        webview: tauri::Webview<Wry>,
        initial_url: Url,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab_mut(label) else {
            // The tab was closed before its webview arrived.
            off_main(move || {
                let _ = webview.close();
            });
            return;
        };
        tab.view = TabView::Ready(webview.clone());
        if tab.url != initial_url.as_str()
            && let Ok(url) = Url::parse(&tab.url)
        {
            off_main(move || {
                let _ = webview.navigate(url);
            });
        }
        cx.notify();
    }

    fn on_url_changed(
        &mut self,
        label: &str,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab_mut(label) else {
            return;
        };
        tab.url = url;
        let is_active = self.active_tab().is_some_and(|tab| tab.label == label);
        if is_active && !self.address_focused(window, cx) {
            self.sync_address(window, cx);
        }
        cx.notify();
    }

    fn on_title_changed(&mut self, label: &str, title: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(label) {
            tab.title = title;
            cx.notify();
        }
    }
}

fn nav_button(id: &'static str, icon: IconName, tooltip: &'static str) -> Button {
    Button::new(id).ghost().small().icon(icon).tooltip(tooltip)
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (tab_bg, tab_hover, muted) = (
            theme.secondary,
            theme.secondary_hover,
            theme.muted_foreground,
        );

        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            if ix == self.active {
                // The active tab is the smart search field.
                div()
                    .flex_1()
                    .min_w(px(240.))
                    .child(
                        Input::new(&self.address).small().suffix(
                            Button::new("close-tab")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip("Close tab")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_tab(ix, window, cx)
                                })),
                        ),
                    )
                    .into_any_element()
            } else {
                // Inactive tabs shrink as more are opened, down to the icon.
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
                    .bg(tab_bg)
                    .hover(move |style| style.bg(tab_hover))
                    .text_sm()
                    .child(
                        Icon::new(IconName::Globe)
                            .small()
                            .text_color(muted)
                            .flex_none(),
                    )
                    .child(div().min_w_0().truncate().child(tab.display_title()))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx)),
                    )
                    .into_any_element()
            }
        });

        let toolbar = h_flex()
            .h(px(44.))
            .px_2()
            .gap_1()
            .bg(cx.theme().title_bar)
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .child(
                nav_button("back", IconName::ArrowLeft, "Back").on_click(cx.listener(
                    |this, _, _, _| {
                        this.with_active_webview(|webview| {
                            let _ = webview.eval("history.back()");
                        })
                    },
                )),
            )
            .child(
                nav_button("forward", IconName::ArrowRight, "Forward").on_click(cx.listener(
                    |this, _, _, _| {
                        this.with_active_webview(|webview| {
                            let _ = webview.eval("history.forward()");
                        })
                    },
                )),
            )
            .child(
                nav_button("reload", IconName::RotateCw, "Reload page").on_click(cx.listener(
                    |this, _, _, _| {
                        this.with_active_webview(|webview| {
                            let _ = webview.reload();
                        })
                    },
                )),
            )
            .child(h_flex().flex_1().min_w_0().gap_1().children(tabs))
            .child(
                nav_button("new-tab", IconName::Plus, "New tab")
                    .on_click(cx.listener(|this, _, window, cx| this.open_tab(None, window, cx))),
            );

        let content = div()
            .flex_1()
            .min_h_0()
            .when_some(self.active_tab().and_then(Tab::webview), |this, webview| {
                this.child(webview_frame(webview))
            });

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.open_tab(None, window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| {
                    this.close_tab(this.active, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| {
                this.address.update(cx, |state, cx| state.focus(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Reload, _, _| {
                this.with_active_webview(|webview| {
                    let _ = webview.reload();
                })
            }))
            .child(toolbar)
            .child(content)
    }
}

/// Turns smart search field text into a URL: a full URL, a bare host
/// ("example.com", "localhost:3000"), or otherwise a search.
fn to_url(text: &str) -> Url {
    let text = text.trim();
    if let Ok(url) = Url::parse(text)
        && matches!(url.scheme(), "http" | "https" | "file" | "about")
    {
        return url;
    }
    if !text.contains(char::is_whitespace) {
        let scheme = if text.starts_with("localhost") {
            "http"
        } else {
            "https"
        };
        if (text.contains('.') || text.starts_with("localhost"))
            && let Ok(url) = Url::parse(&format!("{scheme}://{text}"))
        {
            return url;
        }
    }
    let mut url = Url::parse(SEARCH_URL).unwrap();
    url.query_pairs_mut().append_pair("q", text);
    url
}

/// Runs `f` on a background thread. Used for every Tauri call made from GPUI,
/// so it is dispatched to the main thread outside the current GPUI update.
fn off_main(f: impl FnOnce() + Send + 'static) {
    tauri::async_runtime::spawn_blocking(f);
}

/// Lets Tauri callbacks reach the browser view.
struct BrowserRef {
    view: WeakEntity<Browser>,
    window: AnyWindowHandle,
}

impl Global for BrowserRef {}

/// Runs `f` on the browser view from a Tauri callback. Goes through a
/// background thread so it is queued on the main thread rather than run
/// re-entrantly inside whatever GPUI or Tauri work triggered the callback.
fn update_browser(
    app: &tauri::AppHandle,
    f: impl FnOnce(&mut Browser, &mut Window, &mut Context<Browser>) + Send + 'static,
) {
    let app = app.clone();
    off_main(move || {
        let _ = app.run_on_main_thread(move || {
            let _ = tauri_plugin_gpui::with_app(|cx| {
                let Some(browser) = cx.try_global::<BrowserRef>() else {
                    return;
                };
                let (view, handle) = (browser.view.clone(), browser.window);
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |browser, cx| f(browser, window, cx))
                });
            });
        });
    });
}

/// Creates a tab's child webview (hidden; `webview_frame` shows it) and hands
/// it to the browser.
fn create_webview(app: tauri::AppHandle, label: String, url: Url) {
    off_main(move || {
        let Some(window) = app.get_window("main") else {
            return;
        };
        let builder = tauri::WebviewBuilder::new(&label, tauri::WebviewUrl::External(url.clone()))
            .on_page_load({
                let app = app.clone();
                move |webview, payload| {
                    let label = webview.label().to_string();
                    let url = payload.url().to_string();
                    update_browser(&app, move |browser, window, cx| {
                        browser.on_url_changed(&label, url, window, cx)
                    });
                }
            })
            .on_document_title_changed({
                let app = app.clone();
                move |webview, title| {
                    let label = webview.label().to_string();
                    update_browser(&app, move |browser, _, cx| {
                        browser.on_title_changed(&label, title, cx)
                    });
                }
            })
            .on_new_window({
                // target="_blank" links and window.open() become tabs.
                let app = app.clone();
                move |url, _| {
                    update_browser(&app, move |browser, window, cx| {
                        browser.open_tab(Some(url), window, cx)
                    });
                    NewWindowResponse::Deny
                }
            });
        match window.add_child(
            builder,
            tauri::LogicalPosition::new(0., 0.),
            tauri::LogicalSize::new(1., 1.),
        ) {
            Ok(webview) => {
                let _ = webview.hide();
                update_browser(&app, move |browser, _, cx| {
                    browser.on_webview_created(&label, webview, url, cx)
                });
            }
            Err(err) => eprintln!("failed to create webview {label}: {err}"),
        }
    });
}

fn main() {
    // tauri-plugin-gpui can only embed webviews in a GPUI window on X11, so
    // on Wayland compositors (Hyprland) the app runs under XWayland. This
    // overrides a session-wide GDK_BACKEND such as "wayland,x11,*".
    if cfg!(target_os = "linux") {
        // SAFETY: first thing in `main`, before any other thread exists.
        unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    }

    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            tauri_plugin_gpui::init_with(
                app,
                GpuiConfig::new()
                    .assets(gpui_kit::assets::Assets)
                    .on_launch(|cx| {
                        gpui_kit::init(cx);
                        cx.bind_keys([
                            KeyBinding::new("ctrl-t", NewTab, None),
                            KeyBinding::new("ctrl-w", CloseTab, None),
                            KeyBinding::new("ctrl-l", FocusAddress, None),
                            KeyBinding::new("ctrl-r", Reload, None),
                            KeyBinding::new("f5", Reload, None),
                        ]);
                    }),
            )?;

            let window = tauri::WindowBuilder::new(app, "main")
                .title("Browser")
                .inner_size(1200., 800.)
                .build()?;
            window.attach_gpui_view(GpuiOptions::default(), move |window, cx| {
                let browser = cx.new(|cx| Browser::new(handle, window, cx));
                cx.set_global(BrowserRef {
                    view: browser.downgrade(),
                    window: window.window_handle(),
                });
                cx.new(|cx| base::Root::new(browser, window, cx))
            })?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
