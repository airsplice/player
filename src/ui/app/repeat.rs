//! The repeat mode, and which playlist entry comes next by it.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Repeat {
    Off,
    All,
    One,
}

impl Repeat {
    pub(super) fn next(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
    pub(super) fn key(self) -> &'static str {
        match self {
            Repeat::Off => "off",
            Repeat::All => "all",
            Repeat::One => "one",
        }
    }
    pub(super) fn from_key(key: &str) -> Self {
        match key {
            "all" => Repeat::All,
            "one" => Repeat::One,
            _ => Repeat::Off,
        }
    }
    /// The entry that follows entry `ix` of `len` by this mode, when the
    /// playlist moves on; `None` if playback stops there or repeats the
    /// same entry.
    pub(super) fn after(self, ix: usize, len: usize) -> Option<usize> {
        match self {
            Repeat::All if len > 1 => Some((ix + 1) % len),
            Repeat::Off if ix + 1 < len => Some(ix + 1),
            _ => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Repeat::Off => "Repeat off",
            Repeat::All => "Repeat all",
            Repeat::One => "Repeat one",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_cycles_through_all_modes() {
        assert_eq!(Repeat::Off.next().next().next(), Repeat::Off);
    }

    #[test]
    fn what_comes_next_by_each_mode() {
        assert_eq!((Repeat::Off.after(0, 3), Repeat::Off.after(2, 3)), (Some(1), None), "off stops at the end");
        assert_eq!((Repeat::All.after(2, 3), Repeat::All.after(0, 1)), (Some(0), None), "all wraps; one entry repeats itself");
        assert_eq!(Repeat::One.after(0, 3), None);
        assert_eq!(Repeat::from_key(Repeat::All.key()), Repeat::All);
        assert_eq!(Repeat::from_key("nonsense"), Repeat::Off);
    }
}
