//! `cargo xtask remote`: sends OSC, Art-Net, sACN and MIDI Show Control to
//! a running player, to try remote control without a desk. Packets are
//! built here to each protocol's spec; the tests read them back with the
//! player's own parsers.

use std::net::{Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

pub const USAGE: &str = "\
usage: cargo xtask remote <what> [options]

  demo osc | dmx | msc    a scripted run through every command, saying what
                          the player should do at each step
  osc <address> [args]    one OSC message; numbers are sent as int or float,
                          anything else as a string
                            e.g. osc /airsplice/clip/2
                                 osc /airsplice/intensity 0.4
  dmx <levels...>         DMX levels from the start address, held for
                          --hold seconds (default 3), sent 30 times a second
                            e.g. dmx 2 60 255 255
  msc <command> [cue]     one MIDI Show Control message, through a virtual
                          MIDI port (macOS); commands: GO, STOP, RESUME,
                          LOAD, TIMED_GO, ALL_OFF, RESET, GO_OFF
                            e.g. msc GO 3

options:
  --host ADDR       where to send (default 127.0.0.1; a broadcast address
                    works for Art-Net)
  --port N          OSC port (default 8000)
  --sacn            DMX over sACN instead of Art-Net
  --multicast       sACN to its multicast group rather than --host
  --universe N      default 0 for Art-Net, 1 for sACN
  --address N       the player's start address (default 1)
  --device N        MSC device ID (default 1; 127 is the all-call)
  --format NAME     MSC command format: lighting (default), video, all
  --hold S          seconds to hold DMX levels (default 3)
  --step S          seconds between demo steps (default 4)

In the player, switch on the listener in Settings > Remote first. Run the
player with RUST_LOG=airsplice_player::remote=info to see in its log what
arrives.";

type Result<T = ()> = std::result::Result<T, String>;

const ARTNET_PORT: u16 = 6454;
const SACN_PORT: u16 = 5568;

#[derive(Debug)]
struct Options {
    host: Ipv4Addr,
    port: u16,
    sacn: bool,
    multicast: bool,
    universe: Option<u16>,
    address: u16,
    device: u8,
    format: u8,
    hold: f64,
    step: f64,
}

impl Options {
    fn universe(&self) -> u16 {
        self.universe.unwrap_or(if self.sacn { 1 } else { 0 })
    }
}

fn parse<'a>(args: &[&'a str]) -> Result<(Options, Vec<&'a str>)> {
    let mut o = Options {
        host: Ipv4Addr::LOCALHOST,
        port: 8000,
        sacn: false,
        multicast: false,
        universe: None,
        address: 1,
        device: 1,
        format: 0x01,
        hold: 3.0,
        step: 4.0,
    };
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(&a) = it.next() {
        let mut value = |name: &str| it.next().copied().ok_or_else(|| format!("{name} needs a value"));
        fn num<T: std::str::FromStr>(name: &str, v: &str) -> Result<T> {
            v.parse().map_err(|_| format!("{name}: not a number: {v}"))
        }
        match a {
            "--host" => o.host = num("--host", value(a)?)?,
            "--port" => o.port = num(a, value(a)?)?,
            "--sacn" => o.sacn = true,
            "--multicast" => o.multicast = true,
            "--universe" => o.universe = Some(num(a, value(a)?)?),
            "--address" => o.address = num(a, value(a)?)?,
            "--device" => o.device = num(a, value(a)?)?,
            "--format" => {
                o.format = match value(a)? {
                    "lighting" => 0x01,
                    "video" => 0x30,
                    "all" => 0x7f,
                    f => return Err(format!("--format: lighting, video or all, not {f}")),
                }
            }
            "--hold" => o.hold = num(a, value(a)?)?,
            "--step" => o.step = num(a, value(a)?)?,
            _ if a.starts_with("--") => return Err(format!("unknown option {a}")),
            _ => rest.push(a),
        }
    }
    if !(1..=512).contains(&o.address) {
        return Err("--address: 1 to 512".into());
    }
    if o.device > 127 {
        return Err("--device: 0 to 127".into());
    }
    Ok((o, rest))
}

