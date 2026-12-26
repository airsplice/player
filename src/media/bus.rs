//! The sound being played, mixed, for outputs that carry it (network
//! video outputs send the picture with its sound).
//!
//! Each open file plays through its own device stream, and during a
//! dissolve two play at once. While the bus is on, every stream adds what
//! it plays (after volume and mute) at the time it is heard, so the bus
//! holds the mix the speakers make. A reader takes it a little behind real
//! time, once every stream has added its part.
//!
//! Positions are frames since the bus's epoch at its rate. A stream keeps
//! its own cursor and writes block after block at it, so blocks join
//! without gaps however late each callback runs; it moves to where the
//! wall clock says only when it has drifted by more than a block (the
//! first block, after a pause, or a device that stalled).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Channels the bus mixes to: the first two of the device's.
pub const CHANNELS: usize = 2;

/// How far a stream may drift from the wall clock before it moves.
const DRIFT: Duration = Duration::from_millis(20);

/// Seconds of sound the bus holds.
const HOLD_SECS: usize = 2;

/// Sound taken from the bus: interleaved stereo at `rate`, the first frame
/// heard at `at`.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub at: Instant,
    pub rate: u32,
    pub samples: Vec<f32>,
}

pub struct Bus {
    on: AtomicBool,
    state: Mutex<State>,
    /// Times a stream found the bus held as it came to add a block, and
    /// of those the times it left the block out rather than wait on.
    waited: AtomicU64,
    skipped: AtomicU64,
}

struct State {
    epoch: Instant,
    rate: u32,
    ring: Vec<f32>,
    /// The next frame the reader takes; `None` before its first take.
    read: Option<u64>,
}

/// A stream's place on the bus: the frame its next block goes at.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor(Option<(u64, u32)>);

/// The one bus, which every stream adds to.
pub fn bus() -> &'static Bus {
    static BUS: OnceLock<Bus> = OnceLock::new();
    BUS.get_or_init(Bus::new)
}

impl Bus {
    fn new() -> Self {
        Bus {
            on: AtomicBool::new(false),
            state: Mutex::new(State { epoch: Instant::now(), rate: 0, ring: Vec::new(), read: None }),
            waited: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
        }
    }

    /// Whether streams add to it. Off, adding costs one atomic load.
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Switch it on or off. Off, what it held is dropped.
    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
        if !on {
            // The ring is freed once the lock is let go: streams add to
            // the bus from their devices' threads, which do not wait long.
            let ring = {
                let mut st = super::held(&self.state);
                st.rate = 0;
                st.read = None;
                std::mem::take(&mut st.ring)
            };
            drop(ring);
        }
    }

    /// Add a block a stream plays: `samples` interleaved in `channels`
    /// at `rate`, its first frame heard at `heard_at`.
    pub fn add(&self, cursor: &mut Cursor, rate: u32, channels: usize, samples: &[f32], heard_at: Instant) {
        if !self.is_on() || channels == 0 || rate == 0 {
            return;
        }
        let frames = samples.len() / channels;
        // Called on a device's thread, which must not sleep on a lock
        // (see `audio::Feed::block`). The reader holds this one only to
        // copy out what it takes, so it is waited for; held for longer,
        // this block is left out of what the outputs get, and the next
        // goes where it would have.
        let Some(mut st) = super::held_briefly(&self.state, &self.waited) else {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            if let Some((at, _)) = cursor.0.as_mut() {
                *at += frames as u64;
            }
            return;
        };
        if st.rate != rate {
            // The first stream sets the rate. A stream at another rate (a
            // second device) is left out rather than played at the wrong
            // speed.
            if st.rate != 0 && st.read.is_some() {
                return;
            }
            st.rate = rate;
            st.ring = vec![0.0; rate as usize * HOLD_SECS * CHANNELS];
            st.read = None;
            *cursor = Cursor::default();
        }
        let wall = st.frame_at(heard_at);
        let drift = (rate as f64 * DRIFT.as_secs_f64()) as u64;
        let at = match cursor.0 {
            Some((at, r)) if r == rate && at.abs_diff(wall) <= drift => at,
            _ => wall,
        };
        cursor.0 = Some((at + frames as u64, rate));
        let read = st.read.unwrap_or(0);
        let cap = st.ring.len() / CHANNELS;
        for (i, frame) in samples.chunks_exact(channels).enumerate() {
            let pos = at + i as u64;
            // Too late for the reader, or too far ahead to hold.
            if pos < read || pos >= read.max(wall) + cap as u64 / 2 {
                continue;
            }
            let slot = (pos as usize % cap) * CHANNELS;
            let (l, r) = if channels == 1 { (frame[0], frame[0]) } else { (frame[0], frame[1]) };
            st.ring[slot] += l;
            st.ring[slot + 1] += r;
        }
    }

    /// The sound heard up to `until`, from where the last take ended (or
    /// from `until` itself, the first time). `None` while no stream has
    /// set the rate.
    pub fn take(&self, until: Instant) -> Option<Sound> {
        // Room for the sound is made before the lock is taken for the
        // copy: streams add to the bus from their devices' threads, which
        // give a block up rather than wait while this asks for memory.
        let span = |st: &State| {
            let end = st.frame_at(until);
            let cap = (st.ring.len() / CHANNELS) as u64;
            // Never further back than the ring holds.
            (st.read.unwrap_or(end).max(end.saturating_sub(cap / 2)), end, cap)
        };
        let room = {
            let st = super::held(&self.state);
            if st.rate == 0 {
                return None;
            }
            let (start, end, _) = span(&st);
            end.saturating_sub(start) as usize * CHANNELS
        };
        let mut samples = Vec::with_capacity(room);
        let mut st = super::held(&self.state);
        // Switched off in between.
        if st.rate == 0 {
            return None;
        }
        let (start, end, cap) = span(&st);
        for pos in start..end {
            let slot = (pos % cap) as usize * CHANNELS;
            samples.extend_from_slice(&st.ring[slot..slot + CHANNELS]);
            st.ring[slot..slot + CHANNELS].fill(0.0);
        }
        st.read = Some(end.max(start));
        let at = st.epoch + Duration::from_secs_f64(start as f64 / st.rate as f64);
        Some(Sound { at, rate: st.rate, samples })
    }

    /// Blocks left out because the bus was held (see [`Self::add`]).
    pub fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Relaxed)
    }
}

