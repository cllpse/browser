//! CEF side of a web view: the handlers for one browser, and the state they
//! share with the GPUI view (`webview.rs`).
//!
//! With `external_message_pump`, CEF's UI thread is our main thread: every
//! handler here runs inside `cef::do_message_loop_work` (see `cef_app.rs`),
//! so state is shared through `Rc<RefCell>`. Never hold a borrow of it
//! across a CEF call, because CEF may call back into a handler synchronously.

use crate::{
    dmabuf::FrameTexture,
    corners,
    subsurface::{self, PageSurface},
};
use cef::{rc::Rc as _, *};
use gpui_wgpu::wgpu;
use std::{
    cell::RefCell,
    rc::Rc as StdRc,
    sync::atomic::{AtomicUsize, Ordering},
};

/// Browsers created and not yet closed; shutdown waits for this to reach 0.
pub static OPEN_BROWSERS: AtomicUsize = AtomicUsize::new(0);

/// A frame from CEF, waiting for the view to show it.
pub enum PaintedFrame {
    /// GPU path (`on_accelerated_paint`): a texture on GPUI's device, and the
    /// visible part of it (width, height) in device pixels.
    Gpu(wgpu::Texture, (u32, u32)),
    /// CPU path (`on_paint`): BGRA pixels, width, height.
    Cpu(Vec<u8>, u32, u32),
}

/// What a right-click in the page was on, for the view's own menu.
pub struct ContextMenuRequest {
    /// Where, in DIPs from the view's top-left corner.
    pub position: (i32, i32),
    /// The selected text, if any.
    pub selection: String,
    /// The link clicked, if any.
    pub link: Option<String>,
    /// The frame clicked in, which has the selection.
    pub frame: Option<Frame>,
}

/// State shared between a browser's CEF handlers and its GPUI view.
#[derive(Default)]
pub struct State {
    /// View size in DIPs and the device scale factor, reported to CEF: the
    /// display's scale times the page zoom (see `webview.rs`).
    pub view_size: (i32, i32),
    pub scale: f32,
    /// Window position of the view's top-left corner, for mouse events.
    pub origin: (f32, f32),

    /// Newest frame, taken by the view when it renders.
    pub frame: Option<PaintedFrame>,
    frame_texture: Option<FrameTexture>,
    import_error_logged: bool,
    /// Shows GPU frames over the view, so GPUI needn't draw them (see
    /// `subsurface.rs`); created by the view once it's on screen.
    pub page: Option<PageSurface>,
    /// Whether to use `page` (cleared if it can't be created).
    pub page_wanted: bool,

    pub url: String,
    pub title: String,
    /// Where the page's favicon is, as the page last said.
    pub favicon_url: Option<String>,
    /// The newest favicon downloaded from `favicon_url`. Until the page's
    /// own arrives, an earlier page's on the same site (so going from page
    /// to page there doesn't flash the dotted circle).
    pub favicon: Option<Favicon>,
    /// The host of the page the main frame shows. Not `url`'s: that's set to
    /// a typed address before it loads.
    pub page_host: Option<String>,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// `cef_cursor_type_t` of the cursor the page wants.
    pub cursor: i32,

    /// Pages this browser asked to open (`target=_blank`, `window.open`), and
    /// links Ctrl+Shift+clicked: tabs that come to the front.
    pub open_requests: Vec<String>,
    /// Links Ctrl+clicked or middle-clicked: tabs that open behind.
    pub link_requests: Vec<String>,
    /// The page was right-clicked: the menu to show.
    pub context_menu: Option<ContextMenuRequest>,
    /// Something above changed since the view last looked.
    pub changed: bool,
    /// A new frame arrived since the view last looked.
    pub new_frame: bool,
    /// The page's frames that are playing sound (see `audio.rs`).
    pub audible: crate::audio::Audible,
    /// Where GPUI draws the page's corners under its subsurface (see
    /// `corners.rs`), in the frame's pixels; set as the view is laid out.
    pub corner_squares: Vec<(i32, i32, i32, i32)>,
    /// A frame shown through the subsurface changed one of them since GPUI
    /// last drew.
    pub corners_changed: bool,
}

