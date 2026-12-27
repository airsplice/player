//! Still images and animated GIFs, fed into the frame queue by a picture
//! thread in place of a demuxer and decoder.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration as StdDuration;

use anyhow::Result;

use super::video_thread::queue_frame;
use super::{MediaInfo, Picture, Player, SAME_TIME, Shared, VideoInfo};
use crate::media::audio::Clock;
use crate::media::picture::{self, Outline};
use crate::media::upscale::Stage;

impl Player {
    /// A still image or animated GIF: frames come from a picture thread
    /// instead of a demuxer and decoder, timed by the wall clock.
    pub(super) fn open_picture(path: &Path, shared: Arc<Shared>) -> Result<Self> {
        let outline = picture::outline(path)?;
        let info = MediaInfo {
            path: path.to_path_buf(),
            title: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            duration: outline.duration,
            video: Some(VideoInfo { codec: outline.format, decoder: "image (software)", width: outline.width, height: outline.height }),
            ..Default::default()
        };
        {
            let (shared, path, outline) = (shared.clone(), path.to_path_buf(), outline.clone());
            thread::Builder::new().name("picture".into()).spawn(move || picture_thread(&path, &outline, &shared))?;
        }
        let clock = Arc::new(Clock::wall());
        let source = super::Source::new(Arc::new(super::PlayerFrames { shared: shared.clone(), clock: clock.clone(), audio: None }));
        Ok(Self {
            info,
            shared,
            clock,
            source,
            audio: None,
            paused: false,
            picture: Some(outline),
            still_secs: None,
            read_ahead: None,
        })
    }
}

/// Feeds a picture's frames into the queue like a video decoder would:
/// from the frame on screen at the seek target onwards, then waits for the
/// next seek. Frames are decoded once, in order, and kept, so scrubbing
/// back is instant.
fn picture_thread(path: &Path, outline: &Outline, shared: &Shared) {
    let _watch = shared.watch("picture");
    if outline.is_still() {
        return still_thread(path, shared);
    }
    let mut stage = Stage::default();
    let mut decoded: Vec<Vec<u8>> = Vec::new();
    let mut frames = None;
    loop {
        if shared.stopped() {
            return;
        }
        #[cfg(test)]
        shared.trip(3);
        let generation = shared.current();
        let target = *shared.seek_target.lock().unwrap();
        let first = outline.starts.partition_point(|&s| s <= target + SAME_TIME).saturating_sub(1);
        let mut interrupted = false;
        for (i, &start) in outline.starts.iter().enumerate().skip(first) {
            while decoded.len() <= i {
                let next = match frames.as_mut() {
                    Some(f) => f,
                    None => match picture::frames(path) {
                        Ok(f) => frames.insert(f),
                        Err(e) => {
                            *shared.error.lock().unwrap() = Some(format!("{e:#}"));
                            return;
                        }
                    },
                };
                match next.next() {
                    Some(Ok(px)) => decoded.push(px),
                    Some(Err(e)) => {
                        *shared.error.lock().unwrap() = Some(format!("{e:#}"));
                        return;
                    }
                    // Fewer frames than the outline counted: end here.
                    None => break,
                }
            }
            let Some(px) = decoded.get(i) else { break };
            if !queue_frame(shared, &mut stage, generation, start, (outline.width, outline.height, Picture::Bgra(px.clone())), &|| None) {
                interrupted = true;
                break;
            }
        }
        if interrupted {
            continue;
        }
        shared.video_done.store(generation, Ordering::Release);
        shared.demux_done.store(generation, Ordering::Release);
        let mut q = shared.frames.lock().unwrap();
        while shared.current() == generation && !shared.stopped() {
            q = shared.frames_cv.wait_timeout(q, StdDuration::from_millis(100)).unwrap().0;
        }
    }
}

