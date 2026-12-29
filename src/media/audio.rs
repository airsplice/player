//! Audio output, the playback clock, and conversion of decoded audio into the
//! device's channel layout and sample rate.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedBufferSize};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};

use super::{held, held_briefly};

/// Shared between the decode thread (producer), the device callback
/// (consumer) and the UI (clock reader, seek, volume).
pub struct AudioState {
    /// Interleaved f32 samples in the device layout, waiting to be played.
    pub buf: VecDeque<f32>,
    /// Frames handed to the device since the last seek.
    pub consumed_frames: u64,
    /// Media time, in seconds, that `consumed_frames == 0` corresponds to.
    pub base_secs: f64,
    /// Seek generation the buffered samples belong to.
    pub generation: u64,
    pub paused: bool,
    /// False while waiting for the first video frame (pre-roll): the device
    /// plays silence and the clock holds, so video does not start late.
    pub primed: bool,
    pub volume: f32,
    pub muted: bool,
    /// Most recent peak level per channel, for the level meter.
    pub peak: [f32; 2],
    /// Frames handed to the device but not yet heard (its buffer latency),
    /// from the callback's timestamps. The clock subtracts it.
    pub latency_frames: u64,
    /// The stream's audio has all been decoded (end of file). Once the
    /// buffer is empty the clock keeps running on the silence played, so
    /// video that outlasts the audio still plays to its end.
    pub ended: bool,
    /// Times the device ran dry mid-stream (the decoder fell behind), a
    /// gap the listener hears. Read by the UI's performance warning.
    pub dropouts: u64,
    /// The last callback was filled, so running dry now is a dropout (not
    /// the wait for the first audio after open or a seek).
    flowing: bool,
    /// When the last callback ran and how many frames it played: between
    /// callbacks the clock moves on with the wall clock, by at most that
    /// many frames.
    last_fill: Option<Instant>,
    last_played: u64,
    /// The latest time the clock reported, so it never steps backwards.
    last_now: f64,
    /// This stream's place on the sound bus, and the block it played, for
    /// outputs that carry sound (see `bus`).
    tap: super::bus::Cursor,
    tapped: Vec<f32>,
    /// Which stream's callbacks count. A stream that was given up on plays
    /// silence if its device comes back, so the queue is never drained
    /// twice over.
    stream: u64,
    /// The stream being opened in place of a lost one. It takes over with
    /// the second block it is asked for: a stream can open a second or two
    /// before it plays, and the stand-in plays until then.
    heir: Option<u64>,
    /// Blocks the stream playing the queue has asked for, and the sound
    /// they hold in microseconds, played or silence: how the supervisor
    /// tells a device that keeps time from one that does not.
    blocks: u64,
    asked_micros: u64,
    /// The device was given up on for not keeping time, so a stream
    /// opened in its place has to keep time before it takes over.
    wary: bool,
}

impl AudioState {
    fn new(volume: f32, muted: bool, buf: VecDeque<f32>) -> Self {
        AudioState {
            buf,
            consumed_frames: 0,
            base_secs: 0.0,
            generation: 0,
            paused: false,
            primed: true,
            volume,
            muted,
            peak: [0.0; 2],
            latency_frames: 0,
            ended: false,
            dropouts: 0,
            flowing: false,
            last_fill: None,
            last_played: 0,
            last_now: f64::NEG_INFINITY,
            tap: super::bus::Cursor::default(),
            tapped: Vec::new(),
            stream: 0,
            heir: None,
            blocks: 0,
            asked_micros: 0,
            wary: false,
        }
    }

    /// Media time being heard at `at`. Devices take audio in blocks (20 ms
    /// here, often more), and a clock that only moved when one was taken
    /// would jump a block at a time: at 60 fps two frames would come due at
    /// once and one never be shown. So between blocks it runs on the wall
    /// clock, never past the frames the last block played, and never
    /// backwards (the latency estimate jitters).
    fn now_at(&mut self, rate: u32, at: Instant) -> f64 {
        let rate = rate as f64;
        let mut secs = self.base_secs + self.consumed_frames.saturating_sub(self.latency_frames) as f64 / rate;
        let heard = self.consumed_frames > self.latency_frames;
        if let Some(last) = self.last_fill.filter(|_| heard && self.primed && !self.paused) {
            secs += at.saturating_duration_since(last).as_secs_f64().min(self.last_played as f64 / rate);
        }
        self.last_now = self.last_now.max(secs);
        self.last_now
    }
}

pub struct AudioOutput {
    /// The stream first opened; always there until this is dropped.
    stream: Option<Stream>,
    pub state: Arc<Mutex<AudioState>>,
    pub rate: u32,
    pub channels: usize,
    health: Arc<Health>,
    supervisor: Option<std::thread::JoinHandle<()>>,
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.health.stop.store(true, Ordering::Relaxed);
        let (waited, skipped) = (self.health.waited.load(Ordering::Relaxed), self.health.skipped.load(Ordering::Relaxed));
        if waited > 0 {
            log::debug!("audio output: its thread found the queue held {waited} times, and played {skipped} blocks as silence for it");
        }
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.thread().unpark();
            let _ = supervisor.join();
        }
        if self.health.first_lost.load(Ordering::Relaxed)
            && let Some(stream) = self.stream.take()
        {
            discard(stream);
        }
    }
}

/// What the streams' callbacks tell the supervisor (see [`supervise`]).
#[derive(Default)]
struct Health {
    /// One more than the serial of a stream that reported its device or
    /// sound server gone; 0 when none has. Named, because the report can
    /// land after that stream has already been given up on.
    lost: AtomicU64,
    /// It reported some other error and has not played a block since.
    errored: AtomicBool,
    /// The stream the output was first opened with has been given up on.
    first_lost: AtomicBool,
    /// The output is being dropped.
    stop: AtomicBool,
    /// Times a stream's thread found the queue's lock held, and of those
    /// the times it was still held a millisecond on, so the block was
    /// played as silence (see [`Feed::block`]).
    waited: AtomicU64,
    skipped: AtomicU64,
    /// No device is playing the queue: it went away, and the stand-in
    /// plays until one is open again. For whoever tells the operator.
    standing: AtomicBool,
}

/// Closes a stream whose device went away, out of everyone's way: closing
/// one can wait for ever on a sound server that no longer answers for it
/// (PulseAudio, after its sink is removed), and whoever closes it is about
/// to open the next film.
fn discard(stream: Stream) {
    let _ = std::thread::Builder::new().name("audio-close".into()).spawn(move || drop(stream));
}

/// An audio output device the user can choose.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputDevice {
    /// Stable across reconnects and restarts; what the setting stores.
    pub id: String,
    pub name: String,
}

/// The output devices connected now, in the order the system lists them.
pub fn output_devices() -> Vec<OutputDevice> {
    let host = cpal::default_host();
    let devices = match host.output_devices() {
        Ok(devices) => devices,
        Err(e) => {
            log::warn!("listing audio outputs: {e}");
            return Vec::new();
        }
    };
    let mut list: Vec<OutputDevice> = Vec::new();
    for device in devices {
        let Ok(id) = device.id() else { continue };
        #[cfg(target_os = "linux")]
        let alsa = id.host() == cpal::HostId::Alsa;
        #[cfg(not(target_os = "linux"))]
        let alsa = false;
        #[cfg(target_os = "linux")]
        if alsa && !is_alsa_output(id.id()) {
            continue;
        }
        let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| id.id().to_string());
        let id = id.to_string();
        // ALSA lists each card by number and by name: the same output twice.
        // Elsewhere two outputs may share a name (two HDMI ports).
        if !list.iter().any(|d| d.id == id || (alsa && d.name == name)) {
            list.push(OutputDevice { id, name });
        }
    }
    list
}

