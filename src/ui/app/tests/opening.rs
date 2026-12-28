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

/// Tick the show for a while without letting background work run.
fn drive_show(show: &gpui::Entity<Show>, cx: &mut gpui::TestAppContext, ticks: usize) {
    for _ in 0..ticks {
        show.update(cx, |v, cx| v.tick(cx));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn a_play_command_does_not_wait_for_the_file_and_the_later_of_two_plays(cx: &mut gpui::TestAppContext) {
    // Video only, so no audio device is needed.
    let files = vec![fixture("bframes_h264.mp4"), fixture("video_only.mp4"), fixture("hd_h264.mp4")];
    let show = cx.new(|cx| Show::headless(files, None, cx));
    cx.run_until_parked();
    let send = |cx: &mut gpui::TestAppContext, c: Command| show.update(cx, |v, cx| v.remote_command(c, cx));
    show_until(&show, cx, "the first file's picture", |v| v.shown.frame.is_some());

    // A remote's Play: it comes back at once, with the file not yet open
    // and the one on screen still playing.
    send(cx, Command::Play(2));
    show.read_with(cx, |v, _| {
        assert_eq!(v.opening.as_ref().map(|o| o.ix), Some(1), "being opened");
        assert_eq!((v.tabs.current, path(v)), (Some(0), Some(fixture("bframes_h264.mp4"))), "the first file is still on screen");
        assert!(!v.shown.player.as_ref().unwrap().is_paused());
    });
    // The app is driven on while the open is held back: the file on
    // screen plays on, and its pictures keep coming.
    // The picture itself is kept, not its id: an id is only good while
    // its picture is alive, and a later one can be given the same.
    let (before, frame) = show.read_with(cx, |v, _| (position(v), v.shown.frame.clone().expect("a picture")));
    drive_show(&show, cx, 30);
    show.read_with(cx, |v, _| {
        assert!(position(v) > before + 0.1, "the file on screen stopped at {} while another opened", position(v));
        assert!(v.shown.frame.as_ref().is_some_and(|f| !f.ptr_eq(&frame)), "its picture stood still");
        assert!(v.opening.is_some() && v.preloading.is_none(), "still being opened, and nothing preloaded meanwhile");
    });

    // A second Play before the first has opened: the later one is what
    // plays, and the earlier never reaches the screen.
    send(cx, Command::Play(3));
    cx.run_until_parked();
    show.read_with(cx, |v, _| {
        assert_eq!((v.tabs.current, path(v)), (Some(2), Some(fixture("hd_h264.mp4"))));
        assert!(v.opening.is_none() && !v.shown.player.as_ref().unwrap().is_paused());
    });
    drive_show(&show, cx, 5);
    cx.run_until_parked();
    assert_eq!(show.read_with(cx, |v, _| v.tabs.current), Some(2), "stayed on the later one");

    // Play then Pause, as a desk sends a look: it arrives paused, though
    // it had not opened when the pause came.
    send(cx, Command::Play(2));
    send(cx, Command::Pause);
    assert!(show.read_with(cx, |v, _| !v.shown.player.as_ref().unwrap().is_paused()), "what is on screen plays on until then");
    cx.run_until_parked();
    show.read_with(cx, |v, _| {
        assert_eq!(v.tabs.current, Some(1));
        assert!(v.shown.player.as_ref().unwrap().is_paused(), "came in paused");
    });

    // Next twice in quick succession moves two entries on.
    show.update(cx, |v, cx| {
        v.next_track(cx);
        v.next_track(cx);
    });
    cx.run_until_parked();
    assert_eq!(show.read_with(cx, |v, _| (v.tabs.current, path(v))), (Some(0), Some(fixture("bframes_h264.mp4"))));

    // Stop while one is on its way: nothing arrives afterwards.
    send(cx, Command::Play(3));
    send(cx, Command::Stop);
    cx.run_until_parked();
    assert_eq!(show.read_with(cx, |v, _| (v.tabs.active, v.shown.player.is_some(), v.opening.is_some())), (None, false, false));
}

#[gpui::test]
fn the_next_entry_is_preloaded_without_holding_up_the_one_playing(cx: &mut gpui::TestAppContext) {
    let files = vec![fixture("bframes_h264.mp4"), fixture("video_only.mp4")];
    let show = cx.new(|cx| Show::headless(files, None, cx));
    cx.run_until_parked();
    show_until(&show, cx, "the first file's picture", |v| v.shown.frame.is_some());
    // Past the wait after a start: the preload is asked for.
    show.update(cx, |v, cx| {
        v.opened_at = Instant::now() - Duration::from_secs(5);
        v.tick(cx);
    });
    let before = show.read_with(cx, |v, _| {
        assert!(v.preloading.is_some() && v.preloaded.is_none(), "being opened in the background");
        position(v)
    });
    drive_show(&show, cx, 30);
    show.read_with(cx, |v, _| {
        assert!(position(v) > before + 0.1, "the file on screen stopped at {} while the next opened", position(v));
        assert!(v.preloading.is_some() && v.preloaded.is_none());
    });
    // Once it has opened it is kept, paused, and taken over without
    // opening it again.
    cx.run_until_parked();
    let preloaded = show.read_with(cx, |v, _| {
        let (p, l) = v.preloaded.as_ref().expect("the next entry preloaded");
        assert_eq!(*p, fixture("video_only.mp4"));
        let player = l.player.as_ref().expect("open");
        assert!(player.is_paused());
        player.id()
    });
    show.update(cx, |v, cx| v.next_track(cx));
    show.read_with(cx, |v, _| {
        assert_eq!(v.shown.player.as_ref().map(|p| p.id()), Some(preloaded), "the same open file, there and then");
        assert!(v.opening.is_none() && v.tabs.current == Some(1) && !v.shown.player.as_ref().unwrap().is_paused());
    });

    // One that arrives after the playlist has moved elsewhere is dropped.
    show.update(cx, |v, cx| {
        v.repeat = Repeat::All;
        v.opened_at = Instant::now() - Duration::from_secs(5);
        v.tick(cx);
    });
    assert!(show.read_with(cx, |v, _| v.preloading.as_ref().is_some_and(|(p, _)| *p == fixture("bframes_h264.mp4"))));
    show.update(cx, |v, _| v.autoplay = false);
    cx.run_until_parked();
    assert!(show.read_with(cx, |v, _| v.preloaded.is_none() && v.preloading.is_none()));
}
