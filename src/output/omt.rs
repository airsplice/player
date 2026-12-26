//! OMT: the picture and sound over the network (see airsplice-omt).

use airsplice_omt::vmx;

use super::{Chroma, Demand, Picture, Sink};
use crate::media::bus::Sound;

pub struct Omt {
    sender: airsplice_omt::Sender,
    wanted: Demand,
    /// The colour planes made from 4:2:0 video, kept from picture to
    /// picture.
    cb: Vec<u8>,
    cr: Vec<u8>,
}

impl Omt {
    /// Listen on the first free port from 6400 and announce it as
    /// `HOSTNAME (name)`.
    pub fn start(name: &str) -> anyhow::Result<Omt> {
        Ok(Omt::on(airsplice_omt::Sender::start(name, airsplice_omt::PORTS, true)?))
    }

    fn on(sender: airsplice_omt::Sender) -> Omt {
        let wanted = std::sync::Arc::new(sender.video_wanted());
        Omt { sender, wanted, cb: Vec::new(), cr: Vec::new() }
    }
}

impl Sink for Omt {
    fn picture(&mut self, p: &Picture) {
        if !(self.wanted)() {
            return;
        }
        let (w, h) = p.image.size();
        let (w, h) = (w as usize, h as usize);
        // Video goes as the planes it is in already: VMX carries the same
        // colour, so nothing is converted but 4:2:0's rows of colour,
        // which are used twice.
        if let Some(planes) = p.image.planes().filter(|_| !p.alpha && w.is_multiple_of(2)) {
            let (cb, cr) = match planes.chroma {
                Chroma::Halves { cb, cr } => (cb, cr),
                Chroma::Pairs(pairs) => {
                    if pairs.len() < w * h.div_ceil(2) {
                        return;
                    }
                    vmx::chroma_from_nv12(pairs, w, h, &mut self.cb, &mut self.cr);
                    (&self.cb[..], &self.cr[..])
                }
            };
            self.sender.planes(vmx::View { width: w, height: h, y: planes.y, cb, cr, a: None }, p.fps, p.at);
            return;
        }
        let bgra = p.image.bgra();
        self.sender.picture(airsplice_omt::Image { alpha: p.alpha, ..airsplice_omt::Image::opaque(w, h, bgra) }, p.fps, p.at);
    }

    fn sound(&mut self, s: &Sound) {
        self.sender.sound(s.rate, &s.samples, s.at);
    }

    fn wants_sound(&self) -> bool {
        true
    }

    fn picture_demand(&self) -> Demand {
        self.wanted.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use airsplice_omt::wire;

    use super::*;
    use crate::output::{Pixels, Planes};

    /// Video held as planes. Its BGRA is another picture altogether, so a
    /// frame that arrives shows which of the two was sent.
    struct Video {
        y: Vec<u8>,
        pairs: Vec<u8>,
        planes: bool,
    }

    const SIZE: (usize, usize) = (64, 32);

    impl Pixels for Video {
        fn size(&self) -> (u32, u32) {
            (SIZE.0 as u32, SIZE.1 as u32)
        }
        fn bgra(&self) -> &[u8] {
            // White.
            const WHITE: [u8; SIZE.0 * SIZE.1 * 4] = [255; SIZE.0 * SIZE.1 * 4];
            &WHITE
        }
        fn planes(&self) -> Option<Planes<'_>> {
            self.planes.then_some(Planes { y: &self.y, chroma: Chroma::Pairs(&self.pairs) })
        }
    }

    /// Send `image` until a frame arrives, and decode it.
    fn sent(sink: &mut Omt, rx: &mut TcpStream, image: Arc<dyn Pixels>) -> vmx::Planes {
        rx.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            sink.picture(&Picture { image: image.clone(), alpha: false, fps: 30.0, at: Instant::now() });
            if rx.peek(&mut [0u8; 1]).is_ok_and(|n| n > 0) {
                rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let frame = wire::read_frame(rx).unwrap();
                let v = wire::parse_video(&frame).unwrap();
                assert_eq!((v.width, v.height), SIZE);
                return vmx::decode(v.vmx, v.width, v.height).expect("a whole frame");
            }
            assert!(Instant::now() < deadline, "no frame arrived");
        }
    }

    #[test]
    fn video_is_sent_from_its_planes_and_other_pictures_from_bgra() {
        let mut sink = Omt::on(airsplice_omt::Sender::start("Test", 46710..=46760, false).unwrap());
        let mut rx = TcpStream::connect(("127.0.0.1", sink.sender.port())).unwrap();
        rx.write_all(&wire::command(wire::SUBSCRIBE_VIDEO)).unwrap();
        // Mid grey with a little colour, each row of pairs its own.
        let (w, h) = SIZE;
        let pairs: Vec<u8> = (0..h / 2).flat_map(|row| [100 + row as u8, 150 - row as u8].repeat(w / 2)).collect();
        let video = |planes| Arc::new(Video { y: vec![120; w * h], pairs: pairs.clone(), planes });
        let near = |plane: &[u8], want: &dyn Fn(usize) -> u8| plane.iter().enumerate().all(|(i, &v)| v.abs_diff(want(i)) <= 3);

        let got = sent(&mut sink, &mut rx, video(true));
        assert!(near(&got.y, &|_| 120), "the luma sent is the video's");
        assert!(near(&got.cb, &|i| 100 + (i / (w / 2) / 2) as u8), "each row of pairs serves two rows of Cb");
        assert!(near(&got.cr, &|i| 150 - (i / (w / 2) / 2) as u8));

        // Without planes, its BGRA goes: white. (A frame queued from
        // before may come first.)
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let got = sent(&mut sink, &mut rx, video(false));
            if near(&got.y, &|_| 235) {
                break;
            }
            assert!(Instant::now() < deadline, "the BGRA picture never arrived");
        }
    }
}
