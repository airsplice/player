//! Sending: listens for receivers, announces itself by DNS-SD, and sends
//! each picture (encoded once, to every receiver that asked for video) and
//! sound to the receivers that asked for it.
//!
//! A receiver opens two connections, one for video and one for sound, and
//! says what each wants with exact XML strings: video, audio, metadata, or
//! a preview (just the DC part of each VMX frame, flagged). Nothing is sent
//! on a connection until it asks. Each connection writes from its own
//! thread behind a short queue; one that falls behind loses pictures and
//! holds up nothing else.
//!
//! A picture that stays up is sent again every second, with the time it
//! is sent at. Apps hand over a picture only when it changes, and without
//! this a still would be silence: a receiver that joined during it would
//! have nothing to show, and one already there would take the sender for
//! gone (ours gives up after ten seconds of nothing).

use std::collections::HashMap;
use std::io::Write;
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};

use crate::wire::{self, ALPHA_FLAG, METADATA, PREVIEW_FLAG};
use crate::{SERVICE, vmx};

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

/// How long a picture stays up before it is sent again.
const REPEAT: Duration = Duration::from_secs(1);

/// The last picture sent, as it went: whole, and as a preview.
struct Still {
    full: Arc<Vec<u8>>,
    preview: Arc<Vec<u8>>,
    sent: Instant,
}

/// `frame` to every open connection that `wants` it.
fn deliver(connections: &Mutex<Vec<Connection>>, frame: &Arc<Vec<u8>>, wants: impl Fn(&Wants) -> bool) {
    let mut conns = connections.lock().unwrap();
    conns.retain(|c| !c.closed.load(Ordering::Relaxed));
    for c in conns.iter().filter(|c| wants(&c.wants)) {
        if let Err(TrySendError::Full(_)) = c.tx.try_send(frame.clone()) {
            log::debug!("OMT: a receiver is behind; dropped a frame");
        }
    }
}

fn whole(c: &Wants) -> bool {
    c.video.load(Ordering::Relaxed) && !c.preview.load(Ordering::Relaxed)
}

fn preview(c: &Wants) -> bool {
    c.video.load(Ordering::Relaxed) && c.preview.load(Ordering::Relaxed)
}

/// `frame` again, as if made at `ticks`.
fn restamped(frame: &[u8], ticks: i64) -> Arc<Vec<u8>> {
    let mut again = frame.to_vec();
    // After the header's version and kind.
    if let Some(stamp) = again.get_mut(2..10) {
        stamp.copy_from_slice(&ticks.to_le_bytes());
    }
    Arc::new(again)
}

/// Until `stop`: send the last picture again whenever it has been up for
/// `REPEAT` with nothing sent since.
fn repeat(connections: &Mutex<Vec<Connection>>, last: &Mutex<Option<Still>>, epoch: Instant, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        let due = {
            let mut last = last.lock().unwrap();
            match last.as_mut() {
                Some(still) if still.sent.elapsed() >= REPEAT => {
                    still.sent = Instant::now();
                    Some((still.full.clone(), still.preview.clone()))
                }
                _ => None,
            }
        };
        let Some((full, small)) = due else { continue };
        let ticks = (epoch.elapsed().as_nanos() / 100) as i64;
        for (frame, wants) in [(full, whole as fn(&Wants) -> bool), (small, preview)] {
            let wanted = connections.lock().unwrap().iter().any(|c| !c.closed.load(Ordering::Relaxed) && wants(&c.wants));
            if wanted {
                deliver(connections, &restamped(&frame, ticks), wants);
            }
        }
    }
}

/// A picture to send: BGRA, rows `stride` bytes apart, with its alpha when
/// `alpha`.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub bgra: &'a [u8],
    pub alpha: bool,
}

