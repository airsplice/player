//! Output windows on other displays, and the audio output device.

use super::*;

#[gpui::test]
fn settings_turn_outputs_on_and_off(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], None, window, cx));
    tick_until(&view, vcx, "the first frame", |v| v.shown.frame.is_some());
    let display = test_display(&view, vcx);

    // With no display chosen, the switch opens the settings to pick one.
    vcx.simulate_keystrokes("secondary-shift-f");
    assert!(view.read_with(vcx, |v, _| v.settings.as_ref().is_some_and(|s| s.tab == settings::SettingsTab::Outputs)), "the switch opens the outputs");
    vcx.simulate_keystrokes("escape");
    vcx.simulate_keystrokes("secondary-,");
    assert!(view.read_with(vcx, |v, _| v.settings.is_some()), "so does Cmd+,");

    // The display the controls are on is offered too.
    let screens = view.update_in(vcx, |v, window, cx| v.screens(window, cx));
    assert_eq!((screens.len(), screens[0].label.as_str(), screens[0].here), (1, "Display 1", true));

    // Tab to the outputs (Cmd+, opens on playback); Enter turns the
    // display on: the picture goes there and follows playback.
    vcx.simulate_keystrokes("tab enter");
    vcx.run_until_parked();
    let out = *output_windows(&view, vcx).first().expect("output open");
    assert_eq!(vcx.windows().len(), 2);
    let shows_current = |vcx: &mut gpui::VisualTestContext| {
        let frame = view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.clone()).unwrap();
        let _ = out.update(vcx, |_, window, _| window.refresh());
        vcx.run_until_parked();
        vcx.update(|_, cx| out.read(cx).unwrap().shown().is_some_and(|s| s.ptr_eq(&frame)))
    };
    assert!(shows_current(vcx), "first frame");
    let first = view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.clone()).unwrap();
    tick_until(&view, vcx, "a later frame", |v| v.shown.frame.as_ref().is_some_and(|f| !f.ptr_eq(&first)));
    assert!(shows_current(vcx), "later frame");
    assert_eq!(view.read_with(vcx, |v, _| v.outputs.status()).as_deref(), Some("Output: Display 1"));

    // Enter again turns it off.
    vcx.simulate_keystrokes("enter");
    assert_eq!(view.read_with(vcx, |v, _| (v.outputs.open.len(), v.outputs.chosen.len())), (0, 0));
    assert_eq!(vcx.windows().len(), 1, "output window closed");
    vcx.simulate_keystrokes("escape");

    // The status bar switch: off keeps the choice, on brings it back.
    view.update_in(vcx, |v, window, cx| v.toggle_output(display.clone(), window, cx));
    vcx.run_until_parked();
    assert_eq!(output_windows(&view, vcx).len(), 1);
    vcx.simulate_keystrokes("secondary-shift-f");
    assert!(output_windows(&view, vcx).is_empty(), "switched off");
    view.read_with(vcx, |v, _| {
        assert_eq!(v.outputs.chosen, std::slice::from_ref(&display), "the choice is kept");
        assert_eq!(v.outputs.status().as_deref(), Some("Outputs off"));
        assert!(!v.outputs.live());
    });
    vcx.simulate_keystrokes("secondary-shift-f");
    vcx.run_until_parked();
    assert_eq!(output_windows(&view, vcx).len(), 1, "switched back on");
    view.update_in(vcx, |v, window, cx| v.toggle_output(display.clone(), window, cx));
    assert!(output_windows(&view, vcx).is_empty());

    // Several outputs; one display not connected: the connected one
    // shows, the other is remembered and waited for.
    view.update_in(vcx, |v, window, cx| {
        v.toggle_output("unplugged".into(), window, cx);
        v.toggle_output(display.clone(), window, cx);
    });
    vcx.run_until_parked();
    assert_eq!(output_windows(&view, vcx).len(), 1);
    assert_eq!(view.read_with(vcx, |v, _| v.outputs.status()).as_deref(), Some("Outputs: Display 1, 1 not connected"));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).output_displays), ["unplugged".to_string(), display.clone()]);
    view.update_in(vcx, |v, window, cx| v.toggle_output(display.clone(), window, cx));
    assert_eq!(view.read_with(vcx, |v, _| v.outputs.status()).as_deref(), Some("Output: display not connected"));

    // An output window closed from outside counts as turning it off.
    view.update_in(vcx, |v, window, cx| v.toggle_output(display.clone(), window, cx));
    vcx.run_until_parked();
    let out = output_windows(&view, vcx)[0];
    let _ = out.update(vcx, |_, window, _| window.remove_window());
    vcx.run_until_parked();
    view.update_in(vcx, |v, window, cx| v.sync_output(window, cx));
    assert_eq!(view.read_with(vcx, |v, _| (v.outputs.open.len(), v.outputs.chosen.clone())), (0, vec!["unplugged".to_string()]));
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.is_some()), "playback carries on");
}

