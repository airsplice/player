//! The settings screen: its tabs and rows, and moving through them.

use super::*;
use super::super::icons::Icon;

pub(super) const SETTINGS_CONTEXT: &str = "Settings";

/// The longest a still can be set to show, in seconds (an hour).
pub(super) const MAX_STILL_SECONDS: u32 = 3600;

/// `secs` moved by `by` seconds, within 0 (until skipped) and the maximum.
pub(super) fn step_still(secs: u32, by: i64) -> u32 {
    (secs as i64 + by).clamp(0, MAX_STILL_SECONDS as i64) as u32
}

/// The seconds typed so far after `key` (a digit or backspace); `None`
/// when the key does not edit a number.
pub(super) fn type_still(typed: &str, key: &str) -> Option<String> {
    type_number(typed, key, MAX_STILL_SECONDS)
}

/// The number typed so far after `key` (a digit or backspace), at most
/// `max`; `None` when the key does not edit a number.
pub(super) fn type_number(typed: &str, key: &str, max: u32) -> Option<String> {
    let mut typed = typed.to_string();
    match key {
        "backspace" => {
            typed.pop();
        }
        d if d.len() == 1 && d.chars().all(|c| c.is_ascii_digit()) => {
            if typed == "0" {
                typed.clear();
            }
            typed.push_str(d);
            if typed.parse::<u32>().is_ok_and(|v| v > max) {
                typed = max.to_string();
            }
        }
        _ => return None,
    }
    Some(typed)
}

pub(super) fn still_label(secs: u32) -> String {
    if secs == 0 { "Until skipped".into() } else { format!("{secs} s") }
}

/// Settings rows: upscaling, stills, the dissolve, one per display, the
/// audio output, then remote control's. Each tab shows a run of them.
pub(super) const STILL_ROW: usize = 1;
pub(super) const DISSOLVE_ROW: usize = 2;
pub(super) const FIRST_SCREEN_ROW: usize = 3;

/// Where each run of settings rows starts, with `screens` displays
/// connected: the displays, the audio output, sharing (the name, the size,
/// then one row per output), then remote control's.
#[derive(Clone, Copy, Debug)]
pub(super) struct RowMap {
    pub(super) screens: usize,
}

impl RowMap {
    pub(super) fn audio(self) -> usize {
        FIRST_SCREEN_ROW + self.screens
    }
    /// The sharing name row (the playlist's name).
    pub(super) fn name(self) -> usize {
        self.audio() + 1
    }
    /// The canvas size row; the outputs follow it.
    pub(super) fn sharing(self) -> usize {
        self.audio() + 2
    }
    /// Output `kind`'s row.
    pub(super) fn output(self, kind: crate::output::Kind) -> usize {
        self.sharing() + 1 + crate::output::Kind::available().iter().position(|k| *k == kind).unwrap_or(0)
    }
    /// The output on row `ix`, if it is one.
    pub(super) fn output_at(self, ix: usize) -> Option<crate::output::Kind> {
        ix.checked_sub(self.sharing() + 1).and_then(|i| crate::output::Kind::available().get(i).copied())
    }
    pub(super) fn remote(self) -> usize {
        self.sharing() + 1 + crate::output::Kind::available().len()
    }
}

/// The settings' tabs, picked on the left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsTab {
    Playback,
    Outputs,
    Remote,
}

impl SettingsTab {
    pub(super) const ALL: [SettingsTab; 3] = [SettingsTab::Playback, SettingsTab::Outputs, SettingsTab::Remote];

