//! MIDI Show Control: SysEx messages `F0 7F <device> 02 <format> <command>
//! <data> F7`, from a lighting desk or show controller.
//!
//! | Command | Does |
//! |---------|------|
//! | GO, with a cue number | play that playlist entry, from 1 |
//! | GO, without one | the next entry |
//! | TIMED GO | as GO; its time is not used |
//! | STOP | pause |
//! | RESUME | play (resume) |
//! | LOAD, with a cue number | cue that entry, paused on its first frame |
//! | ALL OFF, RESET, GO OFF | stop: black |
//!
//! Cue numbers are the entry's place in the playlist, so only whole
//! numbers fire (`3` or `3.0`; `3.5` does nothing). Cue lists and paths
//! are not used. Other commands are ignored.

use super::Command;

/// The all-call device ID: every device answers it.
pub const ALL_CALL: u8 = 0x7f;
/// The highest individual device ID (0x6F); 0x70 to 0x7E are groups.
pub const MAX_DEVICE: u8 = 111;

/// Which messages the player answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    /// Its device ID, 0 to 111. The all-call (127) is always answered.
    pub device: u8,
    /// Every command format (lighting, sound, video...), or only video
    /// ones and All-types.
    pub any_format: bool,
}

/// Whether a command format is a video one: 0x30 (video, general) to
/// 0x3F, or All-types.
fn video_format(format: u8) -> bool {
    matches!(format, 0x30..=0x3f | 0x7f)
}

/// A cue number's place in the playlist: a whole number from 1.
fn entry(cue: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(cue).ok()?;
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) || !fraction.bytes().all(|b| b == b'0') {
        return None;
    }
    whole.parse().ok().filter(|n| *n >= 1)
}

/// The commands an MSC message means, and what to show for it (such as
/// "GO 3"); `None` when it is not MSC, not for us, or a command not used.
pub fn commands(message: &[u8], filter: Filter) -> Option<(Vec<Command>, String)> {
    let [0xf0, 0x7f, device, 0x02, format, command, rest @ ..] = message else { return None };
    let data = rest.strip_suffix(&[0xf7])?;
    if *device != filter.device && *device != ALL_CALL {
        return None;
    }
    if !filter.any_format && !video_format(*format) {
        return None;
    }
    // The cue number runs to a 0 (before a cue list) or the end.
    let cue_at = |data: &[u8]| -> Option<Option<usize>> {
        let cue = data.split(|b| *b == 0).next().unwrap_or(&[]);
        if cue.is_empty() { Some(None) } else { entry(cue).map(Some) }
    };
    let go = |name: &str, data: &[u8]| {
        Some(match cue_at(data)? {
            Some(n) => (vec![Command::Play(n)], format!("{name} {n}")),
            None => (vec![Command::Next], name.to_string()),
        })
    };
    match command {
        0x01 => go("GO", data),
        // Five bytes of time, then the cue.
        0x04 => go("TIMED GO", data.get(5..).unwrap_or(&[])),
        0x02 => Some((vec![Command::Pause], "STOP".into())),
        0x03 => Some((vec![Command::Resume], "RESUME".into())),
        0x05 => {
            let n = cue_at(data)??;
            Some((vec![Command::Play(n), Command::Pause], format!("LOAD {n}")))
        }
        0x08 => Some((vec![Command::Stop], "ALL OFF".into())),
        0x0a => Some((vec![Command::Stop], "RESET".into())),
        0x0b => Some((vec![Command::Stop], "GO OFF".into())),
        _ => None,
    }
}

/// Puts SysEx messages back together: some MIDI drivers deliver a long
/// one in pieces, and real-time bytes (clock, active sensing) may come
/// between them.
#[derive(Default)]
pub struct Assembler {
    sysex: Option<Vec<u8>>,
}

impl Assembler {
    /// Feed bytes as they arrive; each SysEx message they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut done = Vec::new();
        for &b in bytes {
            match b {
                0xf0 => self.sysex = Some(vec![b]),
                0xf7 => {
                    if let Some(mut m) = self.sysex.take() {
                        m.push(b);
                        done.push(m);
                    }
                }
                // Real time: may come anywhere, even inside SysEx.
                0xf8..=0xff => {}
                // Any other status byte ends an unfinished SysEx.
                0x80..=0xef | 0xf1..=0xf6 => self.sysex = None,
                _ => {
                    if let Some(m) = self.sysex.as_mut() {
                        // A runaway message (no end) is dropped.
                        if m.len() < 4096 {
                            m.push(b);
                        } else {
                            self.sysex = None;
                        }
                    }
                }
            }
        }
        done
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const ANY: Filter = Filter { device: 1, any_format: true };

