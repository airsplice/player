//! `.airsplice` files: the YAML documents Airsplice tools share.
//!
//! A file names its format version and holds a whole show, one section per
//! tool: the player's under `player`, and `graphics`, `lighting` and
//! `display` for the other Airsplice tools (README.md has the whole
//! example). Each section names its own version too:
//!
//! ```yaml
//! version: 1
//! player:
//!   version: 1
//!   playlist:
//!     name: Stage Left   # what a player with it open shares as
//!     dissolve: 1        # seconds, for every entry without its own
//!     entries:
//!     - intro.mp4
//!     - path: title.png
//!       dissolve: 2.5    # seconds into this entry; 0 cuts
//! ```
//!
//! `version` is the format version. Adding an optional key never changes
//! it; changing what an existing key means does, and a reader refuses a
//! version newer than its own. A section's `version` works the same way for
//! what is inside it, so one tool can change its section without changing
//! the file's format; a section without one (written before sections had
//! versions) is version 1. Keys a tool does not know, at the top level
//! or inside a section or entry, are kept as they were when it writes the
//! file back, so tools can add their own without breaking each other.
//! Relative paths are relative to the file's folder.
//!
//! A tool reads and writes its own section and no other
//! ([`read_section`], [`write_section`]): the rest of the file is carried
//! over as the text it is, comments and all, and is never read as YAML.
//! Sections differ in size by orders of magnitude, and a lighting show
//! of a few megabytes takes hundreds once read, which no other tool
//! should pay for on every save.
//!
//! Several tools may have one file open and save at the same moment. Each
//! reads the file, replaces its own section and writes it back, holding a
//! [`Lock`] from before the read until after the write, so no tool writes
//! over another's change. The lock is an empty `<file>.lock` beside it.
//! Taking it waits only a limited time ([`Lock::take_within`]) and sleeps
//! while it waits, so a tool takes it off the thread that draws or plays
//! ([`Lock::take_within_async`] suits a background task);
//! if another tool never lets go, the save fails with [`Error::Busy`]
//! instead of hanging.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_norway::{Mapping, Value};

/// The file extension, without the dot.
pub const EXTENSION: &str = "airsplice";

/// The newest format version this crate reads, and the one it writes.
pub const VERSION: u64 = 1;

/// The newest version of the `player` section this crate reads, and the
/// one it writes.
pub const PLAYER_VERSION: u64 = 1;

/// Take a section's `version` out of it, refusing one newer than
/// `newest`, before anything else in the section is read. A section
/// without one is version 1. Every tool's section is read this way.
pub fn take_section_version(section: &str, map: &mut Mapping, newest: u64) -> Result<u64, Error> {
    let version = match map.shift_remove(VERSION_KEY) {
        None => 1,
        Some(Value::Number(n)) => n.as_u64().filter(|v| *v >= 1).ok_or_else(|| invalid(format!("{section}.version: a whole number from 1")))?,
        Some(_) => return Err(invalid(format!("{section}.version: a whole number from 1"))),
    };
    if version > newest {
        return Err(Error::NewerSection { section: section.into(), version, newest });
    }
    Ok(version)
}

/// A section's keys with its `version` first, as it is written.
pub fn with_section_version(version: u64, map: Mapping) -> Mapping {
    let mut out = Mapping::new();
    out.insert(VERSION_KEY.into(), version.into());
    for (k, v) in map {
        if k.as_str() != Some(VERSION_KEY) {
            out.insert(k, v);
        }
    }
    out
}

/// Whether `path` has the `.airsplice` extension.
pub fn is_airsplice_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    /// The player's section.
    pub player: Option<Player>,
    /// Top-level sections this crate does not know (other tools'), in the
    /// order they were read.
    pub other: Mapping,
}

/// What airsplice-player keeps in a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Player {
    pub playlist: Option<Playlist>,
    pub other: Mapping,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playlist {
    /// The name a player with this playlist open shares its outputs under
    /// (Syphon, Spout, OMT, NDI).
    pub name: Option<String>,
    /// Seconds each entry dissolves in over, unless it gives its own.
    pub dissolve: Option<f64>,
    pub entries: Vec<Entry>,
    pub other: Mapping,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// As written: relative to the file's folder, or absolute.
    pub path: PathBuf,
    /// Seconds this entry dissolves in over; 0 cuts to it.
    pub dissolve: Option<f64>,
    pub other: Mapping,
}

impl Entry {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), dissolve: None, other: Mapping::new() }
    }

    /// The entry's path, with a relative one taken from `folder` (the
    /// folder the file is in).
    pub fn resolve(&self, folder: &Path) -> PathBuf {
        folder.join(&self.path)
    }
}

impl Playlist {
    /// Seconds `entry` dissolves in over: its own, else the playlist's.
    pub fn dissolve_into(&self, entry: &Entry) -> Option<f64> {
        entry.dissolve.or(self.dissolve)
    }
}

