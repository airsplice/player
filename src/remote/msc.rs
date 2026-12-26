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

use airsplice_remote::msc::{Cue, Message, decode};
pub use airsplice_remote::msc::{ALL_CALL, Filter, MAX_DEVICE};

use super::Command;

/// The commands an MSC message means, and what to show for it (such as
/// "GO 3"); `None` when it is not MSC, not for us, or a command not used.
pub fn commands(message: &[u8], filter: Filter) -> Option<(Vec<Command>, String)> {
    let message = decode(message, filter)?;
    let name = message.name();
    let go = |cue: Cue| {
        Some(match cue {
            Cue::Entry(n) => (vec![Command::Play(n)], format!("{name} {n}")),
            Cue::None => (vec![Command::Next], name.to_string()),
            Cue::Other => return None,
        })
    };
    match message {
        Message::Go(cue) | Message::TimedGo(cue) => go(cue),
        Message::Stop(_) => Some((vec![Command::Pause], name.into())),
        Message::Resume(_) => Some((vec![Command::Resume], name.into())),
        Message::Load(Cue::Entry(n)) => Some((vec![Command::Play(n), Command::Pause], format!("{name} {n}"))),
        Message::Load(_) => None,
        Message::AllOff | Message::Reset | Message::GoOff(_) => Some((vec![Command::Stop], name.into())),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const ANY: Filter = Filter { device: 1, any_format: true };

    /// An MSC message to `device` in `format`.
    pub fn msc(device: u8, format: u8, command: u8, data: &[u8]) -> Vec<u8> {
        airsplice_remote::msc::sysex(device, format, command, data)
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
}
