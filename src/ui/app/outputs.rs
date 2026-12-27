//! The external outputs, and the audio output device.
//!
//! Outputs are chosen per display in the settings, by each display's
//! stable id, and any number can be on at once, all showing the same
//! picture. The status bar button switches them all on and off. While a chosen
//! display is connected the picture is full screen on it; when it is
//! unplugged its window closes, and it comes back when the display does,
//! without anyone touching the controls.
//!
//! Sound goes to one audio output device: the system default unless one
//! is chosen in the settings, also by stable id. A chosen device that is
//! not connected falls back to the default.

use super::*;

/// How often the connected displays are checked, so an output display
/// plugged in or out is noticed.
const DISPLAY_POLL: Duration = Duration::from_millis(500);

/// How often the audio output devices are listed while the settings are
/// open, so one plugged in or out shows up.
const AUDIO_DEVICE_POLL: Duration = Duration::from_secs(2);

/// A connected display, as the settings name it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Screen {
    /// Stable across reconnects and restarts; what the setting stores.
    pub(super) uuid: String,
    pub(super) label: String,
    pub(super) size: String,
    /// The controls are on this display.
    pub(super) here: bool,
}

impl Screen {
    /// The detail shown next to a display in the settings.
    pub(super) fn detail(&self) -> String {
        if self.here { format!("{}, covers this window", self.size) } else { self.size.clone() }
    }
}

/// One fullscreen output window and the display it is on.
pub(super) struct Output {
    pub(super) window: WindowHandle<OutputView>,
    pub(super) uuid: String,
    pub(super) label: String,
}

/// The output windows and the displays chosen for them.
pub(super) struct Outputs {
    /// The output windows open now, one per display.
    pub(super) open: Vec<Output>,
    /// Stable ids of the displays chosen as outputs, connected or not.
    pub(super) chosen: Vec<String>,
    /// The outputs' on/off switch (the status bar button). Off keeps the
    /// chosen displays for next time.
    pub(super) on: bool,
    /// The largest output window, in physical pixels; video is decoded
    /// and upscaled for whichever is bigger, this or the main window.
    pub(super) largest: (u32, u32),
    /// Output windows asked for but not open yet.
    pub(super) opening: Vec<String>,
    /// When the displays were last looked at.
    pub(super) checked: Instant,
}

/// Which output windows to open and close so the outputs follow the
/// setting: one on every chosen display that is connected, none elsewhere.
fn plan(chosen: &[String], connected: &[&str], open: &[&str]) -> (Vec<String>, Vec<String>) {
    let want: Vec<&str> = chosen.iter().map(String::as_str).filter(|c| connected.contains(c)).collect();
    let to_open = want.iter().filter(|w| !open.contains(w)).map(|w| w.to_string()).collect();
    let to_close = open.iter().filter(|o| !want.contains(o)).map(|o| o.to_string()).collect();
    (to_open, to_close)
}

impl Outputs {
    pub(super) fn new(chosen: Vec<String>, on: bool) -> Self {
        Self {
            open: Vec::new(),
            chosen,
            on,
            largest: (0, 0),
            opening: Vec::new(),
            // Long ago, so the first tick opens a remembered output.
            checked: Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now),
        }
    }

    pub(super) fn is_chosen(&self, uuid: &str) -> bool {
        self.chosen.iter().any(|u| u == uuid)
    }

    /// Choose the display, or stop choosing it.
    pub(super) fn toggle_choice(&mut self, uuid: String) {
        if self.is_chosen(&uuid) {
            self.chosen.retain(|u| *u != uuid);
        } else {
            self.chosen.push(uuid);
        }
    }

    /// Whether any output is meant to be showing: switched on, with at
    /// least one display chosen.
    pub(super) fn live(&self) -> bool {
        self.on && !self.chosen.is_empty()
    }

    /// The windows to open and to close, with the displays `connected` now.
    fn plan(&self, connected: &[&str]) -> (Vec<String>, Vec<String>) {
        // Opening counts as open, so a slow open is not started twice.
        let open: Vec<&str> = self.open.iter().map(|o| o.uuid.as_str()).chain(self.opening.iter().map(String::as_str)).collect();
        let chosen: &[String] = if self.on { &self.chosen } else { &[] };
        plan(chosen, connected, &open)
    }

    /// The footer's words for the outputs, when any are chosen.
    pub(super) fn status(&self) -> Option<String> {
        if self.chosen.is_empty() {
            return None;
        }
        if !self.on {
            return Some("Outputs off".into());
        }
        let mut parts: Vec<String> = self.open.iter().map(|o| o.label.clone()).collect();
        let shown = self.open.len() + self.opening.len();
        let missing = self.chosen.len().saturating_sub(shown);
        if missing > 0 {
            parts.push(if missing == 1 && shown == 0 { "display not connected".into() } else { format!("{missing} not connected") });
        }
        if parts.is_empty() {
            return None;
        }
        let noun = if self.chosen.len() > 1 { "Outputs" } else { "Output" };
        Some(format!("{noun}: {}", parts.join(", ")))
    }
}

