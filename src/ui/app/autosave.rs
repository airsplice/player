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
}

impl Autosave {
    pub(super) fn new(store: Option<SessionStore>) -> Self {
        Self { store, saved: None, saved_at: Instant::now() }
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
        if let Err(e) = store.save(&snapshot) {
            log::warn!("saving session: {e:#}");
        }
        self.saved = Some(snapshot);
        self.saved_at = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
