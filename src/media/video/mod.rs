//! Video decoding. Each codec backend turns compressed access units into BGRA
//! frames tagged with the presentation timestamp they were fed.
//!
//! The OS hardware decoder is preferred where one exists (VideoToolbox on
//! macOS); otherwise H.264 uses OpenH264 and AV1 uses rav1d. VP8 always uses
//! this project's own decoder.

pub mod av1;
pub mod bitstream;
pub mod h264;
mod sections;
pub mod hevc;
#[cfg(target_os = "macos")]
pub mod videotoolbox;
pub mod vp8;
pub mod yuv;

use anyhow::{Result, anyhow, bail};
use symphonia::core::codecs::video::well_known::extra_data::{
    VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG, VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
    VIDEO_EXTRA_DATA_ID_HEVC_DECODER_CONFIG,
};
use symphonia::core::codecs::video::well_known::{CODEC_ID_AV1, CODEC_ID_H264, CODEC_ID_HEVC, CODEC_ID_VP8, CODEC_ID_VP9};
use symphonia::core::codecs::video::{VideoCodecId, VideoCodecParameters};

pub struct DecodedFrame {
    /// Presentation timestamp in the track's timebase.
    pub pts: i64,
    pub width: u32,
    pub height: u32,
    pub picture: Picture,
}

/// A decoded picture's pixels.
pub enum Picture {
    /// BGRA, rows packed.
    Bgra(Vec<u8>),
    /// 8-bit 4:2:0 in two planes, rows packed: luma, then a Cb, Cr pair
    /// for each 2x2 block. Only where the GPU draws it (`yuv::GPU_YUV`),
    /// converting it as it draws.
    Nv12 { y: yuv::Plane, cb_cr: yuv::Plane },
    /// A hardware decoder's own buffer, lent until dropped, as the
    /// picture GPUI draws by reading it in place. The decoder makes it, so
    /// its buffers and their layout are known to nobody else: the windows
    /// take GPUI's type, and what needs the pixels on the CPU asks
    /// `lent_bgra` or `lent_nv12`.
    #[cfg(target_os = "linux")]
    Lent(gpui::YuvImage),
}

/// A lent picture (`Picture::Lent`) read back as BGRA; black if it cannot
/// be read.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn lent_bgra(image: &gpui::YuvImage) -> Vec<u8> {
    #[cfg(target_os = "linux")]
    return hevc::v4l2::lent_bgra(image);
    #[cfg(not(target_os = "linux"))]
    vec![0; image.width() as usize * image.height() as usize * 4]
}

/// A lent picture (`Picture::Lent`) read back as NV12 planes (luma, then
/// the Cb, Cr pairs); `None` if it cannot be read.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn lent_nv12(image: &gpui::YuvImage) -> Option<(yuv::Plane, yuv::Plane)> {
    #[cfg(target_os = "linux")]
    return hevc::v4l2::lent_nv12(image);
    #[cfg(not(target_os = "linux"))]
    None
}

impl Picture {
    /// The pixels, if BGRA.
    pub fn as_bgra(&self) -> Option<&[u8]> {
        match self {
            Picture::Bgra(bgra) => Some(bgra),
            _ => None,
        }
    }

    /// BGRA, converted on the CPU if need be.
    pub fn bgra(&self, width: u32, height: u32) -> std::borrow::Cow<'_, [u8]> {
        match self {
            Picture::Bgra(bgra) => bgra.into(),
            Picture::Nv12 { y, cb_cr } => yuv::nv12_to_bgra(y, cb_cr, width as usize, height as usize).into(),
            #[cfg(target_os = "linux")]
            Picture::Lent(image) => lent_bgra(image).into(),
        }
    }

    /// BGRA, converting on the CPU if need be.
    pub fn into_bgra(self, width: u32, height: u32) -> Vec<u8> {
        match self {
            Picture::Bgra(bgra) => bgra,
            Picture::Nv12 { y, cb_cr } => yuv::nv12_to_bgra(&y, &cb_cr, width as usize, height as usize),
            #[cfg(target_os = "linux")]
            Picture::Lent(image) => lent_bgra(&image),
        }
    }
}