/// Without a sound server, ALSA lists every alias of every output: default,
/// sysdefault, hdmi, hw, plughw, dmix and more, per card. Only `plughw`
/// (the hardware with format conversion) is kept: one entry per output that
/// opens with any stream format. The system default is offered separately.
#[cfg(any(target_os = "linux", test))]
fn is_alsa_output(pcm_id: &str) -> bool {
    pcm_id.starts_with("plughw:")
}

/// Set to act as if no audio output is connected (diagnostics, and its
/// tests).
pub const NO_OUTPUT_ENV: &str = "AIRSPLICE_PLAYER_NO_AUDIO_OUTPUT";

/// The device with stable id `id`, if it is connected; else the system's
/// default output.
fn output_device(host: &cpal::Host, id: Option<&str>) -> Result<cpal::Device> {
    if std::env::var_os(NO_OUTPUT_ENV).is_some() {
        bail!("no audio output device");
    }
    if let Some(id) = id {
        match id.parse::<cpal::DeviceId>().ok().and_then(|parsed| host.device_by_id(&parsed)) {
            Some(device) => return Ok(device),
            None => log::info!("audio output {id} is not connected; using the system default"),
        }
    }
    host.default_output_device().ok_or_else(|| anyhow!("no audio output device"))
}

impl AudioOutput {
    /// Open the output device with stable id `device` (see
    /// [`output_devices`]), or the system default when that is `None` or
    /// not connected.
    pub fn open(device: Option<&str>, volume: f32, muted: bool) -> Result<Self> {
        let state = Arc::new(Mutex::new(AudioState::new(volume, muted, VecDeque::new())));
        let health = Arc::new(Health::default());
        let (stream, rate, channels) = start(device, None, &state, &health, 0)?;
        {
            // Room for all the queue and a block ever hold, so that
            // neither the stream's thread nor whoever fills the queue has
            // to ask for memory while holding the lock.
            let mut st = held(&state);
            st.buf.reserve(rate as usize * channels);
            st.tapped.reserve(rate as usize * channels / 2);
        }
        let supervisor = {
            let (state, health, device) = (state.clone(), health.clone(), device.map(str::to_owned));
            std::thread::Builder::new()
                .name("audio-supervisor".into())
                .spawn(move || supervise(&state, &health, device.as_deref(), rate, channels))
                .context("starting the audio supervisor")?
        };
        Ok(Self { stream: Some(stream), state, rate, channels, health, supervisor: Some(supervisor) })
    }

    /// Blocks played as silence because the queue could not be had in
    /// time (see [`Feed::block`]): each a gap the listener hears.
    pub fn skipped(&self) -> u64 {
        self.health.skipped.load(Ordering::Relaxed)
    }

    /// Whether the device has gone away and none has taken its place yet.
    pub fn lost(&self) -> bool {
        self.health.standing.load(Ordering::Relaxed)
    }

    /// Seconds of audio the producer may keep queued ahead of the device.
    pub fn capacity_samples(&self) -> usize {
        (self.rate as usize * self.channels) / 2
    }
}

/// Open the output `device` names (see [`output_device`]) and start a
/// stream on it that plays `state`'s queue while `state.stream` is
/// `serial`. `queue` is the sample rate and channel count of a queue
/// already being filled, for a stream that takes it over: the device is
/// opened so if it can be, and as it likes with the sound converted on its
/// way out if not (a 44.1 kHz interface in place of a 48 kHz one). Without
/// `queue` the device's own rate and layout are used. Returns the stream
/// with the rate and channel count its queue is in.
fn start(
    device: Option<&str>,
    queue: Option<(u32, usize)>,
    state: &Arc<Mutex<AudioState>>,
    health: &Arc<Health>,
    serial: u64,
) -> Result<(Stream, u32, usize)> {
    let host = cpal::default_host();
    let device = output_device(&host, device)?;
    let own = device
        .default_output_config()
        .context("querying the default audio output config")?;
    let Some((rate, channels)) = queue else {
        return start_as(&device, own, None, state, health, serial);
    };
    if let Some(same) = as_queue(&device, &own, rate, channels) {
        match start_as(&device, same, None, state, health, serial) {
            Ok(started) => return Ok(started),
            Err(e) => log::info!("audio output does not open at {rate} Hz with {channels} channels ({e:#})"),
        }
    }
    log::warn!("audio output plays at {} Hz with {} channels; converting from {rate} Hz with {channels}", own.sample_rate(), own.channels());
    let (stream, ..) = start_as(&device, own, Some((rate, channels)), state, health, serial)?;
    Ok((stream, rate, channels))
}

/// How `device` is opened at `rate` with `channels`, if it says it can be:
/// in the sample format it prefers, if it has the choice.
fn as_queue(device: &cpal::Device, own: &cpal::SupportedStreamConfig, rate: u32, channels: usize) -> Option<cpal::SupportedStreamConfig> {
    if own.sample_rate() == rate && own.channels() as usize == channels {
        return Some(*own);
    }
    let able: Vec<_> = device
        .supported_output_configs()
        .ok()?
        .filter(|range| range.channels() as usize == channels)
        .filter_map(|range| range.try_with_sample_rate(rate))
        .collect();
    able.iter().find(|config| config.sample_format() == own.sample_format()).or(able.first()).copied()
}

/// Start a stream on `device` as `supported` describes. `queue`, when the
/// queue it plays is in another rate or layout than that.
fn start_as(
    device: &cpal::Device,
    supported: cpal::SupportedStreamConfig,
    queue: Option<(u32, usize)>,
    state: &Arc<Mutex<AudioState>>,
    health: &Arc<Health>,
    serial: u64,
) -> Result<(Stream, u32, usize)> {
    let format = supported.sample_format();
    let buffer_range = *supported.buffer_size();
    let mut config: StreamConfig = supported.into();
    let rate = config.sample_rate;
    let channels = config.channels as usize;
    // Ask for ~20 ms device buffers. Some backends default to seconds
    // (ALSA through PulseAudio: ~2 s), which delays the start and, if
    // uncompensated, desyncs video.
    let small = match buffer_range {
        SupportedBufferSize::Range { min, max } => Some(BufferSize::Fixed((rate / 50).clamp(min, max))),
        SupportedBufferSize::Unknown => None,
    };

    let build_with = |config: &StreamConfig| match format {
        SampleFormat::F32 => build::<f32>(device, config, queue, state.clone(), health.clone(), serial),
        SampleFormat::I16 => build::<i16>(device, config, queue, state.clone(), health.clone(), serial),
        SampleFormat::I32 => build::<i32>(device, config, queue, state.clone(), health.clone(), serial),
        SampleFormat::U16 => build::<u16>(device, config, queue, state.clone(), health.clone(), serial),
        SampleFormat::F64 => build::<f64>(device, config, queue, state.clone(), health.clone(), serial),
        other => Err(anyhow!("unsupported audio device sample format {other:?}")),
    };
    let stream = match small {
        Some(size) => {
            let default_size = std::mem::replace(&mut config.buffer_size, size);
            build_with(&config).or_else(|e| {
                log::info!("audio device refused a small buffer ({e:#}); using its default");
                config.buffer_size = default_size;
                build_with(&config)
            })
        }
        None => build_with(&config),
    }?;
    stream.play().context("starting audio output")?;
    Ok((stream, rate, channels))
}

