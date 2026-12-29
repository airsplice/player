//! Remembers the playlist, position, volume and layout between launches.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use airsplice_file::store::{Loaded, Store};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub playlist: Vec<PathBuf>,
    /// Each playlist entry's own dissolve length in seconds (0 cuts),
    /// from a playlist file; `None` follows the setting. Missing or short
    /// in sessions saved before entries had one.
    pub entry_dissolve: Vec<Option<f32>>,
    /// The playlist file last opened or saved, offered when saving again.
    pub playlist_file: Option<PathBuf>,
    /// The playlist's name, which its outputs share under.
    pub playlist_name: Option<String>,
    pub current: Option<usize>,
    pub position: f64,
    pub volume: f32,
    pub muted: bool,
    pub repeat: String,
    pub sidebar_open: bool,
    pub info_open: bool,
    /// Open tabs, left to right. Empty in sessions saved before tabs
    /// existed; `current` and `position` then describe the one file open.
    pub tabs: Vec<TabState>,
    pub active_tab: Option<usize>,
    /// Folders added to the playlist; files added to them later join it.
    pub folders: Vec<PathBuf>,
    /// Files inside those folders that the user removed from the playlist,
    /// so a rescan does not bring them back. Sorted.
    pub removed_from_folders: Vec<PathBuf>,
    /// Stable ids of the output displays; the picture goes full screen on
    /// each one whenever it is connected.
    pub output_displays: Vec<String>,
    /// The outputs' on/off switch. On by default, so choosing a display
    /// in the settings shows the picture there straight away.
    pub outputs_on: bool,
    /// Stable id of the audio output device; `None` follows the system's
    /// default output.
    pub audio_output: Option<String>,
    /// Upscale video on the GPU to the size it is shown at.
    pub upscaling: bool,
    /// Seconds a still image shows before the playlist moves on; 0 keeps
    /// it up until skipped.
    pub still_seconds: u32,
    /// Dissolve from one playlist entry into the next, over
    /// `dissolve_seconds`.
    pub dissolve: bool,
    pub dissolve_seconds: f32,
    /// Move on to the next playlist entry when one ends.
    pub autoplay: bool,
    /// Folders collapsed in the playlist.
    pub collapsed_folders: Vec<PathBuf>,
    /// The playlist pane's width, in logical pixels.
    pub sidebar_width: f32,
    /// Remote control listeners and the DMX patch.
    pub remote: RemoteSession,
    /// Video sent to other apps and over the network.
    pub sharing: SharingSession,
}

/// The outputs to other apps and the network (see `crate::output`), and
/// the size their picture is composed at. Off until switched on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharingSession {
    pub syphon: bool,
    pub spout: bool,
    pub omt: bool,
    pub width: u32,
    pub height: u32,
}

impl Default for SharingSession {
    fn default() -> Self {
        Self { syphon: false, spout: false, omt: false, width: 1920, height: 1080 }
    }
}

/// The remote control settings. Off until switched on: they open network
/// ports (and MIDI inputs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteSession {
    pub osc: bool,
    pub osc_port: u16,
    pub dmx: bool,
    /// "artnet" or "sacn".
    pub dmx_protocol: String,
    /// In the protocol's own numbering (Art-Net from 0, sACN from 1).
    pub dmx_universe: u16,
    /// The first channel, from 1.
    pub dmx_address: u16,
    /// Clip select on two channels (16 bit) rather than one.
    pub dmx_wide_clip: bool,
    pub dmx_control: bool,
    pub dmx_intensity: bool,
    pub dmx_volume: bool,
    pub msc: bool,
    /// MIDI Show Control device ID, 0 to 111.
    pub msc_device: u8,
    /// Every command format, or only video ones.
    pub msc_any_format: bool,
}

impl Default for RemoteSession {
    fn default() -> Self {
        Self {
            osc: false,
            osc_port: 8000,
            dmx: false,
            dmx_protocol: "artnet".into(),
            dmx_universe: 0,
            dmx_address: 1,
            dmx_wide_clip: false,
            dmx_control: true,
            dmx_intensity: false,
            dmx_volume: false,
            msc: false,
            msc_device: 1,
            msc_any_format: true,
        }
    }
}

