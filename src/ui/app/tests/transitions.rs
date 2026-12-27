//! Dissolves between entries, and each entry's transition.

use super::*;

#[gpui::test]
fn picking_an_entry_dissolves_into_it_with_both_playing(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let files = vec![fixture("h264_aac.mp4"), fixture("vp8_opus.webm")];
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.set_dissolve(true, cx));
        v.show.update(cx, |s, cx| s.set_dissolve_secs(0.5, cx));
    });
    tick_until(&view, vcx, "the first video", |v| v.shown.frame.is_some());
    let volume = view.read_with(vcx, |v, cx| v.show.read(cx).volume);

    // Next: the first file keeps playing underneath, the second opens
    // silent and fades in over it.
    vcx.simulate_keystrokes("n");
    view.read_with(vcx, |v, cx| {
        let out = v.show.read(cx).transitions.outgoing.as_ref().expect("dissolving");
        let out = out.loaded.player.as_ref().expect("the old file still open");
        assert_eq!(v.show.read(cx).tabs.current, Some(1));
        assert!(!out.is_paused(), "the old file keeps playing");
        assert_eq!(v.show.read(cx).shown.player.as_ref().unwrap().volume().unwrap_or(0.0), 0.0, "the new one starts silent");
    });
    tick_until(&view, vcx, "the fade to start", |v| v.dissolve_progress().is_some_and(|p| p > 0.0));
    let mut seen = vec![];
    let started = Instant::now();
    while view.read_with(vcx, |v, cx| v.show.read(cx).transitions.outgoing.is_some()) {
        assert!(started.elapsed() < Duration::from_secs(3), "the dissolve did not end");
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
        view.read_with(vcx, |v, cx| {
            let Some(p) = v.show.read(cx).dissolve_progress() else { return };
            let layers = v.show.read(cx).layers(false);
            assert_eq!(layers.len(), 2, "old picture under the new");
            assert_eq!(layers[0].1, 1.0);
            assert!(layers[1].1 > 0.0 && layers[1].1 <= 1.0);
            let out = v.show.read(cx).transitions.outgoing.as_ref().and_then(|o| o.loaded.player.as_ref()).and_then(|p| p.volume());
            let inc = v.show.read(cx).shown.player.as_ref().and_then(|p| p.volume());
            seen.push((p, out, inc));
        });
        std::thread::sleep(Duration::from_millis(10));
    }
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(400), "lasted its length, not {took:?}");
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "the fade only moves forward");
    // With an audio device, the sound crossfades: the old one fades
    // out as the new one fades in.
    let sound: Vec<(f32, f32)> = seen.iter().filter_map(|&(_, o, i)| Some((o?, i?))).collect();
    if sound.len() >= 2 {
        assert!(sound.windows(2).all(|w| w[1].0 <= w[0].0 + 1e-6 && w[1].1 + 1e-6 >= w[0].1), "{sound:?}");
        assert!(sound.first().unwrap().0 > sound.last().unwrap().0);
    }
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.show.read(cx).layers(false).len(), 1, "just the new picture");
        if let Some(level) = v.show.read(cx).shown.player.as_ref().unwrap().volume() {
            assert_eq!(level, volume, "full volume once it is over");
        }
    });

    // Pausing mid-dissolve settles on the new file; so does a tab switch.
    vcx.simulate_keystrokes("p");
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).transitions.outgoing.is_some()));
    vcx.simulate_keystrokes("space");
    view.read_with(vcx, |v, cx| {
        assert!(v.show.read(cx).transitions.outgoing.is_none() && v.show.read(cx).tabs.current == Some(0));
        assert!(v.show.read(cx).shown.player.as_ref().unwrap().is_paused());
    });

    // Off: picking an entry cuts.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_dissolve(false, cx)));
    vcx.simulate_keystrokes("n");
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).transitions.outgoing.is_none() && v.show.read(cx).tabs.current == Some(1)));
}

