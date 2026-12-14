//! Outputs to other apps and over the network: Syphon (macOS), Spout
//! (Windows) and OMT.
//!
//! The UI hands the mixer what is on screen as layers ([`Scene`]); the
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
//! This layer depends on `media` for the bus only, and never on `ui`.

pub mod compose;
pub mod name;
pub mod omt;
pub mod video;
#[cfg(target_os = "macos")]
pub mod syphon;
#[cfg(windows)]
mod spout;

use std::collections::VecDeque;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::media::bus::{self, Sound};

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

/// What is on screen: its layers (bottom first), the remote's intensity
/// (0 is black), the video's frame rate, and when it was shown.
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
}

impl Feed {
    fn start(kind: Kind, mut sink: Box<dyn Sink>) -> Feed {
        let sound = sink.wants_sound();
        let demand = sink.picture_demand();
        // A few pictures' worth: enough to ride out a hiccup, little
        // enough that a slow output falls behind by no more than that.
        let (tx, rx) = sync_channel::<Item>(8);
        let thread = std::thread::Builder::new()
            .name(format!("output-{kind:?}").to_lowercase())
            .spawn(move || {
                while let Ok(item) = rx.recv() {
                    match item {
                        Item::Picture(p) => sink.picture(&p),
                        Item::Sound(s) => sink.sound(&s),
                    }
                }
            })
            .expect("starting an output thread");
        Feed { kind, tx: Some(tx), sound, demand, thread: Some(thread) }
    }

    /// Pass an item on, dropping it when the output is behind.
    fn send(&self, item: Item) {
        if let Some(tx) = &self.tx
            && let Err(TrySendError::Full(_)) = tx.try_send(item)
        {
            log::debug!("{:?} output is behind; dropped one", self.kind);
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
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

/// The mixer and the outputs it feeds.
pub struct Mixer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        let shared = Arc::new(Shared { state: Mutex::new(State { scene: None, canvas: SIZES[1], feeds: Vec::new(), stop: false }), wake: Condvar::new() });
        Mixer { shared, thread: None }
    }

    /// Whether any output is running.
    pub fn any(&self) -> bool {
        !self.shared.state.lock().unwrap().feeds.is_empty()
    }

    /// The outputs running.
    pub fn running(&self) -> Vec<Kind> {
        self.shared.state.lock().unwrap().feeds.iter().map(|f| f.kind).collect()
    }

    /// Start `sink` as the `kind` output, replacing any running.
    pub fn start(&mut self, kind: Kind, sink: Box<dyn Sink>) {
        self.stop(kind);
        let feed = Feed::start(kind, sink);
        {
            let mut st = self.shared.state.lock().unwrap();
            st.feeds.push(feed);
            bus::bus().set_on(st.feeds.iter().any(|f| f.sound));
        }
        self.ensure_thread();
        self.shared.wake.notify_all();
    }

    /// Stop the `kind` output.
    pub fn stop(&mut self, kind: Kind) {
        let gone: Vec<Feed> = {
            let mut st = self.shared.state.lock().unwrap();
            let (gone, kept) = std::mem::take(&mut st.feeds).into_iter().partition(|f| f.kind == kind);
            st.feeds = kept;
            if !st.feeds.iter().any(|f| f.sound) {
                bus::bus().set_on(false);
            }
            gone
        };
        // Joined outside the lock.
        drop(gone);
    }

    /// The canvas size outputs are composed at.
    pub fn canvas(&self) -> (u32, u32) {
        self.shared.state.lock().unwrap().canvas
    }

    pub fn set_canvas(&self, size: (u32, u32)) {
        let mut st = self.shared.state.lock().unwrap();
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
        let mut st = self.shared.state.lock().unwrap();
        if st.feeds.is_empty() {
            return;
        }
        st.scene = Some(scene);
        drop(st);
        self.shared.wake.notify_all();
    }

    fn ensure_thread(&mut self) {
        if self.thread.is_some() {
            return;
        }
        let shared = self.shared.clone();
        self.thread = Some(std::thread::Builder::new().name("output-mixer".into()).spawn(move || mix(&shared)).expect("starting the output mixer"));
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        let feeds = {
            let mut st = self.shared.state.lock().unwrap();
            st.stop = true;
            std::mem::take(&mut st.feeds)
        };
        self.shared.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        drop(feeds);
        bus::bus().set_on(false);
    }
}

/// The mixer thread: composes each new scene, holds pictures back by
/// [`DELAY`], takes the sound from the bus, and passes both on.
fn mix(shared: &Shared) {
    let mut held: VecDeque<Picture> = VecDeque::new();
    let mut last_canvas = (0, 0);
    let mut last_scene: Option<Scene> = None;
    let mut was_wanted = false;
    loop {
        let (scene, canvas) = {
            let st = shared.state.lock().unwrap();
            let (mut st, _) = shared.wake.wait_timeout_while(st, Duration::from_millis(10), |s| s.scene.is_none() && !s.stop).unwrap();
            if st.stop {
                return;
            }
            (st.scene.take(), st.canvas)
        };
        // A new canvas size composes the last scene again, as does an
        // output starting to want pictures after none did.
        let wanted = shared.state.lock().unwrap().feeds.iter().any(|f| (f.demand)());
        let refresh = canvas != last_canvas || (wanted && !was_wanted);
        was_wanted = wanted;
        let scene = scene.or_else(|| last_scene.clone().filter(|_| refresh));
        match scene {
            Some(scene) if wanted => {
                let composed = compose::compose(&scene.layers, scene.intensity, canvas);
                held.push_back(Picture { image: composed.image, alpha: composed.alpha, fps: scene.fps, at: scene.at });
                last_canvas = canvas;
                last_scene = Some(scene);
            }
            // Kept, unconverted, for when an output wants it.
            Some(scene) => last_scene = Some(scene),
            None => {}
        }
        let now = Instant::now();
        let st = shared.state.lock().unwrap();
        while held.front().is_some_and(|p| p.at + DELAY <= now) {
            let p = held.pop_front().unwrap();
            for f in &st.feeds {
                f.send(Item::Picture(p.clone()));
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
