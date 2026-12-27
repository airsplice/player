//! The playlist pane: adding, removing, naming and showing entries.

use super::*;

#[gpui::test]
fn removing_tracks_keeps_the_current_track_pointer_right(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("video_only.mp4"), fixture("video_only.mp4"), fixture("video_only.mp4")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    // Removed while the entry asked for is still being opened: it keeps
    // its place all the same.
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.play_index(2, cx)));
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.remove_track(0, cx)));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).playlist.entries.len())), (Some(1), 2));
    view.update_in(cx, |v, _, cx| v.show.update(cx, |s, cx| s.remove_track(1, cx)));
    assert_eq!(view.read_with(cx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).shown.player.is_some())), (None, false), "removing the playing track stops it");
}

#[gpui::test]
fn playlist_shows_tag_titles_and_finds_tracks_by_title(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("video_only.mp4"), fixture("tagged.mp3")];
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    // Background probing finishes when the executor is idle.
    let deadline = Instant::now() + Duration::from_secs(5);
    while view.read_with(cx, |v, cx| v.show.read(cx).playlist.summaries.get(&fixture("tagged.mp3")).is_none_or(|s| s.duration.is_none())) {
        assert!(Instant::now() < deadline, "probe did not finish");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    view.read_with(cx, |v, cx| {
        assert_eq!(v.show.read(cx).playlist.display_name(&fixture("tagged.mp3")), "Test Tone");
        assert_eq!(v.show.read(cx).playlist.display_name(&fixture("video_only.mp4")), "video_only.mp4", "no title tag: file name");
        assert!(v.show.read(cx).playlist.summaries[&fixture("video_only.mp4")].has_video);
    });
    cx.simulate_keystrokes("secondary-p t e s t space t o n e enter");
    assert_eq!(view.read_with(cx, |v, cx| v.show.read(cx).tabs.current), Some(1), "found by tag title");
}

#[gpui::test]
fn added_paths_are_stored_absolute(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let cwd = std::env::current_dir().unwrap();
    let relative = fixture("video_only.mp4").strip_prefix(&cwd).map(Path::to_path_buf).expect("fixture under cwd");
    assert!(relative.is_relative());
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![relative], None, window, cx));
    view.read_with(cx, |v, cx| {
        assert!(v.show.read(cx).playlist.entries[0].is_absolute(), "{:?}", v.show.read(cx).playlist.entries[0]);
        assert!(v.show.read(cx).shown.player.is_some());
    });
}

#[gpui::test]
fn playlist_rows_line_up_and_long_titles_give_way(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = crate::media::picture::tests::temp_dir("long-names");
    let long = "a very long title for an entry that goes on and on and on well past the edge of the playlist";
    // A file name reported with the problem: no spaces to break at.
    let hyphens = "view-of-downtown-chicago-and-river-at-night-2026-09-24-22-16-39-utc";
    let files = vec![dir.join(format!("{long}.ogg")), dir.join("s.wav"), dir.join(format!("{hyphens}.png"))];
    std::fs::copy(fixture("stereo.ogg"), &files[0]).unwrap();
    std::fs::copy(fixture("stereo_22k.wav"), &files[1]).unwrap();
    let (_, stills) = slides("long-names-still");
    std::fs::copy(&stills[0], &files[2]).unwrap();
    let (view, vcx) = cx.add_window_view({
        let files = files.clone();
        |window, cx| MediaPlayer::new(files, None, window, cx)
    });
    tick_until(&view, vcx, "the times", |v| v.playlist.entries[..2].iter().all(|p| v.playlist.summaries.get(p).is_some_and(|s| s.duration.is_some())));
    // Lengths of different widths: 0.5 s, 1.25 s, Cut.
    view.update(vcx, |v, cx| {
        v.show.update(cx, |s, _| s.playlist.entry_dissolve = vec![Some(0.5), Some(1.25), Some(0.0)]);
        cx.notify()
    });
    let at = |vcx: &mut gpui::VisualTestContext, what: &str, ix: usize| {
        vcx.debug_bounds(Box::leak(format!("{what} {ix}").into_boxed_str())).unwrap_or_else(|| panic!("no {what} {ix}"))
    };
    for width in [240.0, 160.0] {
        view.update(vcx, |v, cx| {
            v.show.update(cx, |s, _| s.sidebar_width = width);
            cx.notify()
        });
        vcx.run_until_parked();
        let rows: Vec<_> = (0..3).map(|ix| (at(vcx, "track", ix), at(vcx, "entry-dissolve", ix), at(vcx, "entry-time", ix))).collect();
        // Titles are laid out whole, no ellipsis, and cut off at the
        // edge of their space, before the dissolve length.
        let titles: Vec<String> = view.read_with(vcx, |v, _| (0..3).map(|ix| v.title_layouts.borrow()[&ix].text()).collect());
        let names: Vec<String> = files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(titles, names, "{width}");
        for (ix, (_, dissolve, _)) in rows.iter().enumerate() {
            assert!(at(vcx, "entry-title", ix).right() <= dissolve.left(), "{width}: title {ix} ends before its dissolve length");
        }
        for (ix, (row, dissolve, time)) in rows.iter().enumerate() {
            assert!(time.right() <= row.right() && dissolve.right() <= time.left(), "{width}: row {ix} fits: {row:?} {dissolve:?} {time:?}");
            assert_eq!((dissolve.left(), dissolve.right(), time.left(), time.right()), (rows[0].1.left(), rows[0].1.right(), rows[0].2.left(), rows[0].2.right()), "{width}: row {ix} lines up with row 0");
        }
    }
    // The still plays for the time stills show, and says so; until
    // skipped, it has no time.
    let still = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| v.show.read(cx).entry_duration(&v.show.read(cx).playlist.entries[2]));
    tick_until(&view, vcx, "the still looked at", |v| v.playlist.summaries.contains_key(&v.playlist.entries[2]));
    assert_eq!(still(vcx), Some(10.0), "the default 10 s");
    view.update(vcx, |v, cx| v.show.update(cx, |s, cx| s.set_still_seconds(75, cx)));
    assert_eq!(still(vcx), Some(75.0));
    view.update(vcx, |v, cx| v.show.update(cx, |s, cx| s.set_still_seconds(0, cx)));
    assert_eq!(still(vcx), None);
}