pub fn run(args: &[&str]) -> Result {
    let (o, rest) = parse(args)?;
    match rest.as_slice() {
        ["demo", "osc"] => demo_osc(&o),
        ["demo", "dmx"] => demo_dmx(&o),
        ["demo", "msc"] => demo_msc(&o),
        ["osc", address, args @ ..] => {
            let args: Vec<Arg> = args.iter().map(|a| Arg::parse(a)).collect();
            Osc::new(&o)?.send(address, &args)
        }
        ["dmx", levels @ ..] if !levels.is_empty() => {
            let levels: Vec<u8> = levels.iter().map(|l| l.parse().map_err(|_| format!("a level is 0 to 255, not {l}"))).collect::<Result<_>>()?;
            let mut dmx = Dmx::new(&o)?;
            println!("{} universe {} from {}: {levels:?} for {} s", dmx.name(), o.universe(), o.address, o.hold);
            dmx.hold(&levels, o.hold)
        }
        ["msc", words @ ..] if !words.is_empty() => {
            let message = msc_message(o.device, o.format, &words.join(" "))?;
            let mut midi = Midi::new()?;
            midi.send(&message)?;
            // Gone too soon and CoreMIDI may drop it with the port.
            std::thread::sleep(Duration::from_millis(500));
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

// ---- OSC --------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Arg {
    Int(i32),
    Float(f32),
    Str(String),
}

impl Arg {
    fn parse(a: &str) -> Arg {
        if let Ok(i) = a.parse() {
            Arg::Int(i)
        } else if let Ok(f) = a.parse() {
            Arg::Float(f)
        } else {
            Arg::Str(a.into())
        }
    }
}

/// An OSC string: its bytes, a 0, padded to four bytes.
fn osc_string(out: &mut Vec<u8>, s: &str) {
    out.extend(s.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn osc_message(address: &str, args: &[Arg]) -> Vec<u8> {
    let mut out = Vec::new();
    osc_string(&mut out, address);
    let tags: String = std::iter::once(',')
        .chain(args.iter().map(|a| match a {
            Arg::Int(_) => 'i',
            Arg::Float(_) => 'f',
            Arg::Str(_) => 's',
        }))
        .collect();
    osc_string(&mut out, &tags);
    for a in args {
        match a {
            Arg::Int(i) => out.extend(i.to_be_bytes()),
            Arg::Float(f) => out.extend(f.to_be_bytes()),
            Arg::Str(s) => osc_string(&mut out, s),
        }
    }
    out
}

struct Osc {
    socket: UdpSocket,
    to: (Ipv4Addr, u16),
}

impl Osc {
    fn new(o: &Options) -> Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("socket: {e}"))?;
        let _ = socket.set_broadcast(true);
        Ok(Self { socket, to: (o.host, o.port) })
    }

    fn send(&self, address: &str, args: &[Arg]) -> Result {
        self.socket.send_to(&osc_message(address, args), self.to).map_err(|e| format!("send to {}:{}: {e}", self.to.0, self.to.1))?;
        Ok(())
    }
}

// ---- DMX --------------------------------------------------------------------

fn artnet_packet(universe: u16, sequence: u8, slots: &[u8; 512]) -> Vec<u8> {
    let mut p = b"Art-Net\0".to_vec();
    // OpDmx (low byte first), protocol version 14, sequence, physical port.
    p.extend([0x00, 0x50, 0, 14, sequence, 0]);
    // The 15-bit port-address: SubUni, then Net.
    p.extend([(universe & 0xff) as u8, (universe >> 8) as u8 & 0x7f]);
    p.extend(512u16.to_be_bytes());
    p.extend(slots);
    p
}

/// This sender's sACN component id.
const CID: [u8; 16] = *b"airsplice-xtask!";

fn sacn_packet(universe: u16, sequence: u8, slots: &[u8; 512]) -> Vec<u8> {
    let mut p = Vec::with_capacity(638);
    // Root layer.
    p.extend([0x00, 0x10, 0x00, 0x00]);
    p.extend(b"ASC-E1.17\0\0\0");
    p.extend([0, 0]); // flags and length, filled in below
    p.extend(4u32.to_be_bytes());
    p.extend(CID);
    // Framing layer.
    p.extend([0, 0]);
    p.extend(2u32.to_be_bytes());
    let mut name = [0u8; 64];
    name[..21].copy_from_slice(b"AirSplice test sender");
    p.extend(name);
    p.push(100); // priority
    p.extend([0, 0]); // synchronization address: none
    p.push(sequence);
    p.push(0); // options
    p.extend(universe.to_be_bytes());
    // DMP layer: set property, levels from address 0.
    p.extend([0, 0]);
    p.extend([0x02, 0xa1, 0, 0, 0, 1]);
    p.extend(513u16.to_be_bytes());
    p.push(0); // start code
    p.extend(slots);
    // Each layer's flags (0x7) and length, from its own start.
    let len = p.len();
    for at in [16, 38, 115] {
        p[at..at + 2].copy_from_slice(&(0x7000 | (len - at) as u16).to_be_bytes());
    }
    p
}

struct Dmx {
    socket: UdpSocket,
    to: (Ipv4Addr, u16),
    sacn: bool,
    universe: u16,
    address: u16,
    sequence: u8,
}

impl Dmx {
    fn new(o: &Options) -> Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("socket: {e}"))?;
        let _ = socket.set_broadcast(true);
        let universe = o.universe();
        let to = match (o.sacn, o.multicast) {
            (true, true) => {
                let [hi, lo] = universe.to_be_bytes();
                (Ipv4Addr::new(239, 255, hi, lo), SACN_PORT)
            }
            (true, false) => (o.host, SACN_PORT),
            (false, _) => (o.host, ARTNET_PORT),
        };
        Ok(Self { socket, to, sacn: o.sacn, universe, address: o.address, sequence: 0 })
    }

    fn name(&self) -> String {
        format!("{} to {}:{}", if self.sacn { "sACN" } else { "Art-Net" }, self.to.0, self.to.1)
    }

    fn send(&mut self, levels: &[u8]) -> Result {
        let mut slots = [0u8; 512];
        let at = self.address as usize - 1;
        let n = levels.len().min(512 - at);
        slots[at..at + n].copy_from_slice(&levels[..n]);
        // sACN sequence numbers start at 1 by convention; Art-Net's 0
        // means none.
        self.sequence = self.sequence.wrapping_add(1).max(1);
        let packet = if self.sacn { sacn_packet(self.universe, self.sequence, &slots) } else { artnet_packet(self.universe, self.sequence, &slots) };
        self.socket.send_to(&packet, self.to).map_err(|e| format!("send to {}:{}: {e}", self.to.0, self.to.1))?;
        Ok(())
    }

    /// Send `levels` 30 times a second for `secs`, as a desk does.
    fn hold(&mut self, levels: &[u8], secs: f64) -> Result {
        let until = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < until {
            self.send(levels)?;
            std::thread::sleep(Duration::from_millis(33));
        }
        Ok(())
    }
}

