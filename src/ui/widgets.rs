//! The small widgets the window is built from: icons, buttons, sliders,
//! level meters, a text caret, a tick box, and one-line text.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{App, Bounds, ClickEvent, Div, Pixels, Window, canvas, div, px, svg};

use super::icons::Icon;
use super::theme::Theme;

/// `text` on one line, filling the rest of its row and cut off at its edge
/// when it does not fit: no ellipsis.
pub(super) fn one_line(text: Div) -> Div {
    text.flex_1().min_w_0().overflow_hidden().whitespace_nowrap()
}

pub(super) fn icon(icon: Icon, size: Pixels, color: gpui::Hsla) -> impl IntoElement {
    svg().path(icon.path()).size(size).flex_none().text_color(color)
}

pub(super) fn icon_button(
    id: impl Into<gpui::ElementId>,
    glyph: Icon,
    toggled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .when(toggled, |el| el.bg(Theme::selected()))
        .hover(|s| s.bg(Theme::hover()))
        .cursor_pointer()
        .on_click(on_click)
        .child(icon(glyph, px(14.), if toggled { Theme::accent() } else { Theme::text_muted() }))
}

/// A Zed-styled horizontal slider. Its track bounds are recorded during
/// layout so mouse positions can be mapped to a fraction.
pub(super) fn slider(
    id: &'static str,
    fraction: f32,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    enabled: bool,
    active: bool,
) -> gpui::Stateful<Div> {
    let fraction = fraction.clamp(0.0, 1.0);
    div()
        .id(id)
        .group(id)
        .h(px(16.))
        .flex()
        .items_center()
        .when(enabled, |el| el.cursor_pointer())
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(Theme::track())
                .child(canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
                .child(div().absolute().left_0().top_0().h_full().w(gpui::relative(fraction)).rounded_full().bg(if enabled {
                    Theme::accent()
                } else {
                    Theme::track()
                }))
                .when(enabled, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(-4.))
                            .left(gpui::relative(fraction))
                            .ml(px(-6.))
                            .size(px(12.))
                            .rounded_full()
                            .bg(Theme::text())
                            .when(!active, |k| k.invisible().group_hover(id, |s| s.visible())),
                    )
                }),
        )
}

pub(super) fn meter(level: f32) -> impl IntoElement {
    let db = 20.0 * level.max(1e-5).log10();
    let fraction = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let color = if db > -3.0 {
        Theme::error()
    } else if db > -12.0 {
        Theme::warning()
    } else {
        Theme::success()
    };
    div()
        .my(px(3.))
        .h(px(6.))
        .w_full()
        .rounded_full()
        .bg(Theme::track())
        .child(div().h_full().w(gpui::relative(fraction)).rounded_full().bg(color))
}

pub(super) fn caret() -> impl IntoElement {
    div().w(px(1.5)).h(px(18.)).mx(px(1.)).bg(Theme::accent())
}

/// A tick box; dim when it can't be changed.
pub(super) fn checkbox(on: bool, enabled: bool) -> Div {
    div()
        .size(px(14.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .border_color(if on { Theme::accent() } else { Theme::border() })
        .when(!enabled, |el| el.opacity(0.4))
        .when(on, |el| el.bg(Theme::accent()).child(icon(Icon::Check, px(12.), Theme::editor_bg())))
}