#[gpui::test]
fn a_playlist_file_sets_each_entrys_dissolve(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, _) = slides("playlist-file");
    let dir = std::fs::canonicalize(dir).unwrap();
    let show = dir.join("show.airsplice");
    // Another tool's keys, on the file, the playlist and an entry.
    std::fs::write(
        &show,
        "version: 1\nplayer:\n  playlist:\n    entries:\n    - slide0.png\n    - path: slide1.png\n      dissolve: 0.5\n      splice:\n        in: 3\n    - path: slide2.png\n      dissolve: 0\n    - gone.png\n    loop: true\n  volume: 0.5\nsplice:\n  cuts: []\n",
    )
    .unwrap();
    let (view, vcx) = cx.add_window_view({
        let files = vec![show.clone()];
        |window, cx| MediaPlayer::new(files, None, window, cx)
    });
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).playlist.entries, [dir.join("slide0.png"), dir.join("slide1.png"), dir.join("slide2.png")]);
        assert_eq!(v.show.read(cx).playlist.entry_dissolve, [None, Some(0.5), Some(0.0)]);
        assert_eq!(v.show.read(cx).notice.as_deref(), Some("show.airsplice: 1 entry not found"));
        let saved = v.show.read(cx).snapshot(false);
        assert_eq!((saved.entry_dissolve, saved.playlist_file), (v.show.read(cx).playlist.entry_dissolve.clone(), Some(show.clone())), "remembered");
        // The setting is off, so only entries with their own length dissolve.
        assert_eq!((0..3).map(|ix| v.show.read(cx).dissolve_into(ix)).collect::<Vec<_>>(), [None, Some(0.5), None]);
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("entry-dissolve 1").is_some() && vcx.debug_bounds("entry-dissolve 2").is_some());
    assert!(vcx.debug_bounds("entry-dissolve 0").is_none(), "no length of its own: no label");

    // Autoplay dissolves into slide 1 half a second early, then cuts to
    // slide 2.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(2, cx)));
    tick_until(&view, vcx, "the second slide", |v| v.tabs.current == Some(1));
    view.read_with(vcx, |v, cx| {
        let out = v.show.read(cx).transitions.outgoing.as_ref().and_then(|o| o.loaded.player.as_ref()).expect("dissolving into slide 1");
        let left = out.info().duration.unwrap() - out.position();
        assert!((0.3..=0.55).contains(&left), "{left} s left");
    });
    tick_until(&view, vcx, "the third slide", |v| v.tabs.current == Some(2));
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).transitions.outgoing.is_none()), "slide 2 cuts in");

    // With the setting on, entries without a length use it; a 0 still cuts.
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.set_dissolve(true, cx));
        assert_eq!((0..3).map(|ix| v.show.read(cx).dissolve_into(ix)).collect::<Vec<_>>(), [Some(1.0), Some(0.5), None]);
        v.show.update(cx, |s, cx| s.play_index(0, cx));
    });
    // Each is opened in the background and comes in once it has.
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).transitions.outgoing.is_some()), "picking slide 0 dissolves");
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.play_index(2, cx)));
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).transitions.outgoing.is_none() && v.show.read(cx).tabs.current == Some(2)), "picking slide 2 cuts");

    // Saving over the file keeps what the other tool wrote; the entry
    // that was not found is left out. The player's section gets its
    // version (the file was written before sections had them).
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&show, cx)));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).notice.clone()), None);
    let entries = "    entries:\n    - slide0.png\n    - path: slide1.png\n      dissolve: 0.5\n      splice:\n        in: 3\n    - path: slide2.png\n      dissolve: 0\n";
    assert_eq!(
        std::fs::read_to_string(&show).unwrap(),
        format!("version: 1\nplayer:\n  version: 1\n  playlist:\n{entries}    loop: true\n  volume: 0.5\nsplice:\n  cuts: []\n")
    );

    // A new file gets the extension, and the entry keys stay with it.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&dir.join("copy"), cx)));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).playlist.file.clone()), Some(dir.join("copy.airsplice")));
    let copy = std::fs::read_to_string(dir.join("copy.airsplice")).unwrap();
    assert_eq!(copy, "version: 1\nplayer:\n  version: 1\n  playlist:\n    entries:\n    - slide0.png\n    - path: slide1.png\n      dissolve: 0.5\n    - path: slide2.png\n      dissolve: 0\n");

    // A file from a newer format is not overwritten.
    let newer = dir.join("newer.airsplice");
    std::fs::write(&newer, "version: 2\n").unwrap();
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&newer, cx)));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, cx| v.show.read(cx).notice.clone()).as_deref(),
        Some("Not saved: newer.airsplice is not readable as a playlist (written for airsplice format version 2; this reads up to 1), so it was left alone")
    );
    assert_eq!(std::fs::read_to_string(&newer).unwrap(), "version: 2\n");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).playlist.file.clone()), Some(dir.join("copy.airsplice")), "still the last one saved");
    let _ = std::fs::remove_dir_all(dir);
}

