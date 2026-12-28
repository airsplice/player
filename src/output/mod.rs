//! Outputs to other apps and over the network: Syphon (macOS), Spout
//! (Windows) and OMT.
//!
//! The presenter's thread hands the mixer what is on air as layers
//! ([`Scene`]), each stamped with the time it is due; the
//! mixer thread composes them onto a canvas of the size the settings say
//! ([`compose`], or [`video`] when all of them are video), takes the
//! sound being played from the bus ([`crate::media::bus`]), and passes
//! both to every output switched on.
//! Each output ([`Sink`]) runs on a thread of its own behind a short
//! queue, so one that is slow (a busy network) drops its own pictures and
//! holds up nothing else.
//!
//! Sound is taken a little behind real time, once every stream playing has
//! added its part, and pictures are held back by the same amount, so the
//! two leave in step.
//!
//! Stopping an output does not wait for it to close: that is done on a
//! setup thread (see `Setup`).
//!
//! This layer depends on `media` for the bus only, and never on `ui`.

pub mod compose;
pub mod name;
pub mod omt;
pub mod video;
#[cfg(target_os = "macos")]
pub mod syphon;
#[cfg(windows)]
mod spout;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::media::bus::{self, Sound};
use crate::media::held;

/// How far behind real time sound is taken, and pictures held.
pub const DELAY: Duration = Duration::from_millis(80);

/// The canvas sizes the settings offer.
pub const SIZES: [(u32, u32); 3] = [(1280, 720), (1920, 1080), (3840, 2160)];

/// A picture's pixels: BGRA, rows packed.
pub trait Pixels: Send + Sync {
    fn size(&self) -> (u32, u32);
    fn bgra(&self) -> &[u8];
    /// The picture as video planes, when that is how it is held: an
    /// output that sends such planes takes them as they are, and the
    /// mixer composes them without making BGRA first.
    fn planes(&self) -> Option<Planes<'_>> {
        None
    }
}

/// Video as 8-bit planes in BT.709 limited range, opaque: luma, a byte
/// per pixel with rows packed, and its colour.
#[derive(Clone, Copy)]
pub struct Planes<'a> {
    pub y: &'a [u8],
    pub chroma: Chroma<'a>,
}

/// A picture's colour planes.
#[derive(Clone, Copy)]
pub enum Chroma<'a> {
    /// 4:2:0 as decoders leave it: a Cb, Cr pair for each 2x2 block, rows
    /// packed (half the width and half the height, each rounded up).
    Pairs(&'a [u8]),
    /// 4:2:2: Cb and Cr each at half the width, which must be even.
    Halves { cb: &'a [u8], cr: &'a [u8] },
}

/// One picture on screen and its opacity (below 1 while it dissolves in).
#[derive(Clone)]
pub struct Layer {
    pub image: Arc<dyn Pixels>,
    pub opacity: f32,
    /// It is an image or animation, which may be transparent (video never
    /// is, so its alpha is not even looked at).
    pub may_have_alpha: bool,
}

/// What is on air: its layers (bottom first), the remote's intensity
/// (0 is black), the video's frame rate, and when it is due to be seen
/// (a video frame's own time, which may be a little ahead of now).
#[derive(Clone)]
pub struct Scene {
    pub layers: Vec<Layer>,
    pub intensity: f32,
    pub fps: f64,
    pub at: Instant,
}

/// A composed picture for the outputs, shown at `at`.
#[derive(Clone)]
pub struct Picture {
    pub image: Arc<dyn Pixels>,
    /// It has transparency, to send where the output carries it.
    pub alpha: bool,
    pub fps: f64,
    pub at: Instant,
}

/// An output. Its methods run on its own thread.
/// Asked by the mixer, from its thread, whether an output wants pictures
/// now; when none does, nothing is composed.
pub type Demand = Arc<dyn Fn() -> bool + Send + Sync>;

