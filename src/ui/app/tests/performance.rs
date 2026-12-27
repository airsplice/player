//! Performance counting, the status bar's warning and redraws.

use super::*;

#[gpui::test]
fn the_status_bar_warns_while_playback_falls_behind(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], None, window, cx));
    tick_until(&view, vcx, "the first frame", |v| v.shown.frame.is_some());
    view.update(vcx, |v, cx| v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().set_paused(true)));
    // Close windows through the real tick: paused, nothing is lost.
    let close_window = |vcx: &mut gpui::VisualTestContext| {
        view.update_in(vcx, |v, window, cx| {
            v.show.update(cx, |s, _| s.stats.fps_since = Instant::now() - perf::WINDOW);
            v.tick(window, cx);
        });
        vcx.run_until_parked();
    };
    close_window(vcx);
    assert!(vcx.debug_bounds("sb-perf").is_none(), "no warning while playback keeps up");

    // A window in which five frames never reached the screen.
    view.update(vcx, |v, cx| {
        let p = v.show.read(cx).shown.player.as_ref().unwrap();
        let (lost, dropouts) = (p.lost_frames(), p.audio_dropouts());
        assert!(v.show.update(cx, |s, _| s.stats.watch.close(perf::Totals { lost_frames: lost + 5, dropouts, behind: None, seeking: false }, 0, 120, perf::WINDOW)));
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sb-perf").is_some(), "the warning shows");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).stats.watch.shown().map(|t| t.label())), Some("Dropping frames"));

    // Hovering it gives the numbers behind it.
    let warning = vcx.debug_bounds("sb-perf").unwrap();
    vcx.simulate_mouse_move(warning.center(), None, gpui::Modifiers::none());
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sb-perf-detail").is_some(), "the tooltip shows");
    assert_eq!(
        view.read_with(vcx, |v, cx| v.show.read(cx).stats.watch.detail().map(|d| d.lines())),
        Some(vec!["5 frames missed in 2 s".to_string()])
    );

    // It stays through ten clean seconds, so it never flickers, and goes
    // at twelve. (Read from state: GPUI never clears an element's debug
    // bounds once both frame buffers have drawn it.)
    for _ in 0..5 {
        close_window(vcx);
    }
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).stats.watch.shown()), Some(perf::Trouble::Frames), "still shown after ten seconds");
    close_window(vcx);
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).stats.watch.shown()), None, "gone at twelve");
}

#[gpui::test]
fn scrubbing_is_not_counted_as_frames_never_drawn(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], None, window, cx));
    tick_until(&view, vcx, "the first frame", |v| v.shown.frame.is_some());
    // Seek after seek with no render between: each frame replaces one
    // from before the seek, which the user moved on from.
    for paused in [true, false] {
        view.update_in(vcx, |v, window, cx| {
            v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().set_paused(paused));
            v.show.update(cx, |s, _| s.stats.never_drawn = 0);
            for at in [0.4, 1.2, 2.0, 2.8] {
                v.show.update(cx, |s, _| s.shown.player.as_mut().unwrap().seek(at));
                let deadline = Instant::now() + Duration::from_secs(5);
                let taken = v.show.read(cx).stats.fps_count;
                while v.show.read(cx).stats.fps_count == taken && Instant::now() < deadline {
                    v.tick(window, cx);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(v.show.read(cx).stats.fps_count > taken, "a frame for the seek to {at}");
            }
            assert_eq!(v.show.read(cx).stats.never_drawn, 0, "paused: {paused}");
        });
    }
}

/// Playing sound redraws the window only as the clock moves, and for
/// the level meters while they are on screen, 30 times a second.
/// (Every tick, 200 times a second, cost a Pi most of a core.)
#[gpui::test]
fn playing_audio_redraws_only_as_the_clock_and_meters_move(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("stereo.ogg")], None, window, cx));
    tick_until(&view, vcx, "playback", |v| v.shown.player.as_ref().is_some_and(|p| p.position() > 0.05));
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = notified.clone();
    let _watch = vcx.update(|_, cx| cx.observe(&view, move |_, _| count.set(count.get() + 1)));
    // One tick with the clock where it was last drawn.
    let tick = |vcx: &mut gpui::VisualTestContext, info_open: bool, since_draw: Duration| {
        notified.set(0);
        view.update_in(vcx, |v, window, cx| {
            v.show.update(cx, |s, _| s.info_open = info_open);
            v.show.update(cx, |s, _| s.stats.last_draw = Instant::now() - since_draw);
            v.show.update(cx, |s, _| {
                let p = s.shown.player.as_ref().unwrap();
                assert!(!p.is_paused() && p.info().audio.is_some(), "playing sound (needs an audio output)");
                s.stats.drawn_position = p.position();
            });
            v.tick(window, cx);
        });
        vcx.run_until_parked();
        notified.get()
    };
    let ms = Duration::from_millis;
    assert_eq!(tick(vcx, false, ms(100)), 0, "nothing moved, nothing to redraw");
    assert_eq!(tick(vcx, true, ms(5)), 0, "the meters were drawn 5 ms ago");
    assert!(tick(vcx, true, ms(40)) > 0, "the meters move 30 times a second");
}