#[gpui::test]
fn choosing_an_audio_output_reopens_the_file_where_it_was(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("h264_aac.mp4")], None, window, cx));
    tick_until(&view, vcx, "the first frame", |v| v.shown.frame.is_some());
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, _| {
            let p = s.shown.player.as_mut().unwrap();
            p.set_paused(true);
            p.seek(1.5);
        });
    });
    tick_until(&view, vcx, "the frame at 1.5 s", |v| (v.shown.player.as_ref().unwrap().position() - 1.5).abs() < 0.1 && v.shown.frame.is_some());
    let before = view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.clone()).unwrap();
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).audio_output), None, "the system default to start with");

    // A device that is not really there: the file still opens, on the
    // system default, and the choice is kept for when it is connected.
    vcx.simulate_keystrokes("secondary-,");
    view.update(vcx, |v, cx| {
        v.show.update(cx, |s, _| s.audio.devices = vec![audio::OutputDevice { id: "coreaudio:desk".into(), name: "Desk speakers".into() }]);
        v.show.update(cx, |s, _| s.audio.listed_at = Instant::now());
    });
    // On the outputs tab, past the one display, Enter opens the list
    // on the current choice, under the button.
    vcx.simulate_keystrokes("tab down enter");
    assert_eq!(view.read_with(vcx, |v, _| v.settings.as_ref().unwrap().audio_menu), Some(0));
    let button = vcx.debug_bounds("audio-choice").expect("audio output button");
    let menu = vcx.debug_bounds("audio-menu").expect("audio output list");
    assert!(menu.top() >= button.bottom() && (menu.left() - button.left()).abs() < px(1.), "{menu:?} under {button:?}");
    // Escape closes only the list; so does a click elsewhere.
    vcx.simulate_keystrokes("escape");
    assert!(view.read_with(vcx, |v, _| v.settings.as_ref().is_some_and(|s| s.audio_menu.is_none())));
    vcx.simulate_keystrokes("enter");
    vcx.simulate_click(button.origin - gpui::point(px(0.), px(20.)), gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, _| v.settings.as_ref().is_some_and(|s| s.audio_menu.is_none())));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).audio.chosen.clone()), None, "nothing chosen yet");
    // Down to the device, Enter chooses it.
    vcx.simulate_keystrokes("enter down enter");
    view.read_with(vcx, |v, cx| {
        assert!(v.settings.as_ref().unwrap().audio_menu.is_none(), "the list closes");
        assert_eq!(v.show.read(cx).audio.chosen.as_deref(), Some("coreaudio:desk"));
        assert_eq!(v.show.read(cx).snapshot(false).audio_output.as_deref(), Some("coreaudio:desk"));
        assert!(v.show.read(cx).shown.error.is_none(), "{:?}", v.show.read(cx).shown.error);
        assert!(v.show.read(cx).shown.frame.as_ref().is_some_and(|f| f.ptr_eq(&before)), "the picture stays up meanwhile");
        let p = v.show.read(cx).shown.player.as_ref().unwrap();
        assert!(p.is_paused() && (p.position() - 1.5).abs() < 0.1, "paused where it was");
    });
    // Only a file opened again decodes a new frame while paused.
    tick_until(&view, vcx, "the reopened file's frame", |v| v.shown.frame.as_ref().is_some_and(|f| !f.ptr_eq(&before)));
    assert!(view.read_with(vcx, |v, cx| (v.show.read(cx).shown.player.as_ref().unwrap().position() - 1.5).abs() < 0.1));

    // The list opens on the device now; the system default is above it.
    vcx.simulate_keystrokes("enter");
    assert_eq!(view.read_with(vcx, |v, _| v.settings.as_ref().unwrap().audio_menu), Some(1));
    vcx.simulate_keystrokes("up enter");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).audio_output), None);
}

#[gpui::test]
fn the_output_display_is_remembered(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let store = SessionStore::new(media_folder("output-session").join("session.json"));
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], Some(store), window, cx)
    });
    let display = test_display(&view, vcx);
    view.update_in(vcx, |v, window, cx| {
        v.toggle_output(display.clone(), window, cx);
        v.show.update(cx, |s, _| s.save_session(true));
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.remove_window());
    vcx.run_until_parked();

    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
    });
    view.update_in(vcx, |v, window, cx| v.tick(window, cx));
    vcx.run_until_parked();
    assert_eq!(output_windows(&view, vcx).len(), 1, "the output reopens at launch");

    // Switched off when the app closed: stays off, choice kept.
    view.update_in(vcx, |v, window, cx| {
        v.toggle_outputs(&ToggleOutputs, window, cx);
        v.show.update(cx, |s, _| s.save_session(true));
    });
    vcx.update(|window, _| window.remove_window());
    vcx.run_until_parked();
    let (view, vcx) = cx.add_window_view({
        let store = store.clone();
        |window, cx| MediaPlayer::new(Vec::new(), Some(store), window, cx)
    });
    view.update_in(vcx, |v, window, cx| v.tick(window, cx));
    vcx.run_until_parked();
    assert!(output_windows(&view, vcx).is_empty());
    assert_eq!(view.read_with(vcx, |v, _| v.outputs.status()).as_deref(), Some("Outputs off"));
    let _ = std::fs::remove_dir_all(store.path().parent().unwrap());
}
