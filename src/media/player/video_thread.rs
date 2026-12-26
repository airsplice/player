//! The video thread: decodes video packets into the PTS-ordered frame queue,
//! falling behind gracefully when decoding cannot keep up.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Duration as StdDuration;

use symphonia::core::units::{TimeBase, Timestamp};

use super::{SAME_TIME, Shared, VideoFrame, VideoMsg};
use crate::media::audio::Clock;
use crate::media::upscale::{self, Stage};
use crate::media::video::{DecodedFrame, Picture, VideoDecoder};

/// How far video may fall behind the clock before it skips ahead to a
/// keyframe. Audio is read from the same file as video, so video that
/// cannot keep up must skip, or it holds the audio back with it.
const MAX_VIDEO_LAG: f64 = 0.5;

/// Decode errors in a row, so a stream the decoder cannot handle is
/// reported rather than leaving the picture black. A single bad packet is
/// only logged, and the report goes once frames come out again (a stream
/// that recovers at its next keyframe).
#[derive(Default)]
struct Failures {
    in_a_row: u32,
    first: Option<String>,
    reported: bool,
}

const DECODE_FAILED: &str = "Can't decode the video: ";

#[derive(Debug, PartialEq)]
enum Report {
    /// The video can't be decoded, for this reason.
    Failing(String),
    /// Frames come out again.
    Recovered,
}

impl Failures {
    /// After this many errors with no frame in between, the video is
    /// reported as undecodable.
    const LIMIT: u32 = 3;

    /// Note one packet's outcome (frames out, or the error): the reason,
    /// once, when errors reach the limit, and the recovery after it.
    fn record(&mut self, outcome: std::result::Result<usize, String>) -> Option<Report> {
        match outcome {
            Ok(0) => None,
            Ok(_) => {
                let reported = self.reported;
                *self = Self::default();
                reported.then_some(Report::Recovered)
            }
            Err(e) => {
                log::debug!("video decode error: {e}");
                self.in_a_row += 1;
                let first = self.first.get_or_insert(e);
                if self.in_a_row != Self::LIMIT {
                    return None;
                }
                self.reported = true;
                Some(Report::Failing(first.clone()))
            }
        }
    }
}

/// Queue one decoded frame for display, upscaled first if that is switched
/// on, waiting while the queue is full. False when a seek or stop made the
/// frame moot (the caller stops pushing that generation).
///
/// `now` reads the running clock (None while it is held or paused). Frames
/// too late to ever be shown are dropped instead of waited behind, so a UI
/// that stops taking frames for a while never stalls the decoder, and
/// through it the demuxer and the audio.
pub(super) fn queue_frame(
    shared: &Shared,
    stage: &mut Stage,
    generation: u64,
    pts: f64,
    (width, height, picture): (u32, u32, Picture),
    now: &dyn Fn() -> Option<f64>,
) -> bool {
    // YUV pictures are upscaled where they are drawn, which knows the size
    // they are drawn at; BGRA ones here, off the UI thread, to the size
    // they are shown at.
    let drawn = !matches!(picture, Picture::Bgra(_));
    shared.drawn_upscaling.store(drawn, Ordering::Relaxed);
    let (width, height, picture) = if drawn {
        shared.draw_upscale.note_frame(pts);
        (width, height, picture)
    } else if shared.upscale.load(Ordering::Relaxed) {
        let packed = shared.output_limit.load(Ordering::Relaxed);
        let limit = (packed != 0).then_some(((packed >> 32) as u32, packed as u32));
        let ((w, h, bgra), status) = stage.process(pts, width, height, picture.into_bgra(width, height), limit);
        *shared.upscale_status.lock().unwrap() = status;
        (w, h, Picture::Bgra(bgra))
    } else {
        *shared.upscale_status.lock().unwrap() = upscale::Status::Off;
        (width, height, picture)
    };
    let target = *shared.seek_target.lock().unwrap();
    let mut q = shared.frames.lock().unwrap();
    // Of the frames at or before the seek target only the latest can
    // ever be shown (it is the one on screen at the target), so a
    // newer one replaces older ones instead of waiting behind them.
    // With a one-frame queue, waiting would never end.
    let held = |e: &VideoFrame| e.generation == generation && e.pts <= target + SAME_TIME;
    if pts <= target + SAME_TIME {
        q.retain(|e| !held(e) || e.pts >= pts);
    }
    // The one frame held at or before the target does not count: the
    // picker needs its successor to know it is the one to show.
    loop {
        if let Some(now) = now() {
            let before = q.len();
            q.retain(|e| e.generation != generation || e.pts >= now - MAX_VIDEO_LAG);
            shared.lose(before - q.len());
        }
        if q.iter().filter(|e| !held(e)).count() < shared.max_frames.load(Ordering::Relaxed)
            || shared.current() != generation
            || shared.stopped()
        {
            break;
        }
        q = shared.frames_cv.wait_timeout(q, StdDuration::from_millis(100)).unwrap().0;
    }
    if shared.current() != generation || shared.stopped() {
        return false;
    }
    // Decoders may emit in decode order; keep the queue in PTS order.
    let at = q.iter().position(|e| e.pts > pts).unwrap_or(q.len());
    q.insert(at, VideoFrame { pts, generation, width, height, picture });
    true
}

