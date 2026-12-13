//! The main window's views, one file per region of the window. Each
//! renders from the models `MediaPlayer` owns and calls back into it.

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
        self.stats.rendered(self.shown.player.as_ref().map(Player::position));
        let immersive = window.is_fullscreen() && self.shown.frame.is_some();
        let picker = self.render_picker(window, cx);
        let settings = self.render_settings(window, cx);

        let workspace = div()
            .flex_1()
            .min_h_0()
            .flex()
            .when(self.sidebar_open && !immersive, |el| el.child(self.render_playlist(cx)))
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
            .when(self.info_open && !immersive, |el| el.child(self.render_info()));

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
            .on_action(cx.listener(Self::play_pause))
            .on_action(cx.listener(Self::next_track))
            .on_action(cx.listener(Self::previous_track))
            .on_action(cx.listener(Self::seek_forward))
            .on_action(cx.listener(Self::seek_backward))
            .on_action(cx.listener(Self::volume_up))
            .on_action(cx.listener(Self::volume_down))
            .on_action(cx.listener(Self::toggle_mute))
            .on_action(cx.listener(Self::cycle_repeat))
            .on_action(cx.listener(Self::open_files))
            .on_action(cx.listener(Self::save_playlist))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_info))
            .on_action(cx.listener(Self::toggle_fullscreen))
            .on_action(cx.listener(Self::toggle_outputs))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::toggle_autoplay))
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(Self::close_active_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(|this, _: &ActivateTab1, window, cx| this.activate_tab_number(1, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab2, window, cx| this.activate_tab_number(2, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab3, window, cx| this.activate_tab_number(3, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab4, window, cx| this.activate_tab_number(4, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab5, window, cx| this.activate_tab_number(5, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab6, window, cx| this.activate_tab_number(6, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab7, window, cx| this.activate_tab_number(7, window, cx)))
            .on_action(cx.listener(|this, _: &ActivateTab8, window, cx| this.activate_tab_number(8, window, cx)))
            .on_action(cx.listener(Self::activate_last_tab))
            .on_action(cx.listener(Self::clear_playlist))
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
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let paths = paths.paths().to_vec();
                this.add_paths(&paths, window, cx);
            }))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(Theme::hover()))
            .child(player_area)
            .children(picker)
            .children(settings)
    }
}
