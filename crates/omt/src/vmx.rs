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

/// A picture's planes wherever they are kept: what the encoder reads.
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub width: usize,
    pub height: usize,
    pub y: &'a [u8],
    pub cb: &'a [u8],
    pub cr: &'a [u8],
    pub a: Option<&'a [u8]>,
}

impl Planes {
    pub fn view(&self) -> View<'_> {
        View { width: self.width, height: self.height, y: &self.y, cb: &self.cb, cr: &self.cr, a: self.a.as_deref() }
    }
}

/// The chroma of 4:2:0 video held as NV12 (`cb_cr`: a Cb, Cr pair for each
/// 2x2 block of a `width` by `height` picture, rows packed), as the 4:2:2
/// planes VMX takes: each row of pairs split in two and used for both of
/// its rows of the picture. `width` must be even. The planes are resized
/// to fit, so the same pair can be filled again and again.
pub fn chroma_from_nv12(cb_cr: &[u8], width: usize, height: usize, cb: &mut Vec<u8>, cr: &mut Vec<u8>) {
    let cw = width / 2;
    cb.resize(cw * height, 0);
    cr.resize(cw * height, 0);
    if cw == 0 {
        return;
    }
    // Two rows of the picture at a time: split their row of pairs once,
    // then copy it for the second.
    cb.par_chunks_mut(cw * 2).zip(cr.par_chunks_mut(cw * 2)).zip(cb_cr.par_chunks(cw * 2)).for_each(|((cb, cr), pairs)| {
        for i in 0..cw {
            cb[i] = pairs[2 * i];
            cr[i] = pairs[2 * i + 1];
        }
        if cb.len() > cw {
            cb.copy_within(..cw, cw);
            cr.copy_within(..cw, cw);
        }
    });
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
        Encoder { width, height, dc_shift, quality: START_QUALITY, min_quality: MIN_QUALITY, target: ((per_frame * 0.95) as usize, (per_frame * 1.05) as usize) }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Encode `planes` at the current quality, then move the quality
    /// toward the bitrate.
    pub fn encode(&mut self, planes: &Planes) -> Frame {
        self.encode_view(planes.view())
    }

    /// As [`Encoder::encode`], from planes kept anywhere. Each must hold
    /// the encoder's size: `y` and `a` at full width, `cb` and `cr` at
    /// half.
    pub fn encode_view(&mut self, planes: View) -> Frame {
        let (w, h) = (self.width, self.height);
        assert!((planes.width, planes.height) == (w, h), "a {}x{} picture for a {w}x{h} encoder", planes.width, planes.height);
        assert!(planes.y.len() >= w * h && planes.cb.len() >= w / 2 * h && planes.cr.len() >= w / 2 * h && planes.a.is_none_or(|a| a.len() >= w * h), "planes too short");
        let index = QUALITY.iter().position(|&f| f >= 100 - self.quality).unwrap_or(QUALITY.len() - 1);
        let factor = QUALITY[index];
        let frame = encode(&planes, factor, self.dc_shift);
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
    /// Whole bytes written so far, then room to write into.
    bytes: Vec<u8>,
    len: usize,
    /// Bits not yet in `bytes`: the low `n`, fewer than 8.
    acc: u64,
    n: u32,
}

impl Bits {
    fn with_capacity(bytes: usize) -> Bits {
        Bits { bytes: vec![0; bytes + 8], ..Bits::default() }
    }

    /// Write the low `count` (at most 32) bits of `value`.
    #[inline(always)]
    pub fn put(&mut self, value: u64, count: u32) {
        debug_assert!(count <= 32);
        self.acc = (self.acc << count) | (value & ((1u64 << count) - 1));
        self.n += count;
        if self.len + 8 > self.bytes.len() {
            self.bytes.resize(self.bytes.len() * 2 + 64, 0);
        }
        // All the bits waiting, from the top of a word, go down; only the
        // whole bytes among them are counted as written. (Two shifts: 64
        // is too far for one when nothing waits.)
        let word = (self.acc << 1) << (63 - self.n);
        self.bytes[self.len..self.len + 8].copy_from_slice(&word.to_be_bytes());
        self.len += (self.n / 8) as usize;
        self.n %= 8;
        self.acc &= (1 << self.n) - 1;
    }

    /// Exp-Golomb: `k + 1` in `2 floor(log2(k + 1)) + 1` bits.
    #[inline(always)]
    pub fn ue(&mut self, k: u32) {
        let v = k as u64 + 1;
        let len = 64 - v.leading_zeros();
        if len <= 16 {
            // The zeros in front are the value's own.
            self.put(v, 2 * len - 1);
        } else {
            self.put(0, len - 1);
            self.put(v, len);
        }
    }

    /// A run of `zeros` zeros: `1`, then `zeros - 1` as Exp-Golomb.
    /// Nothing for no zeros.
    #[inline(always)]
    fn run(&mut self, zeros: u32) {
        let len = 32 - zeros.leading_zeros();
        if len <= 16 {
            // The marker sits just above the code's own leading zeros; for
            // no zeros there are no bits at all.
            let count = 2 * len;
            self.put(((1u64 << count) >> 1) | zeros as u64, count);
        } else {
            self.put(1, 1);
            self.ue(zeros - 1);
        }
    }

    /// A run of zeros (or none) and the level after it.
    #[inline(always)]
    fn run_level(&mut self, zeros: u32, level: i32) {
        let code = mag_sign(level) + 1;
        let (run_len, code_len) = (32 - zeros.leading_zeros(), 32 - code.leading_zeros());
        if run_len <= 8 && code_len <= 8 {
            // Both at once, as `run` and `ue` write them.
            let (run_bits, code_bits) = (2 * run_len, 2 * code_len - 1);
            let run = ((1u64 << run_bits) >> 1) | zeros as u64;
            self.put((run << code_bits) | code as u64, run_bits + code_bits);
        } else {
            self.run(zeros);
            self.ue(code - 1);
        }
    }

    /// Pad with zeros to a whole byte.
    pub fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.align();
        self.bytes.truncate(self.len);
        self.bytes
    }
}