/// One open tab: its file and where it was left.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    pub path: PathBuf,
    pub position: f64,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            playlist: Vec::new(),
            entry_dissolve: Vec::new(),
            playlist_file: None,
            playlist_name: None,
            current: None,
            position: 0.0,
            volume: 0.8,
            muted: false,
            repeat: "off".into(),
            sidebar_open: true,
            info_open: false,
            tabs: Vec::new(),
            active_tab: None,
            folders: Vec::new(),
            removed_from_folders: Vec::new(),
            output_displays: Vec::new(),
            outputs_on: true,
            audio_output: None,
            upscaling: false,
            still_seconds: 10,
            dissolve: false,
            dissolve_seconds: 1.0,
            autoplay: true,
            collapsed_folders: Vec::new(),
            sidebar_width: 240.0,
            remote: RemoteSession::default(),
            sharing: SharingSession::default(),
        }
    }
}

impl Session {
    /// Put right what a session read from disk may have wrong: lengths
    /// and positions that are not numbers, a volume out of range, tabs
    /// whose files are gone (`active_tab` follows its file, or falls to
    /// the first tab).
    ///
    /// Playlist entries, followed folders and the files removed from them
    /// are kept whether or not they are there now. A drive that is not
    /// plugged in yet at launch would otherwise cost the show its entries
    /// for good, the next time the session is saved. An entry whose file
    /// is missing says so when it is played, and a followed folder that is
    /// missing is left alone by rescans until it is back.
    pub fn tidied(mut self) -> Self {
        let active_path = self.active_tab.and_then(|i| self.tabs.get(i)).map(|t| t.path.clone());
        self.tabs.retain(|t| t.path.exists());
        for t in &mut self.tabs {
            if !t.position.is_finite() || t.position < 0.0 {
                t.position = 0.0;
            }
        }
        self.active_tab = active_path.and_then(|a| self.tabs.iter().position(|t| t.path == a));
        if self.active_tab.is_none() && !self.tabs.is_empty() {
            self.active_tab = Some(0);
        }
        self.entry_dissolve.resize(self.playlist.len(), None);
        for d in self.entry_dissolve.iter_mut() {
            *d = d.filter(|s| s.is_finite() && *s >= 0.0);
        }
        self.current = self.current.filter(|c| *c < self.playlist.len());
        if self.current.is_none() {
            self.position = 0.0;
        }
        self.volume = self.volume.clamp(0.0, 1.0);
        if !self.position.is_finite() || self.position < 0.0 {
            self.position = 0.0;
        }
        self
    }

    /// How many playlist entries have no file now, for a notice at launch.
    pub fn missing_entries(&self) -> usize {
        self.playlist.iter().filter(|p| !p.exists()).count()
    }
}

/// The version of the session file this build writes. A file without one
/// (every build before files had versions) is version 1.
const SESSION_VERSION: u64 = 1;

/// Where the session lives on disk. Clones share the one store, so a file
/// that could not be moved aside is not written over by any of them.
#[derive(Clone, Debug)]
pub struct SessionStore {
    store: Arc<Store>,
}

impl SessionStore {
    pub fn new(path: PathBuf) -> Self {
        Self { store: Arc::new(Store::new(path, SESSION_VERSION)) }
    }

    /// `<config dir>/airsplice-player/session.json` (e.g. `~/Library/Application
    /// Support` on macOS, `~/.config` on Linux, `%APPDATA%` on Windows).
    pub fn default_location() -> Option<Self> {
        Some(Self::in_config_dir(&airsplice_file::store::config_dir(dirs::config_dir())?))
    }

