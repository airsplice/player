//! The playlist: its entries and their own dissolve lengths, the playlist
//! file it came from, the tags read for each entry, and the folders it
//! follows.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::super::folders::{self, Folders, Scan, Stamp};
use super::super::format::file_name;
use super::super::tree::{self, Row};
use super::playlist_file;
use crate::media::Summary;
use crate::media::picture::is_picture;

#[derive(Default)]
pub(super) struct Playlist {
    pub(super) entries: Vec<PathBuf>,
    /// Each entry's own dissolve length in seconds (0 cuts), from a
    /// playlist file; `None` follows the setting. Always as long as
    /// `entries`.
    pub(super) entry_dissolve: Vec<Option<f32>>,
    /// The playlist file last opened or saved, offered when saving again.
    pub(super) file: Option<PathBuf>,
    /// What a player with this playlist shares its outputs as; `None` for
    /// the player's own name. Saved in the playlist file.
    pub(super) name: Option<String>,
    /// Tags and durations for entries, filled in the background.
    pub(super) summaries: HashMap<PathBuf, Summary>,
    /// Folders added to the playlist, watched for files added later.
    pub(super) folders: Folders,
    /// Files in those folders the user removed; rescans leave them out.
    pub(super) removed_from_folders: BTreeSet<PathBuf>,
    /// Size and modification time of folder files when last seen, so a file
    /// that changes (a copy finishing) has its tags read again.
    pub(super) stamps: HashMap<PathBuf, Stamp>,
    /// Folders collapsed in the playlist pane. Sorted, for a stable
    /// session file.
    pub(super) collapsed: BTreeSet<PathBuf>,
}

/// What adding paths to the playlist takes from the disk, read off the
/// window's thread (see [`gather`]).
pub(super) struct Gathered {
    /// Each path, absolute, with its dissolve length, and for a folder
    /// the media files in it.
    items: Vec<(PathBuf, Option<f32>, Option<folders::Listing>)>,
    problems: Vec<String>,
    /// The last playlist file's name, if one was opened.
    name: Option<Option<String>>,
    /// The playlist file opened last, if one was.
    file: Option<Option<PathBuf>>,
}

/// Read what adding `paths` needs from the disk: playlist files are read
/// for their entries, paths are made absolute, and folders are walked for
/// the media in them. A folder can hold thousands of files on a slow
/// drive, so this is for a background thread; [`Playlist::take_in`] then
/// adds what it found.
pub(super) fn gather(paths: &[PathBuf]) -> Gathered {
    let playlist_file::Expanded { items, problems, name } = playlist_file::expand(paths);
    let file = paths.iter().rev().find(|p| airsplice_file::is_airsplice_file(p) && p.is_file()).map(|file| airsplice_file::canonical(file).ok());
    let items = items
        .into_iter()
        .map(|(p, dissolve)| {
            // Absolute paths, so the saved session works from any directory.
            let path = airsplice_file::canonical(&p).or_else(|_| std::path::absolute(&p)).unwrap_or(p);
            let listing = path.is_dir().then(|| folders::list(&path));
            (path, dissolve, listing)
        })
        .collect();
    Gathered { items, problems, name, file }
}

/// A change a rescan made to the entries, in the order it made them, so
/// whatever points at entries by number can follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Removed(usize),
    Inserted(usize),
}

impl Playlist {
    /// Add what [`gather`] found: files, folders (followed from then on)
    /// and the entries of playlist files, each with its dissolve length.
    /// What went wrong reading playlist files, for the status bar.
    pub(super) fn take_in(&mut self, gathered: Gathered) -> Vec<String> {
        if let Some(file) = gathered.file {
            self.file = file;
        }
        // Opening a playlist file brings its name.
        if let Some(name) = gathered.name {
            self.name = name;
        }
        // A folder's files already listed (the folder added twice) are not
        // added again.
        let mut present: HashSet<PathBuf> = self.entries.iter().cloned().collect();
        for (path, dissolve, listing) in gathered.items {
            if let Some(listing) = listing {
                // Adding a folder again brings back files removed from it.
                self.removed_from_folders.retain(|p| !p.starts_with(&path));
                self.folders.add(path);
                for (file, stamp) in listing.unwrap_or_default() {
                    // Still being written: the rescan this schedules adds it.
                    if !folders::settled(&stamp) {
                        self.folders.rescan_after(folders::SETTLE);
                        continue;
                    }
                    self.stamps.insert(file.clone(), stamp);
                    if present.insert(file.clone()) {
                        self.entries.push(file);
                        self.entry_dissolve.push(dissolve);
                    }
                }
            } else {
                // A file named on its own is added even if already listed.
                self.removed_from_folders.remove(&path);
                present.insert(path.clone());
                self.entries.push(path);
                self.entry_dissolve.push(dissolve);
            }
        }
        gathered.problems
    }

