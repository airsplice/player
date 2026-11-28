//! OMT (Open Media Transport): video and sound over the network, open and
//! royalty free. A sender written against the protocol (libomtnet, MIT,
//! Copyright (c) 2025 Open Media Transport Contributors, is the
//! reference), with the picture encoded by [`vmx`].
//!
//! - Discovery: DNS-SD `_omt._tcp`, named `HOSTNAME (AirSplice Player)`.
//!   Receivers can also connect to `omt://host:port` directly.
//! - TCP, on the first free port from 6400. Every frame is a 16-byte
//!   little-endian header (version 1, type, timestamp in 100 ns ticks,
//!   per-frame metadata length, data length), then for video a 32-byte
//!   header (VMX1, size, frame rate, aspect, flags, colour space) and the
//!   VMX frame, for audio a 24-byte header (FPA1, rate, samples, channels,
//!   which channels are present) and 32-bit float planes.
//! - A receiver opens two connections, one for video and one for sound,
//!   and sends exact XML strings saying what each wants: video, audio,
//!   metadata, or a preview (just the DC part of each VMX frame, flagged).
//!   Nothing is sent on a connection until it asks.
//!
//! Each connection writes from its own thread behind a short queue, and a
//! connection that falls behind loses pictures, never holding up the rest.

pub mod vmx;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};

use super::{NAME, Picture, Sink};
use crate::media::bus::Sound;

pub const PORTS: std::ops::RangeInclusive<u16> = 6400..=6600;
pub const SERVICE: &str = "_omt._tcp.local.";

const VIDEO: u8 = 2;
const AUDIO: u8 = 4;
const METADATA: u8 = 1;
const VMX1: u32 = u32::from_le_bytes(*b"VMX1");
const FPA1: u32 = u32::from_le_bytes(*b"FPA1");
const PREVIEW_FLAG: i32 = 8;
const BT709: i32 = 709;

const SUBSCRIBE_VIDEO: &str = r#"<OMTSubscribe Video="true" />"#;
const SUBSCRIBE_AUDIO: &str = r#"<OMTSubscribe Audio="true" />"#;
const SUBSCRIBE_METADATA: &str = r#"<OMTSubscribe Metadata="true" />"#;
const PREVIEW_ON: &str = r#"<OMTSettings Preview="true" />"#;
const PREVIEW_OFF: &str = r#"<OMTSettings Preview="false" />"#;

/// The largest frame a receiver reads.
const MAX_DATA: usize = 10 * 1024 * 1024;

/// What a connection asked for.
#[derive(Default)]
struct Wants {
    video: AtomicBool,
    audio: AtomicBool,
    metadata: AtomicBool,
    preview: AtomicBool,
}

struct Connection {
    wants: Arc<Wants>,
    tx: SyncSender<Arc<Vec<u8>>>,
    closed: Arc<AtomicBool>,
}

pub struct Omt {
    connections: Arc<Mutex<Vec<Connection>>>,
    port: u16,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    mdns: Option<(mdns_sd::ServiceDaemon, String)>,
    encoder: Option<vmx::Encoder>,
    epoch: Instant,
}

impl Omt {
    /// Listen on the first free port from 6400 and announce it.
    pub fn start() -> Result<Omt> {
        Self::start_on(PORTS, true)
    }

    /// Listen on the first free port in `ports`; announce it by mDNS when
    /// `announce`.
    pub fn start_on(ports: std::ops::RangeInclusive<u16>, announce: bool) -> Result<Omt> {
        let listener = ports
            .clone()
            .find_map(|p| TcpListener::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, p))).or_else(|_| TcpListener::bind(("0.0.0.0", p))).ok())
            .with_context(|| format!("No free port from {} to {}", ports.start(), ports.end()))?;
        let port = listener.local_addr()?.port();
        let connections = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (conns, stopping) = (connections.clone(), stop.clone());
        let accept = std::thread::Builder::new().name("omt-accept".into()).spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                if let Some(c) = connect(stream) {
                    let mut list = conns.lock().unwrap();
                    list.retain(|c: &Connection| !c.closed.load(Ordering::Relaxed));
                    list.push(c);
                }
            }
        })?;
        let mdns = if announce {
            match register(port) {
                Ok(m) => Some(m),
                Err(e) => {
                    // Receivers can still connect by address.
                    log::warn!("OMT: not announced on the network ({e:#})");
                    None
                }
            }
        } else {
            None
        };
        log::info!("OMT: sending on port {port}");
        Ok(Omt { connections, port, stop, accept: Some(accept), mdns, encoder: None, epoch: Instant::now() })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// 100 ns ticks since the sender started.
    fn ticks(&self, at: Instant) -> i64 {
        (at.saturating_duration_since(self.epoch).as_nanos() / 100) as i64
    }

    /// Pass `frame` to every connection `wants` picks.
    fn send(&self, frame: Arc<Vec<u8>>, wants: impl Fn(&Wants) -> bool) {
        let mut conns = self.connections.lock().unwrap();
        conns.retain(|c| !c.closed.load(Ordering::Relaxed));
        for c in conns.iter().filter(|c| wants(&c.wants)) {
            if let Err(TrySendError::Full(_)) = c.tx.try_send(frame.clone()) {
                log::debug!("OMT: a receiver is behind; dropped a frame");
            }
        }
    }

    fn wanted(&self, wants: impl Fn(&Wants) -> bool) -> bool {
        self.connections.lock().unwrap().iter().any(|c| !c.closed.load(Ordering::Relaxed) && wants(&c.wants))
    }
}

