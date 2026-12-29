//! Planar YUV to BGRA conversion (the pixel format GPUI uploads).

use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subsampling {
    /// 4:2:0, chroma halved in both directions.
    S420,
    /// 4:2:2, chroma halved horizontally.
    S422,
    /// 4:4:4, full-resolution chroma.
    S444,
    /// Luma only.
    Mono,
}

pub struct Planes<'a, T> {
    pub y: &'a [T],
    pub u: &'a [T],
    pub v: &'a [T],
    /// Strides in samples (not bytes).
    pub y_stride: usize,
    pub uv_stride: usize,
    pub width: usize,
    pub height: usize,
    pub subsampling: Subsampling,
    pub bit_depth: u32,
}

/// Fixed-point (Q14) limited-range YUV to RGB coefficients.
pub(crate) struct Matrix {
    pub(crate) y: i32,
    pub(crate) rv: i32,
    pub(crate) gu: i32,
    pub(crate) gv: i32,
    pub(crate) bu: i32,
}

/// Whether a picture this high is taken to be BT.709 (HD) rather than
/// BT.601.
pub fn is_bt709(height: usize) -> bool {
    height >= 720
}

/// BT.709 for HD, BT.601 for SD: the convention when the stream carries no
/// colour description.
pub(crate) fn matrix_for(height: usize) -> Matrix {
    let (kr, kb) = if is_bt709(height) { (0.2126, 0.0722) } else { (0.299, 0.114) };
    let kg = 1.0 - kr - kb;
    let scale = 16384.0;
    let ys = 255.0 / 219.0;
    let cs = 255.0 / 224.0;
    Matrix {
        y: (ys * scale) as i32,
        rv: (2.0 * (1.0 - kr) * cs * scale) as i32,
        gu: (2.0 * (1.0 - kb) * kb / kg * cs * scale) as i32,
        gv: (2.0 * (1.0 - kr) * kr / kg * cs * scale) as i32,
        bu: (2.0 * (1.0 - kb) * cs * scale) as i32,
    }
}

#[inline]
fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// One pixel: 8-bit-scale `y`, `u`, `v` (already shifted down from higher
/// bit depths) to BGRA. Every conversion path goes through this.
#[inline(always)]
pub(crate) fn pixel(m: &Matrix, y: i32, u: i32, v: i32, px: &mut [u8]) {
    let (yy, u, v) = ((y - 16) * m.y, u - 128, v - 128);
    px[0] = clamp8((yy + m.bu * u + 8192) >> 14);
    px[1] = clamp8((yy - m.gu * u - m.gv * v + 8192) >> 14);
    px[2] = clamp8((yy + m.rv * v + 8192) >> 14);
    px[3] = 255;
}

/// Pixels per block in `to_bgra` (even, so a 4:2:0 or 4:2:2 block starts on
/// a chroma sample).
pub(crate) const BLOCK: usize = 64;

