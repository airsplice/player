//! Video sent to other apps and over the network (see `crate::output`):
//! which outputs are switched on, the size they are composed at, why one
//! could not start, and handing the presenter what is on air.

use std::collections::HashMap;

use super::*;
use crate::output::{self, Kind, Mixer, Pixels, Shower, Sink};
use crate::ui::presenter::{Entry, OnAir};
use crate::ui::session::SharingSession;

/// What starts an output: `output::open` in the app; tests put in their
/// own so they open nothing.
pub(super) type Opener = fn(Kind, &str) -> anyhow::Result<Box<dyn Sink>>;

impl Pixels for RenderImage {
    fn size(&self) -> (u32, u32) {
        let s = RenderImage::size(self, 0);
        (s.width.0 as u32, s.height.0 as u32)
    }
    fn bgra(&self) -> &[u8] {
        self.as_bytes(0).unwrap_or(&[])
    }
}

pub(super) struct Sharing {
    /// The outputs switched on, in the settings' order.
    pub(super) chosen: Vec<Kind>,
    pub(super) size: (u32, u32),
    /// Why an output switched on is not running.
    pub(super) problems: HashMap<Kind, String>,
    /// Outputs that stopped because a thread of theirs died, and which
    /// thread: the status bar says so until each is switched off or
    /// started again.
    pub(super) died: Vec<(Kind, String)>,
    mixer: Mixer,
    /// Set by the app, never by tests, unless a test puts in its own.
    opener: Option<Opener>,
    /// The name this player shares under, held while it runs, and the name
    /// it was claimed for (the playlist's, or the player's own).
    pub(super) name: crate::output::name::Claimed,
    base: String,
    /// Where names are claimed; `None` (tests) takes the name as it is.
    names: Option<std::path::PathBuf>,
}

impl Sharing {
    pub(super) fn new(s: &SharingSession) -> Self {
        let chosen = Kind::available()
            .into_iter()
            .filter(|k| match k {
                Kind::Syphon => s.syphon,
                Kind::Spout => s.spout,
                Kind::Omt => s.omt,
            })
            .collect();
        let size = output::SIZES.iter().copied().find(|&z| z == (s.width, s.height)).unwrap_or(output::SIZES[1]);
        let mixer = Mixer::new();
        mixer.set_canvas(size);
        let name = crate::output::name::claim_none(output::NAME);
        Sharing { chosen, size, problems: HashMap::new(), died: Vec::new(), mixer, opener: None, name, base: output::NAME.into(), names: None }
    }

    pub(super) fn to_session(&self) -> SharingSession {
        let on = |k| self.chosen.contains(&k);
        SharingSession { syphon: on(Kind::Syphon), spout: on(Kind::Spout), omt: on(Kind::Omt), width: self.size.0, height: self.size.1 }
    }

    /// Start opening outputs with `opener`, and start those switched on.
    pub(super) fn enable(&mut self, opener: Opener, names: Option<std::path::PathBuf>) {
        self.opener = Some(opener);
        self.names = names;
        self.name = self.claim(&self.base.clone());
        for kind in self.chosen.clone() {
            self.start(kind);
        }
    }

    fn claim(&self, base: &str) -> crate::output::name::Claimed {
        match &self.names {
            Some(dir) => crate::output::name::claim(dir, base),
            None => crate::output::name::claim_none(base),
        }
    }

    /// Share as `base` (numbered if another player has it): outputs
    /// running start again under it.
    pub(super) fn set_base(&mut self, base: &str) {
        if base == self.base {
            return;
        }
        self.base = base.to_string();
        if self.opener.is_none() {
            self.name = crate::output::name::claim_none(base);
            return;
        }
        // Let go of the old name before claiming the new one.
        self.name = crate::output::name::claim_none(base);
        self.name = self.claim(base);
        // Each closes on the outputs' setup thread and starts again there
        // once it has: the window waits for neither.
        for kind in self.chosen.clone() {
            self.mixer.stop(kind);
            self.start(kind);
        }
    }

    fn start(&mut self, kind: Kind) {
        let Some(open) = self.opener else { return };
        let name = self.name.name.clone();
        // Opened on the outputs' setup thread, once any output still
        // closing has closed; `poll` takes in how it went.
        self.mixer.open(kind, Box::new(move || open(kind, &name)));
    }

    /// Wait until every output asked for has opened or failed to, and
    /// take in how each went.
    #[cfg(test)]
    pub(super) fn settle(&mut self) {
        self.mixer.settle();
        self.poll();
    }

    /// Take in how the outputs opened since last asked went. True when
    /// that changed what the settings show.
    pub(super) fn poll(&mut self) -> bool {
        let opened = self.mixer.opened();
        for (kind, problem) in &opened {
            match problem {
                None => {
                    self.problems.remove(kind);
                    self.died.retain(|(k, _)| k != kind);
                }
                Some(why) => {
                    log::warn!("{} output: {why}", kind.label());
                    // Switched off again while it waited: nothing to say.
                    if self.chosen.contains(kind) {
                        self.problems.insert(*kind, why.clone());
                    }
                }
            }
        }
        // An output whose thread died, or all of them if the mixer's did.
        let died = self.mixer.died();
        for (kind, why) in &died {
            if self.chosen.contains(kind) {
                self.problems.insert(*kind, format!("Stopped: {why}"));
                self.died.retain(|(k, _)| k != kind);
                self.died.push((*kind, why.clone()));
            }
        }
        !opened.is_empty() || !died.is_empty()
    }

