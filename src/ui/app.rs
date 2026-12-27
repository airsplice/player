//! The main window: a workspace with a playlist dock, a "buffer"
//! area for the video or now-playing view, an info dock, a status bar, and a
//! command palette and file finder.
//!
//! `MediaPlayer` is the window's view and its composition root. Its state
//! lives in plain models, each in its own module with its own tests
//! (`playlist`, `tabs`, `outputs`, `picker`, `pointer`, `frame_stats`,
//! `dissolve`, `remote`, `settings`, `autosave`); `MediaPlayer` owns them
//! and does what needs several at once, or the window. Rendering is in
//! `view`, one file per region of the window; actions and their keys are
//! in `actions`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, Context, DisplayId, Entity, FocusHandle, KeyBinding, KeyDownEvent, MouseDownEvent, PathPromptOptions, Pixels, RenderImage, Task,
    Window, WindowHandle, actions,
};

use super::folders::Scan;
use super::format::file_name;
pub use super::format::{format_length, format_time};
use super::os_media::{NowPlaying, OsMedia, PlayState};
use super::output::{self, OutputView};
use super::presenter::Presenter;
use super::session::{Session, SessionStore, TabState};
use crate::media::upscale::{self, Status as UpscaleStatus};
use crate::media::picture;
use crate::media::{Engine, Opener, audio, probe};
use crate::remote::EndMode;

mod actions;
mod autosave;
mod dissolve;
mod frame_stats;
mod loaded;
mod opening;
mod outputs;
mod pacing;
mod picker;
mod playlist;
mod pointer;
mod repeat;
mod playlist_file;
mod remote;
mod settings;
mod sharing;
mod show;
mod tabs;
mod view;
pub use actions::*;
use autosave::Autosave;
use dissolve::Transitions;
use frame_stats::FrameStats;
use loaded::{Bin, Loaded};
use opening::{OpenSpec, Opening};
use pacing::Pacing;
use crate::ui::frame::Frame;
use picker::{Picker, PickerItem, PickerKind, PickerTarget};
use playlist::{Change, Playlist};
use pointer::{Drag, Pointer};
use repeat::Repeat;
use tabs::{MAX_TABS, Tab, TabOpening, Tabs};
use outputs::{AudioOutputs, Outputs};
use settings::{SETTINGS_CONTEXT, SettingsScreen, SettingsTab};
pub use show::{Show, ShowEvent};
pub(crate) use show::Stage;

/// How often the info panel's level meters redraw while sound plays.
const METER_INTERVAL: Duration = Duration::from_millis(33);

/// The main window's view. What plays is the model's (`Show`): this draws
/// it, turns keys, clicks and the system's media keys into calls on it,
/// and keeps what belongs to the window alone.
pub struct MediaPlayer {
    /// The show: the playlist, the tabs, what is on screen and on air.
    show: Entity<Show>,
    focus: FocusHandle,
    picker_focus: FocusHandle,
    /// The output windows on other displays.
    outputs: Outputs,
    /// Whether the player was paused before the latest click on the video,
    /// so a double-click can undo its first click.
    paused_before_click: Option<bool>,
    settings: Option<SettingsScreen>,
    settings_focus: FocusHandle,
    settings_scroll: gpui::ScrollHandle,
    /// Each playlist title as laid out, for tests to read what is drawn.
    #[cfg(test)]
    title_layouts: std::cell::RefCell<std::collections::HashMap<usize, gpui::TextLayout>>,
    picker: Option<Picker>,
    /// What the mouse is dragging.
    pointer: Pointer,
    /// A frame is asked for at the display's next refresh.
    refresh_awaited: bool,
    /// The window's title as last set.
    title: Option<String>,
    os_media: Option<OsMedia>,
    _ticker: Task<()>,
    _observe_show: [gpui::Subscription; 2],
}

