//! Syphon: the picture shared with other apps on this Mac (see
//! `crates/syphon`).

use super::{NAME, Picture, Sink};

pub struct Syphon(airsplice_syphon::Server);

impl Syphon {
    pub fn start() -> anyhow::Result<Syphon> {
        Ok(Syphon(airsplice_syphon::Server::start(NAME)?))
    }
}

impl Sink for Syphon {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        self.0.publish(w, h, p.image.bgra());
    }
}
