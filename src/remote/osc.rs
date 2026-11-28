//! OSC commands. Everything is under `/airsplice`:
//!
//! | Address | Arguments | Does |
//! |---------|-----------|------|
//! | `/airsplice/clip/<n>` | none, or a press | play playlist entry n, from 1 |
//! | `/airsplice/clip` | n | the same, the entry as an argument |
//! | `/airsplice/play` | none, or a press | play (resume) |
//! | `/airsplice/pause` | none, or a press | pause |
//! | `/airsplice/stop` | none, or a press | stop: black |
//! | `/airsplice/next`, `/airsplice/previous` | none, or a press | the next or previous entry |
//! | `/airsplice/intensity` | 0 to 1 | picture level, 0 black |
//! | `/airsplice/volume` | 0 to 1 | volume |
//! | `/airsplice/mode` | `playlist`, `hold`, `loop` or `black` | how entries end (as the DMX control channel sets it) |
//!
//! Buttons on control surfaces send 1 when pressed and 0 when released, so
//! a lone 0 (or false) does nothing. Bundles run at once; their time tags
//! are not waited for.

use rosc::{OscPacket, OscType};

use super::{Command, EndMode};

/// The commands in an OSC packet, in order; none if it is not OSC or not
/// for us.
pub fn commands(packet: &[u8]) -> Vec<Command> {
    let mut out = Vec::new();
    if let Ok((_, packet)) = rosc::decoder::decode_udp(packet) {
        collect(packet, &mut out);
    }
    out
}

fn collect(packet: OscPacket, out: &mut Vec<Command>) {
    match packet {
        OscPacket::Message(m) => out.extend(command(&m.addr, &m.args)),
        OscPacket::Bundle(b) => {
            for p in b.content {
                collect(p, out);
            }
        }
    }
}

fn number(arg: Option<&OscType>) -> Option<f64> {
    match arg? {
        OscType::Int(v) => Some(*v as f64),
        OscType::Long(v) => Some(*v as f64),
        OscType::Float(v) => Some(*v as f64),
        OscType::Double(v) => Some(*v),
        OscType::Bool(v) => Some(*v as u8 as f64),
        _ => None,
    }
}

/// A trigger: no arguments, or a button's press (anything but 0).
fn pressed(args: &[OscType]) -> bool {
    args.is_empty() || number(args.first()).is_some_and(|v| v != 0.0)
}

/// A playlist entry number: a whole number from 1.
fn clip(v: f64) -> Option<Command> {
    (v >= 1.0 && v.fract() == 0.0 && v <= usize::MAX as f64).then_some(Command::Play(v as usize))
}

