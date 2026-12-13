//! Which refresh of the display each video frame goes to.
//!
//! While video plays in a window that is being drawn, a frame is taken at
//! each refresh and drawn in it: the newest one due by a cut-off a little
//! ahead of the clock. A timer cannot do this. Two of its takes can fall
//! between two refreshes, so one frame is never drawn, and the next
//! refresh has nothing new: at 60 frames a second on a 60 Hz display that
//! happened several times a second.
//!
//! The video's clock and the display do not keep time with each other, so
//! every so often a frame's time comes within a hair of the cut-off.
//! Scheduling noise would then decide refresh by refresh whether it makes
//! this one or the next, passing over one frame and repeating another each
//! time it flips. So when a frame only just makes a refresh, or only just
//! misses one, the cut-off moves a quarter of a refresh clear of it. It
//! stays within half a refresh of where it started: past that it comes
//! round by a whole refresh, which is the one frame repeated or passed
//! over that the two clocks' drift really costs.

use std::time::{Duration, Instant};

use crate::media::EARLY;

/// Refreshes this far apart are not consecutive: the window was hidden,
/// or drawing stalled.
const STALE: Duration = Duration::from_millis(100);
/// Gaps between refreshes remembered to tell the display's rate.
const GAPS: usize = 8;

pub(super) struct Pacing {
    /// How far ahead of the clock a frame may be and still be taken.
    early: f64,
    last: Option<Instant>,
    /// The latest gaps between refreshes, in seconds.
    gaps: [f64; GAPS],
    next_gap: usize,
    /// Refreshes that came a whole refresh late, for the debug log: the
    /// display showed the frame before for two.
    skipped: u32,
}

impl Default for Pacing {
    fn default() -> Self {
        Self { early: EARLY, last: None, gaps: [1.0 / 60.0; GAPS], next_gap: 0, skipped: 0 }
    }
}

impl Pacing {
    /// The display refreshed at `at`.
    pub(super) fn refreshed(&mut self, at: Instant) {
        if let Some(gap) = self.last.map(|last| at.saturating_duration_since(last)).filter(|gap| *gap < STALE) {
            if gap.as_secs_f64() > 1.5 * self.interval() {
                self.skipped += 1;
            }
            self.gaps[self.next_gap] = gap.as_secs_f64();
            self.next_gap = (self.next_gap + 1) % GAPS;
        }
        self.last = Some(at);
    }

    /// Refreshes skipped since this was last asked.
    pub(super) fn take_skipped(&mut self) -> u32 {
        std::mem::take(&mut self.skipped)
    }

    /// Whether refreshes are arriving, as of `now`: frames are taken at
    /// them. Otherwise (a hidden window) a timer has to take them.
    pub(super) fn live(&self, now: Instant) -> bool {
        self.last.is_some_and(|last| now.saturating_duration_since(last) < STALE)
    }

    /// Seconds between refreshes: the middle of the latest gaps, which a
    /// late or skipped refresh does not move. Only roughly right, from
    /// when each refresh was noticed, which is all its use needs.
    fn interval(&self) -> f64 {
        let mut gaps = self.gaps;
        gaps.sort_by(f64::total_cmp);
        gaps[GAPS / 2]
    }

    /// How far ahead of the clock the frame for this refresh may be.
    pub(super) fn early(&self) -> f64 {
        self.early
    }

