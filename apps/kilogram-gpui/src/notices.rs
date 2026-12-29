//! One application-owned, non-activating stack. No message goes into the
//! Windows notification history. Keep replies bound to the pairing generation.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Stack {
    entries: Vec<(String, String, String)>,
    input: Option<u32>,
    deadline: Option<Instant>,
    editor: Option<(String, Entity<InputState>)>,
    sending: bool,
    failed: bool,
    close: bool,
}

impl Stack {
    fn push(&mut self, entry: (String, String, String)) {
        self.entries.insert(0, entry);
        self.entries.truncate(3);
        self.input = kilogram_native::last_input();
        self.deadline = None;
    }
    fn expired(&mut self, now: Instant, at: Option<u32>, hover: bool) -> bool {
        if self.close {
            return true;
        }
        if self.editor.is_some() || hover {
            self.deadline = None;
            self.input = None;
            return false;
        }
        if self.input != at && self.deadline.is_none() {
            self.deadline = Some(now + Duration::from_secs(5));
        }
        self.deadline.is_some_and(|t| t <= now)
    }
}

pub struct Notices {
    main: WeakEntity<Messenger>,
    state: Stack,
    _input: Option<Subscription>,
}

#[cfg(test)]
mod tests {
    use super::{Duration, Instant, Stack};
    #[test]
    fn lifetime_starts_at_input_after_arrival_and_hover_pauses_it() {
        let mut s = Stack::default();
        let now = Instant::now();
        for i in 0..5 {
            s.push((i.to_string(), String::new(), String::new()));
        }
        assert_eq!(s.entries.len(), 3);
        assert_eq!(s.entries[0].0, "4");
        s.input = Some(1);
        assert!(!s.expired(now, Some(1), false));
        assert!(!s.expired(now, Some(2), false));
        assert!(!s.expired(now + Duration::from_secs(8), Some(2), true));
        assert!(!s.expired(now + Duration::from_secs(9), Some(2), false));
        assert!(s.expired(now + Duration::from_secs(14), Some(2), false));
    }
}

impl Messenger {
    pub fn hide_notifications(&mut self, cx: &mut Cx) {
        if let Some(view) = self.presence.popups.take() {
            let _ = view.update(cx, |v, _| v.state.close = true);
        }
    }
    pub fn popup_message(&mut self, msg: &Value, w: &Window, cx: &mut Cx) {
        if !kilogram_native::can_notify() || !self.live.ready() {
            return;
        }
        let Some(chat) = self.chats.iter().find(|c| c.scope == msg["scope"]) else {
            return;
        };
        let text = msg["item"]["text"].as_str().unwrap_or_default();
        let body = media::label(text)
            .map(|(name, _)| format!("📎 {name}"))
            .unwrap_or_else(|| {
                text.chars()
                    .take(170)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect()
            });
        let entry = (chat.scope.clone(), chat.name.clone(), body);
        if let Some(view) = self.presence.popups.as_ref().and_then(|e| e.upgrade())
            && !view.read(cx).state.close
        {
            view.update(cx, |v, cx| {
                v.state.push(entry);
                cx.notify()
            });
            return;
        }
        let Some(display) = w.display(cx) else { return };
        let bounds = display.visible_bounds();
        let width = px(352.).min(bounds.size.width - px(24.));
        let x = if self.presence.left {
            bounds.origin.x + px(12.)
        } else {
            bounds.right() - width - px(12.)
        };
        let origin = point(x, bounds.origin.y + px(12.));
        let opts = WindowOptions {
            kind: WindowKind::PopUp,
            focus: false,
            titlebar: None,
            is_resizable: false,
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                origin,
                size(width, px(138.)),
            ))),
            ..Default::default()
        };
        let main = cx.weak_entity();
        let mut state = Stack::default();
        state.push(entry);
        let popup = cx.new(|_| Notices {
            main,
            state,
            _input: None,
        });
        self.presence.popups = Some(popup.downgrade());
        let opened = cx.open_window(opts, move |w, cx| {
            popup.update(cx, |_, cx| {
                cx.spawn_in(w, async move |view, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(350))
                            .await;
                        let Ok(keep) = view.update_in(cx, |v, w, _cx| {
                            let hover = w.is_window_hovered();
                            if v.main.upgrade().is_none()
                                || !kilogram_native::can_notify()
                                || v.state.expired(
                                    Instant::now(),
                                    kilogram_native::last_input(),
                                    hover,
                                )
                            {
                                v.state.close = true;
                                w.remove_window();
                                return false;
                            }
                            let height = px(36.
                                + 102. * v.state.entries.len() as f32
                                + if v.state.editor.is_some() { 62. } else { 0. });
                            if w.viewport_size().height != height {
                                w.resize(size(width, height));
                            }
                            true
                        }) else {
                            break;
                        };
                        if !keep {
                            break;
                        }
                    }
                })
                .detach();
            });
            cx.new(|cx| Root::new(popup, w, cx))
        });
        cx.spawn(async move |_, _| {
            let _ = opened.await;
        })
        .detach();
    }
}

