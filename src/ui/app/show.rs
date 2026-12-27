//! The show: the playlist, the tabs, the file on screen and what is on
//! air, the settings that decide how they play, and the session they are
//! kept in.
//!
//! `Show` is the model the window draws (`MediaPlayer`, in `app.rs`). It
//! has no window and no view code: keys, clicks, remotes and the system's
//! media keys all end in calls on it, and it can be made and driven with
//! none of them, which is how its tests run. Its state is in plain models
//! of their own (`playlist`, `tabs`, `dissolve`, `remote`, `sharing`,
//! `autosave` and the rest); this does what needs several of them at once.
//! The commands are in `actions`, the dissolve in `dissolve`, remotes in
//! `remote`, the outputs to other apps in `sharing`.

use super::*;

/// What the window tells the show at each tick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stage {
    /// The largest window the picture is shown in (the main window or an
    /// output window), in physical pixels.
    pub(crate) largest: (u32, u32),
    /// The settings are open, so the sound devices are listed.
    pub(crate) settings_open: bool,
    /// A number is being typed into the remote settings: the listeners
    /// are not restarted on a half-typed port.
    pub(crate) typing: bool,
}

/// What the show tells whoever draws it, beyond that it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowEvent {
    /// Another tab is on screen: whatever the mouse was dragging on the
    /// old one is let go.
    TabChanged,
}

impl gpui::EventEmitter<ShowEvent> for Show {}

/// The show. See the module's notes.
pub struct Show {
    /// The playlist, the tags read for it and the folders it follows.
    pub(super) playlist: Playlist,
    /// Open tabs. The active tab's state is in `shown`.
    pub(super) tabs: Tabs,
    /// A short message about the last command (e.g. the tab limit).
    pub(super) notice: Option<String>,
    /// The displays chosen as outputs, by stable id, and whether the
    /// outputs are on: the window's to change (it owns the output
    /// windows), kept here for the session.
    pub(super) output_displays: Vec<String>,
    pub(super) outputs_on: bool,
    /// The audio output device.
    pub(super) audio: AudioOutputs,
    /// Upscale video on the GPU to the size it is shown at (a setting).
    pub(super) upscaling: bool,
    /// Seconds a still shows before the playlist moves on; 0: until
    /// skipped (a setting).
    pub(super) still_seconds: u32,
    /// Move on to the next playlist entry when one ends (the playlist
    /// pane's switch). Off, playback stops at the end of each entry.
    pub(super) autoplay: bool,
    /// The dissolve setting, and the dissolve under way.
    pub(super) transitions: Transitions,
    /// The playlist pane's width (logical pixels), set by dragging its edge.
    pub(super) sidebar_width: f32,
    /// The entry the playlist will play next, already open in the
    /// background and cued, so moving on is instant.
    pub(super) preloaded: Option<(PathBuf, Loaded)>,
    /// The entry a play command asked for, while it is opened in the
    /// background: what is on screen plays on until it is ready.
    pub(super) opening: Option<Opening>,
    /// The upcoming entry while it is opened for `preloaded`, and which
    /// open that was.
    pub(super) preloading: Option<(PathBuf, u64)>,
    /// Paths waiting to be added to the playlist, and whether one lot is
    /// being read from the disk in the background now.
    pub(super) adds: std::collections::VecDeque<Vec<PathBuf>>,
    pub(super) adding: bool,
    /// Counts the opens asked for, so one that comes back after another
    /// was asked for is known and dropped.
    pub(super) opens: u64,
    /// When the entry on screen was opened: preloading waits a moment so
    /// it does not compete with that start.
    pub(super) opened_at: Instant,
    /// The display size the paused frame was last refreshed for, and when
    /// the size last changed: a paused frame is decoded again once the
    /// size settles, so upscaling follows resizes and the switch.
    pub(super) limit: (u32, u32),
    pub(super) limit_changed: Instant,
    pub(super) refreshed_for: Option<((u32, u32), bool)>,
    /// Remote control: the listeners and what remotes have set.
    pub(super) remote: remote::RemoteState,
    _remote_events: Task<()>,
    /// Video sent to other apps and over the network.
    pub(super) sharing: sharing::Sharing,
    /// What is on air, on a thread of its own: it takes the frames of the
    /// file on screen and feeds the outputs, and the window shows what it
    /// chose.
    pub(super) presenter: Presenter,
    /// What opens a file as an engine: `media::engine::player` in the
    /// app. Tests put in an opener of fakes.
    pub(super) opener: Opener,
    /// Pictures no longer shown, for the window to free.
    pub(super) bin: Bin,
    /// The file on screen: the active tab's playback state.
    pub(super) shown: Loaded,
    pub(super) volume: f32,
    pub(super) muted: bool,
    pub(super) repeat: Repeat,
    pub(super) sidebar_open: bool,
    pub(super) info_open: bool,
    /// Frames shown and renders made, for the debug log and the
    /// performance warning.
    pub(super) stats: FrameStats,
    /// Which refresh of the display each video frame goes to.
    pub(super) pacing: Pacing,
    /// The presenter's thread has died: nothing takes frames any more,
    /// so playback is held and the status bar says so.
    pub(super) presenter_failed: bool,
    /// The player error last copied into `shown.error`.
    pub(super) player_error: Option<String>,
    /// The sound output of the file on screen has gone away and is being
    /// opened again; the status bar says so until it is back.
    pub(super) sound_lost: bool,
    /// Saving the session as it changes.
    pub(super) autosave: Autosave,
    /// Playlist files being written in the background.
    pub(super) saves: playlist_file::FileSaves,
    _on_quit: gpui::Subscription,
}

#[cfg(test)]
impl Show {
    /// A show with no window, playing real files: what a test of the
    /// playlist, the tabs or the remotes needs.
    pub(crate) fn headless(files: Vec<PathBuf>, store: Option<SessionStore>, cx: &mut Context<Self>) -> Self {
        Self::new(files, store, Self::TEST_STAGE.largest, crate::media::engine::player(), false, cx)
    }

