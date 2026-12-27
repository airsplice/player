//! Remote control: commands, play modes and its settings.

use super::*;

#[gpui::test]
fn remote_commands_play_pause_stop_and_set_levels(cx: &mut gpui::TestAppContext) {
    use crate::remote::Command;
    cx.update(bind_keys);
    let (dir, files) = slides("remote-commands");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    // A clip asked for is opened in the background: each command is
    // followed here by letting that finish.
    let send = |vcx: &mut gpui::VisualTestContext, c: Command| {
        view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.remote_command(c, cx)));
        vcx.run_until_parked();
    };
    let playing = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().map(|p| !p.is_paused()));

    // As a listener sends them: carried out as they arrive.
    let events = view.read_with(vcx, |v, cx| v.show.read(cx).remote.events.clone());
    assert!(events.send(crate::remote::Event::Command(Command::Play(2))));
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).tabs.current), Some(1));
    // A sweep across the clips while the window was busy: only the clip
    // it ended on is opened.
    let opens = view.read_with(vcx, |v, cx| v.show.read(cx).opens);
    for clip in [1, 2, 3, 1, 2, 3, 1] {
        assert!(events.send(crate::remote::Event::Command(Command::Play(clip))));
    }
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).opens - opens)), (Some(0), 1), "one open, of the last clip asked for");
    assert!(events.send(crate::remote::Event::Command(Command::Play(2))));
    vcx.run_until_parked();
    // Clips count from 1.
    send(vcx, Command::Play(3));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).tabs.current), Some(2));
    send(vcx, Command::Play(9));
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).notice.clone())), (Some(2), Some("No clip 9: the playlist has 3 entries".into())));

    // Pause and play set the state; they never toggle it.
    send(vcx, Command::Pause);
    send(vcx, Command::Pause);
    assert_eq!(playing(vcx), Some(false));
    send(vcx, Command::Resume);
    send(vcx, Command::Resume);
    assert_eq!(playing(vcx), Some(true));

    send(vcx, Command::Volume(0.25));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).volume), 0.25);
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).remote.status()), None, "nothing set yet");
    send(vcx, Command::Intensity(0.4));
    send(vcx, Command::EndMode(EndMode::Loop));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).remote.status()), Some("Loop  ·  Intensity 40%".into()));
    tick_until(&view, vcx, "the slide's picture", |v| v.shown.frame.is_some());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sb-remote").is_some(), "shown in the status bar");
    assert!(vcx.debug_bounds("intensity").is_some(), "the picture dimmed");
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).upcoming()), None, "looping, so nothing comes next");

    // Stop closes the clip: black.
    send(vcx, Command::Stop);
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.active, v.show.read(cx).shown.player.is_some())), (None, false));
    send(vcx, Command::Stop);
    send(vcx, Command::Next);
    assert_eq!(playing(vcx), Some(true));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_remotes_play_mode_decides_how_a_clip_ends(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("remote-end");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(1, cx)));
    let set = |vcx: &mut gpui::VisualTestContext, mode: EndMode| {
        view.update_in(vcx, |v, _, cx| {
            v.show.update(cx, |s, cx| s.remote_command(crate::remote::Command::EndMode(mode), cx));
            v.show.update(cx, |s, cx| s.play_index(0, cx));
        });
        vcx.run_until_parked();
    };

    // Hold: the slide ends and stays, autoplay or not.
    set(vcx, EndMode::Hold);
    tick_until(&view, vcx, "the slide to end", |v| v.shown.ended);
    assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).tabs.current, v.show.read(cx).shown.frame.is_some())), (Some(0), true), "held on its picture");

    // Loop: it plays again.
    set(vcx, EndMode::Loop);
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1600) {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
        assert_eq!(view.read_with(vcx, |v, cx| (v.show.read(cx).shown.ended, v.show.read(cx).tabs.current)), (false, Some(0)), "looping");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Black: it closes.
    set(vcx, EndMode::Black);
    tick_until(&view, vcx, "the slide to close", |v| v.tabs.active.is_none());

    // Playlist: as autoplay says. The command turned it off; switched
    // back on, it moves on again.
    set(vcx, EndMode::Playlist);
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).autoplay));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.toggle_autoplay(cx)));
    tick_until(&view, vcx, "the second slide", |v| v.tabs.current == Some(1));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_remote_turns_autoplay_off(cx: &mut gpui::TestAppContext) {
    use crate::remote::Command;
    cx.update(bind_keys);
    let (dir, files) = slides("remote-autoplay");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_still_seconds(1, cx)));
    let autoplay = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| v.show.read(cx).autoplay);
    let switch_on = |vcx: &mut gpui::VisualTestContext| view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.toggle_autoplay(cx)));
    assert!(autoplay(vcx), "on by default");

    // Switching any remote on turns it off; switching one off leaves it.
    // (The app never enabled the listeners, so no ports open.)
    for row in [remote::OSC_ROW, remote::DMX_ROW, remote::MSC_ROW] {
        view.update_in(vcx, |v, _, cx| v.remote_toggle(row, false, cx));
        assert!(!autoplay(vcx), "row {row} switched on");
        switch_on(vcx);
        view.update_in(vcx, |v, _, cx| v.remote_toggle(row, false, cx));
        assert!(autoplay(vcx), "row {row} switched off");
    }

    // Switched back on by hand, it is followed until a remote sends
    // anything.
    view.update_in(vcx, |v, _, cx| v.remote_toggle(remote::DMX_ROW, false, cx));
    switch_on(vcx);
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.play_index(0, cx)));
    tick_until(&view, vcx, "the second slide", |v| v.tabs.current == Some(1));
    view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.remote_command(Command::Play(1), cx)));
    assert!(!autoplay(vcx) && !view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).autoplay), "off, and saved");
    tick_until(&view, vcx, "the slide to end", |v| v.shown.ended);
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).tabs.current), Some(0), "stayed on it");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn remote_control_is_set_up_in_the_settings(cx: &mut gpui::TestAppContext) {
    use crate::remote::Protocol;
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(Vec::new(), None, window, cx));
    view.update_in(vcx, |v, window, cx| v.open_settings(&OpenSettings, window, cx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("remote-osc").is_none(), "on its own tab");
    let click = |vcx: &mut gpui::VisualTestContext, what: &'static str| {
        vcx.run_until_parked();
        let b = vcx.debug_bounds(what).unwrap_or_else(|| panic!("no {what}"));
        // Rows by their label, at the left; buttons and fields in the
        // middle.
        let at = if matches!(what, "remote-osc" | "remote-dmx" | "remote-volume") { gpui::point(b.left() + px(30.), b.center().y) } else { b.center() };
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    let settings = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, cx| v.show.read(cx).remote.settings.clone());
    assert!(!settings(vcx).osc && !settings(vcx).dmx, "off until switched on");
    click(vcx, "settings-tab-remote");

    click(vcx, "remote-osc");
    assert!(settings(vcx).osc);
    // Click the port to type one.
    click(vcx, "remote-osc-port");
    vcx.simulate_keystrokes("9 0 0 1");
    assert_eq!(settings(vcx).osc_port, 9001);

    click(vcx, "remote-dmx");
    click(vcx, "remote-sacn");
    assert_eq!((settings(vcx).dmx, settings(vcx).protocol, settings(vcx).universe), (true, Protocol::Sacn, 1), "sACN universes start at 1");
    click(vcx, "remote-clip-2");
    click(vcx, "remote-volume");
    // The address is kept so every channel fits in the universe.
    click(vcx, "remote-address-value");
    vcx.simulate_keystrokes("6 0 0");
    assert_eq!(settings(vcx).address, 509);
    assert_eq!(settings(vcx).patch(), "Universe 1, channels 509 to 512: clip (coarse, fine), control, volume");
    // Left and Right step the number.
    vcx.simulate_keystrokes("left");
    assert_eq!(settings(vcx).address, 508);

    // The ? beside an option opens what its values do, without
    // changing it; Escape closes only that.
    click(vcx, "remote-help-control");
    let help = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, _| v.settings.as_ref().and_then(|s| s.help));
    assert!(help(vcx).is_some() && vcx.debug_bounds("remote-help").is_some(), "the help card is open");
    assert!(settings(vcx).personality.control, "and the channel is still on");
    vcx.simulate_keystrokes("escape");
    assert!(help(vcx).is_none() && view.read_with(vcx, |v, _| v.settings.is_some()));
    click(vcx, "remote-help-clip");
    click(vcx, "remote-help-clip");
    assert!(help(vcx).is_none(), "a second click closes it");

    // Each channel shows its value as the desk sends it, and a dash
    // once it goes quiet.
    let send = |vcx: &mut gpui::VisualTestContext, e: crate::remote::Event| {
        view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.remote_event(e, cx)));
        vcx.run_until_parked();
    };
    send(vcx, crate::remote::Event::Levels([0, 7, 20, 128, 0]));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).remote.settings.channel_info(remote::CLIP_ROW, v.show.read(cx).remote.levels)), Some(("Ch 508, 509".into(), Some("7".into()))));
    assert!(vcx.debug_bounds("remote-clip-level").is_some() && vcx.debug_bounds("remote-volume-level").is_some());
    send(vcx, crate::remote::Event::Receiving(crate::remote::Source::Dmx, false));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).remote.levels), None);

    // MIDI Show Control: below DMX, so Up from the top wraps to its
    // last row and scrolls it into view.
    vcx.simulate_keystrokes("escape");
    view.update_in(vcx, |v, window, cx| {
        v.open_settings(&OpenSettings, window, cx);
        v.settings_tab(settings::SettingsTab::Remote, window, cx);
    });
    vcx.simulate_keystrokes("up");
    vcx.simulate_keystrokes("left");
    assert!(!settings(vcx).msc && settings(vcx).msc_any_format, "Left on the format row picks Any");
    vcx.simulate_keystrokes("right");
    assert!(!settings(vcx).msc_any_format, "Right picks video only");
    click(vcx, "remote-msc");
    assert!(settings(vcx).msc);
    click(vcx, "remote-msc-device-value");
    vcx.simulate_keystrokes("1 5 0");
    assert_eq!(settings(vcx).msc_device, 111, "device IDs end at 111");
    send(vcx, crate::remote::Event::Msc("GO 3".into()));
    assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).remote.msc_last.clone()).as_deref(), Some("GO 3"));

    let saved = view.read_with(vcx, |v, cx| v.show.read(cx).snapshot(false).remote);
    assert_eq!((saved.msc, saved.msc_device, saved.msc_any_format), (true, 111, false));
    assert_eq!((saved.osc, saved.osc_port, saved.dmx_protocol.as_str(), saved.dmx_address), (true, 9001, "sacn", 508));
    assert!(saved.dmx_wide_clip && saved.dmx_control && saved.dmx_volume && !saved.dmx_intensity);
    // Tests never open ports.
    view.update(vcx, |v, cx| v.show.update(cx, |s, _| s.remote.sync(false)));
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).remote.running.is_none()));
}