    /// An MSC message to `device` in `format`.
    pub fn msc(device: u8, format: u8, command: u8, data: &[u8]) -> Vec<u8> {
        let mut m = vec![0xf0, 0x7f, device, 0x02, format, command];
        m.extend(data);
        m.push(0xf7);
        m
    }

    fn run(m: &[u8], filter: Filter) -> Option<(Vec<Command>, String)> {
        commands(m, filter)
    }

    #[test]
    fn go_plays_the_cue_numbered_entry_or_the_next() {
        assert_eq!(run(&msc(1, 0x01, 0x01, b"3"), ANY), Some((vec![Command::Play(3)], "GO 3".into())));
        assert_eq!(run(&msc(1, 0x01, 0x01, b"12.0\x001"), ANY), Some((vec![Command::Play(12)], "GO 12".into())), "with a cue list");
        assert_eq!(run(&msc(1, 0x01, 0x01, b""), ANY), Some((vec![Command::Next], "GO".into())));
        assert_eq!(run(&msc(1, 0x01, 0x01, b"3.5"), ANY), None, "not an entry");
        assert_eq!(run(&msc(1, 0x01, 0x01, b"0"), ANY), None, "entries count from 1");
        let timed = msc(1, 0x01, 0x04, &[0, 0, 5, 0, 0, b'7']);
        assert_eq!(run(&timed, ANY), Some((vec![Command::Play(7)], "TIMED GO 7".into())));
    }

    #[test]
    fn the_other_commands() {
        assert_eq!(run(&msc(1, 0x30, 0x02, b"3"), ANY).unwrap().0, vec![Command::Pause]);
        assert_eq!(run(&msc(1, 0x30, 0x03, b""), ANY).unwrap().0, vec![Command::Resume]);
        assert_eq!(run(&msc(1, 0x30, 0x05, b"4"), ANY), Some((vec![Command::Play(4), Command::Pause], "LOAD 4".into())));
        assert_eq!(run(&msc(1, 0x30, 0x05, b""), ANY), None, "LOAD needs a cue");
        for c in [0x08, 0x0a, 0x0b] {
            assert_eq!(run(&msc(1, 0x30, c, b""), ANY).unwrap().0, vec![Command::Stop]);
        }
        assert_eq!(run(&msc(1, 0x30, 0x07, b"\x05"), ANY), None, "FIRE is not used");
    }

    #[test]
    fn only_our_device_and_formats_answer() {
        assert_eq!(run(&msc(2, 0x01, 0x01, b"3"), ANY), None, "another device");
        assert!(run(&msc(ALL_CALL, 0x01, 0x01, b"3"), ANY).is_some(), "the all-call");
        let video = Filter { device: 1, any_format: false };
        assert_eq!(run(&msc(1, 0x01, 0x01, b"3"), video), None, "lighting");
        assert!(run(&msc(1, 0x30, 0x01, b"3"), video).is_some());
        assert!(run(&msc(1, 0x7f, 0x01, b"3"), video).is_some(), "All-types");
        // Not MSC: a note, another SysEx, cut short.
        assert_eq!(run(&[0x90, 60, 100], ANY), None);
        assert_eq!(run(&[0xf0, 0x7e, 1, 0x06, 0x01, 0xf7], ANY), None);
        assert_eq!(run(&msc(1, 0x01, 0x01, b"3")[..7], ANY), None);
    }

    #[test]
    fn sysex_in_pieces_is_put_back_together() {
        let m = msc(1, 0x01, 0x01, b"3");
        let mut a = Assembler::default();
        assert!(a.push(&m[..3]).is_empty());
        // A clock byte in the middle.
        assert!(a.push(&[0xf8]).is_empty());
        assert_eq!(a.push(&m[3..]), vec![m.clone()]);
        // A note between messages; two in one go.
        let both = [&[0x90, 60, 100][..], &m, &m].concat();
        assert_eq!(a.push(&both), vec![m.clone(), m.clone()]);
        // A message cut off by another status byte is dropped.
        assert!(a.push(&[0xf0, 0x7f, 0x90, 60, 0xf7]).is_empty());
    }
}
