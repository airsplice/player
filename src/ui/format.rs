//! How times, rates, channel counts and file names read on screen.

use std::path::Path;

/// The last part of `path`, or all of it when it has none.
pub(super) fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

pub fn format_time(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A length (of a file, a playlist) as a time: as `format_time`, but one
/// shorter than a second shows as 0:01, never as nothing.
pub fn format_length(secs: f64) -> String {
    format_time(if secs > 0.0 && secs < 1.0 { 1.0 } else { secs })
}

pub(super) fn fmt_khz(rate: u32) -> String {
    let s = format!("{:.3}", rate as f64 / 1000.0);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub(super) fn channel_label(channels: usize) -> String {
    match channels {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} ch"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_formatting() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(59.9), "0:59");
        assert_eq!(format_time(61.0), "1:01");
        assert_eq!(format_time(3725.0), "1:02:05");
        assert_eq!(format_time(-3.0), "0:00");
        assert_eq!(format_length(0.8), "0:01", "under a second");
        assert_eq!(format_length(0.0), "0:00");
        assert_eq!(format_length(61.5), "1:01");
    }

    #[test]
    fn rates_and_channels() {
        assert_eq!(fmt_khz(48_000), "48");
        assert_eq!(fmt_khz(44_100), "44.1");
        assert_eq!(fmt_khz(22_050), "22.05");
        assert_eq!(fmt_khz(11_025), "11.025");
        assert_eq!(channel_label(6), "5.1");
        assert_eq!(channel_label(3), "3 ch");
    }

    #[test]
    fn a_file_name_is_the_last_part_of_its_path() {
        assert_eq!(file_name(Path::new("/music/a song.mp3")), "a song.mp3");
        assert_eq!(file_name(Path::new("/")), "/", "no last part: the whole path");
    }
}