/// The signed mapping: 0, -1, 1, -2, 2 to 0, 1, 2, 3, 4.
pub fn mag_sign(v: i32) -> u32 {
    if v >= 0 { (v as u32) * 2 } else { (-(v as i64) * 2 - 1) as u32 }
}

/// A block's rows: `[y][x]`.
type Block = [[f32; 8]; 8];

/// What the fast transform leaves each frequency multiplied by, besides
/// the 8 the pair of passes adds: cos(k pi / 16) sqrt(2), and 1 for k = 0.
const AAN: [f32; 8] = [1.0, 1.387_039_8, 1.306_563, 1.175_875_6, 1.0, 0.785_694_96, 0.541_196_1, 0.275_899_38];

/// One pass of the 8-point DCT down the block (Arai, Agui and Nakajima's:
/// five multiplications), a column at a time in a loop the compiler turns
/// into vector code. Row `k` of the result is frequency `k`, scaled by
/// `AAN[k]` times 2 sqrt(2).
#[inline(always)]
fn dct_pass(d: &Block, out: &mut Block) {
    for i in 0..8 {
        let (t0, t7) = (d[0][i] + d[7][i], d[0][i] - d[7][i]);
        let (t1, t6) = (d[1][i] + d[6][i], d[1][i] - d[6][i]);
        let (t2, t5) = (d[2][i] + d[5][i], d[2][i] - d[5][i]);
        let (t3, t4) = (d[3][i] + d[4][i], d[3][i] - d[4][i]);
        // Even frequencies.
        let (t10, t13) = (t0 + t3, t0 - t3);
        let (t11, t12) = (t1 + t2, t1 - t2);
        let z1 = (t12 + t13) * std::f32::consts::FRAC_1_SQRT_2;
        out[0][i] = t10 + t11;
        out[4][i] = t10 - t11;
        out[2][i] = t13 + z1;
        out[6][i] = t13 - z1;
        // Odd.
        let (o10, o11, o12) = (t4 + t5, t5 + t6, t6 + t7);
        let z5 = (o10 - o12) * 0.382_683_43;
        let z2 = o10 * 0.541_196_1 + z5;
        let z4 = o12 * 1.306_563 + z5;
        let z3 = o11 * std::f32::consts::FRAC_1_SQRT_2;
        let (z11, z13) = (t7 + z3, t7 - z3);
        out[5][i] = z13 + z2;
        out[3][i] = z13 - z2;
        out[1][i] = z11 + z4;
        out[7][i] = z11 - z4;
    }
}