impl State {
    /// Lets go of the browser's frame buffers while it's hidden.
    pub fn release_frame_buffers(&mut self) {
        if let Some(texture) = &mut self.frame_texture {
            texture.release_imports();
        }
    }
}

pub type SharedState = StdRc<RefCell<State>>;

/// A decoded favicon: straight-alpha BGRA pixels (what GPUI images use),
/// and where they came from.
pub struct Favicon {
    pub url: String,
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone)]
struct Handlers {
    state: SharedState,
}

impl Handlers {
    fn update(&self, f: impl FnOnce(&mut State)) {
        let mut state = self.state.borrow_mut();
        f(&mut state);
        state.changed = true;
    }
}

wrap_render_handler! {
    struct RenderHandlerImpl {
        handlers: Handlers,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                let (width, height) = self.handlers.state.borrow().view_size;
                rect.width = width.max(1);
                rect.height = height.max(1);
            }
        }

        fn screen_info(
            &self,
            _browser: Option<&mut Browser>,
            screen_info: Option<&mut ScreenInfo>,
        ) -> ::std::os::raw::c_int {
            let Some(screen_info) = screen_info else {
                return 0;
            };
            screen_info.device_scale_factor = self.handlers.state.borrow().scale.max(1.);
            1
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            // Popup widgets (<select> menus) are not shown yet.
            if type_ != PaintElementType::VIEW || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let len = width as usize * height as usize * 4;
            // SAFETY: CEF passes width*height BGRA pixels, valid for this call.
            let bgra = unsafe { std::slice::from_raw_parts(buffer, len) }.to_vec();
            let mut state = self.handlers.state.borrow_mut();
            state.frame = Some(PaintedFrame::Cpu(bgra, width as u32, height as u32));
            state.new_frame = true;
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            let Some(info) = info else { return };
            if type_ != PaintElementType::VIEW {
                return;
            }
            let Some((device, queue)) = gpui_wgpu::external_texture::device() else {
                return;
            };
            let mut state = self.handlers.state.borrow_mut();
            let texture = state
                .frame_texture
                .get_or_insert_with(|| FrameTexture::new(device, queue));
            // SAFETY: inside on_accelerated_paint; CEF and GPUI share the GPU
            // and Vulkan driver.
            match unsafe { texture.update(info) } {
                Ok(frame) => {
                    let showed_page = state.page.as_ref().is_some_and(PageSurface::shows_page);
                    let shown = state.page.as_mut().is_some_and(|page| {
                        let plane = &info.planes[0];
                        let update = &info.extra.capture_update_rect;
                        page.present(&subsurface::Frame {
                            key: frame.key,
                            // SAFETY: CEF keeps the fd open during this call.
                            fd: unsafe { std::os::fd::BorrowedFd::borrow_raw(plane.fd) },
                            offset: plane.offset as u32,
                            stride: plane.stride,
                            modifier: frame.modifier,
                            format: frame.drm_format,
                            size: frame.size,
                            content: frame.content_size,
                            damage: (info.extra.has_capture_update_rect != 0)
                                .then_some((update.x, update.y, update.width, update.height)),
                        })
                    });
                    // Kept either way: GPUI draws it if the page gets covered.
                    state.frame = Some(PaintedFrame::Gpu(frame.texture, frame.content_size));
                    // GPUI draws this frame, or starts or stops drawing
                    // under the subsurface.
                    let shows_page = state.page.as_ref().is_some_and(PageSurface::shows_page);
                    state.new_frame = !shown || shows_page != showed_page;
                    // GPUI's copy of the page's corners is out of date.
                    if shown && !state.corner_squares.is_empty() {
                        let update = &info.extra.capture_update_rect;
                        let damage = (info.extra.has_capture_update_rect != 0)
                            .then_some((update.x, update.y, update.width, update.height));
                        state.corners_changed |= damage.is_none_or(|damage| {
                            state.corner_squares.iter().any(|&square| corners::overlap(damage, square))
                        });
                    }
                }
                Err(error) => {
                    if !state.import_error_logged {
                        state.import_error_logged = true;
                        eprintln!("browser: can't show a GPU frame: {error}");
                    }
                }
            }
        }
    }
}