/// Whether a frame queued now would have to wait for room.
fn queue_is_full(shared: &Shared) -> bool {
    shared.frames.lock().unwrap().len() >= shared.max_frames.load(Ordering::Relaxed)
}

/// What the video thread does with a packet when video may be behind.
#[derive(Debug, PartialEq)]
enum Step {
    Decode,
    /// Late, and no other frame needs it: leave it undecoded.
    Drop,
    /// Too late: drop it undecoded, until the next keyframe on time.
    Skip,
    /// A keyframe on time after skipping: restart the decoder here.
    Resume,
}

/// Software decoding of a stream too heavy for the CPU shows what it can,
/// in step with the audio, instead of slowing everything to its pace. Late
/// frames that no other frame refers to are left undecoded, which keeps
/// the picture moving at a lower rate. If video still falls more than
/// `MAX_VIDEO_LAG` behind, it skips to the next keyframe on time.
#[derive(Default)]
struct CatchUp {
    skipping: bool,
    skipped: usize,
    dropped: usize,
}

impl CatchUp {
    /// `now` is the running clock, None while it is held or paused.
    fn step(&mut self, pts: f64, keyframe: bool, droppable: bool, now: Option<f64>) -> Step {
        if !self.skipping && now.is_some_and(|now| pts < now - MAX_VIDEO_LAG) {
            self.skipping = true;
            self.skipped = 0;
        }
        if !self.skipping {
            if droppable && now.is_some_and(|now| pts < now) {
                self.dropped += 1;
                return Step::Drop;
            }
            return Step::Decode;
        }
        // While the clock is stopped any keyframe will do.
        if keyframe && now.is_none_or(|now| pts >= now) {
            self.skipping = false;
            return Step::Resume;
        }
        self.skipped += 1;
        Step::Skip
    }
}

