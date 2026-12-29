use super::*;
use actions::Action;

// One deferred read per painted frame, regardless of paint order or row count.
type Painted = std::rc::Rc<std::cell::Cell<Option<usize>>>;

impl Messenger {
    pub(crate) fn scrolled_up(&self) -> bool {
        self.feed.max_offset_for_scrollbar().y > px(0.)
            && !self.feed.is_following_tail()
            && !self.feed.is_scrolled_to_end().unwrap_or(false)
    }

    pub(crate) fn anchor(&self, _cx: &App) -> Option<(usize, f32)> {
        let id = self.active?;
        let state = &self.feed;
        if self.slice.0.is_empty()
            || (self.slice.0.end == self.chats[id].len() && !self.scrolled_up())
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
        self.feed
            .reset_with_uniform_height(self.slice.0.len(), px(48.));
        self.feed.set_follow_mode(FollowMode::Tail);
        if let Some((n, offset)) = anchor {
            self.feed.scroll_to(ListOffset {
                item_ix: n - self.slice.0.start,
                offset_in_item: px(offset),
            });
        }
        cx.notify();
    }

    pub(crate) fn splice(&mut self, next: Slice, cx: &mut Cx) {
        let old = self.slice.0.clone();
        let new = &next.0;
        if old == *new {
            return;
        }
        if new.start < old.start {
            self.feed.splice(0..0, old.start - new.start);
        }
        if new.end > old.end {
            let count = self.feed.item_count();
            self.feed.splice(count..count, new.end - old.end);
        }
        if new.start > old.start {
            self.feed.splice(0..new.start - old.start, 0);
        }
        if new.end < old.end {
            self.feed.splice(new.len()..self.feed.item_count(), 0);
        }
        debug_assert_eq!(self.feed.item_count(), new.len());
        self.slice = next;
        self.epoch += 1;
        cx.notify();
    }

    // Only the bottom of a painted incoming row counts. GPUI measures rows outside the viewport
    // too, so neither the row callback nor measurement can imply a read.
    fn painted(&mut self, id: usize, epoch: u64, n: usize, window: &mut Window) {
        if self.active != Some(id) || epoch != self.epoch || !self.live.ready() {
            return;
        }
        let c = &self.chats[id];
        if !self.live.loading
            && c.unread > 0
            && window.is_window_active()
            && !self.searching
            && self.popup.is_none()
            && !self.live.busy()
            && !self.live.reading
            && let Some(m) = c.get(n)
            && c.can_mark_read(m)
        {
            let body = json!({"op":"seen","scope":c.scope,"view":self.live.view,"number":m.number,"event_id":m.event});
            self.live.reading = self.ask(body, Wait::Read(id, self.live.view, m.number));
        }
    }

