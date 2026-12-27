//! A file's playback state: its player and the pictures GPUI draws for it.

use std::sync::Arc;

use gpui::RenderImage;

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

/// Pictures no longer shown, for the window to free what it holds for
/// them (each window uploads the images it draws). The model only puts
/// them here: it has no window. With no window at all (`None`, as in the
/// model's tests) there is nothing to free and they are just dropped.
#[derive(Default)]
pub(super) struct Bin(Option<Vec<Frame>>);

impl Bin {
    /// A bin a window empties.
    pub(super) fn kept() -> Self {
        Bin(Some(Vec::new()))
    }

    pub(super) fn put(&mut self, frame: Frame) {
        if let Some(frames) = self.0.as_mut() {
            frames.push(frame);
        }
    }

    /// What was put in since it was last emptied.
    pub(super) fn empty(&mut self) -> Vec<Frame> {
        self.0.as_mut().map(std::mem::take).unwrap_or_default()
    }
}

impl Loaded {
    pub(super) fn release(self, bin: &mut Bin) {
        for image in self.frame.into_iter().chain(self.cover.map(Frame::from)) {
            bin.put(image);
        }
    }

    /// Swap in the newest frame its player has decoded, if any, freeing
    /// the one it replaces.
    pub(super) fn pick_up_frame(&mut self, bin: &mut Bin) {
        if let Some(player) = &self.player
            && let Some(frame) = player.take_frame()
            && let Some(old) = self.frame.replace(Frame::new(frame.width, frame.height, frame.picture, Some(player.draw_upscale())))
        {
            bin.put(old);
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
