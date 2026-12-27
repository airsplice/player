//! The settings screen, over the window.

use super::*;
use super::super::outputs::Screen;
use super::super::settings::{DISSOLVE_ROW, FIRST_SCREEN_ROW, RowMap, step_still, still_label};
use gpui::{anchored, deferred, relative};

impl MediaPlayer {
    pub(super) fn render_settings(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let settings = self.settings.as_ref()?;
        let screens = self.screens(window, cx);
        let map = RowMap { screens: screens.len() };
        let first_audio = map.audio();
        let first_remote = map.remote();
        let tab = settings.tab;
        let rows = tab.rows(screens.len());
        let selected = settings.selected.clamp(rows.start, rows.end - 1);
        let [osc_section, dmx_section, msc_section] = self.render_remote_settings(first_remote, selected, settings.typed.as_deref(), settings.help, cx);

        // Upscaling: row 0.
        let upscaler = upscale::available();
        let upscale_row = div()
            .id("upscale-choice")
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(4.))
            .text_sm()
            .when(selected == 0, |el| el.bg(Theme::selected()))
            .when(upscaler.is_some(), |el| el.hover(|s| s.bg(Theme::hover())).cursor_pointer())
            .on_click(cx.listener(|this, _, window, cx| this.settings_toggle(0, window, cx)))
            .child(checkbox(self.show.read(cx).upscaling && upscaler.is_some(), upscaler.is_some()))
            .child(one_line(div().text_color(Theme::text()).child("Upscale video")));
        let upscale_detail = match upscaler {
            Some(name) => format!("Upscales using {name}"),
            None => "No supported GPU".into(),
        };
        let upscale_now = self.show.read(cx).upscaling.then(|| self.show.read(cx).shown.player.as_ref().map(|p| Self::upscale_label(&p.upscale_status()))).flatten();