fn build<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Option<(u32, usize)>,
    state: Arc<Mutex<AudioState>>,
    health: Arc<Health>,
    serial: u64,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    let adapter = match queue {
        Some((queue_rate, queue_channels)) => Some(Adapter::new(queue_rate, queue_channels, rate, channels)?),
        None => None,
    };
    let errors = (state.clone(), health.clone());
    let mut feed = Feed { state, health, serial, asked: 0, since: None, adapter, channels, rate };
    let stream = device.build_output_stream(
        *config,
        move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
            let ts = info.timestamp();
            feed.block(out, ts.playback.duration_since(ts.callback));
        },
        move |err| {
            log::error!("audio stream error: {err}");
            let (state, health) = &errors;
            if held(state).stream != serial {
                return;
            }
            use cpal::ErrorKind::{DeviceChanged, DeviceNotAvailable, HostUnavailable, RealtimeDenied, StreamInvalidated, Xrun};
            match err.kind() {
                // Heard as a gap at worst; the stream carries on.
                Xrun | RealtimeDenied => {}
                DeviceNotAvailable | StreamInvalidated | HostUnavailable | DeviceChanged => health.lost.store(serial + 1, Ordering::Relaxed),
                // Lost only if it then plays nothing more.
                _ => health.errored.store(true, Ordering::Relaxed),
            }
        },
        None,
    )?;
    Ok(stream)
}

/// What a stream's thread plays from: the queue, and what it needs to
/// know of the stream.
struct Feed {
    state: Arc<Mutex<AudioState>>,
    health: Arc<Health>,
    serial: u64,
    /// Blocks asked for so far.
    asked: u32,
    /// When the second block was asked for, and the microseconds of sound
    /// asked for since: what a stream on probation is judged by.
    since: Option<(Instant, u64)>,
    adapter: Option<Adapter>,
    channels: usize,
    rate: u32,
}

impl Feed {
    /// One block for the device, on its thread. That thread makes the
    /// sound and moves the clock, and it must never sleep on a lock: the
    /// queue's is shared with the window, the presenter, and the demux and
    /// video threads, any of which can be taken off its processor while
    /// holding it. All of them hold it for a few assignments or one copy
    /// of a packet's samples into room already there, so it is nearly
    /// always free, or free within microseconds, and that is waited for
    /// ([`held_briefly`]). Held for longer, the block is played as
    /// silence and nothing else changes: the queue keeps its samples and
    /// the clock holds for that block, so picture and sound stay together
    /// and the sound carries on a block later. It is counted, and shows
    /// with the dropouts.
    fn block<T>(&mut self, out: &mut [T], latency: Duration)
    where
        T: SizedSample + FromSample<f32>,
    {
        let Some(mut st) = held_briefly(&self.state, &self.health.waited) else {
            self.health.skipped.fetch_add(1, Ordering::Relaxed);
            out.fill(T::from_sample(0.0f32));
            return;
        };
        // A sound server can ask for one block as a stream opens and
        // the next a second or two later, when it starts for real.
        let micros = (out.len() / self.channels) as u64 * 1_000_000 / self.rate as u64;
        if st.heir == Some(self.serial) && self.asked > 0 {
            // After a device that did not keep time, not until this one
            // has: it may be the same device, doing the same.
            let proven = !st.wary || {
                let (at, asked) = self.since.get_or_insert((Instant::now(), 0));
                *asked += micros;
                let over = at.elapsed();
                over >= PROBATION && *asked as f64 >= over.as_micros() as f64 * PACE_LEAST
            };
            if proven {
                (st.stream, st.heir) = (self.serial, None);
                (st.blocks, st.asked_micros) = (0, 0);
            }
        }
        self.asked = self.asked.saturating_add(1);
        if st.stream != self.serial {
            out.fill(T::from_sample(0.0f32));
            return;
        }
        self.health.errored.store(false, Ordering::Relaxed);
        st.blocks += 1;
        st.asked_micros += micros;
        match &mut self.adapter {
            Some(adapter) => adapter.play(&mut st, out, latency),
            None => play(&mut st, out, self.channels, self.rate, latency),
        }
    }
}

/// One block for the device, or for nothing at all while the device is
/// lost: plays the queue into `out`, moves the clock, and puts what was
/// played on the sound bus for outputs that carry sound.
fn play<T>(st: &mut AudioState, out: &mut [T], channels: usize, rate: u32, latency: Duration)
where
    T: SizedSample + FromSample<f32>,
{
    let bus = super::bus::bus();
    st.latency_frames = (latency.as_secs_f64() * rate as f64) as u64;
    fill(st, out, channels, bus.is_on());
    if bus.is_on() {
        bus.add(&mut st.tap, rate, channels, &st.tapped, Instant::now() + latency);
    }
}

/// Plays a queue that is in one sample rate and layout through a device
/// that takes another: the device a lost output is opened on again need
/// not be like the one the film was opened for. The queue is played a
/// block at a time, as a device like the first would, so the clock and the
/// sound bus see no difference; the blocks are converted and handed out as
/// the device asks.
struct Adapter {
    converter: Converter,
    queue_rate: u32,
    queue_channels: usize,
    rate: u32,
    channels: usize,
    block: Vec<f32>,
    converted: Vec<f32>,
    /// Converted sound the device has not asked for yet.
    ready: VecDeque<f32>,
}

impl Adapter {
    fn new(queue_rate: u32, queue_channels: usize, rate: u32, channels: usize) -> Result<Self> {
        let converter = Converter::new(queue_rate, queue_channels, rate, channels)?;
        // Room for what each holds at most, so the device's thread does
        // not ask for memory as it plays: a block of the queue, that block
        // converted, and half a second waiting for the device.
        let converted = CHUNK * channels * (rate as usize / queue_rate.max(1) as usize + 2);
        Ok(Adapter {
            converter,
            queue_rate,
            queue_channels,
            rate,
            channels,
            block: Vec::with_capacity(CHUNK * queue_channels),
            converted: Vec::with_capacity(converted),
            ready: VecDeque::with_capacity(rate as usize * channels / 2 + converted),
        })
    }

    fn play<T>(&mut self, st: &mut AudioState, out: &mut [T], latency: Duration)
    where
        T: SizedSample + FromSample<f32>,
    {
        // Enough blocks for any ratio of rates; a converter that gives
        // nothing back must not hold the device's thread.
        let mut blocks = 8 + out.len() / self.channels / 32;
        while self.ready.len() < out.len() && blocks > 0 {
            blocks -= 1;
            self.block.clear();
            self.block.resize(CHUNK * self.queue_channels, 0.0);
            let waiting = Duration::from_secs_f64((self.ready.len() / self.channels) as f64 / self.rate as f64);
            play(st, &mut self.block, self.queue_channels, self.queue_rate, latency + waiting);
            self.converted.clear();
            self.converter.push(&self.block, &mut self.converted);
            self.ready.extend(&self.converted);
        }
        for slot in out {
            *slot = T::from_sample(self.ready.pop_front().unwrap_or(0.0));
        }
    }
}

/// How often a lost output is tried again.
const RETRY: Duration = Duration::from_secs(1);
/// How often the queue is played to nothing while the output is lost. The
/// clock runs on between blocks, so this need only be shorter than a
/// device's own blocks.
const STAND_IN_BLOCK: Duration = Duration::from_millis(10);
/// The most time one stand-in block makes up for, so a stall here (the
/// whole process stopped, say) is not played back as a burst.
const STAND_IN_MOST: Duration = Duration::from_millis(100);
/// A stream that reported an error and has played nothing for this long
/// counts as lost.
const SILENT: Duration = Duration::from_secs(1);
/// How long a stream opened in place of a lost one has to start playing
/// before another is tried.
const SLOW_START: Duration = Duration::from_secs(5);

