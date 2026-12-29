use std::path::PathBuf;

use gpui::{
    App, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions, point, prelude::*,
    px, size,
};
use airsplice_player::ui::app::{self, MediaPlayer, OpenFiles, OpenSettings, Quit, SavePlaylist};
use airsplice_player::ui::icons::Assets;
use airsplice_player::ui::session::SessionStore;

/// What people see the app called.
const TITLE: &str = "Airsplice Player";

/// The Dock icon when run outside an app bundle, as with `cargo run`; a
/// bundle has its own.
#[cfg(target_os = "macos")]
fn dock_icon() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    const ICON: &[u8] = include_bytes!("../assets/icon.png");
    // SAFETY: AppKit and Foundation calls on the main thread, with the
    // types they take; the image lives as long as the app.
    unsafe {
        let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
        let id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
        if !id.is_null() {
            return;
        }
        let data: *mut AnyObject = msg_send![class!(NSData), dataWithBytes: ICON.as_ptr().cast::<std::ffi::c_void>(), length: ICON.len()];
        let image: *mut AnyObject = msg_send![class!(NSImage), alloc];
        let image: *mut AnyObject = msg_send![image, initWithData: data];
        if image.is_null() {
            return;
        }
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, setApplicationIconImage: image];
    }
}

fn main() {
    // Before anything else allocates on another thread.
    airsplice_memory::return_large_blocks();
    airsplice_omt::limit_workers();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,symphonia_core=error")).init();
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    // Find the GPU upscaler in the background, so the settings can name it.
    airsplice_player::media::upscale::warm_up();

    Application::new().with_assets(Assets).run(move |cx: &mut App| {
        #[cfg(target_os = "macos")]
        dock_icon();
        app::bind_keys(cx);
        cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus(vec![
            Menu {
                name: TITLE.into(),
                items: vec![MenuItem::action("Settings…", OpenSettings), MenuItem::separator(), MenuItem::action("Quit", Quit)],
            },
            Menu {
                name: "File".into(),
                items: vec![MenuItem::action("Open…", OpenFiles), MenuItem::action("Save Playlist…", SavePlaylist)],
            },
        ]);

        let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(TITLE.into()),
                        // macOS draws the traffic lights over our own title bar,
                        // Elsewhere the system title bar is kept.
                        appears_transparent: cfg!(target_os = "macos"),
                        traffic_light_position: Some(point(px(12.), px(11.))),
                    }),
                    window_min_size: Some(size(px(720.), px(440.))),
                    app_id: Some("airsplice-player".into()),
                    focus: true,
                    ..Default::default()
                },
                |window, cx| {
                    cx.new(|cx| {
                        let mut player = MediaPlayer::new(files, SessionStore::default_location(), window, cx);
                        player.enable_os_media(window);
                        player.enable_remote(cx);
                        player.enable_sharing(cx);
                        player
                    })
                },
            )
            .expect("failed to open the main window");
        let _ = window;
        // Closing the main window quits; closing the external output does not.
        cx.on_window_closed(|cx| {
            if !cx.windows().iter().any(|w| w.downcast::<MediaPlayer>().is_some()) {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
