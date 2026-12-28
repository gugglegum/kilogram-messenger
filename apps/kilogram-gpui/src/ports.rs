//! An explicit, single-use lease. Only the owner knows interface addresses.
//! Opening or dismissing the dialog never opens a port or renews a lease.
use super::*;

const METHODS: [(&str, &str); 3] = [("pcp", "PCP"), ("nat_pmp", "NAT-PMP"), ("upnp", "UPnP")];
struct Choice {
    name: String,
    token: String,
    primary: bool,
}
#[derive(Default)]
pub(super) struct Ports {
    pub internet: bool,
    state: String,
    choices: Vec<Choice>,
    selected: Option<usize>,
    method: usize,
    waiting: bool,
}

impl Ports {
    fn running(&self) -> bool {
        matches!(self.state.as_str(), "active" | "pending")
    }
    pub fn menu(&self) -> &'static str {
        match self.state.as_str() {
            "active" => "Проброс порта · включён",
            "pending" => "Проброс порта…",
            _ => "Проброс порта",
        }
    }
    pub fn receive(&mut self, msg: &Value) {
        self.waiting = false;
        if msg["event"] == "port_adapters" {
            self.selected = None;
            self.choices = msg["adapters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    Some(Choice {
                        name: row["name"].as_str()?.to_owned(),
                        token: row["token"].as_str()?.to_owned(),
                        primary: row["primary"].as_bool()?,
                    })
                })
                .collect();
            self.state = if self.choices.is_empty() {
                "no_gateway"
            } else {
                "choose"
            }
            .into();
        } else {
            self.state = msg["state"].as_str().unwrap_or("failed").into();
        }
    }
    fn description(&self) -> &'static str {
        match self.state.as_str() {
            "active" => {
                "Порт открыт на роутере. Текущий маршрут связи показан под именем собеседника."
            }
            "pending" => "Проверяем внешний адрес и запрашиваем порт…",
            "off" => {
                "Проброс отключён в Kilogram. На роутере правило может действовать до конца срока."
            }
            "expired" => "Время проброса истекло. Автопродления нет.",
            "stale" | "network_changed" | "rebound" | "wan_changed" => {
                "Подключение изменилось или выбор устарел. Обновите список сетей."
            }
            "no_gateway" => "Нет подходящего Ethernet или Wi-Fi с домашним роутером.",
            "different_wan" | "unusable" => {
                "Внешний адрес Kilogram не совпал с адресом роутера. Проверьте маршрут VPN."
            }
            "nested_nat" => {
                "У роутера нет публичного IPv4. Проброс на нём не откроет доступ из интернета."
            }
            "no_observation" => {
                "Не удалось подтвердить внешний IPv4. Проверьте подключение и повторите позже."
            }
            "no_socket" | "disabled" => "Нет активного интернет-подключения для проброса.",
            "timeout" | "discovery" | "receive" => {
                "Роутер не ответил вовремя. Можно выбрать другой протокол."
            }
            "choose" if self.selected.is_none() => "Выберите подключение к доверенному роутеру.",
            "choose" => "Будет открыт один порт UDP на срок до 5 минут. Автопродления нет.",
            "loading" => "Проверяем сетевые подключения…",
            _ => "Не удалось открыть порт. Проверьте поддержку протокола на роутере.",
        }
    }
}

impl Messenger {
    fn port_command(&mut self, body: Value, cx: &mut Cx) {
        self.ports.waiting = self.ask(body, Wait::Ports);
        if !self.ports.waiting {
            self.ports.state = "failed".into();
        }
        cx.notify();
    }
    pub(super) fn open_ports(&mut self, w: &mut Window, cx: &mut Cx) {
        self.popup = Some(Popup::Ports);
        w.focus(&self.contact_focus, cx);
        if !self.ports.running() && !self.ports.waiting {
            self.ports.selected = None;
            self.ports.choices.clear();
            self.ports.state = "loading".into();
            self.port_command(json!({"op":"port_adapters"}), cx);
        }
        cx.notify();
    }
    pub(super) fn close_ports(&mut self, w: &mut Window, cx: &mut Cx) {
        self.popup = None;
        if self.searching {
            self.search.update(cx, |field, cx| field.focus(w, cx));
        } else {
            self.focus_input(w, cx);
        }
        cx.notify();
    }
    fn change_port(&mut self, w: &mut Window, cx: &mut Cx) {
        if self.ports.waiting || !self.live.ready() {
            return;
        }
        if self.ports.running() {
            self.port_command(json!({"op":"map_udp","method":"off","trusted":false}), cx);
        } else if self.ports.state != "choose" {
            self.open_ports(w, cx);
        } else if let Some(adapter) = self
            .ports
            .selected
            .and_then(|id| self.ports.choices.get(id))
        {
            self.port_command(json!({"op":"map_udp","method":METHODS[self.ports.method].0,"trusted":true,"adapter":adapter.token}),cx);
        }
    }