pub trait Sink: Send {
    fn picture(&mut self, picture: &Picture);
    /// Whether it wants pictures now. Always, unless it can tell no one
    /// is taking them (OMT with no receiver asking for video).
    fn picture_demand(&self) -> Demand {
        Arc::new(|| true)
    }
    /// Sound to go with the pictures; outputs that carry none ignore it.
    fn sound(&mut self, _sound: &Sound) {}
    /// Whether it carries sound (so the bus is switched on for it).
    fn wants_sound(&self) -> bool {
        false
    }
}

/// The outputs there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Syphon,
    Spout,
    Omt,
}

impl Kind {
    /// The ones this platform has, in the order the settings list them.
    pub fn available() -> Vec<Kind> {
        let mut kinds = Vec::new();
        if cfg!(target_os = "macos") {
            kinds.push(Kind::Syphon);
        }
        if cfg!(target_os = "windows") {
            kinds.push(Kind::Spout);
        }
        kinds.push(Kind::Omt);
        kinds
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Syphon => "Syphon",
            Kind::Spout => "Spout",
            Kind::Omt => "OMT",
        }
    }
}

/// The name outputs are listed under in other apps (with a number when
/// several players share; see `name`).
pub const NAME: &str = "Airsplice Player";

/// Start the `kind` output. The error says why it could not start, for
/// the settings to show.
pub fn open(kind: Kind, name: &str) -> anyhow::Result<Box<dyn Sink>> {
    match kind {
        #[cfg(target_os = "macos")]
        Kind::Syphon => Ok(Box::new(syphon::Syphon::start(name)?)),
        Kind::Omt => Ok(Box::new(omt::Omt::start(name)?)),
        #[cfg(windows)]
        Kind::Spout => Ok(Box::new(spout::SpoutSink(airsplice_spout::Spout::start(name)?))),
        _ => anyhow::bail!("Not available yet"),
    }
}

enum Item {
    Picture(Picture),
    Sound(Arc<Sound>),
}

/// An output running on its thread.
struct Feed {
    kind: Kind,
    tx: Option<SyncSender<Item>>,
    sound: bool,
    demand: Demand,
    thread: Option<JoinHandle<()>>,
    /// A picture the output had no room for: see `picture`.
    waiting: Option<Picture>,
    /// The output's thread died of a panic: see `Mixer::died`.
    dead: Arc<AtomicBool>,
}

/// Held by the mixer's thread and each output's for as long as it runs:
/// if the thread dies of a panic, the flag says so, for `Mixer::died` to
/// find and the window to show. Without it the pictures would stop
/// leaving and nothing would say why.
struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::Release);
        }
    }
}

impl Feed {
    fn start(kind: Kind, mut sink: Box<dyn Sink>) -> Feed {
        let sound = sink.wants_sound();
        let demand = sink.picture_demand();
        // A few pictures' worth: enough to ride out a hiccup, little
        // enough that a slow output falls behind by no more than that.
        let (tx, rx) = sync_channel::<Item>(8);
        let dead = Arc::new(AtomicBool::new(false));
        let watch = Watch(dead.clone());
        let thread = std::thread::Builder::new()
            .name(format!("output-{kind:?}").to_lowercase())
            .spawn(move || {
                let _watch = watch;
                while let Ok(item) = rx.recv() {
                    match item {
                        Item::Picture(p) => sink.picture(&p),
                        Item::Sound(s) => sink.sound(&s),
                    }
                }
            })
            .expect("starting an output thread");
        Feed { kind, tx: Some(tx), sound, demand, thread: Some(thread), waiting: None, dead }
    }

    /// Pass sound on, dropping it when the output is behind.
    fn send(&self, item: Item) {
        if let Some(tx) = &self.tx
            && let Err(TrySendError::Full(_)) = tx.try_send(item)
        {
            log::debug!("{:?} output is behind; dropped one", self.kind);
        }
    }