        // Stills: row 1.
        let secs = self.show.read(cx).still_seconds;
        let typed = settings.typed.clone();
        let still_row = div()
            .id("still-choice")
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(4.))
            .text_sm()
            .when(selected == 1, |el| el.bg(Theme::selected()))
            .child(one_line(div().text_color(Theme::text()).child("Show stills for")))
            .child(icon_button("still-less", Icon::Minus, false, cx.listener(move |this, _, _, cx| {
                this.settings_select(1);
                this.show.update(cx, |s, cx| s.set_still_seconds(step_still(secs, -1), cx))
            })))
            .child(
                // Click to type a number of seconds.
                div()
                    .id("still-value")
                    .w(px(96.))
                    .h(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if typed.is_some() { Theme::accent() } else { Theme::border_variant() })
                    .cursor_text()
                    .text_color(Theme::text())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(s) = this.settings.as_mut() {
                            s.selected = 1;
                            s.typed = Some(String::new());
                        }
                        cx.notify();
                    }))
                    .map(|el| match &typed {
                        Some(t) => el.child(div().flex().items_center().child(t.clone()).child(caret()).child(" s")),
                        None => el.child(still_label(secs)),
                    }),
            )
            .child(icon_button("still-more", Icon::Plus, false, cx.listener(move |this, _, _, cx| {
                this.settings_select(1);
                this.show.update(cx, |s, cx| s.set_still_seconds(step_still(secs, 1), cx))
            })));

        // Dissolve: row 2. The box switches it, the buttons set its length.
        let dissolve_secs = self.show.read(cx).transitions.secs;
        let dissolve_row = div()
            .id("dissolve-choice")
            .debug_selector(|| "dissolve-choice".into())
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(4.))
            .text_sm()
            .when(selected == DISSOLVE_ROW, |el| el.bg(Theme::selected()))
            .hover(|s| s.bg(Theme::hover()))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| this.settings_toggle(DISSOLVE_ROW, window, cx)))
            .child(checkbox(self.show.read(cx).transitions.on, true))
            .child(one_line(div().text_color(Theme::text()).child("Dissolve between entries")))
            .child(div().debug_selector(|| "dissolve-less".into()).child(icon_button("dissolve-less", Icon::Minus, false, cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.settings_select(DISSOLVE_ROW);
                this.show.update(cx, |s, cx| s.set_dissolve_secs(dissolve::step_dissolve(dissolve_secs, -1), cx))
            }))))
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
                    .text_color(if self.show.read(cx).transitions.on { Theme::text() } else { Theme::text_placeholder() })
                    .child(dissolve::dissolve_label(dissolve_secs)),
            )
            .child(icon_button("dissolve-more", Icon::Plus, false, cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.settings_select(DISSOLVE_ROW);
                this.show.update(cx, |s, cx| s.set_dissolve_secs(dissolve::step_dissolve(dissolve_secs, 1), cx))
            })));

        let row = |ix: usize, screen: &Screen| {
            let ix = ix + FIRST_SCREEN_ROW;
            let on = self.outputs.is_chosen(&screen.uuid);
            div()
                .id(("output-choice", ix))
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
                .child(one_line(div().text_color(Theme::text()).child(screen.label.clone())))
                .child(div().flex_none().text_xs().text_color(Theme::text_placeholder()).child(screen.detail()))
        };
        let choices = screens.iter().enumerate().map(|(ix, s)| row(ix, s)).collect::<Vec<_>>();

        // Audio output: one choice, so a dropdown.
        let audio_options = self.show.read(cx).audio.choices();
        let current = self.show.read(cx).audio.choice_ix();
        let chosen_connected = self.show.read(cx).audio.chosen_connected();
        let audio_button = div()
            .id("audio-choice")
            .debug_selector(|| "audio-choice".into())
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(4.))
            .border_1()
            .border_color(if settings.audio_menu.is_some() { Theme::accent() } else { Theme::border_variant() })
            .text_sm()
            .when(selected == first_audio, |el| el.bg(Theme::selected()))
            .hover(|s| s.bg(Theme::hover()))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.settings_toggle(first_audio, window, cx)))
            .child(one_line(div().text_color(Theme::text()).child(audio_options[current].1.clone())))
            .child(icon(Icon::ChevronDown, px(14.), Theme::text_muted()));
        let audio_menu = settings.audio_menu.map(|highlighted| {
            let items = audio_options.iter().enumerate().map(|(ix, (_, name))| {
                div()
                    .id(("audio-item", ix))
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(4.))
                    .text_sm()
                    .text_color(Theme::text())
                    .when(ix == highlighted, |el| el.bg(Theme::selected()))
                    .hover(|s| s.bg(Theme::hover()))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| this.pick_audio(ix, window, cx)))
                    .child(div().size(px(14.)).flex_none().when(ix == current, |el| el.child(icon(Icon::Check, px(14.), Theme::accent()))))
                    .child(one_line(div().child(name.clone())))
            });
            // Just under the button, over whatever is below it.
            div().absolute().top(relative(1.)).left_0().child(deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("audio-menu")
                        .debug_selector(|| "audio-menu".into())
                        .occlude()
                        .mt(px(4.))
                        .w(px(496.))
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .p(px(4.))
                        .flex()
                        .flex_col()
                        .bg(Theme::elevated_bg())
                        .border_1()
                        .border_color(Theme::border())
                        .rounded(px(6.))
                        .shadow_lg()
                        // A click elsewhere closes the list and does
                        // nothing else.
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            if let Some(s) = this.settings.as_mut() {
                                s.audio_menu = None;
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .children(items),
                ),
            ))
        });

        let upscale_section = div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Upscaling"))
            .child(upscale_row)
            .child(div().px(px(8.)).text_xs().text_color(Theme::text_muted()).child(upscale_detail))
            .when_some(upscale_now, |el, now| el.child(div().px(px(8.)).text_xs().text_color(Theme::text_placeholder()).child(format!("Now: {now}"))));
        let still_section = div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Stills"))
            .child(still_row);
        let dissolve_section = div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Transitions"))
            .child(dissolve_row);
        let outputs_section = div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Outputs"))
            .child(
                div()
                    .pb(px(6.))
                    .text_xs()
                    .text_color(Theme::text_muted())
                    .child("Show video full screen on these displays."),
            )
            .children(choices)
            .when(!self.outputs.on && !self.outputs.chosen.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .text_xs()
                        .text_color(Theme::warning())
                        .child(format!("Outputs are off ({})", window.keystroke_text_for(&ToggleOutputs))),
                )
            });
        let audio_section = div()
            .px(px(12.))
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child("Audio output"))
            .child(div().relative().child(audio_button).children(audio_menu))
            .when(!chosen_connected, |el| {
                el.child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .text_xs()
                        .text_color(Theme::warning())
                        .child("Chosen output not connected. Using the system default."),
                )
            });
        let sections: Vec<AnyElement> = match tab {
            SettingsTab::Playback => vec![upscale_section.into_any_element(), still_section.into_any_element(), dissolve_section.into_any_element()],
            SettingsTab::Outputs => vec![outputs_section.into_any_element(), audio_section.into_any_element(), self.render_sharing_settings(map, selected, settings.typed.as_deref(), cx)],
            SettingsTab::Remote => vec![osc_section, dmx_section, msc_section],
        };
        let tabs = SettingsTab::ALL.map(|t| {
            let id = t.id();
            let on = t == tab;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(30.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(4.))
                .text_sm()
                .text_color(if on { Theme::text() } else { Theme::text_muted() })
                .when(on, |el| el.bg(Theme::selected()))
                .hover(|s| s.bg(Theme::hover()))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| this.settings_tab(t, window, cx)))
                .child(icon(t.icon(), px(14.), if on { Theme::accent() } else { Theme::text_muted() }))
                .child(t.label())
        });

        let panel = div()
            .id("settings")
            .debug_selector(|| "settings".into())
            .key_context(SETTINGS_CONTEXT)
            .track_focus(&self.settings_focus)
            .on_action(cx.listener(|this, _: &PickerUp, window, cx| this.settings_move(-1, window, cx)))
            .on_action(cx.listener(|this, _: &PickerDown, window, cx| this.settings_move(1, window, cx)))
            .on_action(cx.listener(|this, _: &PickerConfirm, window, cx| {
                let ix = this.settings.as_ref().map_or(0, |s| s.selected);
                this.settings_toggle(ix, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PickerDismiss, window, cx| {
                // Escape closes the audio output list or a help card first.
                match this.settings.as_mut().filter(|s| s.audio_menu.is_some() || s.help.is_some()) {
                    Some(s) => {
                        s.audio_menu = None;
                        s.help = None;
                        cx.notify();
                    }
                    None => this.close_settings(window, cx),
                }
            }))
            .on_key_down(cx.listener(Self::settings_key))
            .on_action(cx.listener(|this, _: &SettingsLess, window, cx| this.settings_adjust(-1, window, cx)))
            .on_action(cx.listener(|this, _: &SettingsMore, window, cx| this.settings_adjust(1, window, cx)))
            .on_action(cx.listener(|this, _: &SettingsNextTab, window, cx| this.settings_step_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &SettingsPreviousTab, window, cx| this.settings_step_tab(-1, window, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .occlude()
            .mt(px(72.))
            .w(px(668.))
            .flex()
            .flex_col()
            .bg(Theme::elevated_bg())
            .border_1()
            .border_color(Theme::border())
            .rounded(px(8.))
            .shadow_lg()
            .overflow_hidden()
            .child(
                div()
                    .h(px(40.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(Theme::border_variant())
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Settings"))
                    .child(icon_button("settings-close", Icon::Close, false, cx.listener(|this, _, window, cx| this.close_settings(window, cx)))),
            )
            .child(
                div()
                    .flex()
                    .h(window.viewport_size().height.min(px(72. + 40. + 480. + 24.)) - px(72. + 40. + 24.))
                    .child(
                        div()
                            .w(px(148.))
                            .flex_none()
                            .p(px(8.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .border_r_1()
                            .border_color(Theme::border_variant())
                            .children(tabs),
                    )
                    .child(
                        // Scrolls when the window is too short for the tab.
                        // Each section is one child, so a section can be
                        // scrolled to.
                        div()
                            .id("settings-body")
                            .debug_selector(|| "settings-body".into())
                            .track_scroll(&self.settings_scroll)
                            .overflow_y_scroll()
                            .flex_1()
                            .min_w_0()
                            .pb(px(12.))
                            .flex()
                            .flex_col()
                            .children(sections),
                    ),
            );

        Some(
            div()
                .id("settings-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                // The panel as tall as its content, not the window.
                .items_start()
                // A click outside only dismisses: it does not also reach
                // what is underneath (such as the gear that opened this).
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_settings(window, cx)))
                .child(panel)
                .into_any_element(),
        )
    }
}
