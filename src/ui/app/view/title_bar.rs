//! The title bar: the app's name, what is playing, and the file finder's button.

use super::*;

impl MediaPlayer {
    pub(super) fn render_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = self.show.read(cx).shown.player.as_ref().map(|p| p.info().title.clone()).or_else(|| {
            self.show.read(cx).tabs.current.and_then(|ix| self.show.read(cx).playlist.entries.get(ix)).map(|p| file_name(p))
        });
        div()
            .id("title-bar")
            .h(px(34.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .bg(Theme::title_bar_bg())
            .border_b_1()
            .border_color(Theme::border_variant())
            .pl(if cfg!(target_os = "macos") { px(80.) } else { px(12.) })
            .pr(px(8.))
            .on_click(|e: &ClickEvent, window, _| {
                if e.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_sm()
                    .min_w_0()
                    .child(div().text_color(Theme::text()).font_weight(FontWeight::MEDIUM).child("Airsplice Player"))
                    .when_some(title, |el, title| {
                        el.child(icon(Icon::ChevronRight, px(12.), Theme::text_placeholder()))
                            .child(div().text_color(Theme::text_muted()).overflow_hidden().whitespace_nowrap().child(title))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(icon_button("tb-find", Icon::Search, false, cx.listener(|this, _, window, cx| {
                        this.open_picker(PickerKind::Files, window, cx)
                    }))),
            )
            .into_any_element()
    }
}
