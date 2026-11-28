//! The player as a DMX fixture: which channels do what, and the commands
//! a change in their levels means.
//!
//! From the start address, in order, each only when switched on (clip
//! select always is):
//!
//! | Channel   | Levels |
//! |-----------|--------|
//! | Clip      | 0 none, 1 to 255 the playlist entry; or two channels, coarse then fine, for 1 to 65535 |
//! | Control   | see [`Control`] |
//! | Intensity | 0 black to 255 full |
//! | Volume    | 0 silent to 255 full |
//!
//! DMX repeats every level many times a second, so only changes act. A
//! new clip plays as soon as its channel changes (desks snap this channel,
//! as they do a media server's), and the same clip again does nothing:
//! to restart it, go through Stop or clip 0. Levels in place when the
//! player first hears a desk act as changes, so it picks up the look the
//! desk is holding.

use super::{Command, EndMode};

/// Which channels the player uses, from its start address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Personality {
    /// Clip select on two channels (16 bit) rather than one.
    pub wide_clip: bool,
    pub control: bool,
    pub intensity: bool,
    pub volume: bool,
}

impl Personality {
    /// How many channels it uses.
    pub fn footprint(&self) -> u16 {
        1 + self.wide_clip as u16 + self.control as u16 + self.intensity as u16 + self.volume as u16
    }
}

/// The control channel's ranges.
///
/// | Levels   | Control |
/// |----------|---------|
/// | 0 to 9     | Playlist: entries end as autoplay and repeat say |
/// | 10 to 49   | Play once, hold the last frame |
/// | 50 to 89   | Loop the clip |
/// | 90 to 129  | Play once, then black |
/// | 130 to 169 | Pause, holding the frame |
/// | 170 to 209 | Stop: black |
/// | 210 to 255 | Reserved: no change |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Play(EndMode),
    Pause,
    Stop,
}

/// Levels of the player's channels, from its start address; up to five
/// (two for clip select, control, intensity, volume).
pub type Levels = [u8; 5];

/// The control channel's ranges as the settings describe them: lowest
/// level, highest, what it does.
pub const CONTROL_RANGES: [(u8, u8, &str); 7] = [
    (0, 9, "Playlist: clips end as autoplay and repeat say"),
    (10, 49, "Play once, hold the last frame"),
    (50, 89, "Loop the clip"),
    (90, 129, "Play once, then black"),
    (130, 169, "Pause, holding the frame"),
    (170, 209, "Stop: black"),
    (210, 255, "Reserved: no change"),
];

