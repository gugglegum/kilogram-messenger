//! Archive Save As through the existing picker and tracked export.
use super::*;
use kilogram_cli::peer_app::{ArchiveFileAction, SavedFileRef};
use std::time::{Duration, Instant};

pub(super) struct SavedArchiveFile {
    source: SavedFileRef,
    path: String,
    request: [u8; 32],
    prior_conflict: Option<[u8; 32]>,
    pending: Option<u64>,
    state: String,
    acknowledge: bool,
    refresh_after: Instant,
    problem: Option<String>,
}

fn export_id() -> anyhow::Result<[u8; 32]> {
    let mut request = [0; 32];
    getrandom::fill(&mut request).map_err(|_| anyhow::anyhow!("Не удалось начать сохранение"))?;
    anyhow::ensure!(request != [0; 32], "Не удалось начать сохранение");
    Ok(request)
}

impl SavedArchiveFile {
    fn new(source: SavedFileRef, request: [u8; 32], path: String, pending: Option<u64>) -> Self {
        Self { source, path, request, prior_conflict: None, pending,
            state: if pending.is_some() { "writing" } else { "unknown" }.into(),
            acknowledge: false, refresh_after: Instant::now(), problem: None }
    }

    fn submit(&mut self, handle: &AppHandle, work: ArchiveFileAction) -> bool {
        if self.pending.is_some() { return false; }
        match handle.archive_file_action(&self.source, work) {
            Ok(ticket) => {
                self.pending = Some(ticket);
                self.problem = None;
                true
            }
            Err(error) => { self.problem = Some(error.to_string()); false }
        }
    }

    fn tick(&mut self, handle: &AppHandle) {
        if let Some(ticket) = self.pending {
            let Some(reply) = handle.archive_file_reply(&self.source, ticket) else { return; };
            self.pending = None;
            self.acknowledge = reply.acknowledge;
            self.refresh_after = Instant::now() + Duration::from_millis(250);
            if reply.state == "absent" && let Some(previous) = self.prior_conflict.take() {
                self.request = previous;
                self.state = "writing".into();
            } else {
                self.state = reply.state;
                if matches!(self.state.as_str(), "saved" | "conflict" | "cancelled") {
                    self.prior_conflict = None;
                }
            }
        }
        if self.pending.is_none() && Instant::now() >= self.refresh_after
            && matches!(self.state.as_str(), "writing" | "cancelling" | "checking-export")
        {
            self.submit(handle, ArchiveFileAction::Status { request: self.request });
            self.refresh_after = Instant::now() + Duration::from_millis(250);
        }
    }
}

impl AccountDesktopApp {
    pub(in crate::account_desktop) fn save_archived_attachment(&mut self, source: SavedFileRef, path: PathBuf) {
        let result = (|| -> anyhow::Result<_> {
            let handle = self.handle.as_ref().ok_or_else(|| anyhow::anyhow!("Аккаунт закрыт"))?;
            anyhow::ensure!(self.archive.open() && self.archive.save.is_none() && !self.closing,
                "Прежнее вложение изменилось");
            let path = path.into_os_string().into_string().map_err(|_| anyhow::anyhow!("Выбранное имя недоступно"))?;
            let request = export_id()?;
            let action = ArchiveFileAction::Export { request, destination: path.clone(), conflict: None };
            let pending = handle.archive_file_action(&source, action)?;
            Ok(SavedArchiveFile::new(source, request, path, Some(pending)))
        })();
        match result {
            Ok(save) => self.archive.save = Some(save),
            Err(error) => self.problem = Some(error.to_string()),
        }
    }

    pub(super) fn reopen_archived_attachment_review(&mut self, source: SavedFileRef, id: [u8; 32], path: String) {
        if !self.archive.open() || self.archive.save.is_some() || self.closing { return; }
        let Some(handle) = &self.handle else { return; };
        let mut save = SavedArchiveFile::new(source, id, path, None);
        save.submit(handle, ArchiveFileAction::Status { request: id });
        self.archive.save = Some(save);
    }