    pub(super) fn port_dialog(&self, p: Palette, cx: &Cx) -> impl IntoElement + use<> {
        let model = &self.ports;
        let choose = model.state == "choose";
        let target = model.selected.and_then(|n| model.choices.get(n));
        let enabled = !model.waiting && (!choose || target.is_some());
        let action = match model.state.as_str() {
            "active" => "Отключить",
            "pending" => "Отменить",
            "choose" => "Открыть на 5 минут",
            "loading" => "Обновить",
            _ => "Обновить список",
        };
        let mut contents = column()
            .gap(px(12.))
            .w_full()
            .p(px(16.))
            .line_height(px(20.))
            .child(
                strip()
                    .gap(px(10.))
                    .child(icon("router", 23., p.accent))
                    .child(
                        div()
                            .text_size(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Проброс порта"),
                    ),
            )
            .child(
                div()
                    .text_color(if model.state == "active" {
                        p.accent
                    } else {
                        p.text
                    })
                    .child(model.description()),
            );
        if choose {
            for (id, adapter) in model.choices.iter().enumerate() {
                let selected = model.selected == Some(id);
                contents = contents.child(
                    strip()
                        .w_full()
                        .id(("adapter", id))
                        .h(px(42.))
                        .px(px(11.))
                        .gap(px(9.))
                        .bg(if selected { p.active } else { p.field })
                        .rounded(px(9.))
                        .cursor_pointer()
                        .when(selected, |s| s.text_color(rgb(0xffffff)))
                        .child(icon(
                            if selected { "check" } else { "network" },
                            17.,
                            if selected {
                                rgb(0xffffff).into()
                            } else {
                                p.muted
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(adapter.name.clone()),
                        )
                        .child(div().text_size(px(12.)).child(if adapter.primary {
                            "Основное"
                        } else {
                            "Дополнительное"
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.ports.waiting {
                                this.ports.selected = Some(id);
                                cx.notify();
                            }
                        })),
                );
            }
            let mut methods = strip()
                .gap(px(4.))
                .p(px(3.))
                .w_full()
                .bg(p.field)
                .rounded(px(10.));
            for (id, (_, label)) in METHODS.iter().enumerate() {
                let active = model.method == id;
                methods = methods.child(
                    strip()
                        .id(("method", id))
                        .h(px(32.))
                        .flex_1()
                        .justify_center()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .when(active, |s| {
                            s.bg(p.panel)
                                .text_color(p.accent)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .child(*label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.ports.waiting {
                                this.ports.method = id;
                                cx.notify();
                            }
                        })),
                );
            }
            contents=contents.child(methods).child(div().text_color(p.muted).text_size(px(13.)).child(
                "Собеседник может увидеть IP вашего провайдера даже при включённом VPN. Kilogram не меняет маршруты VPN и правила брандмауэра."));
        } else if model.running()
            && let Some(a) = target
        {
            contents = contents.child(
                strip()
                    .gap(px(10.))
                    .child(icon("network", 18., p.accent))
                    .child(div().flex_1().min_w_0().truncate().child(a.name.clone()))
                    .child(METHODS[model.method].1),
            );
        }
        contents
            .child(
                strip()
                    .justify_end()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(
                        strip()
                            .id("close-port")
                            .h(px(36.))
                            .px(px(12.))
                            .cursor_pointer()
                            .rounded(px(8.))
                            .hover(move |s| s.bg(p.hover))
                            .text_color(p.accent)
                            .child("Закрыть")
                            .on_click(cx.listener(|this, _, w, cx| this.close_ports(w, cx))),
                    )
                    .child(
                        strip()
                            .id("change-port")
                            .h(px(36.))
                            .px(px(14.))
                            .rounded(px(8.))
                            .bg(if enabled { p.active } else { p.field })
                            .text_color(if enabled {
                                rgb(0xffffff).into()
                            } else {
                                p.muted
                            })
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(action)
                            .when(enabled, |s| {
                                s.cursor_pointer()
                                    .on_click(cx.listener(|this, _, w, cx| this.change_port(w, cx)))
                            }),
                    ),
            )
            .id("port-settings")
            .overflow_y_scroll()
            .track_focus(&self.contact_focus)
    }
}
