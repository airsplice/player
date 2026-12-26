//! Syphon: the picture shared with other apps on this Mac (see
//! airsplice-syphon).

use super::{Picture, Sink};

pub struct Syphon(airsplice_syphon::Server);

impl Syphon {
    /// Listed as `name` in Syphon clients.
    pub fn start(name: &str) -> anyhow::Result<Syphon> {
        Ok(Syphon(airsplice_syphon::Server::start(name)?))
    }
}

impl Sink for Syphon {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        self.0.publish(w, h, p.image.bgra());
    }
}
