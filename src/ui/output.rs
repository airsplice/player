//! The external output: a fullscreen window on another display showing only
//! the picture, while the controls stay in the main window.

use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, DisplayId, Entity, MouseButton, Subscription, WeakEntity,
    Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, rgb,
};

use super::app::MediaPlayer;
use super::frame::Frame;

pub struct OutputView {
    player: WeakEntity<MediaPlayer>,
    main: AnyWindowHandle,
    /// The images last drawn here. Each window uploads images to its own
    /// atlas, so this window frees its copies when the picture changes.
    shown: Vec<Frame>,
    _observe: Subscription,
}

/// Open the output fullscreen on `display`, showing what `player` shows.
pub fn open(display: DisplayId, player: &Entity<MediaPlayer>, main: AnyWindowHandle, cx: &mut App) -> anyhow::Result<WindowHandle<OutputView>> {
    let options = WindowOptions {
        // macOS: a plain window on the display, then `cover_when_open`.
        // Elsewhere the system's full screen.
        window_bounds: Some(if cfg!(target_os = "macos") {
            WindowBounds::Windowed(cx.find_display(display).map_or_else(|| Bounds::maximized(Some(display), cx), |d| d.bounds()))
        } else {
            WindowBounds::Fullscreen(Bounds::maximized(Some(display), cx))
        }),
        display_id: Some(display),
        titlebar: None,
        // The main window keeps the keyboard.
        focus: false,
        show: true,
        kind: WindowKind::Normal,
        is_movable: false,
        is_minimizable: false,
        app_id: Some("airsplice-player".into()),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        // Not in tests: GPUI's test windows have no native window and
        // panic when asked for one.
        #[cfg(not(test))]
        airsplice_ui::screen::cover_when_open(window, cx);
        #[cfg(test)]
        let _ = window;
        cx.new(|cx| OutputView { player: player.downgrade(), main, shown: Vec::new(), _observe: cx.observe(player, |_, _, cx| cx.notify()) })
    })
}

impl OutputView {
    /// The picture on top: the one being shown, or faded in.
    pub fn shown(&self) -> Option<&Frame> {
        self.shown.last()
    }
}

impl Render for OutputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The picture, or during a dissolve the old one under the new.
        let (layers, intensity) = self.player.upgrade().map(|p| (p.read(cx).layers(true), p.read(cx).intensity())).unwrap_or((Vec::new(), 1.0));
        for old in std::mem::take(&mut self.shown) {
            if !layers.iter().any(|(l, _)| l.ptr_eq(&old)) {
                old.release(window);
            }
        }
        self.shown = layers.iter().map(|(l, _)| l.clone()).collect();
        let main = self.main;
        div()
            .id("output")
            .relative()
            .size_full()
            // Black only around the picture (see `letterbox`).
            .when(layers.is_empty(), |el| el.bg(rgb(0x000000)))
            // Keys always go to the controls: a click here (an operator
            // reaching for them) hands the keyboard back.
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = main.update(cx, |_, window, _| window.activate_window());
            })
            .children(layers.into_iter().map(|(p, opacity)| {
                div()
                    .absolute()
                    .inset_0()
                    .size_full()
                    .when(opacity < 1.0, |el| el.opacity(opacity))
                    .child(super::letterbox::bars(&p))
                    .child(p.element())
            }))
            // Dimmed by a remote: black over the picture.
            .when(intensity < 1.0, |el| el.child(div().absolute().inset_0().bg(rgb(0x000000)).opacity(1.0 - intensity)))
    }
}
