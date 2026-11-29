//! Sharing: outputs to other apps and the network, set up in the settings.

use super::*;
use crate::output::{Kind, Picture, Sink};

/// A picture's size and its middle pixel (BGR).
type Seen = ((u32, u32), [u8; 3]);

/// What the test output was given.
static GOT: std::sync::Mutex<Vec<Seen>> = std::sync::Mutex::new(Vec::new());

struct Recorder;

impl Sink for Recorder {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        let i = ((h / 2 * w + w / 2) * 4) as usize;
        let b = p.image.bgra();
        GOT.lock().unwrap().push(((w, h), [b[i], b[i + 1], b[i + 2]]));
    }
}

#[gpui::test]
fn an_output_switched_on_in_the_settings_gets_the_picture_at_its_size(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("sharing");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, _| v.sharing.enable(|_, _| Ok(Box::new(Recorder)), None));
    view.update_in(vcx, |v, window, cx| v.open_settings(&OpenSettings, window, cx));
    view.update_in(vcx, |v, window, cx| v.settings_tab(settings::SettingsTab::Outputs, window, cx));
    vcx.run_until_parked();
    let click = |vcx: &mut gpui::VisualTestContext, what: &'static str| {
        let at = vcx.debug_bounds(what).unwrap_or_else(|| panic!("no {what}")).center();
        vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    click(vcx, "sharing-omt");
    assert_eq!(view.read_with(vcx, |v, _| v.sharing.chosen.clone()), vec![Kind::Omt]);
    assert!(view.read_with(vcx, |v, _| v.snapshot(false).sharing.omt), "saved");
    // Left on the size row: 720p.
    view.update_in(vcx, |v, window, cx| {
        let ix = settings::RowMap { screens: v.screens(window, cx).len() }.sharing();
        v.settings_select(ix);
        v.settings_adjust(-1, window, cx);
    });
    assert_eq!(view.read_with(vcx, |v, _| v.snapshot(false).sharing.width), 1280);

    // The 16x9 slide arrives scaled to fill the canvas.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
        if GOT.lock().unwrap().iter().any(|(size, _)| *size == (1280, 720)) {
            break;
        }
        assert!(Instant::now() < deadline, "no picture reached the output");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (_, middle) = *GOT.lock().unwrap().iter().rev().find(|(size, _)| *size == (1280, 720)).unwrap();
    // The first slide is RGB (0, 90, 90): BGR (90, 90, 0).
    assert_eq!(middle, [90, 90, 0]);

    // Off: it stops.
    click(vcx, "sharing-omt");
    assert!(view.read_with(vcx, |v, _| !v.sharing.running()));
    let _ = std::fs::remove_dir_all(dir);
}

/// How many outputs the test opener started, and under which name last.
static STARTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[gpui::test]
fn a_playlists_name_is_what_its_outputs_share_as(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("sharing-name");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, _| {
        v.sharing.enable(
            |_, name| {
                STARTED.lock().unwrap().push(name.to_string());
                Ok(Box::new(Recorder))
            },
            None,
        )
    });
    view.update_in(vcx, |v, _, cx| v.toggle_sharing(Kind::Omt, cx));
    assert_eq!(STARTED.lock().unwrap().last().map(String::as_str), Some("AirSplice Player"), "the player's own name at first");
    view.update_in(vcx, |v, window, cx| v.open_settings(&OpenSettings, window, cx));
    view.update_in(vcx, |v, window, cx| v.settings_tab(settings::SettingsTab::Outputs, window, cx));
    vcx.run_until_parked();

    // Click the name and type one; Enter keeps it.
    let at = vcx.debug_bounds("sharing-name").expect("the name field").center();
    vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
    vcx.simulate_click(at, gpui::Modifiers::none());
    vcx.simulate_keystrokes("s t a g e backspace e");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, _| v.playlist.name.clone()), Some("stage".into()));
    assert_eq!(view.read_with(vcx, |v, _| v.sharing.name.name.clone()), "stage");
    assert_eq!(STARTED.lock().unwrap().last().map(String::as_str), Some("stage"), "the running output started again under it");
    assert_eq!(view.read_with(vcx, |v, _| v.snapshot(false).playlist_name), Some("stage".into()), "kept in the session");

    // Saved with the playlist, and back when it is opened again.
    let file = dir.join("named.airsplice");
    view.update_in(vcx, |v, _, _| v.save_playlist_to(&file));
    view.update_in(vcx, |v, window, cx| v.clear_playlist(&ClearPlaylist, window, cx));
    assert_eq!(view.read_with(vcx, |v, _| (v.playlist.name.clone(), v.sharing.name.name.clone())), (None, "AirSplice Player".into()), "a cleared playlist has no name");
    view.update_in(vcx, |v, window, cx| v.add_paths(std::slice::from_ref(&file), window, cx));
    assert_eq!(view.read_with(vcx, |v, _| (v.playlist.name.clone(), v.sharing.name.name.clone())), (Some("stage".into()), "stage".into()));
    let _ = std::fs::remove_dir_all(dir);
}
