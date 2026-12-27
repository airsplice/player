//! Folders in the playlist, followed as files come and go.

use super::*;

#[gpui::test]
fn a_folder_in_the_playlist_follows_files_added_and_deleted(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = media_folder("follow");
    put(&dir, "b.mp4", "video_only.mp4");
    let d = put(&dir, "d.mp4", "bframes_h264.mp4");
    let (view, cx) = cx.add_window_view({
        let dir = dir.clone();
        |window, cx| MediaPlayer::new(vec![dir], None, window, cx)
    });
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.play_index(1, cx)));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, cx| (names(v.show.read(cx)), v.show.read(cx).tabs.current)), (vec!["b.mp4".into(), "d.mp4".into()], Some(1)));

    // A new file joins in name order; the playing entry keeps its file.
    put(&dir, "c.mp4", "video_only.mp4");
    tick_until(&view, cx, "c.mp4 to appear", |v| v.playlist.entries.len() == 3);
    view.read_with(cx, |v, cx| {
        assert_eq!(names(v.show.read(cx)), ["b.mp4", "c.mp4", "d.mp4"]);
        assert_eq!(v.show.read(cx).tabs.current, Some(2));
        assert_eq!(v.show.read(cx).shown.player.as_ref().unwrap().info().path, d);
    });

    // In a subfolder too, and its tags are read.
    std::fs::create_dir(dir.join("sub")).unwrap();
    put(&dir, "sub/e.mp3", "tagged.mp3");
    tick_until(&view, cx, "sub/e.mp3 to appear", |v| v.playlist.entries.len() == 4);
    cx.run_until_parked();
    view.read_with(cx, |v, cx| {
        assert_eq!(v.show.read(cx).playlist.entries[3], dir.join("sub/e.mp3"));
        assert!(v.show.read(cx).playlist.summaries[&v.show.read(cx).playlist.entries[3]].title.is_some(), "probed");
    });

    // Removed by the user: stays out when the folder changes again.
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.remove_track(1, cx)));
    put(&dir, "a.mp4", "video_only.mp4");
    tick_until(&view, cx, "a.mp4 to appear", |v| v.playlist.entries.first().is_some_and(|p| p.ends_with("a.mp4")));
    assert_eq!(view.read_with(cx, |v, cx| names(v.show.read(cx))), ["a.mp4", "b.mp4", "d.mp4", "e.mp3"], "c.mp4 not back");

    // Deleted from disk: leaves, unless it is open in a tab.
    std::fs::remove_file(dir.join("b.mp4")).unwrap();
    std::fs::remove_file(&d).unwrap();
    tick_until(&view, cx, "b.mp4 to leave", |v| v.playlist.entries.len() == 3);
    view.read_with(cx, |v, cx| {
        assert_eq!(names(v.show.read(cx)), ["a.mp4", "d.mp4", "e.mp3"], "d.mp4 is still on screen");
        assert_eq!((v.show.read(cx).tabs.current, v.show.read(cx).shown.player.as_ref().unwrap().info().path.clone()), (Some(1), d.clone()));
    });

    // Adding the folder again brings back what was removed, once.
    view.update_in(cx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.add_paths(std::slice::from_ref(&dir), cx));
        assert_eq!(v.show.read(cx).playlist.entries.len(), 3, "the folder is walked in the background, not here");
    });
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, cx| names(v.show.read(cx))), ["a.mp4", "d.mp4", "e.mp3", "c.mp4"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_file_still_being_written_waits_until_it_is_done(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = media_folder("settle");
    put(&dir, "a.mp4", "video_only.mp4");
    let (view, cx) = cx.add_window_view({
        let dir = dir.clone();
        |window, cx| MediaPlayer::new(vec![dir], None, window, cx)
    });
    let fresh = dir.join("b.mp4");
    std::fs::copy(fixture("video_only.mp4"), &fresh).unwrap();
    std::fs::File::options().write(true).open(&fresh).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
    // The same scan, before and after the copy has settled.
    let scan = |stamp: Stamp| Scan { folders: vec![(dir.clone(), Some(vec![(dir.join("a.mp4"), (1, None)), (fresh.clone(), stamp)]))] };
    let len = std::fs::metadata(&fresh).unwrap().len();
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.apply_scan(scan((len, Some(std::time::SystemTime::now()))), cx)));
    assert_eq!(view.read_with(cx, |v, cx| names(v.show.read(cx))), ["a.mp4"], "not added mid-copy");
    let done = std::time::SystemTime::now() - folders::SETTLE;
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.apply_scan(scan((len, Some(done))), cx)));
    assert_eq!(view.read_with(cx, |v, cx| names(v.show.read(cx))), ["a.mp4", "b.mp4"]);
    // Through the watcher as well: picked up once it has been left alone.
    put(&dir, "c.mp4", "video_only.mp4");
    tick_until(&view, cx, "c.mp4 to appear", |v| v.playlist.entries.len() == 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn files_added_while_the_app_was_closed_appear_at_launch(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = media_folder("relaunch");
    let store = SessionStore::new(media_folder("relaunch-session").join("session.json"));
    put(&dir, "a.mp4", "video_only.mp4");
    put(&dir, "b.mp4", "video_only.mp4");
    let (view, vcx) = cx.add_window_view({
        let (dir, store) = (dir.clone(), store.clone());
        |window, cx| MediaPlayer::new(vec![dir], Some(store), window, cx)
    });
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.remove_track(1, cx));
        v.show.update(cx, |s, _| s.save_session(true));
    });
    vcx.update(|window, _| window.remove_window());

    put(&dir, "c.mp4", "video_only.mp4");
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
    });
    tick_until(&view, vcx, "c.mp4 to appear", |v| v.playlist.entries.len() == 2);
    assert_eq!(view.read_with(vcx, |v, cx| names(v.show.read(cx))), ["a.mp4", "c.mp4"], "b.mp4 stays removed");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(store.path().parent().unwrap());
}

#[gpui::test]
fn a_file_added_to_a_subfolder_joins_it_instead_of_repeating_it(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = media_folder("subfolder-add");
    std::fs::create_dir(dir.join("sub")).unwrap();
    put(&dir, "a.mp4", "video_only.mp4");
    put(&dir, "sub/b.mp4", "video_only.mp4");
    put(&dir, "z.mp4", "video_only.mp4");
    let (view, vcx) = cx.add_window_view({
        let dir = dir.clone();
        |window, cx| MediaPlayer::new(vec![dir], None, window, cx)
    });
    // As a playlist built before folder order: plain path order puts
    // the subfolder between the folder's own files.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.playlist.entries.sort()));
    let folders = |v: &Show| {
        tree::rows(&v.playlist.entries, v.playlist.folders.roots(), &|_| false).into_iter().filter(|r| matches!(r, Row::Folder { .. })).count()
    };
    assert_eq!(view.read_with(vcx, |v, cx| folders(v.show.read(cx))), 2, "the folder and sub");

    put(&dir, "sub/c.mp4", "video_only.mp4");
    tick_until(&view, vcx, "sub/c.mp4 to appear", |v| v.playlist.entries.len() == 4);
    view.read_with(vcx, |v, cx| {
        assert_eq!(names(v.show.read(cx)), ["a.mp4", "b.mp4", "c.mp4", "z.mp4"], "next to its sibling");
        assert_eq!(folders(v.show.read(cx)), 2, "sub is shown once, not split in two");
    });
    let _ = std::fs::remove_dir_all(dir);
}