    pub(super) fn label(self) -> &'static str {
        match self {
            SettingsTab::Playback => "Playback",
            SettingsTab::Outputs => "Outputs",
            SettingsTab::Remote => "Remote",
        }
    }

    pub(super) fn icon(self) -> Icon {
        match self {
            SettingsTab::Playback => Icon::Film,
            SettingsTab::Outputs => Icon::Display,
            SettingsTab::Remote => Icon::Remote,
        }
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            SettingsTab::Playback => "settings-tab-playback",
            SettingsTab::Outputs => "settings-tab-outputs",
            SettingsTab::Remote => "settings-tab-remote",
        }
    }

    /// The rows it shows, with `screens` displays connected.
    pub(super) fn rows(self, screens: usize) -> std::ops::Range<usize> {
        let first_remote = RowMap { screens }.remote();
        match self {
            SettingsTab::Playback => 0..FIRST_SCREEN_ROW,
            SettingsTab::Outputs => FIRST_SCREEN_ROW..first_remote,
            SettingsTab::Remote => first_remote..first_remote + remote::ROWS,
        }
    }

    /// The tab `by` along, wrapping.
    pub(super) fn step(self, by: isize) -> SettingsTab {
        let at = Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as isize;
        Self::ALL[(at + by).rem_euclid(Self::ALL.len() as isize) as usize]
    }
}

pub(super) struct SettingsScreen {
    pub(super) tab: SettingsTab,
    /// A row of the tab's.
    pub(super) selected: usize,
    /// Digits typed into the still duration, while editing it.
    pub(super) typed: Option<String>,
    /// The audio output list, while it is open: the highlighted choice
    /// (0 for the system default, then one per device).
    pub(super) audio_menu: Option<usize>,
    /// The row whose help is open.
    pub(super) help: Option<usize>,
}

impl SettingsScreen {
    /// Opened on the playback tab, its first row selected.
    pub(super) fn new() -> Self {
        Self { tab: SettingsTab::Playback, selected: 0, typed: None, audio_menu: None, help: None }
    }

    /// Select row `ix`, ending any typing and closing what is open.
    pub(super) fn select(&mut self, ix: usize) {
        self.selected = ix;
        self.typed = None;
        self.audio_menu = None;
        self.help = None;
    }

    /// Show `tab`, its first row selected, with `screens` displays connected.
    pub(super) fn show_tab(&mut self, tab: SettingsTab, screens: usize) {
        self.tab = tab;
        self.select(tab.rows(screens).start);
    }

    /// Up (`by` < 0) or Down: through the tab's rows, wrapping, with
    /// `screens` displays connected. The section of the tab's body the
    /// row is in, to keep in view.
    pub(super) fn step_row(&mut self, by: isize, screens: usize) -> usize {
        let map = RowMap { screens };
        let first_remote = map.remote();
        // Up and Down stay in the tab, wrapping.
        let rows = self.tab.rows(screens);
        let at = self.selected.clamp(rows.start, rows.end - 1) - rows.start;
        self.selected = rows.start + (at as isize + by).rem_euclid(rows.len() as isize) as usize;
        self.typed = None;
        self.help = None;
        // Each section is one child of the tab's body.
        match self.selected {
            ix if ix < FIRST_SCREEN_ROW => ix,
            ix if ix < map.audio() => 0,
            ix if ix < map.name() => 1,
            ix if ix < first_remote => 2,
            ix if ix - first_remote == remote::OSC_ROW => 0,
            ix if ix - first_remote >= remote::MSC_ROW => 2,
            _ => 1,
        }
    }
}

