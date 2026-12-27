//! Tabs: files cued in the background, switching and closing.

use super::*;

#[gpui::test]
fn tabs_cue_files_in_the_background_and_cut_between_them(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    // Video-only files, so this runs without an audio device.
    let files = vec![fixture("video_only.mp4"), fixture("bframes_h264.mp4")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    assert_eq!(view.read_with(cx, |v, cx| (v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active)), (1, Some(0)), "the first file opens in a tab");

    // Open in a new tab: cued paused in the background, nothing else changes.
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.open_in_new_tab(1, cx)));
    // The tab is there at once; its file is opened in the background.
    assert!(view.read_with(cx, |v, cx| v.show.read(cx).tabs.open.len() == 2 && v.show.read(cx).tabs.open[1].parked.is_none() && v.show.read(cx).tabs.open[1].opening.is_some()));
    cx.run_until_parked();
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (2, Some(0), Some(0)));
        assert!(!v.show.read(cx).shown.player.as_ref().unwrap().is_paused(), "the current tab keeps playing");
        assert!(parked(v.show.read(cx), 1).player.as_ref().unwrap().is_paused(), "the new tab waits, paused");
    });
    tick_until(&view, cx, "the cued frame", |v| parked(v, 1).frame.is_some());

    // Switching while playing cuts: the new tab plays at once, showing its
    // cued frame, and the old one pauses where it was.
    cx.simulate_keystrokes("secondary-shift-]");
    let left_at = view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (Some(1), Some(1)));
        assert!(v.show.read(cx).shown.frame.is_some(), "a picture straight away");
        assert!(!v.show.read(cx).shown.player.as_ref().unwrap().is_paused(), "a cut keeps playing");
        let old = parked(v.show.read(cx), 0).player.as_ref().unwrap();
        assert!(old.is_paused());
        old.position()
    });
    std::thread::sleep(Duration::from_millis(150));
    let still = view.read_with(cx, |v, cx| parked(v.show.read(cx), 0).player.as_ref().unwrap().position());
    assert_eq!(still, left_at, "a background tab holds its position");

    // Switching while paused stays paused.
    cx.simulate_keystrokes("space secondary-shift-[");
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (Some(0), Some(0)));
        assert!(v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
        assert_eq!(v.show.read(cx).shown.player.as_ref().unwrap().position(), left_at, "back where it was left");
    });

    // Cmd+number picks a tab; 9 is the last one; a number past the open
    // tabs does nothing.
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.open_in_new_tab(0, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("secondary-3");
    assert_eq!(view.read_with(cx, |v, cx| v.show.read(cx).tabs.active), Some(2));
    cx.simulate_keystrokes("secondary-1");
    assert_eq!(view.read_with(cx, |v, cx| v.show.read(cx).tabs.active), Some(0));
    cx.simulate_keystrokes("secondary-5");
    assert_eq!(view.read_with(cx, |v, cx| v.show.read(cx).tabs.active), Some(0), "no fifth tab");
    cx.simulate_keystrokes("secondary-9");
    assert_eq!(view.read_with(cx, |v, cx| v.show.read(cx).tabs.active), Some(2), "9 is the last tab");
    // Closing the active tab shows its neighbour, paused; closing the last
    // leaves nothing open. Tabs now: entries 0, 1, 0.
    cx.simulate_keystrokes("secondary-1 secondary-w");
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (2, Some(0), Some(1)), "entry 1's tab moved into first place");
        assert!(v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
    });
    cx.simulate_keystrokes("secondary-w");
    assert_eq!(view.read_with(cx, |v, cx| (v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).tabs.current)), (1, Some(0), Some(0)));
    cx.simulate_keystrokes("secondary-w");
    view.read_with(cx, |v, cx| assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).tabs.current, v.show.read(cx).shown.player.is_some()), (0, None, None, false)));
}

