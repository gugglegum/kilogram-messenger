use super::*;
use actions::Action;

impl Messenger {
    pub(crate) fn anchor(&self, cx: &App) -> Option<(usize, f32)> {
        let id = self.active?;
        let state = self.feed.read(cx);
        if self.slice.0.is_empty()
            || (self.slice.0.end == self.chats[id].len() && !state.is_scrolled_up())
        {
            return None;
        }
        let offset = state.logical_scroll_top();
        Some((
            (self.slice.0.start + offset.item_ix).min(self.slice.0.end - 1),
            f32::from(offset.offset_in_item),
        ))
    }

    pub(crate) fn reset_page(&mut self, anchor: Option<(usize, f32)>, cx: &mut Cx) {
        self.epoch += 1;
        self.feed.update(cx, |feed, cx| {
            feed.reset(self.slice.0.len(), cx);
            if let Some((n, offset)) = anchor {
                feed.scroll_to_offset(
                    ListOffset {
                        item_ix: n - self.slice.0.start,
                        offset_in_item: px(offset),
                    },
                    cx,
                );
            } else {
                feed.scroll_to_end(cx);
            }
        });
        cx.notify();
    }

    pub(crate) fn splice(&mut self, next: Slice, cx: &mut Cx) {
        let old = self.slice.0.clone();
        let new = &next.0;
        if old == *new {
            return;
        }
        self.feed.update(cx, |feed, cx| {
            if new.start < old.start {
                feed.prepend(old.start - new.start, cx);
            }
            if new.end > old.end {
                feed.append(new.end - old.end, cx);
            }
            if new.start > old.start {
                feed.splice(0..new.start - old.start, 0, cx);
            }
            if new.end < old.end {
                feed.splice(new.len()..feed.item_count(), 0, cx);
            }
            debug_assert_eq!(feed.item_count(), new.len());
        });
        self.slice = next;
        self.epoch += 1;
        cx.notify();
    }

    // Called only for painted edges. GPUI measures rows outside the viewport
    // too, so neither the row callback nor measurement can imply a read.
    fn painted(&mut self, id: usize, epoch: u64, n: usize, window: &mut Window, cx: &mut Cx) {
        if self.active != Some(id) || epoch != self.epoch || !self.live.ready() {
            return;
        }
        let c = &mut self.chats[id];
        let len = c.len();
        if !self.live.loading
            && n + 1 == len
            && c.unread > 0
            && window.is_window_active()
            && !self.searching
            && self.popup.is_none()
            && !self.live.busy()
            && !self.live.reading
            && let Some(m) = c.rows.iter().rev().find(|m| !m.mine())
        {
            let body = json!({"op":"seen","scope":c.scope,"view":self.live.view,"number":m.number,"event_id":m.event});
            self.live.reading = self.ask(body, Wait::Read);
        }
        let mut next = self.slice.clone();
        if n <= next.0.start + 3 && next.0.start > 0 {
            next.older();
        } else if n + 4 >= next.0.end && next.0.end < len {
            next.newer(len);
        }
        if next.0 != self.slice.0 && !self.live.loading && !self.live.busy() {
            self.fetch(next, None, false, cx)
        }
    }

