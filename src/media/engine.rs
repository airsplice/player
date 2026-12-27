//! The playback engine as the app sees it.
//!
//! The app holds each open file as an [`Engine`] and hands the thread that
//! puts it on air a [`Source`] of its pictures. [`Player`] is the engine:
//! it reads the file, decodes it and plays its sound. The app's own logic
//! (the playlist, tabs, dissolves, what a remote's command does) needs
//! none of that to be tested, so in its tests an engine that plays nothing
//! and keeps the time it is told stands in (`fake`), opened through the
//! same [`Opener`] the app opens files with.

use std::path::Path;
use std::sync::Arc;

use super::player::{MediaInfo, Player, Taken, VideoFrame};
use super::upscale;

/// One open file, playing or cued. See [`Player`] for what each method
/// does there.
pub trait Engine: Send {
    fn info(&self) -> &MediaInfo;
    /// Tells this engine from every other open (see `Source::id`).
    fn id(&self) -> usize;
    /// Its pictures and sound level, for the thread that puts it on air.
    fn source(&self) -> Source;
    fn draw_upscale(&self) -> Arc<upscale::DrawUpscale>;
    fn is_picture(&self) -> bool;
    fn is_still(&self) -> bool;
    fn shows_picture(&self) -> bool;
    fn set_still_duration(&mut self, secs: Option<f64>);
    fn position(&self) -> f64;
    fn is_paused(&self) -> bool;
    fn set_paused(&mut self, paused: bool);
    fn seek(&mut self, secs: f64);
    fn set_volume(&self, volume: f32, muted: bool);
    fn set_background(&mut self, background: bool);
    fn set_output_limit(&self, width: u32, height: u32);
    fn set_upscaling(&self, on: bool);
    fn upscale_status(&self) -> upscale::Status;
    fn lost_frames(&self) -> u64;
    fn video_behind(&self) -> Option<f64>;
    fn seeks(&self) -> u64;
    fn settled(&self) -> bool;
    fn sound_lost(&self) -> bool;
    fn audio_dropouts(&self) -> u64;
    fn levels(&self) -> [f32; 2];
    /// The newest frame decoded, while it is off air.
    fn take_frame(&self) -> Option<VideoFrame>;
    fn error(&self) -> Option<String>;
    fn failed(&self) -> bool;
    fn is_finished(&self) -> bool;
    /// Make one of the engine's threads panic, where it has threads.
    #[cfg(test)]
    fn trip(&self, _thread: u8) {}
    /// The sound level as last set, if it has sound.
    #[cfg(test)]
    fn volume(&self) -> Option<f32>;
}

impl Engine for Player {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn id(&self) -> usize {
        Player::id(self)
    }
    fn source(&self) -> Source {
        Player::source(self)
    }
    fn draw_upscale(&self) -> Arc<upscale::DrawUpscale> {
        Player::draw_upscale(self)
    }
    fn is_picture(&self) -> bool {
        Player::is_picture(self)
    }
    fn is_still(&self) -> bool {
        Player::is_still(self)
    }
    fn shows_picture(&self) -> bool {
        Player::shows_picture(self)
    }
    fn set_still_duration(&mut self, secs: Option<f64>) {
        Player::set_still_duration(self, secs)
    }
    fn position(&self) -> f64 {
        Player::position(self)
    }
    fn is_paused(&self) -> bool {
        Player::is_paused(self)
    }
    fn set_paused(&mut self, paused: bool) {
        Player::set_paused(self, paused)
    }
    fn seek(&mut self, secs: f64) {
        Player::seek(self, secs)
    }
    fn set_volume(&self, volume: f32, muted: bool) {
        Player::set_volume(self, volume, muted)
    }
    fn set_background(&mut self, background: bool) {
        Player::set_background(self, background)
    }
    fn set_output_limit(&self, width: u32, height: u32) {
        Player::set_output_limit(self, width, height)
    }
    fn set_upscaling(&self, on: bool) {
        Player::set_upscaling(self, on)
    }
    fn upscale_status(&self) -> upscale::Status {
        Player::upscale_status(self)
    }
    fn lost_frames(&self) -> u64 {
        Player::lost_frames(self)
    }
    fn video_behind(&self) -> Option<f64> {
        Player::video_behind(self)
    }
    fn seeks(&self) -> u64 {
        Player::seeks(self)
    }
    fn settled(&self) -> bool {
        Player::settled(self)
    }
    fn sound_lost(&self) -> bool {
        Player::sound_lost(self)
    }
    fn audio_dropouts(&self) -> u64 {
        Player::audio_dropouts(self)
    }
    fn levels(&self) -> [f32; 2] {
        Player::levels(self)
    }
    fn take_frame(&self) -> Option<VideoFrame> {
        Player::take_frame(self)
    }
    fn error(&self) -> Option<String> {
        Player::error(self)
    }
    fn failed(&self) -> bool {
        Player::failed(self)
    }
    fn is_finished(&self) -> bool {
        Player::is_finished(self)
    }
    #[cfg(test)]
    fn trip(&self, thread: u8) {
        Player::trip(self, thread)
    }
    #[cfg(test)]
    fn volume(&self) -> Option<f32> {
        Player::volume(self)
    }
}

