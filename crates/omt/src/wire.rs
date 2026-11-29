//! The bytes on the wire: frame headers, the commands receivers send, and
//! building and reading video and audio frames.
//!
//! Every frame is a 16-byte little-endian header (version 1, type,
//! timestamp in 100 ns ticks, per-frame metadata length, data length),
//! then for video a 32-byte header (codec, size, frame rate, aspect, flags,
//! colour space) and the VMX frame, for audio a 24-byte header (codec,
//! rate, samples per channel, channels, which channels are present) and
//! 32-bit float planes, for metadata UTF-8 XML.

use std::io::Read;

pub const VIDEO: u8 = 2;
pub const AUDIO: u8 = 4;
pub const METADATA: u8 = 1;
pub const VMX1: u32 = u32::from_le_bytes(*b"VMX1");
pub const FPA1: u32 = u32::from_le_bytes(*b"FPA1");
pub const PREVIEW_FLAG: i32 = 8;
/// The VMX frame has an alpha plane.
pub const ALPHA_FLAG: i32 = 2;
pub const BT709: i32 = 709;

pub const SUBSCRIBE_VIDEO: &str = r#"<OMTSubscribe Video="true" />"#;
pub const SUBSCRIBE_AUDIO: &str = r#"<OMTSubscribe Audio="true" />"#;
pub const SUBSCRIBE_METADATA: &str = r#"<OMTSubscribe Metadata="true" />"#;
pub const PREVIEW_ON: &str = r#"<OMTSettings Preview="true" />"#;
pub const PREVIEW_OFF: &str = r#"<OMTSettings Preview="false" />"#;

/// The largest frame either side reads.
pub const MAX_DATA: usize = 10 * 1024 * 1024;

/// A frame header: version 1, type, timestamp, no per-frame metadata, and
/// the length of what follows.
pub fn header(out: &mut Vec<u8>, kind: u8, ticks: i64, len: usize) {
    out.push(1);
    out.push(kind);
    out.extend_from_slice(&ticks.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(len as i32).to_le_bytes());
}

/// A frame as read: its type, timestamp and data (everything after the
/// 16-byte header).
pub struct Frame {
    pub kind: u8,
    pub ticks: i64,
    /// Bytes of per-frame metadata at the end of `data`.
    pub metadata: usize,
    pub data: Vec<u8>,
}

/// The next frame; `None` once the other side has gone or sent something
/// that is not OMT.
pub fn read_frame(r: &mut impl Read) -> Option<Frame> {
    let mut h = [0u8; 16];
    r.read_exact(&mut h).ok()?;
    let len = i32::from_le_bytes(h[12..16].try_into().unwrap());
    if !(0..=MAX_DATA as i32).contains(&len) {
        return None;
    }
    let mut data = vec![0u8; len as usize];
    r.read_exact(&mut data).ok()?;
    let metadata = (u16::from_le_bytes(h[10..12].try_into().unwrap()) as usize).min(data.len());
    Some(Frame { kind: h[1], ticks: i64::from_le_bytes(h[2..10].try_into().unwrap()), metadata, data })
}

/// A command frame (metadata XML, no terminator).
pub fn command(text: &str) -> Vec<u8> {
    let mut f = Vec::with_capacity(16 + text.len());
    header(&mut f, METADATA, 0, text.len());
    f.extend_from_slice(text.as_bytes());
    f
}

/// A frame rate as OMT's numerator and denominator: the closest standard
/// rate (30 is 30, not 29.97), else whole frames per second.
pub fn frame_rate(fps: f64) -> (i32, i32) {
    let known = [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (60, 1)];
    known
        .into_iter()
        .map(|(n, d)| ((fps - n as f64 / d as f64).abs(), (n, d)))
        .filter(|(off, _)| *off < 0.2)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, r)| r)
        .unwrap_or(((fps.round() as i32).clamp(1, 240), 1))
}

/// A video frame: headers then `payload` (the whole VMX frame, or its
/// preview prefix).
pub fn video_frame(ticks: i64, (w, h): (usize, usize), fps: f64, flags: i32, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(48 + payload.len());
    header(&mut f, VIDEO, ticks, 32 + payload.len());
    let (n, d) = frame_rate(fps);
    for v in [VMX1 as i32, w as i32, h as i32, n, d] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&(w as f32 / h as f32).to_le_bytes());
    f.extend_from_slice(&flags.to_le_bytes());
    f.extend_from_slice(&BT709.to_le_bytes());
    f.extend_from_slice(payload);
    f
}

/// An audio frame from interleaved stereo: both channels present, as float
/// planes.
pub fn audio_frame(ticks: i64, rate: u32, stereo: &[f32]) -> Vec<u8> {
    let samples = stereo.len() / 2;
    let mut f = Vec::with_capacity(40 + samples * 8);
    header(&mut f, AUDIO, ticks, 24 + samples * 8);
    for v in [FPA1 as i32, rate as i32, samples as i32, 2] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&0b11u32.to_le_bytes());
    f.extend_from_slice(&0i32.to_le_bytes());
    for ch in 0..2 {
        for s in stereo.iter().skip(ch).step_by(2) {
            f.extend_from_slice(&s.to_le_bytes());
        }
    }
    f
}