    fn row(&self, id: usize, n: usize, owner: Entity<Self>, cx: &App) -> Div {
        let c = &self.chats[id];
        let Some(m) = c.get(n).cloned() else {
            return div();
        };
        let own = m.mine();
        let p = Palette::new(self.dark);
        let prev = n.checked_sub(1).and_then(|i| c.get(i));
        let show_date = prev.as_ref().is_none_or(|v| v.day != m.day);
        let joined = !show_date && prev.is_some_and(|v| v.mine() == own);
        let end = c
            .get(n + 1)
            .is_none_or(|next| next.mine() != own || next.day != m.day);
        let highlight = self.searching && self.results.get(self.cursor) == Some(&n);

        let stamp = if own { p.stamp } else { p.muted };
        let token = id * 10_000_000 + n;
        let epoch = self.epoch;
        let context = owner.clone();
        let bubble = column()
            .relative()
            .max_w(relative(0.82))
            .rounded(px(12.))
            .shadow_sm()
            .when(end && own, |s| s.rounded_br(px(3.)))
            .when(end && !own, |s| s.rounded_bl(px(3.)))
            .when(joined && own, |s| s.rounded_tr(px(5.)))
            .when(joined && !own, |s| s.rounded_tl(px(5.)))
            .bg(if own { p.sent } else { p.received })
            .px(px(11.))
            .py(px(6.))
            .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                context.update(cx, |this, cx| {
                    if this.active == Some(id) && this.epoch == epoch {
                        this.popup = Some(Popup::Message(n, ev.position));
                        cx.notify();
                    }
                })
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(9.))
                    .min_w_0()
                    .child(
                        div().min_w_0().flex_shrink(1.).child(
                            Label::new(m.text)
                                .id(("body", token))
                                .selectable(true)
                                .text_size(px(15.))
                                .line_height(px(20.))
                                .text_color(p.text)
                                .when(highlight, |s| s.highlights(self.search.read(cx).value())),
                        ),
                    )
                    .child(
                        strip()
                            .flex_shrink_0()
                            .gap(px(3.))
                            .text_size(px(11.5))
                            .text_color(stamp)
                            .line_height(px(15.))
                            .child(m.time)
                            .when(own, |s| {
                                s.child(icon(
                                    if m.state == State::Waiting {
                                        "clock"
                                    } else {
                                        "check-check"
                                    },
                                    15.,
                                    stamp,
                                ))
                            }),
                    ),
            );
        let c_len = c.len();
        let watch = (self.slice.0.start > 0 && n <= self.slice.0.start + 3)
            || (self.slice.0.end < c.len() && n + 4 >= self.slice.0.end)
            || (n + 1 == c.len() && c.unread > 0 && !self.searching && self.popup.is_none());
        column()
            .w_full()
            .relative()
            .when(show_date, |s| {
                s.child(
                    strip().justify_center().my(px(11.)).child(
                        div()
                            .px(px(12.))
                            .py(px(3.))
                            .bg(p.chip)
                            .text_color(rgb(0xffffff))
                            .rounded_full()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(m.day),
                    ),
                )
            })
            .when(c.divider == Some(n), |s| {
                s.child(
                    strip()
                        .justify_center()
                        .w_full()
                        .my(px(7.))
                        .h(px(26.))
                        .bg(p.panel.opacity(0.85))
                        .text_color(p.accent)
                        .text_size(px(13.))
                        .child("Непрочитанные сообщения"),
                )
            })
            .child(
                strip()
                    .w_full()
                    .pt(px(if joined { 3. } else { 7. }))
                    .pb(px(1.))
                    .when(own, |s| s.justify_end())
                    .when(highlight, |s| s.bg(p.accent.opacity(0.25)))
                    .child(bubble),
            )
            .when(watch, move |s| {
                s.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            let visible = window.content_mask().bounds;
                            if visible.intersects(&bounds)
                                && (n + 1 != c_len || bounds.bottom() <= visible.bottom() + px(1.))
                            {
                                window.defer(cx, move |window, cx| {
                                    owner.update(cx, |t, cx| t.painted(id, epoch, n, window, cx))
                                });
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
    }

    pub(crate) fn thread(&self, id: usize, p: Palette, cx: &mut Cx) -> Div {
        let c = &self.chats[id];
        let range = self.slice.0.clone();
        let jump = range.end < c.len() || self.feed.read(cx).is_scrolled_up();
        let owner = cx.entity();
        let scroll = MessageScroller::new("thread", self.feed.clone(), move |i, _, cx| {
            let this = owner.read(cx);
            let n = range.start + i;
            if this.active != Some(id) || !range.contains(&n) || !this.slice.0.contains(&n) {
                return div();
            }
            this.row(id, n, owner.clone(), cx)
        })
        .size_full()
        .jump_button(false)
        .with_row_style(StyleRefinement::default().pb(px(0.)).px(px(15.)))
        .with_list_style(StyleRefinement::default().pt(px(6.)).pb(px(14.)));
        column()
            .relative()
            .flex_1()
            .overflow_hidden()
            .when(c.len() == 0 && !self.live.loading, |s| {
                s.justify_center().items_center().child(
                    div()
                        .rounded_full()
                        .px(px(16.))
                        .py(px(6.))
                        .bg(p.chip)
                        .text_color(rgb(0xffffff))
                        .child("Здесь пока нет сообщений"),
                )
            })
            .when(c.len() > 0, |s| s.child(scroll))
            .when(jump, |s| {
                s.child(
                    strip()
                        .id("jump")
                        .justify_center()
                        .rounded_full()
                        .absolute()
                        .bottom(px(13.))
                        .right(px(18.))
                        .bg(p.panel)
                        .shadow_md()
                        .size(px(44.))
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|this, _, w, cx| this.act(Action::Jump, w, cx)))
                        .child(icon("chevron-down", 25., p.muted))
                        .when(c.unread > 0, |s| {
                            s.child(
                                div()
                                    .absolute()
                                    .top(px(-10.))
                                    .rounded_full()
                                    .bg(p.accent)
                                    .text_color(rgb(0xffffff))
                                    .text_size(px(12.))
                                    .px(px(6.))
                                    .child(c.unread.to_string()),
                            )
                        }),
                )
            })
    }
}
