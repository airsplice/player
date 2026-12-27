//! What is on air, kept in time by a thread of its own and not by the window.
//!
//! The window owns the players and everything that changes them. What goes
//! to the outputs must not wait for it, though: a slow draw, a file dialog
//! or a file being opened would freeze the picture on the network while its
//! sound carried on. So the window hands over what is on air whenever that
//! changes ([`Presenter::publish`]): the file playing, the one it is
//! dissolving from, the levels. From then on the presenter's thread takes
//! each decoded frame as the file's own clock says its time is coming,
//! hands the mixer the scene stamped with the moment it is due
//! ([`crate::output::Scene`]), starts a file's clock once its first frame
//! is decoded, and moves a dissolve on: the picture's opacity and the
//! equal-power crossfade of the two files' sound.
//!
//! The window shows what was chosen here. It asks for the frame that suits
//! each refresh of its display ([`Presenter::pull`]) from the few latest
//! taken, so the two never compete for the decoded frames, and a window
//! that stops asking holds nothing up. Frames are taken a little ahead of
//! their time ([`AHEAD`]) so that the one a refresh wants is already
//! there; the mixer holds each until it is due.
//!
//! This is the only place frames of a file on air are taken. Files that
//! are not on air (background tabs, the entry preloaded) are paused, and
//! the window picks up the frame each is cued on itself.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::media::upscale::DrawUpscale;
use crate::media::{EARLY, Source, held};
use crate::output::{Layer, Scene, Shower};
use crate::ui::frame::Frame;

/// How far ahead of its time a frame is taken while the clock runs, in
/// seconds: further than the window ever asks (its cut-off moves within
/// half a refresh of `EARLY`), with time to spare for this thread to wake.
pub const AHEAD: f64 = 0.024;
/// How long a frame whose time has passed is kept for the window, in
/// seconds: its cut-off can trail the clock by half a refresh.
const BEHIND: f64 = 0.03;
/// The most frames kept for the window.
const KEPT: usize = 8;
/// How long the dissolve waits for the new entry's first picture (a large
/// image can take a moment) before it starts anyway.
const WAIT_FOR_PICTURE: Duration = Duration::from_secs(1);
/// How often a dissolve's picture moves on when no new frame comes (two
/// stills, say): with frames coming it moves on with each of them.
const FADE_STEP: Duration = Duration::from_millis(16);
/// How long after a frame the dissolve still counts on another coming.
const FRAMES_COMING: Duration = Duration::from_millis(50);
/// The time between frames taken after their time, in seconds, when the
/// film does not say (see `Deck::rest`), and the least and most it is.
const OVERDUE_GAP: f64 = 1.0 / 60.0;
const OVERDUE_GAPS: (f64, f64) = (1.0 / 120.0, 1.0 / 20.0);
/// Frames closer together than this, in seconds, are at the same time.
const SAME_TIME: f64 = 0.002;
/// The longest the window may ask this thread to wait while it changes
/// what is on air: its changes take microseconds, and a window that stalls
/// in the middle of one must not hold the outputs.
const HOLD: Duration = Duration::from_millis(50);

/// A file on air, as the window hands it over.
pub struct Entry {
    pub source: Source,
    pub upscale: Arc<DrawUpscale>,
    /// The picture the window has for it now (a tab that was cued).
    pub frame: Option<Frame>,
    /// Its cover art, which the outputs show when it has no picture.
    pub cover: Option<Frame>,
    /// An image or animation, which may be transparent.
    pub alpha: bool,
    /// Whether it has pictures to take at all (music has none).
    pub shows_picture: bool,
}

/// What the window hands over: everything that decides what the outputs
/// show and how loud each file is during a dissolve.
pub struct OnAir {
    pub incoming: Option<Entry>,
    /// The file being dissolved away from, the dissolve's length in
    /// seconds, and when it was asked for (which tells one dissolve from
    /// the next).
    pub outgoing: Option<(Entry, f32, Instant)>,
    /// Picture level, 0 (black) to 1.
    pub intensity: f32,
    pub volume: f32,
    pub muted: bool,
}

