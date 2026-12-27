//! The command palette and file finder, over the window.

use super::*;

impl MediaPlayer {
    pub(super) fn render_picker(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.picker.as_ref()?;
        let items = self.picker_items(window, cx);
        let selected = picker.selected.min(items.len().saturating_sub(1));
        let placeholder = match picker.kind {
            PickerKind::Commands => "Execute a command…",
            PickerKind::Files => "Search playlist…",
        };
        let input = div()
            .h(px(40.))
            .flex()
            .items_center()
            .px(px(12.))
            .border_b_1()
            .border_color(Theme::border_variant())
            .child(if picker.query.is_empty() {
                div().flex().items_center().child(caret()).child(div().text_color(Theme::text_placeholder()).child(placeholder))
            } else {
                div().flex().items_center().child(div().text_color(Theme::text()).child(picker.query.clone())).child(caret())
            });
        let empty = items.is_empty();
        let list = div()
            .id("picker-list")
            .max_h(px(360.))
            .overflow_y_scroll()
            .py(px(4.))
            .children(items.into_iter().enumerate().map(|(ix, item)| {
                let highlights = item
                    .positions
                    .iter()
                    .map(|&p| {
                        let end = p + item.label[p..].chars().next().map_or(1, char::len_utf8);
                        (p..end, HighlightStyle { color: Some(Theme::accent()), ..Default::default() })
                    })
                    .collect::<Vec<_>>();
                let label = StyledText::new(item.label.clone()).with_highlights(highlights);
                let detail = item.detail.clone();
                let item = Rc::new(Cell::new(Some(item)));
                div()
                    .id(("picker-item", ix))
                    .mx(px(4.))
                    .px(px(8.))
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .rounded(px(4.))
                    .text_sm()
                    .text_color(Theme::text())
                    .when(ix == selected, |el| el.bg(Theme::selected()))
                    .hover(|s| s.bg(Theme::hover()))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        this.run_picker_item(item.take(), e.modifiers().secondary(), window, cx)
                    }))
                    .child(div().min_w_0().overflow_hidden().whitespace_nowrap().child(label))
                    .when_some(detail, |el, d| {
                        el.child(div().flex_none().max_w(px(220.)).overflow_hidden().whitespace_nowrap().text_xs().text_color(Theme::text_placeholder()).child(d))
                    })
            }))
            .when(empty, |el| el.child(div().px(px(12.)).py(px(8.)).text_sm().text_color(Theme::text_placeholder()).child("No matches")));

        Some(
            div()
                .id("picker-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                // A click outside only dismisses: it does not also reach
                // what is underneath (such as the button that opened this).
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_picker(window, cx)))
                .child(
                    div()
                        .id("picker")
                        .key_context(PICKER_CONTEXT)
                        .track_focus(&self.picker_focus)
                        .on_key_down(cx.listener(Self::picker_key))
                        .on_action(cx.listener(Self::picker_up))
                        .on_action(cx.listener(Self::picker_down))
                        .on_action(cx.listener(Self::picker_confirm))
                        .on_action(cx.listener(Self::picker_confirm_in_new_tab))
                        .on_action(cx.listener(|this, _: &PickerDismiss, window, cx| this.close_picker(window, cx)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .occlude()
                        .mt(px(72.))
                        .w(px(560.))
                        .max_h(px(420.))
                        .flex()
                        .flex_col()
                        .bg(Theme::elevated_bg())
                        .border_1()
                        .border_color(Theme::border())
                        .rounded(px(8.))
                        .shadow_lg()
                        .overflow_hidden()
                        .child(input)
                        .child(list),
                )
                .into_any_element(),
        )
    }
}
