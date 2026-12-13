//! OMT: the picture and sound over the network (see `crates/omt`).

use super::{Picture, Sink};
use crate::media::bus::Sound;

pub struct Omt(airsplice_omt::Sender);

impl Omt {
    /// Listen on the first free port from 6400 and announce it as
    /// `HOSTNAME (name)`.
    pub fn start(name: &str) -> anyhow::Result<Omt> {
        Ok(Omt(airsplice_omt::Sender::start(name, airsplice_omt::PORTS, true)?))
    }
}

impl Sink for Omt {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        let bgra = p.image.bgra();
        self.0.picture(airsplice_omt::Image { alpha: p.alpha, ..airsplice_omt::Image::opaque(w as usize, h as usize, bgra) }, p.fps, p.at);
    }

    fn sound(&mut self, s: &Sound) {
        self.0.sound(s.rate, &s.samples, s.at);
    }

    fn wants_sound(&self) -> bool {
        true
    }

    fn picture_demand(&self) -> super::Demand {
        std::sync::Arc::new(self.0.video_wanted())
    }
}
