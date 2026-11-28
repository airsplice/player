//! The demux thread: reads packets, decodes audio into the device queue and
//! forwards video packets to the video thread.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::thread;
use std::time::Duration as StdDuration;

use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatReader;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use super::audio_pipeline::AudioPipeline;
use super::seek::seek_to_keyframe;
use super::{Shared, VideoMsg};
use crate::media::video;

/// Corrects the timestamps Symphonia reports to presentation times:
/// MP4 composition offsets and edit lists (which it ignores), and an encoder
/// delay a track declares but neither trims nor folds into its timestamps
/// (Ogg Opus pre-skip).
pub(super) struct Timestamps {
    pub(super) mp4: HashMap<u32, crate::media::mp4_timing::TrackTiming>,
    /// (audio track, declared delay); the shift is decided on its first packet.
    pub(super) declared_delay: Option<(u32, i64)>,
    pub(super) delay_shift: Option<i64>,
}

impl Timestamps {
    pub(super) fn fix(&mut self, p: &mut symphonia::core::packet::Packet) {
        if let Some(t) = self.mp4.get(&p.track_id) {
            p.pts = Timestamp::new(t.pts(p.pts.get()));
            return;
        }
        if let Some((track, delay)) = self.declared_delay
            && track == p.track_id
        {
            // MP3 and Vorbis express the delay as a negative first PTS with
            // `trim_start`; only shift when the packets ignore it.
            let shift = *self.delay_shift.get_or_insert(if p.pts.get() >= 0 && p.trim_start.is_zero() { -delay } else { 0 });
            p.pts = Timestamp::new(p.pts.get() + shift);
        }
    }
}

/// Where the demuxer sends video packets.
pub(super) struct VideoRoute {
    pub(super) track_id: u32,
    pub(super) time_base: TimeBase,
    pub(super) is_keyframe: video::KeyframeCheck,
    pub(super) tx: SyncSender<VideoMsg>,
}

pub(super) fn demux_thread(
    mut format: Box<dyn FormatReader>,
    path: PathBuf,
    mut audio: Option<AudioPipeline>,
    video: Option<VideoRoute>,
    seek_track: Option<u32>,
    mut timestamps: Timestamps,
    shared: Arc<Shared>,
) {
    let mut generation = 0;
    let mut eof = false;
    // Audio before time zero is encoder priming: drop it from the start.
    let mut skip_until: Option<f64> = Some(0.0);
    let mut pending = VecDeque::new();
    // Set once the reader has returned end-of-stream or an error.
    let mut exhausted = false;
    loop {
        if shared.stopped() {
            return;
        }
        let current = shared.current();
        if current != generation {
            generation = current;
            let target = *shared.seek_target.lock().unwrap();
            pending = seek_to_keyframe(&mut format, &path, &mut exhausted, target, seek_track, video.as_ref(), &mut timestamps);
            if let Some(a) = audio.as_mut() {
                a.reset();
            }
            if let Some(v) = &video {
                // Frames shortly before the target are still converted so a
                // paused seek can show the frame on screen at the target.
                let margin = Time::try_from_secs_f64((target - 0.25).max(0.0)).unwrap_or_default();
                let discard_before = v.time_base.calc_timestamp(margin).map_or(i64::MIN, |t| t.get());
                // Blocking send is fine: the video thread drops stale
                // packets without decoding, so the queue drains quickly.
                let _ = v.tx.send(VideoMsg::Reset { discard_before });
            }
            skip_until = Some(target);
            eof = false;
        }
        if eof {
            thread::sleep(StdDuration::from_millis(20));
            continue;
        }
        let next = match pending.pop_front() {
            Some(p) => Ok(Some(p)),
            None => format.next_packet().map(|p| {
                p.map(|mut p| {
                    timestamps.fix(&mut p);
                    p
                })
            }),
        };
        let packet = match next {
            Ok(Some(p)) => p,
            Ok(None) => {
                eof = true;
                exhausted = true;
                if let Some(v) = &video {
                    let _ = v.tx.send(VideoMsg::EndOfStream { generation });
                }
                if let Some(a) = &audio {
                    a.mark_ended(generation);
                }
                shared.demux_done.store(generation, Ordering::Release);
                continue;
            }
            Err(SymError::ResetRequired) => {
                if let Some(a) = audio.as_mut() {
                    a.reset();
                }
                continue;
            }
            Err(e) => {
                log::warn!("demux error, treating as end of stream: {e}");
                eof = true;
                exhausted = true;
                if let Some(v) = &video {
                    let _ = v.tx.send(VideoMsg::EndOfStream { generation });
                }
                if let Some(a) = &audio {
                    a.mark_ended(generation);
                }
                shared.demux_done.store(generation, Ordering::Release);
                continue;
            }
        };

        if let Some(a) = audio.as_mut().filter(|a| a.track_id == packet.track_id) {
            a.handle(&packet, generation, &mut skip_until, &shared);
        } else if let Some(v) = video.as_ref().filter(|v| v.track_id == packet.track_id) {
            let mut msg = VideoMsg::Packet { generation, pts: packet.pts.get(), data: packet.data };
            loop {
                match v.tx.try_send(msg) {
                    Ok(()) => break,
                    Err(TrySendError::Full(m)) => {
                        if shared.stopped() || shared.current() != generation {
                            break;
                        }
                        msg = m;
                        thread::sleep(StdDuration::from_millis(2));
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        *shared.error.lock().unwrap() = Some("video decoder stopped".into());
                        break;
                    }
                }
            }
        }
    }
}