// ---- MIDI Show Control ------------------------------------------------------

fn msc_message(device: u8, format: u8, words: &str) -> Result<Vec<u8>> {
    let upper = words.trim().to_uppercase().replace('_', " ");
    let (command, cue) = match upper.rsplit_once(' ') {
        Some((c, q)) if q.chars().all(|ch| ch.is_ascii_digit() || ch == '.') => (c.trim(), q),
        _ => (upper.as_str(), ""),
    };
    let (code, data): (u8, Vec<u8>) = match command {
        "GO" => (0x01, cue.into()),
        "STOP" => (0x02, cue.into()),
        "RESUME" => (0x03, cue.into()),
        // Five bytes of time (none), then the cue.
        "TIMED GO" => (0x04, [&[0u8; 5][..], cue.as_bytes()].concat()),
        "LOAD" => (0x05, cue.into()),
        "ALL OFF" => (0x08, Vec::new()),
        "RESET" => (0x0a, Vec::new()),
        "GO OFF" => (0x0b, cue.into()),
        _ => return Err(format!("unknown MSC command: {words}")),
    };
    let mut m = vec![0xf0, 0x7f, device, 0x02, format, code];
    m.extend(data);
    m.push(0xf7);
    Ok(m)
}

/// A virtual MIDI input for the player to find, as a desk's would be.
#[cfg(target_os = "macos")]
struct Midi {
    _client: coremidi::Client,
    source: coremidi::VirtualSource,
}

#[cfg(target_os = "macos")]
impl Midi {
    fn new() -> Result<Self> {
        let client = coremidi::Client::new("AirSplice test sender").map_err(|s| format!("CoreMIDI error {s}"))?;
        let source = client.virtual_source("AirSplice test sender").map_err(|s| format!("CoreMIDI error {s}"))?;
        // The player looks for new MIDI inputs every second.
        println!("MIDI input \"AirSplice test sender\" is up; giving the player 2.5 s to find it");
        std::thread::sleep(Duration::from_millis(2500));
        Ok(Self { _client: client, source })
    }

    fn send(&mut self, message: &[u8]) -> Result {
        self.source.received(&coremidi::PacketBuffer::new(0, message)).map_err(|s| format!("CoreMIDI error {s}"))
    }
}

#[cfg(not(target_os = "macos"))]
struct Midi;

#[cfg(not(target_os = "macos"))]
impl Midi {
    fn new() -> Result<Self> {
        Err("sending MIDI Show Control needs macOS (CoreMIDI)".into())
    }

