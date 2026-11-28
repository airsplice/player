//! Remote control (see `crate::remote`) in the app: its settings, carrying
//! out what remotes send, and its rows in the settings.

use async_channel::Sender;
use gpui::{Div, Stateful, anchored, deferred, relative};

use super::*;
use crate::remote::personality::{CONTROL_RANGES, Levels};
use crate::remote::msc::{self, Filter};
use crate::remote::{Command, Config, DmxConfig, EndMode, Event, Personality, Protocol, Remote, Source};
use crate::ui::session::RemoteSession;

/// The remote control settings, checked.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RemoteSettings {
    pub(super) osc: bool,
    pub(super) osc_port: u16,
    pub(super) dmx: bool,
    pub(super) protocol: Protocol,
    pub(super) universe: u16,
    pub(super) address: u16,
    pub(super) personality: Personality,
    pub(super) msc: bool,
    pub(super) msc_device: u8,
    pub(super) msc_any_format: bool,
}

impl RemoteSettings {
    pub(super) fn from_session(s: &RemoteSession) -> Self {
        let mut this = Self {
            osc: s.osc,
            osc_port: s.osc_port.max(1),
            dmx: s.dmx,
            protocol: if s.dmx_protocol == "sacn" { Protocol::Sacn } else { Protocol::ArtNet },
            universe: s.dmx_universe,
            address: s.dmx_address,
            personality: Personality { wide_clip: s.dmx_wide_clip, control: s.dmx_control, intensity: s.dmx_intensity, volume: s.dmx_volume },
            msc: s.msc,
            msc_device: s.msc_device,
            msc_any_format: s.msc_any_format,
        };
        this.clamp();
        this
    }

    pub(super) fn to_session(&self) -> RemoteSession {
        RemoteSession {
            osc: self.osc,
            osc_port: self.osc_port,
            dmx: self.dmx,
            dmx_protocol: match self.protocol {
                Protocol::ArtNet => "artnet",
                Protocol::Sacn => "sacn",
            }
            .into(),
            dmx_universe: self.universe,
            dmx_address: self.address,
            dmx_wide_clip: self.personality.wide_clip,
            dmx_control: self.personality.control,
            dmx_intensity: self.personality.intensity,
            dmx_volume: self.personality.volume,
            msc: self.msc,
            msc_device: self.msc_device,
            msc_any_format: self.msc_any_format,
        }
    }

    pub(super) fn config(&self) -> Config {
        Config {
            osc: self.osc.then_some(self.osc_port),
            dmx: self.dmx.then(|| DmxConfig {
                protocol: self.protocol,
                universe: self.universe,
                address: self.address,
                personality: self.personality,
                port: self.protocol.port(),
            }),
            msc: self.msc.then_some(Filter { device: self.msc_device, any_format: self.msc_any_format }),
        }
    }

    /// The highest start address that fits every channel in the universe.
    fn max_address(&self) -> u16 {
        513 - self.personality.footprint()
    }

    /// Keep the universe within the protocol's and every channel within
    /// the universe.
    fn clamp(&mut self) {
        let universes = self.protocol.universes();
        self.universe = self.universe.clamp(*universes.start(), *universes.end());
        self.address = self.address.clamp(1, self.max_address());
        self.msc_device = self.msc_device.min(msc::MAX_DEVICE);
    }

    /// The channels from the start address, as the settings show them.
    pub(super) fn patch(&self) -> String {
        let p = self.personality;
        let mut names = vec![if p.wide_clip { "clip (coarse, fine)" } else { "clip" }];
        names.extend(p.control.then_some("control"));
        names.extend(p.intensity.then_some("intensity"));
        names.extend(p.volume.then_some("volume"));
        let (first, last) = (self.address, self.address + p.footprint() - 1);
        let channels = if first == last { format!("channel {first}") } else { format!("channels {first} to {last}") };
        format!("Universe {}, {channels}: {}", self.universe, names.join(", "))
    }

    /// Settings row `row`'s channels: the first and how many; `None` for
    /// a row that is not a channel, or one switched off.
    fn channels(&self, row: usize) -> Option<(u16, u16)> {
        let p = self.personality;
        let order = [(CLIP_ROW, true, 1 + p.wide_clip as u16), (CONTROL_ROW, p.control, 1), (INTENSITY_ROW, p.intensity, 1), (VOLUME_ROW, p.volume, 1)];
        let mut first = self.address;
        for (r, _, count) in order.into_iter().filter(|(_, on, _)| *on) {
            if r == row {
                return Some((first, count));
            }
            first += count;
        }
        None
    }