/// `path` as an entry in a file in `folder`: relative (with `/`, so the
/// file works on every system) when it is inside that folder, else as is.
pub fn relative_path(path: &Path, folder: &Path) -> PathBuf {
    let parts: Option<Vec<&str>> = path.strip_prefix(folder).ok().and_then(|rel| {
        rel.components()
            .map(|c| match c {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect()
    });
    match parts {
        Some(parts) if !parts.is_empty() => PathBuf::from(parts.join("/")),
        _ => path.to_path_buf(),
    }
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Yaml(serde_norway::Error),
    /// No `version:` at the top.
    NotAirsplice,
    /// Written for a newer version of the format.
    Newer(u64),
    /// A section written for a newer version of it.
    NewerSection { section: String, version: u64, newest: u64 },
    Invalid(String),
    /// Another tool held the show's [`Lock`] for the whole time allowed.
    Busy,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => e.fmt(f),
            Error::Yaml(e) => write!(f, "not valid YAML: {e}"),
            Error::NotAirsplice => f.write_str("not an airsplice file: it has no version"),
            Error::Newer(v) => write!(f, "written for airsplice format version {v}; this reads up to {VERSION}"),
            Error::NewerSection { section, version, newest } => {
                write!(f, "{section}: written for version {version} of this section; this reads up to {newest}")
            }
            Error::Invalid(e) => f.write_str(e),
            Error::Busy => f.write_str("another Airsplice tool is saving this show; try again in a moment"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Yaml(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_norway::Error> for Error {
    fn from(e: serde_norway::Error) -> Self {
        Error::Yaml(e)
    }
}

const VERSION_KEY: &str = "version";
const PLAYER_KEY: &str = "player";
const PLAYLIST_KEY: &str = "playlist";

/// Held while one tool reads, changes and writes a shared file, so that
/// another tool doing the same at that moment waits and then reads what
/// this one wrote, instead of writing over it from a copy read before.
/// It is a lock on `<path>.lock` beside the file (the file itself is
/// replaced by each write, so it cannot be locked); released on drop.
#[derive(Debug)]
pub struct Lock(#[allow(dead_code)] std::fs::File);

impl Drop for Lock {
    /// A save is over when its lock is let go, and that is when what it
    /// took is handed back (see [`give_back_memory`]).
    fn drop(&mut self) {
        give_back_memory();
    }
}

/// Hand memory that has been freed back to the system.
///
/// A save reads the whole show, changes it and writes it out, on whichever
/// background thread it is given. On Linux each thread that allocates has
/// a heap of its own in glibc, and a heap keeps what is freed into it: so
/// one background thread after another grows by a save's worth and stays
/// that size, and a tool that saves now and then holds more memory with
/// every thread a save has landed on. This trims every heap. macOS's
/// allocator keeps freed memory to hand in much the same way, and is
/// asked to let go of it. Elsewhere this does nothing.
pub fn give_back_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: glibc's own call to release free memory; it takes any
        // value and may be called from any thread.
        unsafe { malloc_trim(0) };
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: the system allocator's own call to release what it is
        // keeping free: no zone means every zone, a goal of 0 as much as
        // there is, and it may be called from any thread.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
}

impl Lock {
    /// Wait up to `timeout` for the lock on the file at `path`, giving up
    /// with [`Error::Busy`] if another tool (or a process that hung while
    /// holding it) still has it. Take it before `Document::read` and keep
    /// it until after `Document::write`. It never waits without a limit,
    /// so a save cannot hang on another tool; it sleeps between attempts,
    /// so call it off any thread that draws or plays (or use
    /// [`Lock::take_within_async`]).
    pub fn take_within(path: &Path, timeout: Duration) -> Result<Lock, Error> {
        let file = Self::open(path)?;
        let start = Instant::now();
        loop {
            if Self::attempt(&file)?.is_some() {
                return Ok(Lock(file));
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(Error::Busy);
            }
            std::thread::sleep(left.min(LOCK_POLL));
        }
    }

    /// [`Lock::take_within`] for an async task: between attempts it awaits
    /// `sleep(d)` (the executor's timer) instead of sleeping the thread, so
    /// the task can be driven by any runtime and tests can drive its clock.
    /// The time waited is the sum of the sleeps asked for.
    pub async fn take_within_async<S, F>(path: &Path, timeout: Duration, mut sleep: S) -> Result<Lock, Error>
    where
        S: FnMut(Duration) -> F,
        F: std::future::Future<Output = ()>,
    {
        let file = Self::open(path)?;
        let mut waited = Duration::ZERO;
        loop {
            if Self::attempt(&file)?.is_some() {
                return Ok(Lock(file));
            }
            let left = timeout.saturating_sub(waited);
            if left.is_zero() {
                return Err(Error::Busy);
            }
            let nap = left.min(LOCK_POLL);
            sleep(nap).await;
            waited += nap;
        }
    }

    fn open(path: &Path) -> Result<std::fs::File, Error> {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        Ok(std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(PathBuf::from(name))?)
    }

    /// One try: `Some` when `file` is now locked, `None` when another
    /// holder has it.
    fn attempt(file: &std::fs::File) -> Result<Option<()>, Error> {
        match file.try_lock() {
            Ok(()) => Ok(Some(())),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// How long [`Lock::take_within`] sleeps between attempts.
const LOCK_POLL: Duration = Duration::from_millis(20);

impl Document {
    pub fn read(path: &Path) -> Result<Self, Error> {
        Self::from_yaml(&std::fs::read_to_string(path)?)
    }

    /// Write `path` atomically: a crash mid-write never leaves half a file.
    /// The temporary file is this write's own, so writers at the same
    /// moment (other tools, or threads) never mix their bytes.
    pub fn write(&self, path: &Path) -> Result<(), Error> {
        write_text(path, &self.to_yaml()?)
    }

    pub fn from_yaml(text: &str) -> Result<Self, Error> {
        let Value::Mapping(mut top) = serde_norway::from_str::<Value>(text)? else { return Err(Error::NotAirsplice) };
        // The version first: a newer file is reported as newer, not as
        // whatever its new shape fails on.
        check_version(top.shift_remove(VERSION_KEY))?;
        let player = top.shift_remove(PLAYER_KEY).map(parse_player).transpose()?;
        Ok(Self { player, other: top })
    }

    pub fn to_yaml(&self) -> Result<String, Error> {
        /// The file's top level, written from where its sections are: a
        /// big section (a lighting show's cues) is not copied to be
        /// written.
        struct Top<'a> {
            player: Option<Value>,
            other: &'a Mapping,
        }
        impl serde::Serialize for Top<'_> {
            fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = ser.serialize_map(None)?;
                map.serialize_entry(VERSION_KEY, &VERSION)?;
                if let Some(p) = &self.player {
                    map.serialize_entry(PLAYER_KEY, p)?;
                }
                for (k, v) in self.other {
                    if !matches!(k.as_str(), Some(VERSION_KEY | PLAYER_KEY)) {
                        map.serialize_entry(k, v)?;
                    }
                }
                map.end()
            }
        }
        let player = self.player.as_ref().map(player_value).transpose()?;
        Ok(serde_norway::to_string(&Top { player, other: &self.other })?)
    }
}

/// The file's `version`, as read: refused when it is missing, not a whole
/// number from 1, or newer than this crate reads.
fn check_version(version: Option<Value>) -> Result<(), Error> {
    let version = match version {
        Some(Value::Number(n)) => n.as_u64().filter(|v| *v >= 1).ok_or_else(|| invalid("version: a whole number from 1"))?,
        Some(_) => return Err(invalid("version: a whole number from 1")),
        None => return Err(Error::NotAirsplice),
    };
    if version > VERSION {
        return Err(Error::Newer(version));
    }
    Ok(())
}

/// Write `text` to `path` atomically: a crash mid-write never leaves half
/// a file. The temporary file is this write's own, so writers at the same
/// moment (other tools, or threads) never mix their bytes.
fn write_text(path: &Path, text: &str) -> Result<(), Error> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// Read the top-level section `key` of the file at `path`, or none when
/// the file has no such section.
///
/// Only that section is read as YAML. A show's sections differ in size by
/// orders of magnitude (a lighting show's cues run to megabytes, and to
/// hundreds of megabytes once read), so a tool that opens or saves a show
/// reads its own section and leaves the others as the text they are. A
/// file laid out in a way this cannot split with certainty is read whole,
/// as [`Document::read`] does.
pub fn read_section(path: &Path, key: &str) -> Result<Option<Value>, Error> {
    let text = std::fs::read_to_string(path)?;
    match Sections::split(&text) {
        Some(sections) => {
            sections.check_version()?;
            sections.get(key)
        }
        None => {
            let Value::Mapping(mut top) = serde_norway::from_str::<Value>(&text)? else { return Err(Error::NotAirsplice) };
            check_version(top.shift_remove(VERSION_KEY))?;
            Ok(top.shift_remove(key))
        }
    }
}

/// Put `value` in the file at `path` as its top-level section `key`, in
/// place of what was there, atomically; a file that is not there yet is
/// made. Every other section stays as it was, byte for byte, comments
/// included, and is not read as YAML (see [`read_section`]). Hold the
/// file's [`Lock`] around it.
///
/// `value` is written as it is serialized, so a very large section need
/// not be built as one [`Value`] first: it can hand over a piece at a time.
pub fn write_section<T: serde::Serialize + ?Sized>(path: &Path, key: &str, value: &T) -> Result<(), Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => format!("{VERSION_KEY}: {VERSION}\n"),
        Err(e) => return Err(e.into()),
    };
    match Sections::split(&text) {
        Some(mut sections) => {
            sections.check_version()?;
            sections.set(key, value)?;
            write_text(path, &sections.text())
        }
        None => {
            let mut doc = Document::from_yaml(&text)?;
            let value = serde_norway::to_value(value)?;
            if key == PLAYER_KEY {
                doc.player = Some(parse_player(value)?);
            } else {
                doc.other.insert(key.into(), value);
            }
            doc.write(path)
        }
    }
}

/// The player's section of the file at `path` (see [`read_section`]).
pub fn read_player(path: &Path) -> Result<Option<Player>, Error> {
    read_section(path, PLAYER_KEY)?.map(parse_player).transpose()
}

/// Put `player` in the file at `path` as the player's section (see
/// [`write_section`]).
pub fn write_player(path: &Path, player: &Player) -> Result<(), Error> {
    write_section(path, PLAYER_KEY, &player_value(player)?)
}

/// A file as the text of its top-level sections, in order.
struct Sections {
    parts: Vec<Part>,
    /// Comments and blank lines after the last section.
    tail: String,
}

struct Part {
    /// Comments and blank lines above the section, which stay with it.
    lead: String,
    key: String,
    /// From the key's line to the last line of its value.
    body: String,
}

impl Sections {
    /// `text` by its top-level keys, or none when it is not laid out
    /// plainly enough to be sure where each section ends: then the file
    /// is read whole instead. Plain is what the tools write and what most
    /// people do: each key at the start of a line, its value on that line
    /// or indented under it (a list may sit level with its key), nothing
    /// else at the start of a line but comments, and no anchors or
    /// aliases, which may reach from one section into another.
    fn split(text: &str) -> Option<Sections> {
        let mut parts: Vec<Part> = Vec::new();
        // Comments and blank lines not yet known to belong above the next
        // key or inside the value before it.
        let mut pending = String::new();
        for line in text.split_inclusive('\n') {
            let content = line.trim_end_matches(['\n', '\r']);
            match content.chars().next() {
                None | Some('#') => pending.push_str(line),
                Some(' ') => {
                    if content.trim().is_empty() {
                        pending.push_str(line);
                        continue;
                    }
                    if refers(content) {
                        return None;
                    }
                    let part = parts.last_mut()?;
                    part.body.push_str(&std::mem::take(&mut pending));
                    part.body.push_str(line);
                }
                Some('-') if content == "-" || content.starts_with("- ") => {
                    if refers(content) {
                        return None;
                    }
                    let part = parts.last_mut()?;
                    part.body.push_str(&std::mem::take(&mut pending));
                    part.body.push_str(line);
                }
                Some(c) if c.is_ascii_alphanumeric() || c == '_' => {
                    let end = content.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))?;
                    let (key, rest) = content.split_at(end);
                    let rest = rest.strip_prefix(':')?;
                    if !(rest.is_empty() || rest.starts_with(' ')) || !closed(rest.trim()) || parts.iter().any(|p| p.key == key) {
                        return None;
                    }
                    parts.push(Part { lead: std::mem::take(&mut pending), key: key.to_string(), body: line.to_string() });
                }
                Some(_) => return None,
            }
        }
        Some(Sections { parts, tail: pending })
    }

    fn check_version(&self) -> Result<(), Error> {
        check_version(self.get(VERSION_KEY)?)
    }

    fn get(&self, key: &str) -> Result<Option<Value>, Error> {
        let Some(part) = self.parts.iter().find(|p| p.key == key) else { return Ok(None) };
        let Value::Mapping(mut map) = serde_norway::from_str::<Value>(&part.body)? else { return Err(invalid(format!("{key}: not a section"))) };
        Ok(map.shift_remove(key))
    }

    /// A section new to the file goes where a file written whole has it:
    /// the player's after the version, any other at the end.
    fn set<T: serde::Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), Error> {
        struct One<'a, T: ?Sized>(&'a str, &'a T);
        impl<T: serde::Serialize + ?Sized> serde::Serialize for One<'_, T> {
            fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = ser.serialize_map(Some(1))?;
                map.serialize_entry(self.0, self.1)?;
                map.end()
            }
        }
        let body = serde_norway::to_string(&One(key, value))?;
        if let Some(part) = self.parts.iter_mut().find(|p| p.key == key) {
            part.body = body;
            return Ok(());
        }
        let part = Part { lead: String::new(), key: key.to_string(), body };
        match self.parts.iter().position(|p| p.key == VERSION_KEY).filter(|_| key == PLAYER_KEY) {
            Some(version) => self.parts.insert(version + 1, part),
            None => self.parts.push(part),
        }
        Ok(())
    }

    fn text(&self) -> String {
        let mut text = String::with_capacity(self.parts.iter().map(|p| p.lead.len() + p.body.len() + 1).sum::<usize>() + self.tail.len());
        for part in &self.parts {
            text.push_str(&part.lead);
            text.push_str(&part.body);
            if !part.body.ends_with('\n') {
                text.push('\n');
            }
        }
        text.push_str(&self.tail);
        text
    }
}

