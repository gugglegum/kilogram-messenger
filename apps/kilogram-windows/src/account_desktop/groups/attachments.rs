use super::*;
use crate::account_desktop::files::{Picker, export_observation, size_label};

#[derive(Clone)]
pub(super) struct SaveSelection {
    id: String,
    group: String,
    head: [u8; 32],
    event: String,
    object: String,
    revision: u64,
    path: PathBuf,
    prompt_frame: Option<u64>,
}

impl SaveSelection {
    fn in_room(&self, group: &str, head: [u8; 32]) -> bool {
        self.group == group && self.head == head
    }

    fn matches(&self, export: &GroupExport) -> bool {
        self.id == export.id && self.path.as_path() == std::path::Path::new(&export.destination)
    }

    pub(super) fn prompt_visible(&self, frame: u64) -> bool {
        self.prompt_frame.is_some_and(|shown| shown == frame || shown.checked_add(1) == Some(frame))
    }
}

impl GroupUi {
    pub(super) fn reconcile_export(&mut self, group: &str, head: [u8; 32], exports: &[GroupExport]) {
        let Some(save) = self.export.as_mut().filter(|save| save.in_room(group, head)) else {
            return;
        };
        // A missing or unrelated row may be an earlier catalogue snapshot.
        // Only a terminal result for this consent can discard the selection.
        match exports.iter().find(|row| save.matches(row)).and_then(|row| row.result.as_str()) {
            Some("Saved" | "Refused" | "Cancelled") => self.export = None,
            Some("Conflict") => {}
            _ => save.prompt_frame = None,
        }
    }

    fn dismiss_export(&mut self, group: &str, head: [u8; 32], id: &str, enqueued: bool) {
        if enqueued && self.export.as_ref().is_some_and(|save| save.in_room(group, head) && save.id == id) {
            self.export = None;
        }
    }
}

fn request(original: Option<&str>) -> anyhow::Result<[u8; 16]> {
    if let Some(id) = original {
        let bytes = kilogram_first_dialog::artifact::unhex(id, 16)?;
        return bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("Идентификатор отправки изменился"));
    }
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|_| anyhow::anyhow!("Идентификатор отправки недоступен"))?;
    Ok(id)
}

impl AccountDesktopApp {
    pub(in crate::account_desktop) fn start_group_save(
        &mut self,
        shown: &PresentedGroup,
        event: &str,
        file: &GroupFile,
        path: PathBuf,
    ) {
        let Some((object, revision)) = file.object.as_ref().zip(file.revision) else {
            return;
        };
        let result = (|| -> anyhow::Result<String> {
            let id = kilogram_first_dialog::artifact::id()?;
            let handle = self
                .handle
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Аккаунт закрыт"))?;
            handle.group_action(
                shown,
                GroupAction::File(GroupFileAction::Export {
                    event: event.into(),
                    object: object.clone(),
                    revision,
                    id: id.clone(),
                    path: path.clone(),
                    conflict: None,
                }),
            )?;
            Ok(id)
        })();
        match result {
            Ok(id) => {
                self.groups.export = Some(SaveSelection {
                    id,
                    group: shown.card.id.clone(),
                    head: shown.card.head.id,
                    event: event.into(),
                    object: object.clone(),
                    revision,
                    path,
                    prompt_frame: None,
                })
            }
            Err(error) => self.problem = Some(error.to_string()),
        }
    }

