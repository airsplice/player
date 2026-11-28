//! MIDI input from every port the OS has, for MIDI Show Control: CoreMIDI
//! on macOS, the ALSA sequencer on Linux, WinMM on Windows. Ports plugged
//! in later (or a network MIDI session started) are picked up by
//! [`Inputs::refresh`]. Only SysEx is passed on, one whole message at a
//! time, put back together per port.

use std::sync::Arc;
use std::time::Duration;

use super::msc::Assembler;

/// Called with each SysEx message from any port, on a MIDI thread.
pub type Handler = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The name the player shows other MIDI software.
const CLIENT_NAME: &str = "AirSplice Player";

/// Listening on every MIDI input.
pub struct Inputs(imp::Inputs);

impl Inputs {
    pub fn new(on_sysex: Handler) -> Result<Self, String> {
        imp::Inputs::new(on_sysex).map(Self)
    }

    /// Connect the ports that have appeared, let go of those that have
    /// gone; the names of those connected, sorted.
    pub fn refresh(&mut self) -> Vec<String> {
        let mut names = self.0.refresh();
        names.sort();
        names
    }

    /// Wait up to `time`, receiving meanwhile.
    pub fn wait(&mut self, time: Duration) {
        self.0.wait(time)
    }

    /// Let go of every input, until the next refresh.
    pub fn close(&mut self) {
        self.0.close()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashMap;
    use std::time::Duration;

    use coremidi::{Client, InputPort, PacketList, Sources};
    use core_foundation_sys::runloop::{CFRunLoopRunInMode, kCFRunLoopDefaultMode};

    use super::{Assembler, CLIENT_NAME, Handler};

    pub struct Inputs {
        client: Client,
        /// By source id: its name and the port listening to it. A port
        /// each, so each source's SysEx is put back together on its own.
        ports: HashMap<u32, (String, InputPort)>,
        on: Handler,
    }

    impl Inputs {
        pub fn new(on: Handler) -> Result<Self, String> {
            let client = Client::new(CLIENT_NAME).map_err(|s| format!("CoreMIDI error {s}"))?;
            Ok(Self { client, ports: HashMap::new(), on })
        }

        pub fn refresh(&mut self) -> Vec<String> {
            let now: Vec<_> = Sources.into_iter().filter_map(|s| Some((s.unique_id()?, s))).collect();
            self.ports.retain(|id, _| now.iter().any(|(i, _)| i == id));
            for (id, source) in now {
                if self.ports.contains_key(&id) {
                    continue;
                }
                let name = source.display_name().unwrap_or_else(|| "MIDI input".into());
                let on = self.on.clone();
                let mut sysex = Assembler::default();
                let port = self.client.input_port(&name, move |packets: &PacketList| {
                    for packet in packets.iter() {
                        for m in sysex.push(packet.data()) {
                            on(&m);
                        }
                    }
                });
                match port.and_then(|p| p.connect_source(&source).map(|_| p)) {
                    Ok(port) => {
                        self.ports.insert(id, (name, port));
                    }
                    Err(s) => log::warn!("MIDI input {name}: CoreMIDI error {s}"),
                }
            }
            self.ports.values().map(|(name, _)| name.clone()).collect()
        }

        pub fn close(&mut self) {
            self.ports.clear();
        }

        pub fn wait(&mut self, time: Duration) {
            // CoreMIDI updates its list of sources through this thread's
            // run loop.
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, time.as_secs_f64(), 0) };
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::time::{Duration, Instant};

    use alsa::seq::{Addr, ClientIter, EventType, PortCap, PortIter, PortSubscribe, PortType, Seq};
    use alsa::{Direction, PollDescriptors};

    use super::{Assembler, CLIENT_NAME, Handler};

    pub struct Inputs {
        seq: Seq,
        /// Our port, that every input is connected to.
        port: i32,
        /// The inputs connected, by address, and their names.
        connected: HashMap<Addr, String>,
        sysex: HashMap<Addr, Assembler>,
        on: Handler,
    }

    fn error(e: alsa::Error) -> String {
        format!("ALSA sequencer: {e}")
    }

    impl Inputs {
        pub fn new(on: Handler) -> Result<Self, String> {
            let seq = Seq::open(None, Some(Direction::Capture), true).map_err(error)?;
            let name = CString::new(CLIENT_NAME).unwrap_or_default();
            seq.set_client_name(&name).map_err(error)?;
            let port = seq
                .create_simple_port(c"MIDI Show Control", PortCap::WRITE | PortCap::SUBS_WRITE, PortType::MIDI_GENERIC | PortType::APPLICATION)
                .map_err(error)?;
            Ok(Self { seq, port, connected: HashMap::new(), sysex: HashMap::new(), on })
        }

        pub fn refresh(&mut self) -> Vec<String> {
            let Ok(me) = self.seq.client_id() else { return Vec::new() };
            let mut now = Vec::new();
            for client in ClientIter::new(&self.seq) {
                // Not the system's ports (timer, announcements), not ours.
                let id = client.get_client();
                if id == 0 || id == me {
                    continue;
                }
                for port in PortIter::new(&self.seq, id) {
                    let caps = port.get_capability();
                    if caps.contains(PortCap::READ | PortCap::SUBS_READ) && !caps.contains(PortCap::NO_EXPORT) {
                        now.push((port.addr(), port.get_name().unwrap_or("MIDI input").to_string()));
                    }
                }
            }
            // ALSA drops a subscription itself when its port goes.
            self.connected.retain(|addr, _| now.iter().any(|(a, _)| a == addr));
            self.sysex.retain(|addr, _| now.iter().any(|(a, _)| a == addr));
            for (addr, name) in now {
                if self.connected.contains_key(&addr) {
                    continue;
                }
                let subscribe = PortSubscribe::empty().and_then(|s| {
                    s.set_sender(addr);
                    s.set_dest(Addr { client: me, port: self.port });
                    self.seq.subscribe_port(&s)
                });
                match subscribe {
                    Ok(()) => {
                        self.connected.insert(addr, name);
                    }
                    Err(e) => log::warn!("MIDI input {name}: {}", error(e)),
                }
            }
            self.connected.values().cloned().collect()
        }

        pub fn close(&mut self) {
            if let Ok(me) = self.seq.client_id() {
                for addr in self.connected.keys() {
                    let _ = self.seq.unsubscribe_port(*addr, Addr { client: me, port: self.port });
                }
            }
            self.connected.clear();
            self.sysex.clear();
        }

        pub fn wait(&mut self, time: Duration) {
            let until = Instant::now() + time;
            loop {
                let mut input = self.seq.input();
                while let Ok(event) = input.event_input() {
                    if event.get_type() == EventType::Sysex
                        && let Some(data) = event.get_ext()
                    {
                        for m in self.sysex.entry(event.get_source()).or_default().push(data) {
                            (self.on)(&m);
                        }
                    }
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                match (&self.seq, Some(Direction::Capture)).get() {
                    Ok(mut fds) => {
                        let _ = alsa::poll::poll(&mut fds, left.as_millis().max(1) as i32);
                    }
                    Err(_) => std::thread::sleep(left),
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Media::Audio::{
        CALLBACK_FUNCTION, HMIDIIN, MIDIHDR, MIDIINCAPSW, midiInAddBuffer, midiInClose, midiInGetDevCapsW, midiInGetNumDevs, midiInOpen,
        midiInPrepareHeader, midiInReset, midiInStart, midiInStop, midiInUnprepareHeader,
    };
    use windows_sys::Win32::Media::{MM_MIM_LONGDATA, MMSYSERR_NOERROR};

    use super::{Assembler, Handler};

    /// SysEx buffers handed to the driver per device, and their size.
    const BUFFERS: usize = 4;
    const BUFFER_SIZE: usize = 1024;

    struct Shared {
        on: Handler,
        sysex: Mutex<Assembler>,
        /// While closing, buffers coming back are not handed out again.
        closing: AtomicBool,
    }

    struct Device {
        handle: HMIDIIN,
        headers: Vec<Box<MIDIHDR>>,
        _buffers: Vec<Vec<u8>>,
        shared: Box<Shared>,
    }

    impl Drop for Device {
        fn drop(&mut self) {
            self.shared.closing.store(true, Ordering::SeqCst);
            unsafe {
                midiInStop(self.handle);
                // Hands every buffer back.
                midiInReset(self.handle);
                for h in &mut self.headers {
                    midiInUnprepareHeader(self.handle, &mut **h, size_of::<MIDIHDR>() as u32);
                }
                midiInClose(self.handle);
            }
        }
    }

    extern "system" fn callback(handle: HMIDIIN, msg: u32, instance: usize, param1: usize, _: usize) {
        if msg != MM_MIM_LONGDATA {
            return;
        }
        let shared = unsafe { &*(instance as *const Shared) };
        let header = param1 as *mut MIDIHDR;
        let (data, recorded) = unsafe { ((*header).lpData, (*header).dwBytesRecorded as usize) };
        if recorded > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(data, recorded) };
            let done = shared.sysex.lock().map(|mut a| a.push(bytes)).unwrap_or_default();
            for m in done {
                (shared.on)(&m);
            }
        }
        if !shared.closing.load(Ordering::SeqCst) {
            unsafe { midiInAddBuffer(handle, header, size_of::<MIDIHDR>() as u32) };
        }
    }

    fn open(index: u32, on: &Handler) -> Option<Device> {
        let shared = Box::new(Shared { on: on.clone(), sysex: Mutex::new(Assembler::default()), closing: AtomicBool::new(false) });
        let mut handle: HMIDIIN = std::ptr::null_mut();
        let instance = &*shared as *const Shared as usize;
        if unsafe { midiInOpen(&mut handle, index, callback as usize, instance, CALLBACK_FUNCTION) } != MMSYSERR_NOERROR {
            return None;
        }
        let mut device = Device { handle, headers: Vec::new(), _buffers: Vec::new(), shared };
        for _ in 0..BUFFERS {
            let mut buffer = vec![0u8; BUFFER_SIZE];
            let mut header = Box::new(MIDIHDR { lpData: buffer.as_mut_ptr(), dwBufferLength: BUFFER_SIZE as u32, ..Default::default() });
            unsafe {
                midiInPrepareHeader(handle, &mut *header, size_of::<MIDIHDR>() as u32);
                midiInAddBuffer(handle, &mut *header, size_of::<MIDIHDR>() as u32);
            }
            device.headers.push(header);
            device._buffers.push(buffer);
        }
        (unsafe { midiInStart(handle) } == MMSYSERR_NOERROR).then_some(device)
    }

    fn name(index: u32) -> Option<String> {
        let mut caps = MIDIINCAPSW::default();
        if unsafe { midiInGetDevCapsW(index as usize, &mut caps, size_of::<MIDIINCAPSW>() as u32) } != MMSYSERR_NOERROR {
            return None;
        }
        let name = caps.szPname;
        let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        Some(String::from_utf16_lossy(&name[..len]))
    }

    pub struct Inputs {
        /// By name: devices are numbered afresh when one is plugged in.
        devices: HashMap<String, Device>,
        on: Handler,
    }

    // The handles are only used from the thread that owns this.
    unsafe impl Send for Inputs {}

    impl Inputs {
        pub fn new(on: Handler) -> Result<Self, String> {
            Ok(Self { devices: HashMap::new(), on })
        }

        pub fn refresh(&mut self) -> Vec<String> {
            let now: Vec<(u32, String)> = (0..unsafe { midiInGetNumDevs() }).filter_map(|i| Some((i, name(i)?))).collect();
            self.devices.retain(|n, _| now.iter().any(|(_, m)| m == n));
            for (index, name) in now {
                if !self.devices.contains_key(&name) {
                    match open(index, &self.on) {
                        Some(device) => {
                            self.devices.insert(name, device);
                        }
                        None => log::warn!("MIDI input {name}: could not be opened"),
                    }
                }
            }
            self.devices.keys().cloned().collect()
        }

        pub fn close(&mut self) {
            self.devices.clear();
        }

        pub fn wait(&mut self, time: Duration) {
            std::thread::sleep(time);
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod imp {
    use std::time::Duration;

    use super::Handler;

    pub struct Inputs;

    impl Inputs {
        pub fn new(_: Handler) -> Result<Self, String> {
            Err("MIDI is not supported on this system".into())
        }

        pub fn refresh(&mut self) -> Vec<String> {
            Vec::new()
        }

        pub fn close(&mut self) {}

        pub fn wait(&mut self, time: Duration) {
            std::thread::sleep(time);
        }
    }
}