    /// Pass a picture on. When the output is behind it waits here for
    /// room, in place of any that waited before it: an output that is
    /// behind misses pictures, but never the last one, which may be all
    /// there is for a long while (a still's only picture).
    fn picture(&mut self, p: Picture) {
        if self.waiting.replace(p).is_some() {
            log::debug!("{:?} output is behind; dropped one", self.kind);
        }
        self.pass_on();
    }

    /// Pass on the picture waiting for room, if there is room now.
    fn pass_on(&mut self) {
        let (Some(tx), Some(p)) = (&self.tx, self.waiting.take()) else { return };
        if let Err(TrySendError::Full(Item::Picture(p))) = tx.try_send(Item::Picture(p)) {
            self.waiting = Some(p);
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // Closing the queue ends the thread once it has drained.
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct State {
    scene: Option<Scene>,
    canvas: (u32, u32),
    feeds: Vec<Feed>,
    stop: bool,
    /// Counts each output's starts and stops, so one opened in its turn
    /// (see `Setup`) is not started after it was stopped again.
    asked: HashMap<Kind, u64>,
    /// Makes the mixer's thread panic.
    #[cfg(test)]
    trip: bool,
}

/// What opens an output's sink, on whichever thread starts it.
pub type Open = Box<dyn FnOnce() -> anyhow::Result<Box<dyn Sink>> + Send>;

enum Job {
    /// Outputs that were stopped, to be closed.
    Close(Vec<Feed>),
    /// An output to open and start, if it is still asked for: the count of
    /// `State::asked` when it was.
    Open(Kind, u64, Open),
}

/// Closing an output can take a while (OMT says goodbye on the network
/// and waits to be heard, over a second), so it is done on a thread of
/// its own, and whoever stopped it (the window) does not wait. An output
/// started while one is still closing waits its turn there too, so the
/// old one has let go of its name and port before the new one takes
/// them.
#[derive(Default)]
struct Setup {
    jobs: VecDeque<Job>,
    /// Jobs waiting or being done.
    busy: usize,
    /// How each output opened since last asked went: why it did not, or
    /// `None` if it did.
    opened: Vec<(Kind, Option<String>)>,
    quit: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// Outputs started so far: a change means a new one is waiting for
    /// the picture.
    starts: AtomicU64,
    setup: Mutex<Setup>,
    setup_wake: Condvar,
    threads: Mutex<Threads>,
    /// The mixer's thread died of a panic: see `Mixer::died`.
    mixer_died: Arc<AtomicBool>,
}

#[derive(Default)]
struct Threads {
    mixer: Option<JoinHandle<()>>,
    setup: Option<JoinHandle<()>>,
}

/// The mixer and the outputs it feeds.
pub struct Mixer {
    shared: Arc<Shared>,
}

/// Where scenes are handed to the mixer, for whichever thread decides
/// what is on air.
#[derive(Clone)]
pub struct Shower(Arc<Shared>);

impl Shower {
    /// Hand the mixer what is on air. Call it when that changes.
    pub fn show(&self, scene: Scene) {
        let mut st = held(&self.0.state);
        if st.feeds.is_empty() {
            return;
        }
        st.scene = Some(scene);
        drop(st);
        self.0.wake.notify_all();
    }

    /// Whether any output is running.
    pub fn any(&self) -> bool {
        !held(&self.0.state).feeds.is_empty()
    }

    /// Outputs started so far. One that starts has seen nothing yet, so
    /// when this changes the scene is handed over again.
    pub fn starts(&self) -> u64 {
        self.0.starts.load(Ordering::Relaxed)
    }
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    /// Take the `kind` output out, so nothing more goes to it. What is
    /// returned still has to be closed.
    fn take(&self, kind: Kind) -> Vec<Feed> {
        let mut st = held(&self.state);
        let (gone, kept) = std::mem::take(&mut st.feeds).into_iter().partition(|f| f.kind == kind);
        st.feeds = kept;
        if !st.feeds.iter().any(|f| f.sound) {
            bus::bus().set_on(false);
        }
        gone
    }

    /// Start `sink` as the `kind` output if `asked` is still the latest
    /// asked of it (`None`: whatever was). Any it replaces is returned, to
    /// be closed.
    fn add(self: &Arc<Self>, kind: Kind, sink: Box<dyn Sink>, asked: Option<u64>) -> Vec<Feed> {
        if asked.is_some_and(|n| held(&self.state).asked.get(&kind) != Some(&n)) {
            // Stopped, or started again, while this one waited its turn.
            drop(sink);
            return Vec::new();
        }
        let gone = self.take(kind);
        let feed = Feed::start(kind, sink);
        {
            let mut st = held(&self.state);
            st.feeds.push(feed);
            bus::bus().set_on(st.feeds.iter().any(|f| f.sound));
        }
        self.starts.fetch_add(1, Ordering::Relaxed);
        let mut threads = held(&self.threads);
        if threads.mixer.is_none() {
            let shared = self.clone();
            threads.mixer = Some(std::thread::Builder::new().name("output-mixer".into()).spawn(move || mix(&shared)).expect("starting the output mixer"));
        }
        drop(threads);
        self.wake.notify_all();
        gone
    }

    /// Give the setup thread a job, starting the thread if need be.
    fn later(self: &Arc<Self>, job: Job) {
        let mut setup = held(&self.setup);
        setup.jobs.push_back(job);
        setup.busy += 1;
        drop(setup);
        let mut threads = held(&self.threads);
        if threads.setup.is_none() {
            let shared = self.clone();
            threads.setup = Some(std::thread::Builder::new().name("output-setup".into()).spawn(move || set_up(&shared)).expect("starting the output setup thread"));
        }
        drop(threads);
        self.setup_wake.notify_all();
    }

    /// Count one more start or stop asked of `kind`.
    fn ask(&self, kind: Kind) -> u64 {
        let mut st = held(&self.state);
        let n = st.asked.entry(kind).or_insert(0);
        *n += 1;
        *n
    }
}

impl Mixer {
    pub fn new() -> Self {
        let state = State { scene: None, canvas: SIZES[1], feeds: Vec::new(), stop: false, asked: HashMap::new(), #[cfg(test)] trip: false };
        let shared = Shared { state: Mutex::new(state), wake: Condvar::new(), starts: AtomicU64::new(0), setup: Mutex::default(), setup_wake: Condvar::new(), threads: Mutex::default(), mixer_died: Arc::default() };
        Mixer { shared: Arc::new(shared) }
    }

    /// Where another thread hands over scenes.
    pub fn shower(&self) -> Shower {
        Shower(self.shared.clone())
    }

    /// Whether any output is running.
    pub fn any(&self) -> bool {
        !held(&self.shared.state).feeds.is_empty()
    }

    /// The outputs running.
    pub fn running(&self) -> Vec<Kind> {
        held(&self.shared.state).feeds.iter().map(|f| f.kind).collect()
    }

    /// Start `sink` as the `kind` output, replacing any running.
    pub fn start(&mut self, kind: Kind, sink: Box<dyn Sink>) {
        self.shared.ask(kind);
        let gone = self.shared.add(kind, sink, None);
        self.close(gone);
    }

    /// Open and start the `kind` output, on the setup thread: opening
    /// one can take a while (Syphon waits for its server to be up, OMT
    /// binds a port and announces itself), and whoever switched it on (the
    /// window) does not wait. It takes its turn behind outputs still
    /// closing. How it went is in `opened` once it has been done.
    pub fn open(&mut self, kind: Kind, open: Open) {
        let asked = self.shared.ask(kind);
        self.shared.later(Job::Open(kind, asked, open));
    }

    /// How each output opened since this was last asked went: why it
    /// could not start, or `None` if it did.
    pub fn opened(&self) -> Vec<(Kind, Option<String>)> {
        std::mem::take(&mut held(&self.shared.setup).opened)
    }

    /// Stop the `kind` output: nothing more goes to it from now, and it
    /// is closed on the setup thread, which this does not wait for.
    pub fn stop(&mut self, kind: Kind) {
        self.shared.ask(kind);
        let gone = self.shared.take(kind);
        self.close(gone);
    }

    /// The outputs that stopped since this was last asked because a
    /// thread died of a panic, and why: the one output whose own thread
    /// died, or every output if the mixer's did. They are taken out and
    /// closed; switching one on again starts it afresh (and the mixer's
    /// thread with it).
    pub fn died(&mut self) -> Vec<(Kind, String)> {
        let mut said = Vec::new();
        let mut gone = Vec::new();
        if self.shared.mixer_died.swap(false, Ordering::AcqRel) {
            log::error!("the output mixer thread died");
            let feeds = std::mem::take(&mut held(&self.shared.state).feeds);
            bus::bus().set_on(false);
            said.extend(feeds.iter().map(|f| (f.kind, "the mixer thread failed".to_string())));
            gone.extend(feeds);
            // It has ended, or is about to: the next output started
            // starts another.
            let mixer = held(&self.shared.threads).mixer.take();
            if let Some(t) = mixer {
                let _ = t.join();
            }
        }
        let dead: Vec<Kind> = held(&self.shared.state).feeds.iter().filter(|f| f.dead.load(Ordering::Acquire)).map(|f| f.kind).collect();
        for kind in dead {
            log::error!("the {} output's thread died", kind.label());
            said.push((kind, "its thread failed".to_string()));
            gone.extend(self.shared.take(kind));
        }
        self.close(gone);
        said
    }

    /// Make the mixer's thread panic.
    #[cfg(test)]
    pub(crate) fn trip(&self) {
        held(&self.shared.state).trip = true;
        self.shared.wake.notify_all();
    }

    fn close(&self, gone: Vec<Feed>) {
        if !gone.is_empty() {
            self.shared.later(Job::Close(gone));
        }
    }

    /// The canvas size outputs are composed at.
    pub fn canvas(&self) -> (u32, u32) {
        held(&self.shared.state).canvas
    }

    pub fn set_canvas(&self, size: (u32, u32)) {
        let mut st = held(&self.shared.state);
        st.canvas = size;
        // Compose what is up again at the new size.
        if st.scene.is_none() {
            return;
        }
        drop(st);
        self.shared.wake.notify_all();
    }

    /// Hand the mixer what is on screen now. Call it when that changes.
    pub fn show(&self, scene: Scene) {
        self.shower().show(scene);
    }

    /// Wait until every output stopped has closed, and every one waiting
    /// to start has.
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        let setup = held(&self.shared.setup);
        drop(self.shared.setup_wake.wait_while(setup, |s| s.busy > 0).unwrap_or_else(std::sync::PoisonError::into_inner));
    }
}

/// Open the `kind` output and start it, on the setup thread, noting how
/// it went. Any output it replaces is returned, to be closed.
fn open_now(shared: &Arc<Shared>, kind: Kind, asked: u64, open: Open) -> Vec<Feed> {
    // Stopped, or asked for again, while it waited its turn: not opened.
    if held(&shared.state).asked.get(&kind) != Some(&asked) {
        return Vec::new();
    }
    let (gone, problem) = match open() {
        Ok(sink) => (shared.add(kind, sink, Some(asked)), None),
        Err(e) => (Vec::new(), Some(format!("{e:#}"))),
    };
    held(&shared.setup).opened.push((kind, problem));
    gone
}

/// The setup thread: closes outputs that were stopped, and opens those
/// that had to wait for that, in the order asked.
fn set_up(shared: &Arc<Shared>) {
    loop {
        let (job, quitting) = {
            let setup = held(&shared.setup);
            let mut setup = shared.setup_wake.wait_while(setup, |s| s.jobs.is_empty() && !s.quit).unwrap_or_else(std::sync::PoisonError::into_inner);
            match setup.jobs.pop_front() {
                Some(job) => (job, setup.quit),
                None => return,
            }
        };
        match job {
            // Joins the output's thread, which closes its sink.
            Job::Close(feeds) => drop(feeds),
            Job::Open(kind, asked, open) if !quitting => drop(open_now(shared, kind, asked, open)),
            Job::Open(..) => {}
        }
        held(&shared.setup).busy -= 1;
        shared.setup_wake.notify_all();
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        let feeds = {
            let mut st = held(&self.shared.state);
            st.stop = true;
            std::mem::take(&mut st.feeds)
        };
        self.shared.wake.notify_all();
        held(&self.shared.setup).quit = true;
        self.shared.setup_wake.notify_all();
        let threads = std::mem::take(&mut *held(&self.shared.threads));
        if let Some(t) = threads.mixer {
            let _ = t.join();
        }
        // Quitting waits for every output to close, so each says goodbye.
        drop(feeds);
        if let Some(t) = threads.setup {
            let _ = t.join();
        }
        bus::bus().set_on(false);
    }
}

/// The mixer thread: composes each new scene, holds pictures back by
/// [`DELAY`], takes the sound from the bus, and passes both on.
fn mix(shared: &Shared) {
    // First, so it is dropped last: the locks are free again by then.
    let _watch = Watch(shared.mixer_died.clone());
    let mut waiting: VecDeque<Picture> = VecDeque::new();
    let mut last_canvas = (0, 0);
    let mut last_scene: Option<Scene> = None;
    let mut was_wanted = false;
    loop {
        let (scene, canvas) = {
            let st = held(&shared.state);
            let (mut st, _) = shared.wake.wait_timeout_while(st, Duration::from_millis(10), |s| s.scene.is_none() && !s.stop).unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.stop {
                return;
            }
            #[cfg(test)]
            if st.trip {
                st.trip = false;
                panic!("tripped by a test");
            }
            (st.scene.take(), st.canvas)
        };
        // A new canvas size composes the last scene again, as does an
        // output starting to want pictures after none did.
        let wanted = held(&shared.state).feeds.iter().any(|f| (f.demand)());
        let refresh = canvas != last_canvas || (wanted && !was_wanted);
        was_wanted = wanted;
        let scene = scene.or_else(|| last_scene.clone().filter(|_| refresh));
        match scene {
            Some(scene) if wanted => {
                let composed = compose::compose(&scene.layers, scene.intensity, canvas);
                waiting.push_back(Picture { image: composed.image, alpha: composed.alpha, fps: scene.fps, at: scene.at });
                last_canvas = canvas;
                last_scene = Some(scene);
            }
            // Kept, unconverted, for when an output wants it.
            Some(scene) => last_scene = Some(scene),
            None => {}
        }
        let now = Instant::now();
        let mut st = held(&shared.state);
        for f in &mut st.feeds {
            f.pass_on();
        }
        while waiting.front().is_some_and(|p| p.at + DELAY <= now) {
            let p = waiting.pop_front().unwrap();
            for f in &mut st.feeds {
                f.picture(p.clone());
            }
        }
        if st.feeds.iter().any(|f| f.sound)
            && let Some(sound) = bus::bus().take(now - DELAY).filter(|s| !s.samples.is_empty())
        {
            let sound = Arc::new(sound);
            for f in st.feeds.iter().filter(|f| f.sound) {
                f.send(Item::Sound(sound.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An output that records what it was given.
    struct Recorder(Arc<Mutex<Vec<(u32, u32)>>>);

    impl Sink for Recorder {
        fn picture(&mut self, p: &Picture) {
            self.0.lock().unwrap().push(p.image.size());
        }
    }

    /// An output that panics at its first picture.
    struct Faulty;

    impl Sink for Faulty {
        fn picture(&mut self, _: &Picture) {
            panic!("tripped by a test");
        }
    }

    /// Wait, within bounds, for the mixer to say what died.
    fn died(outputs: &mut Mixer) -> Vec<(Kind, String)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let died = outputs.died();
            if !died.is_empty() || Instant::now() >= deadline {
                return died;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn an_output_whose_thread_dies_is_reported_and_taken_out() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Mixer::new();
        outputs.set_canvas((64, 36));
        outputs.start(Kind::Omt, Box::new(Faulty));
        outputs.start(Kind::Syphon, Box::new(Recorder(got.clone())));
        assert!(outputs.died().is_empty());
        outputs.show(Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: Instant::now() });
        assert_eq!(died(&mut outputs), vec![(Kind::Omt, "its thread failed".to_string())]);
        assert_eq!(outputs.running(), vec![Kind::Syphon], "the other output carries on");
        assert!(outputs.died().is_empty(), "said once");
        // And still gets pictures.
        let before = got.lock().unwrap().len();
        outputs.show(Scene { layers: Vec::new(), intensity: 0.5, fps: 30.0, at: Instant::now() });
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().len() == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(got.lock().unwrap().len() > before);
    }

    #[test]
    fn a_mixer_thread_that_dies_is_reported_and_outputs_can_start_again() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Mixer::new();
        outputs.set_canvas((64, 36));
        outputs.start(Kind::Omt, Box::new(Recorder(got.clone())));
        outputs.trip();
        assert_eq!(died(&mut outputs), vec![(Kind::Omt, "the mixer thread failed".to_string())]);
        // None of this panics on the lock the dead thread held.
        assert!(!outputs.any() && outputs.running().is_empty());
        outputs.show(Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: Instant::now() });
        // Switched on again, it runs on a new mixer thread.
        outputs.start(Kind::Omt, Box::new(Recorder(got.clone())));
        outputs.show(Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: Instant::now() });
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!got.lock().unwrap().is_empty(), "no picture after the mixer was started again");
        assert!(outputs.died().is_empty());
    }

    #[test]
    fn scenes_reach_each_output_composed_and_held_back() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Mixer::new();
        outputs.show(Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: Instant::now() });
        outputs.start(Kind::Omt, Box::new(Recorder(got.clone())));
        outputs.set_canvas((64, 36));
        let shown = Instant::now();
        outputs.show(Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: shown });
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(shown.elapsed() >= DELAY, "held back to go with the sound");
        assert_eq!(got.lock().unwrap()[0], (64, 36), "composed at the canvas size");
        assert_eq!(outputs.running(), vec![Kind::Omt]);
        outputs.stop(Kind::Omt);
        assert!(!outputs.any());
    }

