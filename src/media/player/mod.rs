//! The playback engine.
//!
//! Threads:
//! - demux: reads packets, decodes audio into the device queue, forwards
//!   video packets to the video thread.
//! - video: decodes video packets into a small PTS-ordered frame queue.
//! - audio device callback: drains the audio queue and advances the clock.
//!
//! Seeking is driven by a generation counter. The UI bumps it and resets the
//! clock immediately; every sample or frame carries the generation it was
//! decoded for and is dropped if stale. No thread ever has to acknowledge a
//! seek, so a seek can never deadlock against a full queue while paused.
//!
//! Decoded frames are taken from the queue as their time comes. A player
//! that is on air has them taken by the presenter's thread, through its
//! `Source`; one that is not (a background tab, the entry preloaded) by
//! whoever holds it. A take and a seek each run whole, never interleaved.
//!
//! This file holds the `Player` API and the state its threads share; each
//! thread and helper has its own file: `demux`, `audio_pipeline`,
//! `video_thread`, `stills` (pictures and GIFs), `seek` and `probe`.

mod audio_pipeline;
mod demux;
mod probe;
mod seek;
mod stills;
mod video_thread;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration as StdDuration;

use anyhow::{Context as _, Result, anyhow, bail};
use symphonia::core::formats::TrackType;
use symphonia::core::units::TimeBase;

use super::audio::{AudioOutput, Clock, Converter};
use super::held;
pub use super::video::Picture;
use super::picture::{self, Outline};
use super::upscale;
use super::video::{self, VideoDecoder};
use audio_pipeline::{AudioDec, AudioPipeline};
use demux::{Timestamps, VideoRoute, demux_thread};
use probe::{media_duration, open_format, read_metadata};
use video_thread::video_thread;

pub use probe::{Summary, decode_image, probe};

/// Decoded frames kept ahead of the clock.
const MAX_QUEUED_FRAMES: usize = 8;
/// Frames a background player keeps decoded ahead: enough to start at once
/// when brought forward, without holding a full queue (a 4K frame is 33 MB).
const BACKGROUND_QUEUED_FRAMES: usize = 1;
/// Video packets buffered between the demuxer and the video decoder.
const VIDEO_PACKET_QUEUE: usize = 96;
const NO_GENERATION: u64 = u64::MAX;
/// Pre-roll frames this far before a seek target count as "at" the target.
const PREROLL_TOLERANCE: f64 = 0.1;
/// Timestamps this close count as the same instant (container rounding).
const SAME_TIME: f64 = 0.002;
/// How far ahead of the clock a frame is taken, in seconds, unless the
/// caller says: about the time it takes to reach the screen.
pub const EARLY: f64 = 0.004;
/// Longest the clock waits for the first video frame after open or seek.
const MAX_PREROLL: StdDuration = StdDuration::from_millis(500);
/// The newest decoded frame trailing the clock by this much is a picture
/// visibly frozen, not one frame's jitter.
const FROZEN: f64 = 0.25;

#[derive(Clone, Debug, Default)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<f64>,
    pub audio: Option<AudioInfo>,
    pub video: Option<VideoInfo>,
    /// Set when the file has a video track we cannot decode.
    pub video_unsupported: Option<String>,
    /// Set when the file has audio but no output could be opened (none
    /// connected); video then plays without sound.
    pub audio_unavailable: Option<String>,
    pub cover: Option<Image>,
}

#[derive(Clone, Debug)]
pub struct AudioInfo {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub output_rate: u32,
}

