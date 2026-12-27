//! Opening a file off the window's thread.
//!
//! Opening reads and probes the container, sets up the decoders, opens the
//! sound device and, for an MP4, reads its index: tens of milliseconds for
//! a small file on a fast disk, far longer for a long film or a slow one.
//! So an entry asked for (a key, a click, a remote's Play) and the entry
//! preloaded are opened on a background thread, from an [`OpenSpec`] that
//! holds all it needs, and handed back paused when ready.

use std::path::PathBuf;

use super::loaded::{Loaded, image_to_render};
use crate::media::{OpenOptions, Opener};
use crate::ui::format::file_name;

/// An entry asked for, while it is being opened.
pub(super) struct Opening {
    /// Which open this is (`MediaPlayer::opens` when it was asked for).
    pub(super) seq: u64,
    pub(super) ix: usize,
    pub(super) path: PathBuf,
    /// Whether it plays once on screen, or waits paused. A pause or play
    /// asked for while it opens changes this.
    pub(super) autoplay: bool,
    pub(super) start_at: f64,
    /// Dissolve into it from what is on screen, if the entry dissolves.
    pub(super) dissolve: bool,
}

/// All that opening a file takes, so it can be done on any thread.
pub(super) struct OpenSpec {
    /// What opens it: the playback engine in the app, a fake in tests.
    pub(super) opener: Opener,
    pub(super) path: PathBuf,
    /// The sound output device's stable id; `None` for the system's.
    pub(super) audio: Option<String>,
    pub(super) volume: f32,
    pub(super) muted: bool,
    /// The largest size the picture is shown at.
    pub(super) limit: Option<(u32, u32)>,
    pub(super) upscaling: bool,
    /// How long a still shows.
    pub(super) still: Option<f64>,
    pub(super) start_at: f64,
    /// For a tab that is not on screen, or the entry preloaded: only the
    /// frame it is cued on (and one more) is kept decoded.
    pub(super) background: bool,
}

impl OpenSpec {
    /// Open the file, paused. One that cannot be opened says why.
    pub(super) fn open(self) -> Loaded {
        let options = OpenOptions { audio: self.audio.clone(), volume: self.volume, muted: self.muted, limit: self.limit };
        match (self.opener)(&self.path, &options) {
            Ok(mut player) => {
                // Paused before anything else, so none of its sound is
                // heard until it is put on screen.
                player.set_paused(true);
                player.set_upscaling(self.upscaling);
                player.set_still_duration(self.still);
                let cover = player.info().cover.as_ref().map(image_to_render);
                let error = (player.info().video_unsupported.clone().map(|why| format!("Playing audio only: {why}")))
                    .or_else(|| player.info().audio_unavailable.clone().map(|why| format!("Playing without sound: {why}")));
                if self.start_at > 0.0 {
                    player.seek(self.start_at);
                }
                if self.background {
                    player.set_background(true);
                }
                Loaded { player: Some(player), cover, error, ..Default::default() }
            }
            Err(e) => Loaded { error: Some(format!("Can't play {}: {e:#}", file_name(&self.path))), ..Default::default() },
        }
    }
}