    /// Switch `kind` on or off.
    pub(super) fn toggle(&mut self, kind: Kind) {
        if let Some(at) = self.chosen.iter().position(|k| *k == kind) {
            self.chosen.remove(at);
            self.problems.remove(&kind);
            self.died.retain(|(k, _)| *k != kind);
            self.mixer.stop(kind);
        } else {
            self.chosen.push(kind);
            self.chosen.sort_by_key(|k| Kind::available().iter().position(|a| a == k));
            self.start(kind);
        }
    }

    /// The canvas size `by` steps along the sizes offered.
    pub(super) fn step_size(&mut self, by: i64) {
        let at = output::SIZES.iter().position(|&z| z == self.size).unwrap_or(1) as i64;
        self.size = output::SIZES[(at + by).clamp(0, output::SIZES.len() as i64 - 1) as usize];
        self.mixer.set_canvas(self.size);
    }

    /// Whether any output is running, so the picture must be decoded at
    /// the canvas size at least.
    pub(super) fn running(&self) -> bool {
        self.mixer.any()
    }

    /// Where what is on air is handed to the mixer.
    pub(super) fn shower(&self) -> Shower {
        self.mixer.shower()
    }
}

impl MediaPlayer {
    /// Start the outputs to other apps switched on. Called by the app, not
    /// tests, so tests open nothing.
    pub fn enable_sharing(&mut self) {
        // Claimed only by the app: tests share under the name as it is.
        self.sync_share_name();
        self.sharing.enable(output::open, Some(output::name::default_dir()));
    }

    /// Share as the playlist's name, or the player's own.
    pub(super) fn sync_share_name(&mut self) {
        let base = self.playlist.name.clone().unwrap_or_else(|| output::NAME.to_string());
        self.sharing.set_base(&base);
    }

    /// Name the playlist (empty: none), which its outputs share as.
    pub(super) fn set_playlist_name(&mut self, text: &str, cx: &mut Context<Self>) {
        self.playlist.name = Some(text.trim().to_string()).filter(|t| !t.is_empty());
        self.sync_share_name();
        cx.notify();
    }

    /// Hand the presenter what is on air: the file on screen, the one it
    /// is dissolving from, and the levels. From here its thread takes
    /// their frames and feeds the outputs, whatever the window is doing.
    /// Called once whatever changed them is complete (never half way
    /// through, when for a moment nothing is on screen), and every tick.
    pub(super) fn publish(&mut self) {
        // Cover art counts as a picture for the outputs, and like an
        // image or animation may be transparent. Video never is.
        let entry = |l: &Loaded| {
            let p = l.player.as_ref()?;
            Some(Entry { source: p.source(), upscale: p.draw_upscale(), frame: l.frame.clone(), cover: l.cover.clone().map(Frame::from), alpha: p.is_picture(), shows_picture: p.shows_picture() })
        };
        let incoming = entry(&self.shown);
        let outgoing = self.transitions.outgoing.as_ref().and_then(|o| Some((entry(&o.loaded)?, o.secs, o.since)));
        self.presenter.publish(OnAir { incoming, outgoing, intensity: self.intensity(), volume: self.volume, muted: self.muted });
    }

    /// Switch an output to other apps on or off. Remembered.
    pub(super) fn toggle_sharing(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.sharing.toggle(kind);
        cx.notify();
    }
}

/// The settings label for a canvas size.
pub(super) fn size_label((w, h): (u32, u32)) -> String {
    format!("{w}×{h}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_keeps_what_is_on_and_the_size() {
        let s = SharingSession { omt: true, width: 1280, height: 720, ..Default::default() };
        let mut sharing = Sharing::new(&s);
        assert_eq!(sharing.chosen, vec![Kind::Omt]);
        assert_eq!(sharing.to_session(), s);
        sharing.step_size(5);
        assert_eq!(sharing.size, (3840, 2160), "stops at the largest");
        sharing.step_size(-1);
        assert_eq!(size_label(sharing.size), "1920×1080");
        // A size not offered falls back to 1080p.
        assert_eq!(Sharing::new(&SharingSession { width: 999, ..Default::default() }).size, (1920, 1080));
    }

    #[test]
    fn an_output_that_cannot_start_says_why() {
        let mut sharing = Sharing::new(&SharingSession::default());
        sharing.toggle(Kind::Omt);
        assert!(sharing.problems.is_empty(), "nothing opened before the app enables it");
        sharing.enable(|_, _| anyhow::bail!("Port in use"), None);
        assert!(sharing.problems.is_empty(), "opened on the setup thread, not here");
        sharing.settle();
        assert_eq!(sharing.problems.get(&Kind::Omt).map(String::as_str), Some("Port in use"));
        assert!(!sharing.running());
        sharing.toggle(Kind::Omt);
        assert!(sharing.problems.is_empty() && sharing.chosen.is_empty());
    }

    /// An output whose thread panics at its first picture.
    struct Faulty;

    impl Sink for Faulty {
        fn picture(&mut self, _: &output::Picture) {
            panic!("tripped by a test");
        }
    }

    #[test]
    fn an_output_whose_thread_dies_says_so_until_it_is_switched_off() {
        let mut sharing = Sharing::new(&SharingSession::default());
        sharing.toggle(Kind::Omt);
        sharing.enable(|_, _| Ok(Box::new(Faulty)), None);
        sharing.settle();
        assert!(sharing.running() && sharing.problems.is_empty());
        sharing.shower().show(output::Scene { layers: Vec::new(), intensity: 1.0, fps: 30.0, at: Instant::now() });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sharing.poll() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(sharing.problems.get(&Kind::Omt).map(String::as_str), Some("Stopped: its thread failed"));
        assert_eq!(sharing.died, vec![(Kind::Omt, "its thread failed".to_string())]);
        assert!(!sharing.running(), "the dead output was taken out");
        sharing.toggle(Kind::Omt);
        assert!(sharing.problems.is_empty() && sharing.died.is_empty());
    }
}
