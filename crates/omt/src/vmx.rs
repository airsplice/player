//! VMX, the video codec OMT carries: intra-only, 8x8 DCT, one quantiser
//! matrix scaled by a quality factor, signed Exp-Golomb codes with runs of
//! zeros, 16-line slices, 4:2:2 at 8 bits.
//!
//! An encoder written from libvmx (MIT, Copyright (c) 2025 Open Media
//! Transport Contributors), which every OMT receiver decodes with. The
//! bitstream is what matters, not matching libvmx's output bit for bit:
//!
//! - Header: format 1 (progressive), quality, slice count; or the extended
//!   form 3, DC shift, format, quality, slice count.
//! - Then every slice's DC stream (u32 length first), then every slice's
//!   AC stream. Within each, the planes Y, Cb, Cr, each byte-aligned. The
//!   header and the DC streams alone are the preview: an eighth-size
//!   picture receivers ask for in place of the full one.
//! - DC: the difference from the block before (in the plane, in the
//!   slice) as a signed Exp-Golomb code, or `11` for no change. AC: each
//!   block's 63 coefficients in zigzag order, runs of zeros as `1` then
//!   the run length less one, spanning blocks; the DC position counts as
//!   a zero.
//!
//! Y is level-shifted by -128 before the transform; Cb and Cr are not. An
//! alpha plane, when there is one, follows Cr: full width, coded like Y
//! (the frame header does not say; OMT's video header flags it).

use rayon::prelude::*;

/// The quality factors; header byte q selects the first at least 100 - q.
const QUALITY: [u32; 25] = [1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64];

/// The quantiser matrix, raster order (row = vertical frequency).
const MATRIX: [u32; 64] = [
    16, 16, 19, 22, 26, 27, 29, 34, //
    16, 16, 22, 24, 27, 29, 34, 37, //
    19, 22, 26, 27, 29, 34, 34, 38, //
    22, 22, 26, 27, 29, 34, 37, 40, //
    22, 26, 27, 29, 32, 35, 40, 48, //
    26, 27, 29, 32, 35, 40, 48, 58, //
    26, 27, 29, 34, 38, 46, 56, 69, //
    27, 29, 35, 38, 46, 56, 69, 83,
];

pub const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29,
    22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The lowest quality rate control goes to, and where it starts.
const MIN_QUALITY: u32 = 52;
const START_QUALITY: u32 = 80;
const MAX_QUALITY: u32 = 98;

/// Frames larger than this are dropped by receivers.
pub const MAX_FRAME: usize = 10 * 1024 * 1024 - 64;

/// A picture as planes: Y at full width, Cb and Cr at half, 4:2:2.
pub struct Planes {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub cb: Vec<u8>,
    pub cr: Vec<u8>,
    /// Alpha at full width, when the picture has it.
    pub a: Option<Vec<u8>>,
}

/// BGRA to BT.709 limited-range 4:2:2 (chroma averaged over each pair of
/// pixels). `width` must be even.
pub fn planes_from_bgra(bgra: &[u8], width: usize, height: usize) -> Planes {
    planes_from_bgra_alpha(bgra, width, height, false)
}

/// As [`planes_from_bgra`], with an alpha plane when `alpha`.
pub fn planes_from_bgra_alpha(bgra: &[u8], width: usize, height: usize, alpha: bool) -> Planes {
    let cw = width / 2;
    let mut y = vec![0u8; width * height];
    let mut cb = vec![0u8; cw * height];
    let mut cr = vec![0u8; cw * height];
    // 8.8 fixed point, BT.709 studio swing.
    const YR: i32 = 47; // 0.2126 * 219 / 255 * 256
    const YG: i32 = 157; // 0.7152 * 219 / 255 * 256
    const YB: i32 = 16; // 0.0722 * 219 / 255 * 256
    const BR: i32 = -26; // -0.1146 * 224 / 255 * 256
    const BG: i32 = -86; // -0.3854 * 224 / 255 * 256, rounded so grey has no colour
    const BB: i32 = 112; // 0.5 * 224 / 255 * 256
    const RR: i32 = 112;
    const RG: i32 = -102; // -0.4542 * 224 / 255 * 256
    const RB: i32 = -10; // -0.0458 * 224 / 255 * 256
    y.par_chunks_mut(width)
        .zip(cb.par_chunks_mut(cw))
        .zip(cr.par_chunks_mut(cw))
        .enumerate()
        .for_each(|(row, ((yr, cbr), crr))| {
            let src = &bgra[row * width * 4..(row + 1) * width * 4];
            for x in 0..cw {
                let mut sum = (0i32, 0i32, 0i32);
                for k in 0..2 {
                    let p = &src[(2 * x + k) * 4..];
                    let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
                    yr[2 * x + k] = (16 + ((YR * r + YG * g + YB * b + 128) >> 8)).clamp(0, 255) as u8;
                    sum = (sum.0 + r, sum.1 + g, sum.2 + b);
                }
                let (r, g, b) = sum;
                cbr[x] = (128 + ((BR * r + BG * g + BB * b + 256) >> 9)).clamp(0, 255) as u8;
                crr[x] = (128 + ((RR * r + RG * g + RB * b + 256) >> 9)).clamp(0, 255) as u8;
            }
        });
    let a = alpha.then(|| bgra.par_chunks(4).map(|p| p[3]).collect());
    Planes { width, height, y, cb, cr, a }
}