    /// The session file under `config`. A session saved under the player's
    /// former name (`media-play`) is copied over the first time, so renaming
    /// the app does not lose the user's playlist. The old file is left alone.
    fn in_config_dir(config: &Path) -> Self {
        let store = Self::new(config.join("airsplice-player").join("session.json"));
        let legacy = config.join("media-play").join("session.json");
        if !store.path().exists() && legacy.is_file() {
            let copied = store.path().parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(&legacy, store.path()));
            if let Err(e) = copied {
                log::warn!("could not copy session from {}: {e}", legacy.display());
            }
        }
        store
    }

    pub fn path(&self) -> &Path {
        self.store.path()
    }

    /// The session, and what to tell the operator if the file was there
    /// and was not used. A missing file is a fresh start. One that cannot
    /// be read, or that a newer version of the player wrote, is set aside
    /// under another name rather than taken as empty and written over at
    /// the next save: launch goes on from the defaults, and the sentence
    /// says where the file is now.
    pub fn load(&self) -> (Session, Option<String>) {
        match self.store.load::<Session>() {
            Loaded::Read(session) => (session.tidied(), None),
            Loaded::Missing => (Session::default(), None),
            Loaded::SetAside(aside) => {
                let notice = aside.notice("The session kept from last time");
                log::warn!("{notice}");
                (Session::default(), Some(notice))
            }
        }
    }

    /// Written whole or not at all: a crash mid-write never leaves a
    /// truncated file.
    pub fn save(&self, session: &Session) -> Result<()> {
        self.store.save(session).with_context(|| format!("writing {}", self.path().display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("airsplice-player-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_and_creates_its_directory() {
        let dir = temp_dir("roundtrip");
        let store = SessionStore::new(dir.join("nested").join("session.json"));
        let track = dir.join("a.mp3");
        std::fs::write(&track, b"x").unwrap();
        let session = Session {
            playlist: vec![track.clone()],
            entry_dissolve: vec![Some(2.5)],
            playlist_file: Some(dir.join("show.airsplice")),
            playlist_name: Some("Stage Left".into()),
            current: Some(0),
            position: 12.5,
            volume: 0.3,
            muted: true,
            repeat: "all".into(),
            sidebar_open: false,
            info_open: true,
            tabs: vec![TabState { path: track.clone(), position: 12.5 }],
            active_tab: Some(0),
            folders: vec![dir.clone()],
            removed_from_folders: vec![track],
            output_displays: vec!["6f1c-display".into(), "a07e-display".into()],
            outputs_on: false,
            audio_output: Some("coreaudio:BuiltInSpeakerDevice".into()),
            upscaling: true,
            still_seconds: 45,
            dissolve: true,
            dissolve_seconds: 2.5,
            autoplay: false,
            collapsed_folders: vec![dir.clone()],
            sidebar_width: 320.0,
            remote: RemoteSession {
                osc: true,
                osc_port: 9000,
                dmx: true,
                dmx_protocol: "sacn".into(),
                dmx_universe: 3,
                dmx_address: 101,
                dmx_wide_clip: true,
                dmx_control: false,
                dmx_intensity: true,
                dmx_volume: true,
                msc: true,
                msc_device: 12,
                msc_any_format: false,
            },
            sharing: SharingSession { syphon: true, spout: false, omt: true, width: 1280, height: 720 },
        };
        store.save(&session).unwrap();
        assert_eq!(store.load(), (session, None));
        let kept: Vec<_> = std::fs::read_dir(dir.join("nested")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(kept, ["session.json"], "no temporary file is left");
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.starts_with("{\n  \"version\": 1,\n  \"playlist\""), "the file names its version: {text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn entries_whose_files_are_missing_are_kept_through_a_load_and_a_save() {
        let dir = temp_dir("missing");
        let store = SessionStore::new(dir.join("session.json"));
        // `gone.mp3` and the folder are on a drive that is not plugged in.
        let (a, b, c) = (dir.join("a.mp3"), dir.join("drive").join("gone.mp3"), dir.join("c.mp3"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&c, b"x").unwrap();
        let session = Session {
            playlist: vec![a.clone(), b.clone(), c.clone()],
            entry_dissolve: vec![None, Some(1.0), Some(f32::NAN)],
            current: Some(2),
            position: 40.0,
            folders: vec![dir.join("drive")],
            removed_from_folders: vec![dir.join("drive").join("out.mp3")],
            ..Default::default()
        };
        store.save(&session).unwrap();
        let (s, _) = store.load();
        assert_eq!(s.playlist, vec![a.clone(), b.clone(), c.clone()], "the missing entry keeps its place");
        assert_eq!(s.entry_dissolve, vec![None, Some(1.0), None], "with its length; a bad length is dropped");
        assert_eq!((s.current, s.position), (Some(2), 40.0));
        assert_eq!((s.folders.clone(), s.removed_from_folders.clone()), (session.folders.clone(), session.removed_from_folders.clone()));
        assert_eq!(s.missing_entries(), 1);
        // Saved again as autosave would, nothing is lost.
        store.save(&s).unwrap();
        assert_eq!(store.load().0.playlist, vec![a.clone(), b, c]);

        let s = Session { playlist: vec![a], current: Some(4), position: 40.0, ..Default::default() }.tidied();
        assert_eq!((s.current, s.position), (None, 0.0), "a current entry that is not in the playlist");
        assert_eq!(s.entry_dissolve, vec![None], "an older session without lengths");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_under_the_former_name_is_carried_over_once() {
        let config = temp_dir("legacy");
        let legacy = config.join("media-play").join("session.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, br#"{"volume": 0.25}"#).unwrap();

        let store = SessionStore::in_config_dir(&config);
        assert_eq!(store.path(), config.join("airsplice-player").join("session.json"));
        assert_eq!(store.load().0.volume, 0.25, "copied from the old location");
        assert!(legacy.exists(), "the old file is left in place");

        // Once the new file exists it wins, even if the old one changes.
        store.save(&Session { volume: 0.5, ..Default::default() }).unwrap();
        std::fs::write(&legacy, br#"{"volume": 0.75}"#).unwrap();
        assert_eq!(SessionStore::in_config_dir(&config).load().0.volume, 0.5);

        // No old session: nothing is created until the first save.
        let fresh = temp_dir("fresh");
        assert!(!SessionStore::in_config_dir(&fresh).path().exists());
        let _ = std::fs::remove_dir_all(config);
        let _ = std::fs::remove_dir_all(fresh);
    }

    #[test]
    fn tabs_whose_files_are_gone_are_dropped_and_the_active_tab_follows() {
        let dir = temp_dir("tabs");
        let (a, gone, c) = (dir.join("a.mp4"), dir.join("gone.mp4"), dir.join("c.mp4"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&c, b"x").unwrap();
        let tab = |path: &PathBuf, position: f64| TabState { path: path.clone(), position };
        let s = Session { tabs: vec![tab(&a, 1.0), tab(&gone, 2.0), tab(&c, f64::NAN)], active_tab: Some(2), ..Default::default() }
            .tidied();
        assert_eq!(s.tabs, vec![tab(&a, 1.0), tab(&c, 0.0)], "missing file dropped, bad position reset");
        assert_eq!(s.active_tab, Some(1), "still the same file");

        let s = Session { tabs: vec![tab(&a, 1.0), tab(&gone, 2.0)], active_tab: Some(1), ..Default::default() }.tidied();
        assert_eq!(s.active_tab, Some(0), "the active tab's file is gone: the first tab instead");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What is in the store's folder, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A session as the builds before files had versions wrote it: no
    /// `version` key, and only the keys that build knew.
    #[test]
    fn a_session_written_before_versions_still_opens() {
        let dir = temp_dir("unversioned");
        let store = SessionStore::new(dir.join("session.json"));
        let track = dir.join("a.mp4");
        std::fs::write(&track, b"x").unwrap();
        let text = serde_json::json!({
            "playlist": [track],
            "entry_dissolve": [2.0],
            "playlist_file": null,
            "current": 0,
            "position": 12.5,
            "volume": 0.25,
            "muted": true,
            "repeat": "all",
            "tabs": [{ "path": track, "position": 12.5 }],
            "active_tab": 0,
            "remote": { "osc": true, "osc_port": 9000 },
            "sharing": { "omt": true, "width": 1280, "height": 720 },
        });
        std::fs::write(store.path(), serde_json::to_vec_pretty(&text).unwrap()).unwrap();
        let (s, notice) = store.load();
        assert_eq!(notice, None);
        assert_eq!((s.playlist.clone(), s.entry_dissolve.clone(), s.current, s.position), (vec![track.clone()], vec![Some(2.0)], Some(0), 12.5));
        assert_eq!((s.volume, s.muted, s.repeat.as_str()), (0.25, true, "all"));
        assert_eq!((s.tabs.clone(), s.active_tab), (vec![TabState { path: track, position: 12.5 }], Some(0)));
        assert_eq!((s.remote.osc, s.remote.osc_port, s.sharing.omt, s.sharing.width), (true, 9000, true, 1280));
        // What that build did not write is as it is in a fresh session.
        assert_eq!((s.sidebar_open, s.autoplay, s.remote.dmx_address), (true, true, 1));
        assert_eq!(names(&dir), ["a.mp4", "session.json"], "a file that is read stays where it is");
        // Saved again it names its version, and reads back the same.
        store.save(&s).unwrap();
        assert!(std::fs::read_to_string(store.path()).unwrap().starts_with("{\n  \"version\": 1,"));
        assert_eq!(store.load(), (s, None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_set_aside_and_reported() {
        let dir = temp_dir("corrupt");
        let store = SessionStore::new(dir.join("session.json"));
        std::fs::write(store.path(), b"{ not json").unwrap();
        let (s, notice) = store.load();
        assert_eq!(s, Session::default(), "launch goes on from the defaults");
        let notice = notice.expect("the operator is told");
        assert!(notice.starts_with("The session kept from last time was not opened (") && notice.ends_with("; it is set aside as session.rejected.json"), "{notice}");
        assert_eq!(names(&dir), ["session.rejected.json"]);
        assert_eq!(std::fs::read(dir.join("session.rejected.json")).unwrap(), b"{ not json", "whole, under its new name");
        // The next save is a new file and leaves that one alone.
        store.save(&Session { volume: 0.5, ..Default::default() }).unwrap();
        assert_eq!(names(&dir), ["session.json", "session.rejected.json"]);
        assert_eq!(std::fs::read(dir.join("session.rejected.json")).unwrap(), b"{ not json");
        assert_eq!(store.load().0.volume, 0.5);
        // JSON of the wrong shape is no more a session than half a file is.
        std::fs::write(store.path(), br#"{"playlist": 7}"#).unwrap();
        let (s, notice) = store.load();
        assert_eq!(s, Session::default());
        assert!(notice.is_some_and(|n| n.ends_with("session.rejected-2.json")));
        // Older or partial files keep what they have and default the rest.
        std::fs::write(store.path(), br#"{"volume": 0.25, "position": -3}"#).unwrap();
        let (s, notice) = store.load();
        assert_eq!((s.volume, s.position, s.sidebar_open, notice), (0.25, 0.0, true, None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_from_a_newer_version_is_set_aside_and_reported() {
        let dir = temp_dir("newer");
        let store = SessionStore::new(dir.join("session.json"));
        // Every key is one this build knows, so it would read.
        let newer = br#"{"version": 2, "volume": 0.25}"#;
        std::fs::write(store.path(), newer).unwrap();
        let (s, notice) = store.load();
        assert_eq!(s, Session::default(), "not read as far as this build can");
        let notice = notice.expect("the operator is told");
        assert!(notice.contains("newer version") && notice.ends_with("; it is set aside as session.rejected.json"), "{notice}");
        assert!(!store.path().exists());
        assert_eq!(std::fs::read(dir.join("session.rejected.json")).unwrap(), newer);
        let _ = std::fs::remove_dir_all(dir);
    }
}
