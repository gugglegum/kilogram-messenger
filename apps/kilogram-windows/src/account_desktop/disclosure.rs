use super::*;
use kilogram_protocol::ordered_dialog_v2::ScopedLinkPin;

#[derive(Default)]
pub(super) struct Panel {
    subject: Option<(String, u64)>,
    choices: [Option<ScopedDisclosureChoice>; 2],
    prepared: Option<[String; 2]>,
    refresh_after: Option<std::time::Instant>,
    pending: Option<u64>,
}

impl Panel {
    pub(super) fn completed(&mut self, id: u64) {
        if self.pending == Some(id) {
            self.pending = None;
        }
    }

    fn reset_selection(&mut self) {
        *self = Self { pending: self.pending, ..Self::default() };
    }
}

fn fingerprint(pin: &ScopedLinkPin) -> String {
    pin.device.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl AccountDesktopApp {
    pub(super) fn disclosure_panel(&mut self, ui: &mut egui::Ui, view: &AccountView, target: Option<&PresentedTarget>) {
        let Some(target) = target else { return; };
        let subject = (target.key(), target.generation());
        if self.disclosure.subject.as_ref() != Some(&subject) && self.disclosure.subject.is_some() {
            self.disclosure.reset_selection();
        }
        let enabled = !self.closing && !self.close_prompt && !self.input_consumed
            && self.disclosure.pending.is_none();
        if self.disclosure.subject.is_none() {
            let open = ui.add_enabled(enabled, egui::Button::new("Связать два удостоверения"));
            qualify_widget!(self, "scope-disclosure-open", open);
            if open.clicked() {
                self.disclosure.subject = Some(subject.clone());
            }
            return;
        }
        ui.group(|ui| {
            ui.label("Только этот собеседник получит доказательство, что вы управляете обоими удостоверениями.");
            ui.small("Получатель может сохранить соответствие после доставки.");
            let close = ui.button("Закрыть");
            qualify_widget!(self, "scope-disclosure-close", close);
            if close.clicked() {
                self.disclosure.reset_selection();
                return;
            }
            let choices = self.handle.as_ref().and_then(|handle| handle.disclosure_choices().ok()).unwrap_or_default();
            for index in 0..2 {
                let before = self.disclosure.choices[index].as_ref().map(|choice| choice.id.clone());
                let label = self.disclosure.choices[index].as_ref().map_or_else(|| "Выберите удостоверение".into(), |choice| safe(&choice.label));
                let menu = ui.add_enabled_ui(enabled, |ui| {
                    egui::ComboBox::from_id_salt(("scope-disclosure", index)).selected_text(label).show_ui(ui, |ui| {
                        for choice in &choices {
                            let selected = before.as_ref() == Some(&choice.id);
                            let pick = ui.selectable_label(selected, safe(&choice.label));
                            qualify_widget!(self, format!("scope-disclosure-choice:{index}:{}", choice.id), pick);
                            if pick.clicked() {
                                if !selected {
                                    self.disclosure.choices[index] = Some(choice.clone());
                                    self.disclosure.prepared = None;
                                }
                                ui.close();
                            }
                        }
                    })
                });
                qualify_widget!(self, format!("scope-disclosure-menu:{index}"), menu.inner.response);
            }
            if let [Some(first), Some(second)] = self.disclosure.choices.clone() {
                let ids = [first.id.clone(), second.id.clone()];
                let preview = ui.add_enabled(enabled && ids[0] != ids[1], egui::Button::new("Проверить отпечатки"));
                qualify_widget!(self, "scope-disclosure-preview", preview);
                if preview.clicked() {
                    self.disclosure.prepared = Some(ids.clone());
                    self.apply_disclosure(target, ScopedDisclosureAction::Preview([first.clone(), second.clone()]));
                }
                if self.disclosure.prepared.as_ref() == Some(&ids)
                    && let Some(captured) = view.scoped_disclosure.as_ref().filter(|state|
                        state.context == subject.0 && state.generation == subject.1).and_then(|state| state.preview.as_ref())
                {
                    ui.small(format!("{} · {}", safe(&first.label), fingerprint(&captured.disclosed[0])));
                    ui.small(format!("{} · {}", safe(&second.label), fingerprint(&captured.disclosed[1])));
                    ui.small(format!("Отпечаток получателя {}", fingerprint(&captured.recipient)));
                    let send = ui.add_enabled(enabled, egui::Button::new("Раскрыть связь"));
                    qualify_widget!(self, "scope-disclosure-send", send);
                    if send.clicked() {
                        self.apply_disclosure(target, ScopedDisclosureAction::Send { choices: [first, second], capture: captured.clone() });
                    }
                }
            }
            if let Some(state) = view.scoped_disclosure.as_ref().filter(|state|
                state.context == subject.0 && state.generation == subject.1)
            {
                if let Some(sent) = &state.sent {
                    let status = ui.small(if sent.confirmed {
                        "Собеседник подтвердил связь"
                    } else if sent.expired {
                        "Срок предложения истёк"
                    } else {
                        "Ожидается подтверждение собеседника"
                    });
                    if sent.confirmed {
                        qualify_widget!(self, "scope-disclosure-sent-confirmed", status);
                    }
                }
                if let Some(received) = &state.received {
                    ui.label("Собеседник предложил связать эти удостоверения");
                    for pin in &received.identities { ui.small(fingerprint(pin)); }
                    if received.confirmed {
                        let status = ui.small("Вы подтвердили связь");
                        qualify_widget!(self, "scope-disclosure-received-confirmed", status);
                    } else if received.expired {
                        ui.small("Срок предложения истёк");
                    } else {
                        let confirm = ui.add_enabled(enabled, egui::Button::new("Подтвердить раскрытую связь"));
                        qualify_widget!(self, "scope-disclosure-confirm", confirm);
                        if confirm.clicked() {
                            self.apply_disclosure(target, ScopedDisclosureAction::Confirm(received.id.clone()));
                        }
                    }
                }
            }
            let now = std::time::Instant::now();
            if enabled && self.disclosure.pending.is_none()
                && self.disclosure.refresh_after.is_none_or(|deadline| now >= deadline)
            {
                self.apply_disclosure(target, ScopedDisclosureAction::Refresh);
            }
        });
    }

    fn apply_disclosure(&mut self, target: &PresentedTarget, action: ScopedDisclosureAction) {
        if let Some(handle) = &self.handle && self.disclosure.pending.is_none() {
            self.disclosure.refresh_after = Some(std::time::Instant::now() + Duration::from_secs(3));
            match handle.disclose_identity(target, action) {
                Ok(id) => self.disclosure.pending = Some(id),
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
    }
}
