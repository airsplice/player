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
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.sharing.enable(|_, _| Ok(Box::new(Recorder)), None)));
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
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).sharing.chosen.clone()), vec![Kind::Omt]);
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).sharing.omt), "saved");
    // Left on the size row: 720p.
    view.update_in(vcx, |v, window, cx| {
        let ix = settings::RowMap { screens: v.screens(window, cx).len() }.sharing();
        v.settings_select(ix);
        v.settings_adjust(-1, window, cx);
    });
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).sharing.width), 1280);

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
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).sharing.running()));
    let _ = std::fs::remove_dir_all(dir);
}

/// How many outputs the test opener started, and under which name last.
static STARTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[gpui::test]
fn a_playlists_name_is_what_its_outputs_share_as(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("sharing-name");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.sharing.enable(
            |_, name| {
                STARTED.lock().unwrap().push(name.to_string());
                Ok(Box::new(Recorder))
            },
            None,
        ));
    });
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.toggle_sharing(Kind::Omt, cx));
        v.show.update(cx, |s, _| s.sharing.settle());
    });
    assert_eq!(STARTED.lock().unwrap().last().map(String::as_str), Some("Airsplice Player"), "the player's own name at first");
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
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).playlist.name.clone()), Some("stage".into()));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).sharing.name.name.clone()), "stage");
    // It starts again once the old one has closed, which the window does
    // not wait for.
    let deadline = Instant::now() + Duration::from_secs(5);
    while STARTED.lock().unwrap().last().map(String::as_str) != Some("stage") {
        assert!(Instant::now() < deadline, "the running output did not start again under the new name");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).playlist_name), Some("stage".into()), "kept in the session");

    // Saved with the playlist, and back when it is opened again.
    let file = dir.join("named.airsplice");
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&file, cx)));
    vcx.run_until_parked();
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.clear_playlist(cx)));
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).playlist.name.clone(), v.show.read(cx).sharing.name.name.clone())), (None, "Airsplice Player".into()), "a cleared playlist has no name");
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.add_paths(std::slice::from_ref(&file), cx)));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).playlist.name.clone(), v.show.read(cx).sharing.name.name.clone())), (Some("stage".into()), "stage".into()));
    let _ = std::fs::remove_dir_all(dir);
}

/// A picture the video test's output was given: its size, its middle
/// pixel (BGR), and the luma there if it came as planes.
type SeenVideo = ((u32, u32), [u8; 3], Option<u8>);

static GOT_VIDEO: std::sync::Mutex<Vec<SeenVideo>> = std::sync::Mutex::new(Vec::new());

struct VideoRecorder;

impl Sink for VideoRecorder {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        let middle = (h / 2 * w + w / 2) as usize;
        let b = p.image.bgra();
        let luma = p.image.planes().map(|planes| planes.y[middle]);
        GOT_VIDEO.lock().unwrap().push(((w, h), [b[middle * 4], b[middle * 4 + 1], b[middle * 4 + 2]], luma));
    }
}

/// HD video is BT.709, which is what outputs that send planes carry: where
/// it is decoded to planes (Linux) it reaches the output as planes, fitted
/// to the canvas or as it is, and everywhere in its own colours.
#[gpui::test]
fn hd_video_reaches_an_output_in_its_colours_at_any_canvas_size(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("hd_h264.mp4")], None, window, cx));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.sharing.enable(|_, _| Ok(Box::new(VideoRecorder)), None));
        v.show.update(cx, |s, _| s.sharing.toggle(Kind::Omt));
    });
    // The latest picture of `size` that is not the black before the video's
    // first frame.
    let latest = |size: (u32, u32)| GOT_VIDEO.lock().unwrap().iter().rev().find(|(s, bgr, _)| *s == size && *bgr != [0, 0, 0]).copied();
    // The fixture is RGB (32, 96, 192) throughout, luma 93.
    let check = |(size, bgr, luma): SeenVideo| {
        for (got, want) in bgr.iter().zip([192u8, 96, 32]) {
            assert!(got.abs_diff(want) <= 6, "{bgr:?} at {size:?}");
        }
        if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            assert!(luma.is_some_and(|y| y.abs_diff(93) <= 2), "planes with luma 93 at {size:?}, not {luma:?}");
        }
    };

    // On the 1080p canvas the 720p video is scaled up.
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).sharing.size), (1920, 1080));
    tick_until(&view, vcx, "the video on the canvas", |_| latest((1920, 1080)).is_some());
    check(latest((1920, 1080)).unwrap());

    // On a canvas of its own size it goes as it is.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.sharing.step_size(-1)));
    tick_until(&view, vcx, "the video at its own size", |_| latest((1280, 720)).is_some());
    check(latest((1280, 720)).unwrap());

    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.sharing.toggle(Kind::Omt)));
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).sharing.running()));
}

