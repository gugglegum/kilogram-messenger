use super::*;

#[derive(Clone, Copy)]
enum Step {
    Photo,
    RemovePhoto,
    Restore,
    Start,
    ConnectBack,
    Invite,
    Join,
    Copy,
    Confirm,
    Cancel,
    Forget,
    Close,
}

impl Messenger {
    pub fn new_chat(&mut self, w: &mut Window, cx: &mut Cx) {
        self.popup = None;
        self.live.error = None;
        self.live.copied = false;
        for input in &self.live.fields {
            input.update(cx, |field, cx| field.set_value("", w, cx));
        }
        self.live.flow = self.live.pending.clone().map_or(Flow::Pair, Flow::Waiting);
        self.account.ticket.update(cx, |field, cx| {
            field.set_value("", w, cx);
            field.focus(w, cx);
        });
        cx.notify();
    }
    pub fn back_setup(&mut self, w: &mut Window, cx: &mut Cx) {
        if self.live.busy() {
            return;
        }
        match &self.live.flow {
            Flow::Account => {
                self.live.flow = Flow::Ready;
                self.focus_input(w, cx);
            }
            Flow::Offer(_) | Flow::Joining(_) | Flow::CallingBack | Flow::Compare(_) => {
                self.live.block = self.ask(json!({"op":"cancel"}), Wait::Pair)
            }
            Flow::Pair | Flow::Waiting(_) => {
                self.live.flow = Flow::Ready;
                self.focus_input(w, cx);
            }
            _ => return,
        }
        self.live.error = None;
        cx.notify();
    }

    fn step(&mut self, step: Step, w: &mut Window, cx: &mut Cx) {
        if self.live.busy() {
            return;
        }
        self.live.error = None;
        let field = |i: usize| self.live.fields[i].read(cx).value().trim().to_owned();
        match step {
            Step::Photo => self.pick_account_data(false, w, cx),
            Step::Restore => self.pick_account_data(true, w, cx),
            Step::RemovePhoto => self.account.avatar.clear(),
            Step::Start if self.live.flow == Flow::Account => self.save_account(cx),
            Step::Start => {
                if !worker::local_test() {
                    if self.account.data(cx).is_none() {
                        self.alert("Введите имя до 48 знаков и описание до 160 знаков.", cx);
                        return;
                    }
                    self.account.creating = true;
                }
                self.launch(worker::Start::Create, w, cx)
            }
            Step::ConnectBack => {
                let response = field(0);
                if response.is_empty() || response.len() > 2048 {
                    self.alert("Вставьте ответ собеседника целиком.", cx);
                    return;
                }
                self.live.block =
                    self.ask(json!({"op":"connect_back","response":response}), Wait::Pair);
            }
            Step::Invite => self.live.block = self.ask(json!({"op":"invite"}), Wait::Pair),
            Step::Join => {
                let ticket: String = self
                    .account
                    .ticket
                    .read(cx)
                    .value()
                    .split_whitespace()
                    .collect();
                if ticket.is_empty() || ticket.len() > 8192 {
                    self.alert("Вставьте полное приглашение с другого устройства.", cx);
                    return;
                }
                self.live.block = self.ask(json!({"op":"join","ticket":ticket}), Wait::Pair);
            }
            Step::Copy => {
                if let Flow::Offer(ticket) | Flow::Joining(Some(ticket)) = &self.live.flow {
                    cx.write_to_clipboard(ClipboardItem::new_string(ticket.clone()));
                    self.live.copied = true;
                }
            }
            Step::Confirm => {
                if let Flow::Compare(code) = &self.live.flow {
                    let name = field(2);
                    if name.is_empty() || name.chars().count() > 48 {
                        self.alert("Введите имя собеседника до 48 знаков.", cx);
                        return;
                    }
                    self.live.block =
                        self.ask(json!({"op":"confirm","code":code,"name":name}), Wait::Pair);
                }
            }
            Step::Forget => {
                if let Flow::Waiting(scope) = &self.live.flow {
                    self.live.block =
                        self.ask(json!({"op":"forget_pending","scope":scope}), Wait::Pair);
                }
            }
            Step::Cancel => self.back_setup(w, cx),
            Step::Close => w.remove_window(),
        }
        cx.notify();
    }
    pub fn banner(&self, text: String, p: Palette, cx: &Cx) -> impl IntoElement + use<> {
        strip()
            .absolute()
            .top(px(54.))
            .left(px(14.))
            .right(px(14.))
            .bg(p.panel)
            .rounded_lg()
            .shadow_md()
            .p(px(12.))
            .text_color(p.text)
            .gap(px(12.))
            .child(div().flex_1().child(text))
            .child(icon("x", 18., p.muted))
            .id("dismiss-error")
            .occlude()
            .cursor_pointer()
            .on_click(cx.listener(|s, _, _, cx| {
                s.live.error = None;
                cx.notify();
            }))
    }