pub trait VideoDecoder: Send {
    /// Shown in the info panel, e.g. "VideoToolbox (hardware)".
    fn name(&self) -> &'static str;
    /// Decode one access unit. May return zero or more frames, in any order.
    fn decode(&mut self, data: &[u8], pts: i64) -> Result<Vec<DecodedFrame>>;
    /// Take one access unit to decode ahead of its turn, if this decoder
    /// works ahead and has room for it: its frames come out of later
    /// `decode` calls, in order. False when not taken; the caller then
    /// gives it to `decode` as usual.
    fn feed(&mut self, _data: &[u8], _pts: i64) -> bool {
        false
    }
    /// Whether decoding can start at this access unit.
    fn is_keyframe(&self, data: &[u8]) -> bool;
    /// Whether no other frame refers to this access unit, so video that is
    /// behind can leave it undecoded without harming the frames after it.
    fn is_droppable(&self, _data: &[u8]) -> bool {
        false
    }
    /// Return frames still buffered inside the decoder (end of stream).
    fn flush(&mut self) -> Result<Vec<DecodedFrame>>;
    /// The same a part at a time, for decoders that hold more frames than
    /// should be in memory outside them at once: `None` when there are no
    /// more, and from decoders that hold few, which only `flush`.
    fn flush_some(&mut self) -> Result<Option<Vec<DecodedFrame>>> {
        Ok(None)
    }
    /// Discard all state after a seek. Frames until the next keyframe are
    /// dropped, and frames before `discard_before` are decoded (they are
    /// references) but not colour-converted or returned.
    fn reset(&mut self, discard_before: i64) -> Result<()>;
    /// The largest size frames can be shown at (physical pixels). Decoders
    /// that convert colour on the CPU may return smaller frames down to this
    /// size; others ignore it.
    fn set_output_limit(&mut self, _limit: Option<(u32, u32)>) {}
    /// Told how late (positive, in seconds) or early the frames just
    /// returned were for the clock, for decoders that hold work ahead: the
    /// caller cannot leave out access units they have already taken.
    fn set_lag(&mut self, _secs: f64) {}
    /// How many frames the decoder left out to catch up since last asked.
    fn take_dropped(&mut self) -> usize {
        0
    }
    /// A switch for decoding ahead of what is asked for, which costs
    /// memory. Off to begin with; `None` from decoders that never do.
    fn read_ahead(&self) -> Option<ReadAhead> {
        None
    }
}

/// Switches a decoder's reading ahead on or off, from any thread.
pub type ReadAhead = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

/// Puts frames from a decoder that emits decode order into display order.
/// `depth` is the most frames that can follow a frame in decode order but
/// precede it in display order, as the stream's SPS declares (0 for codecs
/// that never reorder at output, VP9 and AV1). Exact for conforming streams.
pub(crate) struct Reorder {
    depth: usize,
    held: Vec<DecodedFrame>,
}

impl Reorder {
    pub(crate) fn new(depth: usize) -> Self {
        Self { depth, held: Vec::new() }
    }

    pub(crate) fn push(&mut self, frames: impl IntoIterator<Item = DecodedFrame>) -> Vec<DecodedFrame> {
        for f in frames {
            let at = self.held.partition_point(|e| e.pts <= f.pts);
            self.held.insert(at, f);
        }
        let excess = self.held.len().saturating_sub(self.depth);
        self.held.drain(..excess).collect()
    }

    pub(crate) fn drain(&mut self) -> Vec<DecodedFrame> {
        std::mem::take(&mut self.held)
    }
}

pub fn codec_name(id: VideoCodecId) -> &'static str {
    match id {
        CODEC_ID_H264 => "H.264",
        CODEC_ID_HEVC => "HEVC",
        CODEC_ID_AV1 => "AV1",
        CODEC_ID_VP9 => "VP9",
        CODEC_ID_VP8 => "VP8",
        _ => "this",
    }
}

/// Set to force the software decoders (diagnostics, and their tests).
pub const FORCE_SOFTWARE_ENV: &str = "AIRSPLICE_PLAYER_SOFTWARE_VIDEO";

/// The best available decoder: hardware first, then software.
pub fn make_decoder(params: &VideoCodecParameters) -> Result<Box<dyn VideoDecoder>> {
    if std::env::var_os(FORCE_SOFTWARE_ENV).is_none() {
        match make_hardware_decoder(params) {
            Ok(Some(dec)) => return Ok(dec),
            Ok(None) => {}
            Err(e) => log::info!("hardware decoder unavailable for {}: {e:#}", codec_name(params.codec)),
        }
    }
    make_software_decoder(params).map_err(|e| match params.codec {
        CODEC_ID_HEVC | CODEC_ID_VP9 => anyhow!("{} video needs a hardware decoder, and none is available here", codec_name(params.codec)),
        _ => e,
    })
}

