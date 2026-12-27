//! Media engine: demuxing, decoding, audio output and A/V sync.

pub mod audio;
pub mod bus;
pub mod engine;
pub mod mp4_timing;
pub mod opus;
pub mod picture;
pub mod player;
pub mod timing;
pub mod upscale;
pub mod video;

pub use engine::{Engine, OpenOptions, Opener, Source};
pub use player::{EARLY, Image, MediaInfo, Player, Summary, Taken, VideoFrame, probe};
pub use video::Picture;

/// Lock `mutex` whether or not a thread panicked while it held it. The
/// engine's locks guard plain values that are whole after any statement,
/// so what a dead thread left is as good as any other state, and the
/// threads that live on (the window's above all) must not die of it too.
pub(crate) fn held<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The longest the sound device's thread waits for a lock another thread
/// holds. Every holder of the locks it takes does a few assignments or
/// copies a block of samples and lets go, in microseconds at most, so a
/// longer wait means the holder was taken off its processor part way:
/// rather than wait for it to be put back on, the block is given up.
pub(crate) const BRIEFLY: std::time::Duration = std::time::Duration::from_millis(1);

/// Lock `mutex` for the sound device's thread, which must not sleep on a
/// lock: a thread of ordinary priority that holds it may not run again for
/// a long while, and the device runs dry meanwhile. The lock is tried
/// until it is free, for at most [`BRIEFLY`]; `None` if it is not by then.
/// `waited` counts the times it was not free at once.
pub(crate) fn held_briefly<'a, T>(mutex: &'a std::sync::Mutex<T>, waited: &std::sync::atomic::AtomicU64) -> Option<std::sync::MutexGuard<'a, T>> {
    use std::sync::TryLockError;
    let mut since: Option<std::time::Instant> = None;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        match since {
            None => {
                waited.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                since = Some(std::time::Instant::now());
            }
            Some(since) if since.elapsed() >= BRIEFLY => return None,
            Some(_) => {}
        }
        std::hint::spin_loop();
    }
}

/// File extensions offered in the open dialog and accepted from folders.
pub const MEDIA_EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "opus", "wav", "wave", "aif", "aiff", "caf", "mka",
    "mp4", "m4v", "mov", "mkv", "webm", "png", "jpg", "jpeg", "gif", "webp",
];

pub fn is_media_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn a_lock_held_for_long_is_given_up_on_and_one_held_briefly_is_waited_for() {
        let mutex = Arc::new(Mutex::new(0u32));
        let waited = AtomicU64::new(0);
        assert!(held_briefly(&mutex, &waited).is_some());
        assert_eq!(waited.load(Ordering::Relaxed), 0, "free: taken at once");

        // Held for far longer than a block of sound can wait.
        let (locked, is_locked) = std::sync::mpsc::channel();
        let holder = std::thread::spawn({
            let mutex = mutex.clone();
            move || {
                let _guard = mutex.lock().unwrap();
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        is_locked.recv().unwrap();
        let began = Instant::now();
        assert!(held_briefly(&mutex, &waited).is_none(), "given up on");
        let took = began.elapsed();
        assert!(took >= BRIEFLY && took < Duration::from_millis(100), "gave up after {took:?}");
        assert_eq!(waited.load(Ordering::Relaxed), 1);
        holder.join().unwrap();

        // Held for a moment, as its real holders do: waited for.
        let (locked, is_locked) = std::sync::mpsc::channel();
        let holder = std::thread::spawn({
            let mutex = mutex.clone();
            move || {
                let _guard = mutex.lock().unwrap();
                locked.send(()).unwrap();
                let until = Instant::now() + Duration::from_micros(100);
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
            }
        });
        is_locked.recv().unwrap();
        assert!(held_briefly(&mutex, &waited).is_some(), "waited for");
        holder.join().unwrap();
    }
}
