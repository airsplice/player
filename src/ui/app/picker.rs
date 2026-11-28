//! The command palette and the file finder: what was typed, the matches
//! and which is selected.

use gpui::{Action, Keystroke, SharedString};

use super::super::format::file_name;
use super::super::fuzzy::{self, fuzzy_match};
use super::playlist::Playlist;
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PickerKind {
    Commands,
    Files,
}

pub(super) struct Picker {
    pub(super) kind: PickerKind,
    pub(super) query: String,
    pub(super) selected: usize,
}

pub(super) struct PickerItem {
    pub(super) label: SharedString,
    pub(super) positions: Vec<usize>,
    pub(super) detail: Option<SharedString>,
    pub(super) target: PickerTarget,
}

pub(super) enum PickerTarget {
    Action(Box<dyn Action>),
    Track(usize),
}

fn commands() -> Vec<(&'static str, Box<dyn Action>)> {
    vec![
        ("Play / Pause", Box::new(PlayPause)),
        ("Next Track", Box::new(NextTrack)),
        ("Previous Track", Box::new(PreviousTrack)),
        ("Seek Forward 5 Seconds", Box::new(SeekForward)),
        ("Seek Backward 5 Seconds", Box::new(SeekBackward)),
        ("Volume Up", Box::new(VolumeUp)),
        ("Volume Down", Box::new(VolumeDown)),
        ("Toggle Mute", Box::new(ToggleMute)),
        ("Cycle Repeat Mode", Box::new(CycleRepeat)),
        ("Toggle Autoplay", Box::new(ToggleAutoplay)),
        ("Open Files…", Box::new(OpenFiles)),
        ("Save Playlist…", Box::new(SavePlaylist)),
        ("Toggle Playlist Panel", Box::new(ToggleSidebar)),
        ("Toggle Info Panel", Box::new(ToggleInfoPanel)),
        ("Toggle Full Screen", Box::new(ToggleFullscreen)),
        ("Toggle Outputs", Box::new(ToggleOutputs)),
        ("Settings", Box::new(OpenSettings)),
        ("Find in Playlist", Box::new(FileFinder)),
        ("Stop", Box::new(Stop)),
        ("Close Tab", Box::new(CloseTab)),
        ("Next Tab", Box::new(NextTab)),
        ("Previous Tab", Box::new(PreviousTab)),
        ("Clear Playlist", Box::new(ClearPlaylist)),
        ("Quit", Box::new(Quit)),
    ]
}

impl Picker {
    pub(super) fn new(kind: PickerKind) -> Self {
        Self { kind, query: String::new(), selected: 0 }
    }

    /// The matches for what was typed: commands, with the keys each is
    /// bound to (`keys`), or playlist entries. Best first once something
    /// is typed.
    pub(super) fn items(&self, playlist: &Playlist, keys: impl Fn(&dyn Action) -> String) -> Vec<PickerItem> {
        let mut items: Vec<(i32, PickerItem)> = match self.kind {
            PickerKind::Commands => commands()
                .into_iter()
                .filter_map(|(label, action)| {
                    let m = fuzzy_match(&self.query, label)?;
                    let keys = keys(action.as_ref());
                    let detail = (!keys.is_empty()).then(|| keys.into());
                    Some((
                        m.score,
                        PickerItem { label: label.into(), positions: m.positions, detail, target: PickerTarget::Action(action) },
                    ))
                })
                .collect(),
            PickerKind::Files => playlist
                .entries
                .iter()
                .enumerate()
                .filter_map(|(ix, path)| {
                    let name = playlist.display_name(path);
                    let m = fuzzy_match(&self.query, &name).or_else(|| {
                        // Also find tracks by file name; no highlight then.
                        fuzzy_match(&self.query, &file_name(path)).map(|m| fuzzy::Match { positions: Vec::new(), ..m })
                    })?;
                    let artist = playlist.summaries.get(path).and_then(|s| s.artist.clone());
                    let detail = artist.or_else(|| path.parent().map(|p| p.display().to_string())).map(Into::into);
                    Some((m.score, PickerItem { label: name.into(), positions: m.positions, detail, target: PickerTarget::Track(ix) }))
                })
                .collect(),
        };
        if !self.query.is_empty() {
            items.sort_by_key(|(score, _)| -score);
        }
        items.into_iter().map(|(_, item)| item).collect()
    }

    /// Move the selection up (`by` < 0) or down through `len` matches,
    /// wrapping. Whether it moved.
    pub(super) fn step(&mut self, by: isize, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let by = if by < 0 { len - 1 } else { 1 };
        self.selected = (self.selected + by) % len;
        true
    }

    /// Type `ks` into the query: a character, or Backspace. Whether it was
    /// typed.
    pub(super) fn type_key(&mut self, ks: &Keystroke) -> bool {
        if ks.modifiers.control || ks.modifiers.platform {
            return false;
        }
        if ks.key == "backspace" {
            self.query.pop();
        } else if let Some(ch) = ks.key_char.as_ref().filter(|c| !c.chars().any(char::is_control)) {
            self.query.push_str(ch);
        } else {
            return false;
        }
        self.selected = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A key as typed, with the character it types.
    fn typed(key: &str) -> Keystroke {
        Keystroke { key_char: Some(key.into()), ..Keystroke::parse(key).unwrap() }
    }

    #[test]
    fn the_file_finder_matches_titles_and_file_names_best_first() {
        let mut playlist = Playlist::default();
        for name in ["intro.mp4", "tone.mp3", "outro.mp4"] {
            playlist.entries.push(PathBuf::from(format!("/show/{name}")));
            playlist.entry_dissolve.push(None);
        }
        playlist.summaries.insert(playlist.entries[1].clone(), crate::media::Summary { title: Some("Test Tone".into()), ..Default::default() });
        let mut picker = Picker::new(PickerKind::Files);
        assert_eq!(picker.items(&playlist, |_| String::new()).len(), 3, "everything before typing");
        for key in ["t", "o", "n", "e"] {
            assert!(picker.type_key(&typed(key)));
        }
        let items = picker.items(&playlist, |_| String::new());
        assert_eq!(items[0].label.as_ref(), "Test Tone", "found by its title");
        assert!(matches!(items[0].target, PickerTarget::Track(1)));
        assert!(picker.step(-1, items.len()) && picker.selected == items.len() - 1, "wraps to the last");
        assert!(picker.type_key(&Keystroke::parse("backspace").unwrap()));
        assert_eq!((picker.query.as_str(), picker.selected), ("ton", 0));
        assert!(!picker.type_key(&Keystroke::parse("cmd-a").unwrap()), "shortcuts are not typed");
        assert!(!picker.step(1, 0));
    }

    #[test]
    fn the_palette_shows_each_commands_keys() {
        let picker = Picker::new(PickerKind::Commands);
        let items = picker.items(&Playlist::default(), |_| "K".into());
        assert_eq!(items.len(), commands().len());
        assert!(items.iter().all(|i| i.detail.as_ref().is_some_and(|d| d.as_ref() == "K")));
    }
}
