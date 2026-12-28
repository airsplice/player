//! The status bar: playback state, warnings and notices, and the panel, output and settings switches.

use super::*;

impl MediaPlayer {
    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = match &self.show.read(cx).shown.player {
            Some(_) if self.show.read(cx).shown.ended => "Ended",
            Some(p) if p.is_paused() => "Paused",
            Some(_) => "Playing",
            None => "Stopped",
        };
        let summary = self.show.read(cx).shown.player.as_ref().map(|p| {
            let mut parts = Vec::new();
            if let Some(v) = &p.info().video {
                let hw = if v.decoder.contains("hardware") { " (HW)" } else { "" };
                parts.push(format!("{}{hw} {}×{}", v.codec, v.width, v.height));
            }
            if let Some(a) = &p.info().audio {
                parts.push(format!("{} {} kHz {}", a.codec, fmt_khz(a.sample_rate), channel_label(a.channels)));
            }
            parts.join("  ·  ")
        });
        div()
            .h(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(6.))
            .bg(Theme::status_bar_bg())
            .border_t_1()
            .border_color(Theme::border_variant())
            .text_xs()
            .text_color(Theme::text_muted())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(icon_button("sb-playlist", Icon::PanelLeft, self.show.read(cx).sidebar_open, cx.listener(|this, _, _, cx| {
                        this.show.update(cx, |s, cx| s.toggle_sidebar(cx))
                    })))
                    .child(div().text_color(Theme::text()).child(state))
                    .when_some(summary, |el, s| el.child(div().overflow_hidden().whitespace_nowrap().child(s)))
                    .when_some(self.show.read(cx).stats.watch.shown().filter(|_| self.show.read(cx).shown.player.is_some()), |el, trouble| {
                        let mut lines = self.show.read(cx).stats.watch.detail().map(|d| d.lines()).unwrap_or_default();
                        if let Some(v) = self.show.read(cx).shown.player.as_ref().and_then(|p| p.info().video.as_ref()) {
                            lines.push(format!("Decoding with {}", v.decoder));
                        }
                        el.child(
                            div()
                                .id("sb-perf")
                                .debug_selector(|| "sb-perf".into())
                                .tooltip(move |_, cx| cx.new(|_| PerfTooltip(lines.clone())).into())
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(4.))
                                .text_color(Theme::warning())
                                .child(icon(Icon::Warning, px(12.), Theme::warning()))
                                .child(trouble.label()),
                        )
                    })
                    .when_some(self.show.read(cx).shown.error.clone(), |el, e| el.child(div().overflow_hidden().whitespace_nowrap().text_color(Theme::error()).child(e)))
                    .when_some(self.show.read(cx).problems(), |el, p| el.child(div().debug_selector(|| "sb-problem".into()).overflow_hidden().whitespace_nowrap().text_color(Theme::error()).child(p)))
                    .when_some(self.show.read(cx).notice.clone(), |el, n| el.child(div().overflow_hidden().whitespace_nowrap().text_color(Theme::warning()).child(n))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .flex_none()
                    .when_some(self.show.read(cx).remote.status(), |el, status| el.child(div().debug_selector(|| "sb-remote".into()).child(status)))
                    .child(self.show.read(cx).repeat.label())
                    .when_some(self.outputs.status(), |el, status| el.child(status))
                    .child(div().debug_selector(|| "sb-output".into()).child(icon_button("sb-output", Icon::Display, self.outputs.live(), cx.listener(|this, _, window, cx| {
                        this.toggle_outputs(&ToggleOutputs, window, cx)
                    }))))
                    .child(
                        div().debug_selector(|| "sb-settings".into()).child(icon_button("sb-settings", Icon::Settings, self.settings.is_some(), cx.listener(|this, _, window, cx| {
                            this.open_settings(&OpenSettings, window, cx)
                        }))),
                    )
                    .child(icon_button("sb-info", Icon::PanelRight, self.show.read(cx).info_open, cx.listener(|this, _, _, cx| {
                        this.show.update(cx, |s, cx| s.toggle_info(cx))
                    }))),
            )
            .into_any_element()
    }
}

impl Show {
    /// Trouble that lasts, which the status bar shows for as long as it
    /// does (a notice goes with the next command): the sound output lost,
    /// a thread of the presenter or an output dead, the session not
    /// saved, the session file set aside at launch.
    pub(in crate::ui::app) fn problems(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.sound_lost {
            parts.push("Sound output lost, trying to open it again".to_string());
        }
        if self.presenter_failed {
            parts.push("Playback stopped: the presenter thread failed. Quit and open the player again".to_string());
        }
        for (kind, why) in &self.sharing.died {
            parts.push(format!("{} output stopped: {why}", kind.label()));
        }
        if let Some(why) = &self.autosave.failed {
            parts.push(format!("Session not saved: {why}"));
        }
        if let Some(notice) = &self.autosave.set_aside {
            parts.push(notice.clone());
        }
        (!parts.is_empty()).then(|| parts.join("  ·  "))
    }
}


/// The numbers behind the status bar's performance warning.
struct PerfTooltip(Vec<String>);

impl Render for PerfTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "sb-perf-detail".into())
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(8.))
            .py(px(6.))
            .bg(Theme::elevated_bg())
            .border_1()
            .border_color(Theme::border())
            .rounded(px(6.))
            .shadow_lg()
            .text_xs()
            .text_color(Theme::text())
            .children(self.0.iter().map(|l| div().child(l.clone())))
    }
}