/// A stream that has played steadily and then nothing for `SILENT` has
/// stalled, error or not; before its third block it has `SLOW_START`, as
/// a sound server can ask for one block and the next a second or two on.
const STARTED: u64 = 3;
/// A stream is judged over this long, and keeps time if it asked for at
/// least this much of it in sound. A device's own clock is within a
/// thousandth of real time, so less means blocks are being missed.
const PACE_WINDOW: Duration = Duration::from_secs(3);
const PACE_LEAST: f64 = 0.85;
/// How long a device given up on for not keeping time is left alone
/// before it is tried again: this at first, doubling to `DISTRUST_MOST`
/// each time it does so again before `TRUSTED` has passed with it in charge.
const DISTRUST: Duration = Duration::from_secs(5);
const DISTRUST_MOST: Duration = Duration::from_secs(60);
const TRUSTED: Duration = Duration::from_secs(30);
/// How long a stream opened in place of one that did not keep time has to
/// keep time itself, playing nothing, before it takes over.
const PROBATION: Duration = Duration::from_secs(2);

/// Whether a stream asks for sound at the pace of real time. The clock
/// the picture is timed by moves as the device takes sound, so a device
/// that takes it late or in bursts, without reporting anything wrong (a
/// Bluetooth sink with nothing listening, a sound server short of
/// processor time), slows the clock and makes it jump, and pictures are
/// skipped. Such a stream is given up on like a lost one.
#[derive(Default)]
struct Pace {
    /// When each look was taken, and the microseconds asked for by then.
    marks: VecDeque<(Instant, u64)>,
}

impl Pace {
    fn clear(&mut self) {
        self.marks.clear();
    }

    /// Notes that the stream had asked for `asked` microseconds by `now`.
    /// False once a whole window is known and too little was asked for in it.
    fn keeps_time(&mut self, now: Instant, asked: u64) -> bool {
        self.marks.push_back((now, asked));
        while self.marks.len() > 1 && now.saturating_duration_since(self.marks[1].0) >= PACE_WINDOW {
            self.marks.pop_front();
        }
        let (then, was) = self.marks[0];
        let over = now.saturating_duration_since(then);
        over < PACE_WINDOW || asked.saturating_sub(was) as f64 >= over.as_micros() as f64 * PACE_LEAST
    }
}

/// Plays the queue to nothing, at the device's rate, while there is no
/// device: the clock, the meters and the sound bus all carry on, so the
/// picture keeps moving and outputs that carry sound still have it.
struct StandIn {
    /// What `AudioState::stream` is while this plays.
    serial: u64,
    last: Instant,
    /// The part of a frame the last block left over.
    carry: f64,
    scratch: Vec<f32>,
    next_try: Instant,
    /// A reopening under way, on its own thread: finding a device can take
    /// a while, and the queue must be played meanwhile.
    attempt: Option<mpsc::Receiver<Result<Stream>>>,
    /// The stream that opened, and when, until it takes over.
    opened: Option<(Stream, Instant)>,
    /// The last reason reopening failed, so it is logged once, not every second.
    why: String,
}

impl StandIn {
    fn new(serial: u64, now: Instant) -> Self {
        StandIn { serial, last: now, carry: 0.0, scratch: Vec::new(), next_try: now, attempt: None, opened: None, why: String::new() }
    }

    fn play(&mut self, st: &mut AudioState, now: Instant, rate: u32, channels: usize) {
        let elapsed = now.saturating_duration_since(self.last).min(STAND_IN_MOST);
        self.last = now;
        let frames = elapsed.as_secs_f64() * rate as f64 + self.carry;
        self.carry = frames.fract();
        self.scratch.clear();
        self.scratch.resize(frames as usize * channels, 0.0);
        if !self.scratch.is_empty() {
            play(st, &mut self.scratch, channels, rate, Duration::ZERO);
        }
    }
}