    pub fn setup_view(&self, p: Palette, w: &Window, cx: &Cx) -> Div {
        let button = |id: &'static str, text: &'static str, step: Step, primary: bool| {
            strip()
                .id(id)
                .w_full()
                .h(px(42.))
                .flex_shrink_0()
                .justify_center()
                .rounded(px(9.))
                .cursor_pointer()
                .font_weight(FontWeight::SEMIBOLD)
                .bg(if primary { p.active } else { p.field })
                .text_color(if primary {
                    rgb(0xffffff).into()
                } else {
                    p.accent
                })
                .hover(move |s| s.bg(if primary { p.accent } else { p.hover }))
                .child(text)
                .on_click(cx.listener(move |s, _, w, cx| s.step(step, w, cx)))
        };
        let field = |i: usize, label: &'static str| {
            strip()
                .w_full()
                .px(px(10.))
                .h(px(42.))
                .rounded(px(8.))
                .border_1()
                .border_color(p.line)
                .bg(p.field)
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.live.fields[i])
                            .appearance(false)
                            .aria_label(label),
                    ),
                )
        };
        let hint = |s: &'static str| div().line_height(px(20.)).text_color(p.muted).child(s);
        let title = |s: &'static str| {
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(23.))
                .line_height(px(30.))
                .child(s)
        };
        let close = || button("cancel", "Назад", Step::Cancel, false);
        let body = column().gap(px(12.)).w_full();
        let body=match &self.live.flow {
            Flow::Setup if worker::local_test()=>body.child(title("Проверка на одном ПК"))
                .child(hint("Этот тестовый профиль работает только на вашем компьютере."))
                .child(button("start","Начать общение",Step::Start,true)),
            Flow::Setup | Flow::Account=>{
                let create=self.live.flow==Flow::Setup;
                body.child(title(if create{"Создайте профиль"}else{"Мой профиль"}))
                    .child(strip().gap(px(12.)).when_some(account::photo(&self.account.avatar),|s,image|s.child(img(image).size(px(56.)).rounded_full()))
                         .child(div().flex_1().child(button("photo","Выбрать фото",Step::Photo,false)))
                         .when(!self.account.avatar.is_empty(),|s|s.child(div().flex_1().child(button("clear-photo","Убрать",Step::RemovePhoto,false)))))
                    .children(self.account.fields.iter().map(|f|div().child(Input::new(f))))
                    .child(hint("Имя, фото и описание увидят новые собеседники при сверке кода."))
                    .when(create,|s|s.child(hint("Сообщения защищены сквозным шифрованием. Ретрансляторы Iroh видят адреса и идентификаторы устройств. Журнал связи хранится в Logs и никуда не отправляется автоматически.")))
                    .child(button("start",if create{"Создать аккаунт"}else{"Сохранить"},Step::Start,true))
                    .when(create,|s|s.child(button("restore","Восстановить из папки Data",Step::Restore,false))
                        .child(hint("Используйте копию закрытого профиля на этом ПК под тем же пользователем Windows.")))
                    .when(!create,|s|s.child(close()))
            },
            Flow::Starting=>body.child(title("Открываем профиль…")),
            Flow::Pair=>body.child(title("Новый чат")).child(hint("Создайте приглашение на одном компьютере и вставьте его на другом."))
                .child(button("invite","Создать приглашение",Step::Invite,true))
                .child(Textarea::new(&self.account.ticket).aria_label("Приглашение"))
                .child(button("join","Принять приглашение",Step::Join,false)).child(close()),
            Flow::Offer(_)=>body.child(title("Приглашение готово"))
                .child(hint(if self.live.nearby{"Передайте приглашение лично. Оно содержит адрес в домашней сети и действует 10 минут."}else{"Передайте приглашение лично. Оно действует 10 минут. Оставьте это окно открытым."}))
                .child(button("copy-ticket",if self.live.copied{"Скопировано · копировать ещё раз"}else{"Копировать приглашение"},Step::Copy,true))
                .when(self.live.nearby,|s| s.child(hint("Если кода сверки пока нет, попросите собеседника прислать ответ и вставьте его сюда."))
                    .child(field(0,"Ответ на приглашение"))
                    .child(button("reverse","Подключиться в ответ",Step::ConnectBack,false)))
                .child(button("cancel","Отменить приглашение",Step::Cancel,false)),
            Flow::Joining(Some(_))=>body.child(title("Подключаемся…"))
                .child(hint("Если код сверки не появился, передайте ответ тому, кто создал приглашение. В ответе есть адрес этого ПК в домашней сети. Оставьте окно открытым."))
                .child(button("copy-response",if self.live.copied{"Скопировано · копировать ещё раз"}else{"Копировать ответ"},Step::Copy,true))
                .child(close()),
            Flow::Joining(None) | Flow::CallingBack=>body.child(title("Подключаемся…")).child(close()),
            Flow::Compare(code)=>{
                let text=code.as_bytes().chunks(4).map(|p|String::from_utf8_lossy(p).to_uppercase()).collect::<Vec<_>>().join(" ");
                body.child(title("Сверьте код"))
                    .child(strip().gap(px(12.)).when_some(account::photo(self.account.remote["avatar"].as_str().unwrap_or_default()), |s,image|s.child(img(image).size(px(56.)).rounded_full()))
                        .child(div().flex_1().child(self.account.remote["about"].as_str().unwrap_or_default().to_owned())))
                    .child(hint("Сравните все шесть групп на обоих экранах лично или по телефону. При любом отличии отмените знакомство."))
                    .child(div().p(px(12.)).rounded_lg().bg(p.field).font_family("Consolas").text_size(px(19.)).text_color(p.accent).child(text))
                    .child(field(2,"Имя собеседника")).child(button("confirm","Коды совпадают",Step::Confirm,true))
                    .child(button("reject","Отменить",Step::Cancel,false))
            }
            Flow::Waiting(_)=>body.child(title("Ждём подтверждения"))
                .child(hint("Собеседник должен подтвердить тот же код. Чат появится после взаимной проверки."))
                .child(close()).child(button("forget","Отменить знакомство",Step::Forget,false)),
            Flow::Saving=>body.child(title("Сохраняем переписку…")),
            Flow::Closing=>body.child(title("Закрываем соединения…")),
            Flow::Failed=>body.child(title("Сеанс прерван")).child(button("exit","Закрыть",Step::Close,true)),
            Flow::Ready=>unreachable!(),
        };
        let panel = column()
            .gap(px(17.))
            .flex_shrink_0()
            .w(px(440.).min(w.viewport_size().width - px(28.)))
            .bg(p.panel)
            .p(px(24.))
            .rounded(px(17.))
            .shadow_lg()
            .child(
                strip()
                    .gap(px(10.))
                    .child(
                        strip()
                            .justify_center()
                            .size(px(38.))
                            .rounded_full()
                            .bg(p.active)
                            .child(icon("message-circle", 23., rgb(0xffffff).into())),
                    )
                    .child(
                        div()
                            .text_size(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Kilogram"),
                    ),
            )
            .child(body)
            .when_some(self.live.error.clone(), |s, t| {
                s.child(div().text_color(rgb(0xe16255)).child(t))
            })
            .when(!self.live.address.is_empty(), |s| {
                s.child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.muted)
                        .child(self.live.address.clone()),
                )
            });
        div()
            .relative()
            .size_full()
            .font_family("Segoe UI")
            .text_size(px(14.))
            .text_color(p.text)
            .child(backdrop(w, p))
            .child(
                column()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .id("setup-scroll")
                    .overflow_y_scroll()
                    .child(div().flex_1().min_h(px(14.)))
                    .child(panel)
                    .child(div().flex_1().min_h(px(14.))),
            )
    }
}
