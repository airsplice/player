//! Saving the session as it changes.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::super::session::{Session, SessionStore};

/// How often the session is saved at most, unless forced.
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

pub(super) struct Autosave {
    /// Where the session is saved; `None` saves nothing (tests).
    store: Option<SessionStore>,
    /// The session as last saved (or restored), and which write that was.
    pub(super) saved: Option<Session>,
    saved_by: u64,
    saved_at: Instant,
    /// Why the last save failed, until one works: shown in the status bar,
    /// since a session that is not saved is a show that will not come back
    /// as it was left.
    pub(super) failed: Option<String>,
    /// The session file found at launch was not used and has been set
    /// aside: what the status bar says about it, for as long as the app
    /// runs, since the show did not come back and the operator must know
    /// where it went.
    pub(super) set_aside: Option<String>,
    /// The session being written in the background, and which write it is.
    writing: Option<(u64, Session)>,
    /// Counts the writes asked for.
    writes: u64,
    /// The newest write made, or being made by whoever holds the lock.
    /// Writes take it for as long as they write, so two never overlap,
    /// and one that comes to it after a newer has been made does nothing.
    newest: Arc<Mutex<u64>>,
}

/// One write of the session file, to be made on any thread.
pub(super) struct Write {
    store: SessionStore,
    session: Session,
    seq: u64,
    newest: Arc<Mutex<u64>>,
}

impl Write {
    /// Write the session, unless a newer one has been written since this
    /// was asked for (quitting writes the last one itself).
    pub(super) fn run(&self) -> Result<(), String> {
        let mut newest = self.newest.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.seq < *newest {
            return Ok(());
        }
        *newest = self.seq;
        self.store.save(&self.session).map_err(|e| format!("{e:#}"))
    }
}

impl Autosave {
    pub(super) fn new(store: Option<SessionStore>) -> Self {
        Self { store, saved: None, saved_by: 0, saved_at: Instant::now(), failed: None, set_aside: None, writing: None, writes: 0, newest: Arc::default() }
    }

    /// Whether to save now: there is somewhere to save, and `force`, or
    /// the last save was a while ago and is not still being written.
    pub(super) fn due(&self, force: bool) -> bool {
        self.store.is_some() && (force || (self.writing.is_none() && self.saved_at.elapsed() >= SAVE_INTERVAL))
    }

    /// The write that saves `snapshot`, if it differs from what was saved
    /// last.
    fn write(&mut self, snapshot: &Session) -> Option<Write> {
        let store = self.store.clone()?;
        if self.saved.as_ref() == Some(snapshot) {
            return None;
        }
        self.writes += 1;
        // Tried again at the next interval if it fails.
        self.saved_at = Instant::now();
        Some(Write { store, session: snapshot.clone(), seq: self.writes, newest: self.newest.clone() })
    }

    /// Save `snapshot` here and now if it differs from what was saved
    /// last, waiting for a write under way in the background to finish
    /// first: for quitting, when the session must be on disk on return.
    pub(super) fn save(&mut self, snapshot: Session) {
        let Some(write) = self.write(&snapshot) else { return };
        let result = write.run();
        self.wrote(write.seq, snapshot, result);
    }

    /// The write to make in the background to save `snapshot`, if it
    /// differs from what was saved last; [`Self::finished`] takes how it
    /// went.
    pub(super) fn begin(&mut self, snapshot: Session) -> Option<Write> {
        let write = self.write(&snapshot)?;
        self.writing = Some((write.seq, snapshot));
        Some(write)
    }

    /// The write begun in the background is done.
    pub(super) fn finished(&mut self, result: Result<(), String>) {
        if let Some((seq, snapshot)) = self.writing.take() {
            self.wrote(seq, snapshot, result);
        }
    }

    fn wrote(&mut self, seq: u64, snapshot: Session, result: Result<(), String>) {
        // Overtaken by a newer save: that one's outcome stands.
        if seq < self.saved_by {
            return;
        }
        match result {
            Ok(()) => {
                (self.saved, self.saved_by) = (Some(snapshot), seq);
                self.failed = None;
            }
            // `saved` stays as it was, so the session still counts as changed.
            Err(why) => {
                if self.failed.as_ref() != Some(&why) {
                    log::warn!("saving session: {why}");
                }
                self.failed = Some(why);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_that_fails_is_kept_to_show_and_tried_again() {
        let dir = std::env::temp_dir().join(format!("airsplice-player-autosave-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A file where the session's folder should be: nothing can be written in it.
        std::fs::write(dir.join("blocked"), b"x").unwrap();
        let path = dir.join("blocked").join("session.json");
        let mut a = Autosave::new(Some(SessionStore::new(path)));
        a.save(Session::default());
        assert!(a.failed.is_some(), "the failure is kept for the status bar");
        assert!(a.saved.is_none(), "and the session still counts as unsaved");
        // Once the folder can be written, the same session is saved.
        std::fs::remove_file(dir.join("blocked")).unwrap();
        a.save(Session::default());
        assert!(a.failed.is_none() && a.saved.is_some());
        assert!(dir.join("blocked").join("session.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The tick's saves are written in the background. Quitting right
    /// after a change writes the session as it is then, and the older
    /// write still on its way does not put the older session back.
    #[test]
    fn a_save_at_quit_is_on_disk_and_is_not_undone_by_one_begun_before() {
        let dir = std::env::temp_dir().join(format!("airsplice-player-autosave-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = SessionStore::new(dir.join("session.json"));
        let mut a = Autosave::new(Some(store.clone()));
        let older = Session { volume: 0.25, ..Default::default() };
        let newer = Session { volume: 0.5, ..Default::default() };
        let background = a.begin(older).expect("a changed session is written");
        assert!(!a.due(false), "no second write while one is under way");
        assert!(!store.path().exists(), "nothing written on this thread");
        // Quit before the background write has run.
        assert!(a.due(true));
        a.save(newer.clone());
        assert_eq!(store.load().0.volume, 0.5, "on disk when save returns");
        // The older write runs late and does nothing.
        let result = background.run();
        a.finished(result);
        assert_eq!(store.load().0.volume, 0.5);
        assert_eq!(a.saved.as_ref(), Some(&newer), "and what counts as saved is the newer");

        // Left to itself the background write does the saving.
        let newest = Session { volume: 0.75, ..Default::default() };
        let background = a.begin(newest.clone()).unwrap();
        let result = background.run();
        a.finished(result);
        assert_eq!((store.load().0.volume, a.saved.as_ref()), (0.75, Some(&newest)));
        assert!(a.begin(newest).is_none(), "unchanged: nothing to write");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_changed_session_is_written() {
        let dir = std::env::temp_dir().join(format!("airsplice-player-autosave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session.json");
        let mut a = Autosave::new(Some(SessionStore::new(path.clone())));
        assert!(a.due(true) && !a.due(false), "not again within two seconds");
        a.save(Session::default());
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
        a.save(Session::default());
        assert!(!path.exists(), "unchanged: not written again");
        assert!(!Autosave::new(None).due(true), "nowhere to save");
        let _ = std::fs::remove_dir_all(dir);
    }
}