#[gpui::test]
fn autoplay_starts_the_dissolve_before_the_entry_ends(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("dissolve-autoplay");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.set_still_seconds(2, cx));
        v.show.update(cx, |s, cx| s.set_dissolve(true, cx));
        v.show.update(cx, |s, cx| s.set_dissolve_secs(0.5, cx));
    });
    tick_until(&view, vcx, "the second slide", |v| v.tabs.current == Some(1));
    // Half a second early: the first slide has time left, and shows
    // under the second as it fades in.
    view.read_with(vcx, |v, cx| {
        let out = v.show.read(cx).transitions.outgoing.as_ref().and_then(|o| o.loaded.player.as_ref()).expect("dissolving from the first slide");
        let left = out.info().duration.unwrap() - out.position();
        assert!((0.3..=0.55).contains(&left), "{left} s left");
        assert!(!out.is_finished());
    });
    tick_until(&view, vcx, "the dissolve to end", |v| v.transitions.outgoing.is_none());
    // Entries shorter than two dissolves play out, then dissolve.
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_dissolve_secs(1.5, cx)));
    tick_until(&view, vcx, "the third slide", |v| v.tabs.current == Some(2));
    view.read_with(vcx, |v, cx| {
        let out = v.show.read(cx).transitions.outgoing.as_ref().and_then(|o| o.loaded.player.as_ref()).expect("dissolving from the second slide");
        assert!(out.is_finished(), "the second slide played out");
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_dissolve_is_set_in_the_settings(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![], None, window, cx));
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).transitions.on && v.show.read(cx).transitions.secs == 1.0), "off, 1 s by default");
    // Past upscaling and stills; Enter switches it on, Right lengthens it.
    vcx.simulate_keystrokes("secondary-, down down enter right right");
    view.read_with(vcx, |v, cx| {
        assert!(v.show.read(cx).transitions.on && v.show.read(cx).transitions.secs == 2.0);
        let saved = v.show.read(cx).snapshot(false);
        assert!(saved.dissolve && saved.dissolve_seconds == 2.0, "saved");
    });
    // The length buttons set the length without switching it.
    vcx.run_until_parked();
    let minus = vcx.debug_bounds("dissolve-less").expect("the shorter button").center();
    vcx.simulate_click(minus, gpui::Modifiers::none());
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).transitions.on, v.show.read(cx).transitions.secs)), (true, 1.5));
    // Clicking the row itself switches it off.
    let row = vcx.debug_bounds("dissolve-choice").expect("the dissolve row");
    vcx.simulate_click(gpui::point(row.left() + px(12.), row.center().y), gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).transitions.on));
}

#[gpui::test]
fn each_clips_transition_is_set_from_the_button_beside_repeat(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("transition-button");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.play_index(1, cx)));
    let click = |vcx: &mut gpui::VisualTestContext, what: &'static str| {
        vcx.run_until_parked();
        let b = vcx.debug_bounds(what).unwrap_or_else(|| panic!("no {what}"));
        // Menu rows by their label, at the left; buttons in the middle.
        let at = if what.starts_with("transition-") && !what.ends_with("less") && !what.ends_with("more") {
            gpui::point(b.left() + px(30.), b.center().y)
        } else {
            b.center()
        };
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    let state = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| (v.show.read(cx).playlist.entry_dissolve.clone(), v.show.read(cx).transitions.menu_open));

    // The button opens the menu; Dissolve gives the clip on screen its
    // own dissolve, at the setting's length, and closes it.
    click(vcx, "transition");
    assert!(state(vcx).1, "menu open");
    click(vcx, "transition-dissolve");
    assert_eq!(state(vcx), (vec![None, Some(1.0), None], false), "only the clip on screen");

    // The length steps without closing the menu, and stops at the shortest.
    click(vcx, "transition");
    click(vcx, "transition-more");
    click(vcx, "transition-more");
    assert_eq!(state(vcx), (vec![None, Some(2.0), None], true));
    for _ in 0..5 {
        click(vcx, "transition-less");
    }
    assert_eq!(state(vcx).0[1], Some(0.5));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).entry_dissolve), [None, Some(0.5), None], "saved");

    click(vcx, "transition-cut");
    assert_eq!(state(vcx), (vec![None, Some(0.0), None], false));
    // Dissolve again comes back at the setting's length.
    click(vcx, "transition");
    click(vcx, "transition-dissolve");
    assert_eq!(state(vcx).0[1], Some(1.0));
    click(vcx, "transition");
    click(vcx, "transition-setting");
    assert_eq!(state(vcx), (vec![None, None, None], false), "follows the setting again");

    // A click elsewhere closes the menu and changes nothing.
    click(vcx, "transition");
    click(vcx, "pl-autoplay");
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).transitions.menu_open, v.show.read(cx).autoplay)), (false, true));

    // Nothing on screen: no button. (Checked on the view: GPUI's test
    // map of drawn elements keeps entries from earlier frames.)
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.close_active_tab(cx));
        assert!(v.render_transition_button(cx).is_none());
    });
    let _ = std::fs::remove_dir_all(dir);
}
