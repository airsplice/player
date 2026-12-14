//! Composing video without leaving its planes: layers that are all video
//! (see [`Planes`]) are fitted, dissolved and dimmed as 8-bit YUV and come
//! out as the 4:2:2 planes OMT sends, so nothing is converted to BGRA and
//! back. The picture is the one [`super::compose`] makes: converting to
//! YUV keeps blends and fades as they are, and black bars are black.

use std::sync::OnceLock;

use rayon::prelude::*;

use super::compose::fit;
use super::{Chroma, Layer, Pixels, Planes};

/// Black, and no colour.
const BLACK: u8 = 16;
const GREY: u8 = 128;

/// A composed picture as planes: luma, and Cb and Cr at half the width.
pub struct Canvas {
    width: u32,
    height: u32,
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
    /// For an output that takes BGRA.
    bgra: OnceLock<Vec<u8>>,
}

impl Pixels for Canvas {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn bgra(&self) -> &[u8] {
        self.bgra.get_or_init(|| {
            let view = airsplice_omt::vmx::View { width: self.width as usize, height: self.height as usize, y: &self.y, cb: &self.cb, cr: &self.cr, a: None };
            airsplice_omt::vmx::bgra_from_view(view)
        })
    }

    fn planes(&self) -> Option<Planes<'_>> {
        Some(Planes { y: &self.y, chroma: Chroma::Halves { cb: &self.cb, cr: &self.cr } })
    }
}

/// One plane of a layer: `width` by `height` samples, the first of each
/// row at `offset`, `step` apart, rows `stride` apart.
#[derive(Clone, Copy)]
struct Source<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
    stride: usize,
    step: usize,
    offset: usize,
}

/// `layers` (bottom first) on a canvas of `size`, dimmed to `intensity`.
/// `None` unless every layer is video held as planes and the canvas is an
/// even number of pixels wide.
pub fn compose(layers: &[Layer], intensity: f32, size: (u32, u32)) -> Option<Canvas> {
    let (width, height) = (size.0 as usize, size.1 as usize);
    if layers.is_empty() || !width.is_multiple_of(2) || width == 0 || height == 0 {
        return None;
    }
    let planes: Vec<Planes> = layers.iter().map(|l| l.image.planes().filter(|_| !l.may_have_alpha)).collect::<Option<_>>()?;
    let half = width / 2;
    let (mut y, mut cb, mut cr) = (vec![BLACK; width * height], vec![GREY; half * height], vec![GREY; half * height]);
    for (layer, planes) in layers.iter().zip(&planes) {
        let (sw, sh) = layer.image.size();
        let (sw, sh) = (sw as usize, sh as usize);
        let opacity = (layer.opacity.clamp(0.0, 1.0) * 256.0) as i32;
        let (x0, y0, dw, dh) = fit((sw as u32, sh as u32), size);
        let (x0, y0, dw, dh) = (x0 as usize, y0 as usize, dw as usize, dh as usize);
        if opacity == 0 || dw == 0 || dh == 0 {
            continue;
        }
        let luma = Source { data: planes.y, width: sw, height: sh, stride: sw, step: 1, offset: 0 };
        let (blue, red) = match planes.chroma {
            Chroma::Pairs(pairs) => {
                let (w, h) = (sw.div_ceil(2), sh.div_ceil(2));
                let plane = |offset| Source { data: pairs, width: w, height: h, stride: w * 2, step: 2, offset };
                (plane(0), plane(1))
            }
            Chroma::Halves { cb, cr } => {
                let plane = |data| Source { data, width: sw / 2, height: sh, stride: sw / 2, step: 1, offset: 0 };
                (plane(cb), plane(cr))
            }
        };
        if [luma, blue, red].iter().any(|s| s.width == 0 || s.height == 0 || s.data.len() < (s.height - 1) * s.stride + (s.width - 1) * s.step + s.offset + 1) {
            continue;
        }
        draw(&mut y, width, (x0, y0, dw, dh), luma, opacity, (false, false));
        // The columns of colour the picture's columns fall in. One at an
        // edge may be half outside the picture: it takes half its colour.
        let colour = (x0 / 2, y0, (x0 + dw).div_ceil(2) - x0 / 2, dh);
        let halves = (!x0.is_multiple_of(2), !(x0 + dw).is_multiple_of(2));
        draw(&mut cb, half, colour, blue, opacity, halves);
        draw(&mut cr, half, colour, red, opacity, halves);
    }
    let dim = (intensity.clamp(0.0, 1.0) * 256.0) as i32;
    if dim < 256 {
        // Towards black: luma to 16, colour to none.
        let towards = |plane: &mut [u8], rest: i32| {
            plane.par_chunks_mut(1 << 16).for_each(|part| {
                for v in part {
                    *v = (rest + (((*v as i32 - rest) * dim + 128) >> 8)) as u8;
                }
            })
        };
        towards(&mut y, BLACK as i32);
        towards(&mut cb, GREY as i32);
        towards(&mut cr, GREY as i32);
    }
    Some(Canvas { width: size.0, height: size.1, y, cb, cr, bgra: OnceLock::new() })
}