impl MediaPlayer {
    pub(super) fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.close_settings(window, cx);
            return;
        }
        self.picker = None;
        // The list as last seen shows at once; the fresh one when it is in.
        self.show.update(cx, |s, cx| s.list_audio_devices(cx));
        self.settings = Some(SettingsScreen::new());
        window.focus(&self.settings_focus);
        cx.notify();
    }

    /// Select a settings row, ending any typing.
    pub(super) fn settings_select(&mut self, ix: usize) {
        if let Some(s) = self.settings.as_mut() {
            s.select(ix);
        }
    }

    /// Show a tab, its first row selected.
    pub(super) fn settings_tab(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        let screens = self.screens(window, cx).len();
        if let Some(s) = self.settings.as_mut() {
            s.show_tab(tab, screens);
            self.settings_scroll.scroll_to_item(0);
            cx.notify();
        }
    }

    pub(super) fn settings_step_tab(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.settings.as_ref().map(|s| s.tab.step(by)) {
            self.settings_tab(tab, window, cx);
        }
    }

    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        window.focus(&self.focus);
        cx.notify();
    }

    pub(super) fn settings_move(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        // Up and Down move through the audio output list while it is open.
        let choices = self.show.read(cx).audio.choices().len() as isize;
        if let Some(s) = self.settings.as_mut()
            && let Some(at) = s.audio_menu.as_mut()
        {
            *at = (*at as isize + by).rem_euclid(choices) as usize;
            cx.notify();
            return;
        }
        let screens = self.screens(window, cx).len();
        if let Some(s) = self.settings.as_mut() {
            let section = s.step_row(by, screens);
            self.settings_scroll.scroll_to_item(section);
            cx.notify();
        }
    }

    pub(super) fn settings_toggle(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        // Enter in the open audio output list picks the highlighted one.
        if let Some(at) = self.settings.as_ref().and_then(|s| s.audio_menu) {
            self.pick_audio(at, window, cx);
            return;
        }
        let was_typing = self.settings.as_mut().and_then(|s| {
            s.selected = ix;
            s.typed.take()
        });
        match ix {
            0 => {
                // Nothing to switch on without a GPU that can do it.
                if upscale::available().is_some() {
                    self.show.update(cx, |s, cx| s.set_upscaling(!s.upscaling, cx));
                }
            }
            DISSOLVE_ROW => self.show.update(cx, |s, cx| s.set_dissolve(!s.transitions.on, cx)),
            // Enter on the stills row starts typing seconds, or ends it.
            1 => {
                if was_typing.is_none()
                    && let Some(s) = self.settings.as_mut()
                {
                    s.typed = Some(String::new());
                }
                cx.notify();
            }
            _ => {
                let screens = self.screens(window, cx);
                let map = RowMap { screens: screens.len() };
                let first_audio = map.audio();
                if ix >= map.remote() {
                    self.remote_toggle(ix - map.remote(), was_typing.is_some(), cx);
                } else if let Some(kind) = map.output_at(ix) {
                    self.show.update(cx, |s, cx| s.toggle_sharing(kind, cx));
                } else if ix == map.sharing() {
                    // The size is stepped, not switched.
                    cx.notify();
                } else if ix == map.name() {
                    // Enter starts typing the name, or ends it.
                    match was_typing {
                        Some(text) => self.show.update(cx, |s, cx| s.set_playlist_name(&text, cx)),
                        None => {
                            let now = self.show.read(cx).playlist.name.clone().unwrap_or_default();
                            if let Some(s) = self.settings.as_mut() {
                                s.typed = Some(now);
                            }
                            cx.notify();
                        }
                    }
                } else if ix == first_audio {
                    self.toggle_audio_menu(cx);
                } else if let Some(screen) = screens.into_iter().nth(ix - FIRST_SCREEN_ROW) {
                    self.toggle_output(screen.uuid, window, cx);
                }
            }
        }
    }

    /// Left and Right: a second less or more on the stills row, half a
    /// second on the dissolve's; a step on remote control's.
    pub(super) fn settings_adjust(&mut self, by: i64, window: &mut Window, cx: &mut Context<Self>) {
        let map = RowMap { screens: self.screens(window, cx).len() };
        let first_remote = map.remote();
        match self.settings.as_mut() {
            Some(s) if s.selected == map.sharing() => {
                self.show.update(cx, |s, _| s.sharing.step_size(by));
                cx.notify();
            }
            Some(s) if s.selected >= first_remote => {
                let row = s.selected - first_remote;
                self.remote_adjust(row, by, cx);
            }
            Some(s) if s.selected == 1 => {
                s.typed = None;
                self.show.update(cx, |s, cx| s.set_still_seconds(step_still(s.still_seconds, by), cx));
            }
            Some(s) if s.selected == DISSOLVE_ROW => self.show.update(cx, |s, cx| s.set_dissolve_secs(dissolve::step_dissolve(s.transitions.secs, by), cx)),
            _ => {}
        }
    }

    /// Digits typed while the stills row (or a remote number) is selected
    /// set it directly; Backspace deletes one. Applied as you type.
    pub(super) fn settings_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        if ks.modifiers.control || ks.modifiers.platform || ks.modifiers.alt {
            return;
        }
        let map = RowMap { screens: self.screens(window, cx).len() };
        let first_remote = map.remote();
        // Typing the sharing name: any text.
        if let Some(s) = self.settings.as_mut().filter(|s| s.selected == map.name())
            && let Some(typed) = s.typed.as_mut()
        {
            if ks.key == "backspace" {
                typed.pop();
            } else if let Some(c) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control))
                && typed.chars().count() < 60
            {
                typed.push_str(c);
            } else {
                return;
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(row) = self.settings.as_ref().and_then(|s| s.selected.checked_sub(first_remote))
            && remote::typed_row(row)
        {
            if self.remote_type(row, &ks.key, cx) {
                cx.stop_propagation();
            }
            return;
        }
        let Some(s) = self.settings.as_mut().filter(|s| s.selected == STILL_ROW) else { return };
        let Some(typed) = type_still(s.typed.as_deref().unwrap_or(""), &ks.key) else { return };
        let secs = typed.parse().unwrap_or(0);
        s.typed = Some(typed);
        cx.stop_propagation();
        self.show.update(cx, |s, cx| s.set_still_seconds(secs, cx));
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn still_durations_are_whole_seconds_typed_or_stepped() {
        assert_eq!((step_still(10, 1), step_still(10, -1)), (11, 9));
        assert_eq!(step_still(0, -1), 0, "stops at until skipped");
        assert_eq!(step_still(MAX_STILL_SECONDS, 1), MAX_STILL_SECONDS, "stops at an hour");
        let typed = ["1", "2", "7"].iter().fold(String::new(), |t, k| type_still(&t, k).unwrap());
        assert_eq!(typed, "127");
        assert_eq!(type_still("127", "backspace").as_deref(), Some("12"));
        assert_eq!(type_still("0", "5").as_deref(), Some("5"), "a leading zero is replaced");
        assert_eq!(type_still("999", "9").as_deref(), Some("3600"), "capped at an hour");
        assert_eq!(type_still("12", "a"), None, "not a digit");
        assert_eq!((still_label(0), still_label(45)), ("Until skipped".to_string(), "45 s".to_string()));
    }

    #[test]
    fn up_and_down_stay_in_the_tab_and_keep_its_section_in_view() {
        let mut s = SettingsScreen::new();
        assert_eq!((s.step_row(1, 2), s.selected), (1, 1), "stills, its own section");
        assert_eq!((s.step_row(-2, 2), s.selected), (2, 2), "wraps to the dissolve");
        s.typed = Some("4".into());
        s.show_tab(SettingsTab::Outputs, 2);
        assert_eq!((s.selected, s.typed.as_deref()), (FIRST_SCREEN_ROW, None), "the first display, typing ended");
        let outputs = crate::output::Kind::available().len();
        assert_eq!(s.step_row(-1, 2), 2, "back round to the last output, in the sharing section");
        assert_eq!(s.selected, FIRST_SCREEN_ROW + 2 + 2 + outputs);
        assert_eq!(s.step_row(-(outputs as isize) - 2, 2), 1, "the audio output, in the second section");
        assert_eq!(s.selected, FIRST_SCREEN_ROW + 2);
        s.show_tab(SettingsTab::Remote, 2);
        assert_eq!(s.step_row(-1, 2), 2, "the last remote row is MIDI Show Control's");
        assert_eq!(SettingsTab::Playback.step(-1), SettingsTab::Remote);
    }
}