    /// What a window of 1280 by 720 with no settings open would tell
    /// the show.
    pub(crate) const TEST_STAGE: Stage = Stage { largest: (1280, 720), settings_open: false, typing: false };

    /// One tick with no window: frames are taken here, as they are for a
    /// window nobody can see.
    pub(crate) fn tick(&mut self, cx: &mut Context<Self>) {
        self.advance(Self::TEST_STAGE, cx);
    }
}

impl Show {
    /// Files given on the command line replace the saved playlist; otherwise
    /// the last session is restored, paused where it was left. `limit` is
    /// the size the picture is shown at to begin with, `opener` what opens
    /// each file, and `window`, whether a window will free the pictures
    /// let go of (see `Bin`).
    pub fn new(files: Vec<PathBuf>, store: Option<SessionStore>, limit: (u32, u32), opener: Opener, window: bool, cx: &mut Context<Self>) -> Self {
        let (session, set_aside) = store.as_ref().map(SessionStore::load).unwrap_or_default();
        let missing = session.missing_entries();
        // What remotes send is carried out as soon as it arrives.
        // The queue is bounded, and a Play takes the place of any Play
        // still waiting in it, so however much arrived while this thread
        // was busy, only the last clip asked for is opened.
        let (remote_tx, remote_rx) = crate::remote::events();
        let remote_events = cx.spawn(async move |this, cx| {
            while let Some(events) = remote_rx.recv().await {
                let carried_out = this.update(cx, |this, cx| {
                    for event in events {
                        this.remote_event(event, cx);
                    }
                });
                if carried_out.is_err() {
                    break;
                }
            }
        });
        let sharing = sharing::Sharing::new(&session.sharing);
        let presenter = Presenter::new(sharing.shower());
        let mut this = Self {
            playlist: Playlist {
                file: session.playlist_file.clone(),
                name: session.playlist_name.clone(),
                collapsed: session.collapsed_folders.iter().cloned().collect(),
                ..Default::default()
            },
            tabs: Tabs::default(),
            notice: None,
            output_displays: session.output_displays.clone(),
            outputs_on: session.outputs_on,
            audio: AudioOutputs::new(session.audio_output.clone()),
            upscaling: session.upscaling,
            still_seconds: session.still_seconds,
            transitions: Transitions::new(session.dissolve, session.dissolve_seconds),
            autoplay: session.autoplay,
            sidebar_width: pointer::sidebar_width(session.sidebar_width),
            preloaded: None,
            opening: None,
            preloading: None,
            adds: Default::default(),
            adding: false,
            opens: 0,
            opened_at: Instant::now(),
            limit,
            limit_changed: Instant::now(),
            refreshed_for: None,
            remote: remote::RemoteState::new(&session.remote, remote_tx),
            _remote_events: remote_events,
            sharing,
            presenter,
            opener,
            bin: if window { Bin::kept() } else { Bin::default() },
            shown: Loaded::default(),
            volume: session.volume,
            muted: session.muted,
            repeat: Repeat::from_key(&session.repeat),
            sidebar_open: session.sidebar_open,
            info_open: session.info_open,
            presenter_failed: false,
            player_error: None,
            sound_lost: false,
            stats: FrameStats::default(),
            pacing: Pacing::default(),
            autosave: Autosave::new(store),
            saves: Default::default(),
            _on_quit: cx.on_app_quit(|this, _| {
                this.save_session(true);
                // A playlist being saved gets what time quitting allows.
                this.saves.finished()
            }),
        };
        // Said whether or not files were given: the show kept from last
        // time is not coming back either way.
        this.autosave.set_aside = set_aside;
        if files.is_empty() {
            this.playlist.entries = session.playlist;
            this.playlist.entry_dissolve = session.entry_dissolve;
            this.playlist.removed_from_folders = session.removed_from_folders.into_iter().collect();
            // Rescans now, for files added while the app was closed.
            this.playlist.folders.set(session.folders);
            this.probe_new(cx);
            if !session.tabs.is_empty() {
                this.restore_tabs(&session.tabs, session.active_tab, cx);
            } else if let Some(ix) = session.current {
                this.open_index(ix, false, session.position, cx);
            }
            this.autosave.saved = Some(this.snapshot(false));
            // Kept in the playlist (a drive not plugged in yet), and said.
            match missing {
                0 => {}
                1 => this.notice = Some("1 playlist entry not found".into()),
                n => this.notice = Some(format!("{n} playlist entries not found")),
            }
        } else {
            this.add_paths(&files, cx);
        }
        this
    }
}

impl Show {

    // ---- session ----------------------------------------------------------

    pub(super) fn snapshot(&self, exact: bool) -> Session {
        debug_assert_eq!(self.playlist.entry_dissolve.len(), self.playlist.entries.len(), "entry lengths out of step with the playlist");
        let saved_position = |player: Option<&dyn Engine>, ended: bool| match player {
            Some(_) if ended => 0.0,
            Some(p) if exact => p.position(),
            // Whole seconds, so steady playback saves every few seconds
            // rather than on every tick.
            Some(p) => p.position().floor(),
            None => 0.0,
        };
        // A tab whose file is still on its way is where it will start.
        let pending = |tab: &Tab| tab.opening.as_ref().filter(|o| !o.reopen).map(|o| o.start_at);
        let position = (self.tabs.active.and_then(|a| self.tabs.open.get(a)).and_then(pending))
            .unwrap_or_else(|| saved_position(self.shown.player.as_deref(), self.shown.ended));
        let tabs = self
            .tabs
            .open
            .iter()
            .enumerate()
            .map(|(ix, tab)| TabState {
                path: tab.path.clone(),
                position: if self.tabs.active == Some(ix) {
                    position
                } else {
                    pending(tab).unwrap_or_else(|| tab.parked.as_ref().map_or(0.0, |l| saved_position(l.player.as_deref(), l.ended)))
                },
            })
            .collect();
        Session {
            playlist: self.playlist.entries.clone(),
            entry_dissolve: self.playlist.entry_dissolve.clone(),
            playlist_file: self.playlist.file.clone(),
            playlist_name: self.playlist.name.clone(),
            current: self.tabs.current,
            position,
            volume: self.volume,
            muted: self.muted,
            repeat: self.repeat.key().into(),
            sidebar_open: self.sidebar_open,
            info_open: self.info_open,
            tabs,
            active_tab: self.tabs.active,
            folders: self.playlist.folders.roots().to_vec(),
            removed_from_folders: self.playlist.removed_from_folders.iter().cloned().collect(),
            output_displays: self.output_displays.clone(),
            outputs_on: self.outputs_on,
            audio_output: self.audio.chosen.clone(),
            upscaling: self.upscaling,
            still_seconds: self.still_seconds,
            dissolve: self.transitions.on,
            dissolve_seconds: self.transitions.secs,
            autoplay: self.autoplay,
            collapsed_folders: self.playlist.collapsed.iter().cloned().collect(),
            sidebar_width: self.sidebar_width,
            remote: self.remote.settings.to_session(),
            sharing: self.sharing.to_session(),
        }
    }

