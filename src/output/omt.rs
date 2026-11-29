//! OMT: the picture and sound over the network (see `crates/omt`).

use super::{NAME, Picture, Sink};
use crate::media::bus::Sound;

pub struct Omt(airsplice_omt::Sender);

impl Omt {
    /// Listen on the first free port from 6400 and announce it.
    pub fn start() -> anyhow::Result<Omt> {
        Ok(Omt(airsplice_omt::Sender::start(NAME, airsplice_omt::PORTS, true)?))
    }
}

impl Sink for Omt {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        self.0.picture(w as usize, h as usize, w as usize * 4, p.image.bgra(), p.fps, p.at);
    }

    fn sound(&mut self, s: &Sound) {
        self.0.sound(s.rate, &s.samples, s.at);
    }

    fn wants_sound(&self) -> bool {
        true
    }
}