/// Watches over an output for as long as it is open. When its device or
/// sound server goes away (an interface unplugged, a sound server
/// restarted, a client dropped for being slow), the stream stops asking
/// for sound, and with it the clock everything is timed by would stop.
/// The same goes for a device that stops asking and reports nothing, and
/// one that asks too slowly to keep time (see [`Pace`]). So
/// from then on the queue is played to nothing here, in real time, and
/// once a second the output is opened again: the device asked for if it is
/// back, else the system's default, at the rate and layout the queue is
/// already in. When that works the new stream takes over where the
/// stand-in was, once it is being asked for sound steadily.
fn supervise(state: &Arc<Mutex<AudioState>>, health: &Arc<Health>, device: Option<&str>, rate: u32, channels: usize) {
    // A stream opened here, in place of the first, which its owner keeps.
    let mut reopened: Option<Stream> = None;
    let mut standing: Option<StandIn> = None;
    // Every stream and stand-in has its own; the first stream's is 0.
    let mut serials = 0u64;
    let mut last_tick = Instant::now();
    let mut pace = Pace::default();
    // How long a device that did not keep time is left alone, and when
    // the stream now playing took over.
    let (mut distrust, mut took_over) = (Duration::ZERO, last_tick);
    loop {
        std::thread::park_timeout(if standing.is_some() { STAND_IN_BLOCK } else { STAND_IN_MOST });
        if health.stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        // Not just woken from a stall of its own, in which the stream
        // will have played nothing either.
        let awake = now.saturating_duration_since(last_tick) < SILENT / 2;
        last_tick = now;
        let Some(stand_in) = &mut standing else {
            let (playing, last_fill, blocks, asked) = {
                let st = held(state);
                (st.stream, st.last_fill, st.blocks, st.asked_micros)
            };
            let errored = health.errored.load(Ordering::Relaxed);
            let patience = if errored || blocks >= STARTED { SILENT } else { SLOW_START };
            let silent = last_fill.is_some_and(|at| now.saturating_duration_since(at) > patience);
            // Judged only while this thread is itself on time, and once
            // the stream is past its start.
            if !awake || blocks < STARTED {
                pace.clear();
            }
            if distrust > Duration::ZERO && now.saturating_duration_since(took_over) >= TRUSTED {
                distrust = Duration::ZERO;
                held(state).wary = false;
            }
            let slow = awake && blocks >= STARTED && !pace.keeps_time(now, asked);
            let gone = health.lost.swap(0, Ordering::Relaxed) == playing + 1;
            if gone || (awake && silent) || slow {
                // A device that said nothing was wrong is as likely to do
                // the same again at once, so it is left alone for a while.
                let unreported = !gone && !errored;
                if unreported {
                    distrust = (distrust * 2).clamp(DISTRUST, DISTRUST_MOST);
                }
                match (gone || errored, slow) {
                    (true, _) => log::warn!("audio output lost; playing on without it until it can be opened again"),
                    (false, true) => log::warn!("audio output is not keeping time; playing on without it, and trying it again in {} s", distrust.as_secs()),
                    (false, false) => log::warn!("audio output stopped taking sound; playing on without it, and trying it again in {} s", distrust.as_secs()),
                }
                serials += 1;
                {
                    let mut st = held(state);
                    (st.stream, st.blocks, st.asked_micros) = (serials, 0, 0);
                    st.wary |= unreported;
                }
                health.errored.store(false, Ordering::Relaxed);
                pace.clear();
                match reopened.take() {
                    Some(stream) => discard(stream),
                    None => health.first_lost.store(true, Ordering::Relaxed),
                }
                let mut stand_in = StandIn::new(serials, now);
                if unreported {
                    stand_in.next_try = now + distrust;
                }
                standing = Some(stand_in);
                health.standing.store(true, Ordering::Relaxed);
            }
            continue;
        };
        match stand_in.attempt.as_ref().map(|result| result.try_recv()) {
            Some(Ok(Ok(stream))) => (stand_in.attempt, stand_in.opened) = (None, Some((stream, now))),
            Some(Ok(Err(e))) => {
                let why = format!("{e:#}");
                if why != stand_in.why {
                    log::warn!("audio output not opened again yet: {why}");
                    stand_in.why = why;
                }
                (stand_in.attempt, stand_in.next_try) = (None, now + RETRY);
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => (stand_in.attempt, stand_in.next_try) = (None, now + RETRY),
            Some(Err(mpsc::TryRecvError::Empty)) => {}
            None if stand_in.opened.is_none() && now >= stand_in.next_try => {
                let (tx, rx) = mpsc::channel();
                let (state, health, device) = (state.clone(), health.clone(), device.map(str::to_owned));
                serials += 1;
                let serial = serials;
                held(&state).heir = Some(serial);
                let spawned = std::thread::Builder::new().name("audio-reopen".into()).spawn(move || {
                    let opened = start(device.as_deref(), Some((rate, channels)), &state, &health, serial);
                    let _ = tx.send(opened.map(|(stream, ..)| stream));
                });
                match spawned {
                    Ok(_) => stand_in.attempt = Some(rx),
                    Err(_) => stand_in.next_try = now + RETRY,
                }
            }
            None => {}
        }
        let mut st = held(state);
        if st.stream == stand_in.serial {
            stand_in.play(&mut st, now, rate, channels);
            drop(st);
            // Opened, yet it asks for nothing, or not at the pace asked
            // of it: try another.
            if stand_in.opened.as_ref().is_some_and(|(_, at)| now.saturating_duration_since(*at) > SLOW_START) {
                if distrust > Duration::ZERO {
                    log::debug!("audio output opened again but does not keep time; trying again in {} s", distrust.as_secs());
                } else {
                    log::warn!("audio output opened again but does not play; trying once more");
                }
                if let Some((stream, _)) = stand_in.opened.take() {
                    discard(stream);
                }
                stand_in.next_try = now + distrust.max(RETRY);
            }
        } else if let Some((stream, _)) = stand_in.opened.take() {
            // It has taken over.
            drop(st);
            log::warn!("audio output opened again");
            drop(reopened.replace(stream));
            took_over = now;
            standing = None;
            health.standing.store(false, Ordering::Relaxed);
        }
    }
}

/// One device callback's worth of samples: drains the queue into `out`,
/// fills the rest with silence, advances the clock and counts a dropout
/// when the queue runs dry mid-stream. With `tap`, what it plays is kept
/// in `tapped` for the sound bus.
fn fill<T>(st: &mut AudioState, out: &mut [T], channels: usize, tap: bool)
where
    T: SizedSample + FromSample<f32>,
{
    st.tapped.clear();
    let gain = if st.muted { 0.0 } else { st.volume * st.volume };
    let silence = T::from_sample(0.0f32);
    st.last_fill = Some(Instant::now());
    if st.paused || !st.primed {
        st.flowing &= st.primed;
        st.last_played = 0;
        out.fill(silence);
        st.peak = [0.0; 2];
        if tap {
            st.tapped.resize(out.len(), 0.0);
        }
        return;
    }
    let available = st.buf.len().min(out.len());
    let available = available - available % channels;
    let mut peak = [0.0f32; 2];
    for (i, slot) in out[..available].iter_mut().enumerate() {
        let s = st.buf.pop_front().unwrap_or(0.0) * gain;
        let p = &mut peak[(i % channels).min(1)];
        *p = p.max(s.abs());
        *slot = T::from_sample(s);
        if tap {
            st.tapped.push(s);
        }
    }
    out[available..].fill(silence);
    if tap {
        st.tapped.resize(out.len(), 0.0);
    }
    if !st.ended {
        let full = available == out.len();
        if !full && st.flowing {
            st.dropouts += 1;
        }
        st.flowing = full;
    }
    // Running dry mid-stream (a slow decoder) holds the clock so the
    // picture waits for the sound; after the end, silence counts.
    let played = if st.ended { out.len() } else { available };
    st.consumed_frames += (played / channels) as u64;
    st.last_played = (played / channels) as u64;
    // Decay so the meter falls smoothly instead of snapping to zero.
    for (held, new) in st.peak.iter_mut().zip(peak) {
        *held = new.max(*held * 0.85);
    }
}

/// The media clock. Audio-driven when the file has audio, wall-clock driven
/// otherwise.
pub enum Clock {
    /// `preroll`: the media has video, so playback holds after open and
    /// after each seek until the first frame is ready.
    Audio { state: Arc<Mutex<AudioState>>, rate: u32, preroll: bool },
    Wall(Mutex<WallClock>),
}

/// Video-only playback. The clock is armed on open and on every seek but
/// only starts running once the first frame is ready (`prime`), so the
/// first frames are not late by however long decoding took to start.
pub struct WallClock {
    base_secs: f64,
    started: Option<Instant>,
    paused: bool,
    primed: bool,
}

impl Clock {
    pub fn wall() -> Self {
        Clock::Wall(Mutex::new(WallClock { base_secs: 0.0, started: None, paused: false, primed: false }))
    }

    pub fn now(&self) -> f64 {
        match self {
            // Frames still in the device buffer have not been heard yet.
            Clock::Audio { state, rate, .. } => held(state).now_at(*rate, Instant::now()),
            Clock::Wall(w) => {
                let w = held(w);
                w.base_secs + w.started.map_or(0.0, |s| s.elapsed().as_secs_f64())
            }
        }
    }

    /// The time, while the clock is running: primed and not paused. Video
    /// can only be late against a running clock.
    pub fn running(&self) -> Option<f64> {
        let running = match self {
            Clock::Audio { state, .. } => {
                let st = held(state);
                st.primed && !st.paused
            }
            Clock::Wall(w) => {
                let w = held(w);
                w.primed && !w.paused
            }
        };
        running.then(|| self.now())
    }

    pub fn set_paused(&self, paused: bool) {
        match self {
            Clock::Audio { state, .. } => held(state).paused = paused,
            Clock::Wall(w) => {
                let mut w = held(w);
                w.paused = paused;
                if let Some(s) = w.started.take() {
                    w.base_secs += s.elapsed().as_secs_f64();
                }
                if !paused && w.primed {
                    w.started = Some(Instant::now());
                }
            }
        }
    }

    /// Jump to `secs`, discarding queued audio. `generation` tags which
    /// decoded samples are still valid.
    pub fn seek(&self, secs: f64, generation: u64) {
        match self {
            Clock::Audio { state, preroll, .. } => {
                let mut st = held(state);
                st.primed = !*preroll;
                st.ended = false;
                st.buf.clear();
                st.flowing = false;
                st.consumed_frames = 0;
                st.base_secs = secs;
                (st.last_fill, st.last_played, st.last_now) = (None, 0, f64::NEG_INFINITY);
                st.generation = generation;
            }
            Clock::Wall(w) => {
                let mut w = held(w);
                w.base_secs = secs;
                w.started = None;
                w.primed = false;
            }
        }
    }

    /// Start a wall clock that is waiting for its first frame.
    pub fn is_primed(&self) -> bool {
        match self {
            Clock::Audio { state, .. } => held(state).primed,
            Clock::Wall(w) => held(w).primed,
        }
    }

    /// Let a clock held for pre-roll run.
    pub fn prime(&self) {
        match self {
            Clock::Audio { state, .. } => held(state).primed = true,
            Clock::Wall(w) => {
                let mut w = held(w);
                if !w.primed {
                    w.primed = true;
                    if !w.paused {
                        w.started = Some(Instant::now());
                    }
                }
            }
        }
    }
}

/// Converts decoded audio (any channel count, any rate) to the device layout
/// and rate.
pub struct Converter {
    src_channels: usize,
    dst_channels: usize,
    resampler: Option<Fft<f32>>,
    /// Interleaved device-layout samples waiting for a full resampler chunk.
    pending: Vec<f32>,
    /// Output frames still to drop to hide the resampler's startup delay.
    skip_frames: usize,
    mixed: Vec<f32>,
    /// Where the resampler writes each chunk: as long as the most it
    /// gives back, made once, so no chunk asks for memory.
    resampled: Vec<f32>,
}

const CHUNK: usize = 1024;

impl Converter {
    pub fn new(src_rate: u32, src_channels: usize, dst_rate: u32, dst_channels: usize) -> Result<Self> {
        let resampler = if src_rate != dst_rate {
            Some(
                Fft::<f32>::new(src_rate as usize, dst_rate as usize, CHUNK, dst_channels, FixedSync::Input)
                    .map_err(|e| anyhow!("creating resampler {src_rate} Hz -> {dst_rate} Hz: {e}"))?,
            )
        } else {
            None
        };
        let skip_frames = resampler.as_ref().map_or(0, |r| r.output_delay());
        let resampled = vec![0.0; resampler.as_ref().map_or(0, |r| r.output_frames_max() * dst_channels)];
        // Room for a chunk's worth at once (what a device's thread feeds
        // it, see `Adapter`), so that thread does not ask for memory.
        // Bigger lots (a decoded packet) grow these once and no more.
        let room = CHUNK * dst_channels * 2;
        Ok(Self { src_channels, dst_channels, resampler, pending: Vec::with_capacity(room), skip_frames, mixed: Vec::with_capacity(room), resampled })
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        if let Some(r) = self.resampler.as_mut() {
            r.reset();
            self.skip_frames = r.output_delay();
        }
    }

    /// Feed interleaved source samples; appends device-ready samples to `out`.
    /// Nothing here asks for memory once its buffers have grown to the
    /// size of what is fed (and `out` has room): the resampler writes
    /// into a buffer kept for it, where it used to make one per chunk.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.mixed.clear();
        remix(input, self.src_channels, self.dst_channels, &mut self.mixed);
        let Some(resampler) = self.resampler.as_mut() else {
            out.extend_from_slice(&self.mixed);
            return;
        };
        self.pending.extend_from_slice(&self.mixed);
        let ch = self.dst_channels;
        let mut offset = 0;
        while self.pending.len() - offset >= CHUNK * ch {
            let chunk = &self.pending[offset..offset + CHUNK * ch];
            offset += CHUNK * ch;
            let adapter = InterleavedSlice::new(chunk, ch, CHUNK).expect("chunk sized to the resampler");
            let room = self.resampled.len() / ch;
            let mut into = InterleavedSlice::new_mut(&mut self.resampled[..], ch, room).expect("room for the most the resampler gives");
            match resampler.process_into_buffer(&adapter, &mut into, None) {
                Ok((_, frames)) => {
                    let data = &self.resampled[..frames * ch];
                    let skip = (self.skip_frames * ch).min(data.len());
                    self.skip_frames -= skip / ch;
                    out.extend_from_slice(&data[skip..]);
                }
                Err(e) => log::error!("resampler: {e}"),
            }
        }
        self.pending.drain(..offset);
    }
}