impl State {
    fn frame_at(&self, at: Instant) -> u64 {
        (at.saturating_duration_since(self.epoch).as_secs_f64() * self.rate as f64) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn on() -> Bus {
        let b = Bus::new();
        b.set_on(true);
        b
    }

    #[test]
    fn blocks_join_without_gaps_however_late_each_callback_runs() {
        let b = on();
        let t0 = b.state.lock().unwrap().epoch + ms(100);
        let mut c = Cursor::default();
        // 10 ms blocks at 1 kHz, stereo; the second callback runs 3 ms late.
        b.add(&mut c, 1000, 2, &[1.0; 20], t0);
        b.add(&mut c, 1000, 2, &[1.0; 20], t0 + ms(13));
        assert!(b.take(t0).unwrap().samples.is_empty(), "the first take starts the reader");
        let s = b.take(t0 + ms(20)).unwrap();
        assert_eq!(s.samples, vec![1.0; 40], "twenty frames, no gap and no overlap");
        assert_eq!(s.at, t0);
    }

    /// A device's thread does not wait on a bus that stays held: the
    /// block is left out, and the next goes where it would have gone.
    #[test]
    fn a_block_added_while_the_bus_is_held_is_left_out_without_waiting() {
        let b = std::sync::Arc::new(on());
        let t0 = b.state.lock().unwrap().epoch + ms(100);
        let mut c = Cursor::default();
        b.add(&mut c, 1000, 2, &[1.0; 20], t0);
        assert!(b.take(t0).unwrap().samples.is_empty(), "the first take starts the reader");
        let (locked, is_locked) = std::sync::mpsc::channel();
        let holder = std::thread::spawn({
            let b = b.clone();
            move || {
                let _st = b.state.lock().unwrap();
                locked.send(()).unwrap();
                std::thread::sleep(ms(300));
            }
        });
        is_locked.recv().unwrap();
        let began = Instant::now();
        b.add(&mut c, 1000, 2, &[1.0; 20], t0 + ms(10));
        assert!(began.elapsed() < ms(100), "waited {:?} for the bus", began.elapsed());
        assert_eq!(b.skipped(), 1);
        holder.join().unwrap();
        b.add(&mut c, 1000, 2, &[1.0; 20], t0 + ms(20));
        let s = b.take(t0 + ms(30)).unwrap();
        assert_eq!(s.samples[..20], [1.0; 20], "the first block");
        assert_eq!(s.samples[20..40], [0.0; 20], "the one left out");
        assert_eq!(s.samples[40..], [1.0; 20], "the third, in its place");
    }

    #[test]
    fn two_streams_mix_and_mono_fills_both_sides() {
        let b = on();
        let t0 = b.state.lock().unwrap().epoch + ms(100);
        let (mut a, mut z) = (Cursor::default(), Cursor::default());
        b.add(&mut a, 1000, 2, &[0.25, 0.5].repeat(10), t0);
        b.take(t0);
        b.add(&mut z, 1000, 1, &[0.25; 9], t0 + ms(1));
        let s = b.take(t0 + ms(10)).unwrap();
        assert_eq!(&s.samples[..2], &[0.25, 0.5], "the second starts a frame later");
        assert_eq!(&s.samples[2..4], &[0.5, 0.75]);
        // Taken sound is gone; what nothing played is silence.
        assert_eq!(b.take(t0 + ms(15)).unwrap().samples, vec![0.0; 10]);
    }

    #[test]
    fn a_stream_far_from_the_wall_clock_moves_to_it() {
        let b = on();
        let t0 = b.state.lock().unwrap().epoch + ms(100);
        let mut c = Cursor::default();
        b.add(&mut c, 1000, 2, &[1.0; 20], t0);
        b.take(t0);
        // Paused for half a second, then on again.
        b.add(&mut c, 1000, 2, &[2.0; 20], t0 + ms(500));
        let s = b.take(t0 + ms(510)).unwrap();
        assert_eq!(&s.samples[..20], &[1.0; 20]);
        assert!(s.samples[20..1000].iter().all(|&x| x == 0.0), "silence between");
        assert_eq!(&s.samples[1000..], &[2.0; 20]);
    }

    #[test]
    fn off_it_takes_nothing_and_another_rate_is_left_out() {
        let b = Bus::new();
        let t0 = Instant::now();
        let mut c = Cursor::default();
        b.add(&mut c, 1000, 2, &[1.0; 20], t0);
        assert_eq!(b.take(t0 + ms(10)), None, "off");
        b.set_on(true);
        b.add(&mut c, 1000, 2, &[1.0; 20], t0);
        b.take(t0);
        let mut other = Cursor::default();
        b.add(&mut other, 2000, 2, &[9.0; 40], t0);
        assert!(b.take(t0 + ms(10)).unwrap().samples.iter().all(|&x| x == 1.0));
    }
}
