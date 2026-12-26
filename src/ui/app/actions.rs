//! The app's actions, the keys bound to them, and what each does.

use super::*;

actions!(
    airsplice_player,
    [
        PlayPause,
        NextTrack,
        PreviousTrack,
        SeekForward,
        SeekBackward,
        VolumeUp,
        VolumeDown,
        ToggleMute,
        CycleRepeat,
        OpenFiles,
        SavePlaylist,
        ToggleSidebar,
        ToggleInfoPanel,
        ToggleFullscreen,
        CommandPalette,
        FileFinder,
        ClearPlaylist,
        Stop,
        Quit,
        CloseTab,
        NextTab,
        PreviousTab,
        ActivateTab1,
        ActivateTab2,
        ActivateTab3,
        ActivateTab4,
        ActivateTab5,
        ActivateTab6,
        ActivateTab7,
        ActivateTab8,
        ActivateLastTab,
        PickerUp,
        PickerDown,
        PickerConfirm,
        PickerConfirmInNewTab,
        PickerDismiss,
        ToggleOutputs,
        OpenSettings,
        SettingsLess,
        SettingsMore,
        SettingsNextTab,
        SettingsPreviousTab,
        ToggleAutoplay,
    ]
);

pub(super) const PLAYER_CONTEXT: &str = "Player";
pub(super) const PICKER_CONTEXT: &str = "Picker";
/// Seconds a seek forward or back moves.
const SEEK_STEP: f64 = 5.0;
/// How much Up and Down change the volume.
pub(super) const VOLUME_STEP: f32 = 0.05;

