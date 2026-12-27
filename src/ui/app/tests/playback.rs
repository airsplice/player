//! Playing, pausing, moving through the playlist, stills and the stage.

use super::*;

/// Drives the real view through the real keymap on GPUI's test platform.
#[gpui::test]
fn keyboard_drives_the_player(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("video_only.mp4"), fixture("h264_mp3.mkv"), fixture("tagged.mp3")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    let state = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).shown.player.as_ref().map(|p| p.is_paused()), v.picker.as_ref().map(|p| p.query.clone())))
    };

    // The first file starts playing as soon as it is added.
    assert_eq!(state(cx), (Some(0), Some(false), None));
    cx.simulate_keystrokes("space");
    assert_eq!(state(cx).1, Some(true), "space pauses");
    cx.simulate_keystrokes("space");
    assert_eq!(state(cx).1, Some(false), "space resumes");

    cx.simulate_keystrokes("n");
    assert_eq!(state(cx).0, Some(1), "n plays the next track");
    cx.simulate_keystrokes("p");
    assert_eq!(state(cx).0, Some(0), "p near the start goes to the previous track");

    // Command palette: open, filter, run.
    cx.simulate_keystrokes("secondary-shift-p");
    assert_eq!(state(cx).2.as_deref(), Some(""), "palette opens");
    cx.simulate_keystrokes("n e x t space t");
    assert_eq!(state(cx).2.as_deref(), Some("next t"), "typing filters, space types a space");
    assert_eq!(state(cx).1, Some(false), "typing in the palette does not trigger player keys");
    cx.simulate_keystrokes("backspace");
    assert_eq!(state(cx).2.as_deref(), Some("next "));
    cx.simulate_keystrokes("enter");
    assert_eq!(state(cx), (Some(1), state(cx).1, None), "palette ran Next Track and closed");

    // File finder: jump to a track by name.
    cx.simulate_keystrokes("secondary-p");
    cx.simulate_keystrokes("t a g g");
    cx.simulate_keystrokes("enter");
    assert_eq!(state(cx).0, Some(2), "file finder played tagged.mp3");

    // Escape dismisses without running anything.
    cx.simulate_keystrokes("secondary-shift-p");
    cx.simulate_keystrokes("q u i t escape");
    assert_eq!(state(cx).2, None);
    assert_eq!(state(cx).0, Some(2));

    // Arrow keys move the palette selection; the selection wraps.
    cx.simulate_keystrokes("secondary-shift-p");
    cx.simulate_keystrokes("up");
    let len = view.update_in(cx, |v, window, cx| v.picker_items(window, cx).len());
    assert_eq!(view.read_with(cx, |v, _| v.picker.as_ref().unwrap().selected), len - 1);
    cx.simulate_keystrokes("escape");

    // Player keys.
    cx.simulate_keystrokes("r");
    assert_eq!(view.read_with(cx, |v, cx| v.show.read(cx).repeat), Repeat::All);
    cx.simulate_keystrokes("m");
    assert!(view.read_with(cx, |v, cx| v.show.read(cx).muted));
    cx.simulate_keystrokes("up");
    assert!(!view.read_with(cx, |v, cx| v.show.read(cx).muted), "raising the volume unmutes");
    let before = view.read_with(cx, |v, cx| v.show.read(cx).volume);
    cx.simulate_keystrokes("down down");
    let after = view.read_with(cx, |v, cx| v.show.read(cx).volume);
    assert!((before - after - 2.0 * VOLUME_STEP).abs() < 1e-6, "{before} -> {after}");

    // Panels.
    cx.simulate_keystrokes("secondary-b");
    assert!(!view.read_with(cx, |v, cx| v.show.read(cx).sidebar_open));
    cx.simulate_keystrokes("secondary-r");
    assert!(view.read_with(cx, |v, cx| v.show.read(cx).info_open));
}