/// What a [`Source`] is made of: an engine's pictures, clock and sound
/// level, shared with the thread that puts it on air.
pub trait Frames: Send + Sync {
    /// The newest decoded frame due within `early` seconds, older ones
    /// dropped; failing one, while the clock runs, the next frame if it
    /// is due within `ahead`.
    fn take(&self, early: f64, ahead: f64) -> Taken;
    /// The clock's time, while it runs.
    fn running(&self) -> Option<f64>;
    fn set_volume(&self, volume: f32, muted: bool);
}

/// An engine's pictures and its sound level, for the thread that puts it
/// on air (see `crate::ui::presenter`) while the app keeps the engine
/// itself. Frames have one taker at a time: whoever holds the engine takes
/// them while it is off air, and the holder of this while it is on.
#[derive(Clone)]
pub struct Source(Arc<dyn Frames>);

impl Source {
    pub fn new(frames: Arc<dyn Frames>) -> Self {
        Source(frames)
    }

    /// Tells its engine from every other open, while either lives.
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as *const () as usize
    }

    /// As `Player::take_frame_due`, and while the clock runs a frame not
    /// yet due but due within `ahead` seconds is taken too, by itself and
    /// in its turn: its time says when it is to be shown.
    pub fn take(&self, early: f64, ahead: f64) -> Taken {
        self.0.take(early, ahead.max(early))
    }

    /// The clock's time, while it runs.
    pub fn running(&self) -> Option<f64> {
        self.0.running()
    }

    pub fn set_volume(&self, volume: f32, muted: bool) {
        self.0.set_volume(volume, muted)
    }
}

/// What opening a file takes, apart from where it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenOptions {
    /// The sound output device's stable id; `None` for the system's.
    pub audio: Option<String>,
    pub volume: f32,
    pub muted: bool,
    /// The largest size the picture is shown at.
    pub limit: Option<(u32, u32)>,
}

/// Opens a file as an engine. The app opens every file through one of
/// these, on whichever thread it likes: [`player`] in the app, an opener
/// of fakes in its tests.
pub type Opener = Arc<dyn Fn(&Path, &OpenOptions) -> anyhow::Result<Box<dyn Engine>> + Send + Sync>;

/// The opener the app uses: the file is opened as a [`Player`].
pub fn player() -> Opener {
    Arc::new(|path, o| Ok(Box::new(Player::open_sized(path, o.audio.as_deref(), o.volume, o.muted, o.limit)?) as Box<dyn Engine>))
}

#[cfg(test)]
pub(crate) mod fake {
    //! An engine that reads no file, starts no thread and has no sound
    //! device: it is whatever the test says the file is, and its clock
    //! moves only when the test moves it. So what the app does with an
    //! engine can be tested without a window, a fixture or a wait.

    // A kit for tests: not every part of it is used by one yet.
    #![allow(dead_code)]