#[derive(Clone, Debug)]
pub struct VideoInfo {
    pub codec: &'static str,
    /// The decoder in use, e.g. "VideoToolbox (hardware)".
    pub decoder: &'static str,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<Vec<u8>>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

/// What `Player::take_frame_due` found.
pub struct Taken {
    pub frame: Option<VideoFrame>,
    /// How long before the cut-off the frame taken was due, in seconds.
    pub made_by: Option<f64>,
    /// How long after the cut-off the next frame is due, if one is decoded.
    pub missed_by: Option<f64>,
    /// The clock's time at the take, while it runs: a frame taken is due
    /// its `pts` less this from now.
    pub now: Option<f64>,
    /// The time of the next frame decoded, if one is.
    pub next: Option<f64>,
}

pub struct VideoFrame {
    pub pts: f64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub picture: Picture,
}

struct Shared {
    generation: AtomicU64,
    seek_target: Mutex<f64>,
    frames: Mutex<VecDeque<VideoFrame>>,
    frames_cv: Condvar,
    demux_done: AtomicU64,
    video_done: AtomicU64,
    error: Mutex<Option<String>>,
    /// A decode error that the video recovers from: the time of the first
    /// frame decoded again, when the error stops applying. The decoder runs
    /// ahead of playback, so this is a time on the clock, not now.
    error_until: Mutex<Option<f64>>,
    /// `error` is one playback does not get over (the file could not be
    /// read to its end), so whoever plays it should not carry on as if it
    /// had simply ended.
    failed: AtomicBool,
    /// One of the player's threads died (a panic): nothing more will be
    /// decoded, so the player counts as finished, with `error` set.
    dead: AtomicBool,
    /// Makes a thread panic, for tests: 1 the demux thread, 2 video, 3 picture.
    #[cfg(test)]
    trip: std::sync::atomic::AtomicU8,
    stop: AtomicBool,
    /// Largest size video can be shown at, `width << 32 | height`; 0 = unknown.
    output_limit: AtomicU64,
    /// Decoded frames to keep queued ahead of the one on screen.
    max_frames: std::sync::atomic::AtomicUsize,
    /// Upscale frames on the GPU to the output limit (the settings switch).
    upscale: AtomicBool,
    upscale_status: Mutex<upscale::Status>,
    /// Upscaling where frames are drawn (see `upscale::DrawUpscale`), and
    /// whether the latest frame went that way.
    draw_upscale: Arc<upscale::DrawUpscale>,
    drawn_upscaling: AtomicBool,
    /// Video frames that were due on screen but never got there: left
    /// undecoded, decoded too late, or replaced before the UI took them.
    /// Only ever incremented when a frame is lost, so it costs nothing
    /// while playback keeps up.
    lost_frames: AtomicU64,
    /// The frame at the open or seek target has been shown. Until then the
    /// decoder is catching up from the keyframe before it, and frames it
    /// passes over are the seek's doing, not playback falling behind.
    settled: AtomicBool,
    /// What taking frames remembers from take to take. Held for the whole
    /// of a take and the whole of a seek, so that a take on one thread
    /// (what is on air) never sees half of a seek made on another (the
    /// window), and so never drops the frames decoded for it.
    take: Mutex<TakeState>,
}

struct TakeState {
    /// (generation, pts) of the last frame taken.
    last_shown: Option<(u64, f64)>,
    /// When the current pre-roll began (open or seek).
    preroll_since: std::time::Instant,
}

impl Shared {
    fn lose(&self, frames: usize) {
        if frames > 0 && self.settled.load(Ordering::Relaxed) {
            self.lost_frames.fetch_add(frames as u64, Ordering::Relaxed);
        }
    }
    /// Record a failure playback does not get over. The first one stays:
    /// what follows it is usually its consequence.
    fn fail(&self, why: String) {
        if !self.failed.swap(true, Ordering::AcqRel) {
            *held(&self.error) = Some(why);
            *held(&self.error_until) = None;
        }
    }
    /// A guard for one of the player's threads to hold for as long as it
    /// runs: if the thread dies of a panic, the player says so and counts
    /// as finished, instead of waiting for ever for frames or an end that
    /// will not come.
    fn watch(&self, thread: &'static str) -> Watch<'_> {
        Watch { shared: self, thread }
    }
    #[cfg(test)]
    fn trip(&self, thread: u8) {
        if self.trip.load(Ordering::Relaxed) == thread {
            panic!("tripped by a test");
        }
    }
    fn current(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// See `Shared::watch`.
struct Watch<'a> {
    shared: &'a Shared,
    thread: &'static str,
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        log::error!("the {} thread died", self.thread);
        self.shared.fail(format!("Playback stopped: the {} thread failed", self.thread));
        self.shared.dead.store(true, Ordering::Release);
        self.shared.frames_cv.notify_all();
    }
}

enum VideoMsg {
    Packet { generation: u64, pts: i64, data: Box<[u8]> },
    Reset { discard_before: i64 },
    EndOfStream { generation: u64 },
}

impl VideoMsg {
    /// Bytes of compressed video carried.
    fn size(&self) -> usize {
        match self {
            VideoMsg::Packet { data, .. } => data.len(),
            _ => 0,
        }
    }
}

pub struct Player {
    pub info: MediaInfo,
    shared: Arc<Shared>,
    clock: Arc<Clock>,
    audio: Option<AudioOutput>,
    paused: bool,
    /// Set when playing a still image or an animated GIF.
    picture: Option<Outline>,
    /// How long a still shows before it counts as finished; `None` keeps
    /// it up until the user moves on.
    still_secs: Option<f64>,
    /// Lets the video decoder work ahead, if it can: on while this player
    /// is the one on screen.
    read_ahead: Option<video::ReadAhead>,
}

impl Shared {
    fn new() -> Self {
        Shared {
            generation: AtomicU64::new(0),
            seek_target: Mutex::new(0.0),
            frames: Mutex::new(VecDeque::new()),
            frames_cv: Condvar::new(),
            demux_done: AtomicU64::new(NO_GENERATION),
            video_done: AtomicU64::new(NO_GENERATION),
            error: Mutex::new(None),
            error_until: Mutex::new(None),
            failed: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            #[cfg(test)]
            trip: std::sync::atomic::AtomicU8::new(0),
            stop: AtomicBool::new(false),
            output_limit: AtomicU64::new(0),
            max_frames: std::sync::atomic::AtomicUsize::new(MAX_QUEUED_FRAMES),
            upscale: AtomicBool::new(false),
            upscale_status: Mutex::new(upscale::Status::Off),
            draw_upscale: Default::default(),
            drawn_upscaling: AtomicBool::new(false),
            lost_frames: AtomicU64::new(0),
            settled: AtomicBool::new(false),
            take: Mutex::new(TakeState { last_shown: None, preroll_since: std::time::Instant::now() }),
        }
    }
}

impl Player {
    pub fn open(path: &Path, volume: f32, muted: bool) -> Result<Self> {
        Self::open_sized(path, None, volume, muted, None)
    }

