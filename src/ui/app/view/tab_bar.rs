//! The tab bar above the stage.

use super::*;

impl MediaPlayer {
    pub(super) fn render_tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let tabs = self.tabs.open.iter().enumerate().map(|(ix, tab)| {
            let active = self.tabs.active == Some(ix);
            let (player, ended) = if active {
                (self.shown.player.as_ref(), self.shown.ended)
            } else {
                tab.parked.as_ref().map_or((None, false), |l| (l.player.as_ref(), l.ended))
            };
            let playing = active && !ended && player.is_some_and(|p| !p.is_paused());
            let glyph = if playing {
                Icon::Play
            } else if player.is_some_and(|p| p.info().video.is_some()) {
                Icon::Film
            } else {
                Icon::Music
            };
            let group = SharedString::from(format!("tab-{ix}"));
            div()
                .id(("tab", ix))
                .group(group.clone())
                .h_full()
                .max_w(px(220.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .pl(px(12.))
                .pr(px(6.))
                .border_r_1()
                .border_color(Theme::border())
                .text_sm()
                .cursor_pointer()
                .when(active, |el| el.bg(Theme::tab_active_bg()).text_color(Theme::text()))
                .when(!active, |el| el.text_color(Theme::text_muted()).hover(|s| s.bg(Theme::hover())))
                .on_click(cx.listener(move |this, _, window, cx| this.activate_tab(ix, window, cx)))
                .child(icon(glyph, px(14.), if playing { Theme::accent() } else { Theme::text_muted() }))
                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().child(self.playlist.display_name(&tab.path)))
                .child(
                    div().when(!active, |el| el.invisible().group_hover(group, |s| s.visible())).child(icon_button(
                        ("tab-close", ix),
                        Icon::Close,
                        false,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(ix, window, cx);
                        }),
                    )),
                )
        });
        div()
            .id("tab-bar")
            .h(px(32.))
            .flex_none()
            .flex()
            .overflow_x_scroll()
            .bg(Theme::tab_bar_bg())
            .border_b_1()
            .border_color(Theme::border())
            .children(tabs)
            .into_any_element()
    }
}
