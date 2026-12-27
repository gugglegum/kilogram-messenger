use super::*;

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Toggle(Popup),
    Back,
    Theme,
    Network,
    Incoming,
    Search,
    CloseSearch,
    Next(bool),
    Jump,
    Send,
    CancelReply,
    Reply(usize),
    Copy(usize),
    Emoji(&'static str),
    Pin(usize),
    FocusFilter,
    Retry,
}

impl Messenger {
    pub(crate) fn filtered(&self, cx: &App) -> Vec<usize> {
        let q = self.filter.read(cx).value().trim().to_lowercase();
        let mut ids: Vec<_> = (0..self.chats.len())
            .filter(|&id| {
                let c = &self.chats[id];
                q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || c.preview().to_lowercase().contains(&q)
            })
            .collect();
        ids.sort_by_key(|&id| std::cmp::Reverse((self.chats[id].pinned, self.chats[id].rank)));
        ids
    }

    fn focus_input(&self, window: &mut Window, cx: &mut Cx) {
        if let Some(id) = self.active {
            self.editors[id].update(cx, |e, cx| e.focus(window, cx));
        } else {
            self.filter.update(cx, |e, cx| e.focus(window, cx));
        }
    }

    pub(crate) fn open(&mut self, active: Option<usize>, window: &mut Window, cx: &mut Cx) {
        self.popup = None;
        if let Some(id) = self.active {
            self.chats[id].saved = if self.searching {
                self.return_to
            } else {
                self.anchor(cx)
            };
            if self.chats[id].unread == 0 {
                self.chats[id].divider = None;
            }
        }
        self.searching = false;
        self.results.clear();
        self.active = active;
        if let Some(id) = active {
            let at = self.chats[id]
                .saved
                .or(self.chats[id].divider.map(|n| (n.saturating_sub(2), 0.)));
            self.place(at, cx);
            if !self.filter.read(cx).value().is_empty() {
                self.filter
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.sidebar.set_offset(Point::default());
            }
        }
        self.focus_input(window, cx);
        cx.notify();
    }

    pub(crate) fn send(&mut self, window: &mut Window, cx: &mut Cx) {
        let Some(id) = self.active else {
            return;
        };
        let text = self.editors[id].read(cx).value();
        if text.trim().is_empty() || text.chars().count() > story::LIMIT {
            return;
        }
        self.editors[id].update(cx, |input, cx| input.set_value("", window, cx));
        self.chats[id].draft.clear();
        let state = if self.offline {
            State::Waiting
        } else {
            State::Delivered
        };
        self.append(text.trim().to_owned(), state, cx);
        self.focus_input(window, cx);
    }

