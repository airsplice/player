//! The stage: the picture (two during a dissolve), or what is playing, or a welcome.

use super::*;

impl MediaPlayer {
    pub(super) fn render_stage(&self, cx: &mut Context<Self>) -> AnyElement {
        let layers = self.show.read(cx).layers(false);
        let intensity = self.show.read(cx).intensity();
        if !layers.is_empty() {
            let top = layers.len() - 1;
            return div()
                .id("video")
                .debug_selector(|| "video".into())
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .on_click(cx.listener(|this, e: &ClickEvent, window, cx| this.stage_clicked(e.click_count(), window, cx)))
                // One layer, or two during a dissolve (the new picture fading
                // in over the old). Each is absolutely placed, so the image's
                // box is exactly the stage whatever its shape: in the flex
                // layout a tall picture's box grew past the stage and was
                // cropped. Black only where the picture does not reach:
                // nothing under the stage paints a background (see
                // `letterbox`).
                .children(layers.into_iter().enumerate().map(|(i, (frame, opacity))| {
                    div()
                        .absolute()
                        .inset_0()
                        .size_full()
                        .when(opacity < 1.0, |el| el.opacity(opacity))
                        .child(letterbox::bars(&frame))
                        .child(
                            div()
                                .when(i == top, |el| el.debug_selector(|| "video-frame".into()))
                                .absolute()
                                .inset_0()
                                .size_full()
                                .child(frame.element()),
                        )
                }))
                // Dimmed by a remote: black over the picture.
                .when(intensity < 1.0, |el| {
                    el.child(div().debug_selector(|| "intensity".into()).absolute().inset_0().bg(gpui::black()).opacity(1.0 - intensity))
                })
                .into_any_element();
        }
        let content: AnyElement = match (&self.show.read(cx).shown.player, &self.show.read(cx).shown.error) {
            (Some(player), _) => {
                let info = player.info();
                let art: AnyElement = match &self.show.read(cx).shown.cover {
                    Some(cover) => img(cover.clone()).size(px(220.)).rounded(px(8.)).object_fit(ObjectFit::Cover).into_any_element(),
                    None => div()
                        .size(px(220.))
                        .rounded(px(8.))
                        .bg(Theme::panel_bg())
                        .border_1()
                        .border_color(Theme::border_variant())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(if info.video.is_some() { Icon::Film } else { Icon::Music }, px(64.), Theme::text_placeholder()))
                        .into_any_element(),
                };
                let byline = [info.artist.clone(), info.album.clone()].into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.))
                    .max_w(px(520.))
                    .child(art)
                    .child(div().mt(px(8.)).text_xl().text_color(Theme::text()).text_center().child(info.title.clone()))
                    .when(!byline.is_empty(), |el| el.child(div().text_color(Theme::text_muted()).text_center().child(byline)))
                    .when_some(self.show.read(cx).shown.error.clone(), |el, e| el.child(div().text_sm().text_color(Theme::warning()).text_center().child(e)))
                    .into_any_element()
            }
            (None, Some(error)) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .max_w(px(520.))
                .child(icon(Icon::Info, px(32.), Theme::error()))
                .child(div().text_color(Theme::text()).text_center().child(error.clone()))
                .into_any_element(),
            (None, None) => self.render_welcome(),
        };
        div().flex_1().min_h_0().bg(Theme::editor_bg()).flex().items_center().justify_center().p(px(24.)).child(content).into_any_element()
    }

    fn render_welcome(&self) -> AnyElement {
        let row = |label: &'static str, keys: String| {
            div()
                .flex()
                .justify_between()
                .gap(px(32.))
                .text_sm()
                .child(div().text_color(Theme::text_muted()).child(label))
                .child(div().text_color(Theme::text_placeholder()).font_family(mono_font()).child(keys))
        };
        let (cmd, shift) = if cfg!(target_os = "macos") { ("⌘", "⇧") } else { ("Ctrl+", "Shift+") };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .w(px(340.))
            .child(div().text_2xl().text_color(Theme::text()).mb(px(2.)).child("Airsplice Player"))
            .child(div().text_sm().text_color(Theme::text_placeholder()).mb(px(16.)).child("Drop audio, video or image files anywhere in the window."))
            .child(row("Open Files", format!("{cmd}O")))
            .child(row("Command Palette", format!("{shift}{cmd}P")))
            .child(row("Find in Playlist", format!("{cmd}P")))
            .child(row("Toggle Playlist", format!("{cmd}B")))
            .child(row("Toggle Info Panel", format!("{cmd}R")))
            .child(row("Play / Pause", "Space".into()))
            .into_any_element()
    }
}