    fn edge(&mut self, id: usize, epoch: u64, n: usize, cx: &mut Cx) {
        if self.active != Some(id) || epoch != self.epoch || !self.live.ready() {
            return;
        }
        let len = self.chats[id].len();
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

    fn row(&self, id: usize, n: usize, owner: Entity<Self>, painted: Painted, cx: &App) -> Div {
        let c = &self.chats[id];
        let Some(m) = c.get(n).cloned() else {
            return div();
        };
        let own = m.mine();
        let status = c.status_mark(&m);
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
        let time = message_time(&m, status, token, false, stamp);
        let epoch = self.epoch;
        let context = owner.clone();
        let body = if let Some((name, size)) = media::label(&m.text) {
            let number = m.number;
            let event = m.event.clone();
            let open = owner.clone();
            let save = owner.clone();
            let key = event.clone();
            let suggested = name.clone();
            let preview = self.previews.images.get(&m.event).cloned().flatten();
            let picture = preview.is_some();
            column()
                .gap(px(5.))
                .cursor_pointer()
                .id(("file", token))
                .when_some(preview, |s, image| {
                    s.child(
                        img(image)
                            .w(px(224.))
                            .h(px(155.))
                            .object_fit(ObjectFit::Contain)
                            .rounded(px(7.)),
                    )
                })
                .child(
                    strip()
                        .gap(px(10.))
                        .child(
                            strip()
                                .flex_shrink_0()
                                .size(px(38.))
                                .rounded_full()
                                .justify_center()
                                .bg(p.active)
                                .child(icon("download", 20., rgb(0xffffff).into()))
                                .id(("save-file", token))
                                .on_click(move |_, w, cx| {
                                    cx.stop_propagation();
                                    save.update(cx, |s, cx| {
                                        if s.active == Some(id)
                                            && s.epoch == epoch
                                            && s.live.ready()
                                            && !s.live.busy()
                                        {
                                            s.open_attachment(
                                                key.clone(),
                                                suggested.clone(),
                                                number,
                                                own,
                                                true,
                                                w,
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        )
                        .child(
                            column()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .child(name.clone()),
                                )
                                .child(div().text_size(px(13.)).text_color(p.muted).child(
                                    if picture {
                                        size
                                    } else {
                                        format!("{size} · Открыть")
                                    },
                                )),
                        ),
                )
                .on_click(move |_, w, cx| {
                    open.update(cx, |s, cx| {
                        if s.active == Some(id)
                            && s.epoch == epoch
                            && s.live.ready()
                            && !s.live.busy()
                        {
                            s.open_attachment(
                                event.clone(),
                                name.clone(),
                                number,
                                own,
                                false,
                                w,
                                cx,
                            );
                        }
                    })
                })
                .into_any_element()
        } else {
            Label::new(m.text)
                .id(("body", token))
                .selectable(true)
                .text_size(px(15.))
                .line_height(px(20.))
                .text_color(p.text)
                .when(highlight, |s| s.highlights(self.search.read(cx).value()))
                .into_any_element()
        };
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
                    .child(div().min_w_0().flex_shrink(1.).child(body))
                    .child(time),
            );
        let edge = (self.slice.0.start > 0 && n <= self.slice.0.start + 3)
            || (self.slice.0.end < c.len() && n + 4 >= self.slice.0.end);
        let read = c.get(n).is_some_and(|item| c.can_mark_read(item))
            && !self.searching
            && self.popup.is_none()
            && !self.live.loading
            && !self.live.busy();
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
            .when(edge || read, move |s| {
                s.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            let visible = window.content_mask().bounds;
                            if !visible.intersects(&bounds) {
                                return;
                            }
                            if read
                                && window.is_window_active()
                                && bounds.bottom() <= visible.bottom() + px(1.)
                            {
                                let previous = painted.get();
                                painted.set(Some(n.max(previous.unwrap_or(n))));
                                if previous.is_none() {
                                    let owner = owner.clone();
                                    window.defer(cx, move |window, cx| {
                                        if let Some(last) = painted.take() {
                                            owner.update(cx, |t, _| {
                                                t.painted(id, epoch, last, window)
                                            })
                                        }
                                    });
                                }
                            }
                            if edge {
                                window.defer(cx, move |_, cx| {
                                    owner.update(cx, |t, cx| t.edge(id, epoch, n, cx))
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
        let jump = range.end < c.len() || self.scrolled_up();
        let owner = cx.entity();
        let painted = Painted::default();
        let rows = list(self.feed.clone(), move |i, _, cx| {
            let this = owner.read(cx);
            let n = range.start + i;
            if this.active != Some(id) || !range.contains(&n) || !this.slice.0.contains(&n) {
                return div().into_any_element();
            }
            div()
                .w_full()
                .px(px(15.))
                .child(this.row(id, n, owner.clone(), painted.clone(), cx))
                .into_any_element()
        })
        .size_full()
        .pt(px(6.))
        .pb(px(14.));
        let scroll = div()
            .id("thread")
            .role(Role::Log)
            .size_full()
            .min_h_0()
            .child(rows)
            .vertical_scrollbar(&self.feed);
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
