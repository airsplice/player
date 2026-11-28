//! Sharing: outputs to other apps and the network, set up in the settings.

use super::*;
use crate::output::{Kind, Picture, Sink};

/// A picture's size and its middle pixel (BGR).
type Seen = ((u32, u32), [u8; 3]);

/// What the test output was given.
static GOT: std::sync::Mutex<Vec<Seen>> = std::sync::Mutex::new(Vec::new());

struct Recorder;

impl Sink for Recorder {
    fn picture(&mut self, p: &Picture) {
        let (w, h) = p.image.size();
        let i = ((h / 2 * w + w / 2) * 4) as usize;
        let b = p.image.bgra();
        GOT.lock().unwrap().push(((w, h), [b[i], b[i + 1], b[i + 2]]));
    }
}

#[gpui::test]
fn an_output_switched_on_in_the_settings_gets_the_picture_at_its_size(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (dir, files) = slides("sharing");
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(files, None, window, cx));
    view.update_in(vcx, |v, _, _| v.sharing.enable(|_| Ok(Box::new(Recorder))));
    view.update_in(vcx, |v, window, cx| v.open_settings(&OpenSettings, window, cx));
    view.update_in(vcx, |v, window, cx| v.settings_tab(settings::SettingsTab::Outputs, window, cx));
    vcx.run_until_parked();
    let click = |vcx: &mut gpui::VisualTestContext, what: &'static str| {
        let at = vcx.debug_bounds(what).unwrap_or_else(|| panic!("no {what}")).center();
        vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    click(vcx, "sharing-omt");
    assert_eq!(view.read_with(vcx, |v, _| v.sharing.chosen.clone()), vec![Kind::Omt]);
    assert!(view.read_with(vcx, |v, _| v.snapshot(false).sharing.omt), "saved");
    // Left on the size row: 720p.
    view.update_in(vcx, |v, window, cx| {
        let ix = settings::RowMap { screens: v.screens(window, cx).len() }.sharing();
        v.settings_select(ix);
        v.settings_adjust(-1, window, cx);
    });
    assert_eq!(view.read_with(vcx, |v, _| v.snapshot(false).sharing.width), 1280);

    // The 16x9 slide arrives scaled to fill the canvas.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        view.update_in(vcx, |v, window, cx| v.tick(window, cx));
        if GOT.lock().unwrap().iter().any(|(size, _)| *size == (1280, 720)) {
            break;
        }
        assert!(Instant::now() < deadline, "no picture reached the output");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (_, middle) = *GOT.lock().unwrap().iter().rev().find(|(size, _)| *size == (1280, 720)).unwrap();
    // The first slide is RGB (0, 90, 90): BGR (90, 90, 0).
    assert_eq!(middle, [90, 90, 0]);

    // Off: it stops.
    click(vcx, "sharing-omt");
    assert!(view.read_with(vcx, |v, _| !v.sharing.running()));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn ndi_without_its_runtime_says_where_to_get_it(cx: &mut gpui::TestAppContext) {
    cx.update(bind_keys);
    let (view, vcx) = cx.add_window_view(|window, cx| MediaPlayer::new(Vec::new(), None, window, cx));
    view.update_in(vcx, |v, _, _| v.sharing.enable(|_| anyhow::bail!("NDI Runtime not installed")));
    view.update_in(vcx, |v, window, cx| v.open_settings(&OpenSettings, window, cx));
    view.update_in(vcx, |v, window, cx| v.settings_tab(settings::SettingsTab::Outputs, window, cx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("ndi-download").is_none(), "not until it is switched on");
    let at = vcx.debug_bounds("sharing-ndi").expect("the NDI row").center();
    vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
    vcx.simulate_click(at, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(view.read_with(vcx, |v, _| v.sharing.problems.get(&Kind::Ndi).cloned()), Some("NDI Runtime not installed".into()));
    assert!(vcx.debug_bounds("ndi-download").is_some(), "a link to NDI's download");
}