pub fn to_bgra<T>(p: &Planes<'_, T>) -> Vec<u8>
where
    T: Copy + Into<u32> + Sync,
{
    let mut out = vec![0u8; p.width * p.height * 4];
    to_bgra_into(p, &mut out);
    out
}

/// Rows per parallel task: enough work that handing it to another thread
/// costs less than doing it.
pub(crate) const BAND: usize = 64;

/// `to_bgra` into `out`, which holds exactly `width * height` BGRA pixels.
pub fn to_bgra_into<T>(p: &Planes<'_, T>, out: &mut [u8])
where
    T: Copy + Into<u32> + Sync,
{
    let (w, h) = (p.width, p.height);
    assert_eq!(out.len(), w * h * 4);
    let m = matrix_for(h);
    let shift = p.bit_depth.saturating_sub(8);
    let (sx, sy) = match p.subsampling {
        Subsampling::S420 => (1, 1),
        Subsampling::S422 => (1, 0),
        Subsampling::S444 | Subsampling::Mono => (0, 0),
    };
    let mono = p.subsampling == Subsampling::Mono;
    // 8-bit pictures with halved chroma (nearly all video) take the vector
    // path for whole runs of 16 pixels.
    let fast = (shift == 0 && sx == 1 && !mono).then(|| (bytes(p.y), bytes(p.u), bytes(p.v))).and_then(|planes| match planes {
        (Some(y), Some(u), Some(v)) => Some((y, u, v)),
        _ => None,
    });

    let convert = |row: usize, line: &mut [u8]| {
        let y_row = &p.y[row * p.y_stride..][..w];
        let uv_off = (row >> sy) * p.uv_stride;
        let cw = (w + sx) >> sx;
        let (u_row, v_row) = if mono { (&[][..], &[][..]) } else { (&p.u[uv_off..][..cw], &p.v[uv_off..][..cw]) };
        let start = match fast {
            Some((y, u, v)) => {
                rows::half_chroma(&m, &y[row * p.y_stride..][..w], &u[uv_off..][..cw], &v[uv_off..][..cw], line)
            }
            None => 0,
        };
        // A block at a time in fixed-size, branch-free arrays so the
        // compiler can use SIMD; the arithmetic is exactly `pixel`'s.
        for x0 in (start..w).step_by(BLOCK) {
            let n = BLOCK.min(w - x0);
            let (mut yy, mut uu, mut vv) = ([0i32; BLOCK], [0i32; BLOCK], [0i32; BLOCK]);
            for (d, s) in yy.iter_mut().zip(&y_row[x0..x0 + n]) {
                *d = ((*s).into() >> shift) as i32;
            }
            if !mono {
                let c0 = x0 >> sx;
                let cn = ((x0 + n + sx) >> sx) - c0;
                let (us, vs) = (&u_row[c0..c0 + cn], &v_row[c0..c0 + cn]);
                if sx == 1 {
                    for (j, (u, v)) in us.iter().zip(vs).enumerate().take(BLOCK / 2) {
                        let (u, v) = (((*u).into() >> shift) as i32, ((*v).into() >> shift) as i32);
                        (uu[2 * j], uu[2 * j + 1], vv[2 * j], vv[2 * j + 1]) = (u, u, v, v);
                    }
                } else {
                    for (j, (u, v)) in us.iter().zip(vs).enumerate() {
                        (uu[j], vv[j]) = (((*u).into() >> shift) as i32, ((*v).into() >> shift) as i32);
                    }
                }
            } else {
                (uu, vv) = ([128; BLOCK], [128; BLOCK]);
            }
            pack(&m, &yy, &uu, &vv, &mut line[x0 * 4..(x0 + n) * 4]);
        }
    };
    if w == 0 {
        return;
    }
    out.par_chunks_mut(w * 4 * BAND).enumerate().for_each(|(b, band)| {
        for (i, line) in band.chunks_mut(w * 4).enumerate() {
            convert(b * BAND + i, line);
        }
    });
}

/// Whether the GPU converts 4:2:0 pictures as it draws them (GPUI's
/// renderer on Linux and Windows), so decoders hand over NV12 rather than BGRA.
pub const GPU_YUV: bool = cfg!(any(target_os = "linux", target_os = "freebsd", target_os = "windows"));

/// The picture to show for `p` at `scale`: NV12 for the GPU to convert
/// and scale when it can (4:2:0, always at full size: the GPU shrinks it
/// as it draws), else BGRA from `to_bgra_scaled`. Returns (picture,
/// width, height).
pub fn picture<T>(p: &Planes<'_, T>, scale: usize) -> (super::Picture, usize, usize)
where
    T: Copy + Into<u32> + Sync,
{
    if GPU_YUV && p.subsampling == Subsampling::S420 && p.width > 0 && p.height > 0 {
        return (to_nv12(p), p.width, p.height);
    }
    let (bgra, w, h) = to_bgra_scaled(p, scale);
    (super::Picture::Bgra(bgra), w, h)
}

/// One plane of a picture that is drawn as it is (not converted on the
/// CPU). Its memory comes from a pool and goes back there when dropped:
/// such pictures are made on decoding threads and dropped by the UI at the
/// frame rate, megabytes each, and the system allocator keeps freed memory
/// with the thread that asked for it, where another thread's next picture
/// cannot use it.
pub struct Plane(Vec<u8>);

/// Free planes kept for reuse at most, in bytes. More than this is freed.
const POOL_BYTES: usize = 128 << 20;

static POOL: std::sync::Mutex<(Vec<Vec<u8>>, usize)> = std::sync::Mutex::new((Vec::new(), 0));

impl Plane {
    /// `len` zero bytes.
    pub fn new(len: usize) -> Self {
        let reused = {
            let mut pool = POOL.lock().unwrap();
            let found = pool.0.iter().position(|v| v.len() == len);
            found.map(|at| {
                pool.1 -= len;
                pool.0.swap_remove(at)
            })
        };
        match reused {
            Some(mut bytes) => {
                bytes.fill(0);
                Plane(bytes)
            }
            None => Plane(vec![0; len]),
        }
    }
}

impl Drop for Plane {
    fn drop(&mut self) {
        let bytes = std::mem::take(&mut self.0);
        let mut pool = POOL.lock().unwrap();
        if !bytes.is_empty() && pool.1 + bytes.len() <= POOL_BYTES {
            pool.1 += bytes.len();
            pool.0.push(bytes);
        }
    }
}

impl std::ops::Deref for Plane {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::DerefMut for Plane {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl AsRef<[u8]> for Plane {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Planar 4:2:0 to NV12, rows packed, higher bit depths shifted to 8.
pub fn to_nv12<T>(p: &Planes<'_, T>) -> super::Picture
where
    T: Copy + Into<u32> + Sync,
{
    let _t = crate::media::timing::CONVERT.time();
    let (w, h) = (p.width, p.height);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let shift = p.bit_depth.saturating_sub(8);
    let mut y = Plane::new(w * h);
    let mut cb_cr = Plane::new(cw * ch * 2);
    match (bytes(p.y), bytes(p.u), bytes(p.v)) {
        (Some(ys), Some(us), Some(vs)) if shift == 0 => {
            for (row, out) in y.chunks_exact_mut(w).enumerate() {
                out.copy_from_slice(&ys[row * p.y_stride..][..w]);
            }
            for (row, out) in cb_cr.chunks_exact_mut(cw * 2).enumerate() {
                let (u, v) = (&us[row * p.uv_stride..][..cw], &vs[row * p.uv_stride..][..cw]);
                for ((pair, u), v) in out.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                    *pair = [*u, *v];
                }
            }
        }
        _ => {
            let narrow = |s: T| (s.into() >> shift) as u8;
            for (row, out) in y.chunks_exact_mut(w).enumerate() {
                for (d, s) in out.iter_mut().zip(&p.y[row * p.y_stride..][..w]) {
                    *d = narrow(*s);
                }
            }
            for (row, out) in cb_cr.chunks_exact_mut(cw * 2).enumerate() {
                let (u, v) = (&p.u[row * p.uv_stride..][..cw], &p.v[row * p.uv_stride..][..cw]);
                for ((pair, u), v) in out.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                    *pair = [narrow(*u), narrow(*v)];
                }
            }
        }
    }
    super::Picture::Nv12 { y, cb_cr }
}

/// NV12 (rows packed) to BGRA on the CPU, for what needs BGRA: sharing a
/// picture with other apps, upscaling.
pub fn nv12_to_bgra(y: &[u8], cb_cr: &[u8], width: usize, height: usize) -> Vec<u8> {
    let (w, cw) = (width, width.div_ceil(2));
    let mut out = vec![0u8; w * height * 4];
    if w == 0 {
        return out;
    }
    let m = matrix_for(height);
    out.par_chunks_mut(w * 4 * BAND).enumerate().for_each(|(b, band)| {
        for (i, line) in band.chunks_mut(w * 4).enumerate() {
            let row = b * BAND + i;
            let (ys, cs) = (&y[row * w..][..w], &cb_cr[(row / 2) * cw * 2..][..cw * 2]);
            let start = rows::interleaved(&m, ys, cs, line);
            for x0 in (start..w).step_by(BLOCK) {
                let n = BLOCK.min(w - x0);
                let (mut yy, mut uu, mut vv) = ([0i32; BLOCK], [128i32; BLOCK], [128i32; BLOCK]);
                for i in 0..n {
                    let c = (x0 + i) / 2 * 2;
                    (yy[i], uu[i], vv[i]) = (ys[x0 + i] as i32, cs[c] as i32, cs[c + 1] as i32);
                }
                pack(&m, &yy, &uu, &vv, &mut line[x0 * 4..(x0 + n) * 4]);
            }
        }
    });
    out
}

/// `matrix_for(height)` for the GPU: four columns mapping (Y, Cb, Cr, 1),
/// each a byte read as 0 to 1, to (R, G, B, 1).
pub fn gpu_matrix(height: usize) -> [[f32; 4]; 4] {
    let m = matrix_for(height);
    let q = |c: i32| c as f32 / 16384.0;
    let (ys, rv, gu, gv, bu) = (q(m.y), q(m.rv), q(m.gu), q(m.gv), q(m.bu));
    let (black, mid) = (16.0 / 255.0, 128.0 / 255.0);
    [
        [ys, ys, ys, 0.0],
        [0.0, -gu, bu, 0.0],
        [rv, -gv, 0.0, 0.0],
        [-ys * black - rv * mid, -ys * black + (gu + gv) * mid, -ys * black - bu * mid, 1.0],
    ]
}

/// A plane of one-byte samples as bytes (8-bit video is `u8`).
fn bytes<T>(s: &[T]) -> Option<&[u8]> {
    // SAFETY: a one-byte `Copy + Into<u32>` sample (u8, bool) is a valid u8.
    (size_of::<T>() == 1).then(|| unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), s.len()) })
}

/// Whole rows of 8-bit samples to BGRA with exactly `pixel`'s arithmetic,
/// 16 pixels at a time. Each returns how many leading pixels it filled (a
/// multiple of 16, so the rest starts on a chroma sample); the caller does
/// the remainder.
pub(crate) mod rows {
    use super::Matrix;

    #[cfg(target_arch = "aarch64")]
    use std::arch::aarch64::*;

    /// 16 pixels: `y` samples, and the 8 `u` and `v` samples they share in
    /// pairs, stored as BGRA at `dst`.
    ///
    /// # Safety
    /// `dst` must be valid for 64 bytes of writes.
    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    unsafe fn sixteen(m: &Matrix, y: uint8x16_t, u: uint8x8_t, v: uint8x8_t, dst: *mut u8) {
        // SAFETY: NEON is part of every aarch64 CPU; the caller vouches for
        // `dst`.
        unsafe {
            let bias = vdupq_n_s32(8192 - 16 * m.y);
            let half = vdupq_n_s16(128);
            let alpha = vdup_n_u8(255);
            // Four pixels: Q14 sums, then >> 14 clamped to 0..=65535.
            let quad = |y: uint16x4_t, u: int16x4_t, v: int16x4_t| {
                let yy = vmlaq_n_s32(bias, vreinterpretq_s32_u32(vmovl_u16(y)), m.y);
                let (u, v) = (vmovl_s16(u), vmovl_s16(v));
                let b = vmlaq_n_s32(yy, u, m.bu);
                let g = vmlsq_n_s32(vmlsq_n_s32(yy, u, m.gu), v, m.gv);
                let r = vmlaq_n_s32(yy, v, m.rv);
                (vqshrun_n_s32::<14>(b), vqshrun_n_s32::<14>(g), vqshrun_n_s32::<14>(r))
            };
            // Eight pixels, clamped to 0..=255 and stored as BGRA.
            let eight = |y: uint16x8_t, u: int16x8_t, v: int16x8_t, dst: *mut u8| {
                let (b0, g0, r0) = quad(vget_low_u16(y), vget_low_s16(u), vget_low_s16(v));
                let (b1, g1, r1) = quad(vget_high_u16(y), vget_high_s16(u), vget_high_s16(v));
                let b = vqmovn_u16(vcombine_u16(b0, b1));
                let g = vqmovn_u16(vcombine_u16(g0, g1));
                let r = vqmovn_u16(vcombine_u16(r0, r1));
                vst4_u8(dst, uint8x8x4_t(b, g, r, alpha));
            };
            let u = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(u)), half);
            let v = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(v)), half);
            eight(vmovl_u8(vget_low_u8(y)), vzip1q_s16(u, u), vzip1q_s16(v, v), dst);
            eight(vmovl_high_u8(y), vzip2q_s16(u, u), vzip2q_s16(v, v), dst.add(32));
        }
    }

    /// Chroma halved horizontally (4:2:0, 4:2:2) in separate planes: `u`
    /// and `v` hold one sample per two pixels of `y`. `out` is the BGRA row.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn half_chroma(m: &Matrix, y: &[u8], u: &[u8], v: &[u8], out: &mut [u8]) -> usize {
        let n = (out.len() / 4).min(y.len()).min(u.len() * 2).min(v.len() * 2) / 16 * 16;
        for x in (0..n).step_by(16) {
            // SAFETY: x + 16 <= n bounds the 16 `y`, 8 `u` and `v` read and
            // the 64 bytes of `out` written.
            unsafe {
                let (yv, uv, vv) = (vld1q_u8(y.as_ptr().add(x)), vld1_u8(u.as_ptr().add(x / 2)), vld1_u8(v.as_ptr().add(x / 2)));
                sixteen(m, yv, uv, vv, out.as_mut_ptr().add(x * 4));
            }
        }
        n
    }

    /// Chroma halved horizontally and interleaved (NV12): `uv` holds a U, V
    /// pair per two pixels of `y`.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn interleaved(m: &Matrix, y: &[u8], uv: &[u8], out: &mut [u8]) -> usize {
        let n = (out.len() / 4).min(y.len()).min(uv.len()) / 16 * 16;
        for x in (0..n).step_by(16) {
            // SAFETY: x + 16 <= n bounds the 16 `y` and `uv` bytes read and
            // the 64 bytes of `out` written.
            unsafe {
                let c = vld2_u8(uv.as_ptr().add(x));
                sixteen(m, vld1q_u8(y.as_ptr().add(x)), c.0, c.1, out.as_mut_ptr().add(x * 4));
            }
        }
        n
    }

    #[cfg(not(target_arch = "aarch64"))]
    pub(crate) fn half_chroma(_: &Matrix, _: &[u8], _: &[u8], _: &[u8], _: &mut [u8]) -> usize {
        0
    }

    #[cfg(not(target_arch = "aarch64"))]
    pub(crate) fn interleaved(_: &Matrix, _: &[u8], _: &[u8], _: &mut [u8]) -> usize {
        0
    }
}