/// Map `src` channels onto `dst` channels. Symphonia orders channels by
/// position bit: FL, FR, FC, LFE, RL, RR, ...
fn remix(input: &[f32], src: usize, dst: usize, out: &mut Vec<f32>) {
    let frames = input.len() / src.max(1);
    out.reserve(frames * dst);
    if src == dst {
        out.extend_from_slice(&input[..frames * src]);
        return;
    }
    const C: f32 = std::f32::consts::FRAC_1_SQRT_2;
    for f in input.chunks_exact(src) {
        match (src, dst) {
            (1, _) => out.extend(std::iter::repeat_n(f[0], dst)),
            (_, 1) => out.push(f.iter().sum::<f32>() / src as f32),
            (s, 2) if s >= 6 => {
                // ITU-R BS.775 downmix, scaled to stay within [-1, 1].
                let norm = 1.0 / (1.0 + 2.0 * C);
                out.push((f[0] + C * f[2] + C * f[4]) * norm);
                out.push((f[1] + C * f[2] + C * f[5]) * norm);
            }
            _ => out.extend((0..dst).map(|c| f.get(c).copied().unwrap_or(0.0))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_is_duplicated_to_stereo() {
        let mut out = Vec::new();
        remix(&[0.5, -0.25], 1, 2, &mut out);
        assert_eq!(out, vec![0.5, 0.5, -0.25, -0.25]);
    }

    #[test]
    fn surround_downmix_stays_in_range() {
        let mut out = Vec::new();
        remix(&[1.0; 6], 6, 2, &mut out);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|s| (*s - 1.0).abs() < 1e-6), "{out:?}");
    }

    #[test]
    fn resampler_converts_rate_and_drops_startup_delay() {
        let mut conv = Converter::new(44_100, 2, 48_000, 2).unwrap();
        let input = vec![0.1f32; 44_100 * 2];
        let mut out = Vec::new();
        conv.push(&input, &mut out);
        let frames = out.len() / 2;
        // One second in, slightly less than one second out (delay and the
        // trailing partial chunk are held back).
        assert!(frames > 46_000 && frames <= 48_000, "{frames}");
        // After the startup delay a DC input stays DC.
        assert!(out[out.len() / 2..].iter().all(|s| (s - 0.1).abs() < 0.01));
    }

    /// Counts what this thread asks the allocator for, so a test can say
    /// that a stretch of code asked for nothing.
    struct Counting;

    thread_local! {
        static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            // Not while the thread is being torn down, when its locals
            // are gone.
            let _ = ASKED.try_with(|n| n.set(n.get() + 1));
            unsafe { std::alloc::System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
            let _ = ASKED.try_with(|n| n.set(n.get() + 1));
            unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    /// How many times `f` asked for memory, on this thread.
    fn asked(f: impl FnOnce()) -> u64 {
        let before = ASKED.with(std::cell::Cell::get);
        f();
        ASKED.with(std::cell::Cell::get) - before
    }

    /// Once its buffers have grown, converting asks for no memory: as the
    /// demux thread feeds it (a packet at a time, into a buffer it
    /// empties), and as a device's thread does (a chunk at a time).
    #[test]
    fn resampling_asks_for_no_memory_once_under_way() {
        for (packet, from, to, src, dst) in [(1152, 44_100, 48_000, 2, 2), (CHUNK, 48_000, 44_100, 2, 6), (4096, 96_000, 48_000, 6, 2)] {
            let mut conv = Converter::new(from, src, to, dst).unwrap();
            let input = vec![0.1f32; packet * src];
            let mut out: Vec<f32> = Vec::new();
            // The first packets size everything.
            for _ in 0..8 {
                conv.push(&input, &mut out);
            }
            assert!(!out.is_empty(), "nothing converted from {from} to {to}");
            let most = out.capacity();
            out.clear();
            let mut frames = 0;
            let n = asked(|| {
                for _ in 0..200 {
                    conv.push(&input, &mut out);
                    frames += out.len() / dst;
                    out.clear();
                }
            });
            assert_eq!(n, 0, "converting {from} Hz x{src} to {to} Hz x{dst} asked for memory {n} times");
            assert_eq!(out.capacity(), most);
            // And it still converts: about `to / from` frames out per frame in.
            let expected = 200.0 * packet as f64 * to as f64 / from as f64;
            assert!((frames as f64 - expected).abs() < expected * 0.02, "{frames} frames out, about {expected} expected");
        }
    }

    /// A device's thread, playing a queue of another rate and layout
    /// through the adapter, plays within the room made when the adapter
    /// was: none of its buffers grows. (What `play` asks of the sound
    /// bus is not counted here; other tests switch the bus on and off.)
    #[test]
    fn a_device_of_another_rate_is_fed_within_the_room_made_for_it() {
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.5, 48_000 * 2 * 4).collect());
        let mut adapter = Adapter::new(48_000, 2, 44_100, 6).unwrap();
        let room = |a: &Adapter| (a.block.capacity(), a.converted.capacity(), a.ready.capacity(), a.converter.mixed.capacity(), a.converter.pending.capacity(), a.converter.resampled.capacity());
        let before = room(&adapter);
        let mut out = vec![0.0f32; 441 * 6];
        for _ in 0..200 {
            adapter.play(&mut st, &mut out, Duration::ZERO);
        }
        assert_eq!(room(&adapter), before, "a buffer grew on the device's thread");
        assert!(out.iter().any(|s| *s != 0.0), "nothing played");
    }
}

#[cfg(test)]
mod alsa_list_tests {
    use super::is_alsa_output;

    #[test]
    fn alsa_lists_each_output_once() {
        // What ALSA lists on a Raspberry Pi 5 with two HDMI ports.
        let listed = [
            "default", "pipewire", "pulse", "sysdefault:CARD=vc4hdmi0", "hdmi:CARD=vc4hdmi0,DEV=0", "hw:CARD=vc4hdmi0,DEV=0",
            "plughw:CARD=vc4hdmi0,DEV=0", "dmix:CARD=vc4hdmi0,DEV=0", "plughw:CARD=vc4hdmi1,DEV=0", "hw:CARD=1,DEV=0",
        ];
        let kept: Vec<_> = listed.into_iter().filter(|id| is_alsa_output(id)).collect();
        assert_eq!(kept, ["plughw:CARD=vc4hdmi0,DEV=0", "plughw:CARD=vc4hdmi1,DEV=0"]);
    }
}

#[cfg(test)]
mod feed_tests {
    use super::*;

    fn feed(queued: usize) -> Feed {
        let state = Arc::new(Mutex::new(AudioState::new(1.0, false, std::iter::repeat_n(0.5, queued).collect())));
        Feed { state, health: Arc::default(), serial: 0, asked: 0, since: None, adapter: None, channels: 2, rate: 48_000 }
    }

    /// The device's thread does not wait on a lock that stays held: that
    /// block is silence, counted, and the queue and clock are as they were.
    #[test]
    fn a_block_asked_for_while_the_queue_is_held_is_silence_and_nothing_is_lost() {
        let mut feed = feed(960 * 2 * 2);
        let (locked, is_locked) = mpsc::channel();
        let holder = std::thread::spawn({
            let state = feed.state.clone();
            move || {
                let _st = state.lock().unwrap();
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        is_locked.recv().unwrap();
        let mut out = [1.0f32; 960 * 2];
        let began = Instant::now();
        feed.block(&mut out, Duration::ZERO);
        assert!(began.elapsed() < Duration::from_millis(100), "waited {:?} for the lock", began.elapsed());
        assert!(out.iter().all(|s| *s == 0.0), "silence");
        assert_eq!((feed.health.waited.load(Ordering::Relaxed), feed.health.skipped.load(Ordering::Relaxed)), (1, 1));
        holder.join().unwrap();
        {
            let st = feed.state.lock().unwrap();
            assert_eq!((st.buf.len(), st.consumed_frames, st.dropouts), (960 * 2 * 2, 0, 0), "nothing played, nothing dropped");
        }

        // Free again, the sound carries on from where it was.
        feed.block(&mut out, Duration::ZERO);
        assert!(out.iter().all(|s| *s == 0.5), "{:?}", &out[..4]);
        let st = feed.state.lock().unwrap();
        assert_eq!((st.buf.len(), st.consumed_frames), (960 * 2, 960));
        assert_eq!(feed.health.skipped.load(Ordering::Relaxed), 1);
    }

    /// Playing a block asks for no memory once the output is open: the
    /// queue and the block kept for the sound bus have their room already.
    /// A stream opened in place of a lost one takes over with its second
    /// block; after a device that did not keep time, not until it has
    /// kept time itself.
    #[test]
    fn a_stream_opened_after_one_that_did_not_keep_time_is_on_probation() {
        for (wary, takes_over) in [(false, true), (true, false)] {
            let mut f = feed(48_000);
            f.serial = 2;
            {
                let mut st = held(&f.state);
                (st.stream, st.heir, st.wary) = (1, Some(2), wary);
            }
            let mut out = [0.0f32; 960];
            f.block(&mut out, Duration::ZERO);
            f.block(&mut out, Duration::ZERO);
            assert_eq!(held(&f.state).stream == 2, takes_over, "wary: {wary}");
        }
    }

    #[test]
    fn a_block_fits_the_room_made_when_the_output_opened() {
        let feed = feed(0);
        {
            // As `AudioOutput::open` does.
            let mut st = feed.state.lock().unwrap();
            st.buf.reserve(48_000 * 2);
            st.tapped.reserve(48_000);
            st.buf.extend(std::iter::repeat_n(0.5, 48_000));
        }
        let room = |feed: &Feed| {
            let st = feed.state.lock().unwrap();
            (st.buf.capacity(), st.tapped.capacity())
        };
        let before = room(&feed);
        let mut out = [0.0f32; 960 * 2];
        for _ in 0..10 {
            let mut st = feed.state.lock().unwrap();
            fill(&mut st, &mut out, 2, true);
            assert_eq!(st.tapped.len(), out.len());
        }
        assert_eq!(room(&feed), before);
    }
}

#[cfg(test)]
mod lost_output_tests {
    use super::*;

    /// With no device asking for sound, the stand-in plays the queue in
    /// real time: the clock runs and the decoder's queue drains.
    #[test]
    fn the_clock_runs_on_while_the_output_is_lost() {
        let ms = Duration::from_millis;
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.1, 48_000 * 2).collect());
        let t0 = Instant::now();
        let mut stand_in = StandIn::new(1, t0);
        for tick in 1..=50 {
            stand_in.play(&mut st, t0 + ms(10 * tick), 48_000, 2);
        }
        assert_eq!(st.consumed_frames, 24_000, "half a second played");
        assert_eq!(st.buf.len(), 48_000);
        assert_eq!(st.latency_frames, 0, "nothing waits in a device");
        // Between blocks the clock runs on by at most the last one.
        let now = st.now_at(48_000, t0 + ms(500));
        assert!((0.5..=0.5101).contains(&now), "{now}");
        assert_eq!(st.dropouts, 0);
    }

    /// Odd tick lengths lose no part of a frame, and a stall is not made
    /// up for in one burst.
    #[test]
    fn the_stand_in_keeps_time_across_uneven_ticks() {
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.1, 44_100 * 4).collect());
        let t0 = Instant::now();
        let mut stand_in = StandIn::new(1, t0);
        for tick in 1..=300u64 {
            stand_in.play(&mut st, t0 + Duration::from_micros(3_333 * tick), 44_100, 2);
        }
        let expected = 44_100.0 * 0.9999;
        assert!((st.consumed_frames as f64 - expected).abs() <= 1.0, "{}", st.consumed_frames);
        let before = st.consumed_frames;
        stand_in.play(&mut st, t0 + Duration::from_secs(10), 44_100, 2);
        assert_eq!(st.consumed_frames - before, 4_410, "at most a tenth of a second at once");
    }

    /// What a supervisor's looks, a tenth of a second apart, make of a
    /// stream that asks for `per_look` microseconds of sound between them.
    fn kept(per_look: impl Fn(u64) -> u64, looks: u64) -> bool {
        let (t0, mut pace, mut asked) = (Instant::now(), Pace::default(), 0);
        (1..=looks).all(|look| {
            asked += per_look(look);
            pace.keeps_time(t0 + Duration::from_millis(100 * look), asked)
        })
    }

    /// A device on its own clock, blocks landing unevenly, keeps time.
    #[test]
    fn a_steady_device_keeps_time() {
        assert!(kept(|_| 100_000, 600));
        assert!(kept(|look| if look % 2 == 0 { 200_000 } else { 0 }, 600), "blocks twice as long as a look");
        assert!(kept(|_| 99_000, 600), "a clock a hundredth slow");
    }

    /// One that takes sound in bursts, two thirds of real time in all,
    /// does not, and is found out within a window or so.
    #[test]
    fn a_device_that_takes_sound_too_slowly_does_not_keep_time() {
        assert!(!kept(|look| if look % 3 == 0 { 0 } else { 100_000 }, 45));
        assert!(kept(|look| if look % 3 == 0 { 0 } else { 100_000 }, 29), "not judged before a whole window is known");
    }

    /// A short gap, such as one late block, is not held against a device
    /// that otherwise keeps time.
    #[test]
    fn one_late_block_is_forgiven() {
        assert!(kept(|look| if (100..103).contains(&look) { 0 } else { 100_000 }, 600));
    }

    /// The pause and the wait for a first picture hold the stand-in's
    /// clock as they hold a device's.
    #[test]
    fn the_stand_in_holds_while_paused() {
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.1, 9_600).collect());
        st.paused = true;
        let t0 = Instant::now();
        let mut stand_in = StandIn::new(1, t0);
        stand_in.play(&mut st, t0 + Duration::from_millis(50), 48_000, 2);
        assert_eq!((st.consumed_frames, st.buf.len()), (0, 9_600));
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;

    /// A queue filled for a 48 kHz stereo device plays through a 44.1 kHz
    /// mono one: the same sound, with the clock moving at the queue's rate.
    #[test]
    fn a_queue_plays_through_a_device_of_another_rate_and_layout() {
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.5, 48_000 * 2 * 2).collect());
        let mut adapter = Adapter::new(48_000, 2, 44_100, 1).unwrap();
        let mut out = [0.0f32; 441];
        for _ in 0..100 {
            adapter.play(&mut st, &mut out, Duration::ZERO);
        }
        // A second of the device's time is a second of the queue's, give
        // or take the blocks converted ahead.
        let played = st.consumed_frames as f64;
        assert!((48_000.0..48_000.0 + 4.0 * CHUNK as f64).contains(&played), "{played}");
        assert!(out.iter().all(|s| (s - 0.5).abs() < 0.01), "{out:?}");
        assert_eq!(st.dropouts, 0);
    }

    /// The same rate with more channels needs no resampling.
    #[test]
    fn a_stereo_queue_plays_through_a_surround_device() {
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.5, 48_000 * 2).collect());
        let mut adapter = Adapter::new(48_000, 2, 48_000, 6).unwrap();
        let mut out = [1.0f32; 480 * 6];
        adapter.play(&mut st, &mut out, Duration::ZERO);
        assert_eq!(out[..6], [0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(st.consumed_frames, CHUNK as u64, "a block of the queue");
    }

    /// Paused, the device gets silence and the clock holds.
    #[test]
    fn a_pause_reaches_the_device() {
        let mut st = AudioState::new(1.0, false, std::iter::repeat_n(0.5, 48_000 * 2).collect());
        st.paused = true;
        let mut adapter = Adapter::new(48_000, 2, 44_100, 2).unwrap();
        let mut out = [1.0f32; 882];
        adapter.play(&mut st, &mut out, Duration::ZERO);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(st.consumed_frames, 0);
    }
}

