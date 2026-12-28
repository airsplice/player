//! The transport under the stage: the seek bar, playback buttons, volume, and the transition button and its menu.

use super::*;
use super::super::dissolve::dissolve_label;
use gpui::{Corner, anchored, deferred, relative};

impl MediaPlayer {
    pub(super) fn render_transport(&self, cx: &mut Context<Self>) -> AnyElement {
        let (position, duration, paused) = match &self.show.read(cx).shown.player {
            Some(p) => (p.position(), p.info().duration, p.is_paused() || self.show.read(cx).shown.ended),
            None => (0.0, None, true),
        };
        let fraction = match (self.pointer.drag, duration) {
            (Some(Drag::Seek), Some(_)) => self.pointer.drag_fraction,
            (_, Some(d)) if d > 0.0 => (position / d).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let seek_bounds = self.pointer.seek_bounds.clone();
        let volume_bounds = self.pointer.volume_bounds.clone();
        let shown_volume = if self.show.read(cx).muted { 0.0 } else { self.show.read(cx).volume };
        let time = |s: &str| div().text_xs().font_family(mono_font()).text_color(Theme::text_muted()).w(px(56.)).child(s.to_string());

        let seek_row = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(time(&format_time(position)).text_right())
            .child(
                slider("seek", fraction as f32, seek_bounds, duration.is_some(), self.pointer.drag == Some(Drag::Seek))
                    .flex_1()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                        this.start_drag(Drag::Seek, e, cx)
                    })),
            )
            .child(time(&duration.map_or("--:--".into(), format_length)));

        let controls = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .w(px(160.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon_button(
                        "repeat",
                        if self.show.read(cx).repeat == Repeat::One { Icon::RepeatOne } else { Icon::Repeat },
                        self.show.read(cx).repeat != Repeat::Off,
                        cx.listener(|this, _, _, cx| this.show.update(cx, |s, cx| s.cycle_repeat(cx))),
                    ))
                    .children(self.render_transition_button(cx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon_button("prev", Icon::SkipBack, false, cx.listener(|this, _, _, cx| {
                        this.show.update(cx, |s, cx| s.previous_track(cx))
                    })))
                    .child(
                        div()
                            .id("play")
                            .size(px(36.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(Theme::text())
                            .hover(|s| s.bg(gpui::white()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.show.update(cx, |s, cx| s.play_pause(cx))))
                            .child(icon(if paused { Icon::Play } else { Icon::Pause }, px(16.), Theme::editor_bg())),
                    )
                    .child(icon_button("next", Icon::SkipForward, false, cx.listener(|this, _, _, cx| {
                        this.show.update(cx, |s, cx| s.next_track(cx))
                    }))),
            )
            .child(
                div()
                    .w(px(160.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.))
                    .child(icon_button(
                        "mute",
                        if self.show.read(cx).muted || self.show.read(cx).volume == 0.0 { Icon::VolumeMuted } else { Icon::Volume },
                        false,
                        cx.listener(|this, _, _, cx| this.show.update(cx, |s, cx| s.toggle_mute(cx))),
                    ))
                    .child(
                        slider("volume", shown_volume, volume_bounds, true, self.pointer.drag == Some(Drag::Volume))
                            .w(px(96.))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                this.start_drag(Drag::Volume, e, cx)
                            }))
                            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, _, cx| {
                                let dy = f32::from(e.delta.pixel_delta(px(16.)).y);
                                this.show.update(cx, |s, cx| s.set_volume(s.volume + dy / 400.0, cx));
                            })),
                    ),
            );

        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(16.))
            .pt(px(10.))
            .pb(px(10.))
            .bg(Theme::panel_bg())
            .border_t_1()
            .border_color(Theme::border())
            .child(seek_row)
            .child(controls)
            .into_any_element()
    }

    /// Beside the repeat button: how the entry on screen comes in, and a
    /// menu to change it. Dim while it follows the setting.
    pub(in crate::ui::app) fn render_transition_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = self.show.read(cx).tabs.current?;
        let own = self.show.read(cx).playlist.own_dissolve(ix);
        let secs = self.show.read(cx).dissolve_into(ix);
        let color = if own.is_some() { Theme::accent() } else { Theme::text_muted() };
        let button = div()
            .id("transition")
            .debug_selector(|| "transition".into())
            .h(px(24.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(4.))
            .text_xs()
            .text_color(color)
            .hover(|s| s.bg(Theme::hover()))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.show.update(cx, |s, _| s.transitions.menu_open = !s.transitions.menu_open);
                cx.notify();
            }))
            .child(icon(if secs.is_some() { Icon::Dissolve } else { Icon::Cut }, px(14.), color))
            .child(match secs {
                Some(s) => super::playlist_file::entry_dissolve_label(s),
                None => "Cut".into(),
            });
        Some(div().relative().child(button).children(self.show.read(cx).transitions.menu_open.then(|| self.render_transition_menu(own, cx))).into_any_element())
    }

    fn render_transition_menu(&self, own: Option<f32>, cx: &mut Context<Self>) -> AnyElement {
        let item = |id: &'static str, label: SharedString, checked: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(28.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(4.))
                .text_sm()
                .text_color(Theme::text())
                .hover(|s| s.bg(Theme::hover()))
                .cursor_pointer()
                .child(div().size(px(14.)).flex_none().when(checked, |el| el.child(icon(Icon::Check, px(14.), Theme::accent()))))
                .child(one_line(div().child(label)))
        };
        let dissolving = own.is_some_and(|s| s > 0.0);
        let length = own.filter(|s| *s > 0.0).unwrap_or(self.show.read(cx).transitions.secs);
        let step = |id: &'static str, glyph: Icon, by: i64| {
            div().debug_selector(move || id.into()).child(icon_button(id, glyph, false, cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.show.update(cx, |s, cx| s.step_current_dissolve(by, cx))
            })))
        };
        let less = step("transition-less", Icon::Minus, -1);
        let more = step("transition-more", Icon::Plus, 1);
        let setting: SharedString = if self.show.read(cx).transitions.on {
            format!("Use setting ({})", dissolve_label(self.show.read(cx).transitions.secs)).into()
        } else {
            "Use setting (cut)".into()
        };
        let pick = |own: Option<f32>| {
            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.show.update(cx, |s, cx| s.set_current_dissolve(own, cx));
                this.show.update(cx, |s, _| s.transitions.menu_open = false);
            }
        };
        // Above the button: the controls are at the bottom of the window.
        div()
            .absolute()
            .bottom(relative(1.))
            .left_0()
            .child(deferred(
                anchored().anchor(Corner::BottomLeft).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("transition-menu")
                        .occlude()
                        .mb(px(4.))
                        .w(px(220.))
                        .p(px(4.))
                        .flex()
                        .flex_col()
                        .bg(Theme::elevated_bg())
                        .border_1()
                        .border_color(Theme::border())
                        .rounded(px(6.))
                        .shadow_lg()
                        // A click elsewhere closes it and does nothing else.
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.show.update(cx, |s, _| s.transitions.menu_open = false);
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(item("transition-cut", "Cut".into(), own == Some(0.0)).on_click(cx.listener(pick(Some(0.0)))))
                        .child(
                            item("transition-dissolve", "Dissolve".into(), dissolving)
                                .on_click(cx.listener(pick(Some(length))))
                                .child(less)
                                .child(
                                    div()
                                        .w(px(40.))
                                        .flex()
                                        .justify_center()
                                        .text_xs()
                                        .text_color(if dissolving { Theme::text() } else { Theme::text_placeholder() })
                                        .child(super::playlist_file::entry_dissolve_label(length)),
                                )
                                .child(more),
                        )
                        .child(div().my(px(4.)).h(px(1.)).bg(Theme::border()))
                        .child(item("transition-setting", setting, own.is_none()).on_click(cx.listener(pick(None)))),
                ),
            ))
            .into_any_element()
    }
}
