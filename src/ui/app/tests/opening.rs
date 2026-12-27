//! Files opened off the window's thread: an entry asked for, and the one
//! preloaded.
//!
//! On GPUI's test platform background work runs only when the test lets
//! it (`run_until_parked`), so a test here can hold an open back for as
//! long as it likes and drive the app meanwhile, as a slow disk would.

use super::*;
use crate::remote::Command;

fn path(v: &Show) -> Option<PathBuf> {
    v.shown.player.as_ref().map(|p| p.info().path.clone())
}

fn position(v: &Show) -> f64 {
    v.shown.player.as_ref().map_or(0.0, |p| p.position())
}

/// Tick the app for a while without letting background work run.
fn drive(view: &gpui::Entity<MediaPlayer>, vcx: &mut gpui::VisualTestContext, ticks: usize) {
    for _ in 0..ticks {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn a_play_command_does_not_wait_for_the_file_and_the_later_of_two_plays(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    // Video only, so no audio device is needed.
    let files = vec![fixture("bframes_h264.mp4"), fixture("video_only.mp4"), fixture("hd_h264.mp4")];
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    let send = |vcx: &mut gpui::VisualTestContext, c: Command| view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.remote_command(c, cx)));
    tick_until(&view, vcx, "the first file's picture", |v| v.shown.frame.is_some());

    // A remote's Play: it comes back at once, with the file not yet open
    // and the one on screen still playing.
    send(vcx, Command::Play(2));
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).opening.as_ref().map(|o| o.ix), Some(1), "being opened");
        assert_eq!((v.show.read(cx).tabs.current, path(v.show.read(cx))), (Some(0), Some(fixture("bframes_h264.mp4"))), "the first file is still on screen");
        assert!(!v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
    });
    // The app is driven on while the open is held back: the file on
    // screen plays on, and its pictures keep coming.
    let (before, frame) = view.read_with(vcx, |v, cx| (position(v.show.read(cx)), v.show.read(cx).shown.frame.as_ref().map(Frame::id)));
    drive(&view, vcx, 30);
    view.read_with(vcx, |v, cx| {
        assert!(position(v.show.read(cx)) > before + 0.1, "the file on screen stopped at {} while another opened", position(v.show.read(cx)));
        assert_ne!(v.show.read(cx).shown.frame.as_ref().map(Frame::id), frame, "its picture stood still");
        assert!(v.show.read(cx).opening.is_some() && v.show.read(cx).preloading.is_none(), "still being opened, and nothing preloaded meanwhile");
    });

    // A second Play before the first has opened: the later one is what
    // plays, and the earlier never reaches the screen.
    send(vcx, Command::Play(3));
    vcx.run_until_parked();
    view.read_with(vcx, |v, cx| {
        assert_eq!((v.show.read(cx).tabs.current, path(v.show.read(cx))), (Some(2), Some(fixture("hd_h264.mp4"))));
        assert!(v.show.read(cx).opening.is_none() && !v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
    });
    drive(&view, vcx, 5);
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).tabs.current), Some(2), "stayed on the later one");

    // Play then Pause, as a desk sends a look: it arrives paused, though
    // it had not opened when the pause came.
    send(vcx, Command::Play(2));
    send(vcx, Command::Pause);
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).shown.player.as_ref().unwrap().is_paused()), "what is on screen plays on until then");
    vcx.run_until_parked();
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).tabs.current, Some(1));
        assert!(v.show.read(cx).shown.player.as_ref().unwrap().is_paused(), "came in paused");
    });

    // Next twice in quick succession moves two entries on.
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.next_track(cx));
        v.show.update(cx, |s, cx| s.next_track(cx));
    });
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.current, path(v.show.read(cx)))), (Some(0), Some(fixture("bframes_h264.mp4"))));

    // Stop while one is on its way: nothing arrives afterwards.
    send(vcx, Command::Play(3));
    send(vcx, Command::Stop);
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.active, v.show.read(cx).shown.player.is_some(), v.show.read(cx).opening.is_some())), (None, false, false));
}

#[gpui::test]
fn the_next_entry_is_preloaded_without_holding_up_the_one_playing(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("bframes_h264.mp4"), fixture("video_only.mp4")];
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    tick_until(&view, vcx, "the first file's picture", |v| v.shown.frame.is_some());
    // Past the wait after a start: the preload is asked for.
    view.update_in(vcx, |v, window, cx| {
        v.show.update(cx, |s, _| s.opened_at = Instant::now() - Duration::from_secs(5));
        v.tick(window, cx);
    });
    let before = view.read_with(vcx, |v, cx| {
        assert!(v.show.read(cx).preloading.is_some() && v.show.read(cx).preloaded.is_none(), "being opened in the background");
        position(v.show.read(cx))
    });
    drive(&view, vcx, 30);
    view.read_with(vcx, |v, cx| {
        assert!(position(v.show.read(cx)) > before + 0.1, "the file on screen stopped at {} while the next opened", position(v.show.read(cx)));
        assert!(v.show.read(cx).preloading.is_some() && v.show.read(cx).preloaded.is_none());
    });
    // Once it has opened it is kept, paused, and taken over without
    // opening it again.
    vcx.run_until_parked();
    let preloaded = view.read_with(vcx, |v, cx| {
        let (p, l) = v.show.read(cx).preloaded.as_ref().expect("the next entry preloaded");
        assert_eq!(*p, fixture("video_only.mp4"));
        let player = l.player.as_ref().expect("open");
        assert!(player.is_paused());
        player.id()
    });
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.next_track(cx)));
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).shown.player.as_ref().map(|p| p.id()), Some(preloaded), "the same open file, there and then");
        assert!(v.show.read(cx).opening.is_none() && v.show.read(cx).tabs.current == Some(1) && !v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
    });

    // One that arrives after the playlist has moved elsewhere is dropped.
    view.update_in(vcx, |v, window, cx| {
        v.show.update(cx, |s, _| s.repeat = Repeat::All);
        v.show.update(cx, |s, _| s.opened_at = Instant::now() - Duration::from_secs(5));
        v.tick(window, cx);
    });
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).preloading.as_ref().is_some_and(|(p, _)| *p == fixture("bframes_h264.mp4"))));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, _| s.autoplay = false));
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).preloaded.is_none() && v.show.read(cx).preloading.is_none()));
}
