use super::*;
use kilogram_cli::peer_app::{ArchiveContent, DraftContext, SavedFileRef};

#[path = "archive/files.rs"]
mod archive_files;

#[derive(Default)]
pub(super) struct ArchiveUi {
    active: Option<ViewedArchive>,
    save: Option<archive_files::SavedArchiveFile>,
    refresh: bool,
}

struct ViewedArchive {
    request: u64,
    binding: DraftContext,
    navigation: u64,
    focus: Option<egui::Id>,
    problem: Option<String>,
}

enum ArchiveAction {
    Close,
    Generations,
    First(u64),
    Next,
    SavedPosition,
    Save(SavedFileRef, String),
    Review(SavedFileRef, [u8; 32], String),
}

impl ArchiveUi {
    pub(super) fn open(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn cancel(&mut self, handle: Option<&AppHandle>) -> Option<egui::Id> {
        self.save = None;
        self.refresh = false;
        let current = self.active.take()?;
        if let Some(handle) = handle { handle.archive_cancel(current.request); }
        current.focus
    }
}

impl AccountDesktopApp {
    pub(super) fn archive_button(&mut self, ui: &mut egui::Ui, choice: &ChoiceRef) -> bool {
        let action = ui.add_enabled(!self.input_consumed && !self.closing && !self.close_prompt
            && self.problem.is_none() && self.handle.is_some() && self.file_picker.is_none()
            && self.file_export.is_none() && self.revisions.reading_uncovered() && !self.search.is_open()
            && !self.conversation_files.open() && !self.replies.is_open() && !self.forwarding.open()
            && !self.image_viewer.covered(self.frame) && !self.notifications.covered(),
            egui::Button::new("История до смены устройства"));
        qualify_widget!(self, "scope-archive-open", action);
        if !action.clicked() { return false; }
        let Some(handle) = &self.handle else { return false; };
        match handle.archive_generations(choice) {
            Ok(request) => {
                self.archive.active = Some(ViewedArchive {
                    request, binding: choice.draft_binding(), navigation: self.navigation_epoch,
                    focus: ui.ctx().memory(|memory| memory.focused()), problem: None,
                });
                self.input_consumed = true;
                true
            }
            Err(error) => { self.problem = Some(error.to_string()); false }
        }
    }

