//! The page's context menu, drawn like the toolbar: rows as tall as a tab,
//! spaced like the buttons in a pill, each highlighted under the pointer
//! like an inactive tab, but with less rounded corners.

use crate::{
    browser::{TAB_HEIGHT, TAB_INSET, TAB_PADDING},
    theme::Look,
    toolbar,
};
use gpui_kit::*;
use std::rc::Rc;

/// The menu's corners, and its rows', which follow them in by `TAB_INSET`.
const RADIUS: f32 = 12.;
const ROW_RADIUS: f32 = RADIUS - TAB_INSET;

type Action = Rc<dyn Fn(&mut Window, &mut App)>;

/// A menu of commands. Closes (emits [`DismissEvent`]) when one is chosen,
/// on Escape, or on a click elsewhere.
pub struct ContextMenu {
    items: Vec<(SharedString, Action)>,
    focus: FocusHandle,
}

impl ContextMenu {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            items: Vec::new(),
            focus: cx.focus_handle(),
        }
    }

    /// Adds a row that runs `action` once the menu has closed.
    pub fn item(
        mut self,
        label: impl Into<SharedString>,
        action: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.items.push((label.into(), Rc::new(action)));
        self
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for ContextMenu {}

impl Focusable for ContextMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ContextMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = cx.global::<Look>().clone();
        let (hover, strong) = (look.hover, look.text_strong);
        let rows = self.items.iter().enumerate().map(|(ix, (label, action))| {
            let action = action.clone();
            div()
                .id(ix)
                .flex()
                .items_center()
                .h(px(TAB_HEIGHT))
                // As far in as an inactive tab's title from its end.
                .px(px(TAB_PADDING + 5.))
                .rounded(px(ROW_RADIUS))
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(move |style| style.bg(hover).text_color(strong))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss(cx);
                    action(window, cx);
                }))
                .child(label.clone())
        });
        div()
            .track_focus(&self.focus)
            .occlude()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.dismiss(cx);
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| this.dismiss(cx)))
            .flex()
            .flex_col()
            .p(px(TAB_INSET))
            .gap(px(toolbar::PILL_PADDING))
            .rounded(px(RADIUS))
            .bg(look.pill)
            .shadow_md()
            .font_family(look.font_family.clone())
            .text_size(toolbar::text_size(&look))
            .text_color(look.text)
            .children(rows)
    }
}
