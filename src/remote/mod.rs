//! Remote control from show software and lighting desks: OSC messages,
//! DMX levels over Art-Net or sACN, and MIDI Show Control.
//!
//! Each listener has a thread that turns packets into [`Command`]s and
//! sends them to the app, which carries them out as soon as they arrive.
//! Nothing listens until the app switches a listener on.

pub mod msc;
pub mod osc;
pub mod personality;

use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use airsplice_midi as midi;
use socket2::{Domain, Socket, Type};

pub use personality::Personality;

/// What a remote asks the player to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// Play playlist entry n (from 1) from its start, coming in as it
    /// would if picked in the playlist.
    Play(usize),
    Pause,
    /// Carry on from a pause.
    Resume,
    /// Close what is showing: black.
    Stop,
    Next,
    Previous,
    EndMode(EndMode),
    /// Picture level, 0 (black) to 1.
    Intensity(f32),
    /// 0 to 1.
    Volume(f32),
}

/// What happens when an entry ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EndMode {
    /// As the playlist's autoplay and repeat say.
    #[default]
    Playlist,
    /// Stay on the last frame.
    Hold,
    /// Play the entry again.
    Loop,
    /// Close it: black.
    Black,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Osc,
    Dmx,
    Msc,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Command(Command),
    /// Whether a source is sending: true at its first packet, false once
    /// it has been quiet for [`QUIET`].
    Receiving(Source, bool),
    /// The player's DMX channels, from its start address, when they
    /// change: as many as its footprint, the rest 0.
    Levels(personality::Levels),
    /// The MIDI inputs listened to, when they change.
    MidiInputs(Vec<String>),
    /// An MSC message for us, as the settings show it ("GO 3"), before
    /// its commands.
    Msc(String),
}

/// The most events that wait for the app. A desk or show program sends
/// far fewer than this between two turns of the window's thread; it is
/// there so that one which sends without end while the window is stuck
/// cannot fill memory.
pub const QUEUED: usize = 256;

/// Where the listeners put what they hear, for the app to take. It holds
/// at most [`QUEUED`] events, and the newest is never the one turned
/// away: a `Play` takes the place of any `Play` still waiting (a fader
/// swept across the clip channel, or a burst of OSC, opens only the clip
/// it ends on), and when it is full the oldest event makes room.
#[derive(Clone)]
pub struct Events {
    queue: Arc<Mutex<VecDeque<Event>>>,
    /// Holds one token while there is something to take; closed once
    /// the app has gone.
    wake: async_channel::Sender<()>,
}

/// The app's end of [`Events`].
pub struct Received {
    queue: Arc<Mutex<VecDeque<Event>>>,
    wake: async_channel::Receiver<()>,
}

/// A queue from the listeners to the app.
pub fn events() -> (Events, Received) {
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let (wake, woken) = async_channel::bounded(1);
    (Events { queue: queue.clone(), wake }, Received { queue, wake: woken })
}

impl Events {
    /// Queue `event` for the app. False when the app has gone.
    pub fn send(&self, event: Event) -> bool {
        {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(event, Event::Command(Command::Play(_))) {
                queue.retain(|e| !matches!(e, Event::Command(Command::Play(_))));
            }
            if queue.len() >= QUEUED {
                queue.pop_front();
                // Said as it starts and ever more rarely, not per event.
                static DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let dropped = DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
                if dropped.is_power_of_two() {
                    log::warn!("remote: more than {QUEUED} events waiting for the window; {dropped} of the oldest dropped so far");
                }
            }
            queue.push_back(event);
        }
        !matches!(self.wake.try_send(()), Err(async_channel::TrySendError::Closed(_)))
    }
}

impl Received {
    /// Everything queued, in order, waiting until there is something.
    /// `None` once every listener and its [`Events`] have gone.
    pub async fn recv(&self) -> Option<Vec<Event>> {
        loop {
            let batch = self.take();
            if !batch.is_empty() {
                return Some(batch);
            }
            if self.wake.recv().await.is_err() {
                let last = self.take();
                return (!last.is_empty()).then_some(last);
            }
        }
    }