    /// Open, knowing the largest size the picture is shown at (physical
    /// pixels): decoders that can produce smaller frames, and still images,
    /// start at that size instead of full size. Sound goes to the output
    /// device with stable id `audio_device`, or the system default.
    pub fn open_sized(path: &Path, audio_device: Option<&str>, volume: f32, muted: bool, limit: Option<(u32, u32)>) -> Result<Self> {
        let shared = Arc::new(Shared::new());
        if let Some((w, h)) = limit.filter(|(w, h)| *w > 0 && *h > 0) {
            shared.output_limit.store((w as u64) << 32 | h as u64, Ordering::Relaxed);
        }
        if picture::is_picture(path) {
            return Self::open_picture(path, shared);
        }
        let mut format = open_format(path)?;

        let mut info = MediaInfo {
            path: path.to_path_buf(),
            title: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            ..Default::default()
        };
        read_metadata(format.as_mut(), &mut info);

        let audio_track = format.default_track(TrackType::Audio).cloned();
        let mut video_track = format.default_track(TrackType::Video).cloned();

        // Video decoder first: an unsupported codec degrades to audio-only.
        let mut video_decoder: Option<Box<dyn VideoDecoder>> = None;
        if let Some(track) = &video_track {
            let params = track.codec_params.as_ref().and_then(|p| p.video());
            match params.map(video::make_decoder) {
                Some(Ok(dec)) => {
                    let p = params.expect("checked above");
                    info.video = Some(VideoInfo {
                        codec: video::codec_name(p.codec),
                        decoder: dec.name(),
                        width: p.width.unwrap_or(0) as u32,
                        height: p.height.unwrap_or(0) as u32,
                    });
                    video_decoder = Some(dec);
                }
                Some(Err(e)) => info.video_unsupported = Some(e.to_string()),
                None => info.video_unsupported = Some("video track has no codec parameters".into()),
            }
        }
        if video_decoder.is_none() {
            video_track = None;
        }

        let mut audio_out = None;
        let mut audio_pipeline = None;
        // With video to show, audio that cannot be decoded or has no output is
        // not fatal: the video plays on the wall clock, without sound.
        let mut audio_decoder = None;
        if let Some(track) = &audio_track {
            let made = track
                .codec_params
                .as_ref()
                .and_then(|p| p.audio())
                .ok_or_else(|| anyhow!("audio track has no codec parameters"))
                .and_then(|params| {
                    let decoder = AudioDec::new(params)?;
                    let format = decoder.format(params)?;
                    Ok((decoder, format))
                });
            match made {
                Ok(made) => audio_decoder = Some(made),
                Err(e) if video_decoder.is_some() => {
                    log::warn!("audio cannot be decoded, playing video without sound: {e:#}");
                    info.audio_unavailable = Some("unsupported audio".into());
                }
                Err(e) => return Err(e),
            }
        }
        let output = match (&audio_decoder, &video_decoder) {
            (None, _) => None,
            (Some(_), None) => Some(AudioOutput::open(audio_device, volume, muted).context("audio output unavailable")?),
            (Some(_), Some(_)) => match AudioOutput::open(audio_device, volume, muted) {
                Ok(out) => Some(out),
                Err(e) => {
                    log::warn!("no audio output, playing video without sound: {e:#}");
                    info.audio_unavailable = Some("no audio output".into());
                    None
                }
            },
        };
        if let (Some(track), Some((decoder, (src_rate, src_channels))), Some(out)) = (&audio_track, audio_decoder, output) {
            info.audio = Some(AudioInfo {
                codec: decoder.name(),
                sample_rate: src_rate,
                channels: src_channels,
                output_rate: out.rate,
            });
            let converter = Converter::new(src_rate, src_channels, out.rate, out.channels)?;
            audio_pipeline = Some(AudioPipeline {
                track_id: track.id,
                time_base: track.time_base.unwrap_or_else(|| TimeBase::try_from_recip(src_rate).expect("non-zero rate")),
                rate: src_rate,
                decoder,
                converter,
                state: out.state.clone(),
                capacity: out.capacity_samples(),
                src_channels,
                scratch: Vec::new(),
                out: Vec::new(),
            });
            audio_out = Some(out);
        }

        if audio_pipeline.is_none() && video_decoder.is_none() {
            match info.video_unsupported.take() {
                Some(reason) => bail!("{reason}"),
                None => bail!("no playable audio or video track"),
            }
        }

        info.duration = media_duration(format.as_ref());

        let clock = Arc::new(match &audio_out {
            Some(out) => {
                let preroll = video_track.is_some();
                held(&out.state).primed = !preroll;
                Clock::Audio { state: out.state.clone(), rate: out.rate, preroll }
            }
            None => Clock::wall(),
        });

        let mut video_route = None;
        let read_ahead = video_decoder.as_ref().and_then(|d| d.read_ahead());
        if let Some(switch) = &read_ahead {
            switch(true);
        }
        if let (Some(decoder), Some(track)) = (video_decoder, &video_track) {
            let params = track.codec_params.as_ref().and_then(|p| p.video()).expect("checked when opening");
            let (tx, rx) = mpsc::sync_channel(VIDEO_PACKET_QUEUE);
            let time_base = track.time_base.unwrap_or_default();
            let shared = shared.clone();
            let clock = clock.clone();
            thread::Builder::new()
                .name("video-decode".into())
                .spawn(move || video_thread(decoder, rx, time_base, shared, clock))?;
            video_route =
                Some(VideoRoute { track_id: track.id, time_base, is_keyframe: video::keyframe_check(params)?, tx });
        }

        let seek_track = video_track.as_ref().or(audio_track.as_ref()).map(|t| t.id);
        let timestamps = Timestamps {
            mp4: if format.format_info().short_name == "isomp4" { super::mp4_timing::read(path) } else { HashMap::new() },
            declared_delay: audio_track.as_ref().and_then(|t| Some((t.id, t.delay.filter(|d| *d > 0)? as i64))),
            delay_shift: None,
        };
        {
            let shared = shared.clone();
            let path = path.to_path_buf();
            thread::Builder::new()
                .name("demux".into())
                .spawn(move || demux_thread(format, path, audio_pipeline, video_route, seek_track, timestamps, shared))?;
        }

        Ok(Self {
            info,
            shared,
            clock,
            audio: audio_out,
            paused: false,
            picture: None,
            still_secs: None,
            read_ahead,
        })
    }

