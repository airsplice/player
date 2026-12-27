//! The settings' sharing section: the canvas size, and a row for each
//! output to other apps and the network.

use super::*;
use super::super::settings::RowMap;
use super::super::sharing::size_label;
use crate::output::Kind;

impl MediaPlayer {
    pub(super) fn render_sharing_settings(&self, map: RowMap, selected: usize, typed: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        // The name: the playlist's, typed here (empty for the player's own).
        let name_ix = map.name();
        let editing = selected == name_ix && typed.is_some();
        let shown = if editing { typed.unwrap_or("").to_string() } else { self.show.read(cx).playlist.name.clone().unwrap_or_default() };
        let name_row = div()
            .id("sharing-name-row")
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(4.))
            .text_sm()
            .when(selected == name_ix, |el| el.bg(Theme::selected()))
            .child(div().w(px(120.)).flex_none().text_color(Theme::text()).child("Name"))
            .child(
                div()
                    .id("sharing-name")
                    .debug_selector(|| "sharing-name".into())
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if editing { Theme::accent() } else { Theme::border_variant() })
                    .cursor_text()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !matches!(this.settings.as_ref(), Some(s) if s.selected == name_ix && s.typed.is_some()) {
                            this.settings_select(name_ix);
                            this.settings_toggle(name_ix, window, cx);
                        }
                    }))
                    .map(|el| {
                        if shown.is_empty() && !editing {
                            el.child(one_line(div().text_color(Theme::text_placeholder())).child(crate::output::NAME))
                        } else {
                            el.child(div().flex().items_center().min_w_0().overflow_hidden().whitespace_nowrap().text_color(Theme::text()).child(shown.clone()).when(editing, |el| el.child(caret())))
                        }
                    }),
            );
        let size_ix = map.sharing();
        let size_row = div()
            .id("sharing-size")
            .debug_selector(|| "sharing-size".into())
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(4.))
            .text_sm()
            .when(selected == size_ix, |el| el.bg(Theme::selected()))
            .child(one_line(div().text_color(Theme::text()).child("Size")))
            .child(icon_button("sharing-smaller", Icon::Minus, false, cx.listener(move |this, _, window, cx| {
                this.settings_select(size_ix);
                this.settings_adjust(-1, window, cx)
            })))
            .child(
                div()
                    .w(px(96.))
                    .h(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(Theme::border_variant())
                    .text_color(Theme::text())
                    .child(size_label(self.show.read(cx).sharing.size)),
            )
            .child(icon_button("sharing-larger", Icon::Plus, false, cx.listener(move |this, _, window, cx| {
                this.settings_select(size_ix);
                this.settings_adjust(1, window, cx)
            })));

        let rows = Kind::available().into_iter().map(|kind| {
            let ix = map.output(kind);
            let on = self.show.read(cx).sharing.chosen.contains(&kind);
            let selector = format!("sharing-{kind:?}").to_lowercase();
            let detail = match kind {
                Kind::Syphon => "Apps on this Mac",
                Kind::Spout => "Apps on this PC",
                Kind::Omt => "Network",
            };
            let problem = self.show.read(cx).sharing.problems.get(&kind).cloned();
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(("sharing-choice", ix))
                        .debug_selector(move || selector.clone())
                        .h(px(32.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(px(4.))
                        .text_sm()
                        .when(ix == selected, |el| el.bg(Theme::selected()))
                        .hover(|s| s.bg(Theme::hover()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| this.settings_toggle(ix, window, cx)))
                        .child(checkbox(on, true))
                        .child(one_line(div().text_color(Theme::text()).child(kind.label())))
                        .child(div().flex_none().text_xs().text_color(Theme::text_placeholder()).child(detail)),
                )
                .when_some(problem.filter(|_| on), |el, p| {
                    el.child(div().px(px(8.)).pb(px(4.)).text_xs().text_color(Theme::warning()).child(p))
                })
        });

        div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Sharing"))
            .child(div().pb(px(6.)).text_xs().text_color(Theme::text_muted()).child(format!("Shared as {}", self.show.read(cx).sharing.name.name)))
            .child(name_row)
            .child(size_row)
            .children(rows)
            .into_any_element()
    }
}