wrap_display_handler! {
    struct DisplayHandlerImpl {
        handlers: Handlers,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if frame.is_some_and(|frame| frame.is_main() != 0) {
                let url = url.map(|url| url.to_string()).unwrap_or_default();
                self.handlers.update(|state| {
                    // A different site: its favicon (if any) is announced
                    // anew, and the last one's doesn't stay meanwhile.
                    let host = host_of(&url);
                    if host != state.page_host {
                        state.favicon_url = None;
                        state.favicon = None;
                        state.page_host = host;
                    }
                    state.url = url;
                });
            }
        }

        fn on_console_message(
            &self,
            browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            _source: Option<&CefString>,
            _line: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            // The ad blocker's and the sound watcher's page scripts talk
            // through the console.
            let (Some(browser), Some(message)) = (browser, message) else {
                return 0;
            };
            let message = message.to_string();
            if let Some((frame, audible)) = crate::audio::report(&message) {
                let mut state = self.handlers.state.borrow_mut();
                let was = state.audible.any();
                state.audible.set(frame, audible);
                state.changed |= was != state.audible.any();
                return 1;
            }
            crate::adblock::on_console_message(browser, &message) as _
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(|title| title.to_string()).unwrap_or_default();
            self.handlers.update(|state| state.title = title);
        }

        fn on_favicon_urlchange(
            &self,
            browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let Some(url) = icon_urls.and_then(|list| first_string(list)) else {
                return;
            };
            self.handlers.update(|state| state.favicon_url = Some(url.clone()));
            // Chromium fetches it (with the page's cookies and cache) and
            // decodes it, .ico included.
            if let Some(host) = browser.and_then(|browser| browser.host()) {
                let mut callback = FaviconCallback::new(self.handlers.clone());
                host.download_image(Some(&url.as_str().into()), 1, 64, 0, Some(&mut callback));
            }
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: ::std::os::raw::c_ulong,
            type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>,
        ) -> ::std::os::raw::c_int {
            let cursor = *type_.as_ref() as i32;
            self.handlers.update(|state| state.cursor = cursor);
            // Handled: the view sets the cursor.
            1
        }
    }
}

wrap_download_image_callback! {
    struct FaviconCallback {
        handlers: Handlers,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(
            &self,
            image_url: Option<&CefString>,
            _http_status_code: ::std::os::raw::c_int,
            image: Option<&mut Image>,
        ) {
            let Some(url) = image_url.map(|url| url.to_string()) else {
                return;
            };
            let favicon = image.and_then(|image| {
                let (mut width, mut height) = (0, 0);
                let bitmap = image.as_bitmap(
                    1.,
                    ColorType::BGRA_8888,
                    AlphaType::POSTMULTIPLIED,
                    Some(&mut width),
                    Some(&mut height),
                )?;
                let mut bgra = vec![0; bitmap.size()];
                bitmap.data(Some(&mut bgra), 0);
                (width > 0 && height > 0 && bgra.len() == width as usize * height as usize * 4)
                    .then_some(Favicon {
                        url: url.clone(),
                        bgra,
                        width: width as u32,
                        height: height as u32,
                    })
            });
            self.handlers.update(|state| {
                // Ignore a download that a newer favicon replaced.
                if state.favicon_url.as_ref() == Some(&url) {
                    state.favicon = favicon;
                }
            });
        }
    }
}

wrap_load_handler! {
    struct LoadHandlerImpl {
        handlers: Handlers,
    }

    impl LoadHandler {
        fn on_load_start(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            if let Some(frame) = frame {
                crate::adblock::on_load_start(frame);
                crate::audio::on_load_start(frame);
                let id = CefString::from(&frame.identifier()).to_string();
                let main = frame.is_main() != 0;
                let mut state = self.handlers.state.borrow_mut();
                let was = state.audible.any();
                state.audible.loading(&id, main);
                state.changed |= was != state.audible.any();
            }
        }

        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            self.handlers.update(|state| {
                state.loading = is_loading != 0;
                state.can_go_back = can_go_back != 0;
                state.can_go_forward = can_go_forward != 0;
            });
        }
    }
}