    pub(in crate::account_desktop) fn group_file_row(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        event: &str,
        file: &GroupFile,
        enabled: bool,
        reading_point: Option<ReadingPoint>,
    ) {
        let label = ui.label(format!("{} · {}", safe(&file.name), size_label(file.size)));
        let label = self.search.highlight(ui, label, reading_point);
        self.reading.visible(ui, &label, reading_point);
        qualify_widget!(self, format!("group-file:{event}"), label);
        #[cfg(debug_assertions)]
        if self.replies.is_open() {
            qualify_widget!(self, "reply-target", label);
        }
        let status = match file.status.as_str() {
            "downloading" => format!(
                "Скачано {} из {} · ждём автора",
                size_label(file.downloaded),
                size_label(file.size)
            ),
            "paused" => "Скачивание приостановлено".into(),
            "unavailable" => "Копия у автора недоступна".into(),
            "blocked" => "Скачивание недоступно для текущего состава".into(),
            "integrity" => "Проверка файла не прошла".into(),
            "storage" => "Ошибка чтения или записи файла".into(),
            "cleanup" => "Подтвердите повторную уборку копии".into(),
            "verified" if file.verification_reported => "Файл проверен. Подтверждение принято отправителем".into(),
            "verified" => "Файл проверен. Подтверждение ещё отправляется".into(),
            "local" => "Исходная копия на этом устройстве".into(),
            "retiring" => "Удаляю локальную копию…".into(),
            _ => String::new(),
        };
        if !status.is_empty() {
            let status = ui.small(status);
            qualify_widget!(self, format!("group-file-status:{event}"), status);
        }
        for peer in &file.verified {
            ui.small(format!(
                "{} · проверено получателем",
                member_label(view, peer)
            ));
        }
        ui.horizontal_wrapped(|ui| {
            if file.can_download
                && matches!(
                    file.status.as_str(),
                    "available" | "paused" | "downloading" | "unavailable" | "storage"
                )
            {
                let paused = file.status == "downloading";
                let label = if paused {
                    "Пауза"
                } else if file.object.is_some() {
                    "Продолжить"
                } else {
                    "Скачать"
                };
                let download = ui.add_enabled(enabled, egui::Button::new(label));
                qualify_widget!(self, format!("group-download:{event}"), download);
                if download.clicked() {
                    self.submit_group(
                        shown,
                        GroupAction::File(GroupFileAction::Download {
                            event: event.into(),
                            revision: file.revision,
                            paused,
                        }),
                    );
                }
            }
            if matches!(file.status.as_str(), "local" | "verified") {
                let save = ui.add_enabled(enabled, egui::Button::new("Сохранить как…"));
                qualify_widget!(self, format!("group-save:{event}"), save);
                if save.clicked()
                    && let Some(target) = self.groups.gesture.clone()
                    && target.card.id == shown.card.id
                    && target.card.head == shown.card.head
                {
                    self.file_picker =
                        Some(Picker::GroupExport(target, event.into(), file.clone()));
                }
                if let Some((object, revision)) = file.object.as_ref().zip(file.revision) {
                    self.group_forward_menu(ui, view, shown, object, revision, enabled, file.status == "verified");
                }
            }
            if let Some((object, revision)) = file.object.as_ref().zip(file.revision) {
                let remove = ui.add_enabled(enabled, egui::Button::new("Удалить локальную копию"));
                qualify_widget!(self, format!("group-file-remove:{event}"), remove);
                if remove.clicked() {
                    self.submit_group(
                        shown,
                        GroupAction::File(GroupFileAction::Retire {
                            object: object.clone(),
                            revision,
                        }),
                    );
                }
            }
        });
        if let Some(selection) = self.groups.export.clone().filter(|save| {
            save.in_room(&shown.card.id, shown.card.head.id) && save.event == event
        }) && let Some(export) = shown.card.exports.iter().find(|row| selection.matches(row))
            && export.result == "Conflict"
        {
            ui.small(format!(
                "Файл уже существует. Заменить {}?",
                safe(&export.destination)
            ));
            let exact = file.revision == selection.revision.checked_add(1)
                && file.object.as_ref() == Some(&selection.object);
            let (replace, keep) = ui.push_id((
                "group-export-consent", &selection.group, selection.head, &selection.event,
                &selection.object, &selection.id, selection.revision, &selection.path,
            ), |ui| (
                ui.add_enabled(enabled && exact, egui::Button::new("Заменить файл")),
                ui.add_enabled(enabled, egui::Button::new("Сохранить прежний файл")),
            )).inner;
            qualify_widget!(self, format!("group-replace:{event}"), replace);
            qualify_widget!(self, format!("group-keep:{event}"), keep);
            if (ui.is_rect_visible(replace.rect) || ui.is_rect_visible(keep.rect))
                && let Some(save) = self.groups.export.as_mut()
            {
                save.prompt_frame = Some(self.frame);
            }
            if replace.clicked() {
                match kilogram_first_dialog::artifact::id() {
                    Ok(id) => {
                        let revision = file.revision.unwrap_or(selection.revision);
                        if self.enqueue_group(
                            shown,
                            GroupAction::File(GroupFileAction::Export {
                                event: event.into(),
                                object: selection.object.clone(),
                                revision,
                                id: id.clone(),
                                path: selection.path.clone(),
                                conflict: Some(selection.id.clone()),
                            }),
                        ) {
                            self.groups.export = Some(SaveSelection {
                                id,
                                revision,
                                prompt_frame: None,
                                ..selection
                            });
                        }
                    }
                    Err(error) => self.problem = Some(error.to_string()),
                }
            } else if keep.clicked() {
                let accepted = self.enqueue_group(
                    shown,
                    GroupAction::File(GroupFileAction::ExportAcknowledge {
                        id: selection.id.clone(),
                        manual: false,
                    }),
                );
                self.groups.dismiss_export(&shown.card.id, shown.card.head.id, &selection.id, accepted);
            }
        }
    }

