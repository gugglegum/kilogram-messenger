use super::*;

pub(super) enum Picker {
    Import(PresentedTarget),
    Export(PresentedTarget, HistoryRow),
    GroupImport(PresentedGroup),
    GroupExport(PresentedGroup, String, GroupFile),
}

pub(super) struct ExportSelection {
    id: String,
    target: PresentedTarget,
    row: HistoryRow,
    path: PathBuf,
}

impl ExportSelection {
    pub fn matches(&self, target: &PresentedTarget) -> bool {
        self.target.key() == target.key() && self.target.generation() == target.generation()
    }
}

pub(super) fn size_label(size: u64) -> String {
    if size < 1024 {
        format!("{size} Б")
    } else if size < 1024 * 1024 {
        format!("{:.1} КиБ", size as f64 / 1024.0)
    } else {
        format!("{:.1} МиБ", size as f64 / (1024.0 * 1024.0))
    }
}

pub(super) fn copy_removal(ui: &mut egui::Ui, card: &FileCard) -> egui::Response {
    let label = match card.state.as_str() {
        "preparing" => "Отменить подготовку",
        "paused" | "unavailable" | "storage-error" | "storage-cleanup" | "storage-integrity" => {
            "Удалить неполную копию"
        }
        "retiring" => "Завершить удаление",
        _ => "Удалить локальную копию",
    };
    ui.button(label)
}

pub(super) fn export_observation(state: &str) -> Option<&'static str> {
    Some(match state {
        "content-present" => "Файл содержит проверенные данные",
        "destination-missing" => "Выбранный файл отсутствует",
        "content-different" => "Содержимое выбранного файла отличается",
        "temporary-only" => "Остался временный файл. Конечный файл отсутствует",
        "both-paths" => "Найдены конечный и временный файлы. Результат сохранения неизвестен",
        "check-unavailable" => "Не удалось проверить сохранение",
        _ => return None,
    })
}

impl AccountDesktopApp {
    pub(super) fn attachment_button(
        &mut self,
        ui: &mut egui::Ui,
        target: Option<&PresentedTarget>,
        status: Option<&FileStatus>,
        enabled: bool,
    ) {
        let Some((target, status)) = target.zip(status) else {
            return;
        };
        let attach = ui.add_enabled(
            enabled && status.supported,
            egui::Button::new("Прикрепить файл"),
        );
        qualify_widget!(self, "file-attach", attach);
        if attach.clicked() {
            self.input_consumed = true;
            self.file_picker = Some(Picker::Import(target.clone()));
        }
        if !status.supported && attach.hovered() {
            attach.on_hover_text("Собеседник ещё не подтвердил поддержку файлов");
        }
    }