/// The 8x8 DCT of `block`, left scaled and turned on its side:
/// `out[u][v]` is the frequency `u` across and `v` down, times
/// 8 `AAN[u]` `AAN[v]` what the JPEG-normalised transform gives. The
/// quantiser's table takes the scale back out.
#[inline(always)]
fn fdct(block: &Block) -> Block {
    let mut down = [[0f32; 8]; 8];
    dct_pass(block, &mut down);
    let mut turned = [[0f32; 8]; 8];
    for (x, row) in turned.iter_mut().enumerate() {
        for (v, t) in row.iter_mut().enumerate() {
            *t = down[v][x];
        }
    }
    let mut out = [[0f32; 8]; 8];
    dct_pass(&turned, &mut out);
    out
}

/// Where `fdct` leaves each coefficient, in zigzag order.
const TURNED: [usize; 64] = {
    let mut at = [0; 64];
    let mut i = 0;
    while i < 64 {
        at[i] = ZIGZAG[i] % 8 * 8 + ZIGZAG[i] / 8;
        i += 1;
    }
    at
};

/// For each byte of a set of 64 flags in `fdct`'s order, the same flags
/// in zigzag order: `IN_ZIGZAG[byte][its value]`, to be or-ed together.
static IN_ZIGZAG: [[u64; 256]; 8] = {
    let mut place = [0; 64];
    let mut i = 0;
    while i < 64 {
        place[TURNED[i]] = i;
        i += 1;
    }
    let mut table = [[0u64; 256]; 8];
    let mut byte = 0;
    while byte < 8 {
        let mut value = 0;
        while value < 256 {
            let mut bit = 0;
            while bit < 8 {
                if value >> bit & 1 == 1 {
                    table[byte][value] |= 1 << place[byte * 8 + bit];
                }
                bit += 1;
            }
            value += 1;
        }
        byte += 1;
    }
    table
};

/// Quantising, in the order `fdct` leaves its output.
struct Quant {
    /// What turns a transform output into its level: 16 over the divisor,
    /// with the transform's scale taken out.
    scale: [f32; 64],
    /// The largest level each divisor allows.
    limit: [i32; 64],
    dc_shift: u32,
}

impl Quant {
    fn new(factor: u32, dc_shift: u32) -> Quant {
        let mut q = Quant { scale: [0.0; 64], limit: [0; 64], dc_shift };
        for (raster, divisor) in MATRIX.iter().enumerate() {
            let (v, u) = (raster / 8, raster % 8);
            let d = divisor * factor;
            q.scale[u * 8 + v] = 16.0 / (d as f32 * 8.0 * AAN[u] * AAN[v]);
            q.limit[u * 8 + v] = (32767 / d) as i32;
        }
        q
    }

    /// The levels of a transformed block, where it has them, and which
    /// are not zero: bit `i` for the level `i`th in zigzag order.
    #[inline(always)]
    fn levels(&self, f: &Block, levels: &mut [i32; 64]) -> u64 {
        let f = f.as_flattened();
        let mut set = [0u8; 64];
        for i in 0..64 {
            let x = f[i] * self.scale[i];
            let level = ((x.abs() + 0.5) as i32).min(self.limit[i]);
            levels[i] = if x < 0.0 { -level } else { level };
            set[i] = (level != 0) as u8;
        }
        let mut some = 0u64;
        for (eight, table) in set.as_chunks::<8>().0.iter().zip(&IN_ZIGZAG) {
            some |= table[gather_bits(u64::from_le_bytes(*eight)) as usize];
        }
        some
    }
}