wrap_life_span_handler! {
    struct LifeSpanHandlerImpl {
        handlers: Handlers,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            // New windows become tabs.
            if let Some(url) = target_url.map(|url| url.to_string()).filter(|url| !url.is_empty()) {
                self.handlers.update(|state| state.open_requests.push(url));
            }
            // Cancel the popup itself.
            1
        }

        fn on_after_created(&self, _browser: Option<&mut Browser>) {
            OPEN_BROWSERS.fetch_add(1, Ordering::SeqCst);
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            OPEN_BROWSERS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

wrap_context_menu_handler! {
    struct ContextMenuHandlerImpl {
        handlers: Handlers,
    }

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            // Chromium can't show its own menus for an off-screen browser;
            // the view shows one instead.
            if let Some(model) = model {
                model.clear();
            }
            let Some(params) = params else { return };
            let text = |value: CefStringUserfree| CefString::from(&value).to_string();
            let request = ContextMenuRequest {
                position: (params.xcoord(), params.ycoord()),
                selection: text(params.selection_text()),
                link: Some(text(params.link_url())).filter(|url| !url.is_empty()),
                frame: frame.map(|frame| frame.clone()),
            };
            self.handlers.update(|state| state.context_menu = Some(request));
        }
    }
}

wrap_request_handler! {
    struct RequestHandlerImpl {
        handlers: Handlers,
    }

    impl RequestHandler {
        // Links clicked to open elsewhere become tabs, and the page stays.
        // Requests themselves aren't handled here: the ad blocker checks them
        // through the request context (see adblock.rs).
        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let Some(url) = target_url.map(|url| url.to_string()).filter(|url| !url.is_empty())
            else {
                return 0;
            };
            if target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB {
                self.handlers.update(|state| state.link_requests.push(url));
            } else if target_disposition == WindowOpenDisposition::NEW_FOREGROUND_TAB {
                self.handlers.update(|state| state.open_requests.push(url));
            } else {
                return 0;
            }
            1
        }
    }
}

wrap_client! {
    struct ClientImpl {
        render: RenderHandler,
        display: DisplayHandler,
        load: LoadHandler,
        life_span: LifeSpanHandler,
        context_menu: ContextMenuHandler,
        request: RequestHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.context_menu.clone())
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request.clone())
        }
    }
}

/// Creates an off-screen browser for `url`. `shared_texture` selects the GPU
/// frame path; otherwise frames come through `on_paint` (CPU).
pub fn create_browser(
    state: SharedState,
    url: &str,
    frame_rate: i32,
    shared_texture: bool,
) -> Option<Browser> {
    let window_info = WindowInfo {
        windowless_rendering_enabled: 1,
        shared_texture_enabled: shared_texture as _,
        ..Default::default()
    };
    let settings = BrowserSettings {
        windowless_frame_rate: frame_rate,
        // Opaque white, like Chrome, where a page sets no background. CEF's
        // default (0) makes off-screen pages transparent there, which the
        // page's subsurface (XRGB, alpha ignored) shows as black.
        background_color: 0xFFFF_FFFF,
        ..Default::default()
    };
    let handlers = Handlers { state };
    let mut client = ClientImpl::new(
        RenderHandlerImpl::new(handlers.clone()),
        DisplayHandlerImpl::new(handlers.clone()),
        LoadHandlerImpl::new(handlers.clone()),
        LifeSpanHandlerImpl::new(handlers.clone()),
        ContextMenuHandlerImpl::new(handlers.clone()),
        RequestHandlerImpl::new(handlers),
    );
    // Checks requests against the ad blocker's lists.
    let mut context = crate::adblock::request_context();
    browser_host_create_browser_sync(
        Some(&window_info),
        Some(&mut client),
        Some(&url.into()),
        Some(&settings),
        None,
        context.as_mut(),
    )
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_string)
}

/// The first string in a list CEF owns (without taking ownership of it).
fn first_string(list: &mut CefStringList) -> Option<String> {
    let raw: *mut sys::_cef_string_list_t = list.into();
    // SAFETY: `raw` is CEF's list, valid for this callback; the value is
    // copied out before returning.
    unsafe {
        if raw.is_null() || sys::cef_string_list_size(raw) == 0 {
            return None;
        }
        let mut value = std::mem::zeroed();
        (sys::cef_string_list_value(raw, 0, &mut value) > 0)
            .then(|| CefString::from(std::ptr::from_ref(&value)).to_string())
            .filter(|url| !url.is_empty())
    }
}