/// Where each sample along one side of the place drawn into comes from:
/// the two source samples around it and the weight of the second, in
/// 256ths.
fn axis(dst: usize, src: usize) -> Vec<(usize, usize, i32)> {
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|d| {
            let s = ((d as f64 + 0.5) * scale - 0.5).max(0.0);
            let i = (s as usize).min(src - 1);
            (i, (i + 1).min(src - 1), ((s - i as f64) * 256.0) as i32)
        })
        .collect()
}

/// Draw `src`, scaled to fill the `(x, y, width, height)` part of `dst`
/// (rows `dst_width` long), over what is there at `opacity` (256ths).
/// `halves`: the first, and the last, column drawn is only half covered.
fn draw(dst: &mut [u8], dst_width: usize, (x0, y0, w, h): (usize, usize, usize, usize), src: Source, opacity: i32, halves: (bool, bool)) {
    let (cols, rows) = (axis(w, src.width), axis(h, src.height));
    let same_size = (w, h) == (src.width, src.height);
    let over = |out: &mut u8, v: i32, opacity: i32| *out = (*out as i32 + (((v - *out as i32) * opacity + 128) >> 8)) as u8;
    let whole = opacity >= 256 && halves == (false, false);
    dst.par_chunks_mut(dst_width).skip(y0).take(h).zip(rows.par_iter()).for_each_init(
        || vec![0u8; src.width],
        |line, (out, &(r0, r1, fy))| {
            let out = &mut out[x0..x0 + w];
            let under = [out[0], out[w - 1]];
            let under = |at: usize| if at == 0 { under[0] } else { under[1] };
            let (top, bottom) = (&src.data[r0 * src.stride + src.offset..], &src.data[r1 * src.stride + src.offset..]);
            if same_size && src.step == 1 && whole {
                out.copy_from_slice(&top[..w]);
                return;
            }
            // The two rows around this one become one, then the columns
            // are taken from that; when it is as wide as the place it
            // goes, it is the row itself.
            let blend = |row: &mut [u8]| {
                for ((l, a), b) in row.iter_mut().zip(top.iter().step_by(src.step)).zip(bottom.iter().step_by(src.step)) {
                    *l = ((*a as i32 * (256 - fy) + *b as i32 * fy + 128) >> 8) as u8;
                }
            };
            if whole && src.width == w {
                blend(out);
                return;
            }
            blend(line);
            for (out, &(c0, c1, fx)) in out.iter_mut().zip(&cols) {
                let v = (line[c0] as i32 * (256 - fx) + line[c1] as i32 * fx + 128) >> 8;
                if whole {
                    *out = v as u8;
                } else {
                    over(out, v, opacity);
                }
            }
            // Half covered: halfway back to what was there. (The column
            // was drawn over in full just above.)
            if !whole {
                for (at, half) in [(0, halves.0), (w - 1, halves.1)] {
                    if half {
                        out[at] = under(at).midpoint(out[at]);
                    }
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// Video of one colour, held as a decoder leaves it or as a canvas.
    struct Solid {
        size: (u32, u32),
        y: Vec<u8>,
        pairs: Vec<u8>,
        halves: Option<(Vec<u8>, Vec<u8>)>,
        bgra: Vec<u8>,
    }

    impl Pixels for Solid {
        fn size(&self) -> (u32, u32) {
            self.size
        }
        fn bgra(&self) -> &[u8] {
            &self.bgra
        }
        fn planes(&self) -> Option<Planes<'_>> {
            let chroma = match &self.halves {
                Some((cb, cr)) => Chroma::Halves { cb, cr },
                None => Chroma::Pairs(&self.pairs),
            };
            Some(Planes { y: &self.y, chroma })
        }
    }

    /// `w` by `h` of the colour (y, cb, cr), with the BGRA it stands for.
    fn solid(w: u32, h: u32, (y, cb, cr): (u8, u8, u8), halves: bool) -> Arc<dyn Pixels> {
        let (uw, uh) = (w as usize, h as usize);
        let planes = (vec![y; uw * uh], vec![cb; uw / 2 * uh], vec![cr; uw / 2 * uh]);
        let view = airsplice_omt::vmx::View { width: uw, height: uh, y: &planes.0, cb: &planes.1, cr: &planes.2, a: None };
        let bgra = airsplice_omt::vmx::bgra_from_view(view);
        let pairs = [cb, cr].repeat(uw.div_ceil(2) * uh.div_ceil(2));
        Arc::new(Solid { size: (w, h), y: planes.0.clone(), pairs, halves: halves.then_some((planes.1, planes.2)), bgra })
    }

    fn layer(image: Arc<dyn Pixels>, opacity: f32) -> Layer {
        Layer { image, opacity, may_have_alpha: false }
    }

    fn at(c: &Canvas, x: usize, y: usize) -> (u8, u8, u8) {
        let (w, half) = (c.width as usize, c.width as usize / 2);
        (c.y[y * w + x], c.cb[y * half + x / 2], c.cr[y * half + x / 2])
    }

    const RED: (u8, u8, u8) = (63, 102, 240);
    const BLUE: (u8, u8, u8) = (32, 240, 118);

    #[test]
    fn video_is_fitted_with_black_bars() {
        // Square video on a wide canvas: bars at the sides.
        let out = compose(&[layer(solid(8, 8, RED, false), 1.0)], 1.0, (32, 16)).unwrap();
        assert_eq!(out.size(), (32, 16));
        assert_eq!(at(&out, 0, 8), (16, 128, 128), "a bar");
        assert_eq!(at(&out, 31, 0), (16, 128, 128));
        for (x, y) in [(8, 0), (16, 8), (23, 15)] {
            assert_eq!(at(&out, x, y), RED, "the picture at {x}, {y}");
        }
        // Wide video on a taller canvas: bars above and below.
        let out = compose(&[layer(solid(16, 4, BLUE, true), 1.0)], 1.0, (16, 16)).unwrap();
        assert_eq!((at(&out, 8, 0), at(&out, 8, 15)), ((16, 128, 128), (16, 128, 128)));
        assert_eq!((at(&out, 0, 6), at(&out, 15, 9)), (BLUE, BLUE));
    }

    #[test]
    fn a_dissolve_blends_and_intensity_dims() {
        let both = [layer(solid(16, 8, RED, false), 1.0), layer(solid(16, 8, BLUE, false), 0.5)];
        let out = compose(&both, 1.0, (16, 8)).unwrap();
        let mid = |a: u8, b: u8| (a as i32 + b as i32) / 2;
        let (y, cb, cr) = at(&out, 5, 5);
        for (got, want) in [(y, mid(RED.0, BLUE.0)), (cb, mid(RED.1, BLUE.1)), (cr, mid(RED.2, BLUE.2))] {
            assert!((got as i32 - want).abs() <= 1, "{got} for {want}");
        }
        // Half intensity: halfway to black, with half the colour.
        let out = compose(&[layer(solid(16, 8, RED, false), 1.0)], 0.5, (16, 8)).unwrap();
        let (y, cb, cr) = at(&out, 3, 3);
        for (got, want) in [(y, 16 + (63 - 16) / 2), (cb, 128 + (102 - 128) / 2), (cr, 128 + (240 - 128) / 2)] {
            assert!((got as i32 - want).abs() <= 1, "{got} for {want}");
        }
        let dark = compose(&[layer(solid(16, 8, RED, false), 1.0)], 0.0, (16, 8)).unwrap();
        assert_eq!(at(&dark, 3, 3), (16, 128, 128));
    }

    #[test]
    fn it_is_the_picture_the_bgra_compositor_makes() {
        // A picture with detail: a ramp across and down, colour changing.
        let (w, h) = (48usize, 32usize);
        // (Colours BGRA can hold: outside them the two part ways, BGRA
        // having clipped what it dims.)
        let y: Vec<u8> = (0..w * h).map(|i| (60 + (i % w) * 2 + (i / w) * 2) as u8).collect();
        let pairs: Vec<u8> = (0..w / 2 * (h / 2)).flat_map(|i| [(116 + i % (w / 2)) as u8, (140 - i / (w / 2)) as u8]).collect();
        // As BGRA, by the conversion the canvas uses (this small a picture
        // would be taken for BT.601 by the decoders' own).
        let (mut cb, mut cr) = (Vec::new(), Vec::new());
        airsplice_omt::vmx::chroma_from_nv12(&pairs, w, h, &mut cb, &mut cr);
        let bgra = airsplice_omt::vmx::bgra_from_view(airsplice_omt::vmx::View { width: w, height: h, y: &y, cb: &cb, cr: &cr, a: None });
        let video: Arc<dyn Pixels> = Arc::new(Solid { size: (w as u32, h as u32), y, pairs, halves: None, bgra });
        for (canvas, opacity, intensity) in [((96, 64), 1.0, 1.0), ((64, 64), 1.0, 0.6), ((40, 20), 0.7, 1.0), ((48, 32), 1.0, 0.3)] {
            let layers = [layer(solid(48, 32, (90, 150, 120), false), 1.0), layer(video.clone(), opacity)];
            let planes = compose(&layers, intensity, canvas).expect("all video");
            let plain: Vec<Layer> = layers.iter().map(|l| Layer { image: Arc::new(super::super::compose::Canvas { width: l.image.size().0, height: l.image.size().1, bgra: l.image.bgra().to_vec() }), ..l.clone() }).collect();
            let want = super::super::compose::compose(&plain, intensity, canvas);
            // What BGRA comes to once it is sent: colour at half width.
            let sent = airsplice_omt::vmx::planes_from_bgra(want.image.bgra(), canvas.0 as usize, canvas.1 as usize);
            let (got, want) = (planes.bgra(), &airsplice_omt::vmx::bgra_from_planes(&sent)[..]);
            let worst = got.iter().zip(want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
            let mean = got.iter().zip(want).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / got.len() as f64;
            assert!(mean < 2.0 && worst < 16, "canvas {canvas:?}, opacity {opacity}, intensity {intensity}: mean {mean:.2}, worst {worst}");
        }
    }

    #[test]
    fn pictures_that_are_not_video_are_left_to_the_other_compositor() {
        let image: Arc<dyn Pixels> = Arc::new(super::super::compose::Canvas { width: 4, height: 4, bgra: vec![255; 64] });
        assert!(compose(&[layer(image.clone(), 1.0)], 1.0, (16, 8)).is_none());
        assert!(compose(&[layer(solid(16, 8, RED, false), 1.0), layer(image, 0.5)], 1.0, (16, 8)).is_none(), "one of two");
        // Video flagged as possibly transparent is not taken either.
        let flagged = Layer { image: solid(16, 8, RED, false), opacity: 1.0, may_have_alpha: true };
        assert!(compose(&[flagged], 1.0, (16, 8)).is_none());
        assert!(compose(&[], 1.0, (16, 8)).is_none());
        assert!(compose(&[layer(solid(16, 8, RED, false), 1.0)], 1.0, (15, 8)).is_none(), "an odd width");
    }
}