#[gpui::test]
fn an_unplayable_file_shows_an_error_and_keeps_the_app_usable(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let bogus = std::env::temp_dir().join("airsplice-player-not-media.mp3");
    std::fs::write(&bogus, b"this is not audio").unwrap();
    let files = vec![bogus.clone(), fixture("video_only.mp4")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    let error = view.read_with(cx, |v, cx| v.show.read(cx).shown.error.clone()).expect("error shown");
    assert!(error.contains("airsplice-player-not-media.mp3"), "{error}");
    cx.simulate_keystrokes("n");
    assert!(view.read_with(cx, |v, cx| v.show.read(cx).shown.player.is_some() && v.show.read(cx).shown.error.is_none()));
    let _ = std::fs::remove_file(bogus);
}

#[gpui::test]
fn an_animated_gif_scrubs_in_the_player(cx: &mut gpui::TestAppContext) {
    use crate::media::picture::tests::{animated_gif, colour, temp_dir};
    cx.update(bind_keys);
    let dir = temp_dir("app");
    let gif = animated_gif(&dir);
    let (view, vcx) = cx.add_window_view({
        let gif = gif.clone();
        |window, cx| MediaPlayer::new(vec![gif], None, window, cx)
    });
    let shows = |i: usize| {
        let [r, g, b, a] = colour(i);
        move |v: &Show| v.shown.frame.as_ref().and_then(|f| f.as_bytes()).is_some_and(|px| px[..4] == [b, g, r, a])
    };
    tick_until(&view, vcx, "the first frame", shows(0));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().info().duration), Some(1.0), "a timeline, like a video");

    // Paused, then scrubbed: the frame on screen follows the seek bar.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.play_pause(cx)));
    for (target, frame) in [(0.65, 3), (0.35, 2), (0.15, 1)] {
        view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.seek_to(target, cx)));
        tick_until(&view, vcx, &format!("frame {frame} at {target}s"), shows(frame));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn stills_show_for_the_set_time_then_the_playlist_moves_on(cx: &mut gpui::TestAppContext) {
    use crate::media::picture::tests::temp_dir;
    cx.update(bind_keys);
    let dir = temp_dir("still-playlist");
    let still = dir.join("slide.png");
    image::RgbaImage::from_pixel(16, 9, image::Rgba([90, 90, 90, 255])).save(&still).unwrap();
    let (view, vcx) = cx.add_window_view({
        let files = vec![still.clone(), fixture("video_only.mp4")];
        |window, cx| MediaPlayer::new(files, None, window, cx)
    });
    tick_until(&view, vcx, "the still on screen", |v| v.shown.frame.is_some());
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).still_seconds, v.show.read(cx).shown.player.as_ref().unwrap().info().duration)), (10, Some(10.0)), "10 s by default");

    // Settings: the stills row is second; Left and Right change it by a
    // second, digits type it. Saved, and applied to the still on screen.
    vcx.simulate_keystrokes("secondary-, down right");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).still_seconds), 11);
    vcx.simulate_keystrokes("left left");
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).still_seconds, v.show.read(cx).snapshot(false).still_seconds)), (9, 9));
    vcx.simulate_keystrokes("4 7");
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).still_seconds, v.show.read(cx).shown.player.as_ref().unwrap().info().duration)), (47, Some(47.0)));
    vcx.simulate_keystrokes("backspace");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).still_seconds), 4);
    vcx.simulate_keystrokes("1 0 escape");
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).still_seconds, v.settings.is_none())), (410, true));

    // At 1 s the playlist moves on to the video by itself.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(1, cx)));
    tick_until(&view, vcx, "the playlist to move past the still", |v| v.tabs.current == Some(1));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().info().path.clone()), fixture("video_only.mp4"));

    // Until skipped: the still stays up.
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.set_still_seconds(0, cx));
        v.show.update(cx, |s, cx| s.play_index(0, cx));
    });
    tick_until(&view, vcx, "the still again", |v| v.shown.frame.is_some() && v.tabs.current == Some(0));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().info().duration), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn autoplay_decides_whether_the_playlist_moves_on(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("autoplay");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(1, cx)));
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).autoplay), "on by default");
    tick_until(&view, vcx, "the second slide", |v| v.tabs.current == Some(1));

    // Off (the playlist pane's switch): the slide ends and stays.
    vcx.run_until_parked();
    let switch = vcx.debug_bounds("pl-autoplay").expect("autoplay switch in the playlist pane").center();
    vcx.simulate_click(switch, gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).autoplay && !v.show.read(cx).snapshot(false).autoplay), "off, and saved");
    tick_until(&view, vcx, "the slide to end", |v| v.shown.ended);
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).tabs.current), Some(1), "stayed on it");

    // Repeat one still loops with autoplay off.
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.repeat = Repeat::One);
        v.show.update(cx, |s, cx| s.play_index(1, cx));
    });
    vcx.run_until_parked();
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1600) {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
        assert!(!view.read_with(vcx, |v, cx| v.show.read(cx).shown.ended), "repeat one stopped");
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_next_entry_is_preloaded_so_moving_on_is_instant(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("preload");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(2, cx)));
    // While the first slide shows, the second is opened and cued.
    tick_until(&view, vcx, "the next slide preloaded and cued", |v| {
        v.preloaded.as_ref().is_some_and(|(p, l)| *p == v.playlist.entries[1] && l.frame.is_some())
    });
    tick_until(&view, vcx, "the playlist to move on", |v| v.tabs.current == Some(1));
    // Its picture is on screen in the same tick: nothing was loaded.
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.is_some() && v.show.read(cx).shown.player.as_ref().is_some_and(|p| !p.is_paused())));
    // The preload moves on to the entry after.
    tick_until(&view, vcx, "the third slide preloaded", |v| v.preloaded.as_ref().is_some_and(|(p, _)| *p == v.playlist.entries[2]));

    // Nothing comes after the last entry (repeat off), so nothing is
    // preloaded; with autoplay off neither.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.play_index(2, cx)));
    vcx.run_until_parked();
    view.update_in(vcx, |v, window, cx| {
        v.show.update(cx, |s, _| s.opened_at = Instant::now() - Duration::from_secs(5));
        v.tick(window, cx);
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).preloaded.is_none() && v.show.read(cx).preloading.is_none()));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.autoplay = false);
        v.show.update(cx, |s, cx| s.play_index(0, cx));
    });
    vcx.run_until_parked();
    view.update_in(vcx, |v, window, cx| {
        v.show.update(cx, |s, _| s.opened_at = Instant::now() - Duration::from_secs(5));
        v.tick(window, cx);
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).preloaded.is_none() && v.show.read(cx).preloading.is_none()));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_double_click_on_the_video_leaves_playback_as_it_was(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], None, window, cx));
    tick_until(&view, vcx, "the first frame", |v| v.shown.frame.is_some());
    let paused = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
    // A restored or command-line file opens playing.
    for start_paused in [false, true] {
        view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().set_paused(start_paused)));
        view.update_in(vcx, |v, window, cx| v.stage_clicked(1, window, cx));
        assert_eq!(paused(vcx), !start_paused, "a single click toggles playback");
        view.update_in(vcx, |v, window, cx| v.stage_clicked(2, window, cx));
        assert_eq!(paused(vcx), start_paused, "the double-click undoes its first click");
    }
}

