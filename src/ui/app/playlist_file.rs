//! Opening and saving `.airsplice` playlist files (see airsplice-file).
//!
//! Opening one adds its entries to the playlist, each with the dissolve
//! length the file gives it. Saving writes the playlist with those lengths.
//! Saving over an existing file keeps what other tools wrote in it.
//!
//! A save never runs on the thread that draws: the playlist is copied when
//! Save is chosen, and a background task writes the copy (waiting at most
//! [`SAVE_LOCK_TIMEOUT`] for another tool to finish with the file). Saves
//! run one after another in the order they were asked for.

use std::collections::VecDeque;

use airsplice_file::{Entry, Error, Playlist as FilePlaylist, is_airsplice_file, relative_path};

use super::*;

/// What opening paths gave: each playlist file replaced by its entries,
/// each with its dissolve length; what went wrong reading them, for the
/// status bar; and the last playlist file's name, if one was opened.
pub(super) struct Expanded {
    pub(super) items: Vec<(PathBuf, Option<f32>)>,
    pub(super) problems: Vec<String>,
    pub(super) name: Option<Option<String>>,
}

pub(super) fn expand(paths: &[PathBuf]) -> Expanded {
    let mut items = Vec::new();
    let mut problems = Vec::new();
    let mut opened_name = None;
    for path in paths {
        if !is_airsplice_file(path) {
            items.push((path.clone(), None));
            continue;
        }
        let name = file_name(path);
        // Only the player's section is read: a lighting show in the
        // same file can be very large.
        let player = match airsplice_file::read_player(path) {
            Ok(player) => player,
            Err(e) => {
                problems.push(format!("{name}: {e}"));
                continue;
            }
        };
        let Some(playlist) = player.and_then(|p| p.playlist) else {
            problems.push(format!("{name}: no playlist in it"));
            continue;
        };
        opened_name = Some(playlist.name.clone());
        let folder = path.parent().unwrap_or(Path::new(""));
        let mut missing = 0;
        for entry in &playlist.entries {
            let file = entry.resolve(folder);
            if file.exists() {
                items.push((file, playlist.dissolve_into(entry).map(|s| s as f32)));
            } else {
                missing += 1;
            }
        }
        match missing {
            0 => {}
            1 => problems.push(format!("{name}: 1 entry not found")),
            n => problems.push(format!("{name}: {n} entries not found")),
        }
    }
    Expanded { items, problems, name: opened_name }
}

/// An entry's own dissolve length, as the playlist shows it.
pub(super) fn entry_dissolve_label(secs: f32) -> String {
    if secs == 0.0 {
        return "Cut".into();
    }
    let rounded = (secs * 100.0).round() / 100.0;
    format!("{rounded} s")
}

/// Seconds as written to a file: to the millisecond, so a length set as
/// 0.1 is not written as 0.10000000149.
fn file_seconds(secs: f32) -> f64 {
    (secs as f64 * 1000.0).round() / 1000.0
}

/// How long a save waits for another Airsplice tool to finish saving the
/// same file before it gives up and says so.
pub(super) const SAVE_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// The playlist as it was when a save was asked for, and where it goes.
struct SaveJob {
    path: PathBuf,
    entries: Vec<PathBuf>,
    entry_dissolve: Vec<Option<f32>>,
    name: Option<String>,
}

/// Saves waiting for, and in, the background.
#[derive(Default)]
pub(super) struct FileSaves {
    queue: VecDeque<SaveJob>,
    /// Closes when the save in the background is done.
    running: Option<async_channel::Receiver<()>>,
}

impl FileSaves {
    /// Resolves when the save now in the background is done (at once when
    /// there is none); what is queued behind it is not waited for.
    pub(super) fn finished(&self) -> impl std::future::Future<Output = ()> + use<> {
        let running = self.running.clone();
        async move {
            if let Some(running) = running {
                let _ = running.recv().await;
            }
        }
    }
}

impl Show {
    /// Write the playlist as it is now to `path`, adding the extension when
    /// it has none, in the background; the notice says how it went, and
    /// the playlist's file becomes `path` once it is written.
    pub(super) fn save_playlist_to(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.saves.queue.push_back(SaveJob {
            path: path.to_path_buf(),
            entries: self.playlist.entries.clone(),
            entry_dissolve: self.playlist.entry_dissolve.clone(),
            name: self.playlist.name.clone(),
        });
        self.start_next_save(cx);
    }

