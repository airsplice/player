//! Media engine: demuxing, decoding, audio output and A/V sync.

pub mod audio;
pub mod bus;
pub mod mp4_timing;
pub mod opus;
pub mod picture;
pub mod player;
pub mod timing;
pub mod upscale;
pub mod video;

pub use player::{EARLY, Image, MediaInfo, Player, Source, Summary, Taken, VideoFrame, probe};
pub use video::Picture;

/// Lock `mutex` whether or not a thread panicked while it held it. The
/// engine's locks guard plain values that are whole after any statement,
/// so what a dead thread left is as good as any other state, and the
/// threads that live on (the window's above all) must not die of it too.
pub(crate) fn held<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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