    fn send(&mut self, _: &[u8]) -> Result {
        Ok(())
    }
}

// ---- demos ------------------------------------------------------------------

fn step(n: usize, what: &str, expect: &str) {
    println!("\n{n:>2}. {what}\n    expect: {expect}");
}

fn wait(o: &Options) {
    std::thread::sleep(Duration::from_secs_f64(o.step));
}

fn demo_osc(o: &Options) -> Result {
    println!(
        "OSC to {}:{}. In the player: a playlist of at least 3 entries, and\n\
         Settings > Remote > Listen for OSC on port {}.",
        o.host, o.port, o.port
    );
    let osc = Osc::new(o)?;
    let steps: &[(&str, &[Arg], &str)] = &[
        ("/airsplice/clip/1", &[], "entry 1 plays from the start; OSC status says Receiving"),
        ("/airsplice/clip", &[Arg::Int(2)], "entry 2 plays"),
        ("/airsplice/pause", &[], "pauses"),
        ("/airsplice/play", &[], "plays on from where it paused"),
        ("/airsplice/mode", &[Arg::Str("loop".into())], "status bar shows Loop; entry 2 repeats at its end"),
        ("/airsplice/intensity", &[Arg::Float(0.4)], "picture dims; status bar shows Intensity 40%"),
        ("/airsplice/volume", &[Arg::Float(0.3)], "quieter"),
        ("/airsplice/intensity", &[Arg::Int(1)], "full picture; the intensity goes from the status bar"),
        ("/airsplice/mode", &[Arg::Str("playlist".into())], "Loop goes from the status bar"),
        ("/airsplice/next", &[], "entry 3"),
        ("/airsplice/previous", &[], "back to entry 2"),
        ("/airsplice/clip/3", &[Arg::Float(0.0)], "nothing: a button's release"),
        ("/airsplice/clip/99", &[], "a notice: no clip 99"),
        ("/airsplice/volume", &[Arg::Int(1)], "full volume"),
        ("/airsplice/stop", &[], "black"),
    ];
    for (n, (address, args, expect)) in steps.iter().enumerate() {
        let shown: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
        step(n + 1, &format!("{address} {}", shown.join(" ")), expect);
        osc.send(address, args)?;
        wait(o);
    }
    println!("\ndone");
    Ok(())
}

fn demo_dmx(o: &Options) -> Result {
    let mut dmx = Dmx::new(o)?;
    println!(
        "{}, universe {}, start address {}. In the player: a playlist of at least\n\
         3 entries, and Settings > Remote > Listen for DMX: {}, universe {},\n\
         start address {}, clip select 1 channel, and the control, intensity\n\
         and volume channels on. Watch the channel values in the settings.",
        dmx.name(),
        o.universe(),
        o.address,
        if o.sacn { "sACN" } else { "Art-Net" },
        o.universe(),
        o.address,
    );
    // Clip, control, intensity, volume.
    let steps: &[([u8; 4], &str)] = &[
        ([1, 0, 255, 255], "entry 1 plays; DMX status says Receiving; values 1, 0, 255, 255"),
        ([2, 0, 255, 255], "entry 2 plays"),
        ([2, 60, 255, 255], "status bar shows Loop"),
        ([2, 60, 100, 255], "picture dims; Intensity 39%"),
        ([2, 140, 100, 255], "pauses"),
        ([2, 60, 255, 255], "plays on, looping, full picture"),
        ([2, 60, 255, 80], "quieter"),
        ([0, 60, 255, 255], "clip 0: black, full volume"),
        ([2, 60, 255, 255], "entry 2 again, from the start"),
        ([3, 100, 255, 255], "entry 3 plays once, then black; status bar shows Black at end"),
        ([3, 5, 255, 255], "back to the playlist's own autoplay and repeat"),
        ([3, 180, 255, 255], "stop: black"),
    ];
    for (n, (levels, expect)) in steps.iter().enumerate() {
        step(n + 1, &format!("levels {levels:?}"), expect);
        dmx.hold(levels, o.step)?;
    }
    println!("\nstopped sending: within 3 s the status says Waiting and the values show a dash\n\ndone");
    Ok(())
}

