use super::*;
use actions::Action;
use gpui_component::tooltip::Tooltip;

fn tool(
    id: &'static str,
    image: &'static str,
    title: &'static str,
    action: Action,
    p: Palette,
    cx: &Cx,
) -> impl IntoElement + use<> {
    strip()
        .id(id)
        .role(Role::Button)
        .aria_label(title)
        .cursor_pointer()
        .flex_shrink_0()
        .size(px(38.))
        .rounded_full()
        .justify_center()
        .hover(move |s| s.bg(p.hover))
        .tooltip(move |w, cx| Tooltip::new(title).build(w, cx))
        .on_click(cx.listener(move |this, _, w, cx| this.act(action, w, cx)))
        .child(icon(
            image,
            if id == "send" { 24. } else { 21. },
            if id == "send" { p.accent } else { p.muted },
        ))
}

impl Messenger {
    fn card(&self, id: usize, p: Palette, cx: &Cx) -> impl IntoElement + use<> {
        let c = &self.chats[id];
        let last = c.last.clone();
        let current = self.active == Some(id);
        let back = if current { p.active } else { p.panel };
        let secondary = if current {
            rgb(0xe8f5ff).into()
        } else {
            p.muted
        };
        let ink = if current {
            rgb(0xffffff).into()
        } else {
            p.text
        };
        strip()
            .id(("chat", id))
            .h(px(66.))
            .w_full()
            .px(px(11.))
            .gap(px(11.))
            .bg(back)
            .cursor_pointer()
            .flex_shrink_0()
            .when(!current, |s| s.hover(move |s| s.bg(p.hover)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.popup = Some(Popup::Contact(id, ev.position));
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, w, cx| this.open(Some(id), w, cx)))
            .child(avatar(c, 48., back))
            .child(
                column()
                    .flex_1()
                    .gap(px(4.))
                    .child(
                        strip()
                            .gap(px(4.))
                            .text_color(secondary)
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ink)
                                    .text_size(px(15.))
                                    .child(c.name.clone()),
                            )
                            .when_some(last, |s, m| {
                                s.child(message_time(
                                    &m,
                                    c.status_mark(&m),
                                    id,
                                    true,
                                    if current { secondary } else { p.stamp },
                                ))
                            }),
                    )
                    .child(
                        strip()
                            .gap(px(5.))
                            .h(px(21.))
                            .text_size(px(14.))
                            .text_color(secondary)
                            .when(!c.draft.is_empty(), |s| {
                                s.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(if current {
                                            ink
                                        } else {
                                            rgb(0xe04b4b).into()
                                        })
                                        .child("Черновик:"),
                                )
                            })
                            .child(
                                div()
                                    .truncate()
                                    .flex_1()
                                    .child(if self.is_typing(&c.scope) {
                                        "Печатает…".into()
                                    } else {
                                        c.preview()
                                    }),
                            )
                            .when(c.unread > 0, |s| {
                                s.child(
                                    strip()
                                        .justify_center()
                                        .rounded_full()
                                        .h(px(20.))
                                        .min_w(px(20.))
                                        .px(px(5.))
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .bg(if current { ink } else { p.active })
                                        .text_color(if current {
                                            p.active
                                        } else {
                                            rgb(0xffffff).into()
                                        })
                                        .child(c.unread.to_string()),
                                )
                            })
                            .when(c.pinned && c.unread == 0, |s| {
                                s.child(icon("pin", 14., secondary))
                            }),
                    ),
            )
    }

    fn sidebar_width(&self, window: &Window) -> Pixels {
        let w = window.viewport_size().width;
        if narrow(window) {
            return w;
        }
        self.sidebar_width
            .unwrap_or_else(|| (w * 0.302).clamp(px(275.), px(382.)))
            .clamp(px(230.), (w - px(392.)).min(px(540.)))
    }

    fn sidebar_view(&self, window: &Window, p: Palette, cx: &Cx) -> Div {
        let ids = self.filtered(cx);
        column()
            .w(self.sidebar_width(window))
            .h_full()
            .flex_shrink_0()
            .bg(p.panel)
            .border_r_1()
            .border_color(p.line)
            .child(
                strip()
                    .px(px(10.))
                    .gap(px(8.))
                    .h(px(58.))
                    .flex_shrink_0()
                    .child(tool(
                        "menu",
                        "menu",
                        "Меню",
                        Action::Toggle(Popup::Main),
                        p,
                        cx,
                    ))
                    .child(
                        strip()
                            .h(px(36.))
                            .flex_1()
                            .bg(p.field)
                            .rounded_full()
                            .px(px(11.))
                            .gap(px(7.))
                            .child(icon("search", 16., p.muted))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.filter)
                                        .appearance(false)
                                        .cleanable(true)
                                        .aria_label("Поиск чатов"),
                                ),
                            ),
                    )
                    .child(tool(
                        "create",
                        "plus",
                        "Новый чат  Ctrl+N",
                        Action::New,
                        p,
                        cx,
                    )),
            )
            .when(ids.is_empty(), |s| {
                s.child(
                    strip()
                        .justify_center()
                        .pt(px(28.))
                        .text_color(p.muted)
                        .child(if self.chats.iter().all(|c| c.scope.is_empty()) {
                            "Нажмите +, чтобы начать чат"
                        } else {
                            "Чаты не найдены"
                        }),
                )
            })
            .child(
                column()
                    .id("side-list")
                    .overflow_y_scroll()
                    .track_scroll(&self.sidebar)
                    .flex_1()
                    .children(ids.into_iter().map(|id| self.card(id, p, cx))),
            )
    }

    fn header(&self, id: usize, window: &Window, p: Palette, cx: &Cx) -> Div {
        let c = &self.chats[id];
        let small = narrow(window);
        let bar = strip()
            .h(px(58.))
            .px(px(if small { 6. } else { 14. }))
            .gap(px(5.))
            .bg(p.panel)
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.line);
        if self.searching {
            let count = if self.live.scanning && self.results.is_empty() {
                "…".into()
            } else if self.results.is_empty() {
                if self.search.read(cx).value().is_empty() {
                    String::new()
                } else {
                    "0".into()
                }
            } else {
                format!(
                    "{} из {}{}",
                    self.cursor + 1,
                    self.results.len(),
                    if self.results.len() == 500 || self.live.scanning {
                        "+"
                    } else {
                        ""
                    }
                )
            };
            return bar
                .child(icon("search", 20., p.muted))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.search)
                            .appearance(false)
                            .aria_label("Поиск по сообщениям"),
                    ),
                )
                .child(div().text_size(px(13.)).text_color(p.muted).child(count))
                .child(tool(
                    "prev",
                    "chevron-up",
                    "Ранее",
                    Action::Next(false),
                    p,
                    cx,
                ))
                .child(tool(
                    "next",
                    "chevron-down",
                    "Позже",
                    Action::Next(true),
                    p,
                    cx,
                ))
                .child(tool(
                    "exit-find",
                    "x",
                    "Закрыть поиск",
                    Action::CloseSearch,
                    p,
                    cx,
                ));
        }
        let (label, hint, connected) = match self.live.paths.get(&c.scope).map(String::as_str) {
            Some("direct") => (
                "Напрямую",
                "Устройства связаны напрямую. Сообщения защищены сквозным шифрованием.",
                true,
            ),
            Some("relay") => (
                "Через ретранслятор",
                "Ретранслятор передаёт зашифрованные данные. При доступности прямого пути Kilogram переключится автоматически.",
                true,
            ),
            Some("connecting") => (
                "Подключение…",
                "Устанавливаем связь с устройством собеседника.",
                false,
            ),
            Some("unavailable") => (
                "Нет соединения",
                "Сейчас нет связи с устройством. Отправленные сообщения останутся в очереди до подтверждения доставки.",
                false,
            ),
            Some(_) => ("Выбор маршрута…", "Проверяем доступные пути связи.", false),
            None => ("", "Сообщения защищены сквозным шифрованием.", false),
        };
        let status = if self.is_typing(&c.scope) {
            "Печатает…".to_string()
        } else if label.is_empty() {
            "Сквозное шифрование".to_string()
        } else if small {
            label.to_string()
        } else {
            format!("{label} · сквозное шифрование")
        };
        bar.when(small, |s| {
            s.child(tool(
                "back",
                "arrow-left",
                "К списку чатов",
                Action::Back,
                p,
                cx,
            ))
            .child(avatar(c, 38., p.panel))
        })
        .child(
            column()
                .flex_1()
                .min_w_0()
                .pl(px(4.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(15.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(c.name.clone()),
                )
                .child(
                    div()
                        .id("connection-route")
                        .truncate()
                        .text_size(px(13.5))
                        .text_color(if connected { p.accent } else { p.muted })
                        .tooltip(move |w, cx| Tooltip::new(hint).build(w, cx))
                        .child(status),
                ),
        )
        .child(tool(
            "find",
            "search",
            "Поиск  Ctrl+F",
            Action::Search,
            p,
            cx,
        ))
        .child(tool(
            "more",
            "ellipsis-vertical",
            "Действия",
            Action::Toggle(Popup::Chat),
            p,
            cx,
        ))
    }

    fn composer(&self, id: usize, p: Palette, cx: &Cx) -> Div {
        let c = &self.chats[id];
        let count = c.draft.chars().count();

        column()
            .bg(p.panel)
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.line)
            .when_some(
                self.transfer.as_ref().filter(|t| t.0 == c.scope),
                |s, (_, done, total)| {
                    s.child(
                        div()
                            .px(px(18.))
                            .pt(px(6.))
                            .text_size(px(13.))
                            .text_color(p.accent)
                            .child(format!("Загрузка файла · {} %", done * 100 / total.max(&1))),
                    )
                },
            )
            .when(count > story::LIMIT, |s| {
                s.child(
                    div()
                        .px(px(16.))
                        .pt(px(6.))
                        .text_size(px(13.))
                        .text_color(rgb(0xd64848))
                        .child(format!(
                            "Сократите сообщение на {} симв.",
                            count - story::LIMIT
                        )),
                )
            })
            .child(
                strip()
                    .min_h(px(55.))
                    .gap(px(5.))
                    .px(px(10.))
                    .py(px(8.))
                    .child(tool(
                        "attach",
                        "paperclip",
                        "Прикрепить файл до 512 МиБ",
                        Action::File,
                        p,
                        cx,
                    ))
                    .child(tool(
                        "smiles",
                        "face-slightly-smiling",
                        "Эмодзи",
                        Action::Toggle(Popup::Emoji),
                        p,
                        cx,
                    ))
                    .child(
                        div().min_w_0().flex_1().text_size(px(15.)).child(
                            Textarea::new(&self.editors[id])
                                .disabled(self.live.busy())
                                .appearance(false)
                                .aria_label("Сообщение"),
                        ),
                    )
                    .child(tool(
                        "send",
                        "send-horizontal",
                        "Отправить  Enter",
                        Action::Send,
                        p,
                        cx,
                    )),
            )
    }

    fn menu_item(
        &self,
        key: &'static str,
        image: &str,
        title: &'static str,
        action: Action,
        p: Palette,
        cx: &Cx,
    ) -> impl IntoElement + use<> {
        strip()
            .id(key)
            .h(px(39.))
            .px(px(13.))
            .gap(px(14.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .child(icon(image, 18., p.muted))
            .child(title)
            .on_click(cx.listener(move |this, _, w, cx| this.act(action, w, cx)))
    }

    fn popup_view(
        &self,
        menu: Popup,
        p: Palette,
        window: &Window,
        cx: &Cx,
    ) -> impl IntoElement + use<> {
        let entry =
            |id, image: &str, title, action| self.menu_item(id, image, title, action, p, cx);
        let theme = entry(
            "theme",
            if self.dark { "sun" } else { "moon" },
            if self.dark {
                "Светлая тема"
            } else {
                "Тёмная тема"
            },
            Action::Theme,
        );
        let network = entry("new", "plus", "Новый чат   Ctrl+N", Action::New);
        let contact_items = |id: usize| {
            let saved = self.chats[id].saved_contact;
            column()
                .child(entry(
                    "save-contact",
                    if saved { "pencil" } else { "user-plus" },
                    if saved {
                        "Изменить имя"
                    } else {
                        "Добавить в контакты"
                    },
                    Action::ContactDialog(id, false),
                ))
                .child(entry(
                    "remove-contact",
                    "user-minus",
                    "Удалить чат и контакт",
                    Action::ContactDialog(id, true),
                ))
        };
        let layer = column()
            .absolute()
            .shadow_lg()
            .rounded(px(10.))
            .bg(p.panel)
            .p(px(5.))
            .w(px(250.))
            .id("popover")
            .occlude();
        match menu {
            Popup::Ports => {
                let viewport = window.viewport_size();
                let width = (viewport.width - px(24.)).min(px(420.));
                let height = (viewport.height - px(28.)).min(px(440.));
                layer
                    .w(width)
                    .max_h(height)
                    .left((viewport.width - width) * 0.5)
                    .top((viewport.height - height) * 0.5)
                    .rounded(px(14.))
                    .child(self.port_dialog(p, cx))
            }
            Popup::Main => layer
                .top(px(50.))
                .left(px(10.))
                .child(entry("account", "user", "Мой профиль", Action::Account))
                .child(entry(
                    "find-chat",
                    "search",
                    "Найти чат",
                    Action::FocusFilter,
                ))
                .child(theme)
                .child(entry(
                    "corner",
                    "bell",
                    if self.presence.left {
                        "Уведомления слева"
                    } else {
                        "Уведомления справа"
                    },
                    Action::Corner,
                ))
                .child(network)
                .child(entry(
                    "logs",
                    "folder-open",
                    "Журнал соединений",
                    Action::Logs,
                ))
                .when(self.ports.internet, |s| {
                    s.child(entry("ports", "router", self.ports.menu(), Action::Ports))
                })
                .child(
                    div()
                        .px(px(14.))
                        .py(px(10.))
                        .text_size(px(12.))
                        .text_color(p.muted)
                        .child(self.live.address.clone()),
                ),
            Popup::ContactDialog(id, remove) => {
                let viewport = window.viewport_size();
                let width = (viewport.width - px(32.)).min(px(380.));
                layer
                    .w(width)
                    .left((viewport.width - width) * 0.5)
                    .top(((viewport.height - px(226.)) * 0.5).max(px(12.)))
                    .rounded(px(14.))
                    .child(self.contact_dialog(id, remove, p, cx))
            }
            Popup::Chat => {
                let id = self.active.unwrap_or_default();
                let pinned = self.chats[id].pinned;
                layer
                    .top(px(49.))
                    .right(px(10.))
                    .child(entry(
                        "pin",
                        "pin",
                        if pinned {
                            "Открепить чат"
                        } else {
                            "Закрепить чат"
                        },
                        Action::Pin(id),
                    ))
                    .child(contact_items(id))
                    .child(theme)
                    .child(network)
            }
            Popup::Emoji => {
                let width = if narrow(window) {
                    window.viewport_size().width
                } else {
                    window.viewport_size().width - self.sidebar_width(window)
                };
                layer
                    .left(window.viewport_size().width - width + px(10.))
                    .bottom(px(55.))
                    .w(px(276.))
                    .child(
                        strip().flex_wrap().children(
                            [
                                "😊", "😂", "🥰", "🤔", "🙃", "😎", "😍", "😅", "😮", "😢", "🥳",
                                "🤗", "👍", "👋", "👏", "👌", "🙏", "🔥", "❤️", "✨", "☀️", "🌊",
                                "🎉", "🚀",
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(i, emoji)| {
                                strip()
                                    .id(("emoji", i))
                                    .size(px(44.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .justify_center()
                                    .hover(move |s| s.bg(p.hover))
                                    .text_size(px(24.))
                                    .child(emoji)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.act(Action::Emoji(emoji), w, cx)
                                    }))
                            }),
                        ),
                    )
            }
            Popup::Contact(id, at) => {
                let size = window.viewport_size();
                layer
                    .left(at.x.min(size.width - px(256.)))
                    .top(at.y.min(size.height - px(134.)))
                    .child(entry(
                        "pin-chat",
                        "pin",
                        if self.chats[id].pinned {
                            "Открепить чат"
                        } else {
                            "Закрепить чат"
                        },
                        Action::Pin(id),
                    ))
                    .child(contact_items(id))
            }
            Popup::Message(n, at) => {
                let size = window.viewport_size();
                layer
                    .left(at.x.min(size.width - px(208.)))
                    .top(at.y.min(size.height - px(96.)))
                    .w(px(202.))
                    .child(entry("quote", "reply", "Цитировать", Action::Quote(n)))
                    .child(entry("copy", "copy", "Копировать", Action::Copy(n)))
            }
        }
    }
}