    /// Save the session now, on this thread, if anything changed: for
    /// quitting, when there is no later.
    pub(super) fn save_session(&mut self, force: bool) {
        if self.autosave.due(force) {
            let snapshot = self.snapshot(force);
            self.autosave.save(snapshot);
        }
    }

    /// Save when anything changed, at most every 2 s. The file is written
    /// on a background thread, so a slow disk does not hold up the window.
    pub(super) fn save_in_background(&mut self, cx: &mut Context<Self>) {
        if !self.autosave.due(false) {
            return;
        }
        let snapshot = self.snapshot(false);
        let Some(write) = self.autosave.begin(snapshot) else { return };
        let written = cx.background_executor().spawn(async move { write.run() });
        cx.spawn(async move |this, cx| {
            let result = written.await;
            let _ = this.update(cx, |this, cx| {
                this.autosave.finished(result);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- playback ---------------------------------------------------------

    pub(super) fn tick_interval(&self) -> Duration {
        // A dissolve redraws at the display's pace while it lasts.
        if self.transitions.outgoing.is_some() {
            return Duration::from_millis(8);
        }
        match &self.shown.player {
            Some(p) if !p.is_paused() && p.info().video.is_some() => Duration::from_millis(5),
            Some(p) if !p.is_paused() => Duration::from_millis(33),
            // Paused: still poll briefly so a paused seek can show its frame.
            Some(_) => Duration::from_millis(16),
            None => Duration::from_millis(100),
        }
    }

    /// The model's tick: what is on air is handed to the presenter and
    /// what it has done is taken in, a followed folder's rescan joins the
    /// playlist, the session is saved, the next entry is preloaded, and
    /// an entry that has ended is acted on. Needs no window: `stage` says
    /// what the window knows. True while video is playing, when the
    /// window takes its frames at each refresh of the display.
    pub(super) fn advance(&mut self, stage: Stage, cx: &mut Context<Self>) -> bool {
        if let Some(scan) = self.playlist.folders.poll() {
            self.apply_scan(scan, cx);
        }
        if self.sharing.poll() {
            cx.notify();
        }
        if !self.presenter_failed && self.presenter.failed() {
            // Nothing takes frames from here on, or starts a file's
            // clock: what is playing is held where it is, and the status
            // bar says why.
            self.presenter_failed = true;
            if let Some(p) = self.shown.player.as_mut() {
                p.set_paused(true);
            }
            cx.notify();
        }
        if stage.settings_open {
            self.poll_audio_devices(cx);
        }
        self.save_in_background(cx);
        if self.remote.sync(stage.typing) {
            cx.notify();
        }
        // Background tabs are paused; this picks up the frame each one is
        // cued on, so switching to it shows a picture at once.
        self.preload_next(cx);
        let preloaded = self.preloaded.as_mut().map(|(_, l)| l);
        for loaded in self.tabs.open.iter_mut().filter_map(|t| t.parked.as_mut()).chain(preloaded) {
            loaded.pick_up_frame(&mut self.bin);
        }
        if self.tick_dissolve() {
            cx.notify();
        }
        if self.shown.player.is_none() {
            if std::mem::take(&mut self.sound_lost) {
                cx.notify();
            }
            self.publish();
            return false;
        }
        let mut limit = stage.largest;
        // Outputs to other apps take the picture at their canvas size.
        if self.sharing.running() && self.sharing.size.0 as u64 * self.sharing.size.1 as u64 > limit.0 as u64 * limit.1 as u64 {
            limit = self.sharing.size;
        }
        if limit != self.limit {
            self.limit = limit;
            self.limit_changed = Instant::now();
        }
        self.refresh_paused_frame();
        let Some(player) = &self.shown.player else { return false };
        player.set_output_limit(limit.0, limit.1);
        let playing_video = !player.is_paused() && player.info().video.is_some();
        let mut changed = !(playing_video && self.pacing.live(Instant::now())) && self.take_frame(false);
        let Some(player) = &self.shown.player else { return false };
        changed |= self.stats.close_window_if_due(player.as_ref(), &mut self.pacing);
        let position = player.position();
        // The clock and seek bar move every 40 ms. The info panel's level
        // meters, while on screen, at 30 per second: smooth to the eye, where
        // redrawing the whole window every tick (200 times a second) cost a
        // Pi most of a core that video decoding needs.
        let meters = self.info_open && !player.is_paused() && player.info().audio.is_some();
        if (position - self.stats.drawn_position).abs() >= 0.04 || (meters && self.stats.last_draw.elapsed() >= METER_INTERVAL) {
            changed = true;
        }
        // The player's error can go again (video that recovers at its next
        // keyframe); errors from elsewhere stay.
        let error = player.error();
        if error != self.player_error {
            if self.shown.error.is_some() && self.shown.error == self.player_error {
                self.shown.error = None;
            }
            if error.is_some() {
                self.shown.error = error.clone();
            }
            self.player_error = error;
            changed = true;
        }
        let sound_lost = player.sound_lost();
        if sound_lost != self.sound_lost {
            self.sound_lost = sound_lost;
            changed = true;
        }
        let finished = !self.shown.ended && player.is_finished();
        if finished && player.failed() {
            // It did not end, it broke off (the file could not be read
            // on): held there with its error on screen, as an entry that
            // cannot be opened is, instead of moving on as if all was well.
            self.shown.ended = true;
            if let Some(p) = self.shown.player.as_mut() {
                p.set_paused(true);
            }
            changed = true;
        } else if self.opening.is_none() && (finished || self.dissolve_due()) {
            // Not while an entry asked for is being opened: that is what
            // plays next, whatever the playlist would move on to.
            self.on_track_end(cx);
            changed = true;
        }
        self.publish();
        if changed {
            cx.notify();
        }
        playing_video
    }

    /// The display is refreshing: while video plays, take the frame for
    /// this refresh, which is drawn straight after. True while video
    /// plays, when the window asks for the next refresh too.
    pub(super) fn refreshed(&mut self, cx: &mut Context<Self>) -> bool {
        self.pacing.refreshed(Instant::now());
        if !self.shown.player.as_ref().is_some_and(|p| !p.is_paused() && p.info().video.is_some()) {
            return false;
        }
        if self.take_frame(true) {
            cx.notify();
        }
        true
    }

    /// Show the newest frame the presenter has taken from the file on
    /// screen that is due, if it is a new one: due by the usual margin,
    /// or, `paced`, by the one that suits this refresh of the display.
    pub(super) fn take_frame(&mut self, paced: bool) -> bool {
        let Some(player) = &self.shown.player else { return false };
        let pulled = self.presenter.pull(player.id(), if paced { self.pacing.early() } else { crate::media::EARLY });
        if paced {
            self.pacing.taken(pulled.made_by, pulled.missed_by);
        }
        let Some((frame, generation)) = pulled.frame else { return false };
        if let Some(old) = self.shown.frame.replace(frame) {
            self.bin.put(old);
        }
        self.stats.frame_taken(generation, player.is_paused());
        true
    }

    /// The playlist entry that follows the one on screen when it ends, by
    /// the autoplay switch and repeat mode; `None` if playback stops there
    /// (or repeats the same entry).
    pub(super) fn upcoming(&self) -> Option<usize> {
        let ix = self.tabs.current?;
        if !self.autoplay || self.remote.end_mode != EndMode::Playlist {
            return None;
        }
        self.repeat.after(ix, self.playlist.entries.len())
    }

    /// Keep the upcoming entry open in the background, cued on its first
    /// frame, so the playlist moves on without a load (a large image takes
    /// a while to decode). Dropped when the upcoming entry changes. It is
    /// opened on a background thread and taken in when it is ready, so
    /// neither the window nor what is playing waits for it.
    pub(super) fn preload_next(&mut self, cx: &mut Context<Self>) {
        let want = self.upcoming().and_then(|ix| self.playlist.entries.get(ix).cloned());
        if self.preloaded.as_ref().map(|(p, _)| p) == want.as_ref() {
            return;
        }
        // Not while it would compete with a start: of the entry on
        // screen, or of one being opened to play.
        if want.is_some() && (self.opened_at.elapsed() < Duration::from_millis(1500) || self.opening.is_some()) {
            return;
        }
        if let Some((_, l)) = self.preloaded.take() {
            l.release(&mut self.bin);
        }
        let Some(path) = want else {
            self.preloading = None;
            return;
        };
        if self.preloading.as_ref().is_some_and(|(p, _)| *p == path) {
            return;
        }
        self.opens += 1;
        let seq = self.opens;
        let spec = self.open_spec(&path, 0.0, true);
        self.preloading = Some((path, seq));
        let opened = cx.background_executor().spawn(async move { spec.open() });
        cx.spawn(async move |this, cx| {
            let loaded = opened.await;
            let _ = this.update(cx, |this, _| this.preload_opened(seq, loaded));
        })
        .detach();
    }

    /// The entry opened for `preloaded` is ready: kept if it is still the
    /// one that comes next.
    pub(super) fn preload_opened(&mut self, seq: u64, mut loaded: Loaded) {
        let Some((path, _)) = self.preloading.take_if(|(_, s)| *s == seq) else { return };
        let want = self.upcoming().and_then(|ix| self.playlist.entries.get(ix));
        if want != Some(&path) {
            return;
        }
        // Settings changed while it opened.
        if let Some(p) = loaded.player.as_mut() {
            p.set_upscaling(self.upscaling);
            p.set_still_duration(self.still_duration());
        }
        if let Some((_, old)) = self.preloaded.replace((path, loaded)) {
            old.release(&mut self.bin);
        }
    }

    pub(super) fn toggle_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.playlist.toggle_folder(folder);
        cx.notify();
    }

    pub(super) fn on_track_end(&mut self, cx: &mut Context<Self>) {
        // A remote's play mode comes before the playlist's.
        match self.remote.end_mode {
            EndMode::Playlist => {}
            EndMode::Hold => {
                self.shown.ended = true;
                if let Some(p) = self.shown.player.as_mut() {
                    p.set_paused(true);
                }
                return;
            }
            EndMode::Loop => {
                if let Some(p) = self.shown.player.as_mut() {
                    p.seek(0.0);
                }
                return;
            }
            EndMode::Black => {
                self.stop(cx);
                return;
            }
        }
        let len = self.playlist.entries.len();
        // Repeat one loops the entry; with autoplay off (or a tab whose file
        // has left the playlist) playback stops at the end.
        let ix = self.tabs.current.filter(|_| self.repeat != Repeat::One && self.autoplay);
        let Some(ix) = ix else {
            match self.shown.player.as_mut() {
                Some(p) if self.repeat == Repeat::One => p.seek(0.0),
                Some(p) => {
                    self.shown.ended = true;
                    p.set_paused(true);
                }
                None => {}
            }
            return;
        };
        match self.repeat {
            Repeat::One => {}
            Repeat::All => self.play_index((ix + 1) % len, cx),
            Repeat::Off if ix + 1 < len => self.play_index(ix + 1, cx),
            Repeat::Off => {
                self.shown.ended = true;
                if let Some(p) = self.shown.player.as_mut() {
                    p.set_paused(true);
                }
            }
        }
    }

    /// Play playlist entry `ix` from its start, dissolving into it if it
    /// dissolves.
    pub(super) fn play_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.request(ix, true, 0.0, true, cx);
    }

    /// Open playlist entry `ix` in the active tab (a new one if none is
    /// open), replacing what it showed: a cut.
    pub(super) fn open_index(&mut self, ix: usize, autoplay: bool, start_at: f64, cx: &mut Context<Self>) {
        self.request(ix, autoplay, start_at, false, cx);
    }

    /// Put playlist entry `ix` on screen. The entry preloaded is taken
    /// over there and then. Any other is opened on a background thread
    /// (reading the container, setting up decoders and opening the sound
    /// device can take a while), and what is on screen plays on until it
    /// is ready. Asked again before then, the later entry is the one that
    /// plays: the earlier one is dropped when it arrives.
    pub(super) fn request(&mut self, ix: usize, autoplay: bool, start_at: f64, dissolve: bool, cx: &mut Context<Self>) {
        let Some(path) = self.playlist.entries.get(ix).cloned() else { return };
        // Now, not when the file arrives: a notice about what happens
        // next must outlast it.
        self.notice = None;
        if start_at == 0.0
            && let Some((_, loaded)) = self.preloaded.take_if(|(p, _)| *p == path)
        {
            // Already open and cued: taken over instead of opening again.
            self.opening = None;
            self.show_opened(ix, path, loaded, autoplay, dissolve, cx);
            return;
        }
        // The same entry asked for twice: the open under way serves both.
        if let Some(o) = self.opening.as_mut().filter(|o| o.ix == ix && o.path == path && o.start_at == start_at) {
            (o.autoplay, o.dissolve) = (autoplay, dissolve);
            return;
        }
        self.opens += 1;
        let seq = self.opens;
        let spec = self.open_spec(&path, start_at, false);
        self.opening = Some(Opening { seq, ix, path, autoplay, start_at, dissolve });
        let opened = cx.background_executor().spawn(async move { spec.open() });
        cx.spawn(async move |this, cx| {
            let loaded = opened.await;
            let _ = this.update(cx, |this, cx| this.opened(seq, loaded, cx));
        })
        .detach();
        cx.notify();
    }

    /// An entry asked for has been opened. It goes on screen unless
    /// another was asked for since, or it has left the playlist.
    pub(super) fn opened(&mut self, seq: u64, loaded: Loaded, cx: &mut Context<Self>) {
        let Some(o) = self.opening.take_if(|o| o.seq == seq) else { return };
        // The playlist may have changed while it opened; the entry kept
        // its place in it (`entry_removed`, `entry_inserted`).
        if self.playlist.entries.get(o.ix) != Some(&o.path) {
            return;
        }
        self.show_opened(o.ix, o.path, loaded, o.autoplay, o.dissolve, cx);
    }

    /// Put `loaded`, playlist entry `ix` opened and paused, on screen in
    /// the active tab (a new one if none is open) in place of what it
    /// showed, dissolving from that if `dissolve` and the entry dissolves.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show_opened(&mut self, ix: usize, path: PathBuf, mut loaded: Loaded, autoplay: bool, dissolve: bool, cx: &mut Context<Self>) {
        self.end_dissolve();
        // One change for the presenter, from the old file to the new.
        self.presenter.hold();
        let from = if dissolve { self.dissolve_from(ix) } else { None };
        self.unload();
        self.transitions.fading_in = from.is_some();
        if let Some(player) = loaded.player.as_mut() {
            // As the settings are now, whenever it was opened.
            player.set_upscaling(self.upscaling);
            player.set_still_duration(self.still_duration());
            player.set_background(false);
            player.set_volume(self.entry_volume(), self.muted);
            player.set_paused(!autoplay);
        }
        self.transitions.fading_in = false;
        self.install(loaded);
        self.opened_at = Instant::now();
        // An entry played inside a collapsed folder (autoplay moving into
        // it, say) opens that folder, so what is on screen is in view.
        self.playlist.reveal(&path);
        self.tabs.current = Some(ix);
        match self.tabs.active {
            Some(a) => {
                // A file on its way to this tab has been overtaken.
                self.tabs.open[a].opening = None;
                self.tabs.open[a].path = path;
            }
            None => {
                self.tabs.open.push(Tab { path, track: Some(ix), parked: None, opening: None });
                self.tabs.active = Some(self.tabs.open.len() - 1);
            }
        }
        if let Some(from) = from {
            self.begin_dissolve(from);
        }
        self.publish();
        cx.notify();
    }

    /// What opening `path` takes, as the settings are now.
    pub(super) fn open_spec(&self, path: &Path, start_at: f64, background: bool) -> OpenSpec {
        OpenSpec {
            opener: self.opener.clone(),
            path: path.to_path_buf(),
            audio: self.audio.chosen.clone(),
            volume: self.entry_volume(),
            muted: self.muted,
            // Opened at the current display size, so stills (preloaded
            // ones too) are decoded no bigger than they are shown.
            limit: (self.limit.0 > 0 && self.limit.1 > 0).then_some(self.limit),
            upscaling: self.upscaling,
            still: self.still_duration(),
            start_at,
            background,
        }
    }

    /// Open tab `t`'s file on a background thread, from `start_at`, and
    /// put it in the tab when it is ready (`tab_opened`): reading the
    /// container, setting up decoders and opening the sound device can
    /// take a while, and neither the window nor what is playing waits.
    /// `reopen`, when a file is already open in the tab and this takes
    /// its place.
    pub(super) fn open_tab(&mut self, t: usize, start_at: f64, reopen: bool, cx: &mut Context<Self>) {
        let Some(path) = self.tabs.open.get(t).map(|tab| tab.path.clone()) else { return };
        self.opens += 1;
        let seq = self.opens;
        let spec = self.open_spec(&path, start_at, true);
        self.tabs.open[t].opening = Some(TabOpening { seq, start_at, reopen, play: false });
        let opened = cx.background_executor().spawn(async move { spec.open() });
        cx.spawn(async move |this, cx| {
            let loaded = opened.await;
            let _ = this.update(cx, |this, cx| this.tab_opened(seq, loaded, cx));
        })
        .detach();
    }

    /// A tab's file has been opened. It goes into its tab, on screen if
    /// that is the active one, unless the tab has closed or moved on to
    /// another file since.
    pub(super) fn tab_opened(&mut self, seq: u64, mut new: Loaded, cx: &mut Context<Self>) {
        let Some(t) = self.tabs.open.iter().position(|tab| tab.opening.as_ref().is_some_and(|o| o.seq == seq)) else {
            new.release(&mut self.bin);
            return;
        };
        let Some(opening) = self.tabs.open[t].opening.take() else { return };
        // As the settings are now, whenever it was opened.
        if let Some(p) = new.player.as_mut() {
            p.set_upscaling(self.upscaling);
            p.set_still_duration(self.still_duration());
        }
        if self.tabs.active != Some(t) {
            let old = self.tabs.open[t].parked.take().unwrap_or_default();
            // Where the file it replaces is now, if it was moved meanwhile.
            let at = old.player.as_ref().filter(|_| opening.reopen).map(|p| p.position());
            if let (Some(at), Some(p)) = (at, new.player.as_mut())
                && (at - opening.start_at).abs() > 0.02
            {
                p.seek(at);
            }
            self.tabs.open[t].parked = Some(self.in_place_of(old, new));
            cx.notify();
            return;
        }
        // The tab is on screen: one change for the presenter, from what
        // it showed (the file this replaces, or nothing yet) to this.
        self.end_dissolve();
        self.presenter.hold();
        let old = self.take_installed();
        // Where the file it replaces has got to by now, and whether it plays.
        let was = old.player.as_ref().filter(|_| opening.reopen).map(|p| (p.position(), p.is_paused()));
        let mut new = self.in_place_of(old, new);
        if let Some(p) = new.player.as_mut() {
            p.set_background(false);
            p.set_volume(self.volume, self.muted);
            match was {
                Some((position, paused)) => {
                    if (position - opening.start_at).abs() > 0.02 {
                        p.seek(position);
                    }
                    p.set_paused(paused);
                }
                None => p.set_paused(!opening.play || new.ended),
            }
        }
        self.install(new);
        self.opened_at = Instant::now();
        self.publish();
        cx.notify();
    }

    /// `new`, just opened, in place of `old` in a tab: whether it had
    /// ended stays, and `old`'s picture stays up until `new` decodes one.
    pub(super) fn in_place_of(&mut self, old: Loaded, mut new: Loaded) -> Loaded {
        // If it could not open, its error says why.
        if new.player.is_some() {
            new.ended = old.ended;
        }
        if let Some(frame) = std::mem::replace(&mut new.frame, old.frame) {
            self.bin.put(frame);
        }
        if let Some(cover) = old.cover {
            self.bin.put(Frame::from(cover));
        }
        new
    }

    /// Make `loaded` the state on screen.
    pub(super) fn install(&mut self, loaded: Loaded) {
        self.shown = loaded;
        let counts = self.shown.player.as_ref().map_or((0, 0), |p| (p.lost_frames(), p.audio_dropouts()));
        self.stats.watch.start(counts.0, counts.1);
        self.start_window();
        self.player_error = None;
        self.stats.drawn_position = -1.0;
    }

    /// Start a new window of render counts (for the debug log and the
    /// performance warning).
    pub(super) fn start_window(&mut self) {
        self.stats.start_window(self.shown.player.as_ref().map_or(0, |p| p.seeks()));
    }

    pub(super) fn take_installed(&mut self) -> Loaded {
        std::mem::take(&mut self.shown)
    }

    /// What the window is called: after the file on screen.
    pub(super) fn title(&self) -> String {
        match &self.shown.player {
            Some(p) => format!("{} - Airsplice Player", p.info().title),
            None => "Airsplice Player".to_string(),
        }
    }

    // ---- tabs ---------------------------------------------------------------

    /// Open playlist entry `ix` in a new background tab, paused on its first
    /// frame, without leaving the current one.
    pub(super) fn open_in_new_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.playlist.entries.get(ix).cloned() else { return };
        if self.tabs.active.is_none() {
            self.open_index(ix, false, 0.0, cx);
            return;
        }
        if self.tabs.is_full() {
            self.notice = Some(format!("{MAX_TABS} tabs are open; close one to open another"));
            cx.notify();
            return;
        }
        self.tabs.open.push(Tab { path, track: Some(ix), parked: None, opening: None });
        self.open_tab(self.tabs.open.len() - 1, 0.0, false, cx);
        self.notice = None;
        cx.notify();
    }

    /// Show tab `ix`. If the tab being left was playing, the new one starts
    /// playing (a cut); the old one pauses where it was.
    pub(super) fn activate_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.open.len() || self.tabs.active == Some(ix) {
            return;
        }
        // A tab switch is a cut: any dissolve finishes first.
        self.end_dissolve();
        // The tab being left keeps the newest frame taken from it, and no
        // frame is taken from it as it goes.
        self.presenter.hold();
        self.take_frame(false);
        let mut was_playing = false;
        // A file still on its way to the tab shown plays when it arrives,
        // if this is a cut from one that was playing.
        let arriving = self.tabs.open[ix].opening.as_ref().is_some_and(|o| !o.reopen);
        if let Some(a) = self.tabs.active {
            was_playing = !self.shown.ended && self.shown.player.as_ref().is_some_and(|p| !p.is_paused());
            if let Some(p) = self.shown.player.as_mut() {
                p.set_paused(true);
                p.set_background(true);
            }
            self.tabs.open[a].track = self.tabs.current;
            self.tabs.open[a].parked = Some(self.take_installed());
        }
        let loaded = self.tabs.open[ix].parked.take().unwrap_or_default();
        self.install(loaded);
        self.tabs.current = self.tabs.open[ix].track;
        self.tabs.active = Some(ix);
        if let Some(o) = self.tabs.open[ix].opening.as_mut().filter(|_| arriving) {
            o.play = was_playing;
        }
        if let Some(p) = self.shown.player.as_mut() {
            p.set_background(false);
            p.set_volume(self.volume, self.muted);
            if was_playing && !self.shown.ended {
                p.set_paused(false);
            }
        }
        cx.emit(ShowEvent::TabChanged);
        self.notice = None;
        self.publish();
        cx.notify();
    }