impl<'a> Image<'a> {
    /// Opaque, rows packed.
    pub fn opaque(width: usize, height: usize, bgra: &'a [u8]) -> Image<'a> {
        Image { width, height, stride: width * 4, bgra, alpha: false }
    }
}

pub struct Sender {
    connections: Arc<Mutex<Vec<Connection>>>,
    port: u16,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    /// The last picture sent, and the thread that sends it again.
    last: Arc<Mutex<Option<Still>>>,
    repeat: Option<JoinHandle<()>>,
    mdns: Option<(mdns_sd::ServiceDaemon, String)>,
    encoder: Option<vmx::Encoder>,
    epoch: Instant,
}

impl Sender {
    /// Listen on the first free port in `ports` as `name` (receivers list
    /// `HOSTNAME (name)`); announce it by DNS-SD when `announce`.
    pub fn start(name: &str, ports: std::ops::RangeInclusive<u16>, announce: bool) -> Result<Sender> {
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
                if let Some(c) = connect(stream, &conns) {
                    let mut list = conns.lock().unwrap();
                    list.retain(|c: &Connection| !c.closed.load(Ordering::Relaxed));
                    list.push(c);
                }
            }
        })?;
        let mdns = if announce {
            match register(name, port) {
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
        let (last, epoch) = (Arc::new(Mutex::new(None)), Instant::now());
        let (conns, still, stopping) = (connections.clone(), last.clone(), stop.clone());
        let repeat = std::thread::Builder::new().name("omt-repeat".into()).spawn(move || repeat(&conns, &still, epoch, &stopping))?;
        Ok(Sender { connections, port, stop, accept: Some(accept), last, repeat: Some(repeat), mdns, encoder: None, epoch })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// 100 ns ticks since the sender started.
    fn ticks(&self, at: Instant) -> i64 {
        (at.saturating_duration_since(self.epoch).as_nanos() / 100) as i64
    }

    fn send(&self, frame: Arc<Vec<u8>>, wants: impl Fn(&Wants) -> bool) {
        deliver(&self.connections, &frame, wants);
    }

    fn wanted(&self, wants: impl Fn(&Wants) -> bool) -> bool {
        self.connections.lock().unwrap().iter().any(|c| !c.closed.load(Ordering::Relaxed) && wants(&c.wants))
    }

    /// Whether any receiver wants video now, asked from any thread: no
    /// receiver, no need to make pictures to send.
    pub fn video_wanted(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let connections = self.connections.clone();
        move || connections.lock().unwrap().iter().any(|c| !c.closed.load(Ordering::Relaxed) && c.wants.video.load(Ordering::Relaxed))
    }

    /// Send `image`, shown at `at`. An odd width loses its last column.
    pub fn picture(&mut self, image: Image, fps: f64, at: Instant) {
        let Image { width, height, stride, bgra, alpha } = image;
        if !self.wanted(|w| w.video.load(Ordering::Relaxed)) {
            return;
        }
        let w = width & !1;
        if w < 16 || height < 16 || bgra.len() < stride * (height - 1) + width * 4 {
            return;
        }
        let packed;
        let bgra = if stride == w * 4 {
            &bgra[..w * 4 * height]
        } else {
            packed = (0..height).flat_map(|y| bgra[y * stride..y * stride + w * 4].iter().copied()).collect::<Vec<u8>>();
            &packed
        };
        let planes = vmx::planes_from_bgra_alpha(bgra, w, height, alpha);
        self.encode_and_send(planes.view(), fps, at);
    }

    /// Send a picture already in VMX's planes (BT.709 limited range,
    /// 4:2:2, with alpha if it has a fourth), shown at `at`: nothing is
    /// converted. The width must be even, and the picture at least 16 by
    /// 16; anything else is not sent.
    pub fn planes(&mut self, planes: vmx::View, fps: f64, at: Instant) {
        let vmx::View { width: w, height: h, y, cb, cr, a } = planes;
        let whole = y.len() >= w * h && cb.len() >= w / 2 * h && cr.len() >= w / 2 * h && a.is_none_or(|a| a.len() >= w * h);
        if !w.is_multiple_of(2) || w < 16 || h < 16 || !whole || !self.wanted(|w| w.video.load(Ordering::Relaxed)) {
            return;
        }
        self.encode_and_send(planes, fps, at);
    }

    fn encode_and_send(&mut self, planes: vmx::View, fps: f64, at: Instant) {
        let (w, height, alpha) = (planes.width, planes.height, planes.a.is_some());
        if self.encoder.as_ref().is_none_or(|e| e.size() != (w, height)) {
            self.encoder = Some(vmx::Encoder::new(w, height));
        }
        let frame = self.encoder.as_mut().unwrap().encode_view(planes);
        if frame.bytes.len() > vmx::MAX_FRAME {
            log::debug!("OMT: a {} byte frame is too large to send", frame.bytes.len());
            return;
        }
        let ticks = self.ticks(at);
        let flags = if alpha { ALPHA_FLAG } else { 0 };
        let full = Arc::new(wire::video_frame(ticks, (w, height), fps, flags, &frame.bytes));
        let small = Arc::new(wire::video_frame(ticks, (w, height), fps, flags | PREVIEW_FLAG, &frame.bytes[..frame.preview]));
        self.send(full.clone(), whole);
        self.send(small.clone(), preview);
        // Kept, to send again if nothing follows it.
        *self.last.lock().unwrap() = Some(Still { full, preview: small, sent: Instant::now() });
    }

    /// Send interleaved stereo at `rate`, its first sample heard at `at`.
    pub fn sound(&mut self, rate: u32, stereo: &[f32], at: Instant) {
        if stereo.len() < 2 || !self.wanted(|w| w.audio.load(Ordering::Relaxed)) {
            return;
        }
        let ticks = self.ticks(at);
        self.send(Arc::new(wire::audio_frame(ticks, rate, stereo)), |c| c.audio.load(Ordering::Relaxed));
    }
}

fn register(name: &str, port: u16) -> Result<(mdns_sd::ServiceDaemon, String)> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let host = format!("{}.local.", crate::host().to_lowercase());
    let info = mdns_sd::ServiceInfo::new(SERVICE, &crate::source_name(name), &host, "", port, None::<HashMap<String, String>>)?.enable_addr_auto();
    let full = info.get_fullname().to_string();
    daemon.register(info)?;
    Ok((daemon, full))
}

