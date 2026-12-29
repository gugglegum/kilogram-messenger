use super::*;

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Account,
    File,
    Logs,
    Ports,
    Toggle(Popup),
    Back,
    Theme,
    Corner,
    New,
    Search,
    CloseSearch,
    Next(bool),
    Jump,
    Send,
    Quote(usize),
    Copy(usize),
    Emoji(&'static str),
    Pin(usize),
    ContactDialog(usize, bool),
    FocusFilter,
}

impl Messenger {
    pub(crate) fn chat_activity(&mut self, w: &Window, cx: &mut Cx) {
        if w.is_window_active() {
            self.presence.input = Some(std::time::Instant::now());
        }
        if let Some(id) = self.active
            && w.is_window_active()
            && self.live.ready()
            && !self.searching
            && self.popup.is_none()
            && self.chats[id].note_activity()
        {
            cx.notify();
        }
    }

    pub(crate) fn filtered(&self, cx: &App) -> Vec<usize> {
        let q = self.filter.read(cx).value().trim().to_lowercase();
        let mut ids: Vec<_> = (0..self.chats.len())
            .filter(|&id| {
                let c = &self.chats[id];
                !c.scope.is_empty()
                    && (q.is_empty()
                        || c.name.to_lowercase().contains(&q)
                        || c.preview().to_lowercase().contains(&q))
            })
            .collect();
        ids.sort_by_key(|&id| std::cmp::Reverse((self.chats[id].pinned, self.chats[id].rank)));
        ids
    }

    pub(crate) fn focus_input(&self, window: &mut Window, cx: &mut Cx) {
        if let Some(id) = self.active {
            self.editors[id].update(cx, |e, cx| e.focus(window, cx));
        } else {
            self.filter.update(cx, |e, cx| e.focus(window, cx));
        }
    }

    pub(crate) fn open(&mut self, active: Option<usize>, window: &mut Window, cx: &mut Cx) {
        self.popup = None;
        if !self.live.ready() || self.live.busy() {
            return;
        }
        // Explicit selection is input.
        if let Some(id) = active
            && window.is_window_active()
        {
            self.chats[id].note_activity();
        }
        if self.active == active {
            self.focus_input(window, cx);
            return;
        }
        self.navigate(active, cx);
    }

    pub(crate) fn send(&mut self, _window: &mut Window, cx: &mut Cx) {
        use base64::Engine as _;
        let Some(id) = self.active else { return };
        if !self.live.ready() || self.live.busy() {
            return;
        }
        let text = self.editors[id].read(cx).value().to_string();
        if text.trim().is_empty() || text.chars().count() > story::LIMIT {
            return;
        }
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            self.alert("Не удалось создать номер сообщения.", cx);
            return;
        }
        let request = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let body = json!({"op":"send","scope":self.chats[id].scope,"view":self.live.view,"request":request,"text":text});
        self.live.block = self.ask(body, Wait::Sent(id, text, request));
        cx.notify();
    }

    pub(crate) fn query(&mut self, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        self.live.search_epoch += 1;
        self.results.clear();
        self.cursor = 0;
        self.live.scanning = false;
        let s = self.search.read(cx).value().trim().to_owned();
        if s.is_empty() || self.chats[id].len() == 0 {
            self.place(self.return_to, cx);
        } else if s.to_lowercase().len() > 1024 {
            self.alert("Сократите запрос.", cx);
        } else {
            self.scan(s, self.chats[id].len());
        }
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
        if !self.live.ready() || self.live.busy() {
            return;
        }
        let was = self.popup.take();
        match action {
            File => self.pick_file(window, cx),
            Account => self.edit_account(window, cx),
            Logs => {
                if let Ok(exe) = std::env::current_exe() {
                    cx.open_with_system(&exe.with_file_name("Logs"));
                }
            }
            Ports => self.open_ports(window, cx),
            Toggle(menu) => {
                if was != Some(menu) {
                    self.popup = Some(menu);
                }
            }
            Corner => {
                self.presence.left = !self.presence.left;
                if account::save_theme(self.dark, self.presence.left).is_err() {
                    self.alert("Не удалось сохранить настройки уведомлений.", cx)
                }
            }
            Theme => {
                self.dark = !self.dark;
                if account::save_theme(self.dark, self.presence.left).is_err() {
                    self.alert("Не удалось сохранить тему рядом с программой.", cx);
                }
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
            New => self.new_chat(window, cx),
            ContactDialog(id, remove) => self.edit_contact(id, remove, window, cx),
            Pin(id) => {
                self.ask(json!({"op":"pin","scope":self.chats[id].scope,"pinned":!self.chats[id].pinned}),Wait::Pin);
            }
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
                                self.live.before_search = self.bookmark(cx);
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
                        Jump => {
                            self.searching = false;
                            self.place(None, cx);
                        }
                        Quote(n) | Copy(n) => {
                            if let Some(message) = self.chats[id].get(n) {
                                let text = media::label(&message.text).map_or_else(
                                    || message.text.clone(),
                                    |(name, _)| format!("📎 {name}"),
                                );
                                if matches!(action, Quote(_)) {
                                    let quote = format!("> {}\n", text.replace('\n', "\n> "));
                                    self.editors[id].update(cx, |e, cx| {
                                        e.focus(window, cx);
                                        e.insert(&quote, window, cx);
                                    });
                                } else {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn history_key(&mut self, key: &Keystroke, w: &mut Window, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        if !self.live.ready()
            || self.live.busy()
            || self.popup.is_some()
            || self.searching
            || self.filter.focus_handle(cx).is_focused(w)
            || self.chats[id].len() == 0
        {
            return;
        }
        let editing = !self.editors[id].read(cx).value().is_empty();
        let Some(motion) = story::motion(&key.key, key.modifiers.control, editing) else {
            return;
        };
        match motion {
            story::Motion::Home => self.place(Some((0, 0.)), cx),
            story::Motion::End => self.place(None, cx),
            story::Motion::Scroll(dir, page) => {
                let height = self.feed.viewport_bounds().size.height;
                let step = if page {
                    (height - px(44.)).max(px(40.))
                } else {
                    px(40.)
                };
                let limit = self.feed.max_offset_for_scrollbar().y;
                let y = if self.feed.is_following_tail() {
                    -limit
                } else {
                    self.feed.scroll_px_offset_for_scrollbar().y
                };
                self.feed
                    .set_offset_from_scrollbar(point(px(0.), y - step * dir as f32));
                cx.notify();
            }
        }
        w.prevent_default();
        cx.stop_propagation();
    }

    pub(crate) fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Cx) {
        use self::Action::*;
        let key = &e.keystroke;
        let ctrl = key.modifiers.control;
        let shift = key.modifiers.shift;
        if self.popup == Some(Popup::Ports) {
            if key.key == "escape" {
                self.close_ports(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if matches!(self.popup, Some(Popup::ContactDialog(..))) {
            if key.key == "escape" && !self.live.busy() {
                self.close_contact(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if !self.live.ready() {
            if key.key == "escape" {
                self.back_setup(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.live.busy() {
            return;
        }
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
            "n" if ctrl => self.act(New, window, cx),
            "d" if ctrl => self.act(Theme, window, cx),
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