/// An encoded frame and the length of its preview prefix.
pub struct Frame {
    pub bytes: Vec<u8>,
    pub preview: usize,
}

/// The encoder for one picture size, with its rate control.
pub struct Encoder {
    width: usize,
    height: usize,
    dc_shift: u32,
    quality: u32,
    min_quality: u32,
    /// Bytes per frame the rate control aims between.
    target: (usize, usize),
    /// The cosine table for the transform.
    cos: [[f32; 8]; 8],
}

impl Encoder {
    /// For `width` (even) by `height`, at the default profile's bitrate.
    pub fn new(width: usize, height: usize) -> Encoder {
        // libvmx's standard OMT profile: megabits per second (at 60 fps)
        // and DC precision, by height.
        let (mbps, dc_shift) = match height {
            h if h >= 2160 => (300.0, 3),
            h if h >= 1440 => (300.0, 0),
            h if h >= 1080 => (200.0, 0),
            h if h >= 720 => (68.0, 3),
            _ => (36.0, 3),
        };
        let per_frame = mbps / (60.0 * 8.0) * 1_048_576.0;
        let mut cos = [[0f32; 8]; 8];
        for (u, row) in cos.iter_mut().enumerate() {
            let c = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
            for (x, v) in row.iter_mut().enumerate() {
                *v = 0.5 * c * (((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI) / 16.0).cos();
            }
        }
        Encoder { width, height, dc_shift, quality: START_QUALITY, min_quality: MIN_QUALITY, target: ((per_frame * 0.95) as usize, (per_frame * 1.05) as usize), cos }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Encode `planes` at the current quality, then move the quality
    /// toward the bitrate.
    pub fn encode(&mut self, planes: &Planes) -> Frame {
        let index = QUALITY.iter().position(|&f| f >= 100 - self.quality).unwrap_or(QUALITY.len() - 1);
        let factor = QUALITY[index];
        let frame = encode(planes, factor, self.dc_shift, &self.cos);
        self.adjust(frame.bytes.len());
        frame
    }

    /// libvmx's rate control: a little up when under the target, down when
    /// over, never below the floor it has found.
    fn adjust(&mut self, size: usize) {
        let q = self.quality;
        if size < self.target.0 {
            if q < self.min_quality {
                self.min_quality = q;
            }
            self.quality = match q {
                q if q < 76 => q + 4,
                q if q < 92 => q + 2,
                q if q < MAX_QUALITY => q + 1,
                q => q,
            };
        } else if size > self.target.1 {
            if q > 92 {
                self.quality = q - 1;
            } else if q > self.min_quality {
                self.quality = q.saturating_sub(2).max(1);
            } else {
                self.min_quality = q;
            }
        }
        // Far too large for receivers: drop fast.
        if size > MAX_FRAME {
            self.quality = self.quality.saturating_sub(10).max(1);
            self.min_quality = self.min_quality.min(self.quality);
        }
        self.quality = self.quality.clamp(1, MAX_QUALITY);
    }
}

/// An MSB-first bit writer.
#[derive(Default)]
pub struct Bits {
    bytes: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    pub fn put(&mut self, value: u64, count: u32) {
        debug_assert!(count <= 32);
        self.acc = (self.acc << count) | (value & ((1u64 << count) - 1));
        self.n += count;
        while self.n >= 8 {
            self.n -= 8;
            self.bytes.push((self.acc >> self.n) as u8);
        }
    }

    /// Exp-Golomb: `k + 1` in `2 floor(log2(k + 1)) + 1` bits.
    pub fn ue(&mut self, k: u32) {
        let v = k as u64 + 1;
        let len = 64 - v.leading_zeros();
        self.put(0, len - 1);
        self.put(v, len);
    }

    /// Pad with zeros to a whole byte.
    pub fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.align();
        self.bytes
    }
}

/// The signed mapping: 0, -1, 1, -2, 2 to 0, 1, 2, 3, 4.
pub fn mag_sign(v: i32) -> u32 {
    if v >= 0 { (v as u32) * 2 } else { (-(v as i64) * 2 - 1) as u32 }
}

fn encode(p: &Planes, factor: u32, dc_shift: u32, cos: &[[f32; 8]; 8]) -> Frame {
    let slices = p.height.div_ceil(16);
    let divisors: [i32; 64] = std::array::from_fn(|i| (MATRIX[i] * factor) as i32);
    let coded: Vec<(Vec<u8>, Vec<u8>)> = (0..slices)
        .into_par_iter()
        .map(|s| {
            let (mut dc, mut ac) = (Bits::default(), Bits::default());
            let cw = p.width / 2;
            for (plane, width, shift) in [(&p.y, p.width, -128), (&p.cb, cw, 0), (&p.cr, cw, 0)] {
                encode_plane(plane, width, p.height, s, shift, &divisors, dc_shift, cos, &mut dc, &mut ac);
            }
            if let Some(a) = &p.a {
                encode_plane(a, p.width, p.height, s, -128, &divisors, dc_shift, cos, &mut dc, &mut ac);
            }
            (dc.into_bytes(), ac.into_bytes())
        })
        .collect();
    let quality = 100 - factor;
    let mut bytes = if dc_shift > 0 { vec![3, dc_shift as u8, 1, quality as u8, slices as u8] } else { vec![1, quality as u8, slices as u8] };
    for (dc, _) in &coded {
        bytes.extend_from_slice(&(dc.len() as u32).to_le_bytes());
        bytes.extend_from_slice(dc);
    }
    let preview = bytes.len();
    for (_, ac) in &coded {
        bytes.extend_from_slice(&(ac.len() as u32).to_le_bytes());
        bytes.extend_from_slice(ac);
    }
    Frame { bytes, preview }
}

/// One plane's part of slice `s`: its two rows of 8x8 blocks, edges
/// repeated past the picture.
#[allow(clippy::too_many_arguments)]
fn encode_plane(plane: &[u8], width: usize, height: usize, s: usize, shift: i32, divisors: &[i32; 64], dc_shift: u32, cos: &[[f32; 8]; 8], dc: &mut Bits, ac: &mut Bits) {
    let stride = width.div_ceil(8) * 8;
    let mut pred = 0i32;
    let mut run = 0u32;
    let mut block = [0f32; 64];
    let mut f = [0f32; 64];
    let round = if dc_shift > 0 { 1 << (dc_shift - 1) } else { 0 };
    for by in [0, 8] {
        for bx in (0..stride).step_by(8) {
            for y in 0..8 {
                let row = (s * 16 + by + y).min(height - 1) * width;
                for x in 0..8 {
                    block[y * 8 + x] = (plane[row + (bx + x).min(width - 1)] as i32 + shift) as f32;
                }
            }
            fdct(&block, &mut f, cos);
            let level = f[0].round() as i32;
            let value = (level + round) >> dc_shift;
            let diff = value - pred;
            pred = value;
            if diff == 0 {
                dc.put(0b11, 2);
            } else {
                dc.ue(mag_sign(diff));
            }
            // The DC position counts as a zero in the AC stream.
            run += 1;
            for &at in &ZIGZAG[1..] {
                let d = divisors[at];
                let x = 16.0 * f[at];
                let mut lv = ((x.abs() + d as f32 / 2.0) / d as f32).floor() as i32;
                lv = lv.min(32767 / d);
                if x < 0.0 {
                    lv = -lv;
                }
                if lv == 0 {
                    run += 1;
                    continue;
                }
                if run > 0 {
                    ac.put(1, 1);
                    ac.ue(run - 1);
                    run = 0;
                }
                ac.ue(mag_sign(lv));
            }
        }
    }
    if run > 0 {
        ac.put(1, 1);
        ac.ue(run - 1);
    }
    dc.align();
    ac.align();
}

/// The JPEG-normalised 8x8 DCT: `f[v * 8 + u]`, F(0,0) is 8 times the mean.
fn fdct(block: &[f32; 64], out: &mut [f32; 64], cos: &[[f32; 8]; 8]) {
    let mut tmp = [0f32; 64];
    // Rows: horizontal frequencies.
    for y in 0..8 {
        for u in 0..8 {
            tmp[y * 8 + u] = (0..8).map(|x| block[y * 8 + x] * cos[u][x]).sum();
        }
    }
    // Columns: vertical frequencies.
    for u in 0..8 {
        for v in 0..8 {
            out[v * 8 + u] = (0..8).map(|y| tmp[y * 8 + u] * cos[v][y]).sum();
        }
    }
}

/// Reads bits MSB first; past the end it fails rather than panicking.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.bytes.get(self.pos / 8)?;
        let v = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(v as u32)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut v = 1u64;
        for _ in 0..zeros {
            v = (v << 1) | self.bit()? as u64;
        }
        u32::try_from(v - 1).ok()
    }

    fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }
}