/// Start a connection's reader and writer.
fn connect(stream: TcpStream, list: &Arc<Mutex<Vec<Connection>>>) -> Option<Connection> {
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
    let (w, done, list) = (wants.clone(), closed.clone(), Arc::downgrade(list));
    std::thread::Builder::new()
        .name("omt-receive".into())
        .spawn(move || {
            let mut reader = stream;
            while let Some(f) = wire::read_frame(&mut reader) {
                if f.kind == METADATA {
                    command(&w, &f.data);
                }
            }
            done.store(true, Ordering::Relaxed);
            // The receiver has gone: let go of its queue now, not at the
            // next picture or connection, so its writer ends (and the
            // socket closes) even when nothing else is happening.
            let _ = reader.shutdown(std::net::Shutdown::Both);
            if let Some(list) = list.upgrade() {
                let gone: Vec<Connection> = {
                    let mut list = list.lock().unwrap_or_else(|e| e.into_inner());
                    let (gone, kept) = std::mem::take(&mut *list).into_iter().partition(|c| Arc::ptr_eq(&c.closed, &done));
                    *list = kept;
                    gone
                };
                drop(gone);
            }
        })
        .ok()?;
    Some(Connection { wants, tx, closed })
}

/// Act on a receiver's command (exact strings; any trailing NUL dropped).
fn command(wants: &Wants, data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    match text.trim_end_matches('\0') {
        wire::SUBSCRIBE_VIDEO => wants.video.store(true, Ordering::Relaxed),
        wire::SUBSCRIBE_AUDIO => wants.audio.store(true, Ordering::Relaxed),
        wire::SUBSCRIBE_METADATA => wants.metadata.store(true, Ordering::Relaxed),
        wire::PREVIEW_ON => wants.preview.store(true, Ordering::Relaxed),
        wire::PREVIEW_OFF => wants.preview.store(false, Ordering::Relaxed),
        // Tally and quality suggestions are not acted on.
        _ => {}
    }
}