    /// Close tab `ix`. Closing the active tab shows its neighbour, paused.
    pub(super) fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.open.len() {
            return;
        }
        let tab = self.tabs.open.remove(ix);
        match self.tabs.active {
            Some(a) if a == ix => {
                self.unload();
                self.shown.error = None;
                self.tabs.current = None;
                self.tabs.active = None;
                if self.tabs.open.is_empty() {
                } else {
                    self.activate_tab(ix.min(self.tabs.open.len() - 1), cx);
                }
            }
            Some(a) => {
                if let Some(loaded) = tab.parked {
                    loaded.release(&mut self.bin);
                }
                if ix < a {
                    self.tabs.active = Some(a - 1);
                }
            }
            None => {}
        }
        self.notice = None;
        self.publish();
        cx.notify();
    }

    pub(super) fn close_all_tabs(&mut self) {
        self.opening = None;
        self.unload();
        for loaded in self.tabs.open.drain(..).filter_map(|t| t.parked) {
            loaded.release(&mut self.bin);
        }
        self.tabs.active = None;
        self.tabs.current = None;
        self.shown.error = None;
        self.publish();
    }

    /// Reopen the tabs of a saved session, each paused where it was left.
    /// The tabs are there at once; their files are opened in the
    /// background and arrive as each is ready, so the window does not
    /// wait for up to eight files before it shows.
    pub(super) fn restore_tabs(&mut self, tabs: &[TabState], active: Option<usize>, cx: &mut Context<Self>) {
        for tab in tabs.iter().take(MAX_TABS) {
            let track = self.playlist.entries.iter().position(|p| *p == tab.path);
            self.tabs.open.push(Tab { path: tab.path.clone(), track, parked: None, opening: None });
            self.open_tab(self.tabs.open.len() - 1, tab.position, false, cx);
        }
        let active = active.filter(|a| *a < self.tabs.open.len()).or((!self.tabs.open.is_empty()).then_some(0));
        if let Some(a) = active {
            self.activate_tab(a, cx);
        }
    }

    pub(super) fn unload(&mut self) {
        self.end_dissolve();
        self.shown.player = None;
        self.shown.ended = false;
        self.stats.drawn_position = -1.0;
        for image in self.shown.frame.take().into_iter().chain(self.shown.cover.take().map(Frame::from)) {
            self.bin.put(image);
        }
    }

    /// Add files, folders and playlist files to the playlist. What that
    /// reads from the disk (playlist files, every file under a folder) is
    /// read on a background thread; the entries join the playlist when it
    /// is done, in the order they were asked for.
    pub(super) fn add_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.adds.push_back(paths.to_vec());
        self.start_next_add(cx);
    }

    pub(super) fn start_next_add(&mut self, cx: &mut Context<Self>) {
        if self.adding {
            return;
        }
        let Some(paths) = self.adds.pop_front() else { return };
        self.adding = true;
        let gathered = cx.background_executor().spawn(async move { playlist::gather(&paths) });
        cx.spawn(async move |this, cx| {
            let gathered = gathered.await;
            let _ = this.update(cx, |this, cx| {
                this.adding = false;
                this.add_gathered(gathered, cx);
                this.start_next_add(cx);
            });
        })
        .detach();
    }

    pub(super) fn add_gathered(&mut self, gathered: playlist::Gathered, cx: &mut Context<Self>) {
        let first_new = self.playlist.entries.len();
        // A playlist file adds its entries, each with its dissolve length.
        let problems = self.playlist.take_in(gathered);
        self.sync_share_name();
        self.probe_new(cx);
        if self.shown.player.is_none() && self.opening.is_none() && self.playlist.entries.len() > first_new {
            self.play_index(first_new, cx);
        }
        // After playing, which clears the notice.
        if !problems.is_empty() {
            self.notice = Some(problems.join("; "));
        }
        cx.notify();
    }

    /// Read tags and durations for entries not seen yet, off the UI thread.
    pub(super) fn probe_new(&mut self, cx: &mut Context<Self>) {
        let todo = self.playlist.take_unprobed();
        if todo.is_empty() {
            return;
        }
        let probing = cx.background_executor().spawn(async move {
            todo.into_iter().map(|p| { let s = probe(&p).unwrap_or_default(); (p, s) }).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let results = probing.await;
            let _ = this.update(cx, |this, cx| {
                this.playlist.summaries.extend(results);
                cx.notify();
            });
        })
        .detach();
    }

    /// The user removing an entry. One inside a followed folder stays out
    /// when the folder is rescanned.
    pub(super) fn remove_track(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.playlist.keep_out(ix);
        self.drop_entry(ix, cx);
    }

    pub(super) fn drop_entry(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.playlist.remove(ix) {
            self.entry_removed(ix, cx);
        }
    }

    /// Entry `ix` has left the playlist: tabs showing it close, and those
    /// on later entries follow theirs down.
    pub(super) fn entry_removed(&mut self, ix: usize, cx: &mut Context<Self>) {
        // An entry being opened to play follows its file down too, and
        // is dropped if it was the one removed.
        match self.opening.as_mut() {
            Some(o) if o.ix == ix => self.opening = None,
            Some(o) if o.ix > ix => o.ix -= 1,
            _ => {}
        }
        // Tabs showing the removed entry close; later entries shift down.
        for t in (0..self.tabs.open.len()).rev() {
            match self.tabs.track(t) {
                Some(c) if c == ix => self.close_tab(t, cx),
                Some(c) if c > ix => *self.tabs.track_mut(t) = Some(c - 1),
                _ => {}
            }
        }
        cx.notify();
    }

    pub(super) fn still_duration(&self) -> Option<f64> {
        (self.still_seconds > 0).then_some(self.still_seconds as f64)
    }

    /// How long a playlist entry plays, once looked at: its own length, or
    /// for a still the time stills show (none when they wait to be
    /// skipped).
    pub(super) fn entry_duration(&self, path: &Path) -> Option<f64> {
        self.playlist.entry_duration(path, self.still_duration())
    }

    /// Set how long stills show, for every open file and those opened later.
    pub(super) fn set_still_seconds(&mut self, secs: u32, cx: &mut Context<Self>) {
        self.still_seconds = secs;
        let duration = self.still_duration();
        let parked = self.tabs.parked_players_mut();
        let preloaded = self.preloaded.as_mut().and_then(|(_, l)| l.player.as_mut());
        for p in self.shown.player.iter_mut().chain(parked).chain(preloaded) {
            p.set_still_duration(duration);
        }
        cx.notify();
    }

    /// Turn upscaling on or off for every open file (and those opened
    /// later).
    pub(super) fn set_upscaling(&mut self, on: bool, cx: &mut Context<Self>) {
        self.upscaling = on;
        let parked = self.tabs.parked_players();
        let preloaded = self.preloaded.as_ref().and_then(|(_, l)| l.player.as_ref());
        for p in self.shown.player.iter().chain(parked).chain(preloaded) {
            p.set_upscaling(on);
        }
        // A paused frame is decoded again, with or without upscaling.
        self.refreshed_for = None;
        self.limit_changed = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
        cx.notify();
    }

    /// While paused nothing new is decoded, so the frame on screen keeps
    /// the size it was decoded at. Once the display size has settled (or
    /// upscaling was switched), decode it again by seeking to where it is.
    pub(super) fn refresh_paused_frame(&mut self) {
        let shown = self.shown.frame.as_ref().map(|f| f.size()).map(|s| (s.width.0 as u32, s.height.0 as u32));
        let Some(p) = self.shown.player.as_mut() else { return };
        // A still is decoded at the size it is shown at, so it needs this
        // even while playing.
        let still = p.is_still();
        if !(p.is_paused() || still) || p.info().video.is_none() || self.limit_changed.elapsed() < Duration::from_millis(250) {
            return;
        }
        let key = (self.limit, self.upscaling);
        if self.refreshed_for == Some(key) {
            return;
        }
        self.refreshed_for = Some(key);
        // Only when the picture would actually change.
        let source = p.info().video.as_ref().map(|v| (v.width, v.height)).unwrap_or_default();
        if still {
            let fitted = picture::fit_size(source.0, source.1, self.limit).unwrap_or(source);
            let upscaled = if self.upscaling { upscale::target_size(fitted, self.limit) } else { None };
            if shown.is_some_and(|s| s != upscaled.unwrap_or(fitted)) {
                let at = p.position();
                p.seek(at);
            }
            return;
        }
        // Pictures upscaled where they are drawn follow the size by
        // themselves.
        if self.shown.frame.as_ref().is_some_and(Frame::is_drawn_yuv) {
            return;
        }
        let showing = match p.upscale_status() {
            UpscaleStatus::Active { to, .. } => Some(to),
            UpscaleStatus::TooSlow | UpscaleStatus::Failed(_) => return,
            _ => None,
        };
        let wanted = if self.upscaling { upscale::target_size(source, self.limit) } else { None };
        if showing != wanted {
            let at = p.position();
            p.seek(at);
        }
    }

    /// An entry was inserted at `ix`: every tab stays on its file.
    pub(super) fn entry_inserted(&mut self, ix: usize) {
        self.tabs.entry_inserted(ix);
        if let Some(o) = self.opening.as_mut().filter(|o| o.ix >= ix) {
            o.ix += 1;
        }
    }

    /// Bring the playlist in line with a rescan of the followed folders,
    /// keeping files open in a tab, and every tab on its entry.
    pub(super) fn apply_scan(&mut self, scan: Scan, cx: &mut Context<Self>) {
        let open = self.tabs.paths();
        let (changes, changed) = self.playlist.apply_scan(scan, &open);
        for change in changes {
            match change {
                Change::Removed(ix) => self.entry_removed(ix, cx),
                Change::Inserted(ix) => self.entry_inserted(ix),
            }
        }
        if changed {
            self.probe_new(cx);
            cx.notify();
        }
    }

    pub(super) fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        self.volume = volume.clamp(0.0, 1.0);
        if self.volume > 0.0 {
            self.muted = false;
        }
        if let Some(p) = &self.shown.player {
            p.set_volume(self.volume, self.muted);
        }
        // During a dissolve the presenter sets both files' levels from it.
        self.publish();
        cx.notify();
    }

    pub(super) fn seek_to(&mut self, secs: f64, cx: &mut Context<Self>) {
        if let Some(p) = self.shown.player.as_mut() {
            p.seek(secs);
            if self.shown.ended {
                self.shown.ended = false;
            }
        }
        cx.notify();
    }
}