impl Render for Messenger {
    fn render(&mut self, window: &mut Window, cx: &mut Cx) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let small = narrow(window);
        if !self.live.ready() {
            return self
                .setup_view(p, window, cx)
                .capture_key_down(cx.listener(Self::key));
        }
        strip()
            .size_full()
            .relative()
            .bg(p.panel)
            .text_color(p.text)
            .font_family("Segoe UI")
            .text_size(px(14.))
            .capture_key_down(cx.listener(Self::key))
            .capture_any_mouse_down(cx.listener(|this, _, w, cx| this.chat_activity(w, cx)))
            .on_scroll(cx.listener(|this, _, w, cx| this.chat_activity(w, cx)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, cx| {
                if this.pointer != e.position {
                    this.pointer = e.position;
                    this.chat_activity(w, cx);
                }
                if !this.resizing {
                    return;
                }
                this.resizing = e.pressed_button == Some(MouseButton::Left) && !narrow(w);
                if this.resizing {
                    this.sidebar_width = Some(e.position.x);
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resizing {
                        this.resizing = false;
                        cx.notify();
                    }
                }),
            )
            .when(!small || self.active.is_none(), |s| {
                s.child(self.sidebar_view(window, p, cx))
            })
            .when(!small || self.active.is_some(), |s| {
                s.child(
                    column()
                        .relative()
                        .h_full()
                        .flex_1()
                        .overflow_hidden()
                        .child(backdrop(window, p))
                        .when_some(self.active, |s, id| {
                            s.child(self.header(id, window, p, cx))
                                .child(self.thread(id, p, cx))
                                .child(self.composer(id, p, cx))
                        })
                        .when(self.active.is_none(), |s| {
                            s.justify_center().items_center().child(
                                div()
                                    .rounded_full()
                                    .bg(p.chip)
                                    .text_color(rgb(0xffffff))
                                    .px(px(16.))
                                    .py(px(6.))
                                    .child("Выберите, кому хотите написать"),
                            )
                        }),
                )
            })
            .when(!small, |s| {
                s.child(
                    div()
                        .absolute()
                        .h_full()
                        .w(px(6.))
                        .left(self.sidebar_width(window) - px(3.))
                        .cursor(CursorStyle::ResizeLeftRight)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.resizing = event.click_count == 1;
                                if !this.resizing {
                                    this.sidebar_width = None;
                                }
                                cx.notify();
                            }),
                        ),
                )
            })
            .when_some(self.popup, |s, m| {
                s.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .when(matches!(m, Popup::ContactDialog(..) | Popup::Ports), |s| {
                            s.bg(rgba(0x08131f66))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, cx| {
                                if this.popup == Some(Popup::Ports) {
                                    this.close_ports(w, cx);
                                } else if matches!(this.popup, Some(Popup::ContactDialog(..))) {
                                    this.close_contact(w, cx);
                                } else {
                                    this.popup = None;
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
                .child(self.popup_view(m, p, window, cx))
            })
            .when(self.live.busy(), |s| {
                s.child(div().absolute().inset_0().occlude())
            })
            .when_some(self.live.error.clone(), |s, text| {
                s.child(self.banner(text, p, cx))
            })
    }
}
