//! The optional dissolve between playlist entries.
//!
//! When it is on, moving to another entry (autoplay, or picking one) does
//! not close the file on screen: it keeps playing underneath while the new
//! one fades in over it, and their sound crossfades. Autoplay starts the
//! next entry one dissolve before the current one ends, so the two overlap
//! instead of the new one fading in over a stopped picture. Tab switches
//! stay cuts.
//!
//! An entry can set its own length (from an `.airsplice` playlist file),
//! 0 cutting to it; that holds whether or not the setting is on.

use super::*;

pub(super) const MIN_DISSOLVE: f32 = 0.5;
pub(super) const MAX_DISSOLVE: f32 = 5.0;
const DISSOLVE_STEP: f32 = 0.5;

/// `secs` moved by `by` steps of half a second, within the limits.
pub(super) fn step_dissolve(secs: f32, by: i64) -> f32 {
    let steps = (secs / DISSOLVE_STEP).round() as i64 + by;
    (steps as f32 * DISSOLVE_STEP).clamp(MIN_DISSOLVE, MAX_DISSOLVE)
}

/// An entry's own dissolve length moved by `by` steps. A length set longer
/// than the steps go (in a file) is not shortened by a step up.
pub(super) fn step_entry_dissolve(secs: f32, by: i64) -> f32 {
    if by > 0 && secs >= MAX_DISSOLVE { secs } else { step_dissolve(secs, by) }
}

pub(super) fn dissolve_label(secs: f32) -> String {
    if secs.fract() == 0.0 { format!("{secs:.0} s") } else { format!("{secs:.1} s") }
}

/// How long the dissolve waits for the new entry's first picture (a large
/// image can take a moment) before it starts anyway.
const WAIT_FOR_PICTURE: Duration = Duration::from_secs(1);

/// The entry being dissolved away from.
pub(super) struct Outgoing {
    pub(super) loaded: Loaded,
    /// The dissolve's length, in seconds.
    secs: f32,
    /// When the fade began: once the new entry has a picture to fade to.
    started: Option<Instant>,
    since: Instant,
}

/// The dissolve setting, and the dissolve under way.
pub(super) struct Transitions {
    /// Dissolve from one entry into the next (a setting), over `secs`.
    pub(super) on: bool,
    pub(super) secs: f32,
    /// The entry being dissolved away from, still playing under the new one.
    pub(super) outgoing: Option<Outgoing>,
    /// Set while an entry that will fade in is opened, so it starts silent.
    pub(super) fading_in: bool,
    /// The menu of the transition button (beside repeat) is open.
    pub(super) menu_open: bool,
}

impl Transitions {
    pub(super) fn new(on: bool, secs: f32) -> Self {
        Self { on, secs: secs.clamp(MIN_DISSOLVE, MAX_DISSOLVE), outgoing: None, fading_in: false, menu_open: false }
    }

    /// Seconds moving into an entry with its own length `own` dissolves
    /// over: that length, else the setting's; `None` when it cuts.
    pub(super) fn length_into(&self, own: Option<f32>) -> Option<f32> {
        let secs = match own {
            Some(own) => own,
            None if self.on => self.secs,
            None => 0.0,
        };
        (secs > 0.0).then_some(secs)
    }

    /// How far the dissolve has got, 0 to 1; `None` when there is none.
    pub(super) fn progress(&self) -> Option<f32> {
        let out = self.outgoing.as_ref()?;
        Some(out.started.map_or(0.0, |t| (t.elapsed().as_secs_f32() / out.secs).min(1.0)))
    }

    /// The volume a file starts at, at `volume`: silent when it is about to
    /// fade in.
    pub(super) fn start_volume(&self, volume: f32) -> f32 {
        if self.fading_in { 0.0 } else { volume }
    }

    pub(super) fn set_secs(&mut self, secs: f32) {
        self.secs = secs.clamp(MIN_DISSOLVE, MAX_DISSOLVE);
    }
}