    fn append(&mut self, text: String, state: State, cx: &mut Cx) {
        let Some(id) = self.active else {
            return;
        };
        let old = self.chats[id].len();
        let following = self.anchor(cx).is_none();
        let own = state != State::Incoming;
        self.tick += 1;
        let c = &mut self.chats[id];
        c.rank = self.tick + 100;
        let reply = if own { c.reply.take() } else { None };
        c.push(text, story::clock(870 + self.tick), state, reply);
        if own {
            c.divider = None;
            self.searching = false;
            self.place(None, cx);
        } else {
            if following && !self.searching {
                c.divider = None;
            }
            let mut next = self.slice.clone();
            next.extend_tail(old, following);
            self.splice(next, cx);
            if self.searching {
                let query = self.search.read(cx).value();
                if !query.trim().is_empty()
                    && self.chats[id]
                        .at(old)
                        .text
                        .to_lowercase()
                        .contains(&query.trim().to_lowercase())
                {
                    if !self.results.is_empty() {
                        self.cursor += 1;
                    }
                    self.results.insert(0, old);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn query(&mut self, cx: &mut Cx) {
        let Some(id) = self.active else {
            return;
        };
        self.results = self.chats[id].find(&self.search.read(cx).value());
        self.cursor = 0;
        self.place(
            self.results
                .first()
                .map(|n| (n.saturating_sub(2), 0.))
                .or(self.return_to),
            cx,
        );
        cx.notify();
    }

    pub(crate) fn cycle_result(&mut self, forward: bool, cx: &mut Cx) {
        let n = self.results.len();
        if n > 0 {
            self.cursor = (self.cursor + if forward { n - 1 } else { 1 }) % n;
            self.place(Some((self.results[self.cursor].saturating_sub(2), 0.)), cx);
            cx.notify();
        }
    }

    pub(crate) fn act(&mut self, action: Action, window: &mut Window, cx: &mut Cx) {
        use self::Action::*;
        let was = self.popup.take();
        match action {
            Toggle(menu) => {
                if was != Some(menu) {
                    self.popup = Some(menu);
                }
            }
            Theme => {
                self.dark = !self.dark;
                gpui_component::Theme::change(
                    if self.dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    Some(window),
                    cx,
                );
            }
            Network | Retry => {
                self.offline = matches!(action, Network) && !self.offline;
                if !self.offline {
                    for chat in &mut self.chats {
                        chat.resume();
                    }
                }
            }
            Pin(id) => self.chats[id].pinned = !self.chats[id].pinned,
            FocusFilter => {
                if narrow(window) {
                    self.open(None, window, cx);
                }
                self.filter.update(cx, |e, cx| e.focus(window, cx));
            }
            Back => self.open(None, window, cx),
            _ => {
                if let Some(id) = self.active {
                    match action {
                        Send => self.send(window, cx),
                        Search => {
                            if !self.searching {
                                self.searching = true;
                                self.return_to = self.anchor(cx);
                                self.results.clear();
                                self.search.update(cx, |e, cx| e.set_value("", window, cx));
                            }
                            self.search.update(cx, |e, cx| e.focus(window, cx));
                        }
                        CloseSearch => {
                            self.searching = false;
                            self.place(self.return_to, cx);
                            self.focus_input(window, cx);
                        }
                        Next(forward) => self.cycle_result(forward, cx),
                        Emoji(s) => {
                            self.editors[id].update(cx, |e, cx| {
                                e.focus(window, cx);
                                e.insert(s, window, cx);
                            });
                        }
                        Incoming => {
                            if !self.offline {
                                let text = [
                                    "Кстати, я нашла отличное кафе рядом с вокзалом ☕",
                                    "Смотри, что ещё придумала!",
                                    "Встретимся у главного входа?",
                                    "А во сколько удобнее?",
                                ][self.tick % 4];
                                self.append(text.into(), State::Incoming, cx);
                            }
                        }
                        Jump => {
                            self.searching = false;
                            self.place(None, cx);
                        }
                        Reply(n) => {
                            self.chats[id].reply = Some(n);
                            self.focus_input(window, cx);
                        }
                        CancelReply => {
                            self.chats[id].reply = None;
                            self.focus_input(window, cx);
                        }
                        Copy(n) => cx.write_to_clipboard(ClipboardItem::new_string(
                            self.chats[id].at(n).text,
                        )),
                        _ => {}
                    }
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Cx) {
        use self::Action::*;
        let key = &e.keystroke;
        let ctrl = key.modifiers.control;
        let shift = key.modifiers.shift;
        match key.key.as_str() {
            "escape" => {
                if self.popup.take().is_some() {
                    cx.notify();
                } else if self.searching {
                    self.act(CloseSearch, window, cx);
                } else if self.filter.focus_handle(cx).is_focused(window)
                    && !self.filter.read(cx).value().is_empty()
                {
                    self.filter
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    self.sidebar.set_offset(Point::default());
                    cx.notify();
                } else if self.active.is_some_and(|id| self.chats[id].reply.is_some()) {
                    self.act(CancelReply, window, cx);
                } else {
                    self.act(Back, window, cx);
                }
            }
            "f" if ctrl => self.act(
                if self.active.is_some() {
                    Search
                } else {
                    FocusFilter
                },
                window,
                cx,
            ),
            "k" if ctrl => self.act(FocusFilter, window, cx),
            "i" if ctrl => self.act(Incoming, window, cx),
            "d" if ctrl => self.act(Theme, window, cx),
            "end" if ctrl => self.act(Jump, window, cx),
            "tab" if ctrl => {
                let ids = self.filtered(cx);
                let len = ids.len();
                if len > 0 {
                    let n = ids
                        .iter()
                        .position(|&id| Some(id) == self.active)
                        .map_or(0, |p| (p + if shift { len - 1 } else { 1 }) % len);
                    self.sidebar.scroll_to_item(n);
                    self.open(Some(ids[n]), window, cx);
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
