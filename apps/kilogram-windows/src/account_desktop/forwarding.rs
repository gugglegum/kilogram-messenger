use super::*;
use kilogram_cli::peer_app::{
    ForwardAction, ForwardSelection, ForwardSource, ForwardState, ForwardStatus, ReadingTarget,
};
use kilogram_protocol::replies_v1::Version;
use std::time::Instant;

#[derive(Default)]
pub(super) struct ForwardUi {
    open: bool,
    origin: Option<(u64, ForwardSource)>,
    request: Option<u64>,
    status: Option<ForwardStatus>,
    problem: Option<String>,
    return_focus: Option<egui::Id>,
    refresh_after: Option<Instant>,
}

impl ForwardUi {
    pub(super) fn open(&self) -> bool {
        self.open
    }

    #[cfg(debug_assertions)]
    pub(super) fn qualification_view(&self) -> serde_json::Value {
        let status = self.status.as_ref().map(|status| serde_json::json!({
            "state": match status.state {
                ForwardState::Empty => "empty",
                ForwardState::Preparing => "preparing",
                ForwardState::Prepared => "prepared",
                ForwardState::Expired => "expired",
                ForwardState::Accepted => "accepted",
                ForwardState::Retiring => "retiring",
                ForwardState::Failed => "failed",
            },
            "revision":status.revision, "request":status.request, "event":status.event,
            "source":status.source, "target":status.target, "delivered":status.delivered,
            "cleanup_failed":status.cleanup_failed, "destination_changed":status.destination_changed,
        }));
        serde_json::json!({"open":self.open,"pending":self.request.is_some(),"status":status,"problem":self.problem})
    }