    /// How long a still image shows (`None`: until the user moves on). A
    /// still with a duration has a timeline like a clip of that length.
    /// No effect on anything but stills.
    /// An image or animation (PNG, JPEG, GIF, WebP), which may be
    /// transparent; video never is.
    pub fn is_picture(&self) -> bool {
        self.picture.is_some()
    }

    /// A still image (as opposed to an animation or a video).
    pub fn is_still(&self) -> bool {
        self.picture.as_ref().is_some_and(Outline::is_still)
    }

    /// Whether this file has a picture to show: video it can decode, or
    /// an image. Music (cover art aside) has none.
    pub fn shows_picture(&self) -> bool {
        self.info.video.is_some() || self.picture.is_some()
    }

    pub fn set_still_duration(&mut self, secs: Option<f64>) {
        if self.picture.as_ref().is_some_and(Outline::is_still) {
            self.still_secs = secs.filter(|s| *s > 0.0);
            self.info.duration = self.still_secs;
        }
    }

    pub fn position(&self) -> f64 {
        // A still without a duration has no timeline.
        if self.picture.as_ref().is_some_and(Outline::is_still) && self.still_secs.is_none() {
            return 0.0;
        }
        let pos = self.clock.now();
        match self.info.duration {
            Some(d) => pos.clamp(0.0, d),
            None => pos.max(0.0),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.clock.set_paused(paused);
    }

    pub fn seek(&mut self, secs: f64) {
        let secs = match self.info.duration {
            Some(d) => secs.clamp(0.0, (d - 0.05).max(0.0)),
            None => secs.max(0.0),
        };
        // Whatever takes frames waits until all of this is done.
        let mut take = held(&self.shared.take);
        let generation = self.shared.current() + 1;
        take.preroll_since = std::time::Instant::now();
        // Order matters: invalidate queued audio and frames under their
        // locks before publishing the new generation.
        self.clock.seek(secs, generation);
        *held(&self.shared.seek_target) = secs;
        held(&self.shared.frames).clear();
        self.shared.settled.store(false, Ordering::Relaxed);
        self.shared.generation.store(generation, Ordering::Release);
        self.shared.frames_cv.notify_all();
    }

    /// The volume set last, when the file has sound playing to a device.
    #[cfg(test)]
    pub(crate) fn volume(&self) -> Option<f32> {
        self.audio.as_ref().map(|out| held(&out.state).volume)
    }

    pub fn set_volume(&self, volume: f32, muted: bool) {
        if let Some(out) = &self.audio {
            let mut st = held(&out.state);
            st.volume = volume;
            st.muted = muted;
        }
    }

    /// A background player (a tab not on screen) keeps only the frame it is
    /// cued on and one more, instead of a full queue. Going to the
    /// background while paused re-cues at the current position, which drops
    /// frames queued beyond that.
    pub fn set_background(&mut self, background: bool) {
        let limit = if background { BACKGROUND_QUEUED_FRAMES } else { MAX_QUEUED_FRAMES };
        if self.shared.max_frames.swap(limit, Ordering::Relaxed) == limit {
            return;
        }
        if let Some(switch) = &self.read_ahead {
            switch(!background);
        }
        // A decoder that was working ahead holds frames this would leave
        // in memory: re-cueing drops those too.
        if background && self.paused && (self.read_ahead.is_some() || held(&self.shared.frames).len() > limit) {
            self.seek(self.position());
        }
        self.shared.frames_cv.notify_all();
    }

    /// Tell the decoder the largest size video can currently be shown at.
    pub fn set_output_limit(&self, width: u32, height: u32) {
        self.shared.output_limit.store((width as u64) << 32 | height as u64, Ordering::Relaxed);
    }

    /// Upscale video on the GPU to the output limit. Applies to frames
    /// decoded from now on.
    pub fn set_upscaling(&self, on: bool) {
        self.shared.upscale.store(on, Ordering::Relaxed);
        self.shared.draw_upscale.set_on(on);
    }

    /// What upscaling did with the latest decoded frame (so, while paused,
    /// with the frame on screen).
    pub fn upscale_status(&self) -> upscale::Status {
        if self.shared.drawn_upscaling.load(Ordering::Relaxed) {
            return self.shared.draw_upscale.status();
        }
        held(&self.shared.upscale_status).clone()
    }

    /// Upscaling for frames upscaled where they are drawn (YUV video the
    /// GPU converts), shared with whatever draws them.
    pub fn draw_upscale(&self) -> Arc<upscale::DrawUpscale> {
        self.shared.draw_upscale.clone()
    }

    /// Video frames lost so far because playback could not keep up. Only
    /// counted while the clock runs, so seeks and pauses add nothing.
    pub fn lost_frames(&self) -> u64 {
        self.shared.lost_frames.load(Ordering::Relaxed)
    }

    /// How far the newest decoded video frame trails the clock, when it
    /// trails far enough to freeze the picture: a decoder too slow to drop
    /// anything yet, or one still short of a seek target when pre-roll gave
    /// up waiting. Reads the frame queue under its lock, so the UI asks once
    /// per window, not per frame.
    pub fn video_behind(&self) -> Option<f64> {
        let now = self.clock.running()?;
        let generation = self.shared.current();
        if self.info.video.is_none()
            || self.shared.video_done.load(Ordering::Acquire) == generation
            || self.error().is_some()
        {
            return None;
        }
        let queued = held(&self.shared.frames).iter().rev().find(|f| f.generation == generation).map(|f| f.pts);
        let shown = held(&self.shared.take).last_shown.filter(|(g, _)| *g == generation).map(|(_, pts)| pts);
        // Nothing decoded since the seek: the picture is held at the target.
        let target = *held(&self.shared.seek_target);
        let newest = queued.into_iter().chain(shown).fold(target, f64::max);
        (now - newest > FROZEN).then_some(now - newest)
    }

    /// Seeks so far. A change means the user moved the playhead.
    pub fn seeks(&self) -> u64 {
        self.shared.current()
    }

    /// The frame at the last open or seek target has been shown: playback
    /// is no longer catching up to where the user put it.
    pub fn settled(&self) -> bool {
        self.shared.settled.load(Ordering::Relaxed)
    }

    /// Whether the sound output device has gone away and not come back
    /// yet: playback carries on in time, heard by nobody.
    pub fn sound_lost(&self) -> bool {
        self.audio.as_ref().is_some_and(AudioOutput::lost)
    }

    /// Times the audio ran dry mid-stream so far, or a block was played
    /// as silence because the device's thread could not have the queue.
    pub fn audio_dropouts(&self) -> u64 {
        self.audio.as_ref().map_or(0, |o| held(&o.state).dropouts + o.skipped())
    }

    pub fn levels(&self) -> [f32; 2] {
        self.audio.as_ref().map_or([0.0; 2], |o| held(&o.state).peak)
    }

    /// The newest decoded frame whose time has come, dropping any older ones.
    pub fn take_frame(&self) -> Option<VideoFrame> {
        self.take_frame_due(EARLY).frame
    }

    /// The newest decoded frame due within `early` seconds, dropping any
    /// older ones, and how close a call that was, for a caller that takes
    /// frames in step with the display and keeps clear of close calls.
    pub fn take_frame_due(&self, early: f64) -> Taken {
        take_due(&self.shared, &self.clock, early, early)
    }

    /// The player's pictures and sound level, for another thread to take
    /// and set while this one keeps the player.
    pub fn source(&self) -> Source {
        Source { shared: self.shared.clone(), clock: self.clock.clone(), audio: self.audio.as_ref().map(|out| out.state.clone()) }
    }

    /// Tells this player from every other open (see `Source::id`).
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.shared) as usize
    }

