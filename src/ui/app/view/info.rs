//! The info panel: tags, the streams and their decoders, and level meters.

use super::*;

impl MediaPlayer {
    /// The info panel's words for what upscaling is doing.
    pub(in crate::ui::app) fn upscale_label(status: &UpscaleStatus) -> String {
        match status {
            UpscaleStatus::Off => "Off".into(),
            UpscaleStatus::NotNeeded => "Not needed".into(),
            UpscaleStatus::Active { from, to } => {
                let by = upscale::available().unwrap_or("GPU");
                format!("{} × {} → {} × {} using {by}", from.0, from.1, to.0, to.1)
            }
            UpscaleStatus::TooSlow => "Stopped: too slow".into(),
            UpscaleStatus::Failed(e) => format!("Stopped: {e}"),
        }
    }

    pub(super) fn render_info(&self, cx: &App) -> AnyElement {
        let section = |title: &'static str| {
            div()
                .mt(px(14.))
                .mb(px(4.))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Theme::text_placeholder())
                .child(title)
        };
        let row = |k: &'static str, v: String| {
            div()
                .flex()
                .gap(px(8.))
                .py(px(2.))
                .text_sm()
                .child(div().w(px(84.)).flex_none().text_color(Theme::text_muted()).child(k))
                .child(div().flex_1().min_w_0().text_color(Theme::text()).child(v))
        };
        let mut body = div().flex().flex_col().px(px(12.));
        match &self.show.read(cx).shown.player {
            None => {
                body = body.child(div().mt(px(12.)).text_sm().text_color(Theme::text_placeholder()).child("Nothing playing"));
            }
            Some(p) => {
                let info = p.info();
                body = body.child(section("MEDIA")).child(row("Title", info.title.clone()));
                if let Some(a) = &info.artist {
                    body = body.child(row("Artist", a.clone()));
                }
                if let Some(a) = &info.album {
                    body = body.child(row("Album", a.clone()));
                }
                body = body.child(row("Duration", info.duration.map_or("Unknown".into(), format_length)));
                if let Some(v) = &info.video {
                    body = body
                        .child(section("VIDEO"))
                        .child(row("Codec", v.codec.into()))
                        .child(row("Size", format!("{} × {}", v.width, v.height)))
                        .child(row("Decoder", v.decoder.into()))
                        .child(row("Upscaling", Self::upscale_label(&p.upscale_status())));
                } else if let Some(why) = &info.video_unsupported {
                    body = body.child(section("VIDEO")).child(row("Status", why.clone()));
                }
                if let (None, Some(why)) = (&info.audio, &info.audio_unavailable) {
                    body = body.child(section("AUDIO")).child(row("Status", why.clone()));
                }
                if let Some(a) = &info.audio {
                    body = body
                        .child(section("AUDIO"))
                        .child(row("Codec", a.codec.clone()))
                        .child(row("Sample rate", format!("{} Hz", a.sample_rate)))
                        .child(row("Channels", channel_label(a.channels)))
                        .child(row("Output", format!("{} Hz", a.output_rate)));
                    let [l, r] = p.levels();
                    body = body.child(section("LEVELS")).child(meter(l)).child(meter(r));
                }
                body = body.child(section("FILE")).child(
                    div().text_xs().text_color(Theme::text_muted()).child(info.path.display().to_string()),
                );
            }
        }
        div()
            .id("info-panel")
            .w(px(260.))
            .flex_none()
            .overflow_y_scroll()
            .bg(Theme::panel_bg())
            .border_l_1()
            .border_color(Theme::border())
            .child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .px(px(12.))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Theme::text_muted())
                    .child("INFO"),
            )
            .child(body)
            .into_any_element()
    }
}
