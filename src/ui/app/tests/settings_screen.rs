//! The settings screen.

use super::*;

#[gpui::test]
fn upscaling_is_a_setting_that_reaches_the_picture(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(vec![fixture("video_only.mp4")], None, window, cx));
    tick_until(&view, vcx, "the first frame", |v| v.shown.frame.is_some());
    let frame_size = |view: &gpui::Entity<MediaPlayer>, vcx: &mut gpui::VisualTestContext| {
        view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.as_ref().map(|f| f.size()).map(|s| (s.width.0 as u32, s.height.0 as u32)).unwrap())
    };
    let (source, limit) = view.read_with(vcx, |v, cx| {
        let video = v.show.read(cx).shown.player.as_ref().unwrap().info().video.as_ref().unwrap();
        ((video.width, video.height), v.show.read(cx).limit)
    });
    assert_eq!(frame_size(&view, vcx), source, "off by default: frames at their own size");

    // Settings: the switch is the first row, Enter flips it.
    vcx.simulate_keystrokes("secondary-, enter");
    let Some(name) = upscale::available() else {
        // No GPU (Docker, CI): the switch stays off and says why.
        assert!(!view.read_with(vcx, |v, cx| v.show.read(cx).upscaling), "nothing to switch on");
        eprintln!("skipping the rest: no GPU upscaler here");
        return;
    };
    eprintln!("upscaling with {name}");
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).upscaling && v.show.read(cx).snapshot(false).upscaling), "on, and saved");
    vcx.simulate_keystrokes("escape");

    // YUV video is upscaled where it is drawn, and the test window draws
    // nothing: the setting must reach what the renderer asks, and its
    // report the info panel.
    if view.read_with(vcx, |v, cx| v.show.read(cx).shown.frame.as_ref().is_some_and(crate::ui::frame::Frame::is_drawn_yuv)) {
        let draw = view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().draw_upscale());
        assert!(draw.budget().is_some(), "on: the renderer is asked to upscale");
        let target = upscale::target_size(source, limit).expect("the small fixture gains from upscaling in the test window");
        draw.report(UpscaleStatus::Active { from: source, to: target });
        let status = view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().upscale_status());
        assert_eq!(status, UpscaleStatus::Active { from: source, to: target });
        assert!(MediaPlayer::upscale_label(&status).contains(name), "the info panel names the upscaler");
        view.update_in(vcx, |v, _, cx| v.show.update(cx, |s, cx| s.set_upscaling(false, cx)));
        assert!(draw.budget().is_none(), "off: the renderer is told not to");
        assert_eq!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().upscale_status()), UpscaleStatus::Off);
        return;
    }

    // Frames now arrive upscaled to fill the window, up to 2x.
    let target = upscale::target_size(source, limit).expect("the small fixture gains from upscaling in the test window");
    tick_until(&view, vcx, "an upscaled frame", |v| v.shown.frame.as_ref().is_some_and(|f| f.size().width.0 as u32 == target.0));
    assert_eq!(frame_size(&view, vcx), target);
    let status = view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().upscale_status());
    assert_eq!(status, UpscaleStatus::Active { from: source, to: target });
    assert!(MediaPlayer::upscale_label(&status).contains(name), "the info panel names the upscaler");

    // Paused, then switched off: the frame on screen goes back to the
    // source size without playing.
    view.update_in(vcx, |v, _, cx| {
        v.show.update(cx, |s, cx| s.play_pause(cx));
        v.show.update(cx, |s, cx| s.set_upscaling(false, cx));
    });
    tick_until(&view, vcx, "the paused frame at its own size", |v| v.shown.frame.as_ref().is_some_and(|f| f.size().width.0 as u32 == source.0));
    assert!(view.read_with(vcx, |v, cx| v.show.read(cx).shown.player.as_ref().unwrap().is_paused()), "still paused");
}