    /// An output that takes a while over each picture, and notes when
    /// each was due.
    struct Behind(Arc<Mutex<Vec<Instant>>>);

    impl Sink for Behind {
        fn picture(&mut self, p: &Picture) {
            std::thread::sleep(Duration::from_millis(40));
            self.0.lock().unwrap().push(p.at);
        }
    }

    #[test]
    fn an_output_that_is_behind_still_gets_the_last_picture() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Mixer::new();
        outputs.start(Kind::Omt, Box::new(Behind(got.clone())));
        outputs.set_canvas((64, 36));
        // Far more pictures than it can take, then nothing: a film that
        // cuts to a still.
        let mut last = Instant::now();
        for i in 0..120 {
            last = Instant::now();
            outputs.show(Scene { layers: Vec::new(), intensity: 1.0 - i as f32 / 200.0, fps: 30.0, at: last });
            std::thread::sleep(Duration::from_millis(4));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().last() != Some(&last) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let got = got.lock().unwrap();
        assert!(got.len() < 120, "it did fall behind: {} of 120", got.len());
        assert_eq!(got.last(), Some(&last), "the last picture is the one it ends on");
        assert!(got.windows(2).all(|w| w[0] < w[1]), "in order");
    }

    /// An output whose sink takes a while to close, as OMT's does.
    struct Slow(Arc<Mutex<Vec<&'static str>>>, &'static str);