/// Whether what follows a top-level key on its line ends on that line: a
/// quoted string or a `[...]` or `{...}` that runs on to later lines may
/// have a line that looks like a key in it.
fn closed(rest: &str) -> bool {
    match rest.chars().next() {
        Some(open @ ('"' | '\'')) => rest.len() >= 2 && rest.ends_with(open),
        Some('[') => rest.ends_with(']'),
        Some('{') => rest.ends_with('}'),
        Some('&' | '*' | '!') => false,
        _ => true,
    }
}

/// Whether a line inside a section may name an anchor or an alias: where
/// a value starts, it starts with `&` or `*`. A plain string that happens
/// to is counted too, which costs only reading the file whole.
fn refers(line: &str) -> bool {
    let mut value = line.trim_start();
    while let Some(rest) = value.strip_prefix("- ") {
        value = rest.trim_start();
    }
    let starts = |v: &str| v.starts_with(['&', '*']);
    starts(value) || value.split(": ").skip(1).any(|v| starts(v.trim_start()))
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn seconds(value: Value, at: &str) -> Result<f64, Error> {
    value.as_f64().filter(|s| s.is_finite() && *s >= 0.0).ok_or_else(|| invalid(format!("{at}: dissolve is a number of seconds, 0 or more")))
}

fn parse_player(value: Value) -> Result<Player, Error> {
    let mut map = match value {
        Value::Mapping(map) => map,
        Value::Null => Mapping::new(),
        _ => return Err(invalid("player: expected a mapping")),
    };
    take_section_version(PLAYER_KEY, &mut map, PLAYER_VERSION)?;
    let playlist = map.shift_remove(PLAYLIST_KEY).map(parse_playlist).transpose()?;
    Ok(Player { playlist, other: map })
}

fn parse_playlist(value: Value) -> Result<Playlist, Error> {
    let Value::Mapping(mut map) = value else { return Err(invalid("player.playlist: expected a mapping with entries")) };
    let name = match map.shift_remove("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(n)) => Some(n.trim().to_string()).filter(|n| !n.is_empty()),
        Some(_) => return Err(invalid("player.playlist: name is text")),
    };
    let dissolve = map.shift_remove("dissolve").map(|v| seconds(v, "player.playlist")).transpose()?;
    let entries = match map.shift_remove("entries") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(items)) => {
            items.into_iter().enumerate().map(|(i, v)| parse_entry(v, &format!("player.playlist entry {}", i + 1))).collect::<Result<_, _>>()?
        }
        Some(_) => return Err(invalid("player.playlist: entries is a list")),
    };
    Ok(Playlist { name, dissolve, entries, other: map })
}