    /// What a channel row shows at its right: its channels, and its value
    /// in `levels` (the player's channels, as last received). Two-channel
    /// clip select shows the clip number they make.
    pub(super) fn channel_info(&self, row: usize, levels: Option<Levels>) -> Option<(String, Option<String>)> {
        let (first, count) = self.channels(row)?;
        let label = if count == 2 { format!("Ch {first}, {}", first + 1) } else { format!("Ch {first}") };
        let at = (first - self.address) as usize;
        let value = levels.map(|l| if count == 2 { u16::from_be_bytes([l[at], l[at + 1]]) } else { l[at] as u16 }.to_string());
        Some((label, value))
    }
}

pub(super) struct RemoteState {
    pub(super) settings: RemoteSettings,
    /// Set by the app, never by tests, so tests open no ports.
    enabled: bool,
    /// The listeners running and the settings they were started with.
    pub(super) running: Option<(Config, Remote)>,
    pub(super) events: Sender<Event>,
    receiving_osc: bool,
    receiving_dmx: bool,
    /// How entries end, as a remote last set it.
    pub(super) end_mode: EndMode,
    /// Picture level, 0 (black) to 1, as a remote last set it.
    pub(super) intensity: f32,
    /// The player's DMX channels as last received; `None` when no desk is
    /// sending.
    pub(super) levels: Option<Levels>,
    /// The MIDI inputs listened to; `None` until MIDI is open.
    midi_inputs: Option<Vec<String>>,
    /// The last MSC message for us, as shown ("GO 3").
    pub(super) msc_last: Option<String>,
}

impl RemoteState {
    pub(super) fn new(session: &RemoteSession, events: Sender<Event>) -> Self {
        Self {
            settings: RemoteSettings::from_session(session),
            enabled: false,
            running: None,
            events,
            receiving_osc: false,
            receiving_dmx: false,
            end_mode: EndMode::Playlist,
            intensity: 1.0,
            levels: None,
            midi_inputs: None,
            msc_last: None,
        }
    }

    fn problem(&self, source: Source) -> Option<String> {
        let (_, remote) = self.running.as_ref()?;
        remote.problems().iter().find(|(s, _)| *s == source).map(|(_, p)| p.clone())
    }
}

/// Settings rows, from the first remote row.
pub(super) const OSC_ROW: usize = 0;
const DMX_ROW: usize = 1;
const UNIVERSE_ROW: usize = 2;
const ADDRESS_ROW: usize = 3;
pub(super) const CLIP_ROW: usize = 4;
const CONTROL_ROW: usize = 5;
const INTENSITY_ROW: usize = 6;
const VOLUME_ROW: usize = 7;
pub(super) const MSC_ROW: usize = 8;
const MSC_DEVICE_ROW: usize = 9;
const MSC_FORMAT_ROW: usize = 10;
pub(super) const ROWS: usize = 11;

/// The rows that take a typed number.
pub(super) fn typed_row(row: usize) -> bool {
    matches!(row, OSC_ROW | UNIVERSE_ROW | ADDRESS_ROW | MSC_DEVICE_ROW)
}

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

fn end_mode_label(mode: EndMode) -> Option<&'static str> {
    match mode {
        EndMode::Playlist => None,
        EndMode::Hold => Some("Hold at end"),
        EndMode::Loop => Some("Loop"),
        EndMode::Black => Some("Black at end"),
    }
}

impl MediaPlayer {
    /// Start listening for remotes as the settings say. Called by the app,
    /// not tests, so tests open no network ports.
    pub fn enable_remote(&mut self) {
        self.remote.enabled = true;
        self.sync_remote();
    }