/// The low bit of each of a word's eight bytes, as one byte: bit `k` from
/// byte `k`. The bytes must be 0 or 1. (Each byte's bit lands on a place
/// of its own in the product, so nothing carries.)
#[inline(always)]
fn gather_bits(bytes: u64) -> u64 {
    bytes.wrapping_mul(0x0102_0408_1020_4080) >> 56
}

fn encode(p: &View, factor: u32, dc_shift: u32) -> Frame {
    let slices = p.height.div_ceil(16);
    let quant = Quant::new(factor, dc_shift);
    let coded: Vec<(Vec<u8>, Vec<u8>)> = (0..slices)
        .into_par_iter()
        .map(|s| {
            // About what a slice comes to at the bitrates in use.
            let (mut dc, mut ac) = (Bits::with_capacity(p.width / 2), Bits::with_capacity(p.width * 4));
            let cw = p.width / 2;
            for (plane, width, shift) in [(p.y, p.width, -128.0), (p.cb, cw, 0.0), (p.cr, cw, 0.0)] {
                encode_plane(plane, width, p.height, s, shift, &quant, &mut dc, &mut ac);
            }
            if let Some(a) = p.a {
                encode_plane(a, p.width, p.height, s, -128.0, &quant, &mut dc, &mut ac);
            }
            (dc.into_bytes(), ac.into_bytes())
        })
        .collect();
    let quality = 100 - factor;
    let size: usize = coded.iter().map(|(dc, ac)| dc.len() + ac.len() + 8).sum();
    let mut bytes = Vec::with_capacity(size + 5);
    if dc_shift > 0 {
        bytes.extend_from_slice(&[3, dc_shift as u8, 1, quality as u8, slices as u8]);
    } else {
        bytes.extend_from_slice(&[1, quality as u8, slices as u8]);
    }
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
/// repeated past the picture. `shift` is added to every pixel first.
#[allow(clippy::too_many_arguments)]
fn encode_plane(plane: &[u8], width: usize, height: usize, s: usize, shift: f32, q: &Quant, dc: &mut Bits, ac: &mut Bits) {
    let stride = width.div_ceil(8) * 8;
    let mut pred = 0i32;
    let mut run = 0u32;
    let mut block = [[0f32; 8]; 8];
    let mut levels = [0i32; 64];
    let round = if q.dc_shift > 0 { 1 << (q.dc_shift - 1) } else { 0 };
    for by in [0, 8] {
        let top = s * 16 + by;
        for bx in (0..stride).step_by(8) {
            if top + 8 <= height && bx + 8 <= width {
                for (y, lane) in block.iter_mut().enumerate() {
                    let row = &plane[(top + y) * width + bx..][..8];
                    for (l, &p) in lane.iter_mut().zip(row) {
                        *l = p as f32;
                    }
                }
            } else {
                for (y, lane) in block.iter_mut().enumerate() {
                    let row = (top + y).min(height - 1) * width;
                    for (x, l) in lane.iter_mut().enumerate() {
                        *l = plane[row + (bx + x).min(width - 1)] as f32;
                    }
                }
            }
            let f = fdct(&block);
            // The shift moves only the mean: 64 pixels' worth, over the 8
            // the transform's normalisation divides by.
            let level = (f[0][0] / 8.0 + shift * 8.0).round() as i32;
            let value = (level + round) >> q.dc_shift;
            let diff = value - pred;
            pred = value;
            if diff == 0 {
                dc.put(0b11, 2);
            } else {
                dc.ue(mag_sign(diff));
            }
            // Every level, then which are not zero, in zigzag order.
            // Zeros run on from block to block; the DC position counts as
            // one.
            let mut some = q.levels(&f, &mut levels) & !1;
            let mut next = 0;
            while some != 0 {
                let i = some.trailing_zeros();
                some &= some - 1;
                ac.run_level(run + i - next, levels[TURNED[i as usize]]);
                run = 0;
                next = i + 1;
            }
            run += 64 - next;
        }
    }
    ac.run(run);
    dc.align();
    ac.align();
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
    bgra_from_view(p.view())
}

/// As [`bgra_from_planes`], from planes kept anywhere.
pub fn bgra_from_view(p: View) -> Vec<u8> {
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
            let alpha = p.a.map_or(255, |a| a[row * w + x]);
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

    /// The transform as it is defined, `f[v * 8 + u]`: the fast one must
    /// agree with it.
    fn plain_dct(block: &Block) -> [f32; 64] {
        let cos = |k: usize, x: usize| {
            let c = if k == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
            0.5 * c * (((2 * x + 1) as f32 * k as f32 * std::f32::consts::PI) / 16.0).cos()
        };
        std::array::from_fn(|at| {
            let (v, u) = (at / 8, at % 8);
            (0..64).map(|p| block[p / 8][p % 8] * cos(u, p % 8) * cos(v, p / 8)).sum()
        })
    }

    /// Numbers that look random and are the same every run.
    fn noise(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    fn blocks() -> Vec<Block> {
        let mut seed = 7u32;
        let mut blocks: Vec<Block> = vec![[[0.0; 8]; 8], [[255.0; 8]; 8], std::array::from_fn(|y| std::array::from_fn(|x| ((x + y) % 2 * 255) as f32))];
        // Noise, flat areas with a little noise, and edges.
        for kind in 0..300 {
            blocks.push(std::array::from_fn(|y| {
                std::array::from_fn(|x| match kind % 3 {
                    0 => (noise(&mut seed) % 256) as f32,
                    1 => (120 + noise(&mut seed) % 6) as f32,
                    _ => {
                        if x + y > kind % 13 {
                            (200 + noise(&mut seed) % 20) as f32
                        } else {
                            30.0
                        }
                    }
                })
            }));
        }
        blocks
    }

    #[test]
    fn the_fast_transform_is_the_dct_scaled_and_turned() {
        for block in blocks() {
            let (want, got) = (plain_dct(&block), fdct(&block));
            for (at, want) in want.iter().enumerate() {
                let (v, u) = (at / 8, at % 8);
                let unscaled = got[u][v] / (8.0 * AAN[u] * AAN[v]);
                assert!((unscaled - want).abs() < 0.02, "frequency {u} across, {v} down: {unscaled} for {want}");
            }
        }
    }

    #[test]
    fn levels_are_the_coefficients_over_their_divisors_in_zigzag_order() {
        for factor in [1, 4, 20, 64] {
            let q = Quant::new(factor, 0);
            for block in blocks() {
                let want = plain_dct(&block);
                let mut levels = [0i32; 64];
                let some = q.levels(&fdct(&block), &mut levels);
                for (i, &at) in ZIGZAG.iter().enumerate() {
                    let d = (MATRIX[at] * factor) as f32;
                    let exact = 16.0 * want[at] / d;
                    let level = levels[TURNED[i]];
                    // Within rounding of a half, either neighbour will do.
                    let limit = (32767.0 / d).floor();
                    let nearest = (exact.abs() + 0.5).floor().min(limit) * exact.signum();
                    let tie = ((exact.abs() + 0.5).fract() - 0.5).abs() > 0.49;
                    assert!(level as f32 == nearest || (tie && (level as f32 - exact).abs() < 0.52), "coefficient {i} at factor {factor}: {level} for {exact}");
                    assert_eq!(some >> i & 1 == 1, level != 0, "flag {i}");
                }
            }
        }
    }

    #[test]
    fn flags_gather_from_bytes_and_move_to_zigzag_order() {
        for value in 0..256u64 {
            let bytes: [u8; 8] = std::array::from_fn(|k| (value >> k & 1) as u8);
            assert_eq!(gather_bits(u64::from_le_bytes(bytes)), value);
        }
        for (i, &at) in TURNED.iter().enumerate() {
            assert_eq!(IN_ZIGZAG[at / 8][1 << (at % 8)], 1 << i, "the coefficient {i}th in zigzag order");
        }
        assert_eq!(IN_ZIGZAG[3][0b101], IN_ZIGZAG[3][0b001] | IN_ZIGZAG[3][0b100]);
        let mut all: Vec<usize> = TURNED.to_vec();
        all.sort();
        assert_eq!(all, (0..64).collect::<Vec<_>>(), "every coefficient once");
    }

    /// A writer that does nothing clever, to check the fast one against.
    #[derive(Default)]
    struct PlainBits(Vec<bool>);

    impl PlainBits {
        fn put(&mut self, value: u64, count: u32) {
            self.0.extend((0..count).rev().map(|b| value >> b & 1 == 1));
        }
        fn ue(&mut self, k: u32) {
            let v = k as u64 + 1;
            let len = 64 - v.leading_zeros();
            self.put(0, len - 1);
            self.put(v, len);
        }
        fn bytes(mut self) -> Vec<u8> {
            self.0.resize(self.0.len().div_ceil(8) * 8, false);
            self.0.chunks(8).map(|b| b.iter().fold(0, |acc, &bit| acc << 1 | bit as u8)).collect()
        }
    }

    #[test]
    fn runs_and_levels_are_written_as_their_plain_codes() {
        let mut seed = 3u32;
        let (mut fast, mut plain) = (Bits::with_capacity(0), PlainBits::default());
        let runs = [0, 1, 2, 3, 62, 63, 64, 255, 256, 65_535, 65_536, 100_000, 1 << 20];
        let levels = [1, -1, 2, -2, 127, -127, 128, -128, 255, 4000, -4000, 32_767, -32_767];
        for i in 0..4000 {
            let zeros = if i % 3 == 0 { runs[noise(&mut seed) as usize % runs.len()] } else { noise(&mut seed) % 20 };
            let level = if i % 5 == 0 { levels[noise(&mut seed) as usize % levels.len()] } else { noise(&mut seed) as i32 % 9 + 1 };
            fast.run_level(zeros, level);
            if zeros > 0 {
                plain.put(1, 1);
                plain.ue(zeros - 1);
            }
            plain.ue(mag_sign(level));
            if i % 7 == 0 {
                let k = noise(&mut seed) >> (noise(&mut seed) % 32);
                fast.ue(k.min(u32::MAX - 1));
                plain.ue(k.min(u32::MAX - 1));
            }
            if i % 11 == 0 {
                fast.run(zeros);
                if zeros > 0 {
                    plain.put(1, 1);
                    plain.ue(zeros - 1);
                }
                let count = noise(&mut seed) % 33;
                let value = noise(&mut seed) as u64;
                fast.put(value, count);
                plain.put(value, count);
            }
            if i % 97 == 0 {
                fast.align();
                plain.0.resize(plain.0.len().div_ceil(8) * 8, false);
            }
        }
        assert_eq!(fast.into_bytes(), plain.bytes());
    }

    #[test]
    fn nv12_chroma_becomes_two_planes_with_each_row_twice() {
        // 4x4: two rows of two pairs.
        let cb_cr = [10, 20, 30, 40, 50, 60, 70, 80];
        let (mut cb, mut cr) = (vec![9; 3], Vec::new());
        chroma_from_nv12(&cb_cr, 4, 4, &mut cb, &mut cr);
        assert_eq!(cb, [10, 30, 10, 30, 50, 70, 50, 70]);
        assert_eq!(cr, [20, 40, 20, 40, 60, 80, 60, 80]);
        // An odd height: the last row of pairs serves the one row left.
        chroma_from_nv12(&cb_cr, 4, 3, &mut cb, &mut cr);
        assert_eq!(cb, [10, 30, 10, 30, 50, 70]);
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
