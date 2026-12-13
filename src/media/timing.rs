//! How long each stage of getting a picture to the screen takes, for the
//! `RUST_LOG=airsplice_player=debug` log: decoding (colour conversion
//! included), the conversion alone, making the window's image from a
//! frame, and building the window's view. Counted with atomics, so timing
//! costs nothing worth measuring; read and reset every log window.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Time spent in one stage, and how many times it ran.
pub struct Stage {
    nanos: AtomicU64,
    count: AtomicU64,
    longest: AtomicU64,
}

impl Stage {
    const fn new() -> Stage {
        Stage { nanos: AtomicU64::new(0), count: AtomicU64::new(0), longest: AtomicU64::new(0) }
    }

    pub fn add(&self, d: Duration) {
        let n = d.as_nanos() as u64;
        self.nanos.fetch_add(n, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.longest.fetch_max(n, Ordering::Relaxed);
    }

    /// Time until the guard is dropped.
    pub fn time(&'static self) -> Timer {
        Timer { stage: self, start: Instant::now() }
    }

    /// Mean and longest milliseconds, and the count, since the last take.
    pub fn take(&self) -> (f64, f64, u64) {
        let (n, c, l) = (self.nanos.swap(0, Ordering::Relaxed), self.count.swap(0, Ordering::Relaxed), self.longest.swap(0, Ordering::Relaxed));
        (if c == 0 { 0.0 } else { n as f64 / c as f64 / 1e6 }, l as f64 / 1e6, c)
    }
}

pub struct Timer {
    stage: &'static Stage,
    start: Instant,
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.stage.add(self.start.elapsed());
    }
}

/// A packet decoded into frames, colour conversion included.
pub static DECODE: Stage = Stage::new();
/// YUV to BGRA alone.
pub static CONVERT: Stage = Stage::new();
/// A frame made into the window's image.
pub static IMAGE: Stage = Stage::new();
/// The window's view built (GPUI lays it out and draws it after).
pub static VIEW: Stage = Stage::new();

/// One line for the log, resetting the counts.
pub fn summary() -> String {
    let part = |name: &str, s: &Stage| {
        let (mean, longest, count) = s.take();
        format!("{name} {mean:.1} ms (longest {longest:.1}, {count}x)")
    };
    [part("decode", &DECODE), part("convert", &CONVERT), part("image", &IMAGE), part("view", &VIEW)].join(", ")
}
