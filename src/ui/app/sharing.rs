//! Video sent to other apps and over the network (see `crate::output`):
//! which outputs are switched on, the size they are composed at, why one
//! could not start, and handing the mixer what is on screen.

use std::collections::HashMap;

use super::*;
use crate::output::{self, Kind, Layer, Mixer, Pixels, Scene, Sink};
use crate::ui::session::SharingSession;

/// What starts an output: `output::open` in the app; tests put in their
/// own so they open nothing.
pub(super) type Opener = fn(Kind) -> anyhow::Result<Box<dyn Sink>>;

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
    mixer: Mixer,
    /// Set by the app, never by tests, unless a test puts in its own.
    opener: Option<Opener>,
    /// What was last handed to the mixer: each layer's picture and
    /// opacity, and the intensity.
    last: Option<(Vec<(usize, u32)>, u32)>,
    /// When the picture last changed, and the average time between
    /// changes, in seconds.
    shown_at: Option<Instant>,
    interval: f64,
}

impl Sharing {
    pub(super) fn new(s: &SharingSession) -> Self {
        let chosen = Kind::available()
            .into_iter()
            .filter(|k| match k {
                Kind::Syphon => s.syphon,
                Kind::Spout => s.spout,
                Kind::Omt => s.omt,
                Kind::Ndi => s.ndi,
            })
            .collect();
        let size = output::SIZES.iter().copied().find(|&z| z == (s.width, s.height)).unwrap_or(output::SIZES[1]);
        let mixer = Mixer::new();
        mixer.set_canvas(size);
        Sharing { chosen, size, problems: HashMap::new(), mixer, opener: None, last: None, shown_at: None, interval: 1.0 / 30.0 }
    }

    pub(super) fn to_session(&self) -> SharingSession {
        let on = |k| self.chosen.contains(&k);
        SharingSession { syphon: on(Kind::Syphon), spout: on(Kind::Spout), omt: on(Kind::Omt), ndi: on(Kind::Ndi), width: self.size.0, height: self.size.1 }
    }

    /// Start opening outputs with `opener`, and start those switched on.
    pub(super) fn enable(&mut self, opener: Opener) {
        self.opener = Some(opener);
        for kind in self.chosen.clone() {
            self.start(kind);
        }
    }

    fn start(&mut self, kind: Kind) {
        let Some(open) = self.opener else { return };
        match open(kind) {
            Ok(sink) => {
                self.problems.remove(&kind);
                self.mixer.start(kind, sink);
                self.last = None;
            }
            Err(e) => {
                log::warn!("{} output: {e:#}", kind.label());
                self.problems.insert(kind, format!("{e:#}"));
            }
        }
    }

    /// Switch `kind` on or off.
    pub(super) fn toggle(&mut self, kind: Kind) {
        if let Some(at) = self.chosen.iter().position(|k| *k == kind) {
            self.chosen.remove(at);
            self.problems.remove(&kind);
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

    /// Hand the mixer what is on screen, when it has changed.
    pub(super) fn show(&mut self, layers: &[(Arc<RenderImage>, f32)], intensity: f32) {
        if !self.mixer.any() {
            self.last = None;
            return;
        }
        let key = (
            layers.iter().map(|(l, o)| (Arc::as_ptr(l) as usize, (o * 1000.0) as u32)).collect::<Vec<_>>(),
            (intensity * 1000.0) as u32,
        );
        if self.last.as_ref() == Some(&key) {
            return;
        }
        self.last = Some(key);
        // The frame rate, from how often the picture changes.
        let now = Instant::now();
        if let Some(prev) = self.shown_at.replace(now) {
            let secs = now.duration_since(prev).as_secs_f64().clamp(1.0 / 120.0, 1.0);
            self.interval = self.interval * 0.9 + secs * 0.1;
        }
        let fps = 1.0 / self.interval;
        let layers = layers.iter().map(|(l, o)| Layer { image: l.clone() as Arc<dyn Pixels>, opacity: *o }).collect();
        self.mixer.show(Scene { layers, intensity, fps, at: now });
    }
}

impl MediaPlayer {
    /// Start the outputs to other apps switched on. Called by the app, not
    /// tests, so tests open nothing.
    pub fn enable_sharing(&mut self) {
        self.sharing.enable(output::open);
    }

    /// Hand the outputs what is on screen, when it has changed.
    pub(super) fn share_picture(&mut self) {
        let layers = self.layers(true);
        let intensity = self.intensity();
        self.sharing.show(&layers, intensity);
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
        sharing.enable(|_| anyhow::bail!("Port in use"));
        assert_eq!(sharing.problems.get(&Kind::Omt).map(String::as_str), Some("Port in use"));
        assert!(!sharing.running());
        sharing.toggle(Kind::Omt);
        assert!(sharing.problems.is_empty() && sharing.chosen.is_empty());
    }
}