/// What [`Presenter::pull`] found for the window.
#[derive(Default)]
pub struct Pulled {
    /// A newer frame to show, and the seek generation it was decoded for.
    pub frame: Option<(Frame, u64)>,
    /// How long before the window's cut-off that frame was due, in
    /// seconds, and how long after it the next one is: see `Pacing`.
    pub made_by: Option<f64>,
    pub missed_by: Option<f64>,
}

/// A frame taken, kept a moment for the window.
struct Shown {
    /// Counts the frames taken from this file.
    n: u64,
    pts: f64,
    generation: u64,
    frame: Frame,
    /// Shown whatever the clock says: taken while it was not running (the
    /// first frame after a seek, a paused scrub).
    forced: bool,
}

struct Deck {
    source: Source,
    upscale: Arc<DrawUpscale>,
    cover: Option<Frame>,
    alpha: bool,
    shows_picture: bool,
    /// The newest frame taken: what the outputs show.
    on_air: Option<Frame>,
    /// The latest frames taken, oldest first, for the window to choose
    /// from.
    ring: VecDeque<Shown>,
    count: u64,
    /// The last of them the window took.
    seen: u64,
    /// The time of the next frame decoded but not yet taken.
    next: Option<f64>,
    /// After a frame more than a frame overdue: when the next may be
    /// taken. A frame on time is taken ahead and never waits for this,
    /// nor does the newest one due after a stall. One this late has
    /// others behind it that are due as well (a clock that ran on, a
    /// decoder catching up): they are taken no faster than the film runs,
    /// the newest that is due each time, and not every one as fast as it
    /// is decoded, which is more than the outputs can send.
    rest: Option<Instant>,
    /// The time from one of the film's frames to the next, in seconds.
    spacing: Option<f64>,
}

impl Deck {
    fn new(e: Entry) -> Deck {
        Deck { source: e.source, upscale: e.upscale, cover: e.cover, alpha: e.alpha, shows_picture: e.shows_picture, on_air: e.frame, ring: VecDeque::new(), count: 0, seen: 0, next: None, rest: None, spacing: None }
    }

    /// Take the frame whose time is coming, if one is decoded. When it is
    /// due, if one was taken, and how long to wait before asking again, in
    /// seconds.
    fn poll(&mut self, now: Instant) -> (Option<Instant>, f64) {
        if !self.shows_picture {
            return (None, 0.03);
        }
        if let Some(until) = self.rest.filter(|until| now < *until) {
            return (None, until.duration_since(now).as_secs_f64().clamp(0.0005, 0.004));
        }
        let taken = self.source.take(EARLY, AHEAD);
        self.next = taken.next;
        let mut due = None;
        if let Some(f) = taken.frame {
            // Seconds until its time, when the running clock chose it.
            let ahead = taken.now.map(|clock| f.pts - clock).filter(|a| *a <= AHEAD + 0.001);
            due = Some(now + Duration::from_secs_f64(ahead.unwrap_or(0.0).max(0.0)));
            // How far apart the film's frames are: the least seen between
            // one and the next decoded (frames passed over do not count).
            let apart = taken.next.map(|next| next - f.pts).filter(|a| *a > SAME_TIME);
            self.spacing = [self.spacing, apart].into_iter().flatten().reduce(f64::min);
            let gap = self.spacing.map_or(OVERDUE_GAP, |a| a.clamp(OVERDUE_GAPS.0, OVERDUE_GAPS.1));
            let overdue = taken.now.is_some_and(|clock| clock - f.pts > gap);
            self.rest = overdue.then(|| now + Duration::from_secs_f64(gap));
            if self.ring.back().is_some_and(|b| b.generation != f.generation) {
                self.ring.clear();
            }
            let frame = Frame::new(f.width, f.height, f.picture, Some(self.upscale.clone()));
            self.count += 1;
            self.ring.push_back(Shown { n: self.count, pts: f.pts, generation: f.generation, frame: frame.clone(), forced: ahead.is_none() });
            self.on_air = Some(frame);
        }
        // Keep what the window may still ask for: while the clock runs,
        // the newest frame whose time passed a while ago and all after it;
        // otherwise the newest alone.
        match taken.now {
            Some(clock) => {
                while self.ring.len() > 1 && (self.ring[1].pts <= clock - BEHIND || self.ring.len() > KEPT) {
                    self.ring.pop_front();
                }
            }
            None => {
                while self.ring.len() > 1 {
                    self.ring.pop_front();
                }
            }
        }
        let wait = match (taken.now, taken.next) {
            // Another may be due already.
            _ if due.is_some() => 0.0005,
            // Until the next one's time is near.
            (Some(clock), Some(next)) => (next - clock - AHEAD).clamp(0.0005, 0.004),
            (Some(_), None) => 0.003,
            // Paused, or waiting for the first frame to start the clock.
            (None, _) => 0.005,
        };
        (due, wait)
    }

