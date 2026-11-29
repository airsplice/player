//! The external output: a fullscreen window on another display showing only
//! the picture, while the controls stay in the main window.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, DisplayId, Entity, MouseButton, ObjectFit, RenderImage, Subscription, WeakEntity,
    Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, img, rgb,
};

use super::app::MediaPlayer;

pub struct OutputView {
    player: WeakEntity<MediaPlayer>,
    main: AnyWindowHandle,
    /// The images last drawn here. Each window uploads images to its own
    /// atlas, so this window frees its copies when the picture changes.
    shown: Vec<Arc<RenderImage>>,
    _observe: Subscription,
}

/// Open the output fullscreen on `display`, showing what `player` shows.
pub fn open(display: DisplayId, player: &Entity<MediaPlayer>, main: AnyWindowHandle, cx: &mut App) -> anyhow::Result<WindowHandle<OutputView>> {
    let options = WindowOptions {
        // macOS: a plain window on the display, then `cover_screen`.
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
        #[cfg(all(target_os = "macos", not(test)))]
        cover_screen(window);
        #[cfg(not(all(target_os = "macos", not(test))))]
        let _ = window;
        cx.new(|cx| OutputView { player: player.downgrade(), main, shown: Vec::new(), _observe: cx.observe(player, |_, _, cx| cx.notify()) })
    })
}

/// macOS: over the whole screen, menu bar included, as show software does.
/// GPUI makes even a window without a title bar "titled" (it draws its own),
/// and macOS keeps a titled window's frame below the menu bar whatever its
/// level, so the window is made borderless (keeping the full-size content
/// GPUI expects), put above the menu bar's level and on every Space, and
/// given the screen's whole frame. A borderless window cannot take the
/// keyboard, which the controls keep anyway.
#[cfg(all(target_os = "macos", not(test)))]
fn cover_screen(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_core_foundation::CGRect;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // NSMainMenuWindowLevel, and the Space behaviours: on every Space,
    // staying put, out of Cmd-` cycling, beside full-screen apps.
    const ABOVE_MENU_BAR: isize = 24 + 1;
    const BEHAVIOUR: usize = (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8);
    // NSWindowStyleMaskBorderless (0) with NSWindowStyleMaskFullSizeContentView.
    const BORDERLESS: usize = 1 << 15;
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return };
    unsafe {
        let view = h.ns_view.as_ptr() as *mut AnyObject;
        let ns_window: *mut AnyObject = msg_send![view, window];
        if ns_window.is_null() {
            return;
        }
        let screen: *mut AnyObject = msg_send![ns_window, screen];
        if screen.is_null() {
            return;
        }
        let frame: CGRect = msg_send![screen, frame];
        let _: () = msg_send![ns_window, setStyleMask: BORDERLESS];
        let _: () = msg_send![ns_window, setLevel: ABOVE_MENU_BAR];
        let _: () = msg_send![ns_window, setCollectionBehavior: BEHAVIOUR];
        let _: () = msg_send![ns_window, setFrame: frame, display: true];
    }
}

impl OutputView {
    /// The picture on top: the one being shown, or faded in.
    pub fn shown(&self) -> Option<&Arc<RenderImage>> {
        self.shown.last()
    }
}

impl Render for OutputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The picture, or during a dissolve the old one under the new.
        let (layers, intensity) = self.player.upgrade().map(|p| (p.read(cx).layers(true), p.read(cx).intensity())).unwrap_or((Vec::new(), 1.0));
        for old in std::mem::take(&mut self.shown) {
            if !layers.iter().any(|(l, _)| Arc::ptr_eq(l, &old)) {
                let _ = window.drop_image(old);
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
                    .child(img(p).absolute().inset_0().size_full().object_fit(ObjectFit::Contain))
            }))
            // Dimmed by a remote: black over the picture.
            .when(intensity < 1.0, |el| el.child(div().absolute().inset_0().bg(rgb(0x000000)).opacity(1.0 - intensity)))
    }
}