    /// The frame for a refresh made the cut-off by `made_by` seconds (if
    /// one did), and the one after it missed by `missed_by` (if there is
    /// one): move the cut-off clear of either that was close.
    pub(super) fn taken(&mut self, made_by: Option<f64>, missed_by: Option<f64>) {
        let interval = self.interval();
        let (close, step) = (interval / 8.0, interval / 4.0);
        if made_by.is_some_and(|by| by < close) {
            self.early += step;
            if self.early > EARLY + interval / 2.0 {
                self.early -= interval;
            }
        } else if missed_by.is_some_and(|by| by < close) {
            self.early -= step;
            if self.early < EARLY - interval / 2.0 {
                self.early += interval;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: f64 = 1.0 / 60.0;

    /// Play `seconds` of video with a frame every `frame` seconds on a
    /// display refreshing every `refresh`, the frames starting `phase`
    /// seconds off the refreshes and each refresh noticed up to `noise`
    /// seconds late. How many refreshes each frame was shown for, in
    /// order; 0 for a frame passed over.
    fn play(frame: f64, refresh: f64, phase: f64, noise: f64, seconds: f64, paced: bool) -> Vec<u32> {
        let mut pacing = Pacing::default();
        let mut shown: Vec<u32> = Vec::new();
        // Frame `n` is due at `n * frame + phase`.
        let mut next = 0usize;
        // A fixed sequence standing in for scheduling noise.
        let mut seed = 0x2545_f491u32;
        let mut wobble = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 1000) as f64 / 1000.0 * noise
        };
        let start = Instant::now();
        for n in 0..(seconds / refresh) as usize {
            let at = n as f64 * refresh + wobble();
            pacing.refreshed(start + Duration::from_secs_f64(at));
            let cutoff = at + if paced { pacing.early() } else { EARLY };
            let due = |i: usize| i as f64 * frame + phase;
            let mut newest = None;
            while due(next) <= cutoff {
                if newest.is_some() {
                    shown.push(0);
                }
                newest = Some(next);
                next += 1;
            }
            match newest {
                Some(_) => shown.push(1),
                None => {
                    if let Some(last) = shown.last_mut() {
                        *last += 1;
                    }
                }
            }
            if paced {
                pacing.taken(newest.map(|i| cutoff - due(i)), Some(due(next) - cutoff));
            }
        }
        shown
    }

    /// Frames not shown for exactly `each` refreshes, leaving out the
    /// first and last, which the test cuts short.
    fn uneven(shown: &[u32], each: u32) -> usize {
        shown[1..shown.len() - 1].iter().filter(|n| **n != each).count()
    }

    #[test]
    fn a_frame_due_right_at_a_refresh_is_not_left_to_chance() {
        // 60 frames a second on a 60 Hz display, each due 4 ms after a
        // refresh: right at the cut-off. Without pacing, noise in when
        // the refresh is noticed passes frames over and repeats others.
        let unpaced = play(REFRESH, REFRESH, EARLY + 0.0005, 0.002, 10.0, false);
        assert!(uneven(&unpaced, 1) > 50, "the test must show the problem: {}", uneven(&unpaced, 1));
        // With it, the cut-off moves clear once and every frame is shown
        // for one refresh.
        let paced = play(REFRESH, REFRESH, EARLY + 0.0005, 0.002, 10.0, true);
        assert!(uneven(&paced, 1) <= 1, "{}", uneven(&paced, 1));
    }

    #[test]
    fn half_rate_video_keeps_two_refreshes_a_frame() {
        let unpaced = play(2.0 * REFRESH, REFRESH, EARLY + 0.0005, 0.002, 10.0, false);
        assert!(uneven(&unpaced, 2) > 50, "the test must show the problem: {}", uneven(&unpaced, 2));
        let paced = play(2.0 * REFRESH, REFRESH, EARLY + 0.0005, 0.002, 10.0, true);
        assert!(uneven(&paced, 2) <= 2, "{}", uneven(&paced, 2));
    }

    #[test]
    fn whatever_the_phase_frames_are_shown_once_each() {
        for step in 0..32 {
            let phase = REFRESH * step as f64 / 32.0;
            let shown = play(REFRESH, REFRESH, phase, 0.002, 5.0, true);
            assert!(uneven(&shown, 1) <= 1, "phase {phase}: {}", uneven(&shown, 1));
        }
    }

    #[test]
    fn drift_costs_one_frame_each_time_it_adds_up_to_a_refresh() {
        // A display a thousandth slow: over 60 seconds the video gains
        // 3.6 refreshes on it, so three or four frames are passed over,
        // and none shown twice.
        let shown = play(REFRESH, REFRESH * 1.001, 0.0, 0.002, 60.0, true);
        let (passed_over, repeated) = (uneven(&shown, 1), shown.iter().filter(|n| **n > 1).count());
        assert!((3..=4).contains(&passed_over), "{passed_over}");
        assert_eq!(repeated, 0);
        // A display a thousandth fast: three or four shown twice, none
        // passed over.
        let shown = play(REFRESH, REFRESH / 1.001, 0.0, 0.002, 60.0, true);
        let (repeated, passed_over) = (uneven(&shown, 1), shown.iter().filter(|n| **n == 0).count());
        assert!((3..=4).contains(&repeated), "{repeated}");
        assert_eq!(passed_over, 0);
    }

    #[test]
    fn the_cut_off_stays_within_half_a_refresh_of_where_it_started() {
        let mut pacing = Pacing::default();
        for _ in 0..100 {
            pacing.taken(Some(0.0), None);
            assert!((pacing.early() - EARLY).abs() <= REFRESH / 2.0 + 1e-9, "{}", pacing.early());
        }
        for _ in 0..100 {
            pacing.taken(None, Some(0.0));
            assert!((pacing.early() - EARLY).abs() <= REFRESH / 2.0 + 1e-9, "{}", pacing.early());
        }
    }

    #[test]
    fn the_refresh_rate_is_told_from_the_gaps_and_a_stall_does_not_move_it() {
        let mut pacing = Pacing::default();
        let start = Instant::now();
        let mut at = start;
        for n in 0..40 {
            // 120 Hz, with every tenth refresh skipped and one long stall.
            at += Duration::from_micros(if n == 20 { 500_000 } else if n % 10 == 9 { 16_666 } else { 8_333 });
            pacing.refreshed(at);
        }
        assert!((pacing.interval() - 1.0 / 120.0).abs() < 1e-4, "{}", pacing.interval());
        // The four skipped refreshes count; the stall is not one.
        assert_eq!(pacing.take_skipped(), 4);
        assert_eq!(pacing.take_skipped(), 0);
        assert!(pacing.live(at + Duration::from_millis(50)));
        assert!(!pacing.live(at + Duration::from_millis(150)));
        assert!(!Pacing::default().live(start));
    }
}