/// The control a level means; `None` for the reserved range.
pub fn control(level: u8) -> Option<Control> {
    Some(match level {
        0..=9 => Control::Play(EndMode::Playlist),
        10..=49 => Control::Play(EndMode::Hold),
        50..=89 => Control::Play(EndMode::Loop),
        90..=129 => Control::Play(EndMode::Black),
        130..=169 => Control::Pause,
        170..=209 => Control::Stop,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    clip: u16,
    control: Control,
    /// How entries end: the last play mode, kept through Pause and Stop.
    end: EndMode,
    intensity: u8,
    volume: u8,
}

/// Turns a universe's levels into commands, acting only on changes.
pub struct Decoder {
    personality: Personality,
    /// The first channel, from 1.
    address: u16,
    last: Option<Look>,
}

impl Decoder {
    pub fn new(personality: Personality, address: u16) -> Self {
        Self { personality, address: address.max(1), last: None }
    }

    /// The levels of the player's channels in a packet, the rest 0.
    /// `slots` starts at slot 1.
    pub fn levels(&self, slots: &[u8]) -> Levels {
        let mut out = [0; 5];
        let at = self.address as usize - 1;
        for (i, level) in out.iter_mut().take(self.personality.footprint() as usize).enumerate() {
            *level = slots.get(at + i).copied().unwrap_or(0);
        }
        out
    }

    /// The commands a packet's levels mean. `slots` starts at slot 1.
    pub fn feed(&mut self, slots: &[u8]) -> Vec<Command> {
        let p = self.personality;
        let mut at = self.address as usize - 1;
        let mut next = || {
            let level = slots.get(at).copied().unwrap_or(0);
            at += 1;
            level
        };
        let clip = if p.wide_clip { u16::from_be_bytes([next(), next()]) } else { next() as u16 };
        let control_level = if p.control { Some(next()) } else { None };
        let intensity = if p.intensity { next() } else { 255 };
        let volume = if p.volume { next() } else { 255 };

        let first = self.last.is_none();
        // Before the first packet: no clip, playing as the playlist says.
        let prev = self.last.unwrap_or(Look {
            clip: 0,
            control: Control::Play(EndMode::Playlist),
            end: EndMode::Playlist,
            intensity: 255,
            volume: 255,
        });
        let control = control_level.map_or(Control::Play(EndMode::Playlist), |l| self::control(l).unwrap_or(prev.control));
        let end = match control {
            Control::Play(end) => end,
            _ => prev.end,
        };
        let mut out = Vec::new();
        if end != prev.end {
            out.push(Command::EndMode(end));
        }
        let (paused, was_paused) = (control == Control::Pause, prev.control == Control::Pause);
        let was_stopped = prev.control == Control::Stop;
        if control == Control::Stop {
            if !was_stopped {
                out.push(Command::Stop);
            }
        } else if clip != prev.clip || was_stopped {
            if clip > 0 {
                out.push(Command::Play(clip as usize));
                if paused {
                    out.push(Command::Pause);
                }
            } else if !was_stopped {
                // Clip 0: no clip.
                out.push(Command::Stop);
            }
        } else if paused && !was_paused {
            out.push(Command::Pause);
        } else if was_paused && !paused {
            out.push(Command::Resume);
        }
        if p.intensity && (first || intensity != prev.intensity) {
            out.push(Command::Intensity(intensity as f32 / 255.0));
        }
        if p.volume && (first || volume != prev.volume) {
            out.push(Command::Volume(volume as f32 / 255.0));
        }
        self.last = Some(Look { clip, control, end, intensity, volume });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{CONTROL_RANGES, Control, Decoder, Personality, control};
    use crate::remote::Command::*;
    use crate::remote::EndMode as End;

    const ALL: Personality = Personality { wide_clip: false, control: true, intensity: true, volume: true };

    /// A universe with `levels` from `address`.
    fn universe(address: usize, levels: &[u8]) -> Vec<u8> {
        let mut u = vec![0; 512];
        u[address - 1..address - 1 + levels.len()].copy_from_slice(levels);
        u
    }

    #[test]
    fn the_footprint_counts_the_channels_switched_on() {
        assert_eq!(ALL.footprint(), 4);
        assert_eq!(Personality { wide_clip: true, ..ALL }.footprint(), 5);
        assert_eq!(Personality { wide_clip: false, control: false, intensity: false, volume: false }.footprint(), 1);
    }

    #[test]
    fn every_control_level_has_its_range() {
        let at = |l| control(l);
        assert_eq!((at(0), at(9)), (Some(Control::Play(End::Playlist)), Some(Control::Play(End::Playlist))));
        assert_eq!((at(10), at(49)), (Some(Control::Play(End::Hold)), Some(Control::Play(End::Hold))));
        assert_eq!((at(50), at(89)), (Some(Control::Play(End::Loop)), Some(Control::Play(End::Loop))));
        assert_eq!((at(90), at(129)), (Some(Control::Play(End::Black)), Some(Control::Play(End::Black))));
        assert_eq!((at(130), at(169)), (Some(Control::Pause), Some(Control::Pause)));
        assert_eq!((at(170), at(209)), (Some(Control::Stop), Some(Control::Stop)));
        assert_eq!((at(210), at(255)), (None, None));
    }

    #[test]
    fn the_described_ranges_are_the_ones_decoded() {
        // Every level in exactly one range, in order, each range one control.
        let mut next = 0u16;
        for (lo, hi, _) in CONTROL_RANGES {
            assert_eq!(lo as u16, next, "contiguous");
            assert!((lo..=hi).all(|l| control(l) == control(lo)), "{lo} to {hi} is one control");
            if lo > 0 {
                assert_ne!(control(lo), control(lo - 1), "{lo} starts a new control");
            }
            next = hi as u16 + 1;
        }
        assert_eq!(next, 256, "up to 255");
    }

    #[test]
    fn a_new_clip_plays_and_repeats_of_the_same_levels_do_nothing() {
        let mut d = Decoder::new(ALL, 10);
        assert_eq!(d.levels(&universe(10, &[3, 0, 255, 128])), [3, 0, 255, 128, 0], "only its own channels");
        // First packet: the look the desk holds.
        assert_eq!(d.feed(&universe(10, &[3, 0, 255, 128])), vec![Play(3), Intensity(1.0), Volume(128.0 / 255.0)]);
        assert_eq!(d.feed(&universe(10, &[3, 0, 255, 128])), vec![]);
        assert_eq!(d.feed(&universe(10, &[4, 0, 255, 128])), vec![Play(4)]);
        assert_eq!(d.feed(&universe(10, &[4, 0, 0, 128])), vec![Intensity(0.0)]);
        assert_eq!(d.feed(&universe(10, &[0, 0, 0, 128])), vec![Stop], "clip 0 is no clip");
        assert_eq!(d.feed(&universe(10, &[4, 0, 0, 128])), vec![Play(4)], "and back restarts it");
        // Levels outside the footprint are not ours.
        let mut u = universe(10, &[4, 0, 0, 128]);
        u[8] = 99;
        u[14] = 99;
        assert_eq!(d.feed(&u), vec![]);
    }

    #[test]
    fn a_desk_at_zero_leaves_the_player_alone() {
        let mut d = Decoder::new(Personality { intensity: false, volume: false, ..ALL }, 1);
        assert_eq!(d.feed(&[0; 512]), vec![]);
        // A short packet reads as zeros past its end.
        assert_eq!(d.feed(&[]), vec![]);
    }

    #[test]
    fn two_channel_clip_select_is_coarse_then_fine() {
        let mut d = Decoder::new(Personality { wide_clip: true, control: false, intensity: false, volume: false }, 1);
        assert_eq!(d.feed(&universe(1, &[0, 3])), vec![Play(3)]);
        assert_eq!(d.feed(&universe(1, &[1, 2])), vec![Play(258)]);
        assert_eq!(d.feed(&universe(1, &[255, 255])), vec![Play(65535)]);
    }

    #[test]
    fn the_control_channel_pauses_stops_and_sets_how_clips_end() {
        let mut d = Decoder::new(Personality { intensity: false, volume: false, ..ALL }, 1);
        assert_eq!(d.feed(&universe(1, &[2, 0])), vec![Play(2)]);
        assert_eq!(d.feed(&universe(1, &[2, 60])), vec![EndMode(End::Loop)]);
        assert_eq!(d.feed(&universe(1, &[2, 140])), vec![Pause]);
        assert_eq!(d.feed(&universe(1, &[2, 60])), vec![Resume], "the loop mode was kept");
        assert_eq!(d.feed(&universe(1, &[2, 180])), vec![Stop]);
        // A new clip under Stop waits for a play mode, then plays from the
        // start; so does the same one.
        assert_eq!(d.feed(&universe(1, &[5, 180])), vec![]);
        assert_eq!(d.feed(&universe(1, &[5, 20])), vec![EndMode(End::Hold), Play(5)]);
        assert_eq!(d.feed(&universe(1, &[5, 100])), vec![EndMode(End::Black)]);
        // Reserved levels change nothing.
        assert_eq!(d.feed(&universe(1, &[5, 230])), vec![]);
        assert_eq!(d.feed(&universe(1, &[5, 5])), vec![EndMode(End::Playlist)]);
        // A new clip while paused is cued on its first frame.
        assert_eq!(d.feed(&universe(1, &[5, 150])), vec![Pause]);
        assert_eq!(d.feed(&universe(1, &[6, 150])), vec![Play(6), Pause]);
        // Stop, then Pause: the clip is cued, paused.
        assert_eq!(d.feed(&universe(1, &[6, 190])), vec![Stop]);
        assert_eq!(d.feed(&universe(1, &[6, 150])), vec![Play(6), Pause]);
    }

    #[test]
    fn without_a_control_channel_clips_end_as_the_playlist_says() {
        let mut d = Decoder::new(Personality { control: false, intensity: false, volume: false, wide_clip: false }, 1);
        // The level after the clip channel is not read as control.
        assert_eq!(d.feed(&universe(1, &[1, 180])), vec![Play(1)]);
    }
}