/// When each picture the unticked test's output was given was due, and
/// its middle pixel (BGR).
static GOT_UNTICKED: std::sync::Mutex<Vec<(Instant, [u8; 3])>> = std::sync::Mutex::new(Vec::new());

struct Unticked;

impl Sink for Unticked {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        let middle = ((h / 2 * w + w / 2) * 4) as usize;
        let b = p.image.bgra();
        GOT_UNTICKED.lock().unwrap().push((p.at, [b[middle], b[middle + 1], b[middle + 2]]));
    }
}

/// The window is never ticked and never drawn here, as when its thread is
/// stuck: the video's frames still reach the output, in time order.
#[gpui::test]
fn a_window_that_never_ticks_still_feeds_its_outputs(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("hd_h264.mp4")], None, window, cx));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.sharing.enable(|_, _| Ok(Box::new(Unticked)), None));
        v.show.update(cx, |s, _| s.sharing.toggle(Kind::Omt));
    });
    // The fixture is RGB (32, 96, 192) throughout.
    let video = || GOT_UNTICKED.lock().unwrap().iter().filter(|(_, bgr)| bgr[0].abs_diff(192) <= 6 && bgr[2].abs_diff(32) <= 6).map(|(at, _)| *at).collect::<Vec<_>>();
    let deadline = Instant::now() + Duration::from_secs(5);
    while video().len() < 5 {
        assert!(Instant::now() < deadline, "{} of the video's frames reached the output with the window stuck", video().len());
        std::thread::sleep(Duration::from_millis(10));
    }
    let due = video();
    assert!(due.windows(2).all(|w| w[0] < w[1]), "each frame due after the one before");
    // The window took no part: it has not even picked up a frame.
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.is_none() && v.show.read(cx).shown.player.is_some()));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.sharing.toggle(Kind::Omt)));
}

struct Faulty;

impl Sink for Faulty {
    fn picture(&mut self, _: &Picture) {
        panic!("tripped by a test");
    }
}

/// An output's thread and the presenter's thread dying are both said in
/// the status bar, and the file on screen is held when no thread is left
/// to take its frames.
#[gpui::test]
fn a_dead_output_or_presenter_thread_is_said_in_the_status_bar(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("sharing-dies");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.sharing.enable(|_, _| Ok(Box::new(Faulty)), None));
        v.show.update(cx, |s, cx| s.toggle_sharing(Kind::Omt, cx));
    });
    tick_until(&view, vcx, "the output's death to be said", |v| !v.sharing.died.is_empty());
    let said = view.read_with(vcx, |v, cx| v.show.read(cx).problems()).unwrap_or_default();
    assert_eq!(said, "OMT output stopped: its thread failed");
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).sharing.running()));

    tick_until(&view, vcx, "the slide to show", |v| v.shown.player.as_ref().is_some_and(|p| !p.is_paused()));
    view.update_in(vcx, |v, _, cx| v.show.read(cx).presenter.trip());
    tick_until(&view, vcx, "the presenter's death to be noticed", |v| v.presenter_failed);
    let said = view.read_with(vcx, |v, cx| v.show.read(cx).problems()).unwrap_or_default();
    assert!(said.starts_with("Playback stopped: the presenter thread failed"), "{said}");
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().is_some_and(|p| p.is_paused())), "held, not left running unseen");
    let _ = std::fs::remove_dir_all(dir);
}
