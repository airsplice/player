//! Saving the session and restoring it at launch.

use super::*;

#[gpui::test]
fn the_session_is_restored_paused_where_it_was_left(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = std::env::temp_dir().join(format!("airsplice-player-session-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = SessionStore::new(dir.join("session.json"));
    // Video-only files, so this runs without an audio device.
    let files = vec![fixture("video_only.mp4"), fixture("bframes_h264.mp4")];

    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(files, Some(store), window, cx)
    });
    vcx.simulate_keystrokes("n r r m secondary-b");
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().seek(1.5));
        v.show.update(cx, |s, cx| s.set_volume(0.4, cx));
        v.show.update(cx, |s, _| s.save_session(true));
    });

    // A fresh launch with no files restores everything, paused.
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
    });
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).playlist.entries.len(), 2);
        assert_eq!(v.show.read(cx).tabs.current, Some(1));
        let p = v.show.read(cx).shown.player.as_ref().expect("current track reopened");
        assert!(p.is_paused(), "restored paused");
        assert!((p.position() - 1.5).abs() < 0.01, "restored at {}", p.position());
        assert_eq!((v.show.read(cx).volume, v.show.read(cx).muted, v.show.read(cx).repeat, v.show.read(cx).sidebar_open), (0.4, false, Repeat::One, false));
    });

    // Files on the command line replace the playlist but keep settings.
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], Some(store), window, cx)
    });
    view.read_with(vcx, |v, cx| {
        assert_eq!((v.show.read(cx).playlist.entries.len(), v.show.read(cx).tabs.current, v.show.read(cx).volume), (1, Some(0), 0.4));
        assert!(!v.show.read(cx).shown.player.as_ref().unwrap().is_paused(), "command-line files autoplay");
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn open_tabs_are_restored_with_their_positions(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = std::env::temp_dir().join(format!("airsplice-player-tabs-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = SessionStore::new(dir.join("session.json"));
    let files = vec![fixture("video_only.mp4"), fixture("bframes_h264.mp4")];
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(files, Some(store), window, cx)
    });
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().seek(1.5));
        v.show.update(cx, |s, cx| s.open_in_new_tab(1, cx));
    });
    vcx.run_until_parked();
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.activate_tab(1, cx));
        v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().seek(0.8));
        v.show.update(cx, |s, _| s.save_session(true));
    });

    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
    });
    view.read_with(vcx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.open.len(), v.show.read(cx).tabs.active, v.show.read(cx).tabs.current), (2, Some(1), Some(1)));
        let p = v.show.read(cx).shown.player.as_ref().unwrap();
        assert!(p.is_paused(), "restored paused");
        assert!((p.position() - 0.8).abs() < 0.01, "active tab at {}", p.position());
        let other = parked(v.show.read(cx), 0).player.as_ref().unwrap();
        assert!((other.position() - 1.5).abs() < 0.01, "background tab at {}", other.position());
    });
    // Tabs are restored without waiting for their files. Saved again
    // before a file has arrived (a quit straight after launch), a tab is
    // where it was left, not at the start.
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.close_all_tabs());
        v.show.update(cx, |s, cx| s.restore_tabs(&[TabState { path: fixture("video_only.mp4"), position: 1.25 }], Some(0), cx));
        assert!(v.show.read(cx).shown.player.is_none(), "not opened on this thread");
        let saved = v.show.read(cx).snapshot(true);
        assert_eq!((saved.position, saved.tabs[0].position, saved.active_tab), (1.25, 1.25, Some(0)));
    });
    vcx.run_until_parked();
    view.read_with(vcx, |v, cx| {
        let p = v.show.read(cx).shown.player.as_ref().expect("on screen once it arrived");
        assert!(p.is_paused() && (p.position() - 1.25).abs() < 0.01, "paused at {}", p.position());
    });
    let _ = std::fs::remove_dir_all(dir);
}

/// A drive that is not plugged in at launch: its entries stay in the
/// playlist and in the session saved from then on, and the window says
/// they were not found.
#[gpui::test]
fn entries_on_a_missing_drive_are_kept_and_said(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = media_folder("missing-drive");
    let store = SessionStore::new(dir.join("session.json"));
    let gone = dir.join("drive").join("gone.mp4");
    let session = Session { playlist: vec![fixture("video_only.mp4"), gone.clone()], ..Default::default() };
    store.save(&session).unwrap();
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
    });
    view.update_in(vcx, |v, _, cx| {
        assert_eq!(v.show.read(cx).playlist.entries, vec![fixture("video_only.mp4"), gone.clone()]);
        assert_eq!(v.show.read(cx).notice.as_deref(), Some("1 playlist entry not found"));
        // Something changed, so the session is written again.
        v.show.update(cx, |s, _| s.muted = true);
        v.show.update(cx, |s, _| s.save_session(true));
    });
    assert_eq!(store.load().0.playlist, vec![fixture("video_only.mp4"), gone], "still there after a save");
    let _ = std::fs::remove_dir_all(dir);
}

/// A session file that cannot be used (half written, or from a newer
/// version of the player) is not a fresh start to keep quiet about: the
/// player opens with nothing, the file is set aside whole, the status bar
/// says where, and the session saved from then on does not replace it.
#[gpui::test]
fn a_session_that_cannot_be_used_is_set_aside_and_said(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    for (name, kept) in [("unreadable-session", r#"{ "playlist": [ "#.to_string()), ("newer-session", format!(r#"{{"version": 2, "playlist": [{:?}], "current": 0}}"#, fixture("video_only.mp4")))] {
        let dir = media_folder(name);
        let store = SessionStore::new(dir.join("session.json"));
        std::fs::write(store.path(), &kept).unwrap();
        let (view, vcx) = cx.add_window_view({
            let store = store.clone();
            |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
        });
        vcx.run_until_parked();
        view.update_in(vcx, |v, _, cx| {
            assert!(v.show.read(cx).playlist.entries.is_empty() && v.show.read(cx).tabs.open.is_empty() && v.show.read(cx).shown.player.is_none(), "{name}: nothing is opened");
            let said = v.show.read(cx).problems().expect("the status bar says so");
            assert!(said.starts_with("The session kept from last time was not opened (") && said.ends_with("; it is set aside as session.rejected.json"), "{said}");
            // The session as it is now is saved in a file of its own.
            v.show.update(cx, |s, _| s.muted = true);
            v.show.update(cx, |s, _| s.save_session(true));
            assert!(v.show.read(cx).problems().is_some_and(|p| !p.contains("Session not saved")), "still said, and the save went through");
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("sb-problem").is_some(), "{name}: shown in the status bar");
        assert_eq!(std::fs::read_to_string(dir.join("session.rejected.json")).unwrap(), kept, "{name}: set aside whole");
        assert_eq!(store.load(), (Session { muted: true, ..Default::default() }, None));
        let _ = std::fs::remove_dir_all(dir);
    }
}