    /// The picture the outputs show for it, and whether it may be
    /// transparent: its frame, or failing one its cover art.
    fn picture(&self) -> Option<(Frame, bool)> {
        self.on_air.clone().map(|f| (f, self.alpha)).or_else(|| self.cover.clone().map(|c| (c, true)))
    }

    fn pull(&mut self, early: f64) -> Pulled {
        let clock = self.source.running();
        let cutoff = clock.map(|c| c + early);
        let chosen = match cutoff {
            Some(cutoff) => self.ring.iter().rev().find(|s| s.forced || s.pts <= cutoff),
            None => self.ring.back(),
        }
        .filter(|s| s.n > self.seen);
        // Only frames chosen by the running clock say anything about how
        // the clock and the display line up.
        let made_by = chosen.filter(|s| !s.forced).zip(cutoff).map(|(s, cutoff)| cutoff - s.pts);
        let missed_by = cutoff.and_then(|cutoff| self.ring.iter().filter(|s| !s.forced).map(|s| s.pts).chain(self.next).find(|pts| *pts > cutoff).map(|pts| pts - cutoff));
        let frame = chosen.map(|s| (s.n, s.frame.clone(), s.generation));
        if let Some((n, ..)) = frame {
            self.seen = n;
        }
        Pulled { frame: frame.map(|(_, f, g)| (f, g)), made_by, missed_by }
    }
}

struct Fade {
    secs: f32,
    /// When the window asked for it.
    since: Instant,
    /// When it began: once the new entry had a picture to fade to.
    started: Option<Instant>,
    /// Complete: the new entry plays alone at full volume.
    done: bool,
    /// How far the picture last handed over had got, and when.
    shown: f32,
    stepped: Instant,
}

impl Fade {
    fn progress(&self, now: Instant) -> f32 {
        self.started.map_or(0.0, |t| (now.saturating_duration_since(t).as_secs_f32() / self.secs).min(1.0))
    }
}

/// Sound levels (outgoing, incoming) at `progress`: an equal-power
/// crossfade, so the overall loudness holds steady through it.
fn gains(progress: f32) -> (f32, f32) {
    let angle = progress.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

struct State {
    /// When a frame was last taken from a file on air.
    framed: Option<Instant>,
    incoming: Option<Deck>,
    outgoing: Option<Deck>,
    fade: Option<Fade>,
    intensity: f32,
    volume: f32,
    muted: bool,
    /// The window is changing what is on air: nothing is taken until it
    /// publishes, or this long has passed.
    held: Option<Instant>,
    stop: bool,
    /// What was last handed to the mixer: each layer's picture and
    /// opacity, and the intensity.
    last: Option<(Vec<(usize, u32)>, u32)>,
    /// The mixer's count of outputs started when that was handed over.
    starts: u64,
    /// When the last scene was due, and the average time between scenes,
    /// in seconds.
    last_at: Option<Instant>,
    interval: f64,
    /// Every frame taken: whose, its time, when it was taken and when it
    /// was due.
    #[cfg(test)]
    log: Vec<(usize, f64, Instant, Instant)>,
    /// Makes the thread panic.
    #[cfg(test)]
    trip: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    mixer: Shower,
    /// The thread died of a panic: see `Presenter::failed`.
    dead: AtomicBool,
}

/// Held by the presenter's thread for as long as it runs: if it dies of
/// a panic, `Presenter::failed` says so. Without it the picture would
/// stop, in the window and on the outputs, and nothing would say why.
struct Watch<'a>(&'a Shared);

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            log::error!("the presenter thread died");
            self.0.dead.store(true, Ordering::Release);
        }
    }
}

