//! The toolbar's pieces: on the left back, forward and reload; in the
//! middle the tabs; on the right new tab, bookmarks and history, each group
//! in a pill. This module holds the icons (`assets/icons`, Material Symbols)
//! and the shared pieces; `browser.rs` lays them out, and the colors and
//! font come from the desktop's theme (`theme.rs`).
//!
//! Sizes are a 56 px high design at 1.25×, each rounded to a whole pixel:
//! on a display at scale 1, an edge between pixels is drawn blurred. The
//! tabs' icons are 24 px rather than 25, the size Material Symbols are drawn
//! for, which also keeps a 20 px favicon centered on a whole pixel. Inside
//! the pills, every gap is 4 px, and buttons and tabs fill the rest.

use crate::theme::Look;
use gpui_kit::{prelude::FluentBuilder as _, *};
use std::borrow::Cow;

/// The toolbar's height, in logical pixels.
pub const HEIGHT: f32 = 70.;

/// The pills' height. They're fully rounded.
pub const PILL_HEIGHT: f32 = 50.;

/// Inside a pill: between its edges and the buttons or tabs in it, and
/// between them.
pub const PILL_PADDING: f32 = 4.;

/// A round button, as tall as a tab, and its icon.
const BUTTON: f32 = PILL_HEIGHT - 2. * PILL_PADDING;
const BUTTON_ICON: f32 = 30.;

/// A pill of three buttons, as on either side of the tabs.
pub const BUTTON_PILL_WIDTH: f32 = 4. * PILL_PADDING + 3. * BUTTON;

/// A tab's icons: bookmark, close, and the slot its favicon sits in.
pub const TAB_ICON: f32 = 24.;

/// A favicon.
pub const FAVICON: f32 = 20.;

/// The toolbar's text, relative to the theme's size: less than the rest of
/// the toolbar grew by.
const TEXT_SCALE: f32 = 1.125;

/// The toolbar's text size: the theme's, scaled by `TEXT_SCALE` and rounded
/// to a whole pixel.
pub fn text_size(look: &Look) -> Pixels {
    (look.font_size * TEXT_SCALE).round()
}

#[derive(Clone, Copy)]
pub enum Icon {
    Back,
    Forward,
    Reload,
    Stop,
    NewTab,
    Bookmarks,
    History,
    Bookmark,
    BookmarkFilled,
    Close,
    /// On an inactive tab playing sound.
    Sound,
    /// On a new tab, before it has a page.
    NewTabPage,
    /// In place of a page's favicon while it has none.
    NoFavicon,
}

impl Icon {
    fn path(self) -> &'static str {
        match self {
            Icon::Back => "browser/back.svg",
            Icon::Forward => "browser/forward.svg",
            Icon::Reload => "browser/reload.svg",
            Icon::Stop | Icon::Close => "browser/close.svg",
            Icon::NewTab => "browser/new-tab.svg",
            Icon::Bookmarks => "browser/bookmarks.svg",
            Icon::History => "browser/history.svg",
            Icon::Bookmark => "browser/bookmark.svg",
            Icon::BookmarkFilled => "browser/bookmark-filled.svg",
            Icon::Sound => "browser/sound.svg",
            Icon::NewTabPage => "browser/new-tab-page.svg",
            Icon::NoFavicon => "browser/no-favicon.svg",
        }
    }
}

/// `icon` at `size` logical pixels. Give it a `text_color`: GPUI draws an
/// SVG in its own text color, not an inherited one.
pub fn icon(icon: Icon, size: f32) -> Svg {
    svg().path(icon.path()).flex_none().size(px(size))
}

/// GPUI Kit's icons plus the toolbar's.
pub struct Assets;

const ICONS: &[(&str, &[u8])] = &[
    (
        "browser/back.svg",
        include_bytes!("../assets/icons/back.svg"),
    ),
    (
        "browser/forward.svg",
        include_bytes!("../assets/icons/forward.svg"),
    ),
    (
        "browser/reload.svg",
        include_bytes!("../assets/icons/reload.svg"),
    ),
    (
        "browser/close.svg",
        include_bytes!("../assets/icons/close.svg"),
    ),
    (
        "browser/new-tab.svg",
        include_bytes!("../assets/icons/new-tab.svg"),
    ),
    (
        "browser/bookmarks.svg",
        include_bytes!("../assets/icons/bookmarks.svg"),
    ),
    (
        "browser/history.svg",
        include_bytes!("../assets/icons/history.svg"),
    ),
    (
        "browser/bookmark.svg",
        include_bytes!("../assets/icons/bookmark.svg"),
    ),
    (
        "browser/sound.svg",
        include_bytes!("../assets/icons/sound.svg"),
    ),
    (
        "browser/new-tab-page.svg",
        include_bytes!("../assets/icons/new-tab-page.svg"),
    ),
    (
        "browser/no-favicon.svg",
        include_bytes!("../assets/icons/no-favicon.svg"),
    ),
    (
        "browser/bookmark-filled.svg",
        include_bytes!("../assets/icons/bookmark-filled.svg"),
    ),
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ICONS.iter().find(|(name, _)| *name == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// A fully rounded group of controls.
pub fn pill(look: &Look) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(PILL_HEIGHT))
        .rounded(px(PILL_HEIGHT / 2.))
        .bg(look.pill)
}

/// A round button with an icon. Disabled buttons are dimmed and
/// don't react to the pointer; give enabled ones an `on_click`.
pub fn icon_button(id: &'static str, glyph: Icon, enabled: bool, look: &Look) -> Stateful<Div> {
    let (hover, strong) = (look.hover, look.text_strong);
    div()
        .id(id)
        .group(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(BUTTON))
        .rounded_full()
        .when(enabled, |this| {
            this.cursor_pointer().hover(move |style| style.bg(hover))
        })
        .child(
            icon(glyph, BUTTON_ICON)
                .text_color(if enabled { look.text } else { look.disabled })
                .when(enabled, |this| {
                    this.group_hover(id, move |style| style.text_color(strong))
                }),
        )
}