pub(super) fn video_thread(mut decoder: Box<dyn VideoDecoder>, rx: Receiver<VideoMsg>, time_base: TimeBase, shared: Arc<Shared>, clock: Arc<Clock>) {
    let mut stage = Stage::default();
    let now = || clock.running();
    let secs = |pts: i64| time_base.calc_time(Timestamp::new(pts)).map_or(0.0, |t| t.as_secs_f64());
    let mut push = |frames: Vec<DecodedFrame>, generation: u64| {
        for f in frames {
            if !queue_frame(&shared, &mut stage, generation, secs(f.pts), (f.width, f.height, f.picture), &now) {
                return;
            }
        }
    };
    let mut catch_up = CatchUp::default();
    let mut failures = Failures::default();
    let mut last_report = std::time::Instant::now();
    let mut applied_limit = 0u64;
    // A decoder that works ahead is given packets as they arrive, not one
    // for each frame it returns.
    let ahead = decoder.read_ahead().is_some();
    // A message taken while giving packets ahead that was not one to give.
    let mut waiting: Option<VideoMsg> = None;
    let _watch = shared.watch("video");
    loop {
        let Some(msg) = waiting.take().or_else(|| rx.recv().ok()) else { return };
        if shared.stopped() {
            return;
        }
        #[cfg(test)]
        shared.trip(2);
        match msg {
            VideoMsg::Packet { generation, pts, data } => {
                if generation != shared.current() {
                    continue;
                }
                let step = catch_up.step(secs(pts), decoder.is_keyframe(&data), decoder.is_droppable(&data), now());
                if catch_up.dropped > 0 && last_report.elapsed() >= StdDuration::from_secs(2) {
                    log::debug!("video was behind: left {} frames undecoded", catch_up.dropped);
                    catch_up.dropped = 0;
                    last_report = std::time::Instant::now();
                }
                match step {
                    Step::Decode => {}
                    Step::Drop | Step::Skip => {
                        shared.lose(1);
                        continue;
                    }
                    Step::Resume => {
                        log::debug!("video was behind: skipped {} packets to the keyframe at {:.2}s", catch_up.skipped, secs(pts));
                        if let Err(e) = decoder.reset(pts) {
                            *shared.error.lock().unwrap() = Some(format!("video decoder reset failed: {e}"));
                            continue;
                        }
                    }
                }
                let packed = shared.output_limit.load(Ordering::Relaxed);
                if packed != applied_limit {
                    applied_limit = packed;
                    decoder.set_output_limit((packed != 0).then_some(((packed >> 32) as u32, packed as u32)));
                }
                let decoded = {
                    let _t = crate::media::timing::DECODE.time();
                    decoder.decode(&data, pts)
                };
                match failures.record(decoded.as_ref().map(Vec::len).map_err(|e| format!("{e:#}"))) {
                    Some(Report::Failing(why)) => {
                        *shared.error.lock().unwrap() = Some(format!("{DECODE_FAILED}{why}"));
                        *shared.error_until.lock().unwrap() = None;
                    }
                    Some(Report::Recovered) => {
                        let error = shared.error.lock().unwrap();
                        if error.as_deref().is_some_and(|e| e.starts_with(DECODE_FAILED)) {
                            let first = decoded.iter().flatten().map(|f| secs(f.pts)).fold(f64::INFINITY, f64::min);
                            *shared.error_until.lock().unwrap() = Some(first);
                        }
                    }
                    None => {}
                }
                if let Ok(frames) = decoded {
                    let earliest = frames.iter().map(|f| secs(f.pts)).reduce(f64::min);
                    if let (Some(earliest), Some(now)) = (earliest, now()) {
                        decoder.set_lag(now - earliest);
                    }
                    let dropped = decoder.take_dropped();
                    if dropped > 0 {
                        shared.lose(dropped);
                        catch_up.dropped += dropped;
                    }
                    // Before waiting for the frame queue to take these,
                    // give the decoder the packets that have arrived, as
                    // far as it has room: ones on time, which need no
                    // catching up.
                    while ahead && waiting.is_none() && !frames.is_empty() && queue_is_full(&shared) {
                        match rx.try_recv() {
                            Ok(VideoMsg::Packet { generation: g, pts, data })
                                if g == generation && !catch_up.skipping && now().is_none_or(|now| secs(pts) >= now) && decoder.feed(&data, pts) => {}
                            Ok(msg) => waiting = Some(msg),
                            Err(_) => break,
                        }
                    }
                    push(frames, generation);
                }
            }
            VideoMsg::Reset { discard_before } => {
                catch_up = CatchUp::default();
                if let Err(e) = decoder.reset(discard_before) {
                    *shared.error.lock().unwrap() = Some(format!("video decoder reset failed: {e}"));
                }
            }
            VideoMsg::EndOfStream { generation } => {
                // A decoder holding many frames gives them a few at a time,
                // as the queue takes them. After a seek the rest are moot.
                while generation == shared.current()
                    && let Ok(Some(frames)) = decoder.flush_some()
                {
                    push(frames, generation);
                }
                if generation == shared.current()
                    && let Ok(frames) = decoder.flush()
                {
                    push(frames, generation);
                }
                shared.video_done.store(generation, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    use super::super::tests::fixture;
    use crate::media::video;

    #[test]
    fn repeated_decode_errors_are_reported_once_with_the_first_reason() {
        let mut f = Failures::default();
        let err = |s: &str| Err(s.to_string());
        let failing = |s: &str| Some(Report::Failing(s.to_string()));
        assert_eq!(f.record(err("bad packet")), None, "one bad packet is only logged");
        assert_eq!(f.record(Ok(1)), None, "nothing was reported, so nothing recovers");
        assert_eq!((f.record(err("a")), f.record(Ok(0)), f.record(err("b"))), (None, None, None), "nothing out is not a frame");
        assert_eq!(f.record(err("c")), failing("a"), "third in a row: the first reason");
        assert_eq!(f.record(err("d")), None, "reported once");
        assert_eq!(f.record(Ok(2)), Some(Report::Recovered), "frames again: the report goes");
        assert_eq!(f.record(Ok(1)), None, "and only once");
        assert_eq!((f.record(err("e")), f.record(err("f")), f.record(err("g"))), (None, None, failing("e")), "counted again after a frame");
    }

    #[test]
    fn video_on_time_is_decoded() {
        let mut c = CatchUp::default();
        assert_eq!(c.step(10.0, false, false, Some(10.2)), Step::Decode, "a little late is still decoded");
        assert_eq!(c.step(10.0, false, true, None), Step::Decode, "nothing is late while the clock is stopped");
        assert_eq!(c.step(10.3, false, true, Some(10.2)), Step::Decode, "on time: kept even though droppable");
    }

    #[test]
    fn video_too_far_behind_skips_to_the_next_keyframe_on_time() {
        let mut c = CatchUp::default();
        let now = Some(20.0);
        assert_eq!(c.step(19.0, false, false, now), Step::Skip);
        assert_eq!(c.step(19.5, false, true, now), Step::Skip);
        // A keyframe that is itself late is no place to restart.
        assert_eq!(c.step(19.8, true, false, now), Step::Skip);
        assert_eq!(c.step(20.1, false, false, now), Step::Skip, "not a keyframe");
        assert_eq!(c.step(20.4, true, false, now), Step::Resume);
        assert_eq!(c.skipped, 4);
        assert_eq!(c.step(20.42, false, false, now), Step::Decode);
    }

    #[test]
    fn a_stopped_clock_resumes_at_any_keyframe() {
        let mut c = CatchUp::default();
        assert_eq!(c.step(1.0, false, false, Some(5.0)), Step::Skip);
        // Paused mid-skip: the next keyframe restarts decoding, so the
        // paused picture is never left stale.
        assert_eq!(c.step(1.2, false, false, None), Step::Skip);
        assert_eq!(c.step(1.5, true, false, None), Step::Resume);
    }

    #[test]
    fn late_frames_nothing_refers_to_are_dropped_first() {
        let mut c = CatchUp::default();
        let now = Some(10.0);
        assert_eq!(c.step(9.8, false, true, now), Step::Drop);
        assert_eq!(c.step(9.85, false, false, now), Step::Decode, "a reference frame is still decoded");
        assert_eq!(c.step(9.9, false, true, now), Step::Drop);
        assert_eq!(c.dropped, 2);
    }

    #[test]
    fn h264_b_frames_that_are_not_references_are_droppable() {
        // x264 with three B-frames and its default B-pyramid: the middle B of
        // each run is a reference, the others are not.
        let path = fixture("bframes_h264.mp4");
        let mss = MediaSourceStream::new(Box::new(File::open(&path).unwrap()), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp4");
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .unwrap();
        let track = format.default_track(TrackType::Video).unwrap().clone();
        let params = track.codec_params.as_ref().unwrap().video().unwrap();
        let decoder = video::make_software_decoder(params).unwrap();
        let (mut total, mut droppable, mut keyframes) = (0, 0, 0);
        while let Ok(Some(p)) = format.next_packet() {
            if p.track_id != track.id {
                continue;
            }
            total += 1;
            let key = decoder.is_keyframe(&p.data);
            if decoder.is_droppable(&p.data) {
                assert!(!key, "a keyframe is never droppable");
                droppable += 1;
            }
            keyframes += usize::from(key);
        }
        assert_eq!(total, 50);
        assert_eq!(keyframes, 2);
        assert!((10..total / 2 + 1).contains(&droppable), "{droppable} of {total} droppable");
    }

    #[test]
    fn h264_decodes_cleanly_with_its_droppable_frames_left_out() {
        let path = fixture("bframes_h264.mp4");
        let mss = MediaSourceStream::new(Box::new(File::open(&path).unwrap()), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp4");
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .unwrap();
        let track = format.default_track(TrackType::Video).unwrap().clone();
        let params = track.codec_params.as_ref().unwrap().video().unwrap();
        let mut decoder = video::make_software_decoder(params).unwrap();
        let (mut fed, mut pts_out) = (0, Vec::new());
        while let Ok(Some(p)) = format.next_packet() {
            if p.track_id != track.id || decoder.is_droppable(&p.data) {
                continue;
            }
            fed += 1;
            pts_out.extend(decoder.decode(&p.data, p.pts.get()).unwrap().into_iter().map(|f| f.pts));
        }
        pts_out.extend(decoder.flush().unwrap().into_iter().map(|f| f.pts));
        eprintln!("fed {fed} of 50 packets");
        assert_eq!(pts_out.len(), fed, "one picture per packet fed");
        assert!(pts_out.is_sorted(), "still in display order: {pts_out:?}");
    }

    #[test]
    fn frames_too_late_to_show_do_not_block_the_decoder() {
        let shared = Shared::new();
        shared.settled.store(true, Ordering::Relaxed);
        shared.max_frames.store(1, Ordering::Relaxed);
        let mut stage = Stage::default();
        let frame = || (2, 2, Picture::Bgra(vec![0u8; 16]));
        assert!(queue_frame(&shared, &mut stage, 0, 1.0, frame(), &|| Some(1.0)));
        // The queue is full and nothing takes frames (a stalled UI). The
        // queued frame is now too late to show, so it is dropped rather than
        // waited behind; without that this call would wait forever.
        assert!(queue_frame(&shared, &mut stage, 0, 3.0, frame(), &|| Some(3.0)));
        let q = shared.frames.lock().unwrap();
        assert_eq!(q.iter().map(|f| f.pts).collect::<Vec<_>>(), [3.0]);
        assert_eq!(shared.lost_frames.load(Ordering::Relaxed), 1, "the dropped frame is counted as lost");
    }

    #[test]
    fn frames_passed_over_reaching_a_seek_target_are_not_lost() {
        // Scrubbing a long-GOP file: the clock runs on from the target while
        // the decoder still works through the frames before it.
        let shared = Shared::new();
        shared.max_frames.store(1, Ordering::Relaxed);
        let mut stage = Stage::default();
        let frame = || (2, 2, Picture::Bgra(vec![0u8; 16]));
        assert!(queue_frame(&shared, &mut stage, 0, 1.0, frame(), &|| Some(1.0)));
        assert!(queue_frame(&shared, &mut stage, 0, 3.0, frame(), &|| Some(3.0)));
        shared.lose(4);
        assert_eq!(shared.lost_frames.load(Ordering::Relaxed), 0);
    }
}