pub fn bind_keys(cx: &mut App) {
    let player = Some(PLAYER_CONTEXT);
    let picker = Some(PICKER_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("space", PlayPause, player),
        KeyBinding::new("k", PlayPause, player),
        KeyBinding::new("right", SeekForward, player),
        KeyBinding::new("l", SeekForward, player),
        KeyBinding::new("left", SeekBackward, player),
        KeyBinding::new("j", SeekBackward, player),
        KeyBinding::new("up", VolumeUp, player),
        KeyBinding::new("down", VolumeDown, player),
        KeyBinding::new("m", ToggleMute, player),
        KeyBinding::new("r", CycleRepeat, player),
        KeyBinding::new("f", ToggleFullscreen, player),
        KeyBinding::new("n", NextTrack, player),
        KeyBinding::new("p", PreviousTrack, player),
        KeyBinding::new("secondary-right", NextTrack, None),
        KeyBinding::new("secondary-left", PreviousTrack, None),
        KeyBinding::new("secondary-o", OpenFiles, None),
        KeyBinding::new("secondary-s", SavePlaylist, None),
        KeyBinding::new("secondary-b", ToggleSidebar, None),
        KeyBinding::new("secondary-r", ToggleInfoPanel, None),
        KeyBinding::new("secondary-shift-p", CommandPalette, None),
        KeyBinding::new("secondary-p", FileFinder, None),
        KeyBinding::new("secondary-.", Stop, None),
        KeyBinding::new("secondary-q", Quit, None),
        KeyBinding::new("secondary-w", CloseTab, None),
        KeyBinding::new("secondary-shift-]", NextTab, None),
        KeyBinding::new("secondary-shift-[", PreviousTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        // As in browsers and editors: 1 to 8 pick that tab, 9 the last one.
        KeyBinding::new("secondary-1", ActivateTab1, None),
        KeyBinding::new("secondary-2", ActivateTab2, None),
        KeyBinding::new("secondary-3", ActivateTab3, None),
        KeyBinding::new("secondary-4", ActivateTab4, None),
        KeyBinding::new("secondary-5", ActivateTab5, None),
        KeyBinding::new("secondary-6", ActivateTab6, None),
        KeyBinding::new("secondary-7", ActivateTab7, None),
        KeyBinding::new("secondary-8", ActivateTab8, None),
        KeyBinding::new("secondary-9", ActivateLastTab, None),
        KeyBinding::new("up", PickerUp, picker),
        KeyBinding::new("down", PickerDown, picker),
        KeyBinding::new("enter", PickerConfirm, picker),
        KeyBinding::new("secondary-enter", PickerConfirmInNewTab, picker),
        KeyBinding::new("escape", PickerDismiss, picker),
        // F is full screen here; with Shift, the outputs on other displays.
        KeyBinding::new("secondary-shift-f", ToggleOutputs, None),
        KeyBinding::new("secondary-,", OpenSettings, None),
        KeyBinding::new("up", PickerUp, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("down", PickerDown, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("enter", PickerConfirm, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("escape", PickerDismiss, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("left", SettingsLess, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("right", SettingsMore, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("tab", SettingsNextTab, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("shift-tab", SettingsPreviousTab, Some(SETTINGS_CONTEXT)),
    ]);
}

impl MediaPlayer {
    pub(super) fn toggle_autoplay(&mut self, _: &ToggleAutoplay, _: &mut Window, cx: &mut Context<Self>) {
        self.autoplay = !self.autoplay;
        cx.notify();
    }

    pub(super) fn close_active_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        // Closing (or Stop) is the last word: an entry being opened to
        // play does not arrive after it.
        self.opening = None;
        if let Some(a) = self.tabs.active {
            self.close_tab(a, window, cx);
        }
    }

    pub(super) fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = self.tabs.step(1) {
            self.activate_tab(next, window, cx);
        }
    }

    /// Cmd/Ctrl+1 to 8: tab `n` (1-based), if open.
    pub(super) fn activate_tab_number(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if n >= 1 && n <= self.tabs.open.len() {
            self.activate_tab(n - 1, window, cx);
        }
    }

    pub(super) fn activate_last_tab(&mut self, _: &ActivateLastTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.tabs.open.len().checked_sub(1) {
            self.activate_tab(last, window, cx);
        }
    }

    pub(super) fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.tabs.step(-1) {
            self.activate_tab(previous, window, cx);
        }
    }

    pub(super) fn play_pause(&mut self, _: &PlayPause, window: &mut Window, cx: &mut Context<Self>) {
        // An entry on its way is what this is about: it comes in paused,
        // or playing, as now asked.
        if let Some(o) = self.opening.as_mut() {
            o.autoplay = !o.autoplay;
            cx.notify();
            return;
        }
        // Pausing mid-dissolve settles on the new entry.
        self.end_dissolve(window);
        match self.shown.player.as_mut() {
            Some(p) if self.shown.ended => {
                p.seek(0.0);
                p.set_paused(false);
                self.shown.ended = false;
            }
            Some(p) => {
                let paused = !p.is_paused();
                p.set_paused(paused);
            }
            None if !self.playlist.entries.is_empty() => self.play_index(self.tabs.current.unwrap_or(0), window, cx),
            None => {}
        }
        cx.notify();
    }

    pub(super) fn next_track(&mut self, _: &NextTrack, window: &mut Window, cx: &mut Context<Self>) {
        if self.playlist.entries.is_empty() {
            return;
        }
        let next = self.heading_for().map_or(0, |c| (c + 1) % self.playlist.entries.len());
        self.play_index(next, window, cx);
    }

    pub(super) fn previous_track(&mut self, _: &PreviousTrack, window: &mut Window, cx: &mut Context<Self>) {
        if self.playlist.entries.is_empty() {
            return;
        }
        // Like every player: restart the track unless we're near its start.
        if self.opening.is_none()
            && let Some(p) = self.shown.player.as_mut()
            && p.position() > 3.0
        {
            p.seek(0.0);
            self.shown.ended = false;
            cx.notify();
            return;
        }
        let len = self.playlist.entries.len();
        let prev = self.heading_for().map_or(0, |c| (c + len - 1) % len);
        self.play_index(prev, window, cx);
    }

    /// The entry that next and previous step from: the one being opened
    /// to play, else the one on screen. Two steps in quick succession move
    /// two entries on, whether or not the first has opened yet.
    fn heading_for(&self) -> Option<usize> {
        self.opening.as_ref().map(|o| o.ix).or(self.tabs.current)
    }

    pub(super) fn seek_forward(&mut self, _: &SeekForward, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(pos) = self.shown.player.as_ref().map(Player::position) {
            self.seek_to(pos + SEEK_STEP, cx);
        }
    }

    pub(super) fn seek_backward(&mut self, _: &SeekBackward, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(pos) = self.shown.player.as_ref().map(Player::position) {
            self.seek_to(pos - SEEK_STEP, cx);
        }
    }

    pub(super) fn volume_up(&mut self, _: &VolumeUp, _: &mut Window, cx: &mut Context<Self>) {
        self.set_volume(self.volume + VOLUME_STEP, cx);
    }

    pub(super) fn volume_down(&mut self, _: &VolumeDown, _: &mut Window, cx: &mut Context<Self>) {
        self.set_volume(self.volume - VOLUME_STEP, cx);
    }

    pub(super) fn toggle_mute(&mut self, _: &ToggleMute, _: &mut Window, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        if let Some(p) = &self.shown.player {
            p.set_volume(self.volume, self.muted);
        }
        self.publish();
        cx.notify();
    }

    pub(super) fn cycle_repeat(&mut self, _: &CycleRepeat, _: &mut Window, cx: &mut Context<Self>) {
        self.repeat = self.repeat.next();
        cx.notify();
    }

    pub(super) fn open_files(&mut self, _: &OpenFiles, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Add to Playlist".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update_in(cx, |this, window, cx| this.add_paths(&paths, window, cx));
            }
        })
        .detach();
    }

    pub(super) fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        cx.notify();
    }

    pub(super) fn toggle_info(&mut self, _: &ToggleInfoPanel, _: &mut Window, cx: &mut Context<Self>) {
        self.info_open = !self.info_open;
        cx.notify();
    }

    /// A click on the video plays or pauses it; a double-click toggles full
    /// screen. The double-click's first click has already played or paused,
    /// so the second puts playback back the way it was.
    pub(super) fn stage_clicked(&mut self, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        match count {
            1 => {
                self.paused_before_click = self.shown.player.as_ref().map(Player::is_paused);
                self.play_pause(&PlayPause, window, cx);
            }
            2 => {
                window.toggle_fullscreen();
                if let (Some(p), Some(paused)) = (self.shown.player.as_mut(), self.paused_before_click.take()) {
                    p.set_paused(paused);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn toggle_fullscreen(&mut self, _: &ToggleFullscreen, window: &mut Window, _: &mut Context<Self>) {
        window.toggle_fullscreen();
    }

    /// Stop: the file is closed along with its tab.
    pub(super) fn stop(&mut self, _: &Stop, window: &mut Window, cx: &mut Context<Self>) {
        self.close_active_tab(&CloseTab, window, cx);
    }

    pub(super) fn clear_playlist(&mut self, _: &ClearPlaylist, window: &mut Window, cx: &mut Context<Self>) {
        self.close_all_tabs(window);
        self.playlist.clear();
        self.sync_share_name();
        cx.notify();
    }

    pub(super) fn open_picker(&mut self, kind: PickerKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.as_ref().is_some_and(|p| p.kind == kind) {
            self.close_picker(window, cx);
            return;
        }
        self.settings = None;
        self.picker = Some(Picker::new(kind));
        window.focus(&self.picker_focus);
        cx.notify();
    }

    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        window.focus(&self.focus);
        cx.notify();
    }

    pub(super) fn picker_items(&self, window: &Window) -> Vec<PickerItem> {
        let Some(picker) = &self.picker else { return Vec::new() };
        picker.items(&self.playlist, |action| window.keystroke_text_for(action))
    }

    pub(super) fn picker_up(&mut self, _: &PickerUp, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.picker_items(window).len();
        if self.picker.as_mut().is_some_and(|p| p.step(-1, len)) {
            cx.notify();
        }
    }

    pub(super) fn picker_down(&mut self, _: &PickerDown, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.picker_items(window).len();
        if self.picker.as_mut().is_some_and(|p| p.step(1, len)) {
            cx.notify();
        }
    }

    pub(super) fn picker_confirm(&mut self, _: &PickerConfirm, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.picker.as_ref().map_or(0, |p| p.selected);
        let item = self.picker_items(window).into_iter().nth(selected);
        self.run_picker_item(item, false, window, cx);
    }

    pub(super) fn picker_confirm_in_new_tab(&mut self, _: &PickerConfirmInNewTab, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.picker.as_ref().map_or(0, |p| p.selected);
        let item = self.picker_items(window).into_iter().nth(selected);
        self.run_picker_item(item, true, window, cx);
    }

    pub(super) fn run_picker_item(&mut self, item: Option<PickerItem>, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_picker(window, cx);
        match item.map(|i| i.target) {
            Some(PickerTarget::Action(action)) => window.dispatch_action(action, cx),
            Some(PickerTarget::Track(ix)) if new_tab => self.open_in_new_tab(ix, window, cx),
            Some(PickerTarget::Track(ix)) => self.play_index(ix, window, cx),
            None => {}
        }
    }

    pub(super) fn picker_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.picker.as_mut().is_some_and(|p| p.type_key(&event.keystroke)) {
            cx.stop_propagation();
            cx.notify();
        }
    }
}