impl Drop for Sender {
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
        if let Some(t) = self.repeat.take() {
            let _ = t.join();
        }
        // Closing the queues ends each connection's writer.
        self.connections.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn next_frame(sender: &mut Sender, rx: &mut TcpStream, bgra: &[u8]) -> wire::Frame {
        rx.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            sender.picture(Image::opaque(64, 32, bgra), 29.97, Instant::now());
            let mut first = [0u8; 1];
            if rx.peek(&mut first).is_ok_and(|n| n > 0) {
                rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                return wire::read_frame(rx).unwrap();
            }
            assert!(Instant::now() < deadline, "no frame arrived");
        }
    }

    #[test]
    fn a_receiver_gets_what_it_subscribes_to() {
        let mut sender = Sender::start("Test", 46530..=46630, false).unwrap();
        let mut video = TcpStream::connect(("127.0.0.1", sender.port())).unwrap();
        let mut audio = TcpStream::connect(("127.0.0.1", sender.port())).unwrap();
        let bgra = [10u8, 80, 160, 255].repeat(64 * 32);
        // Nothing until asked.
        sender.picture(Image::opaque(64, 32, &bgra), 30.0, Instant::now());
        video.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!(video.read(&mut [0u8; 1]).is_err(), "nothing sent before a subscribe");

        video.write_all(&wire::command(wire::SUBSCRIBE_METADATA)).unwrap();
        video.write_all(&wire::command(wire::SUBSCRIBE_VIDEO)).unwrap();
        audio.write_all(&wire::command(&format!("{}\0", wire::SUBSCRIBE_AUDIO))).unwrap();
        let f = next_frame(&mut sender, &mut video, &bgra);
        let v = wire::parse_video(&f).unwrap();
        assert_eq!((v.width, v.height, v.rate, v.flags, v.color_space), (64, 32, (30000, 1001), 0, 709));
        assert!(vmx::decode(v.vmx, 64, 32).is_some());

        // Sound on the audio connection only.
        sender.sound(48000, &[0.25, -0.5], Instant::now());
        audio.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (rate, stereo) = wire::parse_audio(&wire::read_frame(&mut audio).unwrap()).unwrap();
        assert_eq!((rate, stereo), (48000, vec![0.25, -0.5]));

        // A preview receiver gets the DC part, flagged.
        video.write_all(&wire::command(wire::PREVIEW_ON)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let f = next_frame(&mut sender, &mut video, &bgra);
            let v = wire::parse_video(&f).unwrap();
            if v.flags & PREVIEW_FLAG != 0 {
                assert!(v.vmx.len() < 300, "just the DC streams");
                break;
            }
            assert!(Instant::now() < deadline);
        }
    }

    #[test]
    fn receivers_that_leave_are_let_go() {
        let sender = Sender::start("Test", 46640..=46700, false).unwrap();
        for i in 0..20 {
            let mut rx = TcpStream::connect(("127.0.0.1", sender.port())).unwrap();
            if i % 2 == 0 {
                rx.write_all(&wire::command(wire::SUBSCRIBE_VIDEO)).unwrap();
            }
        }
        // No picture is sent and no one else connects: the sender must
        // notice by itself, so each one's queue and writer thread end.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sender.connections.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(sender.connections.lock().unwrap().len(), 0, "connections kept");
    }

    #[test]
    fn a_picture_that_stays_up_is_sent_again_and_to_a_receiver_that_joins_late() {
        let mut sender = Sender::start("Test", 46770..=46830, false).unwrap();
        let mut first = TcpStream::connect(("127.0.0.1", sender.port())).unwrap();
        first.write_all(&wire::command(wire::SUBSCRIBE_VIDEO)).unwrap();
        let bgra = [10u8, 80, 160, 255].repeat(64 * 32);
        let sent = next_frame(&mut sender, &mut first, &bgra);
        // Whatever else `next_frame` sent while it waited.
        first.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut sent = sent;
        while let Some(f) = wire::read_frame(&mut first) {
            sent = f;
        }

        // Nothing more is handed over. A second receiver joins.
        let mut late = TcpStream::connect(("127.0.0.1", sender.port())).unwrap();
        late.write_all(&wire::command(wire::SUBSCRIBE_VIDEO)).unwrap();
        for rx in [&mut first, &mut late] {
            rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let again = wire::read_frame(rx).expect("the still, again");
            assert_eq!(again.kind, wire::VIDEO);
            assert_eq!(again.data, sent.data, "the same picture");
            assert!(again.ticks > sent.ticks, "at the time it was sent again");
        }
        // And again, for as long as it stays up.
        let third = wire::read_frame(&mut first).expect("the still, a third time");
        assert_eq!(third.data, sent.data);
    }
}
