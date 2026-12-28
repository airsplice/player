//! The main window's views, one file per region of the window. Each
//! renders from the show `MediaPlayer` holds and its own models, and
//! calls back into either.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, ExternalPaths, FontWeight, HighlightStyle, MouseButton, MouseMoveEvent, ObjectFit, ScrollWheelEvent,
    SharedString, StyledText, div, img, px,
};

use super::super::format::{channel_label, fmt_khz};
use super::super::icons::Icon;
use super::super::letterbox;
use super::super::theme::{Theme, mono_font};
use super::super::tree::Row;
use super::super::widgets::{caret, checkbox, icon, icon_button, meter, one_line, slider};
use super::*;

/// The width of a character of the monospaced font at the smallest text
/// size (0.6 of its 12 px), for columns of times.
const MONO_XS_CHAR: f32 = 7.25;

mod info;
mod picker;
mod playlist;
mod remote_settings;
mod settings;
mod sharing_settings;
mod stage;
mod status_bar;
mod tab_bar;
mod title_bar;
mod transport;

impl Render for MediaPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _t = crate::media::timing::VIEW.time();
        // Counted by the show, which the drawing does not otherwise change.
        self.show.update(cx, |s, _| s.stats.rendered(s.shown.player.as_ref().map(|p| p.position())));
        let immersive = window.is_fullscreen() && self.show.read(cx).shown.frame.is_some();
        let picker = self.render_picker(window, cx);
        let settings = self.render_settings(window, cx);

        let workspace = div()
            .flex_1()
            .min_h_0()
            .flex()
            .when(self.show.read(cx).sidebar_open && !immersive, |el| el.child(self.render_playlist(cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(!immersive, |el| el.child(self.render_tab_bar(cx)))
                    .child(self.render_stage(cx))
                    .child(self.render_transport(cx)),
            )
            .when(self.show.read(cx).info_open && !immersive, |el| el.child(self.render_info(cx)));

        // The player context (single-key shortcuts) wraps the workspace only;
        // the picker is a sibling so typing in it never triggers them.
        // Action handlers live on the root so both can dispatch to them.
        let player_area = div()
            .key_context(PLAYER_CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .when(!immersive, |el| el.child(self.render_title_bar(cx)))
            .child(workspace)
            .when(!immersive, |el| el.child(self.render_status_bar(cx)));

        div()
            .id("root")
            .key_context("Workspace")
            .relative()
            .size_full()
            // No background here or on the stage's column: every region
            // paints its own, so the video is never drawn over a
            // full-window fill (see `letterbox`).
            .text_color(Theme::text())
            .on_action(cx.listener(|this, _: &PlayPause, _, cx| this.show.update(cx, |s, cx| s.play_pause(cx))))
            .on_action(cx.listener(|this, _: &NextTrack, _, cx| this.show.update(cx, |s, cx| s.next_track(cx))))
            .on_action(cx.listener(|this, _: &PreviousTrack, _, cx| this.show.update(cx, |s, cx| s.previous_track(cx))))
            .on_action(cx.listener(|this, _: &SeekForward, _, cx| this.show.update(cx, |s, cx| s.seek_forward(cx))))
            .on_action(cx.listener(|this, _: &SeekBackward, _, cx| this.show.update(cx, |s, cx| s.seek_backward(cx))))
            .on_action(cx.listener(|this, _: &VolumeUp, _, cx| this.show.update(cx, |s, cx| s.volume_up(cx))))
            .on_action(cx.listener(|this, _: &VolumeDown, _, cx| this.show.update(cx, |s, cx| s.volume_down(cx))))
            .on_action(cx.listener(|this, _: &ToggleMute, _, cx| this.show.update(cx, |s, cx| s.toggle_mute(cx))))
            .on_action(cx.listener(|this, _: &CycleRepeat, _, cx| this.show.update(cx, |s, cx| s.cycle_repeat(cx))))
            .on_action(cx.listener(Self::open_files))
            .on_action(cx.listener(Self::save_playlist))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.show.update(cx, |s, cx| s.toggle_sidebar(cx))))
            .on_action(cx.listener(|this, _: &ToggleInfoPanel, _, cx| this.show.update(cx, |s, cx| s.toggle_info(cx))))
            .on_action(cx.listener(Self::toggle_fullscreen))
            .on_action(cx.listener(Self::toggle_outputs))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(|this, _: &ToggleAutoplay, _, cx| this.show.update(cx, |s, cx| s.toggle_autoplay(cx))))
            .on_action(cx.listener(|this, _: &Stop, _, cx| this.show.update(cx, |s, cx| s.stop(cx))))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.show.update(cx, |s, cx| s.close_active_tab(cx))))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.show.update(cx, |s, cx| s.next_tab(cx))))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.show.update(cx, |s, cx| s.previous_tab(cx))))
            .on_action(cx.listener(|this, _: &ActivateTab1, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(1, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab2, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(2, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab3, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(3, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab4, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(4, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab5, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(5, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab6, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(6, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab7, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(7, cx))))
            .on_action(cx.listener(|this, _: &ActivateTab8, _, cx| this.show.update(cx, |s, cx| s.activate_tab_number(8, cx))))
            .on_action(cx.listener(|this, _: &ActivateLastTab, _, cx| this.show.update(cx, |s, cx| s.activate_last_tab(cx))))
            .on_action(cx.listener(|this, _: &ClearPlaylist, _, cx| this.show.update(cx, |s, cx| s.clear_playlist(cx))))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| this.open_picker(PickerKind::Commands, window, cx)))
            .on_action(cx.listener(|this, _: &FileFinder, window, cx| this.open_picker(PickerKind::Files, window, cx)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(MouseButton::Left) {
                    this.update_drag(e.position.x, false, cx);
                } else if this.pointer.drag.is_some() {
                    // Released outside the window.
                    this.end_drag(e.position.x, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, e: &gpui::MouseUpEvent, _, cx| this.end_drag(e.position.x, cx)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let paths = paths.paths().to_vec();
                this.show.update(cx, |s, cx| s.add_paths(&paths, cx));
            }))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(Theme::hover()))
            .child(player_area)
            .children(picker)
            .children(settings)
    }
}