    pub(super) fn archived_attachment_status(&mut self, ui: &mut egui::Ui) -> bool {
        let (Some(save), Some(handle)) = (&mut self.archive.save, &self.handle) else { return false; };
        save.tick(handle);
        if save.state == "closed" || save.state == "changed" {
            self.archive.refresh = save.state == "closed";
            self.archive.save = None;
            return false;
        }
        ui.group(|ui| {
            ui.strong("Сохранение прежнего вложения");
            ui.add(egui::Label::new(safe(&save.path)).wrap());
            if let Some(problem) = &save.problem { ui.small(safe(problem)); }
            let enabled = save.pending.is_none() && !self.input_consumed && !self.closing && !self.close_prompt;
            let request = save.request;
            let state = save.state.clone();
            match state.as_str() {
                "writing" | "checking-export" | "cancelling" => {
                    ui.spinner();
                    if save.state == "writing" {
                        if ui.add_enabled(enabled, egui::Button::new("Отменить сохранение")).clicked() {
                            save.submit(handle, ArchiveFileAction::Cancel { request });
                            self.input_consumed = true;
                        }
                    }
                }
                "conflict" => {
                    ui.label("Файл с этим именем уже существует.");
                    ui.horizontal_wrapped(|ui| {
                        let replace = ui.add_enabled(enabled, egui::Button::new("Заменить файл"));
                        qualify_widget!((*self), "scope-archive-file-replace", replace);
                        if replace.clicked() {
                            match export_id() {
                                Ok(new) => {
                                    let work = ArchiveFileAction::Export { request: new,
                                        destination: save.path.clone(), conflict: Some(request) };
                                    if save.submit(handle, work) {
                                        save.prior_conflict = Some(request);
                                        save.request = new;
                                        save.state = "writing".into();
                                    }
                                }
                                Err(error) => save.problem = Some(error.to_string()),
                            }
                            self.input_consumed = true;
                        }
                        let keep = ui.add_enabled(enabled && !self.input_consumed, egui::Button::new("Сохранить прежний файл"));
                        qualify_widget!((*self), "scope-archive-file-keep", keep);
                        if keep.clicked() {
                            save.submit(handle, ArchiveFileAction::Close { request, manual: false });
                            self.input_consumed = true;
                        }
                    });
                }
                "absent" => { ui.label("Эта попытка сохранения не зарегистрирована."); }
                "saved" => {
                    let status = ui.label("Файл сохранён.");
                    qualify_widget!((*self), "scope-archive-file-saved", status);
                    let _ = &status;
                }
                "cancelled" => { ui.label("Сохранение отменено."); }
                "failed" => { ui.label("Сохранение не завершилось."); }
                state => {
                    ui.label(crate::account_desktop::files::export_observation(state).unwrap_or("Результат сохранения неизвестен."));
                    ui.horizontal_wrapped(|ui| {
                        if state == "unknown"
                            && ui.add_enabled(enabled, egui::Button::new("Обновить состояние")).clicked()
                        {
                            save.submit(handle, ArchiveFileAction::Status { request });
                            self.input_consumed = true;
                        }
                        if ui.add_enabled(enabled && !self.input_consumed, egui::Button::new("Проверить файлы")).clicked()
                            && save.submit(handle, ArchiveFileAction::Check { request, discard: false })
                        {
                            save.state = "checking-export".into();
                            self.input_consumed = true;
                        }
                        if matches!(state, "temporary-only" | "both-paths")
                            && ui.add_enabled(enabled && !self.input_consumed, egui::Button::new("Удалить временный файл")).clicked()
                            && save.submit(handle, ArchiveFileAction::Check { request, discard: true })
                        {
                            save.state = "checking-export".into();
                            self.input_consumed = true;
                        }
                    });
                }
            }
        });
        let enabled = save.pending.is_none() && !self.input_consumed && !self.closing && !self.close_prompt;
        if save.acknowledge {
            let close = ui.add_enabled(enabled, egui::Button::new("Закрыть результат"));
            qualify_widget!((*self), "scope-archive-file-close", close);
            if close.clicked() {
                save.submit(handle, ArchiveFileAction::Close { request: save.request, manual: false });
                self.input_consumed = true;
            }
        } else if save.state == "absent" && ui.add_enabled(enabled, egui::Button::new("Закрыть результат")).clicked() {
            self.archive.save = None;
            self.archive.refresh = true;
            self.input_consumed = true;
        } else if !save.acknowledge && !matches!(save.state.as_str(), "writing" | "cancelling" | "checking-export" | "conflict")
            && ui.add_enabled(enabled, egui::Button::new("Оставить для проверки")).clicked()
        {
            self.archive.save = None;
            self.input_consumed = true;
        }
        self.archive.save.is_some()
    }
}