/// The hostname as OMT shows it: upper case, without its domain.
fn host() -> String {
    let mut buf = [0u8; 256];
    let name = if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        "AIRSPLICE".into()
    };
    name.split('.').next().unwrap_or("AIRSPLICE").to_string()
}

/// The name receivers list: `HOSTNAME (AirSplice Player)`, at most 63
/// characters.
pub fn source_name() -> String {
    let full = format!("{} ({NAME})", host().to_uppercase());
    full.chars().take(63).collect()
}

fn register(port: u16) -> Result<(mdns_sd::ServiceDaemon, String)> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let host = format!("{}.local.", host().to_lowercase());
    let info = mdns_sd::ServiceInfo::new(SERVICE, &source_name(), &host, "", port, None::<HashMap<String, String>>)?.enable_addr_auto();
    let full = info.get_fullname().to_string();
    daemon.register(info)?;
    Ok((daemon, full))
}

/// Start a connection's reader and writer.
fn connect(stream: TcpStream) -> Option<Connection> {
    let _ = stream.set_nodelay(true);
    let wants = Arc::new(Wants::default());
    let closed = Arc::new(AtomicBool::new(false));
    // A few frames: a receiver that falls further behind loses pictures.
    let (tx, rx) = sync_channel::<Arc<Vec<u8>>>(4);
    let mut writer = stream.try_clone().ok()?;
    let done = closed.clone();
    std::thread::Builder::new()
        .name("omt-send".into())
        .spawn(move || {
            while let Ok(frame) = rx.recv() {
                if writer.write_all(&frame).is_err() {
                    break;
                }
            }
            done.store(true, Ordering::Relaxed);
            let _ = writer.shutdown(std::net::Shutdown::Both);
        })
        .ok()?;
    let (w, done) = (wants.clone(), closed.clone());
    std::thread::Builder::new()
        .name("omt-receive".into())
        .spawn(move || {
            let mut reader = stream;
            while let Some((kind, data)) = read_frame(&mut reader) {
                if kind == METADATA {
                    command(&w, &data);
                }
            }
            done.store(true, Ordering::Relaxed);
        })
        .ok()?;
    Some(Connection { wants, tx, closed })
}

/// One frame from a receiver: its type and data; `None` once it has gone.
fn read_frame(r: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut header = [0u8; 16];
    r.read_exact(&mut header).ok()?;
    let len = i32::from_le_bytes(header[12..16].try_into().unwrap());
    if !(0..=MAX_DATA as i32).contains(&len) {
        return None;
    }
    let mut data = vec![0u8; len as usize];
    r.read_exact(&mut data).ok()?;
    Some((header[1], data))
}

/// Act on a receiver's command (exact strings; any trailing NUL dropped).
fn command(wants: &Wants, data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    match text.trim_end_matches('\0') {
        SUBSCRIBE_VIDEO => wants.video.store(true, Ordering::Relaxed),
        SUBSCRIBE_AUDIO => wants.audio.store(true, Ordering::Relaxed),
        SUBSCRIBE_METADATA => wants.metadata.store(true, Ordering::Relaxed),
        PREVIEW_ON => wants.preview.store(true, Ordering::Relaxed),
        PREVIEW_OFF => wants.preview.store(false, Ordering::Relaxed),
        // Tally and quality suggestions are not acted on.
        _ => {}
    }
}

