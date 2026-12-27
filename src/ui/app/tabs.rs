//! The open tabs, each a file ready to play, and which one is on screen.

use std::path::PathBuf;

use super::loaded::Loaded;
use crate::media::Engine;

/// Each open tab keeps a decoder, an audio stream and a few frames alive.
pub(super) const MAX_TABS: usize = 8;

/// One open file, ready to play: tabs keep several cued at once so the next
/// one starts without loading.
pub(super) struct Tab {
    pub(super) path: PathBuf,
    /// Its playlist entry, while that entry exists. For the active tab,
    /// `Tabs::current` is authoritative.
    pub(super) track: Option<usize>,
    /// Playback state of every tab except the active one, whose state lives
    /// in `MediaPlayer::shown`, which the rest of the UI reads.
    pub(super) parked: Option<Loaded>,
    /// The open under way that fills this tab, while there is one: its
    /// file is opened on a background thread and arrives when it is ready.
    pub(super) opening: Option<TabOpening>,
}

/// A tab's file on its way (see `MediaPlayer::open_tab`).
pub(super) struct TabOpening {
    /// Which open this is (`MediaPlayer::opens` when it was asked for).
    pub(super) seq: u64,
    /// Where it starts: what the session saves for the tab until then.
    pub(super) start_at: f64,
    /// It replaces a file already open in the tab (the sound device
    /// changed), and takes over where that one is when it arrives.
    pub(super) reopen: bool,
    /// Whether it plays when it arrives, if it is on screen by then.
    pub(super) play: bool,
}

#[derive(Default)]
pub(super) struct Tabs {
    /// Open tabs, left to right.
    pub(super) open: Vec<Tab>,
    /// The tab on screen; `None` exactly when there are none.
    pub(super) active: Option<usize>,
    /// The active tab's playlist entry.
    pub(super) current: Option<usize>,
}

impl Tabs {
    pub(super) fn is_full(&self) -> bool {
        self.open.len() >= MAX_TABS
    }

    /// Tab `t`'s playlist entry.
    pub(super) fn track(&self, t: usize) -> Option<usize> {
        if self.active == Some(t) { self.current } else { self.open[t].track }
    }

    /// Tab `t`'s playlist entry, to change.
    pub(super) fn track_mut(&mut self, t: usize) -> &mut Option<usize> {
        if self.active == Some(t) { &mut self.current } else { &mut self.open[t].track }
    }

    /// An entry was inserted into the playlist at `ix`: every tab stays on
    /// its file.
    pub(super) fn entry_inserted(&mut self, ix: usize) {
        for t in 0..self.open.len() {
            if let Some(c) = self.track_mut(t)
                && *c >= ix
            {
                *c += 1;
            }
        }
    }

    /// The files open, left to right.
    pub(super) fn paths(&self) -> Vec<PathBuf> {
        self.open.iter().map(|t| t.path.clone()).collect()
    }

    /// The players of the tabs not on screen.
    pub(super) fn parked_players(&self) -> impl Iterator<Item = &Box<dyn Engine>> {
        self.open.iter().filter_map(|t| t.parked.as_ref().and_then(|l| l.player.as_ref()))
    }

    /// The players of the tabs not on screen, to change.
    pub(super) fn parked_players_mut(&mut self) -> impl Iterator<Item = &mut Box<dyn Engine>> {
        self.open.iter_mut().filter_map(|t| t.parked.as_mut().and_then(|l| l.player.as_mut()))
    }

    /// The tab `by` along from the active one, wrapping.
    pub(super) fn step(&self, by: isize) -> Option<usize> {
        let a = self.active?;
        let len = self.open.len() as isize;
        Some((a as isize + by).rem_euclid(len) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(tracks: &[Option<usize>], active: usize) -> Tabs {
        let open = tracks.iter().map(|&track| Tab { path: PathBuf::from("/a.mp4"), track, parked: None, opening: None }).collect();
        Tabs { open, active: Some(active), current: tracks[active] }
    }

    #[test]
    fn the_active_tabs_entry_is_the_current_one() {
        let mut t = tabs(&[Some(0), Some(3)], 0);
        t.current = Some(5);
        assert_eq!((t.track(0), t.track(1)), (Some(5), Some(3)));
        *t.track_mut(1) = Some(4);
        assert_eq!(t.open[1].track, Some(4));
    }

    #[test]
    fn tabs_follow_their_entries_when_one_is_inserted_before_them() {
        let mut t = tabs(&[Some(0), Some(2), None], 1);
        t.entry_inserted(1);
        assert_eq!((t.track(0), t.track(1), t.track(2)), (Some(0), Some(3), None));
        assert_eq!(t.current, Some(3), "the active tab's entry moves too");
    }

    #[test]
    fn stepping_through_tabs_wraps() {
        let t = tabs(&[Some(0), Some(1), Some(2)], 0);
        assert_eq!((t.step(1), t.step(-1)), (Some(1), Some(2)));
        assert_eq!(Tabs::default().step(1), None, "no tabs");
        assert!(!t.is_full());
    }
}
