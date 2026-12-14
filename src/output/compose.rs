//! The picture as the audience sees it, on a canvas of a fixed size: each
//! layer fitted inside it, a dissolve's incoming layer over the outgoing
//! one at its opacity, and the whole dimmed by a remote's intensity.
//!
//! A picture with transparency (a PNG, WebP or GIF; video never has it)
//! keeps it: the canvas starts transparent, layers are blended by their own
//! alpha, and intensity fades rather than darkens. Otherwise the canvas is
//! opaque black, so a picture of another shape has black bars. Blending is
//! done premultiplied (no dark fringes where edges are scaled), and the
//! result is straight BGRA, as Syphon, Spout, OMT and NDI take it.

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

/// A composed picture, and whether it has transparency.
pub struct Composed {
    pub image: Arc<dyn Pixels>,
    pub alpha: bool,
}

/// Whether a layer that may be transparent actually is.
fn transparent(layer: &Layer) -> bool {
    layer.may_have_alpha && layer.image.bgra().par_chunks(4).any(|p| p[3] != 255)
}

/// `layers` (bottom first) on a `width` by `height` canvas, dimmed to
/// `intensity` (0 is black, or clear). A single opaque picture, or any
/// picture, that already fills the canvas is passed on as it is, uncopied.
pub fn compose(layers: &[Layer], intensity: f32, (width, height): (u32, u32)) -> Composed {
    let intensity = intensity.clamp(0.0, 1.0);
    let alpha = layers.iter().any(transparent);
    if let [only] = layers
        && only.opacity >= 1.0
        && intensity >= 1.0
        && only.image.size() == (width, height)
    {
        return Composed { image: only.image.clone(), alpha };
    }
    // Video alone stays in its planes.
    if let Some(video) = super::video::compose(layers, intensity, (width, height)) {
        return Composed { image: Arc::new(video), alpha: false };
    }
    // Premultiplied BGRA while composing.
    let mut canvas = vec![0u8; width as usize * height as usize * 4];
    if !alpha {
        canvas.par_chunks_mut(4).for_each(|p| p[3] = 255);
    }
    for layer in layers {
        draw(&mut canvas, (width, height), layer);
    }
    if intensity < 1.0 {
        // Opaque: towards black. Transparent: fade out (premultiplied, all
        // four together).
        let k = (intensity * 256.0) as u32;
        let channels = if alpha { 4 } else { 3 };
        canvas.par_chunks_mut(4).for_each(|p| {
            for c in &mut p[..channels] {
                *c = ((*c as u32 * k) >> 8) as u8;
            }
        });
    }
    if alpha {
        // Back to straight colour.
        canvas.par_chunks_mut(4).for_each(|p| {
            let a = p[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        });
    }
    Composed { image: Arc::new(Canvas { width, height, bgra: canvas }), alpha }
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

/// Blend one layer onto the (premultiplied) canvas at its opacity and its
/// own alpha, scaled to fit.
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
    let opacity = (layer.opacity.clamp(0.0, 1.0) * 256.0) as u32;
    if opacity == 0 {
        return;
    }
    let own_alpha = layer.may_have_alpha;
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
            // A source pixel, premultiplied (0..=255 per channel, as u32).
            let px = |row: &[u8], c: usize| -> [u32; 4] {
                let p = &row[c * 4..c * 4 + 4];
                let a = if own_alpha { p[3] as u32 } else { 255 };
                [p[0] as u32 * a / 255, p[1] as u32 * a / 255, p[2] as u32 * a / 255, a]
            };
            for (x, &(c0, c1, fx)) in cols.iter().enumerate() {
                let (tl, tr, bl, br) = (px(top, c0), px(top, c1), px(bottom, c0), px(bottom, c1));
                let o = (x0 as usize + x) * 4;
                let mut v = [0u32; 4];
                for (c, slot) in v.iter_mut().enumerate() {
                    let t = (tl[c] * (256 - fx) + tr[c] * fx) >> 8;
                    let b = (bl[c] * (256 - fx) + br[c] * fx) >> 8;
                    // Times opacity.
                    *slot = (((t * (256 - fy) + b * fy) >> 8) * opacity) >> 8;
                }
                // Over: what is below shows through where this is clear.
                let keep = 255 - v[3].min(255);
                for c in 0..4 {
                    out[o + c] = (v[c] + out[o + c] as u32 * keep / 255).min(255) as u8;
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Arc<dyn Pixels> {
        Arc::new(Canvas { width: w, height: h, bgra: bgra.repeat((w * h) as usize) })
    }

    fn layer(image: Arc<dyn Pixels>, opacity: f32) -> Layer {
        Layer { image, opacity, may_have_alpha: false }
    }

    fn pixel(p: &Arc<dyn Pixels>, x: u32, y: u32) -> [u8; 4] {
        let i = (y * p.size().0 + x) as usize * 4;
        p.bgra()[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn a_picture_that_fills_the_canvas_is_passed_on_uncopied() {
        let p = solid(4, 2, [10, 20, 30, 255]);
        let out = compose(&[layer(p.clone(), 1.0)], 1.0, (4, 2));
        assert!(Arc::ptr_eq(&out.image, &p) && !out.alpha);
    }

    #[test]
    fn another_shape_is_fitted_with_black_bars() {
        assert_eq!(fit((1920, 1080), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(fit((1080, 1080), (1920, 1080)), (420, 0, 1080, 1080), "bars at the sides");
        assert_eq!(fit((1280, 720), (1920, 1080)), (0, 0, 1920, 1080), "scaled up");
        assert_eq!(fit((1920, 1440), (1920, 1080)), (240, 0, 1440, 1080));
        let out = compose(&[layer(solid(2, 2, [200, 100, 50, 255]), 1.0)], 1.0, (8, 4));
        assert_eq!(out.image.size(), (8, 4));
        assert_eq!(pixel(&out.image, 0, 0), [0, 0, 0, 255], "an opaque black bar");
        assert_eq!(pixel(&out.image, 4, 2), [200, 100, 50, 255], "picture, scaled");
    }

    #[test]
    fn a_dissolve_blends_and_intensity_dims() {
        let out = compose(&[layer(solid(4, 2, [200, 0, 100, 255]), 1.0), layer(solid(4, 2, [0, 200, 100, 255]), 0.5)], 1.0, (4, 2));
        assert_eq!(pixel(&out.image, 1, 1), [100, 100, 100, 255]);
        let dim = compose(&[layer(solid(4, 2, [200, 100, 50, 255]), 1.0)], 0.5, (4, 2));
        assert_eq!(pixel(&dim.image, 0, 0), [100, 50, 25, 255]);
        let black = compose(&[], 1.0, (4, 2));
        assert_eq!(pixel(&black.image, 3, 1), [0, 0, 0, 255], "nothing showing is black");
    }

    #[test]
    fn a_transparent_picture_keeps_its_transparency() {
        // Half see-through red, on a canvas twice as wide: clear bars.
        let png = Layer { image: solid(2, 2, [0, 0, 255, 128]), opacity: 1.0, may_have_alpha: true };
        let out = compose(std::slice::from_ref(&png), 1.0, (4, 2));
        assert!(out.alpha);
        assert_eq!(pixel(&out.image, 0, 0), [0, 0, 0, 0], "the bars are clear, not black");
        let [b, g, r, a] = pixel(&out.image, 1, 1);
        assert!((b, g) == (0, 0) && r >= 254 && a.abs_diff(128) <= 1, "straight colour kept: {:?}", [b, g, r, a]);
        // Intensity fades it out rather than darkening it.
        let [_, _, r, a] = pixel(&compose(std::slice::from_ref(&png), 0.5, (4, 2)).image, 1, 1);
        assert!(r >= 250 && a.abs_diff(64) <= 1, "{r} {a}");
        // A picture that could be transparent but is not stays opaque.
        let opaque = Layer { image: solid(2, 2, [1, 2, 3, 255]), opacity: 1.0, may_have_alpha: true };
        assert!(!compose(&[opaque], 1.0, (4, 2)).alpha);
        // Video is never read for alpha, whatever its bytes say.
        let video = layer(solid(2, 2, [1, 2, 3, 0]), 1.0);
        let out = compose(&[video], 1.0, (4, 2));
        assert!(!out.alpha);
        assert_eq!(pixel(&out.image, 1, 1), [1, 2, 3, 255]);
    }
}