/// A frame header: version 1, type, timestamp, no per-frame metadata, and
/// the length of what follows.
fn header(out: &mut Vec<u8>, kind: u8, ticks: i64, len: usize) {
    out.push(1);
    out.push(kind);
    out.extend_from_slice(&ticks.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(len as i32).to_le_bytes());
}

/// A frame rate as OMT's numerator and denominator.
pub fn frame_rate(fps: f64) -> (i32, i32) {
    let known = [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (60, 1)];
    known
        .into_iter()
        .find(|&(n, d)| (fps - n as f64 / d as f64).abs() < 0.2)
        .unwrap_or(((fps.round() as i32).clamp(1, 240), 1))
}

/// A video frame: headers then `payload` (the whole VMX frame, or its
/// preview prefix).
fn video_frame(ticks: i64, (w, h): (usize, usize), fps: f64, flags: i32, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(48 + payload.len());
    header(&mut f, VIDEO, ticks, 32 + payload.len());
    let (n, d) = frame_rate(fps);
    for v in [VMX1 as i32, w as i32, h as i32, n, d] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&(w as f32 / h as f32).to_le_bytes());
    f.extend_from_slice(&flags.to_le_bytes());
    f.extend_from_slice(&BT709.to_le_bytes());
    f.extend_from_slice(payload);
    f
}

/// An audio frame: stereo, both channels present, as float planes.
fn audio_frame(ticks: i64, sound: &Sound) -> Vec<u8> {
    let samples = sound.samples.len() / 2;
    let mut f = Vec::with_capacity(40 + samples * 8);
    header(&mut f, AUDIO, ticks, 24 + samples * 8);
    for v in [FPA1 as i32, sound.rate as i32, samples as i32, 2] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&0b11u32.to_le_bytes());
    f.extend_from_slice(&0i32.to_le_bytes());
    for ch in 0..2 {
        for s in sound.samples.iter().skip(ch).step_by(2) {
            f.extend_from_slice(&s.to_le_bytes());
        }
    }
    f
}

impl Sink for Omt {
    fn picture(&mut self, picture: &Picture) {
        if !self.wanted(|w| w.video.load(Ordering::Relaxed)) {
            return;
        }
        let (w, h) = picture.image.size();
        let (w, h) = (w as usize & !1, h as usize);
        if w < 16 || h < 16 {
            return;
        }
        let bgra = picture.image.bgra();
        let stride = picture.image.size().0 as usize * 4;
        // An odd width loses its last column (VMX needs it even).
        let packed;
        let bgra = if stride == w * 4 {
            bgra
        } else {
            packed = (0..h).flat_map(|y| bgra[y * stride..y * stride + w * 4].iter().copied()).collect::<Vec<u8>>();
            &packed
        };
        if self.encoder.as_ref().is_none_or(|e| e.size() != (w, h)) {
            self.encoder = Some(vmx::Encoder::new(w, h));
        }
        let planes = vmx::planes_from_bgra(bgra, w, h);
        let frame = self.encoder.as_mut().unwrap().encode(&planes);
        if frame.bytes.len() > vmx::MAX_FRAME {
            log::debug!("OMT: a {} byte frame is too large to send", frame.bytes.len());
            return;
        }
        let ticks = self.ticks(picture.at);
        let full = Arc::new(video_frame(ticks, (w, h), picture.fps, 0, &frame.bytes));
        self.send(full, |c| c.video.load(Ordering::Relaxed) && !c.preview.load(Ordering::Relaxed));
        if self.wanted(|c| c.video.load(Ordering::Relaxed) && c.preview.load(Ordering::Relaxed)) {
            let preview = Arc::new(video_frame(ticks, (w, h), picture.fps, PREVIEW_FLAG, &frame.bytes[..frame.preview]));
            self.send(preview, |c| c.video.load(Ordering::Relaxed) && c.preview.load(Ordering::Relaxed));
        }
    }

    fn sound(&mut self, sound: &Sound) {
        if sound.samples.is_empty() || !self.wanted(|w| w.audio.load(Ordering::Relaxed)) {
            return;
        }
        let ticks = self.ticks(sound.at);
        self.send(Arc::new(audio_frame(ticks, sound)), |c| c.audio.load(Ordering::Relaxed));
    }

    fn wants_sound(&self) -> bool {
        true
    }
}