/// The audio output device chosen, and those connected.
pub(super) struct AudioOutputs {
    /// Stable id of the device chosen in the settings; `None` follows the
    /// system default.
    pub(super) chosen: Option<String>,
    /// The devices connected, as last listed for the settings.
    pub(super) devices: Vec<audio::OutputDevice>,
    /// When `devices` was listed.
    pub(super) listed_at: Instant,
    /// They are being listed now, in the background: asking the system
    /// for its devices can take a while, with a sound server that is slow
    /// to answer.
    listing: bool,
}

impl AudioOutputs {
    pub(super) fn new(chosen: Option<String>) -> Self {
        Self { chosen, devices: Vec::new(), listed_at: Instant::now(), listing: false }
    }

    /// Whether to list the devices again: they were last listed a while
    /// ago, and are not being listed now.
    fn due(&self) -> bool {
        !self.listing && self.listed_at.elapsed() >= AUDIO_DEVICE_POLL
    }

    /// Take in the devices just listed. Whether they changed.
    fn listed(&mut self, devices: Vec<audio::OutputDevice>) -> bool {
        self.listing = false;
        self.listed_at = Instant::now();
        let changed = self.devices != devices;
        self.devices = devices;
        changed
    }

    /// The choices: the system default, then each device connected, as
    /// (stable id, name).
    pub(super) fn choices(&self) -> Vec<(Option<String>, String)> {
        std::iter::once((None, "System default".to_string()))
            .chain(self.devices.iter().map(|d| (Some(d.id.clone()), d.name.clone())))
            .collect()
    }

    /// Where the chosen output is in [`Self::choices`]; the system default
    /// when the chosen device is not connected.
    pub(super) fn choice_ix(&self) -> usize {
        self.chosen.as_ref().and_then(|id| self.devices.iter().position(|d| d.id == *id)).map_or(0, |i| i + 1)
    }

    /// Whether the device chosen is connected (the system default always is).
    pub(super) fn chosen_connected(&self) -> bool {
        self.chosen.as_ref().is_none_or(|_| self.choice_ix() > 0)
    }
}

fn display_for(uuid: &str, cx: &App) -> Option<DisplayId> {
    cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|u| u.to_string() == uuid)).map(|d| d.id())
}

impl Show {

    // ---- audio output -------------------------------------------------------

    /// Called every tick while the settings are open; lists the audio
    /// outputs every [`AUDIO_DEVICE_POLL`].
    pub(super) fn poll_audio_devices(&mut self, cx: &mut Context<Self>) {
        if self.audio.due() {
            self.list_audio_devices(cx);
        }
    }

