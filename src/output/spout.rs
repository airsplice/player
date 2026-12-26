//! Spout: the picture shared with other apps on this PC (see
//! airsplice-spout).

use super::{Picture, Sink};

pub struct SpoutSink(pub airsplice_spout::Spout);

impl Sink for SpoutSink {
    fn picture(&mut self, picture: &Picture) {
        let (w, h) = picture.image.size();
        if let Err(e) = self.0.send(w, h, picture.image.bgra()) {
            log::warn!("Spout: {e}");
        }
    }
}