    fn take(&self) -> Vec<Event> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
    }

    /// The oldest event queued, if there is one.
    pub fn try_recv(&self) -> Result<Event, &'static str> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front().ok_or("nothing queued")
    }
}

/// How long without a packet before a source counts as not sending. Desks
/// resend DMX at least every second or so even when nothing changes.
pub const QUIET: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    ArtNet,
    Sacn,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Protocol::ArtNet => "Art-Net",
            Protocol::Sacn => "sACN",
        }
    }

    pub fn port(self) -> u16 {
        match self {
            Protocol::ArtNet => airsplice_dmx::ARTNET_PORT,
            Protocol::Sacn => airsplice_dmx::SACN_PORT,
        }
    }

    /// The universes it can address: Art-Net's 15-bit port-address from
    /// 0, sACN's from 1.
    pub fn universes(self) -> std::ops::RangeInclusive<u16> {
        match self {
            Protocol::ArtNet => 0..=32767,
            Protocol::Sacn => 1..=63999,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DmxConfig {
    pub protocol: Protocol,
    pub universe: u16,
    /// The first channel, 1 to 512.
    pub address: u16,
    pub personality: Personality,
    /// The UDP port; the protocol's own except in tests.
    pub port: u16,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    /// The UDP port to hear OSC on.
    pub osc: Option<u16>,
    pub dmx: Option<DmxConfig>,
    /// Which MIDI Show Control messages to answer, from every MIDI input.
    pub msc: Option<msc::Filter>,
}

/// The listeners for one [`Config`]. Dropping it stops them.
pub struct Remote {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    problems: Vec<(Source, String)>,
    /// Our turn on the MIDI thread, while listening for MSC.
    midi: Option<u64>,
}

/// How long a listener waits for a packet before checking whether to stop.
const POLL: Duration = Duration::from_millis(50);

impl Remote {
    pub fn start(config: &Config, events: Events) -> Self {
        let mut remote = Self { stop: Arc::default(), threads: Vec::new(), problems: Vec::new(), midi: None };
        if let Some(filter) = config.msc {
            match Midi::get() {
                Ok(midi) => remote.midi = Some(midi.listen(filter, events.clone())),
                Err(e) => remote.problems.push((Source::Msc, e)),
            }
        }
        if let Some(port) = config.osc {
            // One app per port: OSC is sent to one address, so sharing
            // would leave each listener with only some of the messages.
            match bind(port, false) {
                Ok(socket) => remote.spawn("remote-osc", socket, Source::Osc, events.clone(), |packet| {
                    Some(osc::commands(packet).into_iter().map(Event::Command).collect())
                }),
                Err(e) => remote.problems.push((Source::Osc, bind_problem(port, &e))),
            }
        }
        if let Some(dmx) = &config.dmx {
            // Shared with other receivers on this machine (a visualiser,
            // another player): desks broadcast Art-Net and multicast sACN,
            // and every listener gets a copy of those.
            match bind(dmx.port, true) {
                Ok(socket) => {
                    if dmx.protocol == Protocol::Sacn
                        && let Err(e) = join_sacn(&socket, dmx.universe)
                    {
                        remote.problems.push((Source::Dmx, format!("{e}. Unicast still works.")));
                    }
                    let mut decoder = personality::Decoder::new(dmx.personality, dmx.address);
                    let mut sources = airsplice_dmx::Sources::default();
                    let mut last = None;
                    let (protocol, universe) = (dmx.protocol, dmx.universe);
                    remote.spawn("remote-dmx", socket, Source::Dmx, events, move |packet| {
                        let u = match protocol {
                            Protocol::ArtNet => airsplice_dmx::parse_artnet(packet),
                            Protocol::Sacn => airsplice_dmx::parse_sacn(packet),
                        }
                        .filter(|u| u.number == universe)?;
                        if let Some((cid, priority)) = u.source
                            && !sources.follow(cid, priority, Instant::now())
                        {
                            return None;
                        }
                        let levels = decoder.levels(u.slots);
                        let mut out: Vec<Event> = (last != Some(levels)).then_some(Event::Levels(levels)).into_iter().collect();
                        last = Some(levels);
                        out.extend(decoder.feed(u.slots).into_iter().map(Event::Command));
                        Some(out)
                    });
                }
                Err(e) => remote.problems.push((Source::Dmx, bind_problem(dmx.port, &e))),
            }
        }
        remote
    }

    /// Why a listener could not start (or not fully), one line each.
    pub fn problems(&self) -> &[(Source, String)] {
        &self.problems
    }

    /// Listen on `socket`, passing each packet to `handle`, which returns
    /// the events it means, or `None` when the packet is not for us.
    fn spawn(
        &mut self,
        name: &str,
        socket: UdpSocket,
        source: Source,
        events: Events,
        mut handle: impl FnMut(&[u8]) -> Option<Vec<Event>> + Send + 'static,
    ) {
        let stop = self.stop.clone();
        let started = std::thread::Builder::new().name(name.into()).spawn(move || {
            let mut buf = [0u8; 2048];
            let mut heard: Option<Instant> = None;
            while !stop.load(Ordering::Relaxed) {
                let got = match socket.recv(&mut buf) {
                    Ok(n) => handle(&buf[..n]),
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => None,
                    // A Windows quirk: an earlier send to a closed port.
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => None,
                    Err(e) => {
                        log::warn!("{source:?} remote: {e}");
                        std::thread::sleep(POLL);
                        None
                    }
                };
                // Checked again: the app may have moved on while waiting.
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let sent = match got {
                    Some(got) => {
                        let first = heard.is_none();
                        heard = Some(Instant::now());
                        (!first || events.send(Event::Receiving(source, true))) && got.into_iter().all(|e| events.send(e))
                    }
                    None if heard.is_some_and(|at| at.elapsed() >= QUIET) => {
                        heard = None;
                        events.send(Event::Receiving(source, false))
                    }
                    None => true,
                };
                // The app has gone.
                if !sent {
                    break;
                }
            }
        });
        match started {
            Ok(thread) => self.threads.push(thread),
            Err(e) => self.problems.push((source, format!("Can't start listening ({e})"))),
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        if let Some(turn) = self.midi
            && let Ok(midi) = Midi::get()
        {
            midi.stop(turn);
        }
        self.stop.store(true, Ordering::Relaxed);
        // Each wakes within `POLL`; waiting means the ports are free for
        // the listeners that replace these.
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Who the MIDI thread is listening for: a turn number, the messages to
/// answer, and where to send what they mean.
type Listener = (u64, msc::Filter, Events);

/// The one MIDI thread, for MSC. It lives as long as the app: CoreMIDI
/// tells a process about inputs plugged in on the run loop of the thread
/// that first opened MIDI, so a thread per [`Remote`] would stop hearing
/// of new inputs after the first was stopped. Each `Remote` takes a turn
/// on it; with no turn, the inputs are let go.
struct Midi {
    listener: std::sync::Mutex<Option<Listener>>,
    turns: std::sync::atomic::AtomicU64,
}

/// What the player shows other MIDI software: its client, and on Linux
/// the port every input is connected to.
const MIDI_NAMES: midi::Names = midi::Names { client: "Airsplice Player", port: "MIDI Show Control" };

/// The MIDI thread, once started; retried if it could not open MIDI.
static MIDI: std::sync::Mutex<Option<Arc<Midi>>> = std::sync::Mutex::new(None);

impl Midi {
    fn get() -> Result<Arc<Midi>, String> {
        let mut midi = MIDI.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = midi.as_ref() {
            return Ok(m.clone());
        }
        let m = Arc::new(Midi { listener: Default::default(), turns: Default::default() });
        let (ready, started) = std::sync::mpsc::channel();
        let thread_midi = m.clone();
        std::thread::Builder::new()
            .name("remote-msc".into())
            .spawn(move || thread_midi.run(ready))
            .map_err(|e| format!("Can't start ({e})"))?;
        match started.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                *midi = Some(m.clone());
                Ok(m)
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err("MIDI did not open".into()),
        }
    }

    /// Listen for `filter`'s messages, sending events to `events`, in
    /// place of whoever was listening; the turn, to stop with.
    fn listen(&self, filter: msc::Filter, events: Events) -> u64 {
        let turn = self.turns.fetch_add(1, Ordering::Relaxed) + 1;
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some((turn, filter, events));
        turn
    }

    /// End `turn`, unless another has begun since.
    fn stop(&self, turn: u64) {
        let mut listener = self.listener.lock().unwrap_or_else(|e| e.into_inner());
        if listener.as_ref().is_some_and(|(t, ..)| *t == turn) {
            *listener = None;
        }
    }

    fn current(&self) -> Option<Listener> {
        self.listener.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn run(self: Arc<Self>, ready: std::sync::mpsc::Sender<Result<(), String>>) {
        let me = self.clone();
        let on: midi::Handler = Arc::new(move |message: &[u8]| {
            let Some((_, filter, events)) = me.current() else { return };
            if let Some((commands, label)) = msc::commands(message, filter) {
                let _ = events.send(Event::Msc(label));
                for c in commands {
                    let _ = events.send(Event::Command(c));
                }
            }
        });
        let mut inputs = match midi::Inputs::new(MIDI_NAMES, midi::Messages::SysEx, on) {
            Ok(inputs) => inputs,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        let _ = ready.send(Ok(()));
        // The inputs last told to each turn.
        let mut told: Option<(u64, Vec<String>)> = None;
        loop {
            let Some((turn, _, events)) = self.current() else {
                inputs.close();
                told = None;
                inputs.wait(POLL);
                continue;
            };
            let names = inputs.refresh();
            if told.as_ref() != Some(&(turn, names.clone())) {
                let _ = events.send(Event::MidiInputs(names.clone()));
                told = Some((turn, names));
            }
            // New inputs are looked for every second; a new turn at once.
            for _ in 0..20 {
                if self.current().map(|(t, ..)| t) != Some(turn) {
                    break;
                }
                inputs.wait(POLL);
            }
        }
    }
}

fn bind(port: u16, shared: bool) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(socket2::Protocol::UDP))?;
    if shared {
        socket.set_reuse_address(true)?;
        // macOS and the BSDs need this too for two sockets on one port.
        // Not on Linux, where it would deal unicast packets out between
        // the sockets rather than copy them.
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        socket.set_reuse_port(true)?;
    }
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    let socket: UdpSocket = socket.into();
    socket.set_read_timeout(Some(POLL))?;
    Ok(socket)
}

fn bind_problem(port: u16, e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::AddrInUse => format!("Port {port} is in use"),
        io::ErrorKind::PermissionDenied => format!("Port {port} is not allowed"),
        _ => format!("Port {port}: {e}"),
    }
}

/// Join the universe's multicast group on every network interface, so it
/// arrives on the lighting network even when that is not the default
/// route.
fn join_sacn(socket: &UdpSocket, universe: u16) -> Result<(), String> {
    let group = airsplice_dmx::sacn_group(universe);
    let interfaces: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .map_err(|e| format!("Can't list network interfaces ({e})"))?
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(ip) => Some(ip),
            _ => None,
        })
        .collect();
    if interfaces.is_empty() {
        return socket.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED).map_err(|e| format!("Can't join {group} ({e})"));
    }
    let joined = interfaces.iter().filter(|ip| socket.join_multicast_v4(&group, ip).is_ok()).count();
    if joined == 0 {
        return Err(format!("Can't join {group}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A port nothing is listening on, from the OS.
    fn free_port() -> u16 {
        UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn send(port: u16, packet: &[u8]) {
        UdpSocket::bind("127.0.0.1:0").unwrap().send_to(packet, ("127.0.0.1", port)).unwrap();
    }

    /// The next event, within a few seconds.
    fn next(rx: &Received) -> Event {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(e) => return e,
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("no event: {e}"),
            }
        }
    }

    fn dmx(protocol: Protocol, universe: u16, port: u16) -> DmxConfig {
        let personality = Personality { wide_clip: false, control: true, intensity: true, volume: false };
        DmxConfig { protocol, universe, address: 1, personality, port }
    }

    #[test]
    fn osc_messages_arrive_as_commands() {
        let (tx, rx) = events();
        let port = free_port();
        let remote = Remote::start(&Config { osc: Some(port), dmx: None, msc: None }, tx);
        assert!(remote.problems().is_empty(), "{:?}", remote.problems());
        send(port, &airsplice_remote::osc::message("/airsplice/clip/4", &[]));
        assert_eq!(next(&rx), Event::Receiving(Source::Osc, true));
        assert_eq!(next(&rx), Event::Command(Command::Play(4)));
        drop(remote);
        assert!(rx.try_recv().is_err(), "nothing after stopping");
    }

    /// A packet for `universe` with `slots` from the first, the rest 0.
    fn artnet(universe: u16, slots: &[u8]) -> Vec<u8> {
        let mut all = [0u8; 512];
        all[..slots.len()].copy_from_slice(slots);
        airsplice_dmx::artnet(universe, 0, &all)
    }

    fn sacn(universe: u16, cid: u8, priority: u8, slots: &[u8]) -> Vec<u8> {
        let mut all = [0u8; 512];
        all[..slots.len()].copy_from_slice(slots);
        airsplice_dmx::sacn(&airsplice_dmx::SacnSource { cid: [cid; 16], name: "test", priority }, universe, 0, &all, false)
    }

    #[test]
    fn artnet_for_our_universe_arrives_and_others_are_ignored() {
        let (tx, rx) = events();
        let port = free_port();
        let _remote = Remote::start(&Config { osc: None, dmx: Some(dmx(Protocol::ArtNet, 2, port)), msc: None }, tx);
        send(port, &artnet(3, &[9, 0, 255]));
        send(port, &artnet(2, &[1, 0, 255]));
        assert_eq!(next(&rx), Event::Receiving(Source::Dmx, true), "the first packet for universe 2");
        assert_eq!(next(&rx), Event::Levels([1, 0, 255, 0, 0]));
        assert_eq!(next(&rx), Event::Command(Command::Play(1)));
        assert_eq!(next(&rx), Event::Command(Command::Intensity(1.0)));
    }

    #[test]
    fn sacn_for_our_universe_arrives() {
        let (tx, rx) = events();
        let port = free_port();
        let _remote = Remote::start(&Config { osc: None, dmx: Some(dmx(Protocol::Sacn, 5, port)), msc: None }, tx);
        send(port, &sacn(6, 1, 100, &[9]));
        send(port, &sacn(5, 1, 100, &[2, 0, 0]));
        assert_eq!(next(&rx), Event::Receiving(Source::Dmx, true));
        assert_eq!(next(&rx), Event::Levels([2, 0, 0, 0, 0]));
        assert_eq!(next(&rx), Event::Command(Command::Play(2)));
        assert_eq!(next(&rx), Event::Command(Command::Intensity(0.0)));
        // The same levels again: no news.
        send(port, &sacn(5, 1, 100, &[2, 0, 0]));
        send(port, &sacn(5, 1, 100, &[2, 0, 128]));
        assert_eq!(next(&rx), Event::Levels([2, 0, 128, 0, 0]));
    }

    /// A desk on a virtual MIDI input, plugged in by another process, as a
    /// real one is: CoreMIDI tells a process about other processes' inputs
    /// only through the run loop of the thread that first opened MIDI.
    /// Started, stopped and started again, as changing a setting does.
    /// CoreMIDI only, as the ALSA sequencer is not there in the Linux test
    /// container.
    #[cfg(target_os = "macos")]
    #[test]
    fn msc_arrives_from_a_midi_input_plugged_in_after_a_restart() {
        let filter = msc::Filter { device: 1, any_format: true };
        let start = || {
            let (tx, rx) = events();
            let remote = Remote::start(&Config { msc: Some(filter), ..Default::default() }, tx);
            assert!(remote.problems().is_empty(), "{:?}", remote.problems());
            (remote, rx)
        };
        let (first, rx) = start();
        assert!(matches!(next(&rx), Event::MidiInputs(_)));
        drop(first);
        let (_remote, rx) = start();
        assert!(matches!(next(&rx), Event::MidiInputs(_)));
        // The desk: this test program again, running the helper below.
        let mut desk = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "remote::tests::a_midi_desk_for_another_test", "--ignored", "--test-threads=1"])
            .env("AIRSPLICE_MIDI_DESK", "1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let found = loop {
            match next(&rx) {
                Event::MidiInputs(names) if names.iter().any(|n| n.contains("Airsplice test desk")) => break true,
                Event::MidiInputs(_) => {}
                e => break { eprintln!("{e:?}"); false },
            }
        };
        assert!(found, "the desk's input was found");
        assert_eq!(next(&rx), Event::Msc("GO 3".into()), "another device's message is not ours");
        assert_eq!(next(&rx), Event::Command(Command::Play(3)));
        assert!(desk.wait().unwrap().success());
    }

    /// Run by the test above, in a process of its own: a desk that plugs
    /// in, gives the player time to find it, and sends two messages.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "a helper for msc_arrives_from_a_midi_input_plugged_in_after_a_restart"]
    fn a_midi_desk_for_another_test() {
        if std::env::var_os("AIRSPLICE_MIDI_DESK").is_none() {
            return;
        }
        let client = coremidi::Client::new("airsplice-test").unwrap();
        let desk = client.virtual_source("Airsplice test desk").unwrap();
        // The player looks for new inputs every second.
        std::thread::sleep(Duration::from_millis(2500));
        let send = |m: &[u8]| desk.received(&coremidi::PacketBuffer::new(0, m)).unwrap();
        send(&msc::tests::msc(2, 0x01, 0x01, b"9"));
        send(&msc::tests::msc(1, 0x01, 0x01, b"3"));
        std::thread::sleep(Duration::from_millis(500));
    }

    /// A fader swept across the clip channel, or a burst of OSC, while
    /// the app is busy: only the clip it ends on is still waiting, behind
    /// whatever else was sent, in order.
    #[test]
    fn a_play_takes_the_place_of_plays_still_waiting() {
        let (tx, rx) = events();
        assert!(tx.send(Event::Command(Command::Pause)));
        for clip in 1..=40 {
            assert!(tx.send(Event::Command(Command::Play(clip))));
            if clip == 20 {
                tx.send(Event::Command(Command::Volume(0.5)));
            }
        }
        let waiting: Vec<Event> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(waiting, [Event::Command(Command::Pause), Event::Command(Command::Volume(0.5)), Event::Command(Command::Play(40))]);
    }

    /// The queue is bounded, and it is the oldest event that makes room:
    /// what was sent last is always there.
    #[test]
    fn a_full_queue_drops_the_oldest_event_never_the_newest() {
        let (tx, rx) = events();
        for n in 0..QUEUED + 10 {
            assert!(tx.send(Event::Msc(n.to_string())));
        }
        let waiting: Vec<Event> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(waiting.len(), QUEUED);
        assert_eq!(waiting.first(), Some(&Event::Msc("10".into())), "the ten oldest made room");
        assert_eq!(waiting.last(), Some(&Event::Msc((QUEUED + 9).to_string())), "the newest is there");
        // With the app gone, sending says so.
        drop(rx);
        assert!(!tx.send(Event::Command(Command::Stop)));
    }

    #[test]
    fn a_port_in_use_is_reported() {
        let (tx, _rx) = events();
        let taken = UdpSocket::bind("0.0.0.0:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let remote = Remote::start(&Config { osc: Some(port), dmx: None, msc: None }, tx);
        assert_eq!(remote.problems(), [(Source::Osc, format!("Port {port} is in use"))]);
    }
}