impl MediaPlayer {
    /// Files given on the command line replace the saved playlist; otherwise
    /// the last session is restored, paused where it was left.
    pub fn new(files: Vec<PathBuf>, store: Option<SessionStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Known before anything is opened, so the first file (from the
        // command line or a restored session) starts at the right size.
        let limit = {
            let (size, scale) = (window.viewport_size(), window.scale_factor());
            ((f32::from(size.width) * scale) as u32, (f32::from(size.height) * scale) as u32)
        };
        let show = cx.new(|cx| Show::new(files, store, limit, crate::media::engine::player(), true, cx));
        Self::with_show(show, window, cx)
    }

    /// The window for `show`.
    pub(crate) fn with_show(show: Entity<Show>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let ticker = cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(delay) = this.update(cx, |this, cx| this.show.read(cx).tick_interval()) else { break };
                cx.background_executor().timer(delay).await;
                if this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_err() {
                    break;
                }
            }
        });
        // Whatever changes in the show is drawn, and the window follows
        // it: its title, and the pictures it may let go of.
        let observe = cx.observe_in(&show, window, |this, _, window, cx| {
            this.sync_window(window, cx);
            cx.notify();
        });
        // Whatever the mouse was dragging on the tab that was on screen
        // is let go.
        let events = cx.subscribe(&show, |this, _, event, _| match event {
            ShowEvent::TabChanged => this.pointer.drag = None,
        });
        let (displays, on) = show.read_with(cx, |s, _| (s.output_displays.clone(), s.outputs_on));
        Self {
            show,
            focus,
            picker_focus: cx.focus_handle(),
            outputs: Outputs::new(displays, on),
            paused_before_click: None,
            settings: None,
            settings_focus: cx.focus_handle(),
            settings_scroll: gpui::ScrollHandle::new(),
            #[cfg(test)]
            title_layouts: Default::default(),
            picker: None,
            pointer: Pointer::default(),
            refresh_awaited: false,
            title: None,
            os_media: None,
            _ticker: ticker,
            _observe_show: [observe, events],
        }
    }

    /// The show this window draws.
    pub fn show(&self) -> &Entity<Show> {
        &self.show
    }

    /// Start the outputs to other apps switched on. Called by the app, not
    /// tests, so tests open nothing.
    pub fn enable_sharing(&mut self, cx: &mut Context<Self>) {
        self.show.update(cx, |s, _| s.enable_sharing());
    }

    /// Start listening for remotes as the settings say. Called by the app,
    /// not tests, so tests open no network ports.
    pub fn enable_remote(&mut self, cx: &mut Context<Self>) {
        self.show.update(cx, |s, _| s.enable_remote());
    }

    /// Hook up hardware media keys and the system "Now Playing" view.
    /// Called by the app, not tests, so tests never touch OS state.
    pub fn enable_os_media(&mut self, window: &Window) {
        #[cfg(target_os = "windows")]
        let hwnd = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            // GPUI's own `Window::window_handle` would shadow the trait's.
            match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get() as *mut std::ffi::c_void),
                _ => None,
            }
        };
        #[cfg(not(target_os = "windows"))]
        let hwnd = {
            let _ = window;
            None
        };
        self.os_media = OsMedia::new(hwnd);
    }

    fn now_playing(&self, cx: &App) -> Option<NowPlaying> {
        let p = self.show.read(cx).shown.player.as_ref()?;
        Some(NowPlaying {
            title: p.info().title.clone(),
            artist: p.info().artist.clone(),
            album: p.info().album.clone(),
            duration: p.info().duration,
            state: if self.show.read(cx).shown.ended {
                PlayState::Stopped
            } else if p.is_paused() {
                PlayState::Paused
            } else {
                PlayState::Playing
            },
            position: p.position(),
        })
    }

    /// Apply media-key events and refresh the OS view.
    fn sync_os_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(os) = &self.os_media else { return };
        use souvlaki::{MediaControlEvent as E, SeekDirection};
        for event in os.poll() {
            let paused = self.show.read(cx).shown.player.as_ref().is_none_or(|p| p.is_paused() || self.show.read(cx).shown.ended);
            match event {
                E::Toggle => self.show.update(cx, |s, cx| s.play_pause(cx)),
                E::Play if paused => self.show.update(cx, |s, cx| s.play_pause(cx)),
                E::Pause if !paused => self.show.update(cx, |s, cx| s.play_pause(cx)),
                E::Next => self.show.update(cx, |s, cx| s.next_track(cx)),
                E::Previous => self.show.update(cx, |s, cx| s.previous_track(cx)),
                E::Stop => self.show.update(cx, |s, cx| s.stop(cx)),
                E::Seek(SeekDirection::Forward) => self.show.update(cx, |s, cx| s.seek_forward(cx)),
                E::Seek(SeekDirection::Backward) => self.show.update(cx, |s, cx| s.seek_backward(cx)),
                E::SeekBy(dir, by) => {
                    if let Some(pos) = self.show.read(cx).shown.player.as_ref().map(|p| p.position()) {
                        let delta = by.as_secs_f64() * if dir == SeekDirection::Forward { 1.0 } else { -1.0 };
                        self.show.update(cx, |s, cx| s.seek_to(pos + delta, cx));
                    }
                }
                E::SetPosition(p) => self.show.update(cx, |s, cx| s.seek_to(p.0.as_secs_f64(), cx)),
                E::SetVolume(v) => self.show.update(cx, |s, cx| s.set_volume(v as f32, cx)),
                E::Raise => window.activate_window(),
                E::Quit => cx.quit(),
                _ => {}
            }
        }
        let now = self.now_playing(cx);
        if let Some(os) = self.os_media.as_mut() {
            os.update(now);
        }
    }

    /// The window's part of a tick: the output windows, the system's
    /// media keys, the size the picture is shown at, and asking for the
    /// display's next refresh while video plays. The rest is the model's
    /// (`advance`).
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_output(window, cx);
        self.sync_os_media(window, cx);
        // Video is never shown larger than the biggest window showing it:
        // decoders that convert on the CPU skip pixels nobody would see,
        // and upscaling stops there.
        let size = window.viewport_size();
        let scale = window.scale_factor();
        let main = ((f32::from(size.width) * scale) as u32, (f32::from(size.height) * scale) as u32);
        let largest = if self.outputs.largest.0 as u64 * self.outputs.largest.1 as u64 > main.0 as u64 * main.1 as u64 { self.outputs.largest } else { main };
        let typing = self.settings.as_ref().is_some_and(|s| s.typed.is_some() && s.selected != settings::STILL_ROW);
        let stage = Stage { largest, settings_open: self.settings.is_some(), typing };
        // The presenter's thread takes each frame as its time comes and
        // feeds the outputs. The window shows what it took: while video
        // plays, the one that suits each refresh of the display; the
        // model's tick when that is not happening (paused, or a window
        // nobody can see).
        self.note_outputs(cx);
        if self.show.update(cx, |s, cx| s.advance(stage, cx)) {
            self.await_refresh(window, cx);
        }
        self.sync_window(window, cx);
    }

    /// Tell the show which displays are chosen as outputs and whether
    /// they are on, when that has changed: it keeps them in the session.
    pub(super) fn note_outputs(&mut self, cx: &mut Context<Self>) {
        let (chosen, on) = (&self.outputs.chosen, self.outputs.on);
        let show = self.show.read(cx);
        if show.output_displays != *chosen || show.outputs_on != on {
            let chosen = chosen.clone();
            self.show.update(cx, |s, _| (s.output_displays, s.outputs_on) = (chosen, on));
        }
    }

    /// Ask to be told of the display's next refresh, once.
    fn await_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refresh_awaited {
            return;
        }
        self.refresh_awaited = true;
        let this = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |this, cx| this.refreshed(window, cx));
        });
    }

    /// The display is refreshing: while video plays, take the frame for
    /// this refresh, which is drawn straight after, and ask for the next.
    fn refreshed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_awaited = false;
        if self.show.update(cx, |s, cx| s.refreshed(cx)) {
            self.await_refresh(window, cx);
        }
    }

    /// Bring the window in line with the model: its title follows the
    /// file on screen, and what it holds for pictures no longer shown is
    /// freed.
    fn sync_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.show.read(cx).title();
        if self.title.as_ref() != Some(&title) {
            window.set_window_title(&title);
            self.title = Some(title);
        }
        for frame in self.show.update(cx, |s, _| s.bin.empty()) {
            frame.release(window);
        }
    }

    // ---- mouse ------------------------------------------------------------

    fn start_drag(&mut self, drag: Drag, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.pointer.drag = Some(drag);
        self.update_drag(event.position.x, true, cx);
    }

    fn update_drag(&mut self, x: Pixels, force: bool, cx: &mut Context<Self>) {
        match self.pointer.drag {
            Some(Drag::Seek) => {
                let Some(f) = self.pointer.seek_fraction(x) else { return };
                self.pointer.drag_fraction = f;
                // Scrub: seek at most every 60 ms while dragging.
                if self.pointer.scrub_due(force)
                    && let Some(d) = self.show.read(cx).shown.player.as_ref().and_then(|p| p.info().duration)
                {
                    self.show.update(cx, |s, cx| s.seek_to(f * d, cx));
                    self.pointer.last_drag_seek = Instant::now();
                }
                cx.notify();
            }
            Some(Drag::Volume) => {
                if let Some(f) = self.pointer.volume_fraction(x) {
                    self.show.update(cx, |s, cx| s.set_volume(f as f32, cx));
                }
            }
            // The pane starts at the window's left edge.
            Some(Drag::Sidebar) => {
                self.show.update(cx, |s, _| s.sidebar_width = pointer::sidebar_width(f32::from(x)));
                cx.notify();
            }
            None => {}
        }
    }

    fn end_drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if self.pointer.drag.is_some() {
            self.update_drag(x, true, cx);
            self.pointer.drag = None;
            cx.notify();
        }
    }

}

#[cfg(test)]
mod tests;