/// A save waits in the background for a file another tool is saving, and
/// the window keeps working meanwhile; after the time allowed it says
/// so, and writes nothing. Saves asked for later still happen, in order,
/// and each writes the playlist as it was when asked.
#[gpui::test]
fn a_save_waits_off_the_ui_thread_and_gives_up_when_the_file_stays_busy(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, _) = slides("save-busy");
    let dir = std::fs::canonicalize(dir).unwrap();
    let show = dir.join("show.airsplice");
    let (view, vcx) = cx.add_window_view({
        let files = vec![dir.join("slide0.png"), dir.join("slide1.png")];
        |window, cx| MediaPlayer::new(files, None, window, cx)
    });
    let held = airsplice_file::Lock::take_within(&show, Duration::from_secs(1)).unwrap();
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&show, cx)));
    vcx.run_until_parked();
    // Pending: the view still handles input and ticks, and nothing is
    // written or changed yet.
    view.update_in(vcx, |v, window, cx| {
        v.tick(window, cx);
        v.show.update(cx, |s, cx| s.set_still_seconds(30, cx));
    });
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).still_seconds, v.show.read(cx).notice.clone(), v.show.read(cx).playlist.file.clone())), (30, None, None));
    assert!(!show.exists());
    vcx.executor().advance_clock(Duration::from_secs(4));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).notice.clone()), None, "still within the time allowed");
    vcx.executor().advance_clock(Duration::from_secs(2));
    vcx.run_until_parked();
    let notice = view.read_with(vcx, |v, cx| v.show.read(cx).notice.clone()).expect("a notice");
    assert_eq!(notice, "Not saved: show.airsplice: another Airsplice tool is saving this show; try again in a moment");
    assert!(!show.exists());
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).playlist.file.clone()), None);

    // A later save goes through once the lock is free.
    drop(held);
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&show, cx)));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).notice.clone(), v.show.read(cx).playlist.file.clone())), (None, Some(show.clone())));
    assert!(std::fs::read_to_string(&show).unwrap().contains("slide1.png"));

    // Two saves while their file is busy, with an edit between: both are
    // written afterwards, in the order asked, each as the playlist was
    // when it was asked for.
    let (first, second) = (dir.join("first.airsplice"), dir.join("second.airsplice"));
    let held = airsplice_file::Lock::take_within(&first, Duration::from_secs(1)).unwrap();
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.save_playlist_to(&first, cx)));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| s.playlist.remove(1));
        v.show.update(cx, |s, cx| s.save_playlist_to(&second, cx));
    });
    vcx.run_until_parked();
    assert!(!first.exists() && !second.exists(), "the second waits behind the first");
    drop(held);
    vcx.executor().advance_clock(Duration::from_millis(60));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).notice.clone(), v.show.read(cx).playlist.file.clone())), (None, Some(second.clone())), "the later save finished last");
    assert!(std::fs::read_to_string(&first).unwrap().contains("slide1.png"));
    assert!(!std::fs::read_to_string(&second).unwrap().contains("slide1.png"), "the edit made before it was asked for is in it");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn nested_folders_show_as_a_tree_that_opens_for_what_plays(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let dir = crate::media::picture::tests::temp_dir("tree");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    for (i, name) in ["a.png", "sub/b.png", "sub/c.png"].into_iter().enumerate() {
        image::RgbaImage::from_pixel(8, 8, image::Rgba([60 * i as u8, 0, 0, 255])).save(dir.join(name)).unwrap();
        // Dated an hour ago: folders skip files that may still be copying.
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(old).unwrap();
    }
    let dir = std::fs::canonicalize(dir).unwrap();
    let (view, vcx) = cx.add_window_view({
        let dir = dir.clone();
        |window, cx| MediaPlayer::new(vec![dir], None, window, cx)
    });
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(1, cx)));
    let shape = |v: &Show| {
        tree::rows(&v.playlist.entries, v.playlist.folders.roots(), &|f| v.playlist.collapsed.contains(f))
            .into_iter()
            .map(|r| match r {
                Row::Folder { name, depth, count, collapsed, .. } => format!("{depth}{} {name} {count}", if collapsed { "+" } else { "-" }),
                Row::Entry { ix, depth } => format!("{depth} {}", file_name(&v.playlist.entries[ix])),
            })
            .collect::<Vec<_>>()
    };
    let root = view.read_with(vcx, |v, cx| file_name(&v.show.read(cx).playlist.folders.roots()[0]));
    assert_eq!(view.read_with(vcx, |v, cx| shape(v.show.read(cx))), [format!("0- {root} 3"), "1 a.png".into(), "1- sub 2".into(), "2 b.png".into(), "2 c.png".into()]);

    // Clicking the folder row collapses it (and is saved).
    vcx.run_until_parked();
    let sub = vcx.debug_bounds("folder sub").expect("a row for the subfolder").center();
    vcx.simulate_click(sub, gpui::Modifiers::none());
    assert_eq!(view.read_with(vcx, |v, cx| shape(v.show.read(cx)))[2], "1+ sub 2");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).collapsed_folders.len()), 1);

    // Autoplay moving into the collapsed folder opens it.
    tick_until(&view, vcx, "autoplay into the subfolder", |v| v.tabs.current == Some(1));
    assert_eq!(view.read_with(vcx, |v, cx| shape(v.show.read(cx)))[2], "1- sub 2", "opened for the entry now playing");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_playlist_pane_resizes_by_its_edge(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], None, window, cx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-edge").is_some(), "a drag handle on the pane's edge");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).sidebar_width), 240.0);
    // Press on the edge wherever it is now, drag to `x`, release.
    let drag_to = |vcx: &mut gpui::VisualTestContext, x: f32| {
        vcx.run_until_parked();
        let edge = vcx.debug_bounds("sidebar-edge").unwrap().center();
        vcx.simulate_mouse_down(edge, MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_move(gpui::point(px(x), edge.y), Some(MouseButton::Left), gpui::Modifiers::none());
        vcx.simulate_mouse_up(gpui::point(px(x), edge.y), MouseButton::Left, gpui::Modifiers::none());
    };
    drag_to(vcx, 380.0);
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).sidebar_width, v.show.read(cx).snapshot(false).sidebar_width)), (380.0, 380.0), "resized and saved");
    drag_to(vcx, 20.0);
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).sidebar_width), 160.0, "no narrower than 160");
    drag_to(vcx, 700.0);
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).sidebar_width), 560.0, "no wider than 560");
}