fn demo_msc(o: &Options) -> Result {
    println!(
        "MIDI Show Control, device {}, format {:#04x}. In the player: a playlist of\n\
         at least 3 entries, and Settings > Remote > Listen for MIDI Show Control,\n\
         device ID {}, any format (or video, with --format video or all).",
        o.device, o.format, o.device
    );
    let mut midi = Midi::new()?;
    let steps: &[(u8, &str, &str)] = &[
        (o.device, "GO 1", "entry 1 plays; the settings show Last: GO 1"),
        (o.device, "GO 2", "entry 2 plays"),
        (o.device, "STOP", "pauses"),
        (o.device, "RESUME", "plays on"),
        (o.device, "GO", "the next entry, 3"),
        (o.device, "LOAD 1", "entry 1, paused on its first frame"),
        (o.device, "RESUME", "entry 1 plays"),
        (o.device, "GO 3.5", "nothing: not a whole number"),
        (o.device.wrapping_add(4) % 112, "GO 2", "nothing: another device's ID"),
        (127, "GO 2", "entry 2 plays: the all-call"),
        (o.device, "TIMED_GO 3", "entry 3 plays"),
        (o.device, "ALL_OFF", "black"),
    ];
    for (n, (device, words, expect)) in steps.iter().enumerate() {
        step(n + 1, &format!("device {device}: {words}"), expect);
        midi.send(&msc_message(*device, o.format, words)?)?;
        wait(o);
    }
    println!("\ndone");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use airsplice_player::remote::{Command, EndMode, dmx, msc, osc};

    #[test]
    fn osc_messages_read_back_as_the_player_reads_them() {
        assert_eq!(osc::commands(&osc_message("/airsplice/clip/2", &[])), vec![Command::Play(2)]);
        assert_eq!(osc::commands(&osc_message("/airsplice/clip", &[Arg::parse("7")])), vec![Command::Play(7)]);
        assert_eq!(osc::commands(&osc_message("/airsplice/intensity", &[Arg::parse("0.4")])), vec![Command::Intensity(0.4)]);
        assert_eq!(osc::commands(&osc_message("/airsplice/mode", &[Arg::parse("loop")])), vec![Command::EndMode(EndMode::Loop)]);
        assert_eq!(osc::commands(&osc_message("/airsplice/clip/3", &[Arg::Float(0.0)])), vec![], "a release");
    }

    #[test]
    fn dmx_packets_read_back_as_the_player_reads_them() {
        let mut slots = [0u8; 512];
        slots[..4].copy_from_slice(&[2, 60, 255, 80]);
        let a = artnet_packet(0x0123, 1, &slots);
        let u = dmx::parse_artnet(&a).expect("Art-Net");
        assert_eq!((u.number, &u.slots[..4], u.slots.len()), (0x0123, &[2, 60, 255, 80][..], 512));
        let s = sacn_packet(7, 1, &slots);
        assert_eq!(s.len(), 638);
        let u = dmx::parse_sacn(&s).expect("sACN");
        assert_eq!((u.number, &u.slots[..4], u.slots.len(), u.source.map(|(_, p)| p)), (7, &[2, 60, 255, 80][..], 512, Some(100)));
        // The lengths the standard asks for, from each layer's start.
        assert_eq!((&s[16..18], &s[38..40], &s[115..117]), (&[0x72, 0x6e][..], &[0x72, 0x58][..], &[0x72, 0x0b][..]));
    }

    #[test]
    fn msc_messages_read_back_as_the_player_reads_them() {
        let any = msc::Filter { device: 1, any_format: true };
        let read = |words: &str| msc::commands(&msc_message(1, 0x01, words).unwrap(), any);
        assert_eq!(read("GO 3"), Some((vec![Command::Play(3)], "GO 3".into())));
        assert_eq!(read("go"), Some((vec![Command::Next], "GO".into())));
        assert_eq!(read("TIMED_GO 4"), Some((vec![Command::Play(4)], "TIMED GO 4".into())));
        assert_eq!(read("LOAD 1"), Some((vec![Command::Play(1), Command::Pause], "LOAD 1".into())));
        assert_eq!(read("ALL OFF").map(|c| c.0), Some(vec![Command::Stop]));
        assert_eq!(read("GO 3.5"), None);
        assert!(msc_message(1, 1, "SPIN").is_err());
    }

    #[test]
    fn options_and_their_defaults() {
        let (o, rest) = parse(&["dmx", "--sacn", "1", "2", "--address", "10"]).unwrap();
        assert_eq!((o.universe(), o.address, rest), (1, 10, vec!["dmx", "1", "2"]));
        assert_eq!(parse(&[]).unwrap().0.universe(), 0, "Art-Net counts from 0");
        assert!(parse(&["--address", "600"]).is_err());
        assert!(parse(&["--format", "spin"]).is_err());
    }
}