fn parse_entry(value: Value, at: &str) -> Result<Entry, Error> {
    match value {
        Value::String(path) if !path.is_empty() => Ok(Entry::new(path)),
        Value::Mapping(mut map) => {
            let path = match map.shift_remove("path") {
                Some(Value::String(p)) if !p.is_empty() => PathBuf::from(p),
                _ => return Err(invalid(format!("{at}: no path"))),
            };
            let dissolve = map.shift_remove("dissolve").map(|v| seconds(v, at)).transpose()?;
            Ok(Entry { path, dissolve, other: map })
        }
        _ => Err(invalid(format!("{at}: expected a path, or a mapping with a path"))),
    }
}

/// Whole seconds without a decimal point, as people write them.
fn seconds_value(s: f64) -> Value {
    if s.fract() == 0.0 && s < 1e15 { (s as u64).into() } else { s.into() }
}

fn path_value(path: &Path) -> Result<Value, Error> {
    path.to_str().map(Value::from).ok_or_else(|| invalid(format!("{} is not valid text", path.display())))
}

fn player_value(p: &Player) -> Result<Value, Error> {
    let mut map = Mapping::new();
    if let Some(list) = &p.playlist {
        map.insert(PLAYLIST_KEY.into(), playlist_value(list)?);
    }
    for (k, v) in &p.other {
        if !matches!(k.as_str(), Some(PLAYLIST_KEY | VERSION_KEY)) {
            map.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Mapping(with_section_version(PLAYER_VERSION, map)))
}

fn playlist_value(p: &Playlist) -> Result<Value, Error> {
    let mut map = Mapping::new();
    if let Some(n) = &p.name {
        map.insert("name".into(), n.as_str().into());
    }
    if let Some(d) = p.dissolve {
        map.insert("dissolve".into(), seconds_value(d));
    }
    let entries = p.entries.iter().map(entry_value).collect::<Result<Vec<_>, _>>()?;
    map.insert("entries".into(), Value::Sequence(entries));
    for (k, v) in &p.other {
        if !matches!(k.as_str(), Some("name" | "dissolve" | "entries")) {
            map.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Mapping(map))
}

/// A plain path when that is all there is, so files stay easy to edit.
fn entry_value(e: &Entry) -> Result<Value, Error> {
    if e.dissolve.is_none() && e.other.is_empty() {
        return path_value(&e.path);
    }
    let mut map = Mapping::new();
    map.insert("path".into(), path_value(&e.path)?);
    if let Some(d) = e.dissolve {
        map.insert("dissolve".into(), seconds_value(d));
    }
    for (k, v) in &e.other {
        if !matches!(k.as_str(), Some("path" | "dissolve")) {
            map.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Mapping(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
version: 1
player:
  version: 1
  playlist:
    name: Stage Left
    dissolve: 1
    entries:
    - intro.mp4
    - path: slides/title.png
      dissolve: 2.5
    - path: /media/talk.mp4
      dissolve: 0
";

    /// A folder of this test's own.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("airsplice-file-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SHOW: &str = "\
# The spring show.
version: 1
player:
  version: 1
  playlist:
    entries:
    - intro.mp4

# Do not touch: Sam's looks.
lighting:
  version: 1
  cues:
  - number: 1
    note: \"house: half\"   # for the walk-in
list:
- one
- two
graphics:
  version: 1
  title: |
    Two lines
    of it
# The end.
";

    #[test]
    fn a_section_is_written_with_the_others_left_as_their_text() {
        let path = folder("splice").join("show.airsplice");
        std::fs::write(&path, SHOW).unwrap();
        assert_eq!(Sections::split(SHOW).unwrap().text(), SHOW, "split and put back, it is the same text");
        let mut graphics = Mapping::new();
        graphics.insert("version".into(), 1.into());
        graphics.insert("title".into(), "One line".into());
        write_section(&path, "graphics", &Value::Mapping(graphics.clone())).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, SHOW.replace("  title: |\n    Two lines\n    of it\n", "  title: One line\n"), "only its own lines change: comments and order stay");
        assert_eq!(read_section(&path, "graphics").unwrap(), Some(Value::Mapping(graphics)));
        assert_eq!(read_section(&path, "list").unwrap(), Some(Value::Sequence(vec!["one".into(), "two".into()])), "a list level with its key");
        assert_eq!(read_section(&path, "display").unwrap(), None);
        assert_eq!(read_player(&path).unwrap().unwrap().playlist.unwrap().entries[0].path, PathBuf::from("intro.mp4"));
        // A section new to the file: the player's after the version, any
        // other at the end, as a file written whole has them.
        write_section(&path, "display", &Value::Mapping(Mapping::new())).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().ends_with("  title: One line\ndisplay: {}\n# The end.\n"), "added at the end");
        let bare = folder("splice-new").join("new.airsplice");
        write_section(&bare, "lighting", &Value::Mapping(Mapping::new())).unwrap();
        write_player(&bare, &Player::default()).unwrap();
        let text = std::fs::read_to_string(&bare).unwrap();
        let keys: Vec<&str> = text.lines().filter(|l| !l.starts_with(' ')).map(|l| l.split(':').next().unwrap()).collect();
        assert_eq!(keys, ["version", "player", "lighting"], "{text}");
        assert_eq!(Document::read(&bare).unwrap().other.len(), 1);
    }

    #[test]
    fn a_section_written_alone_is_the_file_written_whole() {
        // What the tools write is what splitting must agree with: the
        // README's show, with each section put back one at a time.
        let readme = include_str!("../README.md");
        let start = readme.find("```yaml\n").unwrap() + 8;
        let text = &readme[start..start + readme[start..].find("```").unwrap()];
        let path = folder("whole").join("show.airsplice");
        std::fs::write(&path, text).unwrap();
        let doc = Document::from_yaml(text).unwrap();
        write_player(&path, doc.player.as_ref().unwrap()).unwrap();
        for (key, value) in &doc.other {
            assert_eq!(read_section(&path, key.as_str().unwrap()).unwrap().as_ref(), Some(value));
            write_section(&path, key.as_str().unwrap(), value).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(Document::read(&path).unwrap(), doc);
    }

    #[test]
    fn a_file_not_plainly_laid_out_is_read_whole() {
        // Each of these may hide a line that looks like a key, or reach
        // from one section into another: none is split, and all still
        // read and write, by way of the whole file.
        let odd = [
            "version: 1\nlighting: {cues: [],\nnote: x}\n",
            "version: 1\nlighting:\n  note: \"two\n  lines\"\ngraphics: \"a\nlighting: b\"\n",
            "version: 1\nlighting:\n  look: &warm {level: 1}\ngraphics:\n  look: *warm\n",
            "version: 1\n\"lighting\":\n  cues: []\n",
            "---\nversion: 1\nlighting:\n  cues: []\n",
            "version: 1\nlighting:\n\tcues: []\n",
            "version: 1\nlighting:\n  cues: []\nlighting:\n  cues: [1]\n",
        ];
        for (i, text) in odd.iter().enumerate() {
            assert!(Sections::split(text).is_none(), "{text}");
            let path = folder(&format!("odd-{i}")).join("show.airsplice");
            std::fs::write(&path, text).unwrap();
            let whole = Document::from_yaml(text);
            match whole {
                Ok(doc) => {
                    assert_eq!(read_section(&path, "lighting").unwrap().as_ref(), doc.other.get("lighting"), "{text}");
                    write_section(&path, "display", &Value::from("here")).unwrap();
                    let after = Document::read(&path).unwrap();
                    assert_eq!(after.other.get("display"), Some(&Value::from("here")));
                    assert_eq!(after.other.get("lighting"), doc.other.get("lighting"), "{text}");
                }
                // Not YAML at all: refused, and left as it was.
                Err(_) => {
                    assert!(read_section(&path, "lighting").is_err() && write_section(&path, "display", &Value::Null).is_err(), "{text}");
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), *text);
                }
            }
        }
        // And what is plain: strings with colons, stars and quotes in them.
        assert!(Sections::split("version: 1\nnote: \"a: b\"\nlist: [1, 2]\nlighting:\n  cues:\n  - note: 'x'\n").is_some());
    }

    #[test]
    fn a_section_is_not_read_or_written_past_a_version_it_cannot_be() {
        let path = folder("versions").join("show.airsplice");
        for (text, want) in [("version: 2\nlighting: {}\n", "version 2"), ("lighting: {}\n", "no version"), ("", "no version"), ("version: one\n", "whole number")] {
            std::fs::write(&path, text).unwrap();
            for e in [read_section(&path, "lighting").unwrap_err(), write_section(&path, "lighting", &Value::Null).unwrap_err()] {
                assert!(e.to_string().contains(want), "{text:?}: {e}");
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "left alone");
        }
        assert!(matches!(read_section(&path.with_file_name("none.airsplice"), "lighting"), Err(Error::Io(_))));
    }

    #[test]
    fn the_whole_show_in_the_readme_reads_and_writes_back_as_it_was() {
        let readme = include_str!("../README.md");
        let start = readme.find("```yaml\n").unwrap() + 8;
        let text = &readme[start..start + readme[start..].find("```").unwrap()];
        let doc = Document::from_yaml(text).unwrap();
        assert_eq!(doc.player.as_ref().and_then(|p| p.playlist.as_ref()).map(|p| p.entries.len()), Some(3));
        let others: Vec<&str> = doc.other.keys().filter_map(|k| k.as_str()).collect();
        assert_eq!(others, ["graphics", "lighting", "display"], "every tool's section");
        assert_eq!(doc.to_yaml().unwrap(), text, "kept exactly, by a tool that reads only its own");
    }

    #[test]
    fn reads_entries_and_their_dissolves() {
        let doc = Document::from_yaml(SAMPLE).unwrap();
        let p = doc.player.unwrap().playlist.unwrap();
        assert_eq!(p.dissolve, Some(1.0));
        assert_eq!(p.name.as_deref(), Some("Stage Left"));
        let paths: Vec<_> = p.entries.iter().map(|e| e.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["intro.mp4", "slides/title.png", "/media/talk.mp4"]);
        let into: Vec<_> = p.entries.iter().map(|e| p.dissolve_into(e)).collect();
        assert_eq!(into, [Some(1.0), Some(2.5), Some(0.0)]);
    }

    #[test]
    fn writes_what_it_read() {
        let doc = Document::from_yaml(SAMPLE).unwrap();
        assert_eq!(doc.to_yaml().unwrap(), SAMPLE);
        assert_eq!(Document::from_yaml(&doc.to_yaml().unwrap()).unwrap(), doc);
    }

    #[test]
    fn keeps_what_other_tools_wrote() {
        let text = "\
version: 1
player:
  version: 1
  playlist:
    entries:
    - path: a.mp4
      splice:
        in: 3.5
    loop: true
  volume: 0.5
splice:
  cuts:
  - 1
  - 2
";
        let doc = Document::from_yaml(text).unwrap();
        assert_eq!(doc.to_yaml().unwrap(), text);
    }

    #[test]
    fn refuses_a_newer_format_before_reading_it() {
        // A newer format may change shape; the version is what is reported.
        let err = Document::from_yaml("version: 2\nplayer: [whatever]\n").unwrap_err();
        assert!(matches!(err, Error::Newer(2)), "{err}");
        assert_eq!(err.to_string(), "written for airsplice format version 2; this reads up to 1");
    }

    #[test]
    fn says_what_is_wrong() {
        let cases = [
            ("player:\n  playlist: {}\n", "not an airsplice file: it has no version"),
            ("- a.mp4\n", "not an airsplice file: it has no version"),
            ("version: 0\n", "version: a whole number from 1"),
            ("version: one\n", "version: a whole number from 1"),
            ("version: 1\nplayer: [a.mp4]\n", "player: expected a mapping"),
            ("version: 1\nplayer:\n  playlist:\n    entries:\n    - a.mp4\n    - dissolve: 1\n", "player.playlist entry 2: no path"),
            ("version: 1\nplayer:\n  playlist:\n    entries:\n    - path: a.mp4\n      dissolve: -1\n", "player.playlist entry 1: dissolve is a number of seconds, 0 or more"),
            ("version: 1\nplayer:\n  playlist:\n    dissolve: soon\n", "player.playlist: dissolve is a number of seconds, 0 or more"),
            ("version: 1\nplayer:\n  playlist:\n    entries: a.mp4\n", "player.playlist: entries is a list"),
        ];
        for (text, message) in cases {
            assert_eq!(Document::from_yaml(text).unwrap_err().to_string(), message, "{text}");
        }
    }

    #[test]
    fn sections_have_their_own_versions() {
        // Written before sections had versions: version 1, and given one.
        let old = Document::from_yaml("version: 1\nplayer:\n  playlist:\n    entries:\n    - a.mp4\n").unwrap();
        assert_eq!(old.to_yaml().unwrap(), "version: 1\nplayer:\n  version: 1\n  playlist:\n    entries:\n    - a.mp4\n");
        // A newer player section is refused before its contents are read.
        let err = Document::from_yaml("version: 1\nplayer:\n  version: 2\n  playlist: [whatever]\n").unwrap_err();
        assert_eq!(err.to_string(), "player: written for version 2 of this section; this reads up to 1");
        assert_eq!(Document::from_yaml("version: 1\nplayer:\n  version: soon\n").unwrap_err().to_string(), "player.version: a whole number from 1");
        // Another tool's section, read with the same rule.
        let mut map: Mapping = serde_norway::from_str("version: 3\ncues: []\n").unwrap();
        assert_eq!(take_section_version("lighting", &mut map, 3).unwrap(), 3);
        assert!(!map.contains_key("version"));
        let mut newer: Mapping = serde_norway::from_str("version: 4\n").unwrap();
        assert!(matches!(take_section_version("lighting", &mut newer, 3), Err(Error::NewerSection { version: 4, newest: 3, .. })));
        let written = serde_norway::to_string(&with_section_version(3, map)).unwrap();
        assert_eq!(written, "version: 3\ncues: []\n", "the version first");
    }

    #[test]
    fn a_file_with_only_other_sections_has_no_player_section() {
        let doc = Document::from_yaml("version: 1\nsplice: {}\n").unwrap();
        assert_eq!(doc.player, None);
    }

    #[test]
    fn paths_inside_the_folder_are_written_relative() {
        let folder = Path::new("/shows/spring");
        assert_eq!(relative_path(Path::new("/shows/spring/clips/a.mp4"), folder), PathBuf::from("clips/a.mp4"));
        assert_eq!(relative_path(Path::new("/elsewhere/b.mp4"), folder), PathBuf::from("/elsewhere/b.mp4"));
        let e = Entry::new("clips/a.mp4");
        assert_eq!(e.resolve(folder), PathBuf::from("/shows/spring/clips/a.mp4"));
        assert_eq!(Entry::new("/elsewhere/b.mp4").resolve(folder), PathBuf::from("/elsewhere/b.mp4"));
    }

    #[test]
    fn writes_and_reads_a_file() {
        let dir = std::env::temp_dir().join(format!("airsplice-file-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("show.airsplice");
        let doc = Document::from_yaml(SAMPLE).unwrap();
        doc.write(&path).unwrap();
        assert_eq!(Document::read(&path).unwrap(), doc);
        assert!(is_airsplice_file(&path) && is_airsplice_file(Path::new("A.AIRSPLICE")));
        assert!(!dir.join("show.airsplice.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eight writers changing one section each, one after another as
    /// tools do on Save, at the same moment: every change is in the file,
    /// and it is whole. (Without the lock, some are lost; without the
    /// temporary file being each write's own, the file is torn.)
    #[test]
    fn writers_at_the_same_moment_lose_nothing() {
        let dir = std::env::temp_dir().join(format!("airsplice-file-race-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("show.airsplice");
        let mut doc = Document::default();
        doc.other.insert("filler".into(), Value::String("x".repeat(400_000)));
        doc.write(&path).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for round in 0..5 {
                        let _lock = Lock::take_within(&path, Duration::from_secs(60)).unwrap();
                        let mut doc = Document::read(&path).unwrap();
                        doc.other.insert(format!("tool{i}").into(), round.into());
                        doc.write(&path).unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        let doc = Document::read(&path).unwrap();
        for i in 0..8 {
            assert_eq!(doc.other.get(format!("tool{i}")), Some(&Value::from(4)), "tool{i}");
        }
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_taker_gives_up_after_the_timeout_and_gets_the_lock_once_it_is_free() {
        let dir = std::env::temp_dir().join(format!("airsplice-file-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("show.airsplice");
        let first = Lock::take_within(&path, Duration::from_secs(5)).unwrap();
        let start = Instant::now();
        let err = Lock::take_within(&path, Duration::from_millis(300)).unwrap_err();
        let waited = start.elapsed();
        assert!(matches!(err, Error::Busy), "{err}");
        assert!(err.to_string().contains("another Airsplice tool is saving this show"));
        assert!(waited >= Duration::from_millis(300) && waited < Duration::from_secs(3), "{waited:?}");
        drop(first);
        Lock::take_within(&path, Duration::from_millis(300)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waiting_taker_gets_the_lock_when_the_holder_lets_go_in_time() {
        let dir = std::env::temp_dir().join(format!("airsplice-file-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("show.airsplice");
        let first = Lock::take_within(&path, Duration::from_secs(5)).unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(first);
        });
        Lock::take_within(&path, Duration::from_secs(10)).unwrap();
        holder.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_async_taker_waits_on_its_own_sleeps_and_gives_up_after_the_timeout() {
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake};
        struct Thread(std::thread::Thread);
        impl Wake for Thread {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        fn block_on<T>(fut: impl std::future::Future<Output = T>) -> T {
            let mut fut = std::pin::pin!(fut);
            let waker = Arc::new(Thread(std::thread::current())).into();
            loop {
                if let Poll::Ready(v) = fut.as_mut().poll(&mut Context::from_waker(&waker)) {
                    return v;
                }
                std::thread::park();
            }
        }
        let dir = std::env::temp_dir().join(format!("airsplice-file-async-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("show.airsplice");
        let first = Lock::take_within(&path, Duration::from_secs(5)).unwrap();
        let mut slept = Duration::ZERO;
        let err = block_on(Lock::take_within_async(&path, Duration::from_secs(5), |d| {
            slept += d;
            std::future::ready(())
        }))
        .unwrap_err();
        assert!(matches!(err, Error::Busy));
        assert_eq!(slept, Duration::from_secs(5), "waited exactly as long as allowed, on the caller's clock");
        drop(first);
        block_on(Lock::take_within_async(&path, Duration::from_secs(5), |_| std::future::ready(()))).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
