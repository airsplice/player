//! Remote control (see `crate::remote`) in the app: its settings, carrying
//! out what remotes send, and its rows in the settings.

use async_channel::Sender;

use super::*;
use crate::remote::personality::Levels;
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
    /// The listeners being started on the `remote-setup` thread, once it
    /// has stopped those before them, and the settings they are for.
    starting: Option<(Config, std::sync::mpsc::Receiver<Remote>)>,
    pub(super) events: Sender<Event>,
    pub(super) receiving_osc: bool,
    pub(super) receiving_dmx: bool,
    /// How entries end, as a remote last set it.
    pub(super) end_mode: EndMode,
    /// Picture level, 0 (black) to 1, as a remote last set it.
    pub(super) intensity: f32,
    /// The player's DMX channels as last received; `None` when no desk is
    /// sending.
    pub(super) levels: Option<Levels>,
    /// The MIDI inputs listened to; `None` until MIDI is open.
    pub(super) midi_inputs: Option<Vec<String>>,
    /// The last MSC message for us, as shown ("GO 3").
    pub(super) msc_last: Option<String>,
}

impl RemoteState {
    pub(super) fn new(session: &RemoteSession, events: Sender<Event>) -> Self {
        Self {
            settings: RemoteSettings::from_session(session),
            enabled: false,
            running: None,
            starting: None,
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

    /// Restart the listeners when their settings have changed; not while
    /// a number is being typed into them (`typing`), so a half-typed port
    /// is never opened. True when listeners just started have been taken
    /// in, so what the settings show of them has changed.
    ///
    /// Stopping listeners joins their threads, and starting MIDI can wait
    /// seconds for the system, so both are done on a thread of their own
    /// (`remote-setup`), the old ones stopped before the new ones start so
    /// the ports are free. This only hands them over and, on a later
    /// call, takes the new ones in. One restart runs at a time: settings
    /// changed again meanwhile are acted on when it is done.
    fn sync(&mut self, typing: bool) -> bool {
        let mut arrived = false;
        if let Some((config, started)) = self.starting.take() {
            match started.try_recv() {
                Ok(remote) => {
                    for (source, problem) in remote.problems() {
                        log::warn!("{source:?} remote: {problem}");
                    }
                    self.running = Some((config, remote));
                    arrived = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.starting = Some((config, started));
                    return false;
                }
                // The thread died: start over.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if !self.enabled || typing {
            return arrived;
        }
        let want = self.settings.config();
        if self.running.as_ref().is_some_and(|(c, _)| *c == want) {
            return arrived;
        }
        // Forget what the old listeners set: a desk sends its look again
        // within a second.
        let old = self.running.take().map(|(_, remote)| remote);
        self.receiving_osc = false;
        self.receiving_dmx = false;
        self.end_mode = EndMode::Playlist;
        self.intensity = 1.0;
        self.levels = None;
        self.midi_inputs = None;
        self.msc_last = None;
        let (started, arrives) = std::sync::mpsc::channel();
        let (config, events) = (want.clone(), self.events.clone());
        let spawned = std::thread::Builder::new().name("remote-setup".into()).spawn(move || {
            // Stop the old listeners first, freeing their ports.
            drop(old);
            let _ = started.send(Remote::start(&config, events));
        });
        match spawned {
            Ok(_) => self.starting = Some((want, arrives)),
            // Tried again at the next call.
            Err(e) => log::warn!("remote: cannot start the listeners ({e})"),
        }
        true
    }

    /// Take in what a listener sent: the command to carry out, if it is
    /// one; otherwise what it says about the remotes is noted.
    fn receive(&mut self, event: Event) -> Option<Command> {
        // RUST_LOG=airsplice_player::remote=info shows what arrives, to
        // check a desk or `cargo xtask remote` against.
        match &event {
            Event::Command(_) => {}
            Event::Levels(levels) => log::debug!(target: "airsplice_player::remote", "DMX levels {levels:?}"),
            e => log::info!(target: "airsplice_player::remote", "{e:?}"),
        }
        match event {
            Event::Receiving(Source::Osc, on) => self.receiving_osc = on,
            Event::Receiving(Source::Msc, _) => {}
            Event::Receiving(Source::Dmx, on) => {
                self.receiving_dmx = on;
                if !on {
                    self.levels = None;
                }
            }
            Event::Levels(levels) => self.levels = Some(levels),
            Event::MidiInputs(names) => self.midi_inputs = Some(names),
            Event::Msc(label) => self.msc_last = Some(label),
            Event::Command(command) => return Some(command),
        }
        None
    }

    /// For the status bar: what a remote has set that changes playback.
    pub(super) fn status(&self) -> Option<String> {
        let mut parts: Vec<String> = end_mode_label(self.end_mode).map(String::from).into_iter().collect();
        if self.intensity < 1.0 {
            parts.push(format!("Intensity {}%", (self.intensity * 100.0).round()));
        }
        (!parts.is_empty()).then(|| parts.join("  ·  "))
    }

    pub(super) fn problem(&self, source: Source) -> Option<String> {
        let (_, remote) = self.running.as_ref()?;
        remote.problems().iter().find(|(s, _)| *s == source).map(|(_, p)| p.clone())
    }
}

/// Settings rows, from the first remote row.
pub(super) const OSC_ROW: usize = 0;
pub(super) const DMX_ROW: usize = 1;
pub(super) const UNIVERSE_ROW: usize = 2;
pub(super) const ADDRESS_ROW: usize = 3;
pub(super) const CLIP_ROW: usize = 4;
pub(super) const CONTROL_ROW: usize = 5;
pub(super) const INTENSITY_ROW: usize = 6;
pub(super) const VOLUME_ROW: usize = 7;
pub(super) const MSC_ROW: usize = 8;
pub(super) const MSC_DEVICE_ROW: usize = 9;
pub(super) const MSC_FORMAT_ROW: usize = 10;
pub(super) const ROWS: usize = 11;

/// The rows that take a typed number.
pub(super) fn typed_row(row: usize) -> bool {
    matches!(row, OSC_ROW | UNIVERSE_ROW | ADDRESS_ROW | MSC_DEVICE_ROW)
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
        let _ = self.sync_remote();
    }

    /// Restart the listeners when their settings have changed; not while
    /// a number is being typed into them, so a half-typed port is never
    /// opened.
    pub(super) fn sync_remote(&mut self) -> bool {
        let typing = self.settings.as_ref().is_some_and(|s| s.typed.is_some() && s.selected != settings::STILL_ROW);
        self.remote.sync(typing)
    }

    pub(super) fn remote_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.remote.receive(event) {
            self.remote_command(command, window, cx);
        }
        cx.notify();
    }
    /// Carry out what a remote sent. Any command turns autoplay off
    /// again: the remote says when the next entry plays, even after it
    /// was switched back on by hand.
    pub(super) fn remote_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        log::info!(target: "airsplice_player::remote", "{command:?}");
        self.autoplay = false;
        let playing = self.shown.player.as_ref().is_some_and(|p| !p.is_paused()) && !self.shown.ended;
        match command {
            Command::Play(n) => {
                if n >= 1 && n <= self.playlist.entries.len() {
                    self.play_index(n - 1, window, cx);
                } else {
                    let len = self.playlist.entries.len();
                    let has = if len == 1 { "1 entry".to_string() } else { format!("{len} entries") };
                    self.notice = Some(format!("No clip {n}: the playlist has {has}"));
                    log::info!(target: "airsplice_player::remote", "no clip {n}: the playlist has {has}");
                }
            }
            // An entry on its way comes in as last asked: Play then Pause
            // ends on it paused, whether or not it had opened yet.
            Command::Pause | Command::Resume if self.opening.is_some() => {
                if let Some(o) = self.opening.as_mut() {
                    o.autoplay = command == Command::Resume;
                }
            }
            Command::Pause if playing => self.play_pause(&PlayPause, window, cx),
            Command::Resume if !playing => self.play_pause(&PlayPause, window, cx),
            Command::Pause | Command::Resume => {}
            Command::Stop => {
                self.opening = None;
                if self.tabs.active.is_some() {
                    self.stop(&Stop, window, cx);
                }
            }
            Command::Next => self.next_track(&NextTrack, window, cx),
            Command::Previous => self.previous_track(&PreviousTrack, window, cx),
            Command::EndMode(mode) => self.remote.end_mode = mode,
            Command::Intensity(level) => self.remote.intensity = level.clamp(0.0, 1.0),
            Command::Volume(level) => self.set_volume(level, cx),
        }
        // The outputs follow at once, not at the window's next tick.
        self.publish();
        cx.notify();
    }