    use std::collections::{HashMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::media::Picture;
    use crate::media::player::VideoInfo;

    /// What a fake file is: looked up by file name when it is opened.
    #[derive(Clone, Debug)]
    pub(crate) struct Film {
        /// Seconds; `None` for a still that shows until skipped.
        pub duration: Option<f64>,
        pub video: bool,
        pub still: bool,
        pub sound: bool,
    }

    impl Film {
        pub(crate) fn video(duration: f64) -> Film {
            Film { duration: Some(duration), video: true, still: false, sound: false }
        }
        pub(crate) fn music(duration: f64) -> Film {
            Film { duration: Some(duration), video: false, still: false, sound: true }
        }
        pub(crate) fn still() -> Film {
            Film { duration: None, video: true, still: true, sound: false }
        }
    }

    #[derive(Default)]
    struct State {
        position: f64,
        paused: bool,
        duration: Option<f64>,
        still: bool,
        volume: f32,
        muted: bool,
        background: bool,
        seeks: u64,
        generation: u64,
        frames: VecDeque<VideoFrame>,
        error: Option<String>,
        failed: bool,
        sound_lost: bool,
        limit: (u32, u32),
        upscaling: bool,
    }

    struct Core {
        state: Mutex<State>,
        video: bool,
    }

    impl Core {
        fn frame(st: &State) -> VideoFrame {
            VideoFrame { pts: st.position, generation: st.generation, width: 2, height: 2, picture: Picture::Bgra(vec![0; 16]) }
        }
    }

    impl Frames for Core {
        fn take(&self, _early: f64, _ahead: f64) -> Taken {
            let mut st = self.state.lock().unwrap();
            let frame = st.frames.pop_back();
            st.frames.clear();
            let now = (!st.paused).then_some(st.position);
            Taken { frame, made_by: None, missed_by: None, now, next: None }
        }
        fn running(&self) -> Option<f64> {
            let st = self.state.lock().unwrap();
            (!st.paused).then_some(st.position)
        }
        fn set_volume(&self, volume: f32, muted: bool) {
            let mut st = self.state.lock().unwrap();
            (st.volume, st.muted) = (volume, muted);
        }
    }

    /// The engine the app holds.
    pub(crate) struct Fake {
        info: MediaInfo,
        core: Arc<Core>,
        upscale: Arc<upscale::DrawUpscale>,
        /// Gone when the app closes the engine: see `Handle::is_open`.
        _open: Arc<()>,
    }

    /// The test's hold on a fake engine the app has opened, by which it
    /// plays the part of the file and of time.
    #[derive(Clone)]
    pub(crate) struct Handle {
        core: Arc<Core>,
        open: std::sync::Weak<()>,
        pub options: OpenOptions,
    }

    impl Handle {
        /// Move the clock on by `secs`, if it is running, and decode the
        /// frame for where it then is.
        pub(crate) fn advance(&self, secs: f64) {
            let mut st = self.core.state.lock().unwrap();
            if !st.paused {
                st.position += secs;
                if let Some(d) = st.duration {
                    st.position = st.position.min(d);
                }
            }
            if self.core.video && !st.still {
                let frame = Core::frame(&st);
                st.frames.push_back(frame);
            }
        }
        pub(crate) fn position(&self) -> f64 {
            self.core.state.lock().unwrap().position
        }
        pub(crate) fn is_paused(&self) -> bool {
            self.core.state.lock().unwrap().paused
        }
        /// The level last set, and whether muted.
        pub(crate) fn volume(&self) -> (f32, bool) {
            let st = self.core.state.lock().unwrap();
            (st.volume, st.muted)
        }
        pub(crate) fn is_background(&self) -> bool {
            self.core.state.lock().unwrap().background
        }
        pub(crate) fn seeks(&self) -> u64 {
            self.core.state.lock().unwrap().seeks
        }
        /// The largest size it was last told its picture is shown at.
        pub(crate) fn limit(&self) -> (u32, u32) {
            self.core.state.lock().unwrap().limit
        }
        pub(crate) fn upscaling(&self) -> bool {
            self.core.state.lock().unwrap().upscaling
        }
        /// Break off as a file that could not be read on does.
        pub(crate) fn fail(&self, why: &str) {
            let mut st = self.core.state.lock().unwrap();
            st.error = Some(why.to_string());
            st.failed = true;
        }
        pub(crate) fn lose_sound(&self, lost: bool) {
            self.core.state.lock().unwrap().sound_lost = lost;
        }
        /// Whether the app still holds the engine (it is not closed).
        pub(crate) fn is_open(&self) -> bool {
            self.open.strong_count() > 0
        }
    }

    impl Engine for Fake {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn id(&self) -> usize {
            self.source().id()
        }
        fn source(&self) -> Source {
            Source::new(self.core.clone())
        }
        fn draw_upscale(&self) -> Arc<upscale::DrawUpscale> {
            self.upscale.clone()
        }
        fn is_picture(&self) -> bool {
            self.core.state.lock().unwrap().still
        }
        fn is_still(&self) -> bool {
            self.core.state.lock().unwrap().still
        }
        fn shows_picture(&self) -> bool {
            self.core.video
        }
        fn set_still_duration(&mut self, secs: Option<f64>) {
            let mut st = self.core.state.lock().unwrap();
            if st.still {
                st.duration = secs.filter(|s| *s > 0.0);
                self.info.duration = st.duration;
            }
        }
        fn position(&self) -> f64 {
            self.core.state.lock().unwrap().position
        }
        fn is_paused(&self) -> bool {
            self.core.state.lock().unwrap().paused
        }
        fn set_paused(&mut self, paused: bool) {
            self.core.state.lock().unwrap().paused = paused;
        }
        fn seek(&mut self, secs: f64) {
            let mut st = self.core.state.lock().unwrap();
            st.position = secs.clamp(0.0, st.duration.unwrap_or(f64::MAX));
            st.seeks += 1;
            st.generation += 1;
            st.frames.clear();
            // The frame it is cued on, as the real engine decodes one.
            if self.core.video {
                let frame = Core::frame(&st);
                st.frames.push_back(frame);
            }
        }
        fn set_volume(&self, volume: f32, muted: bool) {
            self.core.set_volume(volume, muted)
        }
        fn set_background(&mut self, background: bool) {
            self.core.state.lock().unwrap().background = background;
        }
        fn set_output_limit(&self, width: u32, height: u32) {
            self.core.state.lock().unwrap().limit = (width, height);
        }
        fn set_upscaling(&self, on: bool) {
            self.core.state.lock().unwrap().upscaling = on;
        }
        fn upscale_status(&self) -> upscale::Status {
            upscale::Status::Off
        }
        fn lost_frames(&self) -> u64 {
            0
        }
        fn video_behind(&self) -> Option<f64> {
            None
        }
        fn seeks(&self) -> u64 {
            self.core.state.lock().unwrap().seeks
        }
        fn settled(&self) -> bool {
            true
        }
        fn sound_lost(&self) -> bool {
            self.core.state.lock().unwrap().sound_lost
        }
        fn audio_dropouts(&self) -> u64 {
            0
        }
        fn levels(&self) -> [f32; 2] {
            [0.0; 2]
        }
        fn take_frame(&self) -> Option<VideoFrame> {
            let mut st = self.core.state.lock().unwrap();
            let frame = st.frames.pop_back();
            st.frames.clear();
            frame
        }
        fn error(&self) -> Option<String> {
            self.core.state.lock().unwrap().error.clone()
        }
        fn failed(&self) -> bool {
            self.core.state.lock().unwrap().failed
        }
        fn volume(&self) -> Option<f32> {
            Some(self.core.state.lock().unwrap().volume)
        }
        fn is_finished(&self) -> bool {
            let st = self.core.state.lock().unwrap();
            st.failed || st.duration.is_some_and(|d| st.position >= d - 1e-6)
        }
    }

    /// The files there are and every engine opened on them. Its
    /// [`opener`](Studio::opener) is what a test gives the app.
    #[derive(Clone, Default)]
    pub(crate) struct Studio {
        films: Arc<Mutex<HashMap<String, Film>>>,
        opened: Arc<Mutex<Vec<(PathBuf, Handle)>>>,
    }

    impl Studio {
        /// A file called `name` (in any folder) is `film`. A name not
        /// given cannot be opened.
        pub(crate) fn film(&self, name: &str, film: Film) -> PathBuf {
            self.films.lock().unwrap().insert(name.to_string(), film);
            PathBuf::from("/fake").join(name)
        }

        pub(crate) fn opener(&self) -> Opener {
            let studio = self.clone();
            Arc::new(move |path: &Path, options: &OpenOptions| studio.open(path, options))
        }

        fn open(&self, path: &Path, options: &OpenOptions) -> anyhow::Result<Box<dyn Engine>> {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let Some(film) = self.films.lock().unwrap().get(&name).cloned() else { anyhow::bail!("no such file") };
            let title = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let info = MediaInfo {
                path: path.to_path_buf(),
                title,
                duration: film.duration,
                video: film.video.then_some(VideoInfo { codec: "fake", decoder: "fake", width: 2, height: 2 }),
                audio: film.sound.then_some(crate::media::player::AudioInfo { codec: "fake".into(), sample_rate: 48_000, channels: 2, output_rate: 48_000 }),
                ..Default::default()
            };
            let state = State { duration: film.duration, still: film.still, volume: options.volume, muted: options.muted, limit: options.limit.unwrap_or_default(), ..Default::default() };
            let core = Arc::new(Core { state: Mutex::new(state), video: film.video });
            // The frame it is cued on.
            if film.video {
                let mut st = core.state.lock().unwrap();
                let frame = Core::frame(&st);
                st.frames.push_back(frame);
            }
            let open = Arc::new(());
            self.opened.lock().unwrap().push((path.to_path_buf(), Handle { core: core.clone(), open: Arc::downgrade(&open), options: options.clone() }));
            Ok(Box::new(Fake { info, core, upscale: Arc::new(upscale::DrawUpscale::default()), _open: open }))
        }

        /// Every engine opened so far, in order, with its path.
        pub(crate) fn opened(&self) -> Vec<(PathBuf, Handle)> {
            self.opened.lock().unwrap().clone()
        }

        /// The engine last opened on the file called `name`.
        pub(crate) fn last(&self, name: &str) -> Option<Handle> {
            self.opened.lock().unwrap().iter().rev().find(|(p, _)| p.file_name().is_some_and(|n| n == name)).map(|(_, h)| h.clone())
        }

        /// Move every open engine's clock on by `secs`.
        pub(crate) fn advance(&self, secs: f64) {
            for (_, handle) in self.opened.lock().unwrap().iter() {
                handle.advance(secs);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The fake is opened through the opener the app opens files
        /// with, and plays by the test's clock alone.
        #[test]
        fn a_fake_engine_plays_by_the_tests_clock() {
            let studio = Studio::default();
            let path = studio.film("a.mp4", Film::video(2.0));
            let open = studio.opener();
            let mut engine = open(&path, &OpenOptions { volume: 0.5, limit: Some((640, 360)), ..Default::default() }).unwrap();
            assert!(open(Path::new("/fake/missing.mp4"), &OpenOptions::default()).is_err(), "a file the studio does not have");
            let handle = studio.last("a.mp4").unwrap();
            assert_eq!((engine.info().title.as_str(), engine.info().duration), ("a", Some(2.0)));
            assert_eq!((handle.volume(), handle.limit()), ((0.5, false), (640, 360)));
            assert!(engine.take_frame().is_some(), "cued on its first frame");
            // Paused, time does not pass for it.
            engine.set_paused(true);
            studio.advance(1.0);
            assert_eq!(engine.position(), 0.0);
            engine.set_paused(false);
            studio.advance(1.5);
            assert_eq!((engine.position(), engine.is_finished()), (1.5, false));
            // On air its frames come through the source, with the clock's time.
            let source = engine.source();
            assert_eq!(source.id(), engine.id());
            let taken = source.take(0.0, 0.0);
            assert_eq!((taken.frame.map(|f| f.pts), taken.now), (Some(1.5), Some(1.5)));
            studio.advance(1.0);
            assert!(engine.is_finished() && engine.position() == 2.0, "it stops at its end");
            engine.seek(0.5);
            assert_eq!((handle.position(), handle.seeks(), engine.is_finished()), (0.5, 1, false));
            handle.fail("the disk went away");
            assert!(engine.failed() && engine.is_finished() && engine.error().as_deref() == Some("the disk went away"));
            assert!(handle.is_open());
            drop(engine);
            assert!(!handle.is_open(), "closed when the app lets it go");
        }
    }
}