#[cfg(test)]
mod dropout_tests {
    use super::*;

    fn state(queued: usize) -> AudioState {
        AudioState::new(1.0, false, std::iter::repeat_n(0.1, queued).collect())
    }

    /// Between device blocks the clock runs on the wall clock, by no more
    /// than the last block played, and never backwards.
    #[test]
    fn the_clock_moves_smoothly_between_device_blocks() {
        let ms = |n: u64| std::time::Duration::from_millis(n);
        let mut st = state(0);
        let t0 = Instant::now();
        // A 20 ms block (960 frames at 48 kHz) heard from 1 s in.
        (st.consumed_frames, st.last_played, st.last_fill) = (48_000, 960, Some(t0));
        assert_eq!(st.now_at(48_000, t0), 1.0);
        assert!((st.now_at(48_000, t0 + ms(8)) - 1.008).abs() < 1e-9, "moves between blocks");
        assert!((st.now_at(48_000, t0 + ms(50)) - 1.020).abs() < 1e-9, "never past the block");
        // The next block lands a little early: the clock holds, not steps back.
        (st.consumed_frames, st.last_fill) = (48_960, Some(t0 + ms(19)));
        assert!((st.now_at(48_000, t0 + ms(19)) - 1.020).abs() < 1e-9);
        assert!((st.now_at(48_000, t0 + ms(25)) - 1.026).abs() < 1e-9);
        // Latency jitter that would move it back is held.
        st.latency_frames = 480;
        assert!((st.now_at(48_000, t0 + ms(25)) - 1.026).abs() < 1e-9);
    }