    /// List the audio outputs on a background thread, and take the list
    /// in when it is ready.
    pub(super) fn list_audio_devices(&mut self, cx: &mut Context<Self>) {
        if self.audio.listing {
            return;
        }
        self.audio.listing = true;
        let listed = cx.background_executor().spawn(async { audio::output_devices() });
        cx.spawn(async move |this, cx| {
            let devices = listed.await;
            let _ = this.update(cx, |this, cx| {
                if this.audio.listed(devices) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Send sound to the device with stable id `id`, or the system default
    /// for `None`. Remembered. Every open file with sound holds a stream on
    /// the old device, so each is reopened where it was.
    pub(super) fn set_audio_output(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.audio.chosen == id {
            return;
        }
        self.audio.chosen = id;
        // An entry being opened is opened again, on the new device.
        if let Some(o) = self.opening.take() {
            self.request(o.ix, o.autoplay, o.start_at, o.dissolve, cx);
        }
        self.preloading = None;
        self.end_dissolve();
        // Each is opened in the background and takes over when it is
        // ready; until then the file plays on, on the old device.
        for t in 0..self.tabs.open.len() {
            let tab = &self.tabs.open[t];
            let active = self.tabs.active == Some(t);
            // One still on its way is opened again from where it was to start.
            let on_its_way = tab.opening.as_ref().filter(|o| !o.reopen).map(|o| o.start_at);
            let loaded = if active { Some(&self.shown) } else { tab.parked.as_ref() };
            if let Some(start_at) = on_its_way {
                let play = tab.opening.as_ref().is_some_and(|o| o.play);
                self.open_tab(t, start_at, false, cx);
                if let Some(o) = self.tabs.open[t].opening.as_mut() {
                    o.play = play;
                }
            } else if let Some(position) = loaded.filter(|l| l.has_sound()).and_then(|l| l.player.as_ref()).map(|p| p.position()) {
                self.open_tab(t, position, true, cx);
            }
        }
        // Opened again, on the new device, when next wanted.
        if let Some((_, l)) = self.preloaded.take_if(|(_, l)| l.has_sound()) {
            l.release(&mut self.bin);
        }
        cx.notify();
    }
}

impl MediaPlayer {
    /// Connected displays, the primary one first, numbered in that order.
    pub(super) fn screens(&self, window: &Window, cx: &App) -> Vec<Screen> {
        let mut displays = cx.displays();
        let primary = cx.primary_display().map(|d| d.id());
        displays.sort_by_key(|d| Some(d.id()) != primary);
        let here = window.display(cx).map(|d| d.id());
        displays
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let uuid = d.uuid().inspect_err(|e| log::debug!("display {:?} has no stable id: {e}", d.id())).ok()?;
                let size = d.bounds().size;
                Some(Screen {
                    uuid: uuid.to_string(),
                    label: format!("Display {}", i + 1),
                    size: format!("{} × {}", f32::from(size.width).round(), f32::from(size.height).round()),
                    here: Some(d.id()) == here,
                })
            })
            .collect()
    }

    /// Turn the output on one display on or off. Takes effect now and is
    /// remembered.
    pub(super) fn toggle_output(&mut self, uuid: String, window: &mut Window, cx: &mut Context<Self>) {
        self.outputs.toggle_choice(uuid);
        self.show.update(cx, |s, _| s.notice = None);
        self.sync_output(window, cx);
        cx.notify();
    }

    /// The status bar button: switch the outputs on or off, keeping the
    /// chosen displays. With none chosen yet, it opens the settings to
    /// choose some.
    pub(super) fn toggle_outputs(&mut self, _: &ToggleOutputs, window: &mut Window, cx: &mut Context<Self>) {
        if self.outputs.chosen.is_empty() {
            if self.settings.is_none() {
                self.open_settings(&OpenSettings, window, cx);
                self.settings_tab(SettingsTab::Outputs, window, cx);
            }
            return;
        }
        self.outputs.on = !self.outputs.on;
        self.show.update(cx, |s, _| s.notice = None);
        self.sync_output(window, cx);
        cx.notify();
    }

    /// Open and close output windows to match the setting and the displays
    /// connected now.
    pub(super) fn sync_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.outputs.checked = Instant::now();
        // Closed by something other than us: take that as turning that
        // output off, rather than reopening it.
        let windows: Vec<_> = cx.windows().iter().map(|w| w.window_id()).collect();
        let (alive, closed): (Vec<Output>, Vec<Output>) =
            std::mem::take(&mut self.outputs.open).into_iter().partition(|o| windows.contains(&o.window.window_id()));
        self.outputs.open = alive;
        for out in closed {
            self.outputs.chosen.retain(|u| *u != out.uuid);
            cx.notify();
        }
        // Whatever was just chosen or switched is in the session at once.
        self.note_outputs(cx);

        // The biggest output window, for the size video is decoded and
        // upscaled to.
        let sizes: Vec<(u32, u32)> = self
            .outputs
            .open
            .iter()
            .filter_map(|o| {
                o.window
                    .update(cx, |_, w, _| {
                        let (size, scale) = (w.viewport_size(), w.scale_factor());
                        ((f32::from(size.width) * scale) as u32, (f32::from(size.height) * scale) as u32)
                    })
                    .ok()
            })
            .collect();
        self.outputs.largest = sizes.into_iter().max_by_key(|(w, h)| *w as u64 * *h as u64).unwrap_or((0, 0));

        let screens = self.screens(window, cx);
        let connected: Vec<&str> = screens.iter().map(|s| s.uuid.as_str()).collect();
        let (to_open, to_close) = self.outputs.plan(&connected);
        for uuid in to_close {
            let Some(ix) = self.outputs.open.iter().position(|o| o.uuid == uuid) else { continue };
            let out = self.outputs.open.remove(ix);
            let _ = out.window.update(cx, |_, window, _| window.remove_window());
            // Still chosen, so its display went away. Closing beats letting
            // the OS move the window onto another display.
            if self.outputs.on && self.outputs.is_chosen(&out.uuid) {
                let notice = format!("{} disconnected", out.label);
                self.show.update(cx, |s, _| s.notice = Some(notice));
            }
            cx.notify();
        }
        for uuid in to_open {
            let label = screens.iter().find(|s| s.uuid == uuid).map_or_else(String::new, |s| s.label.clone());
            self.open_output(uuid, label, window, cx);
        }
    }

    fn open_output(&mut self, uuid: String, label: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(display) = display_for(&uuid, cx) else { return };
        self.outputs.opening.push(uuid.clone());
        let main = window.window_handle();
        let me = cx.entity();
        let show = self.show.clone();
        // The new window draws at once and reads this view, so it opens
        // once this update is over.
        cx.defer(move |cx| {
            let opened = output::open(display, &show, main, cx);
            me.update(cx, |this, cx| {
                this.outputs.opening.retain(|u| *u != uuid);
                match opened {
                    Ok(handle) if this.outputs.on && this.outputs.is_chosen(&uuid) => this.outputs.open.push(Output { window: handle, uuid, label }),
                    // Switched off while it opened.
                    Ok(handle) => {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    // Not retried: the user turns it on again if they want it.
                    Err(e) => {
                        this.outputs.chosen.retain(|u| *u != uuid);
                        this.note_outputs(cx);
                        let notice = format!("Couldn't open the output on {label}: {e}");
                        this.show.update(cx, |s, _| s.notice = Some(notice));
                    }
                }
                cx.notify();
            });
            // Keep the keyboard on the controls.
            let _ = main.update(cx, |_, window, _| window.activate_window());
        });
    }

    /// Called every tick; looks at the displays every [`DISPLAY_POLL`].
    pub(super) fn poll_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.outputs.checked.elapsed() >= DISPLAY_POLL {
            self.sync_output(window, cx);
        }
    }

    /// Open the audio output list, highlighting the current choice, or
    /// close it.
    pub(super) fn toggle_audio_menu(&mut self, cx: &mut Context<Self>) {
        let current = self.show.read(cx).audio.choice_ix();
        if let Some(s) = self.settings.as_mut() {
            s.audio_menu = if s.audio_menu.is_some() { None } else { Some(current) };
            cx.notify();
        }
    }

    /// Choose audio output `ix` from the list, and close it.
    pub(super) fn pick_audio(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.settings.as_mut() {
            s.audio_menu = None;
        }
        if let Some((id, _)) = self.show.read(cx).audio.choices().into_iter().nth(ix) {
            self.show.update(cx, |s, cx| s.set_audio_output(id, cx));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(uuids: &[&str]) -> Vec<String> {
        uuids.iter().map(|u| u.to_string()).collect()
    }

    #[test]
    fn each_output_follows_its_display_in_and_out() {
        let none: (Vec<String>, Vec<String>) = (vec![], vec![]);
        assert_eq!(plan(&[], &["a", "b"], &[]), none, "nothing chosen");
        assert_eq!(plan(&chosen(&["a", "b"]), &["a", "b"], &[]), (chosen(&["a", "b"]), vec![]), "two at once");
        assert_eq!(plan(&chosen(&["a", "b"]), &["a", "b"], &["a", "b"]), none, "both showing");
        assert_eq!(plan(&chosen(&["a", "b"]), &["a"], &["a", "b"]), (vec![], chosen(&["b"])), "b unplugged, a stays");
        assert_eq!(plan(&chosen(&["a", "b"]), &["a"], &["a"]), none, "waiting for b");
        assert_eq!(plan(&chosen(&["a", "b"]), &["a", "b"], &["a"]), (chosen(&["b"]), vec![]), "b plugged back in");
        assert_eq!(plan(&chosen(&["a"]), &["a", "b"], &["a", "b"]), (vec![], chosen(&["b"])), "b turned off");
        assert_eq!(plan(&[], &["a"], &["a"]), (vec![], chosen(&["a"])), "all turned off");
    }

    #[test]
    fn the_footer_names_the_outputs_and_those_not_connected() {
        let mut o = Outputs::new(Vec::new(), true);
        assert_eq!(o.status(), None, "none chosen");
        assert!(!o.live());
        o.toggle_choice("a".into());
        assert!(o.is_chosen("a") && o.live());
        assert_eq!(o.status().as_deref(), Some("Output: display not connected"));
        o.opening.push("a".into());
        assert_eq!(o.status(), None, "opening");
        assert_eq!(o.plan(&["a"]), (vec![], vec![]), "an output opening is not opened twice");
        o.toggle_choice("b".into());
        assert_eq!(o.status().as_deref(), Some("Outputs: 1 not connected"));
        o.on = false;
        assert_eq!(o.status().as_deref(), Some("Outputs off"));
        assert_eq!(o.plan(&["a", "b"]), (vec![], vec!["a".to_string()]), "off closes them all");
        o.toggle_choice("a".into());
        assert_eq!(o.chosen, ["b"]);
    }

    #[test]
    fn the_audio_outputs_are_listed_one_listing_at_a_time() {
        let mut a = AudioOutputs::new(None);
        assert!(!a.due(), "just made");
        a.listed_at = Instant::now() - AUDIO_DEVICE_POLL;
        assert!(a.due());
        a.listing = true;
        assert!(!a.due(), "not while a listing is under way");
        let desk = vec![audio::OutputDevice { id: "desk".into(), name: "Desk speakers".into() }];
        assert!(a.listed(desk.clone()), "changed");
        assert!(!a.listing && !a.due());
        assert!(!a.listed(desk), "the same list again");
    }

    #[test]
    fn a_chosen_audio_device_not_connected_falls_back_to_the_default() {
        let mut a = AudioOutputs::new(None);
        a.devices = vec![audio::OutputDevice { id: "desk".into(), name: "Desk speakers".into() }];
        assert_eq!(a.choices(), [(None, "System default".to_string()), (Some("desk".into()), "Desk speakers".to_string())]);
        assert_eq!(a.choice_ix(), 0);
        assert!(a.chosen_connected());
        a.chosen = Some("desk".into());
        assert_eq!(a.choice_ix(), 1);
        a.chosen = Some("gone".into());
        assert_eq!(a.choice_ix(), 0, "the system default");
        assert!(!a.chosen_connected());
    }
}
