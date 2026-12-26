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

/// Compressed video read but not yet taken by the video thread, at most.
/// Reading goes on while either side wants more, so sound is never held up
/// by a full video queue, and a decoder that works on several sections of
/// the stream at once is given the packets to do it.
const VIDEO_AHEAD_BYTES: usize = 64 << 20;
/// Compressed audio read but not yet decoded, at most: what lies between
/// the video packets read ahead.
const AUDIO_AHEAD_BYTES: usize = 16 << 20;

/// Packets read ahead of what their consumers have taken.
#[derive(Default)]
struct Ahead {
    audio: VecDeque<symphonia::core::packet::Packet>,
    audio_bytes: usize,
    video: VecDeque<VideoMsg>,
    video_bytes: usize,
}

impl Ahead {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn push_video(&mut self, msg: VideoMsg) {
        self.video_bytes += msg.size();
        self.video.push_back(msg);
    }

    fn has_room(&self) -> bool {
        self.audio_bytes < AUDIO_AHEAD_BYTES && self.video_bytes < VIDEO_AHEAD_BYTES
    }

    /// Hand the video thread what it has room for. True if anything moved.
    fn send_video(&mut self, route: &VideoRoute, shared: &Shared) -> bool {
        let mut moved = false;
        while let Some(msg) = self.video.pop_front() {
            let size = msg.size();
            match route.tx.try_send(msg) {
                Ok(()) => {
                    self.video_bytes -= size;
                    moved = true;
                }
                Err(TrySendError::Full(msg)) => {
                    self.video.push_front(msg);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    // The video thread says why itself, if it died.
                    shared.fail("video decoder stopped".into());
                    self.video.clear();
                    self.video_bytes = 0;
                    break;
                }
            }
        }
        moved
    }

    /// Decode audio into the device queue while it has room. True if
    /// anything moved.
    fn send_audio(&mut self, audio: &mut AudioPipeline, generation: u64, skip_until: &mut Option<f64>) -> bool {
        let mut moved = false;
        while audio.offer(generation) {
            let Some(packet) = self.audio.pop_front() else { break };
            self.audio_bytes -= packet.data.len();
            audio.decode(&packet, skip_until);
            moved = true;
        }
        moved
    }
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
    // Whether the end has been passed on: to the audio device, and as done.
    let mut ended = false;
    // Audio before time zero is encoder priming: drop it from the start.
    let mut skip_until: Option<f64> = Some(0.0);
    let mut pending = VecDeque::new();
    let mut ahead = Ahead::default();
    // Set once the reader has returned end-of-stream or an error.
    let mut exhausted = false;
    let _watch = shared.watch("demux");
    loop {
        if shared.stopped() {
            return;
        }
        #[cfg(test)]
        shared.trip(1);
        let current = shared.current();
        if current != generation {
            generation = current;
            let target = *shared.seek_target.lock().unwrap();
            pending = seek_to_keyframe(&mut format, &path, &mut exhausted, target, seek_track, video.as_ref(), &mut timestamps);
            ahead.clear();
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
            ended = false;
        }
        let mut moved = video.as_ref().is_some_and(|v| ahead.send_video(v, &shared));
        moved |= audio.as_mut().is_some_and(|a| ahead.send_audio(a, generation, &mut skip_until));
        // Whether each side has taken everything read so far.
        let audio_idle = ahead.audio.is_empty() && audio.as_mut().is_none_or(|a| a.offer(generation));
        let video_idle = ahead.video.is_empty();
        if eof {
            if !ended && audio_idle && video_idle {
                ended = true;
                if let Some(a) = &audio {
                    a.mark_ended(generation);
                }
                shared.demux_done.store(generation, Ordering::Release);
            }
            thread::sleep(StdDuration::from_millis(if ended { 20 } else { 2 }));
            continue;
        }
        let wanted = (audio.is_some() && audio_idle) || (video.is_some() && video_idle);
        if !(wanted && ahead.has_room()) {
            if !moved {
                thread::sleep(StdDuration::from_millis(2));
            }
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
            Err(SymError::ResetRequired) => {
                if let Some(a) = audio.as_mut() {
                    // Audio still to be decoded belongs to the stream before.
                    while !ahead.audio.is_empty() || !a.offer(generation) {
                        if shared.stopped() || shared.current() != generation {
                            break;
                        }
                        if !ahead.send_audio(a, generation, &mut skip_until) {
                            thread::sleep(StdDuration::from_millis(2));
                        }
                    }
                    a.reset();
                }
                continue;
            }
            end => {
                // A file that cannot be read on (a drive unplugged, a copy
                // cut short) has not ended: what was read plays out, and
                // the player says why it stopped there.
                if let Err(e) = end {
                    log::error!("reading {}: {e}", path.display());
                    shared.fail(format!("Stopped early, the file could not be read: {e}"));
                }
                eof = true;
                exhausted = true;
                if video.is_some() {
                    ahead.push_video(VideoMsg::EndOfStream { generation });
                }
                continue;
            }
        };

        if audio.as_ref().is_some_and(|a| a.track_id == packet.track_id) {
            ahead.audio_bytes += packet.data.len();
            ahead.audio.push_back(packet);
        } else if video.as_ref().is_some_and(|v| v.track_id == packet.track_id) {
            ahead.push_video(VideoMsg::Packet { generation, pts: packet.pts.get(), data: packet.data });
        }
    }
}