    /// Restart the listeners when their settings have changed; not while
    /// a number is being typed into them, so a half-typed port is never
    /// opened.
    pub(super) fn sync_remote(&mut self) {
        let r = &mut self.remote;
        if !r.enabled || self.settings.as_ref().is_some_and(|s| s.typed.is_some() && s.selected != settings::STILL_ROW) {
            return;
        }
        let want = r.settings.config();
        if r.running.as_ref().is_some_and(|(c, _)| *c == want) {
            return;
        }
        // Stop the old listeners first, freeing their ports, and forget
        // what they set: a desk sends its look again within a second.
        r.running = None;
        r.receiving_osc = false;
        r.receiving_dmx = false;
        r.end_mode = EndMode::Playlist;
        r.intensity = 1.0;
        r.levels = None;
        r.midi_inputs = None;
        r.msc_last = None;
        let remote = Remote::start(&want, r.events.clone());
        for (source, problem) in remote.problems() {
            log::warn!("{source:?} remote: {problem}");
        }
        r.running = Some((want, remote));
    }

    pub(super) fn remote_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        // RUST_LOG=airsplice_player::remote=info shows what arrives, to
        // check a desk or `cargo xtask remote` against.
        match &event {
            Event::Command(_) => {}
            Event::Levels(levels) => log::debug!(target: "airsplice_player::remote", "DMX levels {levels:?}"),
            e => log::info!(target: "airsplice_player::remote", "{e:?}"),
        }
        match event {
            Event::Receiving(Source::Osc, on) => self.remote.receiving_osc = on,
            Event::Receiving(Source::Msc, _) => {}
            Event::Receiving(Source::Dmx, on) => {
                self.remote.receiving_dmx = on;
                if !on {
                    self.remote.levels = None;
                }
            }
            Event::Levels(levels) => self.remote.levels = Some(levels),
            Event::MidiInputs(names) => self.remote.midi_inputs = Some(names),
            Event::Msc(label) => self.remote.msc_last = Some(label),
            Event::Command(command) => self.remote_command(command, window, cx),
        }
        cx.notify();
    }

    pub(super) fn remote_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        log::info!(target: "airsplice_player::remote", "{command:?}");
        let playing = self.player.as_ref().is_some_and(|p| !p.is_paused()) && !self.ended;
        match command {
            Command::Play(n) => {
                if n >= 1 && n <= self.playlist.len() {
                    self.play_index(n - 1, window, cx);
                } else {
                    let len = self.playlist.len();
                    let has = if len == 1 { "1 entry".to_string() } else { format!("{len} entries") };
                    self.notice = Some(format!("No clip {n}: the playlist has {has}"));
                    log::info!(target: "airsplice_player::remote", "no clip {n}: the playlist has {has}");
                }
            }
            Command::Pause if playing => self.play_pause(&PlayPause, window, cx),
            Command::Resume if !playing => self.play_pause(&PlayPause, window, cx),
            Command::Pause | Command::Resume => {}
            Command::Stop => {
                if self.active.is_some() {
                    self.stop(&Stop, window, cx);
                }
            }
            Command::Next => self.next_track(&NextTrack, window, cx),
            Command::Previous => self.previous_track(&PreviousTrack, window, cx),
            Command::EndMode(mode) => self.remote.end_mode = mode,
            Command::Intensity(level) => self.remote.intensity = level.clamp(0.0, 1.0),
            Command::Volume(level) => self.set_volume(level, cx),
        }
        cx.notify();
    }

    /// Picture level for drawing, 0 (black) to 1.
    pub(in crate::ui) fn intensity(&self) -> f32 {
        self.remote.intensity
    }

    /// For the status bar: what a remote has set that changes playback.
    pub(super) fn remote_status(&self) -> Option<String> {
        let mut parts: Vec<String> = end_mode_label(self.remote.end_mode).map(String::from).into_iter().collect();
        if self.remote.intensity < 1.0 {
            parts.push(format!("Intensity {}%", (self.remote.intensity * 100.0).round()));
        }
        (!parts.is_empty()).then(|| parts.join("  ·  "))
    }

    fn change_remote(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut RemoteSettings)) {
        change(&mut self.remote.settings);
        self.remote.settings.clamp();
        cx.notify();
    }

    /// Enter (or a click) on remote row `row`. `was_typing`: it ended
    /// typing a number there.
    pub(super) fn remote_toggle(&mut self, row: usize, was_typing: bool, cx: &mut Context<Self>) {
        match row {
            OSC_ROW if was_typing => cx.notify(),
            OSC_ROW => self.change_remote(cx, |s| s.osc = !s.osc),
            DMX_ROW => self.change_remote(cx, |s| s.dmx = !s.dmx),
            UNIVERSE_ROW | ADDRESS_ROW => {
                if !was_typing && let Some(s) = self.settings.as_mut() {
                    s.typed = Some(String::new());
                }
                cx.notify();
            }
            CLIP_ROW => self.change_remote(cx, |s| s.personality.wide_clip = !s.personality.wide_clip),
            CONTROL_ROW => self.change_remote(cx, |s| s.personality.control = !s.personality.control),
            INTENSITY_ROW => self.change_remote(cx, |s| s.personality.intensity = !s.personality.intensity),
            VOLUME_ROW => self.change_remote(cx, |s| s.personality.volume = !s.personality.volume),
            MSC_ROW => self.change_remote(cx, |s| s.msc = !s.msc),
            MSC_DEVICE_ROW => {
                if !was_typing && let Some(s) = self.settings.as_mut() {
                    s.typed = Some(String::new());
                }
                cx.notify();
            }
            MSC_FORMAT_ROW => self.change_remote(cx, |s| s.msc_any_format = !s.msc_any_format),
            _ => {}
        }
    }

    /// Left and Right on remote row `row`.
    pub(super) fn remote_adjust(&mut self, row: usize, by: i64, cx: &mut Context<Self>) {
        let step = |v: u16, min: u16, max: u16| (v as i64 + by).clamp(min as i64, max as i64) as u16;
        if let Some(s) = self.settings.as_mut() {
            s.typed = None;
        }
        match row {
            OSC_ROW => self.change_remote(cx, |s| s.osc_port = step(s.osc_port, 1, u16::MAX)),
            DMX_ROW => self.change_remote(cx, |s| {
                s.protocol = if by < 0 { Protocol::ArtNet } else { Protocol::Sacn };
            }),
            UNIVERSE_ROW => self.change_remote(cx, |s| s.universe = step(s.universe, 0, u16::MAX)),
            ADDRESS_ROW => self.change_remote(cx, |s| s.address = step(s.address, 1, 512)),
            CLIP_ROW => self.change_remote(cx, |s| s.personality.wide_clip = by > 0),
            MSC_DEVICE_ROW => self.change_remote(cx, |s| s.msc_device = step(s.msc_device as u16, 0, msc::MAX_DEVICE as u16) as u8),
            MSC_FORMAT_ROW => self.change_remote(cx, |s| s.msc_any_format = by < 0),
            _ => {}
        }
    }

    /// A key typed on remote row `row`: digits (and Backspace) edit its
    /// number. Whether the key was used.
    pub(super) fn remote_type(&mut self, row: usize, key: &str, cx: &mut Context<Self>) -> bool {
        let s = &self.remote.settings;
        let (min, max) = match row {
            OSC_ROW => (1, u16::MAX),
            UNIVERSE_ROW => (*s.protocol.universes().start(), *s.protocol.universes().end()),
            ADDRESS_ROW => (1, s.max_address()),
            MSC_DEVICE_ROW => (0, msc::MAX_DEVICE as u16),
            _ => return false,
        };
        let Some(screen) = self.settings.as_mut() else { return false };
        let Some(typed) = settings::type_number(screen.typed.as_deref().unwrap_or(""), key, max as u32) else { return false };
        let value = typed.parse::<u16>().unwrap_or(0).max(min);
        screen.typed = Some(typed);
        self.change_remote(cx, |s| match row {
            OSC_ROW => s.osc_port = value,
            UNIVERSE_ROW => s.universe = value,
            ADDRESS_ROW => s.address = value,
            _ => s.msc_device = value as u8,
        });
        true
    }

    /// Open the help for settings row `ix`, or close it.
    fn toggle_remote_help(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(s) = self.settings.as_mut() {
            s.selected = ix;
            s.typed = None;
            s.audio_menu = None;
            s.help = if s.help == Some(ix) { None } else { Some(ix) };
        }
        cx.notify();
    }

    /// The OSC, DMX and MSC sections of the settings. `first` is the first
    /// remote row's index; `help` the row whose help is open.
    pub(super) fn render_remote_settings(&self, first: usize, selected: usize, typed: Option<&str>, help: Option<usize>, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let s = &self.remote.settings;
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
            let (label, value) = s.channel_info(r, self.remote.levels).filter(|_| s.dmx)?;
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
            .child(settings::checkbox(s.osc, true))
            .child(label("Listen for OSC", true))
            .child(div().flex_none().text_xs().text_color(Theme::text_muted()).child("Port"))
            .child(number(OSC_ROW, "remote-osc-port", s.osc_port, s.osc, cx));
        let osc = section("OSC")
            .child(osc_row)
            .child(note("Clips fire with /airsplice/clip/<n>.".into()))
            .children(status(s.osc, self.remote.receiving_osc, self.remote.problem(Source::Osc), format!("Waiting for messages on port {}", s.osc_port)));

        let dmx_row = clickable(row(DMX_ROW, "remote-dmx"), DMX_ROW, cx)
            .child(settings::checkbox(s.dmx, true))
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
            clickable(row(r, id), r, cx).child(settings::checkbox(on, s.dmx)).child(label_help(r, text, s.dmx, cx)).children(channel_info(r))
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
                self.remote.receiving_dmx,
                self.remote.problem(Source::Dmx),
                format!("Waiting for {} on universe {}", s.protocol.name(), s.universe),
            ));
        let msc_row = clickable(row(MSC_ROW, "remote-msc"), MSC_ROW, cx)
            .child(settings::checkbox(s.msc, true))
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
            match (self.remote.problem(Source::Msc), &self.remote.msc_last, &self.remote.midi_inputs) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_patch_fits_in_the_universe_and_names_each_channel() {
        let mut s = RemoteSettings::from_session(&RemoteSession { dmx_address: 600, ..Default::default() });
        assert_eq!(s.address, 511, "clip and control end at 512");
        assert_eq!(s.patch(), "Universe 0, channels 511 to 512: clip, control");
        s.personality = Personality { wide_clip: true, control: true, intensity: true, volume: true };
        s.clamp();
        assert_eq!(s.address, 508);
        assert_eq!(s.patch(), "Universe 0, channels 508 to 512: clip (coarse, fine), control, intensity, volume");
        s.personality = Personality { wide_clip: false, control: false, intensity: false, volume: false };
        assert_eq!(s.patch(), "Universe 0, channel 508: clip");
        // sACN universes start at 1.
        s.protocol = Protocol::Sacn;
        s.clamp();
        assert_eq!(s.universe, 1);
        assert_eq!(RemoteSettings::from_session(&s.to_session()), s);
    }

    #[test]
    fn each_channel_row_shows_its_channels_and_value() {
        let mut s = RemoteSettings::from_session(&RemoteSession { dmx_address: 10, dmx_intensity: true, ..Default::default() });
        let levels = Some([3, 120, 200, 0, 0]);
        assert_eq!(s.channel_info(CLIP_ROW, levels), Some(("Ch 10".into(), Some("3".into()))));
        assert_eq!(s.channel_info(CONTROL_ROW, levels), Some(("Ch 11".into(), Some("120".into()))));
        assert_eq!(s.channel_info(INTENSITY_ROW, None), Some(("Ch 12".into(), None)), "nothing received");
        assert_eq!(s.channel_info(VOLUME_ROW, levels), None, "switched off");
        assert_eq!(s.channel_info(UNIVERSE_ROW, levels), None, "not a channel");
        // Two-channel clip select: the clip number they make, and the rest
        // move along.
        s.personality.wide_clip = true;
        assert_eq!(s.channel_info(CLIP_ROW, Some([1, 2, 60, 255, 0])), Some(("Ch 10, 11".into(), Some("258".into()))));
        assert_eq!(s.channel_info(CONTROL_ROW, Some([1, 2, 60, 255, 0])), Some(("Ch 12".into(), Some("60".into()))));
        assert_eq!(s.channel_info(INTENSITY_ROW, Some([1, 2, 60, 255, 0])), Some(("Ch 13".into(), Some("255".into()))));
    }

    #[test]
    fn nothing_listens_until_switched_on() {
        let s = RemoteSettings::from_session(&RemoteSession::default());
        assert_eq!(s.config(), Config { osc: None, dmx: None, msc: None });
        let on = RemoteSettings { osc: true, dmx: true, msc: true, ..s };
        let config = on.config();
        assert_eq!(config.msc, Some(Filter { device: 1, any_format: true }));
        assert_eq!(config.osc, Some(8000));
        assert_eq!(config.dmx.map(|d| (d.protocol, d.port)), Some((Protocol::ArtNet, 6454)));
    }
}
