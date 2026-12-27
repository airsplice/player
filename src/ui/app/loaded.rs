//! A file's playback state: its player and the pictures GPUI draws for it.

use std::sync::Arc;

use gpui::{RenderImage, Window};

use crate::media::{Engine, Image};
use crate::ui::frame::{self, Frame};

/// A file's playback state, whether on screen or parked in a tab.
#[derive(Default)]
pub(super) struct Loaded {
    /// The engine playing it: a `media::Player` in the app.
    pub(super) player: Option<Box<dyn Engine>>,
    pub(super) frame: Option<Frame>,
    pub(super) cover: Option<Arc<RenderImage>>,
    pub(super) error: Option<String>,
    pub(super) ended: bool,
}

impl Loaded {
    pub(super) fn release(self, window: &mut Window) {
        for image in self.frame.into_iter().chain(self.cover.map(Frame::from)) {
            image.release(window);
        }
    }

    /// Swap in the newest frame its player has decoded, if any, freeing
    /// the one it replaces.
    pub(super) fn pick_up_frame(&mut self, window: &mut Window) {
        if let Some(player) = &self.player
            && let Some(frame) = player.take_frame()
            && let Some(old) = self.frame.replace(Frame::new(frame.width, frame.height, frame.picture, Some(player.draw_upscale())))
        {
            old.release(window);
        }
    }

    /// Whether it is open with sound, so holds a stream on the audio
    /// output device.
    pub(super) fn has_sound(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.info().audio.is_some())
    }
}

pub(super) fn image_to_render(image: &Image) -> Arc<RenderImage> {
    frame::image(image.width, image.height, image.bgra.as_ref().clone())
}