    pub(super) fn file_activity(
        &mut self,
        ui: &mut egui::Ui,
        target: &PresentedTarget,
        status: &FileStatus,
        enabled: bool,
    ) {
        for card in status.records.iter().filter(|card| card.event.is_none()) {
            ui.horizontal_wrapped(|ui| {
                if let Some(name) = &card.name {
                    ui.label(safe(name));
                    ui.small(size_label(card.size));
                }
                match card.state.as_str() {
                    "ready" => {
                        let send = ui.add_enabled(
                            enabled && status.supported,
                            egui::Button::new("Отправить файл"),
                        );
                        qualify_widget!(self, "file-send", send);
                        if send.clicked()
                            && let Some(handle) = &self.handle
                        {
                            self.input_consumed = true;
                            if let Err(error) = handle.send_file(target, card) {
                                self.problem = Some(error.to_string());
                            }
                        }
                    }
                    "preparing" => {
                        ui.small("Подготавливаю защищённую копию…");
                    }
                    "queued" => {
                        ui.small("Файл в очереди на этом устройстве");
                    }
                    "interrupted" => {
                        ui.small("Подготовка прервана. Выберите файл снова.");
                    }
                    "failed" => {
                        ui.small("Подготовить копию не удалось");
                    }
                    _ => (),
                }
                if matches!(
                    card.state.as_str(),
                    "preparing" | "ready" | "interrupted" | "failed" | "retiring"
                ) {
                    let remove = copy_removal(ui, card);
                    qualify_widget!(self, &format!("file-remove:{}", card.object), remove);
                    if remove.clicked()
                        && let Some(handle) = &self.handle
                        && let Err(error) = handle.retire_file(target, card)
                    {
                        self.problem = Some(error.to_string());
                    }
                }
            });
        }
        let message = match status.action.as_deref() {
            Some("saved") => Some("Файл сохранён"),
            Some("writing") => Some("Записываю файл…"),
            Some("cancelling") => Some("Отменяю сохранение…"),
            Some("checking-export") => Some("Проверяю содержимое файла…"),
            Some("cancelled") => Some("Сохранение отменено"),
            Some("removed") => Some("Локальная копия удалена"),
            Some("read-in-progress") => Some("Файл ещё читается. Повторите удаление после передачи"),
            Some("remove-cleanup") => Some("Удаление не завершилось. Повторите очистку локальной копии"),
            Some("unknown") => Some("Результат действия с файлом пока не подтверждён"),
            Some("cleanup") => Some("Сохранение прервано. Временный файл может остаться."),
            Some("failed" | "absent" | "changed") => Some("Действие с файлом не выполнено"),
            _ => None,
        };
        if let Some(message) = message {
            let label = ui.small(message);
            qualify_widget!(self, "file-status", label);
        }
        if !status.exports.is_empty() {
            ui.push_id((target.key(), "export-review"), |ui| {
                    for export in &status.exports {
                        let title = if export.orphaned {
                            "Сохранение прежней удалённой копии"
                        } else if export.state == "unknown" {
                            "Результат сохранения неизвестен"
                        } else if export.can_check {
                            "Проверка сохранения"
                        } else {
                            "Проверьте временный файл"
                        };
                        ui.push_id(&export.id, |ui| {
                            let review = egui::CollapsingHeader::new(title)
                                .id_salt("recorded-export")
                                .show(ui, |ui| {
                                if export.orphaned && export.state == "unknown" {
                                    ui.small("Результат сохранения неизвестен");
                                }
                                ui.label(format!("Проверьте файл {}", safe(&export.destination)));
                                if let Some(message) = export_observation(&export.state) {
                                    let label = ui.small(message);
                                    qualify_widget!(self, &format!("file-export-observation:{}", export.id), label);
                                }
                                if export.can_check {
                                    let check = ui.add_enabled(enabled, egui::Button::new("Проверить содержимое"));
                                    qualify_widget!(self, &format!("file-check-export:{}", export.id), check);
                                    if check.clicked() && let Some(handle) = &self.handle
                                        && let Err(error) = handle.check_file_export(target, &export.id, false)
                                    {
                                        self.problem = Some(error.to_string());
                                    }
                                }
                                if export.can_discard {
                                    let discard = ui.add_enabled(enabled, egui::Button::new("Удалить только временный файл"));
                                    qualify_widget!(self, &format!("file-discard-export-temp:{}", export.id), discard);
                                    if discard.clicked() && let Some(handle) = &self.handle
                                        && let Err(error) = handle.check_file_export(target, &export.id, true)
                                    {
                                        self.problem = Some(error.to_string());
                                    }
                                }
                                if export.cleanup {
                                    if let Some(name) = &export.temporary_name {
                                        ui.label(format!(
                                            "В той же папке может остаться временный файл {}",
                                            safe(name)
                                        ));
                                    } else {
                                        ui.label(
                                            "В папке назначения может остаться временный файл",
                                        );
                                    }
                                    if let Some(code) = export.os_error {
                                        ui.small(format!("Код ошибки удаления {code}"));
                                    }
                                }
                                let checked = ui.add_enabled(enabled, egui::Button::new(
                                    if export.state == "content-present" { "Закрыть" } else { "Оставить файлы и закрыть запись" },
                                ));
                                qualify_widget!(
                                    self,
                                    &format!("file-resolve-export:{}", export.id),
                                    checked
                                );
                                if checked.clicked()
                                    && let Some(handle) = &self.handle
                                    && let Err(error) =
                                        handle.resolve_file_export(target, &export.id)
                                {
                                    self.problem = Some(error.to_string());
                                }
                            });
                            qualify_widget!(self, &format!("file-export-review:{}", export.id), review.header_response);
                        });
                    }
                });
        }
        if status.action.as_deref() == Some("writing")
            && let Some(id) = &status.action_id
            && let Some(handle) = &self.handle
        {
            let cancel = ui.button("Отменить сохранение");
            qualify_widget!(self, "file-cancel-save", cancel);
            if cancel.clicked()
                && let Err(error) = handle.cancel_file_export(target, id)
            {
                self.problem = Some(error.to_string());
            }
        }
        if status.action.as_deref() == Some("conflict") {
            if let Some(export) = &self.file_export
                && status.action_id.as_ref() == Some(&export.id)
            {
                let filename = export
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                ui.label(format!(
                    "Файл «{}» уже существует. Заменить его?",
                    safe(filename)
                ));
                let (replace, cancel) = ui
                    .horizontal(|ui| {
                        let replace = ui.add_enabled(enabled, egui::Button::new("Заменить файл"));
                        qualify_widget!(self, "file-replace", replace);
                        let cancel = ui.button("Не заменять");
                        qualify_widget!(self, "file-keep", cancel);
                        (replace.clicked(), cancel.clicked())
                    })
                    .inner;
                if replace && let Some(handle) = &self.handle {
                    if let Err(error) =
                        handle.export_file(&export.target, &export.row, export.path.clone(), Some(export.id.clone()))
                    {
                        self.problem = Some(error.to_string());
                    }
                }
                if cancel && let Some(handle) = &self.handle
                    && let Err(error) = handle.decline_file_replace(target, &export.id)
                {
                    self.problem = Some(error.to_string());
                }
                if replace || cancel {
                    self.file_export = None;
                }
            }
        } else if matches!(
            status.action.as_deref(),
            Some("saved" | "cancelled" | "unknown" | "failed" | "cleanup")
        ) {
            self.file_export = None;
        }
    }

