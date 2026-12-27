//! The app's tests, on GPUI's test platform. Those of what plays make a
//! `Show` with no window and drive it (`show_until`); those of what is
//! drawn, clicked and typed drive the real view in a window through the
//! real keymap (`tick_until`). Shared helpers are here; the tests are in
//! one file per area.

use super::*;
use crate::ui::folders::{self, Stamp};
use crate::ui::perf;
use crate::ui::tree::{self, Row};
use gpui::{MouseButton, px};

mod displays;
mod engine;
mod opening;
mod performance;
mod playback;
mod playlist_pane;
mod remote_control;
mod restore;
mod settings_screen;
mod sharing;
mod tab_bar;
mod transitions;
mod watched_folders;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Run the view's tick until `done` holds, within a bounded budget.
/// Files being opened in the background are opened as it goes (on the
/// test platform background work runs only when asked to).
fn tick_until(view: &gpui::Entity<MediaPlayer>, cx: &mut gpui::VisualTestContext, what: &str, done: impl Fn(&Show) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    cx.run_until_parked();
    while !view.read_with(cx, |v, cx| done(v.show.read(cx))) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        view.update_in(cx, |v, window, cx| v.tick(window, cx));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The same for a show with no window: its own part of the tick is run
/// until `done` holds, within the same bound.
fn show_until(show: &gpui::Entity<Show>, cx: &mut gpui::TestAppContext, what: &str, done: impl Fn(&Show) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    cx.run_until_parked();
    while !show.read_with(cx, |v, _| done(v)) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        show.update(cx, |v, cx| v.tick(cx));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn parked(v: &Show, ix: usize) -> &Loaded {
    v.tabs.open[ix].parked.as_ref().expect("a background tab")
}

/// A fresh folder under the temp dir, by its canonical path (what the
/// playlist stores; on macOS `/var` is really `/private/var`).
fn media_folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("airsplice-player-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(dir).unwrap()
}

/// Copy a fixture into `dir` as `name`, dated an hour ago so it counts
/// as completely written.
fn put(dir: &Path, name: &str, fixture_name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::copy(fixture(fixture_name), &path).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
    path
}

fn names(v: &Show) -> Vec<String> {
    v.playlist.entries.iter().map(|p| file_name(p)).collect()
}

fn output_windows(view: &gpui::Entity<MediaPlayer>, cx: &mut gpui::VisualTestContext) -> Vec<WindowHandle<OutputView>> {
    view.read_with(cx, |v, _| v.outputs.open.iter().map(|o| o.window).collect())
}

/// GPUI's test platform has one display, the one the window is on.
fn test_display(view: &gpui::Entity<MediaPlayer>, cx: &mut gpui::VisualTestContext) -> String {
    view.update_in(cx, |v, window, cx| v.screens(window, cx))[0].uuid.clone()
}

/// Three one-colour stills in a fresh folder.
fn slides(name: &str) -> (PathBuf, Vec<PathBuf>) {
    let dir = crate::media::picture::tests::temp_dir(name);
    let paths = (0..3)
        .map(|i| {
            let p = dir.join(format!("slide{i}.png"));
            image::RgbaImage::from_pixel(16, 9, image::Rgba([40 * i as u8, 90, 90, 255])).save(&p).unwrap();
            p
        })
        .collect();
    (dir, paths)
}
