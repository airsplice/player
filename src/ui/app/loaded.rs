//! A file's playback state: its player and the pictures GPUI draws for it.

use std::sync::Arc;

use gpui::{RenderImage, Window};

use crate::media::{Image, Player};

/// A file's playback state, whether on screen or parked in a tab.
#[derive(Default)]
pub(super) struct Loaded {
    pub(super) player: Option<Player>,
    pub(super) frame: Option<Arc<RenderImage>>,
    pub(super) cover: Option<Arc<RenderImage>>,
    pub(super) error: Option<String>,
    pub(super) ended: bool,
}

impl Loaded {
    pub(super) fn release(self, window: &mut Window) {
        for image in [self.frame, self.cover].into_iter().flatten() {
            let _ = window.drop_image(image);
        }
    }

    /// Swap in the newest frame its player has decoded, if any, freeing
    /// the one it replaces.
    pub(super) fn pick_up_frame(&mut self, window: &mut Window) {
        if let Some(frame) = self.player.as_ref().and_then(Player::take_frame)
            && let Some(old) = self.frame.replace(to_render_image(frame.width, frame.height, frame.bgra))
        {
            let _ = window.drop_image(old);
        }
    }

    /// Whether it is open with sound, so holds a stream on the audio
    /// output device.
    pub(super) fn has_sound(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.info.audio.is_some())
    }
}

pub(super) fn to_render_image(width: u32, height: u32, bgra: Vec<u8>) -> Arc<RenderImage> {
    // GPUI treats the buffer as BGRA regardless of the image type's name.
    let buffer = image::RgbaImage::from_raw(width, height, bgra).expect("frame buffer matches its dimensions");
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

pub(super) fn image_to_render(image: &Image) -> Arc<RenderImage> {
    to_render_image(image.width, image.height, image.bgra.as_ref().clone())
}