    fn start_next_save(&mut self, cx: &mut Context<Self>) {
        if self.saves.running.is_some() {
            return;
        }
        let Some(job) = self.saves.queue.pop_front() else { return };
        let (done, running) = async_channel::bounded::<()>(1);
        self.saves.running = Some(running);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_spawn(async move {
                    let _done = done;
                    job.write(|d| executor.timer(d)).await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saves.running = None;
                match written {
                    Ok(path) => {
                        this.playlist.file = Some(path);
                        this.notice = None;
                    }
                    Err(e) => this.notice = Some(format!("Not saved: {e}")),
                }
                this.start_next_save(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

impl MediaPlayer {
    pub(super) fn save_playlist(&mut self, _: &SavePlaylist, window: &mut Window, cx: &mut Context<Self>) {
        if self.show.read(cx).playlist.entries.is_empty() {
            self.show.update(cx, |s, _| s.notice = Some("The playlist is empty".into()));
            cx.notify();
            return;
        }
        let (folder, name) = match &self.show.read(cx).playlist.file {
            Some(file) => (file.parent().map(Path::to_path_buf), file_name(file)),
            None => (self.show.read(cx).playlist.entries[0].parent().map(Path::to_path_buf), format!("Playlist.{}", airsplice_file::EXTENSION)),
        };
        let folder = folder.filter(|f| f.is_dir()).or_else(dirs::home_dir).unwrap_or_default();
        let rx = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.show.update(cx, |s, cx| s.save_playlist_to(&path, cx));
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl SaveJob {
    /// Write the copy to its path, adding the extension when it has none.
    /// The file written, or why not.
    async fn write<S, F>(self, sleep: S) -> Result<PathBuf, String>
    where
        S: FnMut(Duration) -> F,
        F: std::future::Future<Output = ()>,
    {
        let path = if is_airsplice_file(&self.path) {
            self.path.clone()
        } else {
            let mut named = self.path.as_os_str().to_owned();
            named.push(".");
            named.push(airsplice_file::EXTENSION);
            PathBuf::from(named)
        };
        let name = file_name(&path);
        let folder = path.parent().ok_or_else(|| format!("{name} has no folder"))?;
        // Playlist paths are canonical; so is the folder they are made
        // relative to.
        let folder = airsplice_file::canonical(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let path = folder.join(path.file_name().ok_or_else(|| format!("{name} has no name"))?);
        // Over an existing file, what other tools wrote in it stays. One
        // that cannot be read is left alone rather than lose its contents.
        let _lock = airsplice_file::Lock::take_within_async(&path, SAVE_LOCK_TIMEOUT, sleep).await.map_err(|e| format!("{name}: {e}"))?;
        // The other tools' sections are carried over as the text they
        // are, unread.
        let mut player = match airsplice_file::read_player(&path) {
            Ok(player) => player.unwrap_or_default(),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
            Err(e) => return Err(format!("{name} is not readable as a playlist ({e}), so it was left alone")),
        };
        let old = player.playlist.take().unwrap_or_default();
        // Keys other tools set on an entry stay with that entry's file.
        let mut extras: Vec<(PathBuf, _)> = old
            .entries
            .into_iter()
            .filter(|e| !e.other.is_empty())
            .map(|e| {
                let file = e.resolve(&folder);
                (airsplice_file::canonical(&file).unwrap_or(file), e.other)
            })
            .collect();
        let entries = self
            .entries
            .iter()
            .zip(&self.entry_dissolve)
            .map(|(file, dissolve)| Entry {
                path: relative_path(file, &folder),
                dissolve: dissolve.map(file_seconds),
                other: extras.iter().position(|(f, _)| f == file).map(|i| extras.remove(i).1).unwrap_or_default(),
            })
            .collect();
        // Lengths are written per entry, so the playlist-wide one (already
        // given to each of its entries when opened) is not kept.
        player.playlist = Some(FilePlaylist { name: self.name, dissolve: None, entries, other: old.other });
        airsplice_file::write_player(&path, &player).map_err(|e| format!("{name}: {e}"))?;
        Ok(path)
    }
}