/// The platform's hardware decoder, or `None` on platforms without one.
#[allow(unused_variables)]
pub fn make_hardware_decoder(params: &VideoCodecParameters) -> Result<Option<Box<dyn VideoDecoder>>> {
    #[cfg(target_os = "macos")]
    return match params.codec {
        // VideoToolbox has no VP8 decoder; that is no failure to log.
        CODEC_ID_VP8 => Ok(None),
        _ => Ok(Some(Box::new(videotoolbox::VtDecoder::new(params)?))),
    };
    #[cfg(target_os = "linux")]
    return match params.codec {
        // Stateless V4L2 HEVC decoders (Raspberry Pi 4 and 5).
        CODEC_ID_HEVC => {
            let hvcc = params
                .extra_data
                .iter()
                .find(|e| e.id == VIDEO_EXTRA_DATA_ID_HEVC_DECODER_CONFIG)
                .ok_or_else(|| anyhow!("HEVC track has no hvcC decoder configuration"))?;
            let nal_length_size = bitstream::hvcc_nal_length_size(&hvcc.data)?;
            let depth = bitstream::hevc_reorder_depth(&hvcc.data).unwrap_or(16);
            Ok(Some(Box::new(hevc::v4l2::V4l2HevcDecoder::new(&hvcc.data, nal_length_size, depth, keyframe_check(params)?)?)))
        }
        _ => Ok(None),
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Ok(None)
}

pub fn make_software_decoder(params: &VideoCodecParameters) -> Result<Box<dyn VideoDecoder>> {
    let extra = |id| params.extra_data.iter().find(|e| e.id == id).map(|e| &*e.data);
    match params.codec {
        CODEC_ID_H264 => {
            let avcc = extra(VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
                .ok_or_else(|| anyhow!("H.264 track has no avcC decoder configuration"))?;
            let workers = sections::workers();
            if workers < 2 {
                return Ok(Box::new(h264::H264Decoder::new(avcc)?));
            }
            // OpenH264 decodes on one thread, too slowly for 1080p on small
            // machines: each section between IDR pictures gets its own.
            let avcc: Box<[u8]> = avcc.into();
            let nal_length_size = h264::parse_avcc(&avcc)?.nal_length_size;
            let make = move || Ok(Box::new(h264::H264Decoder::new(&avcc)?) as Box<dyn VideoDecoder>);
            let starts = move |data: &[u8]| h264::is_idr(data, nal_length_size);
            Ok(Box::new(sections::Sections::new(Box::new(make), Box::new(starts), workers, sections::frame_budget())?))
        }
        CODEC_ID_AV1 => Ok(Box::new(av1::Av1Decoder::new(extra(VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG))?)),
        CODEC_ID_VP8 => Ok(Box::new(vp8::Vp8Decoder::new())),
        other => bail!("{} video is not supported", codec_name(other)),
    }
}

/// A standalone keyframe test for the demuxer, which needs it to land seeks
/// on decodable packets but does not own the decoder.
pub type KeyframeCheck = Box<dyn Fn(&[u8]) -> bool + Send>;

pub fn keyframe_check(params: &VideoCodecParameters) -> Result<KeyframeCheck> {
    let extra = |id| params.extra_data.iter().find(|e| e.id == id).map(|e| &*e.data);
    match params.codec {
        CODEC_ID_H264 => {
            let avcc = extra(VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
                .ok_or_else(|| anyhow!("H.264 track has no avcC decoder configuration"))?;
            let nal_length_size = h264::parse_avcc(avcc)?.nal_length_size;
            Ok(Box::new(move |data| h264::is_keyframe(data, nal_length_size)))
        }
        CODEC_ID_HEVC => {
            let hvcc = extra(VIDEO_EXTRA_DATA_ID_HEVC_DECODER_CONFIG)
                .ok_or_else(|| anyhow!("HEVC track has no hvcC decoder configuration"))?;
            let nal_length_size = bitstream::hvcc_nal_length_size(hvcc)?;
            Ok(Box::new(move |data| bitstream::hevc_is_keyframe(data, nal_length_size)))
        }
        CODEC_ID_AV1 => Ok(Box::new(av1::is_keyframe)),
        CODEC_ID_VP9 => Ok(Box::new(|data| bitstream::vp9_keyframe(data).is_some())),
        CODEC_ID_VP8 => Ok(Box::new(airsplice_vp8::is_keyframe)),
        other => bail!("{} video is not supported", codec_name(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pts: i64) -> DecodedFrame {
        DecodedFrame { pts, width: 1, height: 1, picture: Picture::Bgra(Vec::new()) }
    }

    #[test]
    fn reorder_turns_decode_order_into_display_order() {
        // Pyramid GOP in decode order: I0 P4 B2 b1 b3 P8 B6 b5 b7 (depth 2).
        let mut r = Reorder::new(2);
        let mut out = Vec::new();
        for p in [0, 4, 2, 1, 3, 8, 6, 5, 7] {
            out.extend(r.push([frame(p)]).into_iter().map(|f| f.pts));
        }
        out.extend(r.drain().into_iter().map(|f| f.pts));
        assert_eq!(out, (0..=8).collect::<Vec<_>>());
    }

    #[test]
    fn depth_zero_passes_frames_straight_through() {
        let mut r = Reorder::new(0);
        assert_eq!(r.push([frame(5)]).len(), 1);
        assert!(r.drain().is_empty());
    }
}