    fn submit(&mut self, handle: &AppHandle, action: ForwardAction) {
        if self.request.is_none() {
            match handle.forward_submit(action) {
                Ok(serial) => self.request = Some(serial),
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
    }
}

fn id(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut result = [0; 32];
    for (index, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(result)
}

fn title(view: &AccountView, groups: Option<&GroupsView>, target: ReadingTarget) -> Option<String> {
    match target {
        ReadingTarget::Direct(_) => view
            .contacts
            .iter()
            .enumerate()
            .find_map(|(card, contact)| {
                contact
                    .conversations
                    .iter()
                    .enumerate()
                    .find(|(_, convo)| convo.choice.reading_target() == target)
                    .map(|(index, convo)| {
                        let scope = if convo.previous {
                            "Прежняя"
                        } else if convo.scoped {
                            "Контекстная"
                        } else {
                            "Личная"
                        };
                        let duplicate = view
                            .contacts
                            .iter()
                            .filter(|other| other.label == contact.label)
                            .count()
                            > 1;
                        let label =
                            format!("{scope} · {} · переписка {}", contact.label, index + 1);
                        if duplicate {
                            format!("{label} · карточка {}", card + 1)
                        } else {
                            label
                        }
                    })
            }),
        ReadingTarget::Room(room) => {
            let rooms = &groups?.groups;
            rooms
                .iter()
                .enumerate()
                .find(|(_, card)| id(&card.id) == Some(room))
                .map(|(index, card)| {
                    let label = format!(
                        "{} · {}",
                        if card.channel_audience.is_some() {
                            "Канал"
                        } else {
                            "Группа"
                        },
                        card.title
                    );
                    let duplicate = rooms
                        .iter()
                        .filter(|other| {
                            other.title == card.title
                                && other.channel_audience.is_some()
                                    == card.channel_audience.is_some()
                        })
                        .count()
                        > 1;
                    if duplicate {
                        format!("{label} · запись {}", index + 1)
                    } else {
                        label
                    }
                })
        }
    }
}

fn choices(view: &AccountView, groups: Option<&GroupsView>) -> Vec<(ReadingTarget, String)> {
    let direct = view
        .contacts
        .iter()
        .flat_map(|contact| &contact.conversations)
        .filter(|convo| convo.queue_ready && convo.permission_is_current() && !convo.previous)
        .map(|convo| convo.choice.reading_target());
    let rooms = groups
        .into_iter()
        .flat_map(|view| &view.groups)
        .filter(|card| {
            card.phase == GroupPhase::Active && (card.channel_audience.is_none() || card.is_creator)
        })
        .filter_map(|card| Some(ReadingTarget::Room(id(&card.id)?)));
    direct
        .chain(rooms)
        .filter_map(|target| Some((target, title(view, groups, target)?)))
        .collect()
}

pub(super) fn text_selection(version: Option<&MessageVersion>) -> Option<ForwardSelection> {
    match version {
        Some(version) if version.retracted || version.conflict => None,
        Some(version) if version.version != 0 => Some(ForwardSelection::Current(Version::Edit(
            id(&version.event)?,
        ))),
        _ => Some(ForwardSelection::Current(Version::OriginalText)),
    }
}

pub(super) fn history_selection(version: &MessageVersion) -> Option<ForwardSelection> {
    if version.retracted
        || version.history_disposition != kilogram_cli::peer_app::HistoryDisposition::Applied
    {
        return None;
    }
    Some(ForwardSelection::Retained(if version.version == 0 {
        Version::OriginalText
    } else {
        Version::Edit(id(&version.event)?)
    }))
}

pub(super) fn direct_file_selection(
    status: Option<&FileStatus>,
    event: &str,
) -> Option<ForwardSelection> {
    let card = status?.records.iter().find(|card| {
        card.event.as_deref() == Some(event)
            && matches!(
                card.state.as_str(),
                "verified" | "peer-verified" | "delivered" | "in-flight"
            )
    })?;
    Some(ForwardSelection::File {
        object: id(&card.object)?,
        revision: card.revision,
    })
}

pub(super) fn room_file_selection(file: &GroupFile) -> Option<ForwardSelection> {
    if !matches!(file.status.as_str(), "local" | "verified") {
        return None;
    }
    Some(ForwardSelection::File {
        object: id(file.object.as_deref()?)?,
        revision: file.revision?,
    })
}

impl AccountDesktopApp {
    pub(super) fn forward_from(
        &mut self,
        selected: &RevisionSelection,
        event: &str,
        selection: ForwardSelection,
    ) {
        let Some(event) = id(event) else { return };
        let Ok(target) = selected.forwarding_target() else {
            return;
        };
        self.forwarding.origin = Some((
            self.navigation_epoch,
            ForwardSource {
                target,
                event,
                selection,
            },
        ));
        self.open_forwarding();
    }

    pub(super) fn open_forwarding(&mut self) {
        self.input_consumed = true;
        self.forwarding.open = true;
        self.forwarding.status = None;
        self.forwarding.problem = None;
        self.forwarding.refresh_after = None;
        if let Some(handle) = &self.handle {
            self.forwarding.submit(handle, ForwardAction::Status);
        }
    }

    pub(super) fn close_forwarding(&mut self, ctx: &egui::Context) {
        self.forwarding.open = false;
        self.forwarding.origin = None;
        self.input_consumed = true;
        if let Some(focus) = self.forwarding.return_focus.take() {
            ctx.memory_mut(|memory| memory.request_focus(focus));
        }
    }

    pub(super) fn forward_window(&mut self, ctx: &egui::Context, view: &AccountView) {
        if let (Some(handle), Some(serial)) = (&self.handle, self.forwarding.request)
            && let Some(reply) = handle.forward_result(serial)
        {
            self.forwarding.request = None;
            self.forwarding.problem = reply.problem;
            self.forwarding.status = reply.status;
            self.forwarding.refresh_after = Instant::now().checked_add(Duration::from_millis(650));
        }
        if !self.forwarding.open {
            return;
        }
        if self
            .forwarding
            .origin
            .is_some_and(|(generation, _)| generation != self.navigation_epoch)
            || self.closing
            || self.close_prompt
        {
            self.close_forwarding(ctx);
            return;
        }
        if self.forwarding.return_focus.is_none() {
            self.forwarding.return_focus = ctx.memory(|memory| memory.focused());
        }
        let catalogue = self.handle.as_ref().and_then(AppHandle::groups);
        let mut action = None;
        let mut close = false;
        let pending = self.forwarding.request.is_some();
        let view_status = self.forwarding.status.as_ref();
        let modal = egui::Modal::new(egui::Id::new("forward-dialog")).show(ctx, |ui| {
            ui.set_min_width(355.0);
            ui.set_max_width(570.0);
            ui.heading("Переслать сообщение");
            if let Some(problem) = &self.forwarding.problem {
                ui.label(safe(problem));
            }
            if pending {
                ui.spinner();
            }
            if let Some(slot) = view_status {
                ui.push_id(slot.revision, |ui| {
                    match slot.state {
                        ForwardState::Empty => {
                            if let Some((_, source)) = self.forwarding.origin {
                                ui.label("Выберите переписку");
                                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                                    for (target, label) in choices(view, catalogue.as_ref()) {
                                        let choose = ui.push_id(format!("{target:?}"), |ui| ui.add_enabled(!pending, egui::Button::new(safe(&label)))).inner;
                                        qualify_widget!(self, format!("forward-choice:{label}"), choose);
                                        if choose.clicked() {
                                            action = Some(ForwardAction::Prepare { revision: slot.revision, source, to: target });
                                        }
                                    }
                                });
                            } else {
                                ui.label("Нет подготовленной пересылки");
                            }
                        }
                        ForwardState::Preparing | ForwardState::Prepared | ForwardState::Expired => {
                            let destination = slot.target.and_then(|target| title(view, catalogue.as_ref(), target));
                            if let Some(destination) = &destination {
                                ui.strong(format!("Кому · {}", safe(destination)));
                            }
                            if let Some(members) = &slot.recipients {
                                for member in members {
                                    ui.small(safe(&groups::member_label(view, member)));
                                }
                            }
                            if let Some(source) = slot.source {
                                if let Some(source_title) = title(view, catalogue.as_ref(), source.target) {
                                    ui.small(format!("Из переписки · {}", safe(&source_title)));
                                }
                                ui.small(match source.selection {
                                    ForwardSelection::Retained(Version::OriginalText) => "Исходная версия из истории",
                                    ForwardSelection::Retained(_) => "Выбранная редакция из истории",
                                    ForwardSelection::Current(Version::Edit(_)) => "Текущая редакция",
                                    ForwardSelection::Current(_) => "Показанное сообщение",
                                    ForwardSelection::File { .. } => "Проверенная локальная копия",
                                });
                            }
                            if let Some(version) = slot.preview_version.filter(|version| *version != 0) {
                                ui.small(format!("Версия {version}"));
                            }
                            if let Some(content) = &slot.content {
                                if let Some(text) = &content.text {
                                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                                        let preview = history_message(ui, text);
                                        qualify_widget!(self, "forward-preview", preview);
                                    });
                                    ui.small(if slot.reply {
                                        "Будет отправлен только текст ответа."
                                    } else {
                                        "Будет отправлен только показанный текст."
                                    });
                                }
                                if let Some((name, size)) = content.name.as_ref().zip(content.size) {
                                    let preview = ui.label(format!("{} · {}", safe(name), files::size_label(size)));
                                    qualify_widget!(self, "forward-preview", preview);
                                    ui.small("Будет отправлена новая копия файла.");
                                }
                            }
                            if slot.destination_changed {
                                ui.label("Состав изменился. Отмените подготовку и выберите получателей заново.");
                            } else if slot.state == ForwardState::Expired {
                                ui.label("Предпросмотр истёк. Подготовьте пересылку заново.");
                            } else if slot.state == ForwardState::Preparing {
                                ui.label("Проверяю и подготавливаю файл…");
                            }
                            if let Some(capture) = &slot.capture {
                                let button = ui.push_id(capture, |ui| ui.add_enabled(
                                    !pending && destination.is_some() && !slot.destination_changed && slot.state == ForwardState::Prepared,
                                    egui::Button::new("Отправить новое сообщение"),
                                )).inner;
                                qualify_widget!(self, "forward-send", button);
                                if button.clicked() {
                                    action = Some(ForwardAction::Send { revision: slot.revision, capture: capture.clone() });
                                }
                                let cancel = ui.add_enabled(!pending, egui::Button::new("Отменить подготовку"));
                                qualify_widget!(self, "forward-cancel", cancel);
                                if cancel.clicked() {
                                    action = Some(ForwardAction::Cancel { revision: slot.revision, capture: Some(capture.clone()) });
                                    self.forwarding.origin = None;
                                }
                            }
                        }
                        ForwardState::Accepted | ForwardState::Failed => {
                            if slot.state == ForwardState::Accepted {
                                let status = ui.label(if slot.delivered { "Доставлено" } else { "Принято на этом устройстве. Доставка проверяется." });
                                qualify_widget!(self, "forward-accepted", status);
                            } else if let Some(error) = &slot.preparation_error {
                                ui.label(safe(error));
                            }
                            let done = ui.add_enabled(!pending && slot.capture.is_some(), egui::Button::new("Готово"));
                            qualify_widget!(self, "forward-dismiss", done);
                            if done.clicked() && let Some(capture) = &slot.capture {
                                action = Some(ForwardAction::Dismiss { revision: slot.revision, capture: capture.clone() });
                                self.forwarding.origin = None;
                                close = true;
                            }
                        }
                        ForwardState::Retiring => {
                            if slot.cleanup_failed {
                                ui.label("Не удалось удалить подготовленную копию.");
                                let retry = ui.add_enabled(!pending, egui::Button::new("Повторить очистку"));
                                qualify_widget!(self, "forward-retry-cleanup", retry);
                                if retry.clicked() {
                                    action = Some(ForwardAction::Cancel { revision: slot.revision, capture: None });
                                }
                            } else {
                                ui.label("Удаляю подготовленную копию…");
                                if ui.add_enabled(!pending, egui::Button::new("Завершить очистку")).clicked() {
                                    action = Some(ForwardAction::Cancel { revision: slot.revision, capture: None });
                                }
                            }
                        }
                    }
                });
            } else if !pending {
                ui.label("Состояние пересылки неизвестно.");
                if ui.button("Проверить состояние").clicked() {
                    action = Some(ForwardAction::Status);
                }
            }
            let back = ui.button("Назад");
            qualify_widget!(self, "forward-back", back);
            close |= back.clicked();
        });
        if !pending
            && action.is_none()
            && self.forwarding.problem.is_none()
            && view_status.is_some_and(|status| {
                matches!(
                    status.state,
                    ForwardState::Preparing | ForwardState::Prepared | ForwardState::Retiring
                ) || (status.state == ForwardState::Accepted && !status.delivered)
            })
        {
            let at = self.forwarding.refresh_after.unwrap_or_else(Instant::now);
            if let Some(wait) = at.checked_duration_since(Instant::now()) {
                ctx.request_repaint_after(wait);
            } else {
                action = Some(ForwardAction::Status);
            }
        }
        if let (Some(handle), Some(action)) = (&self.handle, action) {
            self.forwarding.submit(handle, action);
        }
        if close || modal.should_close() {
            self.close_forwarding(ctx);
        }
    }
}
