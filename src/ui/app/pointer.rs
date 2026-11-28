//! What the mouse is dragging, and where the sliders it drags are.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Bounds, Pixels};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Drag {
    Seek,
    Volume,
    /// The playlist pane's right edge.
    Sidebar,
}

/// The playlist pane's width range, in logical pixels.
pub(super) const SIDEBAR_WIDTH: std::ops::RangeInclusive<f32> = 160.0..=560.0;

/// How often a drag on the seek bar seeks.
const SCRUB_INTERVAL: Duration = Duration::from_millis(60);

/// A playlist pane width, within its range.
pub(super) fn sidebar_width(width: f32) -> f32 {
    width.clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end())
}

/// Where `x` is across `bounds`, 0 to 1; `None` before they are laid out.
fn fraction_in(bounds: Option<Bounds<Pixels>>, x: Pixels) -> Option<f64> {
    let b = bounds?;
    let w = f32::from(b.size.width);
    (w > 0.0).then(|| (f32::from(x - b.origin.x) / w).clamp(0.0, 1.0) as f64)
}

pub(super) struct Pointer {
    pub(super) drag: Option<Drag>,
    /// Where the seek bar is held, 0 to 1, while it is dragged.
    pub(super) drag_fraction: f64,
    /// When the last seek of a drag on the seek bar was made.
    pub(super) last_drag_seek: Instant,
    /// The sliders' tracks, recorded as they are laid out.
    pub(super) seek_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) volume_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Default for Pointer {
    fn default() -> Self {
        Self { drag: None, drag_fraction: 0.0, last_drag_seek: Instant::now(), seek_bounds: Rc::default(), volume_bounds: Rc::default() }
    }
}

impl Pointer {
    /// Where `x` is along the seek bar.
    pub(super) fn seek_fraction(&self, x: Pixels) -> Option<f64> {
        fraction_in(self.seek_bounds.get(), x)
    }

    /// Where `x` is along the volume slider.
    pub(super) fn volume_fraction(&self, x: Pixels) -> Option<f64> {
        fraction_in(self.volume_bounds.get(), x)
    }

    /// Whether a drag on the seek bar should seek now: at most every
    /// [`SCRUB_INTERVAL`], unless `force`.
    pub(super) fn scrub_due(&self, force: bool) -> bool {
        force || self.last_drag_seek.elapsed() > SCRUB_INTERVAL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn a_slider_maps_the_mouse_to_a_fraction_of_its_track() {
        let p = Pointer::default();
        assert_eq!(p.seek_fraction(px(50.)), None, "not laid out yet");
        p.seek_bounds.set(Some(Bounds::new(point(px(100.), px(0.)), size(px(200.), px(4.)))));
        assert_eq!(p.seek_fraction(px(150.)), Some(0.25));
        assert_eq!((p.seek_fraction(px(0.)), p.seek_fraction(px(900.))), (Some(0.0), Some(1.0)), "held to the ends");
        assert!(p.scrub_due(true));
        assert_eq!((sidebar_width(20.), sidebar_width(300.), sidebar_width(900.)), (160., 300., 560.));
    }
}