    pub fn error(&self) -> Option<String> {
        let error = held(&self.shared.error).clone()?;
        let until = *held(&self.shared.error_until);
        if !self.failed() && until.is_some_and(|t| self.clock.now() >= t - SAME_TIME) {
            return None;
        }
        Some(error)
    }

    /// Whether `error` is a failure playback did not get over: the file
    /// could not be read to its end (what was read still plays out), or
    /// one of the player's threads died. The player then counts as
    /// finished, but it did not simply end.
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }

    /// Make one of the player's threads panic: 1 the demux thread, 2 video, 3 picture.
    #[cfg(test)]
    pub(crate) fn trip(&self, thread: u8) {
        self.shared.trip.store(thread, Ordering::Relaxed);
        self.shared.frames_cv.notify_all();
    }

    pub fn is_finished(&self) -> bool {
        // Nothing more will come from a thread that died.
        if self.shared.dead.load(Ordering::Acquire) {
            return true;
        }
        match &self.picture {
            // A still shows for its set duration, or until the user moves on.
            Some(p) if p.is_still() => return self.still_secs.is_some_and(|d| self.clock.now() >= d - SAME_TIME),
            // An animation's last frame shows for its full delay.
            Some(p) if self.clock.now() < p.duration.unwrap_or(0.0) - SAME_TIME => return false,
            _ => {}
        }
        let generation = self.shared.current();
        if self.shared.demux_done.load(Ordering::Acquire) != generation {
            return false;
        }
        let audio_drained = self.audio.as_ref().is_none_or(|o| held(&o.state).buf.is_empty());
        let video_drained = self.info.video.is_none()
            || (self.shared.video_done.load(Ordering::Acquire) == generation
                && held(&self.shared.frames).is_empty()
                && self.last_frame_due());
        audio_drained && video_drained
    }
}

