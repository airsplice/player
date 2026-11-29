//! Receiving: two connections to a sender, one asking for video and one
//! for sound (as OMT receivers do), each reconnecting once a second if it
//! drops. Pictures are decoded from VMX to BGRA on the video connection's
//! thread; what arrives goes to the callback.

use std::net::{SocketAddr, TcpStream};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::wire::{self, AUDIO, VIDEO};
use crate::vmx;

/// What arrives from a sender.
#[derive(Debug)]
pub enum Received {
    /// A picture, BGRA rows packed, and the sender's timestamp (100 ns).
    Picture { width: usize, height: usize, bgra: Vec<u8>, rate: (i32, i32), ticks: i64 },
    /// Interleaved stereo at `rate`, and its timestamp.
    Sound { rate: u32, stereo: Vec<f32>, ticks: i64 },
    /// Connected (true) or lost (false).
    Connected(bool),
}

pub struct Receiver {
    stop: Arc<AtomicBool>,
    /// The open connections, shut down to wake their readers when stopping.
    streams: Arc<Mutex<Vec<TcpStream>>>,
    threads: Vec<JoinHandle<()>>,
}

impl Receiver {
    /// Connect to the sender at `addrs` (the first that answers) and pass
    /// what arrives to `on`, from the receiver's threads. With `sound`, a
    /// second connection takes its sound.
    pub fn connect(addrs: Vec<SocketAddr>, sound: bool, on: impl Fn(Received) + Send + Sync + 'static) -> Receiver {
        let stop = Arc::new(AtomicBool::new(false));
        let streams = Arc::new(Mutex::new(Vec::new()));
        let on = Arc::new(on);
        let mut threads = Vec::new();
        let mut channels = vec![(VIDEO, vec![wire::SUBSCRIBE_METADATA, wire::SUBSCRIBE_VIDEO])];
        if sound {
            channels.push((AUDIO, vec![wire::SUBSCRIBE_AUDIO]));
        }
        for (kind, commands) in channels {
            let (stop, streams, on, addrs) = (stop.clone(), streams.clone(), on.clone(), addrs.clone());
            threads.push(
                std::thread::Builder::new()
                    .name(if kind == VIDEO { "omt-video" } else { "omt-audio" }.into())
                    .spawn(move || run(kind, &commands, &addrs, &stop, &streams, &*on))
                    .expect("starting an OMT receiver thread"),
            );
        }
        Receiver { stop, streams, threads }
    }
}

fn run(kind: u8, commands: &[&str], addrs: &[SocketAddr], stop: &AtomicBool, streams: &Mutex<Vec<TcpStream>>, on: &(dyn Fn(Received) + Send + Sync)) {
    while !stop.load(Ordering::Relaxed) {
        let stream = addrs.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(2)).ok());
        if let Some(mut stream) = stream {
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            if let Ok(s) = stream.try_clone() {
                streams.lock().unwrap().push(s);
            }
            if commands.iter().all(|c| stream.write_all(&wire::command(c)).is_ok()) {
                if kind == VIDEO {
                    on(Received::Connected(true));
                }
                read(&mut stream, stop, on);
                if kind == VIDEO {
                    on(Received::Connected(false));
                }
            }
        }
        // Once a second at most, as OMT receivers do.
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn read(stream: &mut TcpStream, stop: &AtomicBool, on: &(dyn Fn(Received) + Send + Sync)) {
    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = wire::read_frame(stream) else { return };
        match frame.kind {
            VIDEO => {
                let Some(v) = wire::parse_video(&frame) else { continue };
                if v.flags & wire::PREVIEW_FLAG != 0 {
                    continue;
                }
                match vmx::decode(v.vmx, v.width, v.height) {
                    Some(planes) => on(Received::Picture { width: v.width, height: v.height, bgra: vmx::bgra_from_planes(&planes), rate: v.rate, ticks: frame.ticks }),
                    None => log::debug!("OMT: a {}x{} frame did not decode", v.width, v.height),
                }
            }
            AUDIO => {
                if let Some((rate, stereo)) = wire::parse_audio(&frame) {
                    on(Received::Sound { rate, stereo, ticks: frame.ticks });
                }
            }
            _ => {}
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for s in self.streams.lock().unwrap().drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Sender;
    use std::sync::mpsc::channel;
    use std::time::Instant;

    #[test]
    fn a_receiver_gets_pictures_and_sound_from_a_sender() {
        let mut sender = Sender::start("Test", 46420..=46520, false).unwrap();
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let addr = SocketAddr::from(([127, 0, 0, 1], sender.port()));
        let _receiver = Receiver::connect(vec![addr], true, move |r| drop(tx.lock().unwrap().send(r)));
        let (w, h) = (64usize, 32usize);
        // Red: BGRA 0, 0, 255.
        let bgra = [0u8, 0, 255, 255].repeat(w * h);
        let (mut picture, mut sound) = (None, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while (picture.is_none() || sound.is_none()) && Instant::now() < deadline {
            sender.picture(w, h, w * 4, &bgra, 30.0, Instant::now());
            sender.sound(48000, &[0.25, -0.5, 0.25, -0.5], Instant::now());
            while let Ok(r) = rx.recv_timeout(Duration::from_millis(20)) {
                match r {
                    Received::Picture { width, height, bgra, rate, .. } => picture = Some((width, height, bgra[..4].to_vec(), rate)),
                    Received::Sound { rate, stereo, .. } => sound = Some((rate, stereo)),
                    Received::Connected(_) => {}
                }
            }
        }
        let (width, height, px, rate) = picture.expect("a picture");
        assert_eq!((width, height, rate), (64, 32, (30, 1)));
        assert!(px[2] > 240 && px[0] < 20 && px[1] < 20, "red, as sent: {px:?}");
        assert_eq!(sound.expect("sound"), (48000, vec![0.25, -0.5, 0.25, -0.5]));
    }
}