    #[test]
    fn the_clock_holds_while_paused_dry_or_not_yet_heard() {
        let ms = |n: u64| std::time::Duration::from_millis(n);
        let t0 = Instant::now();
        let mut st = state(0);
        (st.consumed_frames, st.last_played, st.last_fill, st.paused) = (48_000, 960, Some(t0), true);
        assert_eq!(st.now_at(48_000, t0 + ms(10)), 1.0, "paused");
        let mut st = state(0);
        (st.consumed_frames, st.last_played, st.last_fill, st.primed) = (48_000, 960, Some(t0), false);
        assert_eq!(st.now_at(48_000, t0 + ms(10)), 1.0, "waiting for the first frame");
        let mut st = state(0);
        (st.consumed_frames, st.latency_frames, st.last_played, st.last_fill) = (960, 1920, 960, Some(t0));
        assert_eq!(st.now_at(48_000, t0 + ms(10)), 0.0, "still in the device buffer");
        // A block that ran dry: only what it played counts.
        let mut st = state(4);
        let mut out = [0.0f32; 8];
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.last_played, 2);
        let at = st.last_fill.unwrap();
        assert!((st.now_at(1000, at + ms(100)) - 0.004).abs() < 1e-9, "2 frames + 2 frames at 1 kHz");
    }

    #[test]
    fn running_dry_mid_stream_is_a_dropout() {
        let mut st = state(6);
        let mut out = [0.0f32; 4];
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 0);
        // Two samples left for four slots: a gap the listener hears.
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 1);
        // Still dry: the same gap, not a new one.
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 1);
        st.buf.extend([0.1; 8]);
        fill(&mut st, &mut out, 2, false);
        fill(&mut st, &mut out, 2, false);
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 2);
    }

    #[test]
    fn waiting_for_the_first_audio_and_the_end_are_not_dropouts() {
        let mut out = [0.0f32; 4];
        // Nothing queued yet after open or a seek.
        let mut st = state(0);
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 0);
        // A seek empties a flowing queue and pre-rolls.
        let mut st = state(4);
        fill(&mut st, &mut out, 2, false);
        st.primed = false;
        st.buf.clear();
        fill(&mut st, &mut out, 2, false);
        st.primed = true;
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 0);
        // The end of the file.
        let mut st = state(4);
        fill(&mut st, &mut out, 2, false);
        st.ended = true;
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 0);
    }

    #[test]
    fn a_pause_is_not_a_dropout() {
        let mut st = state(8);
        let mut out = [0.0f32; 4];
        fill(&mut st, &mut out, 2, false);
        st.paused = true;
        fill(&mut st, &mut out, 2, false);
        st.paused = false;
        fill(&mut st, &mut out, 2, false);
        assert_eq!(st.dropouts, 0);
    }
}
