//! NDI®: video and sound over the network, through NDI's own runtime.
//!
//! The player ships nothing of NDI's. The NDI Runtime is installed by the
//! user (NDI Tools, or NDI's runtime installer) and loaded here when the
//! NDI output is switched on, as other open-source tools do. The few calls
//! used, and the structures they take, are declared below from NDI's
//! published API.
//!
//! NDI® is a registered trademark of Vizrt NDI AB. https://ndi.video

use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use libloading::{Library, Symbol};

use super::{NAME, Picture, Sink};
use crate::media::bus::Sound;

/// Where users get the runtime, for this platform.
pub const DOWNLOAD: &str = if cfg!(target_os = "windows") {
    "https://ndi.link/NDIRedistV6"
} else if cfg!(target_os = "macos") {
    "https://ndi.link/NDIRedistV6Apple"
} else {
    "https://ndi.video/tools/"
};

/// `NDIlib_send_create_t`.
#[repr(C)]
struct SendCreate {
    name: *const c_char,
    groups: *const c_char,
    clock_video: bool,
    clock_audio: bool,
}

/// `NDIlib_video_frame_v2_t`.
#[repr(C)]
struct VideoFrame {
    xres: i32,
    yres: i32,
    fourcc: u32,
    frame_rate_n: i32,
    frame_rate_d: i32,
    aspect: f32,
    frame_format: i32,
    timecode: i64,
    data: *const u8,
    line_stride: i32,
    metadata: *const c_char,
    timestamp: i64,
}

/// `NDIlib_audio_frame_v2_t`: 32-bit float planes.
#[repr(C)]
struct AudioFrame {
    sample_rate: i32,
    channels: i32,
    samples: i32,
    timecode: i64,
    data: *const f32,
    channel_stride: i32,
    metadata: *const c_char,
    timestamp: i64,
}

const BGRA: u32 = u32::from_le_bytes(*b"BGRA");
const PROGRESSIVE: i32 = 1;

type Initialize = unsafe extern "C" fn() -> bool;
type Create = unsafe extern "C" fn(*const SendCreate) -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);
type SendVideo = unsafe extern "C" fn(*mut c_void, *const VideoFrame);
type SendAudio = unsafe extern "C" fn(*mut c_void, *const AudioFrame);

/// The runtime's file names, newest first, and where NDI's installers put
/// it.
fn candidates() -> Vec<PathBuf> {
    let names: &[&str] = if cfg!(target_os = "windows") {
        &["Processing.NDI.Lib.x64.dll"]
    } else if cfg!(target_os = "macos") {
        &["libndi.dylib"]
    } else {
        &["libndi.so.6", "libndi.so.5"]
    };
    let mut paths = Vec::new();
    for var in ["NDI_RUNTIME_DIR_V6", "NDI_RUNTIME_DIR_V5"] {
        if let Some(dir) = std::env::var_os(var) {
            paths.extend(names.iter().map(|n| PathBuf::from(&dir).join(n)));
        }
    }
    if cfg!(target_os = "macos") {
        paths.push("/usr/local/lib/libndi.dylib".into());
        paths.push("/Library/NDI SDK for Apple/lib/macOS/libndi.dylib".into());
    }
    if cfg!(target_os = "linux") {
        for dir in ["/usr/local/lib", "/usr/lib"] {
            paths.extend(names.iter().map(|n| PathBuf::from(dir).join(n)));
        }
    }
    // Last, the system's own search path.
    paths.extend(names.iter().map(PathBuf::from));
    paths
}

fn load() -> Result<Library> {
    let mut found = None;
    for path in candidates() {
        // Loading runs the library's initialisers: only NDI's own runtime,
        // from the places above, is ever loaded.
        match unsafe { Library::new(&path) } {
            Ok(lib) => {
                log::info!("NDI: runtime from {}", path.display());
                return Ok(lib);
            }
            // There but not loadable (on Linux it needs Avahi's client
            // library): say why rather than that it is missing.
            Err(e) if path.is_absolute() && path.exists() => found = found.or(Some(e)),
            Err(_) => {}
        }
    }
    match found {
        Some(e) => bail!("The NDI Runtime could not load: {e}"),
        None => bail!("NDI Runtime not installed"),
    }
}

pub struct Ndi {
    // The instance is destroyed before the library is unloaded.
    sender: *mut c_void,
    destroy: Destroy,
    video: SendVideo,
    audio: SendAudio,
    _name: CString,
    planes: Vec<f32>,
    epoch: std::time::Instant,
    _lib: Library,
}

// The sender is used from one thread at a time (the output's own).
unsafe impl Send for Ndi {}