/// What is on air and the thread that keeps it in time.
pub struct Presenter {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Presenter {
    /// Scenes go to `mixer`.
    pub fn new(mixer: Shower) -> Self {
        let state = State {
            framed: None,
            incoming: None,
            outgoing: None,
            fade: None,
            intensity: 1.0,
            volume: 1.0,
            muted: false,
            held: None,
            stop: false,
            last: None,
            starts: 0,
            last_at: None,
            interval: 1.0 / 30.0,
            #[cfg(test)]
            log: Vec::new(),
            #[cfg(test)]
            trip: false,
        };
        Presenter { shared: Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new(), mixer, dead: AtomicBool::new(false) }), thread: None }
    }

    /// The window is about to change what is on air in several steps
    /// (moving a file to a background tab, say): take nothing until it
    /// publishes, so no frame is taken from a file as it leaves.
    pub fn hold(&self) {
        held(&self.shared.state).held = Some(Instant::now());
    }

    /// Hand over what is on air. A file already on air stays as it is,
    /// with the frames taken from it, whichever place it is in now.
    pub fn publish(&mut self, on_air: OnAir) {
        let mut st = held(&self.shared.state);
        st.held = None;
        let mut old: Vec<Deck> = st.incoming.take().into_iter().chain(st.outgoing.take()).collect();
        let mut deck = |e: Entry| match old.iter().position(|d| d.source.id() == e.source.id()) {
            Some(at) => {
                let mut deck = old.swap_remove(at);
                (deck.cover, deck.alpha, deck.shows_picture) = (e.cover, e.alpha, e.shows_picture);
                deck
            }
            None => Deck::new(e),
        };
        st.incoming = on_air.incoming.map(&mut deck);
        let was_fading = st.fade.as_ref().is_some_and(|f| !f.done);
        let fade = st.fade.take();
        if let Some((entry, secs, since)) = on_air.outgoing {
            st.outgoing = Some(deck(entry));
            st.fade = Some(match fade {
                Some(fade) if fade.since == since => Fade { secs, ..fade },
                _ => Fade { secs, since, started: None, done: false, shown: 0.0, stepped: since },
            });
        }
        (st.intensity, st.volume, st.muted) = (on_air.intensity, on_air.volume, on_air.muted);
        // A dissolve the window ended (a pause, a tab switch): nothing set
        // here while it ran may outlast it.
        if was_fading
            && st.fade.is_none()
            && let Some(deck) = &st.incoming
        {
            deck.source.set_volume(st.volume, st.muted);
        }
        let any = st.incoming.is_some() || st.outgoing.is_some();
        drop(st);
        if any && self.thread.is_none() {
            let shared = self.shared.clone();
            self.thread = Some(std::thread::Builder::new().name("presenter".into()).spawn(move || run(&shared)).expect("starting the presenter"));
        }
        self.shared.wake.notify_all();
    }

    /// The frame of the file `id` (`Player::id`) for the window to show
    /// now, if it is newer than the one it has: the newest taken that is
    /// due within `early` seconds, or, with the clock stopped, the newest.
    pub fn pull(&self, id: usize, early: f64) -> Pulled {
        let mut st = held(&self.shared.state);
        let st = &mut *st;
        match st.incoming.iter_mut().chain(st.outgoing.iter_mut()).find(|d| d.source.id() == id) {
            Some(deck) => deck.pull(early),
            None => Pulled::default(),
        }
    }

    /// When the dissolve asked for at `since` began; `None` while it
    /// waits for the new entry's first picture.
    pub fn fade_started(&self, since: Instant) -> Option<Instant> {
        held(&self.shared.state).fade.as_ref().filter(|f| f.since == since).and_then(|f| f.started)
    }

    /// Whether the presenter's thread died of a panic. No frame is taken
    /// from then on, by the window or the outputs, so the window says so
    /// and holds playback. The other calls here stay safe to make.
    pub fn failed(&self) -> bool {
        self.shared.dead.load(Ordering::Acquire)
    }

    /// Make the presenter's thread panic at its next step.
    #[cfg(test)]
    pub fn trip(&self) {
        held(&self.shared.state).trip = true;
        self.shared.wake.notify_all();
    }

    /// Every frame taken so far: whose, its time, when it was taken and
    /// when it was due.
    #[cfg(test)]
    pub fn log(&self) -> Vec<(usize, f64, Instant, Instant)> {
        held(&self.shared.state).log.clone()
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        held(&self.shared.state).stop = true;
        self.shared.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The presenter's thread.
fn run(shared: &Shared) {
    // First, so it is dropped last: the lock is free again by then.
    let _watch = Watch(shared);
    let mut st = held(&shared.state);
    loop {
        if st.stop {
            return;
        }
        #[cfg(test)]
        if st.trip {
            panic!("tripped by a test");
        }
        let now = Instant::now();
        let wait = match st.held {
            Some(since) if now.saturating_duration_since(since) < HOLD => Some(Duration::from_millis(1)),
            _ => {
                st.held = None;
                st.step(now, &shared.mixer)
            }
        };
        st = match wait {
            // Slept through with the state free, and by the thread's own
            // timer: a condition variable's wait is too coarse on some
            // systems to pace frames by.
            Some(wait) => {
                drop(st);
                std::thread::sleep(wait);
                held(&shared.state)
            }
            // Nothing on air: until something is.
            None => shared.wake.wait_timeout(st, Duration::from_millis(250)).unwrap_or_else(std::sync::PoisonError::into_inner).0,
        };
    }
}

impl State {
    /// Move what is on air on to `now`: take the frames whose time is
    /// coming, step the dissolve, and hand the mixer the scene if it
    /// changed. How long to wait before the next step; `None` with
    /// nothing on air.
    fn step(&mut self, now: Instant, mixer: &Shower) -> Option<Duration> {
        if self.incoming.is_none() && self.outgoing.is_none() {
            self.show(now, None, mixer);
            return None;
        }
        let fading = self.fade.as_ref().is_some_and(|f| !f.done);
        let mut due: Option<Instant> = None;
        let mut wait = 0.03f64;
        for deck in self.outgoing.iter_mut().filter(|_| fading).chain(self.incoming.iter_mut()) {
            let (at, again) = deck.poll(now);
            #[cfg(test)]
            if let (Some(at), Some(shown)) = (at, deck.ring.back()) {
                self.log.push((deck.source.id(), shown.pts, now, at));
            }
            due = due.max(at);
            wait = wait.min(again);
        }
        if due.is_some() {
            self.framed = Some(now);
        }
        if let Some(fade) = self.fade.as_mut().filter(|f| !f.done) {
            let ready = self.incoming.as_ref().is_none_or(|d| d.on_air.is_some() || !d.shows_picture);
            if fade.started.is_none() && (ready || now.saturating_duration_since(fade.since) >= WAIT_FOR_PICTURE) {
                fade.started = Some(now);
            }
            let progress = fade.progress(now);
            let (gone, coming) = if progress >= 1.0 { (0.0, 1.0) } else { gains(progress) };
            fade.done = progress >= 1.0;
            if let Some(deck) = &self.outgoing {
                deck.source.set_volume(self.volume * gone, self.muted);
            }
            if let Some(deck) = &self.incoming {
                deck.source.set_volume(self.volume * coming, self.muted);
            }
            // The picture moves on with each new frame, and otherwise at
            // a steady step.
            let frames_coming = self.framed.is_some_and(|t| now.saturating_duration_since(t) < FRAMES_COMING);
            if due.is_some() || fade.done || (!frames_coming && now.saturating_duration_since(fade.stepped) >= FADE_STEP) {
                (fade.shown, fade.stepped) = (progress, now);
            }
            wait = wait.min(FADE_STEP.as_secs_f64());
        }
        self.show(now, due, mixer);
        Some(Duration::from_secs_f64(wait))
    }

    /// Hand the mixer what is on air, when it has changed: due at `due`
    /// when a frame was just taken, else now.
    fn show(&mut self, now: Instant, due: Option<Instant>, mixer: &Shower) {
        if !mixer.any() {
            self.last = None;
            return;
        }
        // An output that has just started has seen nothing yet.
        let starts = mixer.starts();
        if starts != self.starts {
            self.starts = starts;
            self.last = None;
        }
        let incoming = self.incoming.as_ref().and_then(Deck::picture);
        let fade = self.fade.as_ref().filter(|f| !f.done);
        let outgoing = fade.and(self.outgoing.as_ref()).and_then(Deck::picture);
        let layers: Vec<(Frame, f32, bool)> = match (outgoing, incoming, fade.map(|f| f.shown)) {
            // Not started: the new entry's picture is not up yet.
            (Some((out, a)), _, Some(p)) if p <= 0.0 => vec![(out, 1.0, a)],
            (Some((out, oa)), Some((inc, ia)), Some(p)) => vec![(out, 1.0, oa), (inc, p, ia)],
            (_, inc, _) => inc.into_iter().map(|(i, a)| (i, 1.0, a)).collect(),
        };
        let key = (layers.iter().map(|(l, o, _)| (l.id(), (o * 1000.0) as u32)).collect::<Vec<_>>(), (self.intensity * 1000.0) as u32);
        if self.last.as_ref() == Some(&key) {
            return;
        }
        self.last = Some(key);
        // Never before the scene before it: the outputs' times only move
        // forward.
        let at = due.unwrap_or(now).max(self.last_at.unwrap_or(now));
        // The frame rate, from how often the picture changes.
        if let Some(prev) = self.last_at.replace(at) {
            let secs = at.duration_since(prev).as_secs_f64().clamp(1.0 / 120.0, 1.0);
            self.interval = self.interval * 0.9 + secs * 0.1;
        }
        let layers = layers.iter().map(|(l, o, a)| Layer { image: l.pixels(), opacity: *o, may_have_alpha: *a }).collect();
        mixer.show(Scene { layers, intensity: self.intensity, fps: 1.0 / self.interval, at });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Player;
    use crate::output::{Kind, Mixer, Picture, Sink};

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
    }

    fn entry(player: &Player) -> Entry {
        Entry { source: player.source(), upscale: player.draw_upscale(), frame: None, cover: None, alpha: player.is_picture(), shows_picture: player.shows_picture() }
    }

    fn on_air(player: &Player) -> OnAir {
        OnAir { incoming: Some(entry(player)), outgoing: None, intensity: 1.0, volume: 1.0, muted: false }
    }

    /// An output that notes when each picture was due and when it came.
    struct Recorder(Arc<Mutex<Vec<(Instant, Instant)>>>);

    impl Sink for Recorder {
        fn picture(&mut self, p: &Picture) {
            self.0.lock().unwrap().push((p.at, Instant::now()));
        }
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

    /// No window here at all: nothing ticks, nothing draws, nothing asks
    /// for a frame. Every frame still goes to the mixer, in order, stamped
    /// with its own time, and reaches the output that long after.
    #[test]
    fn with_no_window_every_frame_goes_to_the_outputs_in_order_at_its_time() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut mixer = Mixer::new();
        mixer.set_canvas((64, 36));
        mixer.start(Kind::Omt, Box::new(Recorder(got.clone())));
        let mut presenter = Presenter::new(mixer.shower());
        // Video only, so no audio device is needed: its clock is the wall
        // clock, started by the presenter when the first frame is decoded.
        let player = Player::open(&fixture("video_only.mp4"), 0.0, true).unwrap();
        presenter.publish(on_air(&player));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !player.is_finished() || presenter.log().len() < 2 {
            assert!(Instant::now() < deadline, "the video did not play out with no window");
            std::thread::sleep(Duration::from_millis(20));
        }
        let log = presenter.log();
        assert!(log.len() >= 20, "only {} frames taken", log.len());
        assert_eq!(player.lost_frames(), 0, "frames passed over");
        // In order, none left out: the fixture's frames are evenly spaced.
        let steps: Vec<f64> = log.windows(2).map(|w| w[1].1 - w[0].1).collect();
        let frame = steps.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(frame > 0.0, "frames out of order: {steps:?}");
        assert!(steps.iter().all(|s| (s - frame).abs() < 0.002), "a frame was left out: {steps:?}");
        // Each stamped with its own time: the times due are spaced as the
        // frames are, whenever this thread got round to taking them.
        for w in log[1..].windows(2) {
            let (pts, due) = (w[1].1 - w[0].1, w[1].3.duration_since(w[0].3).as_secs_f64());
            assert!((due - pts).abs() < 0.008, "frames {pts:.4} s apart were due {due:.4} s apart");
        }
        // And taken before that time, not after it.
        assert!(log[1..].iter().all(|(_, _, taken, due)| taken <= due), "a frame was taken late");
        // The output got them held back by the mixer's delay from when
        // they were due, to leave with their sound.
        std::thread::sleep(crate::output::DELAY * 2);
        let got = got.lock().unwrap().clone();
        assert!(got.len() >= log.len() - 1, "{} pictures reached the output of {} frames", got.len(), log.len());
        assert!(got.windows(2).all(|w| w[0].0 <= w[1].0), "the outputs' times only move forward");
        assert!(got.iter().all(|(due, came)| *came >= *due + crate::output::DELAY), "sent before its time");
    }

    /// The thread dying is known, and the window's calls do not die of
    /// the lock it held.
    #[test]
    fn a_presenter_thread_that_dies_is_reported() {
        let mixer = Mixer::new();
        let mut presenter = Presenter::new(mixer.shower());
        let player = Player::open(&fixture("video_only.mp4"), 0.0, true).unwrap();
        presenter.publish(on_air(&player));
        assert!(!presenter.failed());
        presenter.trip();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !presenter.failed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(presenter.failed(), "the dead thread was not noticed");
        presenter.hold();
        presenter.publish(on_air(&player));
        let _ = presenter.pull(player.id(), EARLY);
        assert!(presenter.fade_started(Instant::now()).is_none());
    }

    /// The window takes its frames from those taken here, by its own
    /// cut-off, and never gets one twice or out of order.
    #[test]
    fn the_window_is_given_each_frame_once_in_order() {
        let mixer = Mixer::new();
        let mut presenter = Presenter::new(mixer.shower());
        let player = Player::open(&fixture("video_only.mp4"), 0.0, true).unwrap();
        presenter.publish(on_air(&player));
        let mut seen: Vec<usize> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !player.is_finished() {
            assert!(Instant::now() < deadline, "the video did not play out");
            if let Some((frame, _)) = presenter.pull(player.id(), EARLY).frame {
                assert!(!seen.contains(&frame.id()) || seen.last() != Some(&frame.id()), "given the same frame twice");
                seen.push(frame.id());
            }
            // A display refreshing at about 120 Hz.
            std::thread::sleep(Duration::from_millis(8));
        }
        assert!(seen.len() >= 20, "the window was given {} frames", seen.len());
        // A file that is not on air gives nothing.
        assert!(presenter.pull(0, EARLY).frame.is_none());
    }
}