    impl Sink for Slow {
        fn picture(&mut self, _: &Picture) {}
    }

    impl Drop for Slow {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(300));
            self.0.lock().unwrap().push(self.1);
        }
    }

    #[test]
    fn stopping_an_output_does_not_wait_for_it_to_close() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Mixer::new();
        outputs.start(Kind::Omt, Box::new(Slow(log.clone(), "first closed")));
        let asked = Instant::now();
        outputs.stop(Kind::Omt);
        assert!(!outputs.any(), "nothing goes to it from the moment it is stopped");
        // Started again at once (a new name): it waits for the old one to
        // close, and whoever asked does not.
        let opened = log.clone();
        outputs.open(Kind::Omt, Box::new(move || {
            opened.lock().unwrap().push("second opened");
            Ok(Box::new(Slow(opened.clone(), "second closed")) as Box<dyn Sink>)
        }));
        assert!(asked.elapsed() < Duration::from_millis(200), "stopping and starting took {:?}", asked.elapsed());
        assert!(!outputs.any() && outputs.opened().is_empty(), "still closing the first");
        outputs.settle();
        assert_eq!(*log.lock().unwrap(), ["first closed", "second opened"], "the old one let go before the new one started");
        assert_eq!((outputs.running(), outputs.opened()), (vec![Kind::Omt], vec![(Kind::Omt, None)]));

        // One stopped again while it waits its turn is never started.
        outputs.stop(Kind::Omt);
        outputs.open(Kind::Omt, Box::new(|| panic!("opened after it was switched off")));
        outputs.stop(Kind::Omt);
        outputs.settle();
        assert!(!outputs.any());
        // One that cannot open says why, once it has been tried.
        outputs.open(Kind::Omt, Box::new(|| anyhow::bail!("Port in use")));
        outputs.settle();
        assert_eq!(outputs.opened(), vec![(Kind::Omt, Some("Port in use".into()))]);
    }

    /// Opening an output can take a while. Whoever asks for it (the
    /// window's thread) does not wait, even with nothing closing.
    #[test]
    fn starting_an_output_does_not_wait_for_it_to_open() {
        let mut outputs = Mixer::new();
        let asked = Instant::now();
        outputs.open(Kind::Omt, Box::new(|| {
            std::thread::sleep(Duration::from_millis(300));
            Ok(Box::new(Slow(Arc::default(), "closed")) as Box<dyn Sink>)
        }));
        assert!(asked.elapsed() < Duration::from_millis(200), "asking took {:?}", asked.elapsed());
        assert!(!outputs.any() && outputs.opened().is_empty(), "not open yet");
        outputs.settle();
        assert_eq!((outputs.running(), outputs.opened()), (vec![Kind::Omt], vec![(Kind::Omt, None)]));
    }

    /// Records pictures, and wants them only while `wanted` is set.
    struct Choosy(Arc<Mutex<Vec<(u32, u32)>>>, Arc<std::sync::atomic::AtomicBool>);

    impl Sink for Choosy {
        fn picture(&mut self, p: &Picture) {
            self.0.lock().unwrap().push(p.image.size());
        }
        fn picture_demand(&self) -> Demand {
            let wanted = self.1.clone();
            Arc::new(move || wanted.load(std::sync::atomic::Ordering::Relaxed))
        }
    }

    #[test]
    fn nothing_is_composed_until_an_output_wants_pictures() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let wanted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut outputs = Mixer::new();
        outputs.start(Kind::Omt, Box::new(Choosy(got.clone(), wanted.clone())));
        outputs.set_canvas((64, 36));
        outputs.show(Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: Instant::now() });
        // Past the hold-back, nothing has come: no one wanted it.
        let quiet = Instant::now() + DELAY * 3;
        while Instant::now() < quiet {
            assert!(got.lock().unwrap().is_empty(), "composed with no one wanting pictures");
            std::thread::yield_now();
        }
        // Once wanted, the scene on screen is composed and sent.
        wanted.store(true, std::sync::atomic::Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(got.lock().unwrap().first(), Some(&(64, 36)), "the last scene, once wanted");
    }
}