    pub(super) fn archive_panel(&mut self, ui: &mut egui::Ui, choice: &ChoiceRef) -> bool {
        let Some(current) = &self.archive.active else { return false; };
        if current.navigation != self.navigation_epoch || current.binding != choice.draft_binding() {
            self.archive.cancel(self.handle.as_ref());
            return false;
        }
        if self.archive.save.is_some() {
            self.archived_attachment_status(ui);
            return true;
        }
        let Some(handle) = &self.handle else { return false; };
        if self.archive.refresh {
            self.archive.refresh = false;
            let request = current.request;
            let next = handle.archive_refresh(choice, request);
            if let Some(active) = &mut self.archive.active {
                match next {
                    Ok(id) => { active.request = id; active.problem = None; }
                    Err(error) => active.problem = Some(error.to_string()),
                }
            }
            return true;
        }
        let request = current.request;
        let result = handle.archive_status(choice, request);
        let mut action = None;
        ui.horizontal(|ui| {
            ui.heading("История до смены устройства");
            let back = ui.button("Вернуться к переписке");
            qualify_widget!(self, "scope-archive-close", back);
            if back.clicked() { action = Some(ArchiveAction::Close); }
        });
        if let Some(problem) = &current.problem { ui.small(safe(problem)); }
        match result.as_ref().map(|row| &row.content) {
            None => { ui.spinner(); }
            Some(Err(problem)) => {
                ui.label(safe(&problem));
                if ui.button("Снова открыть список периодов").clicked() { action = Some(ArchiveAction::Generations); }
            }
            Some(Ok(ArchiveContent::Generations(generations))) => {
                if generations.is_empty() { ui.label("В этой переписке ещё нет сохранённых прежних периодов."); }
                for generation in generations {
                    let id = ("scope-archive-generation", request, generation);
                    let open = ui.push_id(id, |ui| ui.button(format!("Период {}", generation.saturating_add(1)))).inner;
                    qualify_widget!(self, format!("scope-archive-generation-{generation}"), open);
                    if open.clicked() { action = Some(ArchiveAction::First(*generation)); }
                }
            }
            Some(Ok(ArchiveContent::Page { generation, page })) => {
                ui.horizontal(|ui| {
                    ui.small(format!("Период {}", generation.saturating_add(1)));
                    let periods = ui.button("К списку периодов");
                    qualify_widget!(self, "scope-archive-periods", periods);
                    if periods.clicked() { action = Some(ArchiveAction::Generations); }
                    if page.has_saved_position() {
                        let position = ui.push_id(("scope-archive-saved-position", request), |ui| {
                            ui.button("К сохранённой позиции")
                        }).inner;
                        qualify_widget!(self, "scope-archive-saved-position", position);
                        if position.clicked() { action = Some(ArchiveAction::SavedPosition); }
                    }
                    if page.has_more() {
                        let next = ui.push_id(("scope-archive-next", request), |ui| ui.button("Дальше")).inner;
                        qualify_widget!(self, "scope-archive-next", next);
                        if next.clicked() { action = Some(ArchiveAction::Next); }
                    }
                });
                egui::ScrollArea::vertical().id_salt(("scope-archive-page", request)).show(ui, |ui| {
                    if let Some(draft) = handle.archived_legacy_draft(choice, request) {
                        ui.collapsing("Сохранённый черновик прежнего периода", |ui| {
                            ui.small("Черновик доступен для чтения в прежнем периоде.");
                            ui.add(egui::Label::new(draft.as_str()).wrap().selectable(false));
                        });
                    }
                    for row in &page.originals {
                        ui.separator();
                        ui.strong(if row.incoming { "Собеседник" } else { "Вы" });
                        let response = if row.conflict { ui.label("Несогласованные версии") }
                            else if row.retracted { ui.label("Сообщение отозвано") }
                            else if let Some(file) = &row.file { ui.label(format!("{} · {} байт", safe(&file.name), file.size)) }
                            else { ui.label(safe(&row.text)) };
                        let event = kilogram_first_dialog::artifact::hex(&row.id);
                        qualify_widget!(self, format!("scope-archive-original-{event}"), response);
                        if let Some((file, copy)) = row.file.as_ref().zip(row.local_copy.as_ref()) {
                            let enabled = !self.input_consumed && !self.closing && !self.close_prompt
                                && self.file_picker.is_none() && action.is_none();
                            let button = ui.push_id((request, row.id, copy.object, copy.revision), |ui| {
                                ui.add_enabled(enabled, egui::Button::new(if copy.review.is_some() {
                                    "Проверить сохранение"
                                } else { "Сохранить как…" }))
                            }).inner;
                            qualify_widget!(self, format!("scope-archive-save-{event}"), button);
                            if button.clicked() {
                                match handle.archived_file_ref(choice, request, row.id) {
                                    Ok(source) => action = Some(match &copy.review {
                                        Some((id, path)) => ArchiveAction::Review(source, *id, path.clone()),
                                        None => ArchiveAction::Save(source, file.name.clone()),
                                    }),
                                    Err(error) => self.problem = Some(error.to_string()),
                                }
                            }
                        }
                    }
                });
            }
        }
        let Some(action) = action else { return true; };
        self.input_consumed = true;
        let next = match action {
            ArchiveAction::Close => {
                if let Some(focus) = self.archive.cancel(self.handle.as_ref()) {
                    ui.ctx().memory_mut(|memory| memory.request_focus(focus));
                }
                return true;
            }
            ArchiveAction::Generations => handle.archive_generations(choice),
            ArchiveAction::First(generation) => handle.archive_first(choice, request, generation),
            ArchiveAction::Next => handle.archive_next(choice, request),
            ArchiveAction::SavedPosition => handle.archive_saved_position(choice, request),
            ArchiveAction::Save(source, name) => {
                self.file_picker = Some(super::files::Picker::ArchiveFile(source, name));
                return true;
            }
            ArchiveAction::Review(source, request, path) => {
                self.reopen_archived_attachment_review(source, request, path);
                return true;
            }
        };
        if let Some(current) = &mut self.archive.active {
            match next {
                Ok(id) => { current.request = id; current.problem = None; }
                Err(error) => current.problem = Some(error.to_string()),
            }
        }
        true
    }
}