fn command(addr: &str, args: &[OscType]) -> Option<Command> {
    let rest = addr.strip_prefix("/airsplice/")?;
    if let Some(n) = rest.strip_prefix("clip/") {
        return clip(n.parse().ok()?).filter(|_| pressed(args));
    }
    let level = || number(args.first()).filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0) as f32);
    let trigger = |c: Command| pressed(args).then_some(c);
    match rest {
        "clip" => clip(number(args.first())?),
        "play" => trigger(Command::Resume),
        "pause" => trigger(Command::Pause),
        "stop" => trigger(Command::Stop),
        "next" => trigger(Command::Next),
        "previous" => trigger(Command::Previous),
        "intensity" => level().map(Command::Intensity),
        "volume" => level().map(Command::Volume),
        "mode" => match args.first()? {
            OscType::String(s) => Some(Command::EndMode(match s.as_str() {
                "playlist" => EndMode::Playlist,
                "hold" => EndMode::Hold,
                "loop" => EndMode::Loop,
                "black" => EndMode::Black,
                _ => return None,
            })),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rosc::{OscBundle, OscMessage, OscTime, encoder};

    fn msg(addr: &str, args: Vec<OscType>) -> Vec<u8> {
        encoder::encode(&OscPacket::Message(OscMessage { addr: addr.into(), args })).unwrap()
    }

    #[test]
    fn clips_fire_by_address_or_argument() {
        assert_eq!(commands(&msg("/airsplice/clip/3", vec![])), vec![Command::Play(3)]);
        assert_eq!(commands(&msg("/airsplice/clip/3", vec![OscType::Float(1.0)])), vec![Command::Play(3)], "press");
        assert_eq!(commands(&msg("/airsplice/clip/3", vec![OscType::Float(0.0)])), vec![], "release");
        assert_eq!(commands(&msg("/airsplice/clip", vec![OscType::Int(12)])), vec![Command::Play(12)]);
        assert_eq!(commands(&msg("/airsplice/clip", vec![OscType::Float(2.0)])), vec![Command::Play(2)]);
        for bad in [OscType::Int(0), OscType::Float(2.5), OscType::Int(-1), OscType::String("3".into())] {
            assert_eq!(commands(&msg("/airsplice/clip", vec![bad.clone()])), vec![], "{bad:?}");
        }
        assert_eq!(commands(&msg("/airsplice/clip/0", vec![])), vec![]);
        assert_eq!(commands(&msg("/airsplice/clip/x", vec![])), vec![]);
    }

    #[test]
    fn transport_triggers_on_press_only() {
        for (addr, c) in [
            ("/airsplice/play", Command::Resume),
            ("/airsplice/pause", Command::Pause),
            ("/airsplice/stop", Command::Stop),
            ("/airsplice/next", Command::Next),
            ("/airsplice/previous", Command::Previous),
        ] {
            assert_eq!(commands(&msg(addr, vec![])), vec![c]);
            assert_eq!(commands(&msg(addr, vec![OscType::Int(1)])), vec![c]);
            assert_eq!(commands(&msg(addr, vec![OscType::Bool(true)])), vec![c]);
            assert_eq!(commands(&msg(addr, vec![OscType::Int(0)])), vec![]);
            assert_eq!(commands(&msg(addr, vec![OscType::Bool(false)])), vec![]);
        }
    }

    #[test]
    fn levels_and_modes() {
        assert_eq!(commands(&msg("/airsplice/intensity", vec![OscType::Float(0.25)])), vec![Command::Intensity(0.25)]);
        assert_eq!(commands(&msg("/airsplice/intensity", vec![OscType::Float(3.0)])), vec![Command::Intensity(1.0)]);
        assert_eq!(commands(&msg("/airsplice/volume", vec![OscType::Double(-1.0)])), vec![Command::Volume(0.0)]);
        assert_eq!(commands(&msg("/airsplice/volume", vec![OscType::Float(f32::NAN)])), vec![]);
        assert_eq!(commands(&msg("/airsplice/volume", vec![])), vec![]);
        assert_eq!(commands(&msg("/airsplice/mode", vec![OscType::String("loop".into())])), vec![Command::EndMode(EndMode::Loop)]);
        assert_eq!(commands(&msg("/airsplice/mode", vec![OscType::String("spin".into())])), vec![]);
    }

    #[test]
    fn bundles_run_in_order_and_other_messages_are_ignored() {
        let bundle = OscPacket::Bundle(OscBundle {
            timetag: OscTime { seconds: 0, fractional: 1 },
            content: vec![
                OscPacket::Message(OscMessage { addr: "/airsplice/clip/2".into(), args: vec![] }),
                OscPacket::Message(OscMessage { addr: "/other/clip/2".into(), args: vec![] }),
                OscPacket::Message(OscMessage { addr: "/airsplice/pause".into(), args: vec![] }),
            ],
        });
        assert_eq!(commands(&encoder::encode(&bundle).unwrap()), vec![Command::Play(2), Command::Pause]);
        assert_eq!(commands(b"not osc"), vec![]);
        assert_eq!(commands(&msg("/airsplice", vec![])), vec![]);
    }
}
