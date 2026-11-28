//! The settings' sharing section: the canvas size, and a row for each
//! output to other apps and the network.

use super::*;
use super::super::settings::RowMap;
use super::super::sharing::size_label;
use crate::output::Kind;

impl MediaPlayer {
    pub(super) fn render_sharing_settings(&self, map: RowMap, selected: usize, cx: &mut Context<Self>) -> AnyElement {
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
                    .child(size_label(self.sharing.size)),
            )
            .child(icon_button("sharing-larger", Icon::Plus, false, cx.listener(move |this, _, window, cx| {
                this.settings_select(size_ix);
                this.settings_adjust(1, window, cx)
            })));

        let rows = Kind::available().into_iter().map(|kind| {
            let ix = map.output(kind);
            let on = self.sharing.chosen.contains(&kind);
            let selector = format!("sharing-{kind:?}").to_lowercase();
            let detail = match kind {
                Kind::Syphon => "Apps on this Mac",
                Kind::Spout => "Apps on this PC",
                Kind::Omt | Kind::Ndi => "Network",
            };
            let problem = self.sharing.problems.get(&kind).cloned();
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
                    // NDI not installed: where to get it.
                    let get = (kind == Kind::Ndi).then(|| {
                        div()
                            .id("ndi-download")
                            .debug_selector(|| "ndi-download".into())
                            .text_color(Theme::accent())
                            .cursor_pointer()
                            .on_click(|_, _, cx| cx.open_url(crate::output::ndi::DOWNLOAD))
                            .child("Get the NDI Runtime")
                    });
                    el.child(div().px(px(8.)).pb(px(4.)).flex().gap(px(6.)).text_xs().text_color(Theme::warning()).child(p).children(get))
                })
        });

        // NDI's terms: a link to ndi.video beside where it is chosen, and
        // the trademark notice.
        let ndi_notice = div()
            .px(px(8.))
            .pt(px(6.))
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .text_xs()
            .text_color(Theme::text_placeholder())
            .child("NDI® is a registered trademark of Vizrt NDI AB.")
            .child(
                div()
                    .id("ndi-link")
                    .text_color(Theme::accent())
                    .cursor_pointer()
                    .on_click(|_, _, cx| cx.open_url("https://ndi.video"))
                    .child("ndi.video"),
            );

        div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Sharing"))
            .child(div().pb(px(6.)).text_xs().text_color(Theme::text_muted()).child("Send video and sound to other apps and the network."))
            .child(size_row)
            .children(rows)
            .child(ndi_notice)
            .into_any_element()
    }
}
