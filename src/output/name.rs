//! The name this player shares under: its playlist's name, else
//! "AirSplice Player", numbered ("Stage Left 2") when another player on this
//! computer already shares under it (Syphon, Spout, OMT and NDI all need
//! names that differ, or receivers merge or mix up the players).
//!
//! Each running player holds a lock on a file for its number while it
//! lives; the system lets go of it when the player quits or crashes, so a
//! number is free again at once.

use std::fs::File;
use std::path::{Path, PathBuf};

/// A name, held while this lives.
pub struct Claimed {
    pub name: String,
    _lock: Option<File>,
}

/// `base` as it is, held by nobody (tests, and before the app claims one).
pub fn claim_none(base: &str) -> Claimed {
    Claimed { name: base.to_string(), _lock: None }
}

/// A file name for `base`'s locks: letters and digits kept, the rest `_`.
fn lock_stem(base: &str) -> String {
    base.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect()
}

/// Where the locks are: per user, in the temporary folder.
pub fn default_dir() -> PathBuf {
    std::env::temp_dir().join("airsplice-player-names")
}

/// The first of `base`, "`base` 2" and on that no other player in `dir`
/// holds. Without a usable folder it is `base`, held by nobody.
pub fn claim(dir: &Path, base: &str) -> Claimed {
    let stem = lock_stem(base);
    if std::fs::create_dir_all(dir).is_ok() {
        for n in 1..100u32 {
            let Ok(file) = File::options().create(true).truncate(false).write(true).open(dir.join(format!("{stem}-{n}.lock"))) else { break };
            if file.try_lock().is_ok() {
                let name = if n == 1 { base.to_string() } else { format!("{base} {n}") };
                return Claimed { name, _lock: Some(file) };
            }
        }
    }
    claim_none(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::NAME;

    #[test]
    fn each_player_gets_its_own_name_and_a_quit_one_frees_it() {
        let dir = std::env::temp_dir().join(format!("airsplice-player-names-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = claim(&dir, NAME);
        let second = claim(&dir, NAME);
        assert_eq!((first.name.as_str(), second.name.as_str()), ("AirSplice Player", "AirSplice Player 2"));
        let left = claim(&dir, "Stage Left");
        let left_too = claim(&dir, "Stage Left");
        assert_eq!((left.name.as_str(), left_too.name.as_str()), ("Stage Left", "Stage Left 2"), "each name is numbered on its own");
        drop(first);
        assert_eq!(claim(&dir, NAME).name, "AirSplice Player", "free again once that player has gone");
        let _ = std::fs::remove_dir_all(dir);
    }
}