    pub(super) fn group_attachment_button(
        &mut self,
        ui: &mut egui::Ui,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        if shown.card.phase == GroupPhase::Active {
            let import = ui.add_enabled(
                enabled && shown.card.files_ready,
                egui::Button::new("Прикрепить файл"),
            );
            qualify_widget!(self, "group-attachment", import);
            if import.clicked()
                && let Some(target) = self.groups.gesture.clone()
                && target.card.id == shown.card.id
                && target.card.head == shown.card.head
            {
                self.file_picker = Some(Picker::GroupImport(target));
            } else if !shown.card.files_ready {
                import.on_hover_text(
                    "Проверьте поддержку групповых файлов и разрешения всех участников",
                );
            }
        }
    }

    pub(in crate::account_desktop) fn group_file_operations(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) {
        for copy in &shown.card.imports {
            ui.group(|ui| {
                ui.small(format!(
                    "{} · {}",
                    safe(copy.name.as_deref().unwrap_or("Файл")),
                    size_label(copy.size)
                ));
                if copy.status == "ready" {
                    for member in shown.card.members.iter().filter(|leaf| !leaf.local) {
                        ui.small(format!("Кому: {}", member_label(view, &member.peer)));
                    }
                    let send = ui.add_enabled(
                        enabled && shown.card.files_ready,
                        egui::Button::new(if copy.original.is_some() {
                            "Повторить исходную отправку"
                        } else if shown.card.channel_audience.is_some() {
                            "Опубликовать файл"
                        } else {
                            "Отправить файл"
                        }),
                    );
                    qualify_widget!(self, format!("group-file-send:{}", copy.object), send);
                    if send.clicked() {
                        match request(copy.original.as_deref()) {
                            Ok(request) => self.submit_group(
                                shown,
                                GroupAction::File(GroupFileAction::Send {
                                    object: copy.object.clone(),
                                    revision: copy.revision,
                                    request,
                                    origin: copy.origin,
                                }),
                            ),
                            Err(error) => self.problem = Some(error.to_string()),
                        }
                    }
                } else if copy.status == "stale" {
                    ui.small("Состав изменился");
                    self.group_forward_menu(ui, view, shown, &copy.object, copy.revision, enabled, false);
                } else {
                    ui.small(match copy.status.as_str() {
                        "stale" => "Состав изменился. Подготовьте файл для текущих участников",
                        "interrupted" => "Подготовка прервана",
                        "cleanup" => "Папка копии ещё не удалена",
                        "retiring" => "Удаляю локальную копию…",
                        _ => "Подготавливаю файл…",
                    });
                }
                if let Some(original) = &copy.original {
                    let check = ui
                        .add_enabled(enabled, egui::Button::new("Проверить отправку"))
                        .clicked();
                    let cancel = ui
                        .add_enabled(enabled, egui::Button::new("Оставить копию без отправки"))
                        .clicked();
                    if check || cancel {
                        match request(Some(original)) {
                            Ok(request) => self.submit_group(
                                shown,
                                GroupAction::File(GroupFileAction::Reconcile {
                                    object: copy.object.clone(),
                                    revision: copy.revision,
                                    request,
                                    origin: copy.origin,
                                    cancel,
                                }),
                            ),
                            Err(error) => self.problem = Some(error.to_string()),
                        }
                    }
                }
                if copy.original.is_none() && ui.button("Удалить подготовленную копию").clicked()
                {
                    self.submit_group(
                        shown,
                        GroupAction::File(GroupFileAction::Retire {
                            object: copy.object.clone(),
                            revision: copy.revision,
                        }),
                    );
                }
            });
        }
        if let Some(notice) = shown.card.file_import_notice.as_deref() {
            let label = ui.small(if notice == "cancelled" {
                "Подготовка отменена"
            } else {
                "Не удалось подготовить файл. Проверьте его доступность и размер до 128 МиБ"
            });
            qualify_widget!(self, "group-import-notice", label);
        }
        for export in &shown.card.exports {
            if export.result == "Conflict"
                && self
                    .groups
                    .export
                    .as_ref()
                    .is_some_and(|save| save.in_room(&shown.card.id, shown.card.head.id)
                        && save.matches(export) && save.prompt_visible(self.frame))
            {
                continue;
            }
            let (status, manual) = export_observation(&export.state)
                .map_or_else(|| match export.result.as_str() {
                Some("Pending") => ("Сохраняю файл…", false),
                Some("Saved") => ("Файл сохранён", false),
                Some("Conflict") => ("Существующий файл сохранён", false),
                Some("Unknown") | None => {
                    ("Проверьте файл и временную копию в папке назначения", true)
                }
                _ => ("Сохранение прервано", false),
            }, |status| (status, true));
            ui.push_id(("room-export", &shown.card.id, shown.card.head.id, &export.id), |ui| ui.horizontal_wrapped(|ui| {
                let label = ui.small(format!("{} · {status}", safe(&export.destination)));
                qualify_widget!(self, format!("group-export:{}", export.id), label);
                if let Some(name) = export
                    .result
                    .get("WithCleanup")
                    .and_then(|row| row.get("temporary_name"))
                    .and_then(|name| name.as_str())
                {
                    ui.small(safe(name));
                }
                if let Some(code) = export.os_error {
                    ui.small(format!("Код ошибки удаления {code}"));
                }
                if export.can_check {
                    let check = ui.add_enabled(enabled, egui::Button::new("Проверить содержимое"));
                    qualify_widget!(self, format!("group-check-export:{}", export.id), check);
                    if check.clicked() {
                        self.submit_group(shown, GroupAction::File(GroupFileAction::ExportCheck {
                            id: export.id.clone(), discard: false,
                        }));
                    }
                }
                if export.can_discard {
                    let discard = ui.add_enabled(enabled, egui::Button::new("Удалить только временный файл"));
                    qualify_widget!(self, format!("group-discard-export-temp:{}", export.id), discard);
                    if discard.clicked() {
                        self.submit_group(shown, GroupAction::File(GroupFileAction::ExportCheck {
                            id: export.id.clone(), discard: true,
                        }));
                    }
                }
                if export.result == "Pending" {
                    let cancel = ui.add_enabled(enabled, egui::Button::new("Отменить сохранение"));
                    qualify_widget!(self, format!("group-cancel-export:{}", export.id), cancel);
                    if cancel.clicked() {
                        self.submit_group(shown, GroupAction::File(GroupFileAction::ExportCancel { id: export.id.clone() }));
                    }
                }
                if export.result != "Pending" {
                    let close = ui.add_enabled(
                        enabled,
                        egui::Button::new(if manual && export.state != "content-present" {
                            "Оставить файлы и закрыть запись"
                        } else {
                            "Закрыть"
                        }),
                    );
                    qualify_widget!(self, format!("group-resolve-export:{}", export.id), close);
                    if close.clicked() {
                        let accepted = self.enqueue_group(
                            shown,
                            GroupAction::File(GroupFileAction::ExportAcknowledge {
                                id: export.id.clone(),
                                manual,
                            }),
                        );
                        self.groups.dismiss_export(&shown.card.id, shown.card.head.id, &export.id, accepted);
                    }
                }
            }));
        }
    }

