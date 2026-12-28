//! The playlist pane: its header, the entries in their folders, and the edge that resizes it.

use super::*;

impl MediaPlayer {
    pub(super) fn render_playlist(&self, cx: &mut Context<Self>) -> AnyElement {
        let header = div()
            .h(px(32.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px(px(12.))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Theme::text_muted())
                    .child({
                        // Stills count for the time they show, when timed.
                        let durations: Option<f64> = self.show.read(cx).playlist.entries.iter().map(|p| self.show.read(cx).entry_duration(p)).sum();
                        match durations {
                            Some(total) if !self.show.read(cx).playlist.entries.is_empty() => {
                                format!("PLAYLIST  {}  ·  {}", self.show.read(cx).playlist.entries.len(), format_length(total))
                            }
                            _ => format!("PLAYLIST  {}", self.show.read(cx).playlist.entries.len()),
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .id("pl-autoplay")
                            .debug_selector(|| "pl-autoplay".into())
                            .px(px(6.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .text_xs()
                            .cursor_pointer()
                            .text_color(if self.show.read(cx).autoplay { Theme::accent() } else { Theme::text_placeholder() })
                            .when(self.show.read(cx).autoplay, |el| el.bg(Theme::selected()))
                            .hover(|s| s.bg(Theme::hover()))
                            .on_click(cx.listener(|this, _, _, cx| this.show.update(cx, |s, cx| s.toggle_autoplay(cx))))
                            .child("Autoplay"),
                    )
                    .child(icon_button("pl-add", Icon::Plus, false, cx.listener(|this, _, window, cx| {
                        this.open_files(&OpenFiles, window, cx)
                    }))),
            );

        let body: AnyElement = if self.show.read(cx).playlist.entries.is_empty() {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .px(px(16.))
                .text_sm()
                .text_color(Theme::text_placeholder())
                .child(icon(Icon::Music, px(28.), Theme::text_placeholder()))
                .child(div().text_center().child("Drop files or folders here"))
                .into_any_element()
        } else {
            // The time column: wide enough for the longest time listed, in
            // the monospaced font's character width; none if no entry has
            // a time.
            let time_column = self
                .show
                .read(cx)
                .playlist
                .entries
                .iter()
                .filter_map(|p| self.show.read(cx).entry_duration(p))
                .map(|d| format_length(d).chars().count())
                .max()
                .map(|chars| px(chars as f32 * MONO_XS_CHAR + 1.));
            div()
                .id("playlist-items")
                .flex_1()
                .overflow_y_scroll()
                .py(px(2.))
                .children(self.show.read(cx).playlist.rows().into_iter().map(|row| {
                    let (ix, depth) = match row {
                        Row::Entry { ix, depth } => (ix, depth),
                        Row::Folder { path, name, depth, count, collapsed } => {
                            let id = SharedString::from(format!("folder:{}", path.display()));
                            let selector = format!("folder {name}");
                            return div()
                                .id(id)
                                .debug_selector(move || selector)
                                .h(px(26.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                // The icon lines up with the file icons at the same depth.
                                .pl(px(12. + depth as f32 * 12.))
                                .pr(px(10.))
                                .border_l_2()
                                .border_color(gpui::transparent_black())
                                .hover(|s| s.bg(Theme::hover()))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| this.show.update(cx, |s, cx| s.toggle_folder(path.clone(), cx))))
                                .child(icon(if collapsed { Icon::Folder } else { Icon::FolderOpen }, px(14.), Theme::text_muted()))
                                .child(one_line(div().text_sm().text_color(Theme::text_muted()).child(name)))
                                .child(div().flex_none().text_xs().text_color(Theme::text_placeholder()).child(count.to_string()))
                                .into_any_element();
                        }
                    };
                    let path = &self.show.read(cx).playlist.entries[ix];
                    let active = self.show.read(cx).tabs.current == Some(ix);
                    let time_width = time_column;
                    let playing = active && self.show.read(cx).shown.player.as_ref().is_some_and(|p| !p.is_paused());
                    let summary = self.show.read(cx).playlist.summaries.get(path);
                    let video = summary.is_some_and(|s| s.has_video);
                    let duration = self.show.read(cx).entry_duration(path);
                    let row_icon = if playing {
                        Icon::Play
                    } else if video {
                        Icon::Film
                    } else {
                        Icon::Music
                    };
                    div()
                        .id(("track", ix))
                        .debug_selector(move || format!("track {ix}"))
                        .group("track")
                        .relative()
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(12. + depth as f32 * 12.))
                        .pr(px(10.))
                        .border_l_2()
                        .border_color(if active { Theme::accent() } else { gpui::transparent_black() })
                        .when(active, |el| el.bg(Theme::selected()))
                        .hover(|s| s.bg(Theme::hover()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                            if e.modifiers().secondary() {
                                this.show.update(cx, |s, cx| s.open_in_new_tab(ix, cx));
                            } else {
                                this.show.update(cx, |s, cx| s.play_index(ix, cx));
                            }
                        }))
                        .child(icon(row_icon, px(14.), if active { Theme::accent() } else { Theme::text_muted() }))
                        .child(one_line(div().debug_selector(move || format!("entry-title {ix}")).text_sm().text_color(if active { Theme::text() } else { Theme::text_muted() }).child({
                            let title = gpui::StyledText::new(self.show.read(cx).playlist.display_name(path));
                            #[cfg(test)]
                            self.title_layouts.borrow_mut().insert(ix, title.layout().clone());
                            title
                        })))
                        // Its own dissolve length, from a playlist file. One
                        // width for every length, so they line up.
                        .when_some(self.show.read(cx).playlist.own_dissolve(ix), |el, secs| {
                            el.child(
                                div()
                                    .debug_selector(move || format!("entry-dissolve {ix}"))
                                    .flex_none()
                                    .min_w(px(56.))
                                    .flex()
                                    .justify_center()
                                    .px(px(4.))
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(Theme::border())
                                    .text_xs()
                                    .text_color(Theme::text_placeholder())
                                    .group_hover("track", |s| s.invisible())
                                    .child(playlist_file::entry_dissolve_label(secs)),
                            )
                        })
                        // A column as wide as the longest time, kept on rows
                        // without one (stills), so the times and the
                        // dissolve lengths line up.
                        .when_some(time_width, |el, width| {
                            el.child(
                                div()
                                    .debug_selector(move || format!("entry-time {ix}"))
                                    .flex_none()
                                    .w(width)
                                    .flex()
                                    .justify_end()
                                    .text_xs()
                                    .font_family(mono_font())
                                    .text_color(Theme::text_placeholder())
                                    .group_hover("track", |s| s.invisible())
                                    .children(duration.map(format_length)),
                            )
                        })
                        .child(
                            div()
                                .absolute()
                                .right(px(4.))
                                .flex()
                                .invisible()
                                .group_hover("track", |s| s.visible())
                                .child(icon_button(("new-tab", ix), Icon::Plus, false, cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.show.update(cx, |s, cx| s.open_in_new_tab(ix, cx));
                                })))
                                .child(icon_button(("remove", ix), Icon::Close, false, cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.show.update(cx, |s, cx| s.remove_track(ix, cx));
                                }))),
                        )
                        .into_any_element()
                }))
                .into_any_element()
        };

        div()
            .relative()
            .w(px(self.show.read(cx).sidebar_width))
            .flex_none()
            .flex()
            .flex_col()
            .bg(Theme::panel_bg())
            // Drag the right edge to resize; double-click it to reset.
            .child(
                div()
                    .id("sidebar-edge")
                    .debug_selector(|| "sidebar-edge".into())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(-3.))
                    .w(px(6.))
                    .cursor_col_resize()
                    .hover(|s| s.bg(Theme::border()))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.pointer.drag = Some(Drag::Sidebar);
                        cx.stop_propagation();
                    }))
                    .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                        if e.click_count() == 2 {
                            this.show.update(cx, |s, _| s.sidebar_width = 240.0);
                            cx.notify();
                        }
                    })),
            )
            .border_r_1()
            .border_color(Theme::border())
            .child(header)
            .child(body)
            .into_any_element()
    }
}