    /// Picture level for drawing, 0 (black) to 1.
    pub(in crate::ui) fn intensity(&self) -> f32 {
        self.remote.intensity
    }

    fn change_remote(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut RemoteSettings)) {
        change(&mut self.remote.settings);
        self.remote.settings.clamp();
        cx.notify();
    }

    /// Switch a remote on or off. On, it turns autoplay off: the remote
    /// says when the next entry plays.
    fn switch_remote(&mut self, cx: &mut Context<Self>, switch: impl FnOnce(&mut RemoteSettings) -> &mut bool) {
        let on = switch(&mut self.remote.settings);
        *on = !*on;
        if *on {
            self.autoplay = false;
        }
        self.remote.settings.clamp();
        cx.notify();
    }

    /// Enter (or a click) on remote row `row`. `was_typing`: it ended
    /// typing a number there.
    pub(super) fn remote_toggle(&mut self, row: usize, was_typing: bool, cx: &mut Context<Self>) {
        match row {
            OSC_ROW if was_typing => cx.notify(),
            OSC_ROW => self.switch_remote(cx, |s| &mut s.osc),
            DMX_ROW => self.switch_remote(cx, |s| &mut s.dmx),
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
            MSC_ROW => self.switch_remote(cx, |s| &mut s.msc),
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
    pub(super) fn toggle_remote_help(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(s) = self.settings.as_mut() {
            s.selected = ix;
            s.typed = None;
            s.audio_menu = None;
            s.help = if s.help == Some(ix) { None } else { Some(ix) };
        }
        cx.notify();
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
    fn what_listeners_say_is_noted_and_commands_are_passed_on() {
        let (tx, _rx) = async_channel::unbounded();
        let mut r = RemoteState::new(&RemoteSession::default(), tx);
        assert!(r.receive(Event::Levels([1, 2, 3, 4, 5])).is_none());
        assert_eq!(r.levels, Some([1, 2, 3, 4, 5]));
        assert!(r.receive(Event::Receiving(Source::Dmx, false)).is_none());
        assert_eq!(r.levels, None, "a desk gone quiet");
        assert!(matches!(r.receive(Event::Command(Command::Pause)), Some(Command::Pause)));
        assert_eq!(r.status(), None, "nothing set");
        (r.end_mode, r.intensity) = (EndMode::Hold, 0.5);
        assert_eq!(r.status().as_deref(), Some("Hold at end  ·  Intensity 50%"));
        assert!(!r.sync(false));
        assert!(r.running.is_none() && r.starting.is_none(), "not enabled by the app: no ports opened");
    }

    /// Starting and stopping listeners is handed to a thread of its own:
    /// the caller (the window's tick) gets them on a later call.
    #[test]
    fn listeners_start_and_stop_off_the_callers_thread() {
        let wait = |r: &mut RemoteState, what: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while r.starting.is_some() {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(std::time::Duration::from_millis(5));
                r.sync(false);
            }
        };
        let (tx, _rx) = async_channel::unbounded();
        let mut r = RemoteState::new(&RemoteSession::default(), tx);
        r.enabled = true;
        // Any free port.
        (r.settings.osc, r.settings.osc_port) = (true, 0);
        r.sync(false);
        assert!(r.running.is_none() && r.starting.is_some(), "handed over, not started here");
        wait(&mut r, "the listeners to start");
        let (config, remote) = r.running.as_ref().expect("the listeners, once started");
        assert_eq!(config.osc, Some(0));
        assert!(remote.problems().is_empty(), "{:?}", remote.problems());
        assert!(!r.sync(false), "nothing to do while the settings stay as they are");

        // Switched off: the old listeners are handed over to be stopped.
        r.settings.osc = false;
        r.sync(false);
        assert!(r.running.is_none() && r.starting.is_some());
        wait(&mut r, "the listeners to stop");
        assert_eq!(r.running.as_ref().map(|(c, _)| c.clone()), Some(Config::default()));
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