#[gpui::test]
fn the_settings_end_with_their_content_inside_the_window(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(Vec::new(), None, window, cx));
    for height in [500.0, 700.0, 900.0] {
        vcx.simulate_resize(gpui::size(px(1000.), px(height)));
        view.update_in(vcx, |v, window, cx| {
            v.settings = None;
            v.open_settings(&OpenSettings, window, cx);
            v.settings_tab(settings::SettingsTab::Remote, window, cx)
        });
        vcx.run_until_parked();
        let panel = vcx.debug_bounds("settings").unwrap();
        let body = vcx.debug_bounds("settings-body").unwrap();
        // Its bottom edge just under the scrolling part, with a gap
        // above the window's edge.
        assert!((panel.bottom() - body.bottom()).abs() <= px(1.), "{height}: panel {panel:?}, body {body:?}");
        assert!(panel.bottom() <= px(height) - px(16.), "{height}: panel {panel:?}");
    }
    // Too short for the Remote tab: it scrolls.
    vcx.simulate_resize(gpui::size(px(1000.), px(500.)));
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.settings_scroll.max_offset().height) > px(0.));
}

#[gpui::test]
fn settings_tabs_keep_up_and_down_to_their_rows(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(Vec::new(), None, window, cx));
    let at = |vcx: &mut gpui::VisualTestContext| view.read_with(vcx, |v, _| v.settings.as_ref().map(|s| (s.tab, s.selected)).unwrap());
    vcx.simulate_keystrokes("secondary-,");
    assert_eq!(at(vcx), (settings::SettingsTab::Playback, 0), "opens on playback");
    vcx.run_until_parked();
    let dissolve = vcx.debug_bounds("dissolve-choice").expect("the dissolve row");
    // Upscaling, stills, the dissolve, and round again.
    vcx.simulate_keystrokes("down down down");
    assert_eq!(at(vcx), (settings::SettingsTab::Playback, 0));
    vcx.simulate_keystrokes("up");
    assert_eq!(at(vcx), (settings::SettingsTab::Playback, 2));
    // Tab and Shift-Tab change tab, on its first row.
    let screens = view.update_in(vcx, |v, window, cx| v.screens(window, cx).len());
    vcx.simulate_keystrokes("tab");
    assert_eq!(at(vcx), (settings::SettingsTab::Outputs, 3));
    vcx.simulate_keystrokes("tab");
    let first_remote = settings::RowMap { screens }.remote();
    assert_eq!(at(vcx), (settings::SettingsTab::Remote, first_remote));
    vcx.simulate_keystrokes("up");
    assert_eq!(at(vcx), (settings::SettingsTab::Remote, first_remote + remote::ROWS - 1), "the last remote row");
    vcx.simulate_keystrokes("tab");
    assert_eq!(at(vcx), (settings::SettingsTab::Playback, 0), "wraps");
    vcx.simulate_keystrokes("shift-tab");
    assert_eq!(at(vcx).0, settings::SettingsTab::Remote);
    // A click on a tab shows it.
    vcx.run_until_parked();
    let outputs = vcx.debug_bounds("settings-tab-outputs").expect("outputs tab").center();
    vcx.simulate_click(outputs, gpui::Modifiers::none());
    assert_eq!(at(vcx), (settings::SettingsTab::Outputs, 3));
    // Another tab's rows are not there to click.
    vcx.simulate_click(gpui::point(dissolve.left() + px(30.), dissolve.center().y), gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, cx| !v.show.read(cx).transitions.on));
}

#[gpui::test]
fn the_footer_gear_opens_and_closes_settings(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(Vec::new(), None, window, cx));
    vcx.run_until_parked();
    let gear = vcx.debug_bounds("sb-settings").expect("gear in the footer").center();
    vcx.simulate_click(gear, gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, _| v.settings.is_some()), "a click opens settings");
    vcx.simulate_click(gear, gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, _| v.settings.is_none()), "a second click closes them");

    // The monitor button with nothing chosen opens settings too; a
    // second click (on the backdrop) closes them.
    let monitor = vcx.debug_bounds("sb-output").expect("monitor button in the footer").center();
    vcx.simulate_click(monitor, gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, _| v.settings.is_some()));
    vcx.simulate_click(monitor, gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, _| v.settings.is_none()));

    // With a display chosen it is a plain on/off switch.
    let display = test_display(&view, vcx);
    view.update_in(vcx, |v, window, cx| v.toggle_output(display, window, cx));
    vcx.run_until_parked();
    vcx.simulate_click(monitor, gpui::Modifiers::none());
    assert!(view.read_with(vcx, |v, _| !v.outputs.on && v.outputs.open.is_empty() && v.settings.is_none()));
    vcx.simulate_click(monitor, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.outputs.on && v.outputs.open.len() == 1));
}
