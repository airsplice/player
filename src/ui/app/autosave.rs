//! Saving the session as it changes.

use std::time::{Duration, Instant};

use super::super::session::{Session, SessionStore};

/// How often the session is saved at most, unless forced.
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

pub(super) struct Autosave {
    /// Where the session is saved; `None` saves nothing (tests).
    store: Option<SessionStore>,
    /// The session as last saved (or restored).
    pub(super) saved: Option<Session>,
    saved_at: Instant,
    /// Why the last save failed, until one works: shown in the status bar,
    /// since a session that is not saved is a show that will not come back
    /// as it was left.
    pub(super) failed: Option<String>,
}

impl Autosave {
    pub(super) fn new(store: Option<SessionStore>) -> Self {
        Self { store, saved: None, saved_at: Instant::now(), failed: None }
    }

    /// Whether to save now: there is somewhere to save, and the last save
    /// was a while ago or `force`.
    pub(super) fn due(&self, force: bool) -> bool {
        self.store.is_some() && (force || self.saved_at.elapsed() >= SAVE_INTERVAL)
    }

    /// Save `snapshot` if it differs from what was saved last.
    pub(super) fn save(&mut self, snapshot: Session) {
        let Some(store) = &self.store else { return };
        if self.saved.as_ref() == Some(&snapshot) {
            return;
        }
        // Tried again at the next interval if it fails: `saved` stays as
        // it was, so the session still counts as changed.
        self.saved_at = Instant::now();
        match store.save(&snapshot) {
            Ok(()) => {
                self.saved = Some(snapshot);
                self.failed = None;
            }
            Err(e) => {
                let why = format!("{e:#}");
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
