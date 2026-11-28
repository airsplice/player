//! Audio decoding on the demux thread, into the output device's queue.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration as StdDuration;

use anyhow::{Result, anyhow};
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::units::TimeBase;

use super::Shared;
use crate::media::audio::Converter;
use crate::media::opus::{OPUS_RATE, Opus};

/// Symphonia's decoders plus the Opus decoder it lacks.
pub(super) enum AudioDec {
    Symphonia(Box<dyn AudioDecoder>),
    Opus(Box<Opus>),
}

impl AudioDec {
    pub(super) fn new(params: &AudioCodecParameters) -> Result<Self> {
        if params.codec == CODEC_ID_OPUS {
            let hint = params.channels.as_ref().map_or(2, |c| c.count());
            return Ok(AudioDec::Opus(Box::new(Opus::new(params.extra_data.as_deref(), hint)?)));
        }
        symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map(AudioDec::Symphonia)
            .map_err(|e| anyhow!("unsupported audio codec: {e}"))
    }

    /// Decoded sample rate and channel count.
    pub(super) fn format(&self, params: &AudioCodecParameters) -> Result<(u32, usize)> {
        match self {
            AudioDec::Opus(o) => Ok((OPUS_RATE, o.channels())),
            AudioDec::Symphonia(_) => Ok((
                params.sample_rate.ok_or_else(|| anyhow!("audio track has no sample rate"))?,
                params.channels.as_ref().map_or(2, |c| c.count()),
            )),
        }
    }

    pub(super) fn name(&self) -> String {
        match self {
            AudioDec::Opus(_) => "Opus".into(),
            AudioDec::Symphonia(d) => d.codec_info().short_name.to_uppercase(),
        }
    }

    fn reset(&mut self) {
        match self {
            AudioDec::Opus(o) => o.reset(),
            AudioDec::Symphonia(d) => d.reset(),
        }
    }

    /// Decode into interleaved f32; returns the frame count.
    fn decode(&mut self, packet: &symphonia::core::packet::Packet, out: &mut Vec<f32>) -> Result<usize> {
        match self {
            AudioDec::Opus(o) => o.decode(&packet.data, out),
            AudioDec::Symphonia(d) => {
                let buf = d.decode(packet).map_err(|e| anyhow!("{e}"))?;
                out.resize(buf.samples_interleaved(), 0.0);
                buf.copy_to_slice_interleaved(&mut *out);
                Ok(buf.frames())
            }
        }
    }
}

impl AudioPipeline {
    /// Every sample of this generation has been decoded and queued.
    pub(super) fn mark_ended(&self, generation: u64) {
        let mut st = self.state.lock().unwrap();
        if st.generation == generation {
            st.ended = true;
        }
    }
}

pub(super) struct AudioPipeline {
    pub(super) track_id: u32,
    pub(super) time_base: TimeBase,
    pub(super) rate: u32,
    pub(super) decoder: AudioDec,
    pub(super) converter: Converter,
    pub(super) state: Arc<Mutex<crate::media::audio::AudioState>>,
    pub(super) capacity: usize,
    pub(super) src_channels: usize,
    pub(super) scratch: Vec<f32>,
    pub(super) out: Vec<f32>,
}

impl AudioPipeline {
    pub(super) fn reset(&mut self) {
        self.decoder.reset();
        self.converter.reset();
    }

