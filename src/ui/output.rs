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
        if let Some(view) = native_view(window) {
            // Not now: AppKit answers a change of frame or style by calling
            // back into GPUI at once, which cannot be let in while a window
            // is being opened ("RefCell already borrowed"). After this
            // turn, and only if the window is still there.
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                if handle.update(cx, |_, _, _| ()).is_ok() {
                    cover_screen(view);
                }
            })
            .detach();
        }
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
fn cover_screen(view: usize) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_core_foundation::CGRect;
    // NSMainMenuWindowLevel, and the Space behaviours: on every Space,
    // staying put, out of Cmd-` cycling, beside full-screen apps.
    const ABOVE_MENU_BAR: isize = 24 + 1;
    const BEHAVIOUR: usize = (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8);
    // NSWindowStyleMaskBorderless (0) with NSWindowStyleMaskFullSizeContentView.
    const BORDERLESS: usize = 1 << 15;
    unsafe {
        let view = view as *mut AnyObject;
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

/// The window's native view, as a number so it can be kept for later. It
/// is only good on the main thread, and while the window is open.
#[cfg(all(target_os = "macos", not(test)))]
fn native_view(window: &Window) -> Option<usize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    Some(h.ns_view.as_ptr() as usize)
}