    fn group_forward_menu(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        object: &str,
        revision: u64,
        enabled: bool,
        verified: bool,
    ) {
        let choices: Vec<_> = self
            .groups
            .projection
            .as_ref()
            .into_iter()
            .flat_map(|projection| &projection.groups)
            .filter(|card| card.files_ready)
            .map(|card| (card.id.clone(), card.head, card.title.clone()))
            .collect();
        let personal: Vec<_> = if verified && shown.card.channel_audience.is_some() && !shown.card.is_creator {
            view.contacts.iter().flat_map(|contact| {
                contact.conversations.iter().enumerate().filter_map(move |(index, context)| {
                    if !context.queue_ready || !context.permission_is_current() {
                        return None;
                    }
                    let consent = context.permission_id.clone()?;
                    let suffix = if index == 0 { "" } else { " · вторая переписка" };
                    Some((format!("Личный чат · {}{suffix}", contact.label), context.choice.clone(), consent))
                })
            }).collect()
        } else {
            Vec::new()
        };
        if enabled && (!choices.is_empty() || !personal.is_empty()) {
            let menu = ui.menu_button("Подготовить новую копию…", |ui| {
                for (id, head, title) in &choices {
                    let choice = ui.button(safe(title));
                    qualify_widget!(self, format!("group-forward-target:{id}"), choice);
                    if choice.clicked() {
                        self.submit_group(
                            shown,
                            GroupAction::File(GroupFileAction::Forward {
                                object: object.into(),
                                revision,
                                target: id.clone(),
                                head: *head,
                            }),
                        );
                        ui.close();
                    }
                }
                for (title, target, consent) in &personal {
                    let choice = ui.button(safe(title));
                    qualify_widget!(self, format!("group-forward-context:{}", target.key()), choice);
                    if choice.clicked() {
                        self.submit_group(shown, GroupAction::File(GroupFileAction::ForwardPersonal {
                            object: object.into(),
                            revision,
                            target: target.clone(),
                            consent: consent.clone(),
                        }));
                        ui.close();
                    }
                }
            });
            qualify_widget!(self, format!("group-forward:{object}"), menu.response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(id: &str, path: &str) -> SaveSelection {
        SaveSelection {
            id: id.into(),
            group: "room".into(),
            head: [3; 32],
            event: "event".into(),
            object: "object".into(),
            revision: 4,
            path: path.into(),
            prompt_frame: None,
        }
    }

    fn result(id: &str, path: &str, status: &str) -> GroupExport {
        GroupExport {
            id: id.into(),
            destination: path.into(),
            result: serde_json::json!(status),
            state: status.into(),
            can_check: status == "Unknown",
            can_discard: false,
            temporary_name: None,
            os_error: None,
        }
    }

    #[test]
    fn room_export_prompt_lifecycle_is_exact() {
        let head = [3; 32];
        let old_saved = result("old", "first.bin", "Saved");
        let conflict = result("current", "second.bin", "Conflict");
        let mut group = GroupUi { export: Some(selection("current", "second.bin")), ..Default::default() };

        group.reconcile_export("room", head, std::slice::from_ref(&old_saved));
        assert!(group.reading_uncovered(8));
        assert!(group.export.as_ref().is_some_and(|save| save.matches(&conflict)));

        group.reconcile_export("room", head, &[result("current", "second.bin", "Pending")]);
        assert!(group.reading_uncovered(9) && group.export.is_some());
        group.reconcile_export("room", head, &[result("current", "second.bin", "Unknown")]);
        assert!(group.reading_uncovered(10) && group.export.is_some());

        if let Some(save) = &mut group.export {
            save.prompt_frame = Some(11);
        }
        group.reconcile_export("room", head, &[old_saved, conflict.clone()]);
        group.dismiss_export("room", head, "old", true);
        group.dismiss_export("room", [4; 32], "current", true);
        group.dismiss_export("room", head, "current", false);
        assert!(!group.reading_uncovered(12));
        assert!(group.reading_uncovered(13));
        assert!(group.export.as_ref().is_some_and(|save| save.matches(&conflict)
            && save.event == "event" && save.object == "object" && save.revision == 4));

        group.dismiss_export("room", head, "current", true);
        assert!(group.export.is_none() && group.reading_uncovered(12));

        for state in ["Saved", "Cancelled", "Refused"] {
            group.export = Some(selection("new", "third.bin"));
            group.reconcile_export("room", head, &[result("new", "older-path.bin", state)]);
            assert!(group.export.is_some());
            group.reconcile_export("room", head, &[result("new", "third.bin", state)]);
            assert!(group.export.is_none() && group.reading_uncovered(14));
        }
        println!("ROOM_EXPORT_PROMPT exact_terminal=true late_old_retained_new=true refused_dismiss_retained=true keep_prior=true pending_unknown=true");
    }
}
