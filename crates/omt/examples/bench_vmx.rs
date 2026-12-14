//! Times the VMX encoder on raw frames:
//!
//! ```sh
//! cargo run --release -p airsplice-omt --example bench_vmx -- frames.bgra 1920 1080
//! ```
//!
//! `frames.bgra` holds one or more BGRA frames of that size, rows packed
//! (for example from `ffmpeg -i clip.mp4 -frames:v 8 -pix_fmt bgra -f
//! rawvideo frames.bgra`). Prints the time to make the planes and to encode
//! them per frame, the frame size and quality the rate control settles on,
//! and how close the decoded picture is to the original. Set
//! `RAYON_NUM_THREADS=1` for the time on one core.

use std::time::{Duration, Instant};

use airsplice_omt::vmx;

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let mse = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum::<f64>() / a.len() as f64;
    10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(path), Some(width), Some(height)) = (args.get(1), args.get(2), args.get(3)) else {
        eprintln!("usage: bench_vmx frames.bgra width height [rounds]");
        std::process::exit(2);
    };
    let (w, h): (usize, usize) = (width.parse().expect("width"), height.parse().expect("height"));
    let raw = std::fs::read(path).expect("reading the frames");
    let frames: Vec<&[u8]> = raw.chunks_exact(w * h * 4).collect();
    assert!(!frames.is_empty(), "no whole frame in {path}");

    let mut encoder = vmx::Encoder::new(w, h);
    // Let the rate control settle before timing.
    for _ in 0..4 {
        for frame in &frames {
            encoder.encode(&vmx::planes_from_bgra(frame, w, h));
        }
    }
    let rounds: usize = args.get(4).map_or(6, |r| r.parse().expect("rounds"));
    let (mut convert, mut encode, mut bytes, mut luma, mut chroma) = (Duration::ZERO, Duration::ZERO, 0usize, 0f64, 0f64);
    for round in 0..rounds {
        for frame in &frames {
            let start = Instant::now();
            let planes = vmx::planes_from_bgra(frame, w, h);
            convert += start.elapsed();
            let start = Instant::now();
            let coded = encoder.encode(&planes);
            encode += start.elapsed();
            bytes += coded.bytes.len();
            if round == 0 {
                let back = vmx::decode(&coded.bytes, w, h).expect("the encoder's own frame decodes");
                luma += psnr(&planes.y, &back.y);
                chroma += (psnr(&planes.cb, &back.cb) + psnr(&planes.cr, &back.cr)) / 2.0;
            }
        }
    }
    let n = (rounds * frames.len()) as f64;
    let ms = |d: Duration| d.as_secs_f64() * 1e3 / n;
    println!("{} frames of {w}x{h}, {} threads", frames.len(), rayon::current_num_threads());
    println!("planes from BGRA  {:7.2} ms/frame", ms(convert));
    println!("encode            {:7.2} ms/frame", ms(encode));
    println!("frame size        {:7.0} kB", bytes as f64 / n / 1e3);
    println!("PSNR luma, chroma {:7.2} dB, {:.2} dB", luma / frames.len() as f64, chroma / frames.len() as f64);
}
