//! Counts of frames shown and renders made, for the
//! `RUST_LOG=airsplice_player=debug` presentation-rate log and the status
//! bar's warning that playback is not keeping up.

use std::time::{Duration, Instant};

use super::super::perf::{self, PerfWatch};
use crate::media::Engine;

pub(super) struct FrameStats {
    /// Frames shown since `fps_since`.
    pub(super) fps_count: u32,
    pub(super) fps_since: Instant,
    /// Renders since `fps_since`, frames replaced before any render showed
    /// them, the longest gap between renders, and when the last render was.
    pub(super) draw_count: u32,
    pub(super) never_drawn: u32,
    pub(super) longest_gap: Duration,
    pub(super) last_draw: Instant,
    /// The generation of the frame taken but not yet rendered, if any.
    pub(super) frame_pending: Option<u64>,
    /// The player's seek count when the window opened.
    pub(super) window_seeks: u64,
    /// The player's count of frames passed over when the window opened.
    window_lost: u64,
    /// The playback position the last render showed; negative before one.
    pub(super) drawn_position: f64,
    /// Whether the status bar warns that playback is not keeping up, judged
    /// from the counts above once per window.
    pub(super) watch: PerfWatch,
}

impl Default for FrameStats {
    fn default() -> Self {
        Self {
            fps_count: 0,
            fps_since: Instant::now(),
            draw_count: 0,
            never_drawn: 0,
            longest_gap: Duration::ZERO,
            last_draw: Instant::now(),
            frame_pending: None,
            window_seeks: 0,
            window_lost: 0,
            drawn_position: -1.0,
            watch: PerfWatch::default(),
        }
    }
}

impl FrameStats {
    /// Start a new window of render counts, with the player's seek count.
    pub(super) fn start_window(&mut self, seeks: u64) {
        self.window_seeks = seeks;
        self.fps_count = 0;
        self.draw_count = 0;
        self.never_drawn = 0;
        self.longest_gap = Duration::ZERO;
        self.fps_since = Instant::now();
    }

    /// A render, showing `position` when something is open.
    pub(super) fn rendered(&mut self, position: Option<f64>) {
        if let Some(position) = position {
            self.drawn_position = position;
        }
        self.frame_pending = None;
        self.draw_count += 1;
        self.longest_gap = self.longest_gap.max(self.last_draw.elapsed());
        self.last_draw = Instant::now();
    }

    /// A frame of `generation` taken from the player to show.
    pub(super) fn frame_taken(&mut self, generation: u64, paused: bool) {
        // Replacing a frame from before a seek, or while paused (a
        // scrub), is the user moving on, not the renderer falling behind.
        if self.frame_pending == Some(generation) && !paused {
            self.never_drawn += 1;
        }
        self.frame_pending = Some(generation);
        self.fps_count += 1;
    }

    /// Once a window has passed: log its rates, judge the warning from it
    /// and `player`'s counts, and start the next. Whether the warning came
    /// or went.
    pub(super) fn close_window_if_due(&mut self, player: &dyn Engine, pacing: &mut super::pacing::Pacing) -> bool {
        let elapsed = self.fps_since.elapsed();
        if elapsed < perf::WINDOW {
            return false;
        }
        if self.fps_count > 0 {
            let secs = elapsed.as_secs_f64();
            log::debug!(
                "presented {:.1} frames/s, rendered {:.1}/s, {} never rendered, {} passed over, {} refreshes skipped, longest gap {} ms; {}",
                self.fps_count as f64 / secs,
                self.draw_count as f64 / secs,
                self.never_drawn,
                player.lost_frames().saturating_sub(self.window_lost),
                pacing.take_skipped(),
                self.longest_gap.as_millis(),
                crate::media::timing::summary()
            );
        }
        // A few reads and uncontended locks every two seconds;
        // the footer only re-renders when the warning comes or goes.
        let totals = perf::Totals {
            lost_frames: player.lost_frames(),
            dropouts: player.audio_dropouts(),
            behind: player.video_behind(),
            seeking: player.seeks() != self.window_seeks || !player.settled(),
        };
        let changed = self.watch.close(totals, self.never_drawn, self.draw_count, elapsed);
        pacing.take_skipped();
        self.window_lost = player.lost_frames();
        self.start_window(player.seeks());
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_replaced_before_a_render_counts_as_never_drawn_unless_paused() {
        let mut s = FrameStats::default();
        s.frame_taken(1, false);
        s.frame_taken(1, false);
        assert_eq!((s.fps_count, s.never_drawn), (2, 1));
        s.frame_taken(1, true);
        assert_eq!(s.never_drawn, 1, "a scrub while paused");
        s.rendered(Some(3.5));
        assert_eq!((s.frame_pending, s.draw_count, s.drawn_position), (None, 1, 3.5));
        s.frame_taken(1, false);
        assert_eq!(s.never_drawn, 1, "rendered in between");
        s.rendered(None);
        assert_eq!(s.drawn_position, 3.5, "nothing open: kept");
        s.start_window(7);
        assert_eq!((s.fps_count, s.draw_count, s.never_drawn, s.window_seeks), (0, 0, 0, 7));
    }
}