    /// Decode one packet and queue it for the device, blocking while the
    /// queue is full. `skip_until` drops audio before a seek target.
    pub(super) fn handle(&mut self, packet: &symphonia::core::packet::Packet, generation: u64, skip_until: &mut Option<f64>, shared: &Shared) {
        let frames = match self.decoder.decode(packet, &mut self.scratch) {
            Ok(n) => n,
            Err(e) => {
                // Corrupt packets are skipped, as every player does.
                log::debug!("audio decode error: {e}");
                return;
            }
        };
        let ch = self.src_channels.max(1);
        let frames = frames.min(self.scratch.len() / ch);
        if frames == 0 {
            return;
        }

        // Encoder delay and padding (gapless playback).
        let to_frames = |d: symphonia::core::units::Duration| {
            self.time_base.calc_duration(d).map_or(0, |t| (t.as_secs_f64() * self.rate as f64).round() as usize)
        };
        let mut start = to_frames(packet.trim_start).min(frames);
        let end = frames - to_frames(packet.trim_end).min(frames - start);

        if let Some(target) = *skip_until {
            // `pts` marks the first decoded frame, before `trim_start`.
            let pkt_start = self.time_base.calc_time(packet.pts).map_or(0.0, |t| t.as_secs_f64()) + start as f64 / self.rate as f64;
            let pkt_end = pkt_start + (end - start) as f64 / self.rate as f64;
            if pkt_end <= target {
                return;
            }
            start += (((target - pkt_start) * self.rate as f64).max(0.0) as usize).min(end - start);
            *skip_until = None;
        }

        self.out.clear();
        self.converter.push(&self.scratch[start * ch..end * ch], &mut self.out);
        if self.out.is_empty() {
            return;
        }
        loop {
            {
                let mut st = self.state.lock().unwrap();
                if st.generation != generation {
                    return;
                }
                if st.buf.is_empty() || st.buf.len() + self.out.len() <= self.capacity {
                    st.buf.extend(self.out.iter().copied());
                    return;
                }
            }
            if shared.stopped() || shared.current() != generation {
                return;
            }
            // Back-pressure: the device drains ~10 ms per callback.
            thread::sleep(StdDuration::from_millis(5));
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

    /// Decode every audio packet of a fixture the way the demux thread does.
    fn decode_audio(name: &str) -> (u32, usize, Vec<f32>, String) {
        let path = fixture(name);
        let mss = MediaSourceStream::new(Box::new(File::open(&path).unwrap()), Default::default());
        let mut hint = Hint::new();
        hint.with_extension(path.extension().unwrap().to_str().unwrap());
        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .unwrap();
        let track = format.default_track(TrackType::Audio).unwrap().clone();
        let params = track.codec_params.as_ref().unwrap().audio().unwrap();
        let mut dec = AudioDec::new(params).unwrap();
        let (rate, channels) = dec.format(params).unwrap();
        let name = dec.name();
        let mut all = Vec::new();
        let mut buf = Vec::new();
        while let Some(packet) = format.next_packet().unwrap() {
            if packet.track_id != track.id {
                continue;
            }
            let frames = dec.decode(&packet, &mut buf).unwrap_or_else(|e| panic!("{name}: packet pts {} len {}: {e}", packet.pts, packet.data.len()));
            all.extend_from_slice(&buf[..frames * channels]);
        }
        (rate, channels, all, name)
    }

    /// Estimate the tone frequency of channel `ch` from rising zero crossings.
    fn frequency(samples: &[f32], channels: usize, ch: usize, rate: u32) -> f64 {
        let mono: Vec<f32> = samples.chunks_exact(channels).map(|f| f[ch]).collect();
        let body = &mono[mono.len() / 4..mono.len() * 3 / 4];
        let crossings = body.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        crossings as f64 * rate as f64 / body.len() as f64
    }

    #[test]
    fn surround_aac_puts_each_channel_in_its_place() {
        // Each channel carries its own tone; output is in Symphonia's
        // order (FL, FR, FC, LFE, RL, RR), not AAC's (C, L R, Ls Rs, LFE).
        let (rate, channels, samples, _) = decode_audio("aac_51.m4a");
        assert_eq!((rate, channels), (48_000, 6));
        for (ch, (label, want)) in [("FL", 300.0), ("FR", 500.0), ("FC", 700.0), ("LFE", 80.0), ("RL", 900.0), ("RR", 1100.0)].into_iter().enumerate() {
            let got = frequency(&samples, channels, ch, rate);
            assert!((got - want).abs() < want * 0.03, "{label}: {got:.0} Hz, expected {want} Hz");
        }
    }

    #[test]
    fn every_audio_codec_decodes_a_440_hz_tone() {
        let cases = [
            ("tagged.mp3", 44_100, 2, 2.0, "MP3"),
            ("mono_96k.flac", 96_000, 1, 2.0, "FLAC"),
            ("stereo.opus", 48_000, 2, 2.0, "Opus"),
            ("stereo.ogg", 44_100, 2, 2.0, "VORBIS"),
            ("stereo_22k.wav", 22_050, 2, 2.0, "PCM_S16LE"),
            ("h264_aac.mp4", 44_100, 2, 3.0, "AAC"),
            ("av1_opus.webm", 48_000, 2, 3.0, "Opus"),
            ("av1_10bit_opus51.mkv", 48_000, 6, 3.0, "Opus"),
        ];
        for (name, want_rate, want_ch, secs, codec) in cases {
            let (rate, ch, samples, got_codec) = decode_audio(name);
            assert_eq!((rate, ch), (want_rate, want_ch), "{name}: format");
            assert!(got_codec.contains(codec) || codec.contains(&got_codec), "{name}: codec {got_codec}");
            let dur = samples.len() as f64 / ch as f64 / rate as f64;
            // Decoders emit priming/padding frames; trimming happens later.
            assert!((dur - secs).abs() < 0.1, "{name}: decoded {dur:.3}s, want {secs}s");
            for c in 0..ch {
                let f = frequency(&samples, ch, c, rate);
                assert!((f - 440.0).abs() < 5.0, "{name}: channel {c} at {f:.1} Hz");
            }
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.05 && peak <= 1.01, "{name}: peak {peak}");
        }
    }
}