    pub(super) fn run_file_picker(&mut self, frame: &eframe::Frame) {
        let Some(picker) = self.file_picker.take() else {
            return;
        };
        let Some(handle) = &self.handle else { return };
        let name = match &picker {
            Picker::Import(_) | Picker::GroupImport(_) => None,
            Picker::Export(_, row) => row.attachment.as_ref().map(|file| file.name.as_str()),
            Picker::GroupExport(_, _, file) => Some(file.name.as_str()),
        };
        #[cfg(debug_assertions)]
        let fixture = self
            .qualification
            .as_mut()
            .map(|qualification| qualification.choose_file(name.is_some()));
        #[cfg(not(debug_assertions))]
        let fixture: Option<Option<PathBuf>> = None;
        let path = fixture.unwrap_or_else(|| native_file_picker(frame, name));
        let Some(path) = path else { return };
        match picker {
            Picker::Import(target) => {
                if let Err(error) = handle.attach_file(&target, path) {
                    self.problem = Some(error.to_string());
                }
            }
            Picker::Export(target, row) => {
                match handle.export_file(&target, &row, path.clone(), None) {
                    Ok(id) => {
                        self.file_export = Some(ExportSelection {
                            id,
                            target,
                            row,
                            path,
                        })
                    }
                    Err(error) => self.problem = Some(error.to_string()),
                }
            }
            Picker::GroupImport(shown) => {
                if let Err(error) = handle.group_action(&shown, GroupAction::File(GroupFileAction::Import(path))) {
                    self.problem = Some(error.to_string());
                }
            }
            Picker::GroupExport(shown, event, file) => {
                self.start_group_save(&shown, &event, &file, path);
            }
        }
    }
}

#[cfg(windows)]
fn native_file_picker(frame: &eframe::Frame, name: Option<&str>) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_parent(frame);
    if let Some(name) = name {
        dialog
            .set_title("Сохранить как")
            .set_file_name(name)
            .save_file()
    } else {
        dialog.set_title("Прикрепить файл").pick_file()
    }
}

#[cfg(not(windows))]
fn native_file_picker(_: &eframe::Frame, _: Option<&str>) -> Option<PathBuf> {
    None
}