/// A player's pictures and its sound level, for the thread that puts it on
/// air (see `crate::ui::presenter`) while the window keeps the player
/// itself. Frames have one taker at a time: whoever holds the player takes
/// them while it is off air, and the holder of this while it is on.
#[derive(Clone)]
pub struct Source {
    shared: Arc<Shared>,
    clock: Arc<Clock>,
    audio: Option<Arc<Mutex<super::audio::AudioState>>>,
}

impl Source {
    /// Tells its player from every other open, while either lives.
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.shared) as usize
    }

    /// As `Player::take_frame_due`, and while the clock runs a frame not
    /// yet due but due within `ahead` seconds is taken too, by itself and
    /// in its turn: its time says when it is to be shown.
    pub fn take(&self, early: f64, ahead: f64) -> Taken {
        take_due(&self.shared, &self.clock, early, ahead.max(early))
    }

    /// The clock's time, while it runs.
    pub fn running(&self) -> Option<f64> {
        self.clock.running()
    }

    pub fn set_volume(&self, volume: f32, muted: bool) {
        if let Some(state) = &self.audio {
            let mut st = held(state);
            st.volume = volume;
            st.muted = muted;
        }
    }
}

/// The newest decoded frame due within `early` seconds, dropping any older
/// ones; failing one, while the clock runs, the next frame if it is due
/// within `ahead`.
fn take_due(shared: &Shared, clock: &Clock, early: f64, ahead: f64) -> Taken {
    let mut take = held(&shared.take);
    let generation = shared.current();
    let target = *held(&shared.seek_target);
    if !clock.is_primed() {
        // Pre-roll: hold the clock until the frame for the start point
        // is decoded (bounded, so a broken stream cannot hang playback).
        let ready = held(&shared.frames).iter().any(|f| f.generation == generation && f.pts >= target - PREROLL_TOLERANCE);
        let gave_up = take.preroll_since.elapsed() > MAX_PREROLL || shared.video_done.load(Ordering::Acquire) == generation;
        if ready || gave_up {
            clock.prime();
        }
    }
    let now = clock.now();
    // Frames passed over while the clock runs were never seen: the UI
    // (or the decoder) fell behind. Pre-roll frames before a seek
    // target are passed over by design and do not count.
    let running = clock.running().is_some();
    let mut lost = 0;
    let mut frames = held(&shared.frames);
    let mut best: Option<VideoFrame> = None;
    let last_shown = take.last_shown.filter(|(g, _)| *g == generation).map(|(_, pts)| pts);
    while let Some(front) = frames.front() {
        if front.generation != generation {
            frames.pop_front();
        } else if last_shown.is_some_and(|l| front.pts <= l) {
            // Older than what is on screen: a frame that arrived late
            // must never make the picture step backwards.
            lost += usize::from(running);
            frames.pop_front();
        } else if front.pts <= now + early {
            lost += usize::from(running && best.as_ref().is_some_and(|b| b.pts >= target - SAME_TIME));
            best = frames.pop_front();
        } else if running && best.is_none() && front.pts <= now + ahead {
            // Not due yet, but near: taken by itself, in its turn.
            best = frames.pop_front();
            break;
        } else {
            break;
        }
    }
    // Right after a seek the decoder works through frames from the
    // previous keyframe. Show one from before the target only once it is
    // provably the frame on screen at the target (its successor is past
    // the target, or there is no successor); otherwise hold it.
    let video_ended = shared.video_done.load(Ordering::Acquire) == generation;
    if let Some(f) = best.take_if(|f| {
        f.pts < target - SAME_TIME && !video_ended && !frames.front().is_some_and(|next| next.pts > target)
    }) {
        frames.push_front(f);
    }
    // Nothing shown since the open or seek yet: show the first frame at
    // the target even if its time has not quite come. Video often starts
    // a little after time zero (B-frames without an edit list), and a
    // paused clock would otherwise never reach it.
    if best.is_none()
        && last_shown.is_none()
        && frames.front().is_some_and(|f| f.generation == generation && f.pts >= target - SAME_TIME)
    {
        best = frames.pop_front();
    }
    // Only frames chosen by the running clock say anything about how
    // the clock and the display line up.
    let cutoff = now + early;
    let made_by = best.as_ref().filter(|_| running).map(|f| cutoff - f.pts);
    let missed_by = frames.front().filter(|f| running && f.generation == generation).map(|f| f.pts - cutoff);
    let next = frames.front().filter(|f| f.generation == generation).map(|f| f.pts);
    drop(frames);
    shared.lose(lost);
    shared.frames_cv.notify_all();
    if let Some(f) = &best {
        take.last_shown = Some((generation, f.pts));
        if f.pts >= target - SAME_TIME {
            shared.settled.store(true, Ordering::Relaxed);
        }
    }
    Taken { frame: best, made_by, missed_by, now: running.then_some(now), next }
}