/// A still image: decoded at most at the size it is shown at (the output
/// limit when it starts), and queued without keeping a copy. A seek, or the
/// app asking again after the display grew, decodes it afresh; the picture
/// on screen stays up meanwhile.
fn still_thread(path: &Path, shared: &Shared) {
    let mut stage = Stage::default();
    loop {
        if shared.stopped() {
            return;
        }
        let generation = shared.current();
        let packed = shared.output_limit.load(Ordering::Relaxed);
        let limit = ((packed >> 32) as u32, packed as u32);
        match picture::still(path, limit) {
            Ok((w, h, px)) => {
                if queue_frame(shared, &mut stage, generation, 0.0, (w, h, Picture::Bgra(px)), &|| None) {
                    shared.video_done.store(generation, Ordering::Release);
                    shared.demux_done.store(generation, Ordering::Release);
                }
            }
            Err(e) => {
                *shared.error.lock().unwrap() = Some(format!("{e:#}"));
                return;
            }
        }
        let mut q = shared.frames.lock().unwrap();
        while shared.current() == generation && !shared.stopped() {
            q = shared.frames_cv.wait_timeout(q, StdDuration::from_millis(100)).unwrap().0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{VideoFrame, probe};

    /// Wait up to `budget_ms` for the frame the player shows next.
    fn next_frame(p: &Player, budget_ms: u64) -> VideoFrame {
        let deadline = std::time::Instant::now() + StdDuration::from_millis(budget_ms);
        loop {
            if let Some(f) = p.take_frame() {
                return f;
            }
            assert!(std::time::Instant::now() < deadline, "no frame within {budget_ms} ms");
            thread::sleep(StdDuration::from_millis(5));
        }
    }

    #[test]
    fn an_animated_gif_plays_and_scrubs_like_a_video() {
        use crate::media::picture::tests::{animated_gif, colour, temp_dir};
        let dir = temp_dir("player");
        let gif = animated_gif(&dir);
        let bgra = |i: usize| {
            let [r, g, b, a] = colour(i);
            [b, g, r, a]
        };
        let mut p = Player::open(&gif, 0.0, true).unwrap();
        assert_eq!(p.info.duration, Some(1.0));
        let v = p.info.video.as_ref().unwrap();
        assert_eq!((v.codec, v.width, v.height), ("GIF", 32, 24));
        assert_eq!(next_frame(&p, 2000).picture.as_bgra().unwrap()[..4], bgra(0), "first frame");

        // Paused scrubbing: each target shows the frame on screen then
        // (frames start at 0, 0.1, 0.3 and 0.6 s), backwards included.
        p.set_paused(true);
        for (target, frame) in [(0.35, 2), (0.65, 3), (0.05, 0), (0.15, 1), (0.6, 3)] {
            p.seek(target);
            let f = next_frame(&p, 2000);
            assert_eq!(f.picture.as_bgra().unwrap()[..4], bgra(frame), "seek to {target}s showed the wrong frame (pts {})", f.pts);
            assert!((p.position() - target).abs() < 1e-9);
        }

        // Played from 0.6 s: the last frame holds for its whole 400 ms, then
        // the clip ends.
        p.set_paused(false);
        let started = std::time::Instant::now();
        while !p.is_finished() {
            assert!(started.elapsed() < StdDuration::from_secs(3), "never finished");
            let _ = p.take_frame();
            thread::sleep(StdDuration::from_millis(5));
        }
        assert!(started.elapsed() >= StdDuration::from_millis(350), "ended after {:?}, before the last frame's delay", started.elapsed());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_still_image_shows_and_stays() {
        use crate::media::picture::tests::temp_dir;
        let dir = temp_dir("still");
        let path = dir.join("still.png");
        image::RgbaImage::from_pixel(20, 10, image::Rgba([250, 100, 0, 255])).save(&path).unwrap();
        let p = Player::open(&path, 0.0, true).unwrap();
        assert_eq!(p.info.duration, None);
        assert_eq!(p.info.video.as_ref().map(|v| v.codec), Some("PNG"));
        let f = next_frame(&p, 2000);
        assert_eq!((f.width, f.height, &f.picture.as_bgra().unwrap()[..4]), (20, 10, &[0, 100, 250, 255][..]));
        // Nothing ends it and its clock does not run.
        let until = std::time::Instant::now() + StdDuration::from_millis(300);
        while std::time::Instant::now() < until {
            assert!(!p.is_finished(), "a still finished on its own");
            assert_eq!(p.position(), 0.0);
            thread::sleep(StdDuration::from_millis(5));
        }
        assert!(probe(&path).is_ok_and(|s| s.has_video && s.duration.is_none()));

        // Given a duration, a still is a clip of that length: its clock runs
        // and it finishes, so a playlist moves on.
        let mut p = Player::open(&path, 0.0, true).unwrap();
        p.set_still_duration(Some(0.3));
        assert_eq!(p.info.duration, Some(0.3));
        let _ = next_frame(&p, 2000);
        let started = std::time::Instant::now();
        while !p.is_finished() {
            assert!(started.elapsed() < StdDuration::from_secs(3), "never finished");
            thread::sleep(StdDuration::from_millis(5));
        }
        assert!(p.position() > 0.25, "finished at {}", p.position());
        // Opened knowing the display size, a big still is decoded no larger
        // than it is shown; without one, at full size.
        let big = dir.join("big.png");
        image::RgbaImage::from_pixel(1200, 800, image::Rgba([9, 99, 199, 255])).save(&big).unwrap();
        let sized = Player::open_sized(&big, None, 0.0, true, Some((300, 300))).unwrap();
        let f = next_frame(&sized, 2000);
        assert_eq!((f.width, f.height, &f.picture.as_bgra().unwrap()[..4]), (300, 200, &[199, 99, 9, 255][..]));
        assert_eq!(sized.info.video.as_ref().map(|v| (v.width, v.height)), Some((1200, 800)), "the info still says the file's size");
        let full = Player::open(&big, 0.0, true).unwrap();
        assert_eq!((next_frame(&full, 2000).width, full.is_still()), (1200, true));
        // A seek decodes it again (nothing is kept besides what is on screen).
        let mut sized = sized;
        sized.seek(0.0);
        assert_eq!(next_frame(&sized, 2000).width, 300);

        // Back to "until skipped".
        p.set_still_duration(None);
        assert_eq!((p.info.duration, p.position(), p.is_finished()), (None, 0.0, false));
        let _ = std::fs::remove_dir_all(dir);
    }
}