impl Drop for Omt {
    fn drop(&mut self) {
        if let Some((daemon, name)) = self.mdns.take() {
            let _ = daemon.unregister(&name).map(|rx| rx.recv_timeout(Duration::from_secs(1)));
            let _ = daemon.shutdown();
        }
        self.stop.store(true, Ordering::Relaxed);
        // Wake the accept thread so it sees the stop.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.port)), Duration::from_millis(200));
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
        // Closing the queues ends each connection's writer.
        self.connections.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::compose::Canvas;

    /// A metadata frame from a receiver.
    fn send_command(s: &mut TcpStream, text: &str) {
        let mut f = Vec::new();
        header(&mut f, METADATA, 0, text.len());
        f.extend_from_slice(text.as_bytes());
        s.write_all(&f).unwrap();
    }

    fn picture(w: u32, h: u32) -> Picture {
        let bgra = (0..w * h).flat_map(|i| [(i % 256) as u8, 80, 160, 255]).collect();
        Picture { image: Arc::new(Canvas { width: w, height: h, bgra }), fps: 29.97, at: Instant::now() }
    }

    /// Send pictures until the receiver reads a frame.
    fn next_frame(omt: &mut Omt, rx: &mut TcpStream, p: &Picture) -> (u8, Vec<u8>, [u8; 16]) {
        rx.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            omt.picture(p);
            let mut header = [0u8; 16];
            if rx.read_exact(&mut header).is_ok() {
                rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let len = i32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
                let mut data = vec![0u8; len];
                rx.read_exact(&mut data).unwrap();
                return (header[1], data, header);
            }
            assert!(Instant::now() < deadline, "no frame arrived");
        }
    }

    #[test]
    fn a_receiver_gets_what_it_subscribes_to() {
        let mut omt = Omt::start_on(46400..=46500, false).unwrap();
        let mut video = TcpStream::connect(("127.0.0.1", omt.port())).unwrap();
        let mut audio = TcpStream::connect(("127.0.0.1", omt.port())).unwrap();
        // Nothing until asked.
        omt.picture(&picture(64, 32));
        video.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!(video.read(&mut [0u8; 1]).is_err(), "nothing sent before a subscribe");

        send_command(&mut video, SUBSCRIBE_METADATA);
        send_command(&mut video, SUBSCRIBE_VIDEO);
        send_command(&mut audio, &format!("{SUBSCRIBE_AUDIO}\0"));
        let p = picture(64, 32);
        let (kind, data, header) = next_frame(&mut omt, &mut video, &p);
        assert_eq!((kind, header[0]), (VIDEO, 1));
        let field = |i: usize| i32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        assert_eq!(&data[..4], b"VMX1");
        assert_eq!((field(4), field(8)), (64, 32));
        assert_eq!((field(12), field(16)), (30000, 1001), "29.97 fps");
        assert_eq!((field(24), field(28)), (0, 709), "not a preview; BT.709");
        // The VMX frame decodes to the picture.
        let back = vmx::tests::decode(&data[32..], 64, 32);
        assert_eq!(back.width, 64);

        // Sound on the audio connection only: float planes.
        let sound = Sound { at: Instant::now(), rate: 48000, samples: vec![0.25, -0.5, 0.25, -0.5] };
        omt.sound(&sound);
        audio.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (kind, data) = read_frame(&mut audio).unwrap();
        assert_eq!(kind, AUDIO);
        assert_eq!(&data[..4], b"FPA1");
        let f = |i: usize| f32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        assert_eq!((f(24), f(28), f(32), f(36)), (0.25, 0.25, -0.5, -0.5), "left plane, then right");

        // A preview receiver gets the DC part, flagged.
        send_command(&mut video, PREVIEW_ON);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (_, data, _) = next_frame(&mut omt, &mut video, &p);
            if i32::from_le_bytes(data[24..28].try_into().unwrap()) & PREVIEW_FLAG != 0 {
                assert!(data.len() < 32 + 300, "just the DC streams");
                break;
            }
            assert!(Instant::now() < deadline);
        }
    }

    #[test]
    fn names_and_frame_rates_are_as_receivers_expect() {
        assert!(source_name().ends_with(" (AirSplice Player)"));
        assert!(source_name().len() <= 63);
        assert_eq!(source_name(), source_name().to_uppercase().replace("(AIRSPLICE PLAYER)", "(AirSplice Player)"));
        assert_eq!(frame_rate(59.94), (60000, 1001));
        assert_eq!(frame_rate(25.0), (25, 1));
        assert_eq!(frame_rate(12.0), (12, 1));
    }
}