impl Player {
    /// Whether the time of the last frame taken has come: one taken ahead
    /// of its time (`Source::take`) has not been shown until then.
    fn last_frame_due(&self) -> bool {
        let generation = self.shared.current();
        let last = held(&self.shared.take).last_shown.filter(|(g, _)| *g == generation).map(|(_, pts)| pts);
        last.is_none_or(|pts| pts <= self.clock.now() + EARLY)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.frames_cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
    }

    /// A copy of `name` in the temp dir, cut off after `keep` of its bytes
    /// (in thousandths).
    pub(crate) fn cut_short(name: &str, keep: usize) -> PathBuf {
        let bytes = std::fs::read(fixture(name)).unwrap();
        let path = std::env::temp_dir().join(format!("airsplice-player-cut-{}-{keep}-{name}", std::process::id()));
        std::fs::write(&path, &bytes[..bytes.len() * keep / 1000]).unwrap();
        path
    }

    #[test]
    fn a_file_that_cannot_be_read_to_its_end_fails_instead_of_ending() {
        // The index is at the front, so it opens; the sound and pictures it
        // lists are not all there.
        let path = cut_short("h264_aac.mp4", 600);
        let p = Player::open(&path, 0.0, true).unwrap();
        let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
        while !p.is_finished() {
            assert!(std::time::Instant::now() < deadline, "never finished");
            p.take_frame();
            thread::sleep(StdDuration::from_millis(5));
        }
        assert!(p.failed(), "it did not simply end");
        let error = p.error().expect("the failure is reported");
        assert!(error.contains("could not be read"), "{error}");
        let _ = std::fs::remove_file(path);

        // A whole file ends without one.
        let p = Player::open(&fixture("video_only.mp4"), 0.0, true).unwrap();
        let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
        while !p.is_finished() {
            assert!(std::time::Instant::now() < deadline, "never finished");
            p.take_frame();
            thread::sleep(StdDuration::from_millis(5));
        }
        assert!(!p.failed() && p.error().is_none(), "{:?}", p.error());
    }