impl Ndi {
    /// Load the runtime and start a sender named after the player (NDI
    /// adds the computer's name).
    pub fn start() -> Result<Ndi> {
        let lib = load()?;
        unsafe {
            let initialize: Symbol<Initialize> = lib.get(b"NDIlib_initialize\0").context("not an NDI runtime")?;
            let create: Symbol<Create> = lib.get(b"NDIlib_send_create\0").context("not an NDI runtime")?;
            let destroy: Destroy = *lib.get::<Destroy>(b"NDIlib_send_destroy\0").context("not an NDI runtime")?;
            let video: SendVideo = *lib.get::<SendVideo>(b"NDIlib_send_send_video_v2\0").context("not an NDI runtime")?;
            let audio: SendAudio = *lib.get::<SendAudio>(b"NDIlib_send_send_audio_v2\0").context("not an NDI runtime")?;
            if !initialize() {
                bail!("NDI does not run on this processor");
            }
            let name = CString::new(NAME).unwrap();
            // Pictures and sound go out as they come; the mixer paces them.
            let settings = SendCreate { name: name.as_ptr(), groups: std::ptr::null(), clock_video: false, clock_audio: false };
            let sender = create(&settings);
            if sender.is_null() {
                bail!("NDI could not start a sender");
            }
            Ok(Ndi { sender, destroy, video, audio, _name: name, planes: Vec::new(), epoch: std::time::Instant::now(), _lib: lib })
        }
    }

    /// 100 ns ticks since the sender started, NDI's timecode units.
    fn ticks(&self, at: std::time::Instant) -> i64 {
        (at.saturating_duration_since(self.epoch).as_nanos() / 100) as i64
    }
}

impl Sink for Ndi {
    fn picture(&mut self, picture: &Picture) {
        let (w, h) = picture.image.size();
        let bgra = picture.image.bgra();
        if w == 0 || h == 0 || bgra.len() < w as usize * h as usize * 4 {
            return;
        }
        let (n, d) = airsplice_omt::wire::frame_rate(picture.fps);
        let frame = VideoFrame {
            xres: w as i32,
            yres: h as i32,
            fourcc: BGRA,
            frame_rate_n: n,
            frame_rate_d: d,
            aspect: w as f32 / h as f32,
            frame_format: PROGRESSIVE,
            timecode: self.ticks(picture.at),
            data: bgra.as_ptr(),
            line_stride: (w * 4) as i32,
            metadata: std::ptr::null(),
            timestamp: 0,
        };
        // Copies the picture before it returns.
        unsafe { (self.video)(self.sender, &frame) };
    }

    fn sound(&mut self, sound: &Sound) {
        let samples = sound.samples.len() / 2;
        if samples == 0 {
            return;
        }
        // Left plane, then right.
        self.planes.clear();
        self.planes.extend(sound.samples.iter().step_by(2));
        self.planes.extend(sound.samples.iter().skip(1).step_by(2));
        let frame = AudioFrame {
            sample_rate: sound.rate as i32,
            channels: 2,
            samples: samples as i32,
            timecode: self.ticks(sound.at),
            data: self.planes.as_ptr(),
            channel_stride: (samples * 4) as i32,
            metadata: std::ptr::null(),
            timestamp: 0,
        };
        unsafe { (self.audio)(self.sender, &frame) };
    }

    fn wants_sound(&self) -> bool {
        true
    }
}

impl Drop for Ndi {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.sender) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_structures_are_laid_out_as_ndi_declares_them() {
        // 64-bit layouts of NDI's structures.
        if std::mem::size_of::<usize>() == 8 {
            assert_eq!(std::mem::size_of::<SendCreate>(), 24);
            assert_eq!(std::mem::size_of::<VideoFrame>(), 72);
            assert_eq!(std::mem::offset_of!(VideoFrame, timecode), 32);
            assert_eq!(std::mem::offset_of!(VideoFrame, data), 40);
            assert_eq!(std::mem::offset_of!(VideoFrame, metadata), 56);
            assert_eq!(std::mem::size_of::<AudioFrame>(), 56);
            assert_eq!(std::mem::offset_of!(AudioFrame, data), 24);
        }
        assert_eq!(BGRA, 0x4152_4742);
    }

    #[test]
    fn without_the_runtime_it_says_so() {
        // Only meaningful where NDI is not installed (CI, most machines).
        if candidates().iter().any(|p| p.is_absolute() && p.exists()) {
            return;
        }
        let err = Ndi::start().err().map(|e| e.to_string());
        if let Some(e) = err {
            assert_eq!(e, "NDI Runtime not installed");
        }
    }
}