#[gpui::test]
fn tabs_stop_at_the_limit_and_the_file_finder_opens_into_them(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("video_only.mp4"), fixture("bframes_h264.mp4")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    // Cmd+Enter in the file finder opens the match in a new tab.
    cx.simulate_keystrokes("secondary-p b f r a secondary-enter");
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active), (2, Some(0)));
        assert_eq!(v.show.read(cx).tabs.open[1].path, fixture("bframes_h264.mp4"));
    });
    for _ in 2..MAX_TABS {
        view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.open_in_new_tab(0, cx)));
    }
    assert_eq!(view.read_with(cx, |v, cx| (v.show.read(cx).tabs.open.len(), v.show.read(cx).notice.is_none())), (MAX_TABS, true));
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.open_in_new_tab(0, cx)));
    view.read_with(cx, |v, cx| {
        assert_eq!(v.show.read(cx).tabs.open.len(), MAX_TABS, "no tab past the limit");
        assert!(v.show.read(cx).notice.as_deref().is_some_and(|n| n.contains("close one")), "{:?}", v.show.read(cx).notice);
    });
    // Clearing the playlist closes every tab.
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.clear_playlist(cx)));
    assert_eq!(view.read_with(cx, |v, cx| (v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).shown.player.is_some())), (0, None, false));
}

#[gpui::test]
fn removing_a_playlist_entry_closes_its_tabs_and_renumbers_the_rest(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (a, b, c) = (fixture("video_only.mp4"), fixture("bframes_h264.mp4"), fixture("ctts_v0_negative.mov"));
    let (view, cx) = cx.add_window_view({
        let files = vec![a.clone(), b.clone(), c.clone()];
        |window, cx| MediaPlayer::new(files, None, window, cx)
    });
    view.update_in(cx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.open_in_new_tab(2, cx));
        v.show.update(cx, |s, cx| s.open_in_new_tab(1, cx));
    });
    cx.run_until_parked();
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.remove_track(1, cx)));
    view.read_with(cx, |v, cx| {
        assert_eq!(v.show.read(cx).tabs.open.iter().map(|t| t.path.clone()).collect::<Vec<_>>(), vec![a.clone(), c.clone()], "b's tab closed");
        assert_eq!((v.show.read(cx).tabs.active, v.show.read(cx).tabs.current, v.show.read(cx).tabs.open[1].track), (Some(0), Some(0), Some(1)), "c moved up to entry 1");
    });
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.remove_track(0, cx)));
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (1, Some(0), Some(0)));
        assert_eq!(v.show.read(cx).playlist.entries[0], c);
        assert_eq!(v.show.read(cx).shown.player.as_ref().unwrap().info().path, c, "c's tab is now on screen");
    });
}

/// A tab switched to before its file has arrived shows it when it does,
/// playing if the tab left was; one closed meanwhile takes nothing in.
#[gpui::test]
fn a_tab_shown_or_closed_while_its_file_opens(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("video_only.mp4"), fixture("bframes_h264.mp4")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    // Switched to at once, while the first tab plays.
    view.update_in(cx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.open_in_new_tab(1, cx));
        v.show.update(cx, |s, cx| s.activate_tab(1, cx));
        assert!(v.show.read(cx).shown.player.is_none(), "not there yet, and the window did not wait");
        assert_eq!((v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (Some(1), Some(1)));
    });
    cx.run_until_parked();
    view.read_with(cx, |v, cx| {
        let p = v.show.read(cx).shown.player.as_ref().expect("on screen once it arrived");
        assert_eq!(p.info().path, fixture("bframes_h264.mp4"));
        assert!(!p.is_paused(), "a cut from a tab that was playing plays");
        assert!(v.show.read(cx).tabs.open[1].opening.is_none());
    });
    // Closed before it arrives: nothing is put anywhere.
    view.update_in(cx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.open_in_new_tab(0, cx));
        v.show.update(cx, |s, cx| s.close_tab(2, cx));
    });
    cx.run_until_parked();
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active), (2, Some(1)));
        assert_eq!(v.show.read(cx).shown.player.as_ref().unwrap().info().path, fixture("bframes_h264.mp4"));
    });
    // Played into while it is on its way: the entry played is what stays.
    view.update_in(cx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.open_in_new_tab(0, cx));
        v.show.update(cx, |s, cx| s.activate_tab(2, cx));
        v.show.update(cx, |s, cx| s.play_index(1, cx));
    });
    cx.run_until_parked();
    view.read_with(cx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (Some(2), Some(1)));
        assert_eq!(v.show.read(cx).shown.player.as_ref().unwrap().info().path, fixture("bframes_h264.mp4"), "not replaced by the file overtaken");
    });
}
