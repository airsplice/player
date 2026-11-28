//! The picture as the audience sees it, on a canvas of a fixed size: each
//! layer fitted inside it (black bars around a picture of another shape),
//! a dissolve's incoming layer over the outgoing one at its opacity, and
//! the whole dimmed by a remote's intensity.

use std::sync::Arc;

use rayon::prelude::*;

use super::{Layer, Pixels};

/// A composed picture: BGRA, rows packed.
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Pixels for Canvas {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn bgra(&self) -> &[u8] {
        &self.bgra
    }
}

/// `layers` (bottom first) on a `width` by `height` canvas, dimmed to
/// `intensity` (0 is black). A single picture that already fills the
/// canvas is passed on as it is, with no copy.
pub fn compose(layers: &[Layer], intensity: f32, (width, height): (u32, u32)) -> Arc<dyn Pixels> {
    let intensity = intensity.clamp(0.0, 1.0);
    if let [only] = layers
        && only.opacity >= 1.0
        && intensity >= 1.0
        && only.image.size() == (width, height)
    {
        return only.image.clone();
    }
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    bgra.par_chunks_mut(4).for_each(|p| p[3] = 255);
    for layer in layers {
        draw(&mut bgra, (width, height), layer);
    }
    if intensity < 1.0 {
        let k = (intensity * 256.0) as u32;
        bgra.par_chunks_mut(4).for_each(|p| {
            for c in &mut p[..3] {
                *c = ((*c as u32 * k) >> 8) as u8;
            }
        });
    }
    Arc::new(Canvas { width, height, bgra })
}

/// Where a `w` by `h` picture goes on the canvas: as large as fits, keeping
/// its shape, centred. (x, y, width, height).
pub fn fit((w, h): (u32, u32), (cw, ch): (u32, u32)) -> (u32, u32, u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0, 0, 0);
    }
    let scale = (cw as f64 / w as f64).min(ch as f64 / h as f64);
    let dw = ((w as f64 * scale).round() as u32).clamp(1, cw);
    let dh = ((h as f64 * scale).round() as u32).clamp(1, ch);
    ((cw - dw) / 2, (ch - dh) / 2, dw, dh)
}

/// Blend one layer onto the canvas at its opacity, scaled to fit.
fn draw(canvas: &mut [u8], size: (u32, u32), layer: &Layer) {
    let (sw, sh) = layer.image.size();
    let src = layer.image.bgra();
    if src.len() < sw as usize * sh as usize * 4 {
        return;
    }
    let (x0, y0, dw, dh) = fit((sw, sh), size);
    if dw == 0 || dh == 0 {
        return;
    }
    let a = (layer.opacity.clamp(0.0, 1.0) * 256.0) as u32;
    if a == 0 {
        return;
    }
    let row_bytes = size.0 as usize * 4;
    // Each canvas column's source columns and the weight of the right one
    // (in 256ths), for bilinear scaling; the same for rows below.
    let axis = |dst: u32, src: u32| -> Vec<(usize, usize, u32)> {
        let scale = src as f64 / dst as f64;
        (0..dst)
            .map(|d| {
                let s = ((d as f64 + 0.5) * scale - 0.5).max(0.0);
                let i = (s as usize).min(src as usize - 1);
                let j = (i + 1).min(src as usize - 1);
                (i, j, ((s - i as f64) * 256.0) as u32)
            })
            .collect()
    };
    let cols = axis(dw, sw);
    let rows = axis(dh, sh);
    let src_row = sw as usize * 4;
    canvas
        .par_chunks_mut(row_bytes)
        .skip(y0 as usize)
        .take(dh as usize)
        .zip(rows.par_iter())
        .for_each(|(out, &(r0, r1, fy))| {
            let (top, bottom) = (&src[r0 * src_row..(r0 + 1) * src_row], &src[r1 * src_row..(r1 + 1) * src_row]);
            for (x, &(c0, c1, fx)) in cols.iter().enumerate() {
                let o = (x0 as usize + x) * 4;
                for c in 0..3 {
                    let lerp = |row: &[u8]| (row[c0 * 4 + c] as u32 * (256 - fx) + row[c1 * 4 + c] as u32 * fx) >> 8;
                    let v = (lerp(top) * (256 - fy) + lerp(bottom) * fy) >> 8;
                    out[o + c] = ((out[o + c] as u32 * (256 - a) + v * a) >> 8) as u8;
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgr: [u8; 3]) -> Arc<dyn Pixels> {
        let bgra = (0..w * h).flat_map(|_| [bgr[0], bgr[1], bgr[2], 255]).collect();
        Arc::new(Canvas { width: w, height: h, bgra })
    }

    fn pixel(p: &Arc<dyn Pixels>, x: u32, y: u32) -> [u8; 3] {
        let i = (y * p.size().0 + x) as usize * 4;
        let b = p.bgra();
        [b[i], b[i + 1], b[i + 2]]
    }

    #[test]
    fn a_picture_that_fills_the_canvas_is_passed_on_uncopied() {
        let p = solid(4, 2, [10, 20, 30]);
        let out = compose(&[Layer { image: p.clone(), opacity: 1.0 }], 1.0, (4, 2));
        assert!(Arc::ptr_eq(&out, &p));
    }

    #[test]
    fn another_shape_is_fitted_with_black_bars() {
        assert_eq!(fit((1920, 1080), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(fit((1080, 1080), (1920, 1080)), (420, 0, 1080, 1080), "bars at the sides");
        assert_eq!(fit((1280, 720), (1920, 1080)), (0, 0, 1920, 1080), "scaled up");
        assert_eq!(fit((1920, 1440), (1920, 1080)), (240, 0, 1440, 1080));
        let out = compose(&[Layer { image: solid(2, 2, [200, 100, 50]), opacity: 1.0 }], 1.0, (8, 4));
        assert_eq!(out.size(), (8, 4));
        assert_eq!(pixel(&out, 0, 0), [0, 0, 0], "bar");
        assert_eq!(pixel(&out, 4, 2), [200, 100, 50], "picture, scaled");
        assert_eq!(out.bgra()[3], 255, "opaque");
    }

    #[test]
    fn a_dissolve_blends_and_intensity_dims() {
        let out = compose(
            &[Layer { image: solid(4, 2, [200, 0, 100]), opacity: 1.0 }, Layer { image: solid(4, 2, [0, 200, 100]), opacity: 0.5 }],
            1.0,
            (4, 2),
        );
        assert_eq!(pixel(&out, 1, 1), [100, 100, 100]);
        let dim = compose(&[Layer { image: solid(4, 2, [200, 100, 50]), opacity: 1.0 }], 0.5, (4, 2));
        assert_eq!(pixel(&dim, 0, 0), [100, 50, 25]);
        let black = compose(&[], 1.0, (4, 2));
        assert_eq!(pixel(&black, 3, 1), [0, 0, 0], "nothing showing is black");
    }
}
