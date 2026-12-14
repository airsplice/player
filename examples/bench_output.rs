//! Times what an OMT output costs per frame of video, from the decoded
//! planes to the encoded frame, both ways the player has: as planes all
//! the way, and by way of BGRA (what pictures that are not HD video take).
//!
//!     cargo run --release --example bench_output -- frames.nv12 1920 1080
//!
//! `frames.nv12` holds one or more NV12 frames of that size (for example
//! from `ffmpeg -i clip.mp4 -frames:v 8 -pix_fmt nv12 -f rawvideo
//! frames.nv12`). Each is sent at its own size, then composed onto other
//! canvases. Set `RAYON_NUM_THREADS=1` for the time on one core.

use std::sync::Arc;
use std::time::{Duration, Instant};

use airsplice_omt::vmx;
use airsplice_player::media::video::yuv::nv12_to_bgra;
use airsplice_player::output::compose::compose;
use airsplice_player::output::{Chroma, Layer, Pixels, Planes};

/// A decoded frame, held as planes or only as BGRA.
struct Video {
    size: (u32, u32),
    y: Vec<u8>,
    pairs: Vec<u8>,
    planes: bool,
    bgra: std::sync::OnceLock<Vec<u8>>,
}

impl Pixels for Video {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn bgra(&self) -> &[u8] {
        self.bgra.get_or_init(|| nv12_to_bgra(&self.y, &self.pairs, self.size.0 as usize, self.size.1 as usize))
    }
    fn planes(&self) -> Option<Planes<'_>> {
        self.planes.then_some(Planes { y: &self.y, chroma: Chroma::Pairs(&self.pairs) })
    }
}

/// What the OMT output does with a composed picture, up to the encoded
/// frame.
fn encode(encoder: &mut vmx::Encoder, image: &dyn Pixels, scratch: &mut (Vec<u8>, Vec<u8>)) -> usize {
    let (w, h) = (image.size().0 as usize, image.size().1 as usize);
    match image.planes() {
        Some(planes) => {
            let (cb, cr) = match planes.chroma {
                Chroma::Halves { cb, cr } => (cb, cr),
                Chroma::Pairs(pairs) => {
                    vmx::chroma_from_nv12(pairs, w, h, &mut scratch.0, &mut scratch.1);
                    (&scratch.0[..], &scratch.1[..])
                }
            };
            encoder.encode_view(vmx::View { width: w, height: h, y: planes.y, cb, cr, a: None }).bytes.len()
        }
        None => encoder.encode(&vmx::planes_from_bgra(image.bgra(), w, h)).bytes.len(),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(path), Some(width), Some(height)) = (args.get(1), args.get(2), args.get(3)) else {
        eprintln!("usage: bench_output frames.nv12 width height");
        std::process::exit(2);
    };
    let (w, h): (usize, usize) = (width.parse().expect("width"), height.parse().expect("height"));
    let raw = std::fs::read(path).expect("reading the frames");
    let frame_len = w * h + w.div_ceil(2) * h.div_ceil(2) * 2;
    let frames: Vec<&[u8]> = raw.chunks_exact(frame_len).collect();
    assert!(!frames.is_empty(), "no whole frame in {path}");
    println!("{} frames of {w}x{h}, {} threads; ms a frame", frames.len(), rayon::current_num_threads());
    println!("{:<12} {:>10} {:>12}", "canvas", "as planes", "by BGRA");

    let canvases = [(w as u32, h as u32), (1280, 720), (1920, 1080), (1920, 1200)];
    for (i, &canvas) in canvases.iter().enumerate() {
        if i > 0 && canvas == canvases[0] {
            continue;
        }
        let mut times = [Duration::ZERO; 2];
        for (way, time) in times.iter_mut().enumerate() {
            let mut encoder = vmx::Encoder::new(canvas.0 as usize, canvas.1 as usize);
            let mut scratch = (Vec::new(), Vec::new());
            let rounds = 5;
            for round in 0..rounds {
                for frame in &frames {
                    // A fresh picture each time, as each decoded frame is.
                    let video = Arc::new(Video { size: (w as u32, h as u32), y: frame[..w * h].to_vec(), pairs: frame[w * h..].to_vec(), planes: way == 0, bgra: Default::default() });
                    let start = Instant::now();
                    let composed = compose(&[Layer { image: video, opacity: 1.0, may_have_alpha: false }], 1.0, canvas);
                    std::hint::black_box(encode(&mut encoder, &*composed.image, &mut scratch));
                    // The first round lets the rate control settle.
                    if round > 0 {
                        *time += start.elapsed();
                    }
                }
            }
            *time /= ((rounds - 1) * frames.len()) as u32;
        }
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        println!("{:<12} {:>10.2} {:>12.2}", format!("{}x{}", canvas.0, canvas.1), ms(times[0]), ms(times[1]));
    }
}
