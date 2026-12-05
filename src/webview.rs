//! A Chromium browser (CEF off-screen rendering) as a GPUI view.
//!
//! Frames normally arrive as GPU buffers. On Wayland they go straight to the
//! compositor, in a subsurface over the view (see `subsurface.rs`), and GPUI
//! doesn't redraw for them. GPUI still paints the page, as a fallback, while
//! something covers it or without a subsurface: frames become textures (see
//! `dmabuf.rs`) drawn through the patched GPUI renderer's external texture
//! registry. The view paints a 1x1 placeholder image, and the renderer
//! substitutes the texture registered under the placeholder's id. With
//! `BROWSER_CPU_FRAMES=1`, frames come as BGRA pixels instead and are drawn
//! as ordinary images.

use crate::{
    client::{self, PaintedFrame, SharedState, State},
    keys,
    subsurface::PageSurface,
};
use cef::{ImplBrowser as _, ImplBrowserHost as _, ImplFrame as _};
use gpui_kit::*;
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Weak,
    sync::Arc,
};

pub enum WebViewEvent {
    /// URL, title, favicon or loading state changed.
    Changed,
    /// The page asked to open this URL in a new window.
    OpenTab(String),
}

pub struct WebView {
    state: SharedState,
    browser: Option<cef::Browser>,
    focus: FocusHandle,
    /// GPU path: painted like an image; the renderer draws the registered
    /// frame texture in its place.
    placeholder: Arc<RenderImage>,
    /// CPU path: the newest frame.
    cpu_image: Option<Arc<RenderImage>>,
    showing_gpu_frame: bool,
    /// The page's favicon, and which download it came from.
    favicon: Option<(String, Arc<RenderImage>)>,
    /// Images replaced since the last render; their atlas space is freed then.
    stale_images: Vec<Arc<RenderImage>>,
    /// Size of the shown frame, so a resize doesn't stretch it.
    frame_size: Option<Size<Pixels>>,
    hidden: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WebViewEvent> for WebView {}

thread_local! {
    /// Each view's state, by the id of the image it paints the page with.
    static PAGES: RefCell<HashMap<ImageId, Weak<RefCell<State>>>> = RefCell::default();
}

/// GPUI's renderer reports that it draws something over a page (or stopped):
/// GPUI draws the page meanwhile, instead of its subsurface.
fn on_occlusion_change(id: ImageId, covered: bool) {
    let state = PAGES.with_borrow(|pages| pages.get(&id).and_then(Weak::upgrade));
    if let Some(state) = state
        && let Ok(mut state) = state.try_borrow_mut()
        && let Some(page) = &mut state.page
    {
        page.set_covered(covered);
    }
}

/// Live web views, refreshed after every CEF pump (see `flush_all`).
#[derive(Default)]
struct WebViews(Vec<WeakEntity<WebView>>);

impl Global for WebViews {}

impl WebView {
    pub fn new(url: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = SharedState::default();
        {
            let size = window.viewport_size();
            let mut state = state.borrow_mut();
            state.view_size = (f32::from(size.width) as i32, f32::from(size.height) as i32);
            state.scale = window.scale_factor();
            state.url = url.to_string();
        }
        // Match the display, so Chromium doesn't draw frames nobody sees.
        let frame_rate = window
            .refresh_interval(cx)
            .map(|interval| (1. / interval.as_secs_f64()).round() as i32)
            .unwrap_or(60)
            .clamp(30, 240);
        let shared_texture = std::env::var_os("BROWSER_CPU_FRAMES").is_none();
        state.borrow_mut().page_wanted = shared_texture
            && std::env::var_os("BROWSER_NO_SUBSURFACE").is_none()
            && std::env::var_os("BROWSER_COPY_FRAMES").is_none();
        let browser = client::create_browser(state.clone(), url, frame_rate, shared_texture);

        let focus = cx.focus_handle();
        let subscriptions = vec![
            cx.on_focus_in(&focus, window, |this, _, _| {
                if let Some(host) = this.host() {
                    host.set_focus(1);
                }
            }),
            cx.on_focus_out(&focus, window, |this, _, _, _| {
                if let Some(host) = this.host() {
                    host.set_focus(0);
                }
            }),
        ];
        let this = cx.entity().downgrade();
        cx.default_global::<WebViews>().0.push(this);

        let placeholder = Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]));
        gpui_wgpu::external_texture::on_occlusion_change(on_occlusion_change);
        PAGES.with_borrow_mut(|pages| pages.insert(placeholder.id, std::rc::Rc::downgrade(&state)));

        Self {
            state,
            browser,
            focus,
            placeholder,
            cpu_image: None,
            showing_gpu_frame: false,
            favicon: None,
            stale_images: Vec::new(),
            frame_size: None,
            hidden: false,
            _subscriptions: subscriptions,
        }
    }

    fn host(&self) -> Option<cef::BrowserHost> {
        self.browser.as_ref()?.host()
    }

    pub fn url(&self) -> String {
        self.state.borrow().url.clone()
    }

    pub fn title(&self) -> String {
        self.state.borrow().title.clone()
    }

    pub fn favicon(&self) -> Option<Arc<RenderImage>> {
        self.favicon.as_ref().map(|(_, image)| image.clone())
    }

    pub fn is_loading(&self) -> bool {
        self.state.borrow().loading
    }

    pub fn can_go_back(&self) -> bool {
        self.state.borrow().can_go_back
    }

    pub fn can_go_forward(&self) -> bool {
        self.state.borrow().can_go_forward
    }

    pub fn load_url(&self, url: &str) {
        self.state.borrow_mut().url = url.to_string();
        if let Some(frame) = self.browser.as_ref().and_then(|browser| browser.main_frame()) {
            frame.load_url(Some(&url.into()));
        }
    }

    pub fn go_back(&self) {
        if let Some(browser) = &self.browser {
            browser.go_back();
        }
    }

    pub fn go_forward(&self) {
        if let Some(browser) = &self.browser {
            browser.go_forward();
        }
    }

    pub fn reload(&self) {
        if let Some(browser) = &self.browser {
            browser.reload();
        }
    }

    pub fn stop(&self) {
        if let Some(browser) = &self.browser {
            browser.stop_load();
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// Background tabs are hidden, so Chromium stops drawing them.
    pub fn set_hidden(&mut self, hidden: bool) {
        if hidden == self.hidden {
            return;
        }
        self.hidden = hidden;
        {
            let mut state = self.state.borrow_mut();
            if hidden {
                state.release_frame_buffers();
            }
            if let Some(page) = &mut state.page {
                page.set_visible(!hidden);
            }
        }
        if let Some(host) = self.host() {
            host.was_hidden(hidden as _);
            if !hidden {
                host.invalidate(cef::PaintElementType::VIEW);
            }
        }
    }

    /// Asks CEF to close the browser; it finishes asynchronously.
    pub fn close(&mut self) {
        if let Some(browser) = self.browser.take()
            && let Some(host) = browser.host()
        {
            host.close_browser(1);
        }
    }

    /// Picks up what CEF's handlers changed during the last pump.
    fn flush(&mut self, cx: &mut Context<Self>) {
        let (changed, new_frame, open_requests) = {
            let mut state = self.state.borrow_mut();
            (
                std::mem::take(&mut state.changed),
                std::mem::take(&mut state.new_frame),
                std::mem::take(&mut state.open_requests),
            )
        };
        if changed {
            self.update_favicon();
        }
        if changed || new_frame {
            cx.notify();
        }
        if changed {
            cx.emit(WebViewEvent::Changed);
        }
        for url in open_requests {
            cx.emit(WebViewEvent::OpenTab(url));
        }
    }

    fn update_favicon(&mut self) {
        let state = self.state.borrow();
        let current = state.favicon.as_ref().and(state.favicon_url.as_ref());
        if current == self.favicon.as_ref().map(|(url, _)| url) {
            return;
        }
        let new = current.zip(state.favicon.as_ref()).and_then(|(url, favicon)| {
            let buffer =
                image::RgbaImage::from_raw(favicon.width, favicon.height, favicon.bgra.clone())?;
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
            Some((url.clone(), image))
        });
        drop(state);
        if let Some((_, old)) = std::mem::replace(&mut self.favicon, new) {
            self.stale_images.push(old);
        }
    }

    /// Takes the newest frame from CEF, if any, and makes it drawable.
    fn take_frame(&mut self, window: &mut Window) {
        let (frame, scale) = {
            let mut state = self.state.borrow_mut();
            (state.frame.take(), state.scale.max(1.))
        };
        let device_size = match frame {
            None => return,
            Some(PaintedFrame::Gpu(texture, content_size)) => {
                gpui_wgpu::external_texture::set(self.placeholder.id, texture, content_size);
                self.showing_gpu_frame = true;
                content_size
            }
            Some(PaintedFrame::Cpu(bgra, width, height)) => {
                let Some(buffer) = image::RgbaImage::from_raw(width, height, bgra) else {
                    return;
                };
                let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                if let Some(old) = self.cpu_image.replace(image) {
                    // Frees the previous frame's atlas texture.
                    let _ = window.drop_image(old);
                }
                self.showing_gpu_frame = false;
                (width, height)
            }
        };
        self.frame_size = Some(size(
            px(device_size.0 as f32 / scale),
            px(device_size.1 as f32 / scale),
        ));
    }

    fn mouse_event(&self, position: Point<Pixels>, modifiers: u32) -> cef::MouseEvent {
        let (x, y) = self.state.borrow().origin;
        cef::MouseEvent {
            x: (f32::from(position.x) - x).round() as i32,
            y: (f32::from(position.y) - y).round() as i32,
            modifiers,
        }
    }

    fn send_click(&self, event: &cef::MouseEvent, button: MouseButton, up: bool, clicks: usize) {
        let button = match button {
            MouseButton::Left => cef::MouseButtonType::LEFT,
            MouseButton::Middle => cef::MouseButtonType::MIDDLE,
            MouseButton::Right => cef::MouseButtonType::RIGHT,
            _ => return,
        };
        if let Some(host) = self.host() {
            host.send_mouse_click_event(Some(event), button, up as _, clicks.max(1) as _);
        }
    }

    fn cursor_style(&self) -> CursorStyle {
        match self.state.borrow().cursor {
            1 => CursorStyle::Crosshair,
            2 => CursorStyle::PointingHand,
            3 => CursorStyle::IBeam,
            6 => CursorStyle::ResizeRight,
            7 => CursorStyle::ResizeUp,
            10 => CursorStyle::ResizeDown,
            13 => CursorStyle::ResizeLeft,
            8 | 12 | 16 => CursorStyle::ResizeUpRightDownLeft,
            9 | 11 | 17 => CursorStyle::ResizeUpLeftDownRight,
            14 => CursorStyle::ResizeUpDown,
            15 => CursorStyle::ResizeLeftRight,
            18 => CursorStyle::ResizeColumn,
            19 => CursorStyle::ResizeRow,
            30 => CursorStyle::IBeamCursorForVerticalLayout,
            32 => CursorStyle::ContextualMenu,
            33 => CursorStyle::DragLink,
            35 | 38 => CursorStyle::OperationNotAllowed,
            36 => CursorStyle::DragCopy,
            41 => CursorStyle::OpenHand,
            42 => CursorStyle::ClosedHand,
            _ => CursorStyle::Arrow,
        }
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        gpui_wgpu::external_texture::remove(self.placeholder.id);
        PAGES.with_borrow_mut(|pages| pages.remove(&self.placeholder.id));
        // CEF's handlers keep the state until the browser has closed; the
        // page must disappear now.
        self.state.borrow_mut().page = None;
        self.close();
    }
}

impl Render for WebView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.stale_images.drain(..) {
            let _ = window.drop_image(image);
        }
        self.take_frame(window);
        crate::profile::add(crate::profile::Counter::Render, Default::default());

        let image = if self.showing_gpu_frame {
            Some(self.placeholder.clone())
        } else {
            self.cpu_image.clone()
        };
        let frame_size = self.frame_size;
        let state = self.state.clone();
        let host = self.host();

        div()
            .id("webview")
            .size_full()
            .overflow_hidden()
            .bg(gpui::white())
            .track_focus(&self.focus)
            .cursor(self.cursor_style())
            .child(
                canvas(
                    // Keep CEF's view size and our origin in step with layout.
                    move |bounds, window, _| {
                        let view_size = (
                            f32::from(bounds.size.width).round() as i32,
                            f32::from(bounds.size.height).round() as i32,
                        );
                        let scale = window.scale_factor();
                        let (resized, rescaled) = {
                            let mut state = state.borrow_mut();
                            state.origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                            let resized = state.view_size != view_size;
                            let rescaled = state.scale != scale;
                            state.view_size = view_size;
                            state.scale = scale;
                            if state.page_wanted && state.page.is_none() {
                                match PageSurface::new(window) {
                                    Ok(page) => state.page = page,
                                    Err(error) => {
                                        state.page_wanted = false;
                                        eprintln!("browser: GPUI draws pages itself: {error}");
                                    }
                                }
                            }
                            let origin = state.origin;
                            if let Some(page) = &mut state.page {
                                page.set_view(
                                    origin,
                                    (f32::from(bounds.size.width), f32::from(bounds.size.height)),
                                    scale,
                                );
                            }
                            (resized, rescaled)
                        };
                        if let Some(host) = &host {
                            if rescaled {
                                host.notify_screen_info_changed();
                            }
                            if resized || rescaled {
                                host.was_resized();
                            }
                        }
                    },
                    move |bounds, _, window, _| {
                        let Some(image) = image else { return };
                        // Draw at the frame's own size, anchored top-left: the
                        // last frame stays sharp while a resize is pending.
                        let image_bounds =
                            Bounds::new(bounds.origin, frame_size.unwrap_or(bounds.size));
                        let _ = window.paint_image(
                            bounds,
                            image_bounds,
                            Corners::default(),
                            image,
                            0,
                            false,
                        );
                    },
                )
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                let flags = keys::modifiers(&event.modifiers, event.pressed_button);
                let mouse = this.mouse_event(event.position, flags);
                if let Some(host) = this.host() {
                    host.send_mouse_move_event(Some(&mouse), 0);
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, window, _| {
                if !hovered {
                    let mouse = this.mouse_event(window.mouse_position(), 0);
                    if let Some(host) = this.host() {
                        host.send_mouse_move_event(Some(&mouse), 1);
                    }
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                let delta = event.delta.pixel_delta(px(40.));
                let mouse = this.mouse_event(event.position, keys::modifiers(&event.modifiers, None));
                if let Some(host) = this.host() {
                    host.send_mouse_wheel_event(
                        Some(&mouse),
                        f32::from(delta.x).round() as i32,
                        f32::from(delta.y).round() as i32,
                    );
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if let Some(host) = this.host() {
                    for key in keys::key_events(&event.keystroke, true, event.is_held) {
                        host.send_key_event(Some(&key));
                    }
                }
                cx.stop_propagation();
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                if let Some(host) = this.host() {
                    for key in keys::key_events(&event.keystroke, false, false) {
                        host.send_key_event(Some(&key));
                    }
                }
                cx.stop_propagation();
            }))
    }
}

impl WebView {
    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let flags = keys::modifiers(&event.modifiers, Some(event.button));
        let mouse = self.mouse_event(event.position, flags);
        self.send_click(&mouse, event.button, false, event.click_count);
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        let mouse = self.mouse_event(event.position, keys::modifiers(&event.modifiers, None));
        self.send_click(&mouse, event.button, true, event.click_count);
    }
}

/// Lets every web view pick up what CEF's handlers changed. Runs after each
/// CEF pump.
pub fn flush_all(cx: &mut App) {
    let views = cx.default_global::<WebViews>().0.clone();
    for view in views {
        let _ = view.update(cx, |view, cx| view.flush(cx));
    }
    cx.default_global::<WebViews>()
        .0
        .retain(|view| view.upgrade().is_some());
}

/// Asks every browser to close (before quitting).
pub fn close_all(cx: &mut App) {
    let views = cx.default_global::<WebViews>().0.clone();
    for view in views {
        let _ = view.update(cx, |view, _| view.close());
    }
}