/// A received video frame's header, and its VMX bytes.
#[derive(Debug)]
pub struct Video<'a> {
    pub width: usize,
    pub height: usize,
    pub rate: (i32, i32),
    pub flags: i32,
    pub color_space: i32,
    pub vmx: &'a [u8],
}

fn i32_at(d: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

/// Read a video frame's data; `None` if it is not VMX or is cut short.
pub fn parse_video(f: &Frame) -> Option<Video<'_>> {
    let d = &f.data[..f.data.len() - f.metadata];
    if i32_at(d, 0)? as u32 != VMX1 {
        return None;
    }
    let (w, h) = (i32_at(d, 4)?, i32_at(d, 8)?);
    if !(16..=7680).contains(&w) || !(16..=4320).contains(&h) || !(w as u32).is_multiple_of(2) {
        return None;
    }
    Some(Video {
        width: w as usize,
        height: h as usize,
        rate: (i32_at(d, 12)?, i32_at(d, 16)?),
        flags: i32_at(d, 24)?,
        color_space: i32_at(d, 28)?,
        vmx: d.get(32..)?,
    })
}

/// Read an audio frame as interleaved stereo (a mono source on both sides;
/// channels past the second dropped). `None` if it is not FPA1.
pub fn parse_audio(f: &Frame) -> Option<(u32, Vec<f32>)> {
    let d = &f.data[..f.data.len() - f.metadata];
    if i32_at(d, 0)? as u32 != FPA1 {
        return None;
    }
    let rate = i32_at(d, 4)?;
    let samples = i32_at(d, 8)?;
    let channels = i32_at(d, 12)?;
    let active = i32_at(d, 16)? as u32;
    if !(1..=384_000).contains(&rate) || !(0..=1_000_000).contains(&samples) || !(1..=32).contains(&channels) {
        return None;
    }
    let samples = samples as usize;
    // Planes of the channels present, in order; missing ones are silent.
    let mut planes: Vec<Option<&[u8]>> = Vec::new();
    let mut at = 24;
    for ch in 0..channels as u32 {
        if active & (1 << ch) != 0 {
            let plane = d.get(at..at + samples * 4)?;
            planes.push(Some(plane));
            at += samples * 4;
        } else {
            planes.push(None);
        }
    }
    let sample = |p: Option<&[u8]>, i: usize| p.map_or(0.0, |p| f32::from_le_bytes(p[i * 4..i * 4 + 4].try_into().unwrap()));
    let (l, r) = (planes[0], if channels > 1 { planes[1] } else { planes[0] });
    let mut out = Vec::with_capacity(samples * 2);
    for i in 0..samples {
        out.push(sample(l, i));
        out.push(sample(r, i));
    }
    Some((rate as u32, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_read_back_as_written() {
        let f = video_frame(1234, (64, 32), 29.97, 0, b"vmxbytes");
        let frame = read_frame(&mut &f[..]).unwrap();
        assert_eq!((frame.kind, frame.ticks), (VIDEO, 1234));
        let v = parse_video(&frame).unwrap();
        assert_eq!((v.width, v.height, v.rate, v.color_space, v.vmx), (64, 32, (30000, 1001), 709, &b"vmxbytes"[..]));
        let a = audio_frame(5, 48000, &[0.25, -0.5, 0.75, -1.0]);
        let (rate, stereo) = parse_audio(&read_frame(&mut &a[..]).unwrap()).unwrap();
        assert_eq!((rate, stereo), (48000, vec![0.25, -0.5, 0.75, -1.0]));
    }

    #[test]
    fn frame_rates_are_the_closest_standard_one() {
        assert_eq!(frame_rate(59.94), (60000, 1001));
        assert_eq!(frame_rate(30.0), (30, 1));
        assert_eq!(frame_rate(29.97), (30000, 1001));
        assert_eq!(frame_rate(12.0), (12, 1));
    }

    #[test]
    fn what_is_not_omt_is_refused_without_panicking() {
        assert!(read_frame(&mut &[1u8, 2, 0, 0][..]).is_none(), "cut short");
        let mut huge = vec![1u8, 2];
        huge.extend_from_slice(&[0; 8]);
        huge.extend_from_slice(&[0; 2]);
        huge.extend_from_slice(&i32::MAX.to_le_bytes());
        assert!(read_frame(&mut &huge[..]).is_none(), "too large");
        let bad = Frame { kind: VIDEO, ticks: 0, metadata: 0, data: vec![0; 10] };
        assert!(parse_video(&bad).is_none());
        // Audio claiming more samples than it carries.
        let mut a = audio_frame(0, 48000, &[0.1, 0.2]);
        a[24..28].copy_from_slice(&1000i32.to_le_bytes());
        assert!(parse_audio(&read_frame(&mut &a[..]).unwrap()).is_none());
    }
}