    fn within(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + StdDuration::from_secs(secs);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(StdDuration::from_millis(5));
        }
    }

    /// A panic on any of the player's threads ends playback with an error,
    /// and whoever holds the player can still ask it anything.
    #[test]
    fn a_thread_that_dies_is_reported_and_the_player_counts_as_finished() {
        for (file, thread, name) in [("video_only.mp4", 1, "demux"), ("video_only.mp4", 2, "video"), ("anim.gif", 3, "picture")] {
            let path = if thread == 3 { picture::tests::animated_gif(&picture::tests::temp_dir("dies")) } else { fixture(file) };
            let mut p = Player::open(&path, 0.0, true).unwrap();
            assert!(!p.is_finished() && !p.failed(), "{name}: alive at first");
            p.trip(thread);
            // Something for the thread to do, so it comes round to dying.
            p.seek(0.1);
            within(name, 5, || {
                p.take_frame();
                p.is_finished()
            });
            assert!(p.failed(), "{name}");
            assert_eq!(p.error(), Some(format!("Playback stopped: the {name} thread failed")));
            // All that the window asks of a player still answers.
            p.seek(0.2);
            p.set_paused(true);
            p.set_background(true);
            let _ = (p.position(), p.take_frame(), p.video_behind(), p.upscale_status(), p.levels(), p.audio_dropouts(), p.lost_frames());
            assert!(p.is_finished());
        }
    }

    /// The end of a file is not a read error in any container played.
    #[test]
    fn every_fixture_reads_to_its_end_without_an_error() {
        for entry in std::fs::read_dir(fixture("")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "sh") || picture::is_picture(&path) {
                continue;
            }
            let Ok(mut format) = open_format(&path) else { continue };
            loop {
                match format.next_packet() {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => panic!("{}: {e}", path.display()),
                }
            }
        }
    }

    #[test]
    fn a_background_player_keeps_one_frame_queued_and_stays_cued() {
        let queued = |p: &Player| held(&p.shared.frames).len();
        let within = |what: &str, budget_ms: u64, mut done: Box<dyn FnMut() -> bool + '_>| {
            let deadline = std::time::Instant::now() + StdDuration::from_millis(budget_ms);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(StdDuration::from_millis(5));
            }
        };
        // Video only, so no audio device is needed.
        let mut p = Player::open(&fixture("video_only.mp4"), 0.0, true).unwrap();
        p.set_paused(true);
        p.seek(1.2);
        within("a full queue", 3000, Box::new(|| queued(&p) >= MAX_QUEUED_FRAMES));

        // To the background: re-cued at the same point with one frame queued.
        p.set_background(true);
        let mut cued = None;
        within("the cued frame", 3000, Box::new(|| {
            cued = cued.take().or_else(|| p.take_frame());
            cued.is_some()
        }));
        let f = cued.unwrap();
        assert!((f.pts - 1.2).abs() < 0.05, "cued on {:.3}s, not 1.2s", f.pts);
        assert!((p.position() - 1.2).abs() < 1e-9, "position moved to {}", p.position());
        let watch_until = std::time::Instant::now() + StdDuration::from_millis(300);
        while std::time::Instant::now() < watch_until {
            assert!(queued(&p) <= BACKGROUND_QUEUED_FRAMES, "{} frames queued in the background", queued(&p));
            thread::sleep(StdDuration::from_millis(5));
        }

        // A target between frames (1.21 s) shows the frame on screen then
        // (1.20 s). Knowing that needs the next frame decoded, which the
        // held frame must not block in a one-frame queue.
        p.seek(1.21);
        let mut between = None;
        within("the frame at 1.21s", 3000, Box::new(|| {
            between = between.take().or_else(|| p.take_frame());
            between.is_some()
        }));
        let f = between.unwrap();
        assert!((f.pts - 1.2).abs() < 0.005, "showed {:.3}s for a seek to 1.21s", f.pts);

        // Back on screen it plays on as normal.
        p.set_background(false);
        p.set_paused(false);
        within("playback past 1.5s", 3000, Box::new(|| p.take_frame().is_some_and(|f| f.pts > 1.5)));
    }
}
