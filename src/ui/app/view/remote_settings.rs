//! Remote control's sections of the settings: OSC, DMX and MIDI Show Control, with help for each option.

use super::*;
use super::super::remote::*;
use crate::remote::personality::CONTROL_RANGES;
use crate::remote::{Protocol, Source};
use gpui::{Div, Stateful, anchored, deferred, relative};

/// The debug selector of a DMX row's help button.
fn help_id(row: usize) -> &'static str {
    match row {
        DMX_ROW => "remote-help-dmx",
        UNIVERSE_ROW => "remote-help-universe",
        ADDRESS_ROW => "remote-help-address",
        CLIP_ROW => "remote-help-clip",
        CONTROL_ROW => "remote-help-control",
        INTENSITY_ROW => "remote-help-intensity",
        VOLUME_ROW => "remote-help-volume",
        MSC_ROW => "remote-help-msc",
        MSC_DEVICE_ROW => "remote-help-msc-device",
        _ => "remote-help-msc-format",
    }
}

/// The debug selector of a channel row's current value.
fn level_id(row: usize) -> &'static str {
    match row {
        CLIP_ROW => "remote-clip-level",
        CONTROL_ROW => "remote-control-level",
        INTENSITY_ROW => "remote-intensity-level",
        _ => "remote-volume-level",
    }
}