/// Sound levels (outgoing, incoming) at `progress`: an equal-power
/// crossfade, so the overall loudness holds steady through it.
fn gains(progress: f32) -> (f32, f32) {
    let angle = progress.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

impl MediaPlayer {
    /// Seconds moving into playlist entry `ix` dissolves over: the entry's
    /// own length, else the setting's; `None` when it cuts.
    pub(super) fn dissolve_into(&self, ix: usize) -> Option<f32> {
        self.transitions.length_into(self.playlist.own_dissolve(ix))
    }

    /// Take what is on screen to dissolve from into entry `ix`, with the
    /// dissolve's length, when that dissolves and something is open. A
    /// dissolve already under way ends first.
    pub(super) fn dissolve_from(&mut self, ix: usize, window: &mut Window) -> Option<(Loaded, f32)> {
        self.end_dissolve(window);
        let secs = self.dissolve_into(ix)?;
        self.shown.player.as_ref()?;
        Some((self.take_installed(), secs))
    }

    /// Start dissolving from `from` into what is now on screen. If the new
    /// entry could not be opened, its error shows at once instead.
    pub(super) fn begin_dissolve(&mut self, (from, secs): (Loaded, f32), window: &mut Window) {
        if self.shown.player.is_none() {
            from.release(window);
            return;
        }
        self.transitions.outgoing = Some(Outgoing { loaded: from, secs, started: None, since: Instant::now() });
    }

    /// Finish any dissolve now: the outgoing file closes and the new one
    /// plays at full volume.
    pub(super) fn end_dissolve(&mut self, window: &mut Window) {
        if let Some(out) = self.transitions.outgoing.take() {
            out.loaded.release(window);
            if let Some(p) = &self.shown.player {
                p.set_volume(self.volume, self.muted);
            }
        }
    }

    /// The volume a file starts at: silent when it is about to fade in.
    pub(super) fn entry_volume(&self) -> f32 {
        self.transitions.start_volume(self.volume)
    }

    /// How far the dissolve has got, 0 to 1; `None` when there is none.
    pub(super) fn dissolve_progress(&self) -> Option<f32> {
        self.transitions.progress()
    }

    /// Called every tick: moves the outgoing picture and both volumes on,
    /// and ends the dissolve when it is complete. True while one is under
    /// way, so the window redraws.
    pub(super) fn tick_dissolve(&mut self, window: &mut Window) -> bool {
        let incoming_ready = match &self.shown.player {
            Some(p) => self.shown.frame.is_some() || !p.shows_picture(),
            None => true,
        };
        let Some(out) = self.transitions.outgoing.as_mut() else { return false };
        out.loaded.pick_up_frame(window);
        if out.started.is_none() && (incoming_ready || out.since.elapsed() >= WAIT_FOR_PICTURE) {
            out.started = Some(Instant::now());
        }
        let progress = self.dissolve_progress().unwrap_or(1.0);
        if progress >= 1.0 {
            self.end_dissolve(window);
            return true;
        }
        let (gone, coming) = gains(progress);
        if let Some(out) = self.transitions.outgoing.as_ref().and_then(|o| o.loaded.player.as_ref()) {
            out.set_volume(self.volume * gone, self.muted);
        }
        if let Some(p) = &self.shown.player {
            p.set_volume(self.volume * coming, self.muted);
        }
        true
    }

    /// Whether autoplay should move on now, one dissolve (into the next
    /// entry) before the end of the entry on screen. Entries shorter than
    /// two dissolves play out.
    pub(super) fn dissolve_due(&self) -> bool {
        let Some(p) = &self.shown.player else { return false };
        let Some(secs) = self.upcoming().and_then(|ix| self.dissolve_into(ix)) else { return false };
        let secs = secs as f64;
        self.transitions.outgoing.is_none()
            && !self.shown.ended
            && !p.is_paused()
            && p.info.duration.is_some_and(|d| d >= 2.0 * secs && p.position() >= d - secs)
    }

    /// The pictures to draw, bottom first, each with its opacity: during a
    /// dissolve, the outgoing picture under the incoming one. With
    /// `covers`, cover art counts as a picture (the output windows show it
    /// full screen; the main window shows it beside the title).
    pub(in crate::ui) fn layers(&self, covers: bool) -> Vec<(Arc<RenderImage>, f32)> {
        let pick = |frame: &Option<Arc<RenderImage>>, cover: &Option<Arc<RenderImage>>| {
            frame.clone().or_else(|| if covers { cover.clone() } else { None })
        };
        let incoming = pick(&self.shown.frame, &self.shown.cover);
        let outgoing = self.transitions.outgoing.as_ref().and_then(|o| pick(&o.loaded.frame, &o.loaded.cover));
        match (outgoing, incoming, self.dissolve_progress()) {
            // Not started: the new entry's picture is not up yet.
            (Some(out), _, Some(p)) if p <= 0.0 => vec![(out, 1.0)],
            (Some(out), Some(inc), Some(p)) => vec![(out, 1.0), (inc, p)],
            (_, inc, _) => inc.into_iter().map(|i| (i, 1.0)).collect(),
        }
    }

    /// The layers for the sharing outputs (cover art counting as a
    /// picture), each marked when it may be transparent: an image or
    /// animation, or cover art. Video never is.
    pub(super) fn share_layers(&self) -> Vec<(Arc<RenderImage>, f32, bool)> {
        let pick = |l: &Loaded| match (&l.frame, &l.cover) {
            (Some(f), _) => Some((f.clone(), l.player.as_ref().is_some_and(|p| p.is_picture()))),
            (None, Some(c)) => Some((c.clone(), true)),
            (None, None) => None,
        };
        let incoming = pick(&self.shown);
        let outgoing = self.transitions.outgoing.as_ref().and_then(|o| pick(&o.loaded));
        match (outgoing, incoming, self.dissolve_progress()) {
            (Some((out, a)), _, Some(p)) if p <= 0.0 => vec![(out, 1.0, a)],
            (Some((out, oa)), Some((inc, ia)), Some(p)) => vec![(out, 1.0, oa), (inc, p, ia)],
            (_, inc, _) => inc.into_iter().map(|(i, a)| (i, 1.0, a)).collect(),
        }
    }

    /// Set how the entry on screen comes in: its own length (0 cuts),
    /// or `None` to follow the setting. Remembered, and saved in playlist
    /// files.
    pub(super) fn set_current_dissolve(&mut self, own: Option<f32>, cx: &mut Context<Self>) {
        if let Some(d) = self.tabs.current.and_then(|ix| self.playlist.entry_dissolve.get_mut(ix)) {
            *d = own;
            cx.notify();
        }
    }

    /// Lengthen or shorten the dissolve into the entry on screen.
    pub(super) fn step_current_dissolve(&mut self, by: i64, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.current else { return };
        let now = self.dissolve_into(ix).unwrap_or(self.transitions.secs);
        self.set_current_dissolve(Some(step_entry_dissolve(now, by)), cx);
    }

    /// Turn the dissolve on or off for entries without their own length.
    /// Remembered.
    pub(super) fn set_dissolve(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.transitions.on = on;
        if !on {
            self.end_dissolve(window);
        }
        cx.notify();
    }

    pub(super) fn set_dissolve_secs(&mut self, secs: f32, cx: &mut Context<Self>) {
        self.transitions.set_secs(secs);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_step_by_half_seconds_within_the_limits() {
        assert_eq!(step_dissolve(1.0, 1), 1.5);
        assert_eq!(step_dissolve(1.0, -1), 0.5);
        assert_eq!(step_dissolve(0.5, -1), 0.5);
        assert_eq!(step_dissolve(5.0, 1), 5.0);
        // A stored value off the grid lands back on it.
        assert_eq!(step_dissolve(1.3, 1), 2.0);
        assert_eq!((dissolve_label(1.0), dissolve_label(1.5)), ("1 s".to_string(), "1.5 s".to_string()));
    }

    #[test]
    fn an_entrys_own_length_steps_within_the_limits_but_keeps_a_longer_one() {
        assert_eq!(step_entry_dissolve(1.0, 1), 1.5);
        assert_eq!(step_entry_dissolve(0.5, -1), 0.5);
        assert_eq!(step_entry_dissolve(5.0, 1), 5.0);
        // A longer length from a file stays until stepped down.
        assert_eq!(step_entry_dissolve(8.0, 1), 8.0);
        assert_eq!(step_entry_dissolve(8.0, -1), 5.0);
    }

    #[test]
    fn an_entrys_own_length_comes_before_the_setting() {
        let mut t = Transitions::new(false, 9.0);
        assert_eq!(t.secs, MAX_DISSOLVE, "kept within the limits");
        assert_eq!((t.length_into(None), t.length_into(Some(0.5)), t.length_into(Some(0.0))), (None, Some(0.5), None));
        t.on = true;
        t.set_secs(1.0);
        assert_eq!((t.length_into(None), t.length_into(Some(0.0))), (Some(1.0), None), "0 still cuts");
        assert_eq!((t.progress(), t.start_volume(0.8)), (None, 0.8));
        t.fading_in = true;
        assert_eq!(t.start_volume(0.8), 0.0, "starts silent to fade in");
    }

    #[test]
    fn the_crossfade_keeps_the_loudness_steady() {
        assert_eq!(gains(0.0), (1.0, 0.0));
        let (a, b) = gains(1.0);
        assert!(a.abs() < 1e-6 && (b - 1.0).abs() < 1e-6);
        for p in [0.1, 0.25, 0.5, 0.9] {
            let (a, b) = gains(p);
            assert!((a * a + b * b - 1.0).abs() < 1e-5, "power at {p}");
        }
    }
}
