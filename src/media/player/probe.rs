//! Opening a file and reading what it holds (tags, duration, cover art)
//! without decoding it.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTag};

use super::{Image, MediaInfo};
use crate::media::picture;

pub(super) fn open_format(path: &Path) -> Result<Box<dyn FormatReader>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| anyhow!("unrecognised media format: {e}"))
}

/// The container's own duration (Matroska carries it only at segment
/// level), else the longest audio or video track.
pub(super) fn media_duration(format: &dyn FormatReader) -> Option<f64> {
    let media = format.media_info();
    media.time_base.zip(media.duration).and_then(|(tb, d)| tb.calc_duration(d)).map(|t| t.as_secs_f64()).or_else(|| {
        [format.default_track(TrackType::Audio), format.default_track(TrackType::Video)]
            .into_iter()
            .flatten()
            .filter_map(track_duration)
            .reduce(f64::max)
    })
}

/// What the playlist shows for a file, read without decoding anything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration: Option<f64>,
    pub has_video: bool,
}

pub fn probe(path: &Path) -> Result<Summary> {
    if picture::is_picture(path) {
        let outline = picture::outline(path)?;
        return Ok(Summary { title: None, artist: None, duration: outline.duration, has_video: true });
    }
    let mut format = open_format(path)?;
    let mut info = MediaInfo::default();
    read_tags(format.as_mut(), &mut info, false);
    Ok(Summary {
        title: (!info.title.is_empty()).then_some(info.title),
        artist: info.artist,
        duration: media_duration(format.as_ref()),
        has_video: format.default_track(TrackType::Video).is_some(),
    })
}

fn track_duration(track: &Track) -> Option<f64> {
    let tb = track.time_base?;
    let dur = track.duration.or_else(|| track.num_frames.map(Into::into))?;
    Some(tb.calc_duration(dur)?.as_secs_f64())
}

pub(super) fn read_metadata(format: &mut dyn FormatReader, info: &mut MediaInfo) {
    read_tags(format, info, true);
}

fn read_tags(format: &mut dyn FormatReader, info: &mut MediaInfo, with_cover: bool) {
    let mut metadata = format.metadata();
    let Some(rev) = metadata.skip_to_latest() else { return };
    for tag in &rev.media.tags {
        match &tag.std {
            Some(StandardTag::TrackTitle(s)) if !s.trim().is_empty() => info.title = s.to_string(),
            Some(StandardTag::Artist(s)) => info.artist = Some(s.to_string()),
            Some(StandardTag::Album(s)) => info.album = Some(s.to_string()),
            _ => {}
        }
    }
    if with_cover {
        info.cover = rev.media.visuals.first().and_then(|v| decode_image(&v.data));
    }
}

pub fn decode_image(bytes: &[u8]) -> Option<Image> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Image { width, height, bgra: Arc::new(bgra) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::fixture;

    #[test]
    fn probe_reads_tags_and_duration_without_decoding() {
        let s = probe(&fixture("tagged.mp3")).unwrap();
        assert_eq!((s.title.as_deref(), s.artist.as_deref(), s.has_video), (Some("Test Tone"), Some("Fixture Band"), false));
        assert!((s.duration.unwrap() - 2.0).abs() < 0.1, "{:?}", s.duration);
        let s = probe(&fixture("av1_opus.webm")).unwrap();
        assert!(s.has_video && s.title.is_none());
        assert!((s.duration.unwrap() - 3.0).abs() < 0.1, "{:?}", s.duration);
        assert!(probe(&fixture("generate.sh")).is_err());
    }

    #[test]
    fn tags_are_read() {
        let path = fixture("tagged.mp3");
        let mss = MediaSourceStream::new(Box::new(File::open(&path).unwrap()), Default::default());
        let mut format = symphonia::default::get_probe()
            .probe(Hint::new().with_extension("mp3"), mss, FormatOptions::default(), MetadataOptions::default())
            .unwrap();
        let mut info = MediaInfo::default();
        read_metadata(format.as_mut(), &mut info);
        assert_eq!(info.title, "Test Tone");
        assert_eq!(info.artist.as_deref(), Some("Fixture Band"));
        assert_eq!(info.album.as_deref(), Some("Fixtures"));
    }
}