impl Notices {
    fn edit(&mut self, scope: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.state.sending || self.state.editor.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(w, cx).placeholder("Ответить…"));
        self._input = Some(cx.subscribe_in(&input, w, |this, _, ev, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.submit(cx)
            }
        }));
        self.state.editor = Some((scope, input.clone()));
        w.activate_window();
        input.update(cx, |e, cx| e.focus(w, cx));
        cx.notify();
    }
    pub fn result(&mut self, sent: bool, cx: &mut Context<Self>) {
        self.state.sending = false;
        self.state.failed = !sent;
        if sent {
            if let Some((scope, _)) = self.state.editor.take() {
                self.state.entries.retain(|e| e.0 != scope);
            }
            self.state.close = self.state.entries.is_empty();
            self.state.input = None;
        }
        cx.notify();
    }
    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some((scope, input)) = &self.state.editor else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        if self.state.sending || text.is_empty() || text.chars().count() > story::LIMIT {
            return;
        }
        let mut key = [0; 16];
        if getrandom::fill(&mut key).is_err() {
            return;
        }
        let reply = cx.weak_entity();
        self.state.sending=self.main.update(cx,|m,cx|{
            if !m.live.ready() || !m.chats.iter().any(|c|c.scope==*scope){return false}
            let sent=m.ask(json!({"op":"quick_reply","scope":scope,"request":BASE64.encode(key),"text":text}),Wait::Quick(reply));
            cx.notify();
            sent
        }).unwrap_or(false);
        self.state.failed = !self.state.sending;
        cx.notify();
    }
}
impl Render for Notices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = self.main.upgrade().is_some_and(|e| e.read(cx).dark);
        let (bg, fg, blue, line) = if dark {
            (0x17212b, 0xf5f5f5, 0x68b8ef, 0x283747)
        } else {
            (0xffffff, 0x1c2732, 0x168acd, 0xdbe5ec)
        };
        let mut panel = column()
            .size_full()
            .bg(rgb(bg))
            .text_color(rgb(fg))
            .text_size(px(14.))
            .child(
                strip()
                    .h(px(36.))
                    .justify_center()
                    .text_color(rgb(blue))
                    .cursor_pointer()
                    .id("hide")
                    .child("Скрыть все")
                    .on_click(cx.listener(|s, _, w, _| {
                        s.state.close = true;
                        w.remove_window();
                    })),
            );
        for (i, (scope, name, text)) in self.state.entries.iter().enumerate() {
            let scope = scope.clone();
            panel = panel.child(
                column()
                    .px(px(15.))
                    .py(px(8.))
                    .h(px(102.))
                    .gap(px(5.))
                    .border_t_1()
                    .border_color(rgb(line))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.clone()),
                    )
                    .child(div().truncate().child(text.clone()))
                    .when(self.state.editor.is_none(), |row| {
                        row.child(
                            div()
                                .id(("reply", i))
                                .cursor_pointer()
                                .text_color(rgb(blue))
                                .child("Ответить")
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.edit(scope.clone(), w, cx)),
                                ),
                        )
                    }),
            );
        }
        if let Some((scope, input)) = &self.state.editor {
            let target = self
                .main
                .upgrade()
                .and_then(|m| {
                    m.read(cx)
                        .chats
                        .iter()
                        .find(|c| c.scope == *scope)
                        .map(|c| c.name.clone())
                })
                .unwrap_or_default();
            panel = panel.child(
                column()
                    .px(px(8.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .child(if self.state.failed {
                                "Не отправлено".to_owned()
                            } else {
                                format!("Ответ для {target}")
                            }),
                    )
                    .child(
                        strip()
                            .gap(px(8.))
                            .child(div().flex_1().child(Input::new(input)))
                            .child(
                                div()
                                    .id("send")
                                    .cursor_pointer()
                                    .text_color(rgb(blue))
                                    .child(if self.state.sending {
                                        "…"
                                    } else {
                                        "Отправить"
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| s.submit(cx))),
                            ),
                    ),
            );
        }
        panel
    }
}