/// What a DMX row's help says: a line, then values and what they do.
fn help_text(row: usize) -> (&'static str, Vec<(String, &'static str)>) {
    let rows = |r: &[(&str, &'static str)]| r.iter().map(|(v, what)| (v.to_string(), *what)).collect();
    match row {
        DMX_ROW => (
            "How the desk sends DMX over the network.",
            rows(&[
                ("Art-Net", "Port 6454. Universes count from 0."),
                ("sACN", "Port 5568, multicast on every network. Universes count from 1. The highest priority desk is followed; a backup takes over when it goes quiet."),
            ]),
        ),
        UNIVERSE_ROW => (
            "The universe the desk sends the player's channels on.",
            rows(&[("Art-Net", "0 to 32767 (net, sub-net and universe as one number). Many desks count from 1, so their universe 1 is Art-Net 0."), ("sACN", "1 to 63999")]),
        ),
        ADDRESS_ROW => (
            "The player's first channel. The channels switched on here follow it, in this order:",
            rows(&[("Clip", "1 or 2 channels"), ("Control", "if switched on"), ("Intensity", "if switched on"), ("Volume", "if switched on")]),
        ),
        CLIP_ROW => (
            "Which playlist entry plays. A new value plays it from the start; the same value again does nothing, so go through 0 to restart it.",
            rows(&[
                ("0", "No clip: stop, black"),
                ("1 to 255", "That entry, numbered from 1 as in the playlist"),
                ("2 channels", "Coarse, then fine: entry = coarse × 256 + fine, up to 65535"),
            ]),
        ),
        CONTROL_ROW => (
            "How the clip plays. Without this channel, clips end as the playlist says.",
            CONTROL_RANGES.iter().map(|(lo, hi, what)| (format!("{lo} to {hi}"), *what)).collect(),
        ),
        INTENSITY_ROW => ("Picture level, in the main window and on every output.", rows(&[("0 to 255", "Black to full")])),
        VOLUME_ROW => ("Playback volume.", rows(&[("0 to 255", "Silent to full")])),
        MSC_ROW => (
            "MIDI Show Control from every MIDI input, network MIDI included. A cue number is a place in the playlist, from 1; only whole numbers fire.",
            rows(&[
                ("GO n", "Play entry n from the start"),
                ("GO", "Play the next entry"),
                ("TIMED GO", "As GO; the time is not used"),
                ("STOP", "Pause"),
                ("RESUME", "Play"),
                ("LOAD n", "Cue entry n, paused on its first frame"),
                ("ALL OFF", "Stop: black. So do RESET and GO OFF"),
            ]),
        ),
        MSC_DEVICE_ROW => ("The device ID the desk sends to.", rows(&[("0 to 111", "This player's ID"), ("127", "All-call: always answered")])),
        _ => (
            "The kind of device a message is for.",
            rows(&[
                ("Any", "Every format: lighting, sound, video and the rest. For desks that only send lighting MSC."),
                ("Video only", "Video formats (0x30 to 0x3F) and All-types"),
            ]),
        ),
    }
}

impl MediaPlayer {
    /// The OSC, DMX and MSC sections of the settings. `first` is the first
    /// remote row's index; `help` the row whose help is open.
    pub(super) fn render_remote_settings(&self, first: usize, selected: usize, typed: Option<&str>, help: Option<usize>, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let s = self.show.read(cx).remote.settings.clone();
        let levels = self.show.read(cx).remote.levels;
        let row = |r: usize, id: &'static str| {
            let ix = first + r;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(32.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(4.))
                .text_sm()
                .when(ix == selected, |el| el.bg(Theme::selected()))
        };
        let label = |text: &'static str, on: bool| {
            one_line(div().text_color(if on { Theme::text() } else { Theme::text_placeholder() }).child(text))
        };
        let clickable = |el: Stateful<Div>, r: usize, cx: &mut Context<Self>| {
            let ix = first + r;
            el.hover(|s| s.bg(Theme::hover()))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| this.settings_toggle(ix, window, cx)))
        };
        // A number with buttons either side; click it to type.
        let number = |r: usize, id: &'static str, value: u16, on: bool, cx: &mut Context<Self>| {
            let ix = first + r;
            let typing = typed.filter(|_| ix == selected);
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .child(icon_button(("remote-less", ix), Icon::Minus, false, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.settings_select(ix);
                    this.remote_adjust(r, -1, cx)
                })))
                .child(
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .w(px(96.))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(if typing.is_some() { Theme::accent() } else { Theme::border_variant() })
                        .cursor_text()
                        .text_color(if on { Theme::text() } else { Theme::text_placeholder() })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(s) = this.settings.as_mut() {
                                s.selected = ix;
                                s.typed = Some(String::new());
                                s.audio_menu = None;
                            }
                            cx.notify();
                        }))
                        .map(|el| match typing {
                            Some(t) => el.child(div().flex().items_center().child(t.to_string()).child(caret())),
                            None => el.child(value.to_string()),
                        }),
                )
                .child(icon_button(("remote-more", ix), Icon::Plus, false, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.settings_select(ix);
                    this.remote_adjust(r, 1, cx)
                })))
        };
        // Two choices side by side; the chosen one is lit.
        let choice = |r: usize, id: &'static str, text: &'static str, chosen: bool, by: i64, cx: &mut Context<Self>| {
            let ix = first + r;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(24.))
                .px(px(10.))
                .flex()
                .flex_none()
                .items_center()
                .rounded(px(4.))
                .text_xs()
                .when(chosen, |el| el.bg(Theme::selected()).text_color(Theme::accent()))
                .when(!chosen, |el| el.text_color(Theme::text_muted()))
                .hover(|s| s.bg(Theme::hover()))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.settings_select(ix);
                    this.remote_adjust(r, by, cx)
                }))
                .child(text)
        };
        // A ? that opens a card describing the row's values, under it.
        let help_button = |r: usize, cx: &mut Context<Self>| {
            let ix = first + r;
            let id = help_id(r);
            let open = help == Some(ix);
            let card = open.then(|| {
                let (intro, values) = help_text(r);
                div().absolute().top(relative(1.)).left_0().child(deferred(
                    anchored().snap_to_window_with_margin(px(8.)).child(
                        div()
                            .id("remote-help")
                            .debug_selector(|| "remote-help".into())
                            .occlude()
                            .mt(px(4.))
                            .w(px(360.))
                            .p(px(10.))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .bg(Theme::elevated_bg())
                            .border_1()
                            .border_color(Theme::border())
                            .rounded(px(6.))
                            .shadow_lg()
                            .text_xs()
                            // A click elsewhere closes it and does nothing
                            // else.
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                if let Some(s) = this.settings.as_mut() {
                                    s.help = None;
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }))
                            .child(div().text_color(Theme::text()).child(intro))
                            .children(values.into_iter().map(|(value, what)| {
                                div()
                                    .flex()
                                    .gap(px(10.))
                                    .child(div().w(px(72.)).flex_none().text_color(Theme::text()).child(value))
                                    .child(div().flex_1().min_w_0().text_color(Theme::text_muted()).child(what))
                            })),
                    ),
                ))
            });
            div()
                .relative()
                .flex_none()
                .child(
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if open { Theme::accent() } else { Theme::border_variant() })
                        .text_xs()
                        .text_color(if open { Theme::accent() } else { Theme::text_muted() })
                        .hover(|s| s.bg(Theme::hover()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_remote_help(ix, cx)
                        }))
                        .child("?"),
                )
                .children(card)
        };
        // A row's label with its help just after it.
        let label_help = |r: usize, text: &'static str, on: bool, cx: &mut Context<Self>| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_color(if on { Theme::text() } else { Theme::text_placeholder() }).child(text))
                .child(help_button(r, cx))
        };
        // A channel row's channels and current value, at its right.
        let channel_info = |r: usize| {
            let (label, value) = s.channel_info(r, levels).filter(|_| s.dmx)?;
            let id = level_id(r);
            Some(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_xs()
                    .child(div().w(px(64.)).text_color(Theme::text_muted()).child(label))
                    .child(
                        div()
                            .debug_selector(move || id.into())
                            .w(px(40.))
                            .flex()
                            .justify_end()
                            .text_color(if value.is_some() { Theme::text() } else { Theme::text_placeholder() })
                            .child(value.unwrap_or_else(|| "–".into())),
                    ),
            )
        };
        let note = |text: String| div().px(px(8.)).text_xs().text_color(Theme::text_muted()).child(text);
        let status = |on: bool, receiving: bool, problem: Option<String>, waiting: String| {
            if !on {
                return None;
            }
            Some(match problem {
                Some(p) => div().px(px(8.)).text_xs().text_color(Theme::warning()).child(p),
                None if receiving => div().px(px(8.)).text_xs().text_color(Theme::success()).child("Receiving"),
                None => div().px(px(8.)).text_xs().text_color(Theme::text_placeholder()).child(waiting),
            })
        };
        let section = |title: &'static str| {
            div()
                .px(px(12.))
                .pt(px(12.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(Theme::text()).child(title))
        };

        let osc_row = clickable(row(OSC_ROW, "remote-osc"), OSC_ROW, cx)
            .child(checkbox(s.osc, true))
            .child(label("Listen for OSC", true))
            .child(div().flex_none().text_xs().text_color(Theme::text_muted()).child("Port"))
            .child(number(OSC_ROW, "remote-osc-port", s.osc_port, s.osc, cx));
        let osc = section("OSC")
            .child(osc_row)
            .child(note("Clips fire with /airsplice/clip/<n>.".into()))
            .children(status(s.osc, self.show.read(cx).remote.receiving_osc, self.show.read(cx).remote.problem(Source::Osc), format!("Waiting for messages on port {}", s.osc_port)));

        let dmx_row = clickable(row(DMX_ROW, "remote-dmx"), DMX_ROW, cx)
            .child(checkbox(s.dmx, true))
            .child(label_help(DMX_ROW, "Listen for DMX", true, cx))
            .child(choice(DMX_ROW, "remote-artnet", "Art-Net", s.protocol == Protocol::ArtNet, -1, cx))
            .child(choice(DMX_ROW, "remote-sacn", "sACN", s.protocol == Protocol::Sacn, 1, cx));
        let universe_row = row(UNIVERSE_ROW, "remote-universe")
            .child(label_help(UNIVERSE_ROW, "Universe", s.dmx, cx))
            .child(number(UNIVERSE_ROW, "remote-universe-value", s.universe, s.dmx, cx));
        let address_row = row(ADDRESS_ROW, "remote-address")
            .child(label_help(ADDRESS_ROW, "Start address", s.dmx, cx))
            .child(number(ADDRESS_ROW, "remote-address-value", s.address, s.dmx, cx));
        let clip_row = row(CLIP_ROW, "remote-clip")
            .child(label_help(CLIP_ROW, "Clip select", s.dmx, cx))
            .child(choice(CLIP_ROW, "remote-clip-1", "1 channel", !s.personality.wide_clip, -1, cx))
            .child(choice(CLIP_ROW, "remote-clip-2", "2 channels", s.personality.wide_clip, 1, cx))
            .children(channel_info(CLIP_ROW));
        let channel = |r: usize, id: &'static str, text: &'static str, on: bool, cx: &mut Context<Self>| {
            clickable(row(r, id), r, cx).child(checkbox(on, s.dmx)).child(label_help(r, text, s.dmx, cx)).children(channel_info(r))
        };
        let dmx = section("DMX")
            .child(dmx_row)
            .child(universe_row)
            .child(address_row)
            .child(clip_row)
            .child(channel(CONTROL_ROW, "remote-control", "Control channel", s.personality.control, cx))
            .child(channel(INTENSITY_ROW, "remote-intensity", "Intensity channel", s.personality.intensity, cx))
            .child(channel(VOLUME_ROW, "remote-volume", "Volume channel", s.personality.volume, cx))
            .child(note(s.patch()))
            .children(status(
                s.dmx,
                self.show.read(cx).remote.receiving_dmx,
                self.show.read(cx).remote.problem(Source::Dmx),
                format!("Waiting for {} on universe {}", s.protocol.name(), s.universe),
            ));
        let msc_row = clickable(row(MSC_ROW, "remote-msc"), MSC_ROW, cx)
            .child(checkbox(s.msc, true))
            .child(label_help(MSC_ROW, "Listen for MIDI Show Control", true, cx));
        let device_row = row(MSC_DEVICE_ROW, "remote-msc-device")
            .child(label_help(MSC_DEVICE_ROW, "Device ID", s.msc, cx))
            .child(number(MSC_DEVICE_ROW, "remote-msc-device-value", s.msc_device as u16, s.msc, cx));
        let format_row = row(MSC_FORMAT_ROW, "remote-msc-format")
            .child(label_help(MSC_FORMAT_ROW, "Command format", s.msc, cx))
            .child(choice(MSC_FORMAT_ROW, "remote-msc-any", "Any", s.msc_any_format, -1, cx))
            .child(choice(MSC_FORMAT_ROW, "remote-msc-video", "Video only", !s.msc_any_format, 1, cx));
        let msc_status = s.msc.then(|| {
            let line = |color: gpui::Hsla, text: String| div().px(px(8.)).text_xs().text_color(color).child(text);
            match (self.show.read(cx).remote.problem(Source::Msc), &self.show.read(cx).remote.msc_last, &self.show.read(cx).remote.midi_inputs) {
                (Some(p), _, _) => line(Theme::warning(), p),
                (None, Some(last), _) => line(Theme::success(), format!("Last: {last}")),
                (None, None, Some(inputs)) if inputs.is_empty() => line(Theme::warning(), "No MIDI inputs".into()),
                (None, None, Some(inputs)) => line(Theme::text_placeholder(), format!("Listening on {}", inputs.join(", "))),
                (None, None, None) => line(Theme::text_placeholder(), "Opening MIDI".into()),
            }
        });
        let msc_section = section("MIDI Show Control").child(msc_row).child(device_row).child(format_row).children(msc_status);
        [osc.into_any_element(), dmx.into_any_element(), msc_section.into_any_element()]
    }
}