/// The inverse of `mag_sign`.
fn signed(m: u32) -> i32 {
    if m.is_multiple_of(2) { (m / 2) as i32 } else { -(m.div_ceil(2) as i32) }
}

/// Decode a `width` by `height` VMX frame (progressive, 8-bit, no alpha)
/// into planes. `None` for a frame that is cut short or not as described;
/// it never panics on what arrives.
pub fn decode(bytes: &[u8], width: usize, height: usize) -> Option<Planes> {
    decode_alpha(bytes, width, height, false)
}

/// As [`decode`], reading an alpha plane after Cr when `alpha`.
pub fn decode_alpha(bytes: &[u8], width: usize, height: usize, alpha: bool) -> Option<Planes> {
    if width < 2 || !width.is_multiple_of(2) || height == 0 {
        return None;
    }
    let (dc_shift, quality, slices, mut at) = match *bytes.first()? {
        3 => (*bytes.get(1)? as u32, *bytes.get(3)? as u32, *bytes.get(4)? as usize, 5),
        1 => (0, *bytes.get(1)? as u32, *bytes.get(2)? as usize, 3),
        _ => return None,
    };
    let expected = height.div_ceil(16);
    if dc_shift > 3 || quality > 100 || slices != expected % 256 || (bytes[0] == 3 && *bytes.get(2)? != 1) {
        return None;
    }
    let slices = expected;
    let factor = QUALITY.iter().copied().find(|&f| f >= 100 - quality).unwrap_or(QUALITY[QUALITY.len() - 1]);
    let mut sections = Vec::with_capacity(slices * 2);
    for _ in 0..slices * 2 {
        let len = u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
        sections.push(bytes.get(at + 4..at + 4 + len)?);
        at += 4 + len;
    }
    let cw = width / 2;
    let (mut y, mut cb, mut cr) = (vec![0u8; width * height], vec![0u8; cw * height], vec![0u8; cw * height]);
    let mut cos = [[0f32; 8]; 8];
    for (u, row) in cos.iter_mut().enumerate() {
        let c = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
        for (x, v) in row.iter_mut().enumerate() {
            *v = 0.5 * c * (((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI) / 16.0).cos();
        }
    }
    // Without alpha, a placeholder of one byte per slice, so the slices
    // still line up.
    let (mut a, a_chunk) = if alpha { (vec![0u8; width * height], width * 16) } else { (vec![0u8; slices], 1) };
    let ok = y
        .par_chunks_mut(width * 16)
        .zip(cb.par_chunks_mut(cw * 16))
        .zip(cr.par_chunks_mut(cw * 16))
        .zip(a.par_chunks_mut(a_chunk))
        .enumerate()
        .all(|(s, (((y, cb), cr), a))| {
            let mut dc = Reader { bytes: sections[s], pos: 0 };
            let mut ac = Reader { bytes: sections[slices + s], pos: 0 };
            [(y, width, 128.0), (cb, cw, 0.0), (cr, cw, 0.0)]
                .into_iter()
                .all(|(out, w, shift)| decode_plane(&mut dc, &mut ac, out, w, shift, dc_shift, factor, &cos).is_some())
                && (!alpha || decode_plane(&mut dc, &mut ac, a, width, 128.0, dc_shift, factor, &cos).is_some())
        });
    ok.then_some(Planes { width, height, y, cb, cr, a: alpha.then_some(a) })
}

/// One plane's part of a slice into `out` (its rows of the plane).
#[allow(clippy::too_many_arguments)]
fn decode_plane(dc: &mut Reader, ac: &mut Reader, out: &mut [u8], width: usize, shift: f32, dc_shift: u32, factor: u32, cos: &[[f32; 8]; 8]) -> Option<()> {
    let per_row = width.div_ceil(8);
    let blocks = per_row * 2;
    let rows = out.len() / width;
    let mut coefs = vec![[0f32; 64]; blocks];
    let mut pred = 0i32;
    for c in coefs.iter_mut() {
        if dc.bit()? == 1 {
            // `11`: no change.
            dc.bit()?;
        } else {
            dc.pos -= 1;
            pred = pred.checked_add(signed(dc.ue()?))?;
        }
        c[0] = (pred << dc_shift).clamp(-4096, 4096) as f32;
    }
    let mut n = 0usize;
    while n < blocks * 64 {
        if ac.bit()? == 1 {
            n = n.checked_add(ac.ue()? as usize + 1)?;
        } else {
            ac.pos -= 1;
            let v = signed(ac.ue()?);
            let z = ZIGZAG[n % 64];
            if z != 0 {
                let d = (MATRIX[z] * factor) as i32;
                coefs[n / 64][z] = ((v.saturating_mul(d)) >> 4).clamp(i16::MIN as i32, i16::MAX as i32) as f32;
            }
            n += 1;
        }
    }
    if n != blocks * 64 {
        return None;
    }
    dc.align();
    ac.align();
    let mut tmp = [0f32; 64];
    for (i, c) in coefs.iter().enumerate() {
        let (bx, by) = ((i % per_row) * 8, (i / per_row) * 8);
        // Columns, then rows: the transpose of the forward transform.
        for u in 0..8 {
            for yy in 0..8 {
                tmp[yy * 8 + u] = (0..8).map(|v| c[v * 8 + u] * cos[v][yy]).sum();
            }
        }
        for yy in 0..8 {
            let py = by + yy;
            if py >= rows {
                break;
            }
            let line = &tmp[yy * 8..yy * 8 + 8];
            for (x, px) in (bx..(bx + 8).min(width)).enumerate() {
                let v: f32 = line.iter().zip(cos.iter()).map(|(t, c)| t * c[x]).sum();
                out[py * width + px] = (v + shift).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(())
}

/// Planes (BT.709 limited range, 4:2:2) back to BGRA, with the alpha plane
/// if there is one, else opaque.
pub fn bgra_from_planes(p: &Planes) -> Vec<u8> {
    let (w, cw) = (p.width, p.width / 2);
    let mut out = vec![0u8; w * p.height * 4];
    out.par_chunks_mut(w * 4).enumerate().for_each(|(row, o)| {
        for x in 0..w {
            let yv = (p.y[row * w + x] as i32 - 16) * 298;
            let u = p.cb[row * cw + x / 2] as i32 - 128;
            let v = p.cr[row * cw + x / 2] as i32 - 128;
            // 8.8 fixed point, BT.709 studio swing.
            let r = (yv + 459 * v + 128) >> 8;
            let g = (yv - 55 * u - 136 * v + 128) >> 8;
            let b = (yv + 541 * u + 128) >> 8;
            let px = &mut o[x * 4..x * 4 + 4];
            let alpha = p.a.as_ref().map_or(255, |a| a[row * w + x]);
            px.copy_from_slice(&[b.clamp(0, 255) as u8, g.clamp(0, 255) as u8, r.clamp(0, 255) as u8, alpha]);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: usize, h: usize) -> Vec<u8> {
        (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) % 256) as u8, 255])).collect()
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum::<f64>() / a.len() as f64;
        10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10()
    }

    #[test]
    fn bits_and_codes_are_as_vmx_writes_them() {
        let mut b = Bits::default();
        b.ue(0); // 1
        b.ue(1); // 010
        b.ue(4); // 00101
        b.put(0b11, 2);
        assert_eq!(b.into_bytes(), vec![0b1010_0010, 0b1110_0000]);
        assert_eq!([0, -1, 1, -2, 2].map(mag_sign), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn colours_convert_to_studio_range() {
        let p = planes_from_bgra(&[0, 0, 0, 255, 255, 255, 255, 255], 2, 1);
        assert_eq!((p.y[0], p.y[1]), (16, 235), "black and white");
        assert_eq!((p.cb[0], p.cr[0]), (128, 128), "grey has no colour");
        let red = planes_from_bgra(&[0, 0, 255, 255, 0, 0, 255, 255], 2, 1);
        assert_eq!(red.y[0], 63);
        assert!(red.cr[0] > 230 && red.cb[0] < 110);
    }

    #[test]
    fn a_frame_decodes_to_the_picture_and_its_preview_is_the_dc() {
        for (w, h) in [(64, 32), (50, 20), (16, 16)] {
            let planes = planes_from_bgra(&gradient(w, h), w, h);
            let mut enc = Encoder::new(w, h);
            let frame = enc.encode(&planes);
            assert_eq!(frame.bytes[0], 3, "small pictures use the extended header (DC shift 3)");
            assert_eq!(frame.bytes[4] as usize, h.div_ceil(16), "slices");
            let back = decode(&frame.bytes, w, h).expect("decodes");
            assert!(psnr(&planes.y, &back.y) > 38.0, "luma {w}x{h}: {}", psnr(&planes.y, &back.y));
            assert!(psnr(&planes.cb, &back.cb) > 38.0, "chroma {w}x{h}");
            // The preview: the header and every DC stream, nothing else.
            let dc_len: usize = (0..h.div_ceil(16)).map(|s| {
                let mut at = 5;
                for _ in 0..s {
                    at += 4 + u32::from_le_bytes(frame.bytes[at..at + 4].try_into().unwrap()) as usize;
                }
                4 + u32::from_le_bytes(frame.bytes[at..at + 4].try_into().unwrap()) as usize
            }).sum();
            assert_eq!(frame.preview, 5 + dc_len);
        }
    }

    #[test]
    fn rate_control_finds_the_bitrate() {
        let (w, h) = (1280, 720);
        let planes = planes_from_bgra(&gradient(w, h), w, h);
        let mut enc = Encoder::new(w, h);
        let start = enc.quality;
        for _ in 0..30 {
            enc.encode(&planes);
        }
        // A smooth gradient is cheap: quality climbs to the top.
        assert!(enc.quality > start);
        assert!(enc.quality <= MAX_QUALITY);
    }

    #[test]
    fn a_picture_comes_back_as_bgra() {
        let (w, h) = (96, 48);
        let src = gradient(w, h);
        let mut enc = Encoder::new(w, h);
        let back = bgra_from_planes(&decode(&enc.encode(&planes_from_bgra(&src, w, h)).bytes, w, h).unwrap());
        assert_eq!(back.len(), src.len());
        assert!(psnr(&src, &back) > 30.0, "{}", psnr(&src, &back));
        assert_eq!(back[3], 255, "opaque");
        let white = bgra_from_planes(&planes_from_bgra(&[255; 8], 2, 1));
        assert!(white.iter().all(|&c| c >= 253), "{white:?}");
    }

    #[test]
    fn broken_frames_are_refused_without_panicking() {
        let (w, h) = (64, 32);
        let frame = Encoder::new(w, h).encode(&planes_from_bgra(&gradient(w, h), w, h)).bytes;
        // Cut short anywhere.
        for len in [0, 1, 3, 5, 9, frame.len() / 2, frame.len() - 1] {
            assert!(decode(&frame[..len], w, h).is_none(), "cut at {len}");
        }
        // The wrong size for its slices, or an odd width.
        assert!(decode(&frame, w, h * 4).is_none());
        assert!(decode(&frame, w + 1, h).is_none());
        // Flipped bits and random bytes: refused or decoded, never a panic.
        let mut seed = 99u32;
        for i in 0..400 {
            let mut broken = frame.clone();
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let at = 5 + seed as usize % (broken.len() - 5);
            broken[at] ^= 1 << (i % 8);
            let _ = decode(&broken, w, h);
            let noise: Vec<u8> = (0..200).map(|k| (seed.wrapping_mul(k + 1) >> 7) as u8).collect();
            let _ = decode(&noise, w, h);
        }
    }

    #[test]
    fn alpha_goes_in_a_fourth_plane_and_comes_back() {
        let (w, h) = (64, 32);
        // A gradient whose alpha ramps across.
        let src: Vec<u8> = (0..h).flat_map(|_| (0..w).flat_map(|x| [40, 120, 200, (x * 255 / (w - 1)) as u8])).collect();
        let mut enc = Encoder::new(w, h);
        let frame = enc.encode(&planes_from_bgra_alpha(&src, w, h, true));
        let back = bgra_from_planes(&decode_alpha(&frame.bytes, w, h, true).expect("decodes"));
        let alphas: Vec<u8> = back.chunks(4).map(|p| p[3]).collect();
        let want: Vec<u8> = src.chunks(4).map(|p| p[3]).collect();
        assert!(psnr(&want, &alphas) > 35.0, "{}", psnr(&want, &alphas));
    }
}