/// A block of 8-bit-scale samples to BGRA: `pixel`'s arithmetic in
/// fixed-size, branch-free arrays the compiler turns into SIMD. Fills as
/// many pixels as `out` holds (at most `BLOCK`).
#[inline(always)]
pub(crate) fn pack(m: &Matrix, yy: &[i32; BLOCK], uu: &[i32; BLOCK], vv: &[i32; BLOCK], out: &mut [u8]) {
    let mut px = [0u32; BLOCK];
    for i in 0..BLOCK {
        let (y, u, v) = ((yy[i] - 16) * m.y + 8192, uu[i] - 128, vv[i] - 128);
        let b = ((y + m.bu * u) >> 14).clamp(0, 255) as u32;
        let g = ((y - m.gu * u - m.gv * v) >> 14).clamp(0, 255) as u32;
        let r = ((y + m.rv * v) >> 14).clamp(0, 255) as u32;
        px[i] = b | g << 8 | r << 16 | 0xff00_0000;
    }
    for (d, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(&px) {
        *d = s.to_le_bytes();
    }
}

/// The largest whole-number shrink (4 or 2, else 1) that keeps a
/// `width` x `height` picture at least `limit` in both directions: no
/// detail the screen could show is lost.
pub fn scale_for(width: u32, height: u32, limit: Option<(u32, u32)>) -> usize {
    let Some((lw, lh)) = limit.filter(|&(w, h)| w > 0 && h > 0) else { return 1 };
    [4, 2].into_iter().find(|&s| width / s >= lw && height / s >= lh).map_or(1, |s| s as usize)
}

/// Convert, shrinking by `scale` (1, 2 or 4) with a box filter: each
/// output pixel averages the `scale` x `scale` luma samples it covers and
/// the chroma samples covering those. Returns (bgra, width, height). A 4K
/// picture shown at 1080p costs a quarter of the conversion and upload.
pub fn to_bgra_scaled<T>(p: &Planes<'_, T>, scale: usize) -> (Vec<u8>, usize, usize)
where
    T: Copy + Into<u32> + Sync,
{
    let _t = crate::media::timing::CONVERT.time();
    let (w, h) = (p.width, p.height);
    let (ow, oh) = (w / scale.max(1), h / scale.max(1));
    if scale <= 1 || ow == 0 || oh == 0 {
        return (to_bgra(p), w, h);
    }
    let mut out = vec![0u8; ow * oh * 4];
    // The source's matrix: the picture is still that video.
    let m = matrix_for(h);
    let shift = p.bit_depth.saturating_sub(8);
    let (sx, sy) = match p.subsampling {
        Subsampling::S420 => (1, 1),
        Subsampling::S422 => (1, 0),
        Subsampling::S444 | Subsampling::Mono => (0, 0),
    };
    let mono = p.subsampling == Subsampling::Mono;
    // Chroma samples under one output pixel, across and down.
    let (cx, cy) = (scale >> sx, scale >> sy);
    let avg = |sum: u32, n: u32| (((sum + n / 2) / n) >> shift) as i32;

    out.par_chunks_mut(ow * 4).enumerate().for_each(|(oy, line)| {
        let mut ys = vec![0u32; ow];
        for k in 0..scale {
            let row = &p.y[(oy * scale + k) * p.y_stride..][..ow * scale];
            for (sum, box_) in ys.iter_mut().zip(row.chunks_exact(scale)) {
                *sum += box_.iter().map(|&s| s.into()).sum::<u32>();
            }
        }
        let (mut us, mut vs) = (vec![0u32; ow], vec![0u32; ow]);
        if !mono {
            for k in 0..cy {
                let at = (oy * cy + k) * p.uv_stride;
                let (u, v) = (&p.u[at..][..ow * cx], &p.v[at..][..ow * cx]);
                for (i, (bu, bv)) in u.chunks_exact(cx).zip(v.chunks_exact(cx)).enumerate() {
                    us[i] += bu.iter().map(|&s| s.into()).sum::<u32>();
                    vs[i] += bv.iter().map(|&s| s.into()).sum::<u32>();
                }
            }
        }
        let (ny, nc) = ((scale * scale) as u32, (cx * cy) as u32);
        for x0 in (0..ow).step_by(BLOCK) {
            let n = BLOCK.min(ow - x0);
            let (mut yy, mut uu, mut vv) = ([0i32; BLOCK], [128i32; BLOCK], [128i32; BLOCK]);
            for i in 0..n {
                yy[i] = avg(ys[x0 + i], ny);
                if !mono {
                    (uu[i], vv[i]) = (avg(us[x0 + i], nc), avg(vs[x0 + i], nc));
                }
            }
            pack(&m, &yy, &uu, &vv, &mut line[x0 * 4..(x0 + n) * 4]);
        }
    });
    (out, ow, oh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(y: u8, u: u8, v: u8, height: usize) -> [u8; 4] {
        let (w, h) = (2, height);
        let ys = vec![y; w * h];
        let cs_u = vec![u; w * h];
        let cs_v = vec![v; w * h];
        let out = to_bgra(&Planes {
            y: &ys,
            u: &cs_u,
            v: &cs_v,
            y_stride: w,
            uv_stride: w,
            width: w,
            height: h,
            subsampling: Subsampling::S444,
            bit_depth: 8,
        });
        out[..4].try_into().unwrap()
    }

    #[test]
    fn limited_range_black_and_white() {
        assert_eq!(convert(16, 128, 128, 2), [0, 0, 0, 255]);
        assert_eq!(convert(235, 128, 128, 2), [255, 255, 255, 255]);
    }

    #[test]
    fn bt601_red_and_bt709_red() {
        // Pure red in limited-range BT.601 is Y=81 U=90 V=240.
        let [b, g, r, _] = convert(81, 90, 240, 2);
        assert!(r >= 253 && g <= 2 && b <= 2, "601 red -> {r},{g},{b}");
        // Pure red in limited-range BT.709 is Y=63 U=102 V=240.
        let [b, g, r, _] = convert(63, 102, 240, 720);
        assert!(r >= 253 && g <= 2 && b <= 2, "709 red -> {r},{g},{b}");
    }

    #[test]
    fn ten_bit_matches_eight_bit() {
        let (w, h) = (2, 2);
        let y = vec![235u16 << 2; w * h];
        let c = vec![128u16 << 2; w * h];
        let out = to_bgra(&Planes {
            y: &y,
            u: &c,
            v: &c,
            y_stride: w,
            uv_stride: w,
            width: w,
            height: h,
            subsampling: Subsampling::S444,
            bit_depth: 10,
        });
        assert_eq!(&out[..4], &[255, 255, 255, 255]);
    }

    /// The block path against `pixel` one sample at a time, on noise, for
    /// every layout, odd sizes, padded strides and widths that end
    /// mid-block.
    #[test]
    fn blocks_match_the_per_pixel_reference() {
        let mut seed = 0x2545f491u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for sub in [Subsampling::S420, Subsampling::S422, Subsampling::S444, Subsampling::Mono] {
            for (w, h) in [(1, 1), (3, 5), (63, 2), (64, 3), (65, 4), (129, 7), (200, 720)] {
                for depth in [8u32, 10] {
                    let (sx, sy) = match sub {
                        Subsampling::S420 => (1, 1),
                        Subsampling::S422 => (1, 0),
                        _ => (0, 0),
                    };
                    let (ys, cs) = (w + 3, ((w + sx) >> sx) + 5);
                    let ch = (h + sy) >> sy;
                    let max = (1u32 << depth) - 1;
                    let mut plane = |len: usize| (0..len).map(|_| (noise() & max) as u16).collect::<Vec<_>>();
                    let (y, u, v) = (plane(ys * h), plane(cs * ch), plane(cs * ch));
                    let planes = Planes {
                        y: &y,
                        u: &u,
                        v: &v,
                        y_stride: ys,
                        uv_stride: cs,
                        width: w,
                        height: h,
                        subsampling: sub,
                        bit_depth: depth,
                    };
                    let got = to_bgra(&planes);
                    let m = matrix_for(h);
                    let s = depth - 8;
                    let mut want = vec![0u8; w * h * 4];
                    for row in 0..h {
                        for x in 0..w {
                            let c = (row >> sy) * cs + (x >> sx);
                            let (cu, cv) =
                                if sub == Subsampling::Mono { (128, 128) } else { (u[c] as i32 >> s, v[c] as i32 >> s) };
                            let at = (row * w + x) * 4;
                            pixel(&m, y[row * ys + x] as i32 >> s, cu, cv, &mut want[at..at + 4]);
                        }
                    }
                    assert!(got == want, "{sub:?} {w}x{h} {depth}-bit");
                    if depth == 8 {
                        let narrow = |p: &[u16]| p.iter().map(|&s| s as u8).collect::<Vec<_>>();
                        let (y, u, v) = (narrow(&y), narrow(&u), narrow(&v));
                        let eight = to_bgra(&Planes {
                            y: &y,
                            u: &u,
                            v: &v,
                            y_stride: ys,
                            uv_stride: cs,
                            width: w,
                            height: h,
                            subsampling: sub,
                            bit_depth: 8,
                        });
                        assert!(eight == want, "{sub:?} {w}x{h} u8");
                    }
                }
            }
        }
    }

    /// The shrinking converter against a box average of each output pixel
    /// worked out one sample at a time, then `pixel`.
    #[test]
    fn scaled_conversion_averages_each_box() {
        let mut seed = 0x9e3779b9u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for sub in [Subsampling::S420, Subsampling::S422, Subsampling::S444, Subsampling::Mono] {
            for scale in [2usize, 4] {
                for (w, h) in [(8, 8), (13, 9), (130, 17), (259, 723)] {
                    for depth in [8u32, 10] {
                        let (sx, sy) = match sub {
                            Subsampling::S420 => (1, 1),
                            Subsampling::S422 => (1, 0),
                            _ => (0, 0),
                        };
                        let (ys, cs, ch) = (w + 7, ((w + sx) >> sx) + 3, (h + sy) >> sy);
                        let max = (1u32 << depth) - 1;
                        let mut plane = |len: usize| (0..len).map(|_| (noise() & max) as u16).collect::<Vec<_>>();
                        let (y, u, v) = (plane(ys * h), plane(cs * ch), plane(cs * ch));
                        let planes = Planes {
                            y: &y,
                            u: &u,
                            v: &v,
                            y_stride: ys,
                            uv_stride: cs,
                            width: w,
                            height: h,
                            subsampling: sub,
                            bit_depth: depth,
                        };
                        let (got, ow, oh) = to_bgra_scaled(&planes, scale);
                        assert_eq!((ow, oh), (w / scale, h / scale));
                        let (m, shift) = (matrix_for(h), depth - 8);
                        let (cx, cy) = (scale >> sx, scale >> sy);
                        let avg = |sum: u32, n: usize| (((sum + n as u32 / 2) / n as u32) >> shift) as i32;
                        let mut want = vec![0u8; ow * oh * 4];
                        for oy in 0..oh {
                            for ox in 0..ow {
                                let mut ysum = 0;
                                for dy in 0..scale {
                                    for dx in 0..scale {
                                        ysum += y[(oy * scale + dy) * ys + ox * scale + dx] as u32;
                                    }
                                }
                                let (mut us, mut vs) = (0, 0);
                                for dy in 0..cy {
                                    for dx in 0..cx {
                                        let at = (oy * cy + dy) * cs + ox * cx + dx;
                                        (us, vs) = (us + u[at] as u32, vs + v[at] as u32);
                                    }
                                }
                                let (cu, cv) =
                                    if sub == Subsampling::Mono { (128, 128) } else { (avg(us, cx * cy), avg(vs, cx * cy)) };
                                let at = (oy * ow + ox) * 4;
                                pixel(&m, avg(ysum, scale * scale), cu, cv, &mut want[at..at + 4]);
                            }
                        }
                        assert!(got == want, "{sub:?} x{scale} {w}x{h} {depth}-bit");
                    }
                }
            }
        }
        // Scale 1, or too small to shrink: the plain conversion.
        let (y, c) = ([100u8; 4], [128u8; 1]);
        let tiny = Planes { y: &y, u: &c, v: &c, y_stride: 2, uv_stride: 1, width: 2, height: 2, subsampling: Subsampling::S420, bit_depth: 8 };
        assert_eq!(to_bgra_scaled(&tiny, 4), (to_bgra(&tiny), 2, 2));
    }

    /// NV12 packing on noise (odd sizes, padded strides, 8 and 10-bit):
    /// the planes it makes, and the CPU conversion of them, which must be
    /// exactly `to_bgra`'s.
    #[test]
    fn nv12_holds_the_same_picture() {
        let mut seed = 0x1234_5678u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for (w, h) in [(1, 1), (3, 5), (17, 2), (65, 4), (200, 720)] {
            for depth in [8u32, 10] {
                let (cw, ch) = (usize::div_ceil(w, 2), usize::div_ceil(h, 2));
                let (ys, cs) = (w + 5, cw + 3);
                let max = (1u32 << depth) - 1;
                let mut plane = |len: usize| (0..len).map(|_| (noise() & max) as u16).collect::<Vec<_>>();
                let (y, u, v) = (plane(ys * h), plane(cs * ch), plane(cs * ch));
                let planes = Planes { y: &y, u: &u, v: &v, y_stride: ys, uv_stride: cs, width: w, height: h, subsampling: Subsampling::S420, bit_depth: depth };
                let check = |got: crate::media::video::Picture, want_bgra: Vec<u8>, what: &str| {
                    let crate::media::video::Picture::Nv12 { y: gy, cb_cr } = got else { panic!("{what}: not NV12") };
                    let s = depth - 8;
                    for row in 0..h {
                        for x in 0..w {
                            assert_eq!(gy[row * w + x] as u16, y[row * ys + x] >> s, "{what}: luma {x},{row}");
                        }
                    }
                    for row in 0..ch {
                        for x in 0..cw {
                            let at = (row * cw + x) * 2;
                            assert_eq!((cb_cr[at] as u16, cb_cr[at + 1] as u16), (u[row * cs + x] >> s, v[row * cs + x] >> s), "{what}: chroma {x},{row}");
                        }
                    }
                    assert!(nv12_to_bgra(&gy, &cb_cr, w, h) == want_bgra, "{what}: conversion");
                };
                let what = format!("{w}x{h} {depth}-bit");
                check(to_nv12(&planes), to_bgra(&planes), &what);
                if depth == 8 {
                    let narrow = |p: &[u16]| p.iter().map(|&s| s as u8).collect::<Vec<_>>();
                    let (y8, u8s, v8) = (narrow(&y), narrow(&u), narrow(&v));
                    let planes = Planes { y: &y8, u: &u8s, v: &v8, y_stride: ys, uv_stride: cs, width: w, height: h, subsampling: Subsampling::S420, bit_depth: 8 };
                    check(to_nv12(&planes), to_bgra(&planes), &format!("{what} u8"));
                }
            }
        }
    }

    /// The matrix the GPU converts with gives the CPU's colours, to within
    /// the CPU's fixed-point rounding.
    #[test]
    fn gpu_matrix_matches_the_cpu() {
        for height in [480, 1080] {
            let (gm, m) = (gpu_matrix(height), matrix_for(height));
            for y in (0..=255).step_by(5) {
                for u in (0..=255).step_by(15) {
                    for v in (0..=255).step_by(15) {
                        let mut px = [0u8; 4];
                        pixel(&m, y, u, v, &mut px);
                        let input = [y as f32 / 255.0, u as f32 / 255.0, v as f32 / 255.0, 1.0];
                        let channel = |c: usize| {
                            let x: f32 = (0..4).map(|k| gm[k][c] * input[k]).sum();
                            (x.clamp(0.0, 1.0) * 255.0).round() as i32
                        };
                        let (r, g, b) = (channel(0), channel(1), channel(2));
                        let near = |gpu: i32, cpu: u8| (gpu - cpu as i32).abs() <= 1;
                        assert!(near(r, px[2]) && near(g, px[1]) && near(b, px[0]), "{height}: {y},{u},{v} gpu {r},{g},{b} cpu {:?}", px);
                    }
                }
            }
            assert_eq!(gm[0][3] + gm[1][3] + gm[2][3], 0.0, "no alpha from colour");
            assert_eq!(gm[3][3], 1.0, "opaque");
        }
    }

    /// Time a 1080p 8-bit 4:2:0 conversion: `cargo test --release
    /// conversion_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn conversion_speed() {
        let (w, h) = (1920, 1080);
        let y: Vec<u8> = (0..w * h).map(|i| (i * 7 % 220 + 16) as u8).collect();
        let c: Vec<u8> = (0..w * h / 4).map(|i| (i * 13 % 224 + 16) as u8).collect();
        let p = Planes { y: &y, u: &c, v: &c, y_stride: w, uv_stride: w / 2, width: w, height: h, subsampling: Subsampling::S420, bit_depth: 8 };
        let one = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        for (name, pool) in [("1 thread", Some(&one)), ("all threads", None)] {
            let run = || {
                let start = std::time::Instant::now();
                for _ in 0..50 {
                    std::hint::black_box(to_bgra(&p));
                }
                let fresh = start.elapsed() / 50;
                let mut out = vec![0u8; w * h * 4];
                let start = std::time::Instant::now();
                for _ in 0..50 {
                    to_bgra_into(&p, std::hint::black_box(&mut out));
                }
                (fresh, start.elapsed() / 50)
            };
            let t = match pool { Some(pool) => pool.install(run), None => run() };
            eprintln!("{name}: fresh buffer {:?}, reused {:?} per frame", t.0, t.1);
        }
    }

    #[test]
    fn shrinking_never_goes_below_the_screen() {
        assert_eq!(scale_for(3840, 2160, Some((1920, 1080))), 2);
        assert_eq!(scale_for(3840, 2160, Some((960, 540))), 4);
        assert_eq!(scale_for(3840, 2160, Some((1600, 900))), 2);
        assert_eq!(scale_for(3840, 2160, Some((1921, 1080))), 1);
        assert_eq!(scale_for(3840, 2160, Some((2560, 1440))), 1);
        assert_eq!(scale_for(1920, 1080, Some((1920, 1080))), 1);
        assert_eq!(scale_for(1920, 1080, Some((1200, 760))), 1);
        assert_eq!(scale_for(1920, 1080, None), 1);
        assert_eq!(scale_for(1920, 1080, Some((0, 0))), 1);
    }
}