    /// Insert an entry at `ix`, following the setting for its dissolve.
    pub(super) fn insert(&mut self, ix: usize, path: PathBuf) {
        self.entries.insert(ix, path);
        self.entry_dissolve.insert(ix, None);
    }

    /// Remove entry `ix`; false when there is none.
    pub(super) fn remove(&mut self, ix: usize) -> bool {
        if ix >= self.entries.len() {
            return false;
        }
        self.entries.remove(ix);
        self.entry_dissolve.remove(ix);
        true
    }

    /// The user is removing entry `ix`. One inside a followed folder stays
    /// out when the folder is rescanned.
    pub(super) fn keep_out(&mut self, ix: usize) {
        if let Some(path) = self.entries.get(ix)
            && self.folders.contains(path)
        {
            self.removed_from_folders.insert(path.clone());
        }
    }

    /// Empty it, and stop following folders. Tags already read are kept.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.entry_dissolve.clear();
        self.file = None;
        self.name = None;
        self.folders.clear();
        self.removed_from_folders.clear();
        self.stamps.clear();
    }

    /// Entries whose tags have not been read, each marked as being read so
    /// it is not read twice.
    pub(super) fn take_unprobed(&mut self) -> Vec<PathBuf> {
        let mut todo: Vec<PathBuf> = self.entries.iter().filter(|p| !self.summaries.contains_key(*p)).cloned().collect();
        todo.dedup();
        // Placeholders stop the same file being probed twice.
        for p in &todo {
            self.summaries.insert(p.clone(), Summary::default());
        }
        todo
    }

    /// The playlist label: the tag title, else the file name.
    pub(super) fn display_name(&self, path: &Path) -> String {
        self.summaries.get(path).and_then(|s| s.title.clone()).unwrap_or_else(|| file_name(path))
    }

    /// How long an entry plays, once looked at: its own length, or for a
    /// still `still` (stills show for that long; none when they wait to be
    /// skipped).
    pub(super) fn entry_duration(&self, path: &Path, still: Option<f64>) -> Option<f64> {
        let s = self.summaries.get(path)?;
        s.duration.or_else(|| still.filter(|_| s.has_video && is_picture(path)))
    }

    /// Entry `ix`'s own dissolve length, if it has one (0 cuts).
    pub(super) fn own_dissolve(&self, ix: usize) -> Option<f32> {
        self.entry_dissolve.get(ix).copied().flatten()
    }

    /// The pane's rows: folders, then their entries, with collapsed
    /// folders' entries left out.
    pub(super) fn rows(&self) -> Vec<Row> {
        tree::rows(&self.entries, self.folders.roots(), &|f| self.collapsed.contains(f))
    }

    /// Collapse `folder` in the pane, or open it.
    pub(super) fn toggle_folder(&mut self, folder: PathBuf) {
        if !self.collapsed.remove(&folder) {
            self.collapsed.insert(folder);
        }
    }

    /// Open every collapsed folder `path` is in, so it is in view.
    pub(super) fn reveal(&mut self, path: &Path) {
        for folder in tree::ancestors_of(path, self.folders.roots()) {
            self.collapsed.remove(&folder);
        }
    }

    /// Bring the entries in line with a rescan of the followed folders:
    /// new files join next to their folder's other entries, in name order;
    /// files deleted from disk leave, unless `open` (in a tab). The changes
    /// made to the entries, in order, and whether anything changed.
    pub(super) fn apply_scan(&mut self, scan: Scan, open: &[PathBuf]) -> (Vec<Change>, bool) {
        let mut changes = Vec::new();
        let mut changed = false;
        for (root, listing) in scan.folders {
            // Missing or unreadable (an unmounted drive): leave it alone.
            let Some(files) = listing else { continue };
            // Cleared or replaced while the scan ran.
            if !self.folders.roots().contains(&root) {
                continue;
            }
            let on_disk: HashSet<&PathBuf> = files.iter().map(|(p, _)| p).collect();
            for ix in (0..self.entries.len()).rev() {
                let p = &self.entries[ix];
                if p.starts_with(&root) && !on_disk.contains(p) && !open.contains(p) && !p.exists() {
                    self.stamps.remove(p);
                    self.remove(ix);
                    changes.push(Change::Removed(ix));
                    changed = true;
                }
            }
            self.removed_from_folders.retain(|p| !p.starts_with(&root) || on_disk.contains(p));
            let present: HashSet<PathBuf> = self.entries.iter().cloned().collect();
            for (file, stamp) in files {
                // Still being written; `Folders` looks again shortly.
                if !folders::settled(&stamp) {
                    continue;
                }
                if self.stamps.insert(file.clone(), stamp).is_some_and(|old| old != stamp) {
                    // Changed since its tags were read.
                    self.summaries.remove(&file);
                    changed = true;
                }
                if present.contains(&file) || self.removed_from_folders.contains(&file) {
                    continue;
                }
                let ix = folders::insert_position(&self.entries, &root, &file);
                self.insert(ix, file);
                changes.push(Change::Inserted(ix));
                changed = true;
            }
        }
        (changes, changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(names: &[&str]) -> Playlist {
        let mut p = Playlist::default();
        for name in names {
            p.entries.push(PathBuf::from(format!("/media/{name}")));
            p.entry_dissolve.push(None);
        }
        p
    }

    #[test]
    fn entries_and_their_dissolve_lengths_stay_in_step() {
        let mut p = playlist(&["a.mp4", "b.mp4"]);
        p.entry_dissolve[1] = Some(0.5);
        p.insert(1, PathBuf::from("/media/new.mp4"));
        assert_eq!(p.entry_dissolve, [None, None, Some(0.5)]);
        assert_eq!(p.own_dissolve(2), Some(0.5));
        assert!(p.remove(0));
        assert!(!p.remove(5), "no entry 5");
        assert_eq!((p.entries.len(), p.entry_dissolve.len()), (2, 2));
        assert_eq!(p.own_dissolve(1), Some(0.5));
        assert_eq!(p.own_dissolve(9), None);
        p.clear();
        assert!(p.entries.is_empty() && p.entry_dissolve.is_empty());
    }

    #[test]
    fn entries_are_named_by_their_tags_and_timed_once_looked_at() {
        let mut p = playlist(&["song.mp3", "slide.png"]);
        let todo = p.take_unprobed();
        assert_eq!(todo, p.entries, "both to be read");
        assert!(p.take_unprobed().is_empty(), "not read twice");
        assert_eq!(p.display_name(&p.entries[0]), "song.mp3", "no title tag yet: file name");
        p.summaries.insert(p.entries[0].clone(), Summary { title: Some("A Song".into()), duration: Some(61.0), ..Default::default() });
        p.summaries.insert(p.entries[1].clone(), Summary { has_video: true, ..Default::default() });
        assert_eq!(p.display_name(&p.entries[0]), "A Song");
        assert_eq!(p.entry_duration(&p.entries[0], Some(10.0)), Some(61.0));
        assert_eq!(p.entry_duration(&p.entries[1], Some(10.0)), Some(10.0), "a still shows for the time stills show");
        assert_eq!(p.entry_duration(&p.entries[1], None), None, "until skipped: no time");
    }

    #[test]
    fn a_folder_collapses_and_opens_for_what_plays_in_it() {
        let mut p = playlist(&[]);
        p.toggle_folder(PathBuf::from("/media/sub"));
        assert!(p.collapsed.contains(Path::new("/media/sub")));
        p.toggle_folder(PathBuf::from("/media/sub"));
        assert!(p.collapsed.is_empty());
    }
}
