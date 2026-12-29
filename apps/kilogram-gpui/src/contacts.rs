//! A contact name belongs only to this profile. Keep the scope of the
//! original conversation even if an incoming message reorders the sidebar.
use super::*;

impl Messenger {
    pub(crate) fn edit_contact(&mut self, id: usize, remove: bool, w: &mut Window, cx: &mut Cx) {
        self.live.error = None;
        self.popup = Some(Popup::ContactDialog(id, remove));
        if remove {
            w.focus(&self.contact_focus, cx);
        } else {
            let c = &self.chats[id];
            let value = if c.saved_contact { c.name.as_str() } else { "" };
            self.contact_name.update(cx, |field, cx| {
                field.set_value(value.to_owned(), w, cx);
                field.focus(w, cx);
            });
        }
    }

    pub(crate) fn close_contact(&mut self, w: &mut Window, cx: &mut Cx) {
        self.popup = None;
        self.live.error = None;
        self.contact_name
            .update(cx, |field, cx| field.set_value("", w, cx));
        if self.searching {
            self.search.update(cx, |e, cx| e.focus(w, cx));
        } else {
            self.focus_input(w, cx);
        }
        cx.notify();
    }

    pub(crate) fn save_contact(&mut self, _w: &mut Window, cx: &mut Cx) {
        let Some(Popup::ContactDialog(id, remove)) = self.popup else {
            return;
        };
        if self.live.busy() || !self.live.ready() {
            return;
        }
        let scope = &self.chats[id].scope;
        let request = if remove {
            json!({"op":"delete_chat","scope":scope})
        } else {
            let name = self.contact_name.read(cx).value().trim().to_owned();
            if name.is_empty() || name.chars().count() > 48 || name.chars().any(char::is_control) {
                self.alert("Введите имя от 1 до 48 знаков без переносов строк.", cx);
                return;
            }
            json!({"op":"save_contact","scope":scope,"name":name})
        };
        self.live.error = None;
        let wait = if remove {
            Wait::Delete(id)
        } else {
            Wait::Contact
        };
        self.live.block = self.ask(request, wait);
        cx.notify();
    }

    pub(crate) fn contact_dialog(&self, id: usize, remove: bool, p: Palette, cx: &Cx) -> Div {
        let c = &self.chats[id];
        let title = if remove {
            "Удалить чат и контакт?"
        } else if c.saved_contact {
            "Изменить имя"
        } else {
            "Добавить в контакты"
        };
        let danger: Hsla = rgb(if self.dark { 0xff8084 } else { 0xd84949 }).into();
        let button = |key: &'static str, text: &'static str, confirm: bool| {
            strip()
                .id(key)
                .h(px(36.))
                .px(px(15.))
                .rounded(px(8.))
                .cursor_pointer()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if confirm && remove { danger } else { p.accent })
                .hover(move |el| el.bg(p.hover))
                .child(text)
                .on_click(cx.listener(move |this, _, w, cx| {
                    if confirm {
                        this.save_contact(w, cx)
                    } else {
                        this.close_contact(w, cx)
                    }
                }))
        };
        column().w_full().p(px(17.)).gap(px(14.)).track_focus(&self.contact_focus)
            .child(strip().gap(px(12.)).child(avatar(c,44.,p.panel))
                .child(column().flex_1().gap(px(2.))
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_color(p.muted).truncate().child(c.name.clone()))))
            .when(!remove && !c.about.is_empty(),|el| el.child(div().text_color(p.muted).child(c.about.clone())))
            .when(remove,|el|el.child(div().line_height(px(20.))
                .child("На этом устройстве исчезнут контакт, история, вложения и очередь отправки. Отменить удаление нельзя. Переписка у собеседника и файлы, сохранённые отдельно, останутся.")))
            .when(!remove,|el|el
                .child(strip().w_full().h(px(40.)).px(px(10.)).rounded(px(8.))
                    .border_1().border_color(p.accent).bg(p.field)
                    .child(div().flex_1().min_w_0().child(Input::new(&self.contact_name)
                        .appearance(false).aria_label("Имя контакта"))))
                .child(div().text_size(px(13.)).text_color(p.muted)
                    .child("Это имя видно только вам на этом устройстве.")))
            .child(strip().justify_end().gap(px(6.))
                .child(button("cancel-contact","Отмена",false))
                .child(button("confirm-contact",if remove {"Удалить"} else {"Сохранить"},true)))
    }
}