#[gpui::test]
fn a_portrait_picture_fits_inside_the_stage(cx: &mut gpui::TestAppContext) {
    use crate::media::picture::tests::temp_dir;
    cx.update(bind_keys);
    let dir = temp_dir("portrait");
    let tall = dir.join("tall.png");
    image::RgbaImage::from_pixel(90, 160, image::Rgba([200, 50, 50, 255])).save(&tall).unwrap();
    let (view, vcx) = cx.add_window_view({
        let tall = tall.clone();
        |window, cx| MediaPlayer::new(vec![tall], None, window, cx)
    });
    tick_until(&view, vcx, "the picture", |v| v.shown.frame.is_some());
    vcx.run_until_parked();
    let stage = vcx.debug_bounds("video").expect("stage");
    let frame = vcx.debug_bounds("video-frame").expect("frame image");
    // The image's box is the stage; ObjectFit::Contain then fits the
    // picture inside it (pillarboxed), instead of cropping it.
    assert_eq!(frame, stage, "image box {frame:?} is not the stage {stage:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_big_still_is_decoded_at_the_size_it_is_shown(cx: &mut gpui::TestAppContext) {
    use crate::media::picture::tests::temp_dir;
    cx.update(bind_keys);
    let dir = temp_dir("big-still");
    let big = dir.join("big.png");
    image::RgbaImage::from_pixel(3000, 2000, image::Rgba([60, 120, 180, 255])).save(&big).unwrap();
    let (view, vcx) = cx.add_window_view({
        let big = big.clone();
        |window, cx| MediaPlayer::new(vec![big], None, window, cx)
    });
    let frame_size = |v: &Show| v.shown.frame.as_ref().map(|f| f.size()).map(|s| (s.width.0 as u32, s.height.0 as u32));
    let fits = |v: &Show| {
        let (w, h) = frame_size(v).unwrap_or((0, 0));
        w > 0 && w <= v.limit.0 && h <= v.limit.1 && (w == v.limit.0 || h == v.limit.1)
    };
    vcx.simulate_resize(gpui::size(px(500.), px(400.)));
    tick_until(&view, vcx, "the still at the window's size", |v| fits(v));
    let small = view.read_with(vcx, |v, cx| frame_size(v.show.read(cx)).unwrap());
    assert!(small.0 < 3000, "decoded at {small:?}, not full size");

    // A bigger window: decoded again at the new size, on screen all along.
    vcx.simulate_resize(gpui::size(px(900.), px(700.)));
    tick_until(&view, vcx, "the still at the bigger size", |v| v.shown.frame.is_some() && fits(v) && frame_size(v) != Some(small));
    let _ = std::fs::remove_dir_all(dir);
}

/// A file that cannot be read to its end did not end: the playlist stays
/// on it, with the reason on screen, instead of moving on.
#[gpui::test]
fn an_entry_that_breaks_off_is_held_with_its_error(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = media_folder("cut-short");
    // The index is at the front, so it opens; the sound and pictures it
    // lists are not all there.
    let bytes = std::fs::read(fixture("h264_aac.mp4")).unwrap();
    let cut = dir.join("cut.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() * 6 / 10]).unwrap();
    let files = vec![cut, fixture("video_only.mp4")];
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    tick_until(&view, vcx, "the cut file to break off", |v| v.shown.ended);
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).tabs.current, Some(0), "the playlist did not move on");
        let error = v.show.read(cx).shown.error.clone().expect("the reason is on screen");
        assert!(error.contains("could not be read"), "{error}");
        assert!(v.show.read(cx).shown.player.as_ref().is_some_and(|p| p.is_paused()));
    });
    // It stays, and the operator moves on by hand.
    for _ in 0..20 {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
    }
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).shown.error.is_some())), (Some(0), true));
    vcx.simulate_keystrokes("n");
    tick_until(&view, vcx, "the next entry", |v| v.tabs.current == Some(1) && v.shown.player.is_some());
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.error.clone()), None);
    let _ = std::fs::remove_dir_all(dir);
}

/// A thread of the player on screen dies: the window says so and holds
/// the entry, and goes on ticking.
#[gpui::test]
fn a_player_whose_thread_dies_is_held_with_its_error(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("video_only.mp4"), fixture("bframes_h264.mp4")];
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    tick_until(&view, vcx, "playback", |v| v.shown.player.is_some());
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| {
            let p = s.shown.player.as_mut().unwrap();
            p.trip(1);
            p.seek(0.1);
        });
    });
    tick_until(&view, vcx, "the death to be noticed", |v| v.shown.ended);
    for _ in 0..20 {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
    }
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).tabs.current, Some(0), "the playlist did not move on");
        assert_eq!(v.show.read(cx).shown.error.as_deref(), Some("Playback stopped: the demux thread failed"));
    });
}
