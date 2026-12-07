use super::*;
use kilogram_cli::peer_app::{
    ConversationFilesView, ReadingTarget,
    conversation_file_types::{
        Action, Card, CardRef, CopyState, Cursor, Direction, ExportAction, Progress, Transfer,
    },
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Capture {
    cursor: Cursor,
    original: CardRef,
    shown: CopyState,
    surface: u64,
}

impl std::hash::Hash for Capture {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(
            &(
                self.cursor.instance,
                self.cursor.token,
                self.cursor.selection,
                self.cursor.page,
                &self.original,
                self.shown,
                self.surface,
            ),
            state,
        );
    }
}

#[derive(Clone)]
struct Save {
    capture: Capture,
    request: [u8; 32],
    path: PathBuf,
}

#[derive(Default)]
pub(super) struct ConversationFilesUi {
    selection: Option<ReadingSelection>,
    view: ConversationFilesView,
    open: bool,
    query: String,
    serial: u64,
    return_focus: Option<egui::Id>,
    composing: bool,
    submit_key: bool,
    save: Option<Save>,
    selected_row: Option<egui::Id>,
    editor_focus: bool,
    problem: Option<String>,
}

impl ConversationFilesUi {
    pub fn open(&self) -> bool {
        self.open
    }

    fn editor_id(&self) -> egui::Id {
        egui::Id::new((
            "conversation-files-filter",
            self.selection.map(|selection| selection.generation),
        ))
    }

    pub fn image_surface(&self) -> Option<(u64, u64)> {
        self.open
            .then_some((self.selection?.generation, self.serial))
    }

    fn capture(&self) -> Option<Capture> {
        let card = self.view.card.as_ref()?;
        Some(Capture {
            cursor: self.view.page.as_ref()?.cursor.clone(),
            original: card.original.reference(),
            shown: card.copy,
            surface: self.serial,
        })
    }

    pub fn conflict_visible(&self) -> bool {
        self.open
            && self.save.as_ref().is_some_and(|save| {
                self.view
                    .card
                    .as_ref()
                    .and_then(|card| card.export.as_ref())
                    .is_some_and(|status| {
                        status.request == save.request && status.state == "conflict"
                    })
            })
    }

    #[cfg(debug_assertions)]
    pub fn qualification_view(&self) -> serde_json::Value {
        serde_json::json!({"open": self.open, "page": self.view.page.as_deref(),
            "card": self.view.card.as_deref(), "pending": self.view.pending, "problem": self.view.problem})
    }
}

impl AccountDesktopApp {
    pub(super) fn conversation_files_begin_frame(&mut self, ctx: &egui::Context) {
        let selection = self
            .reading
            .search_selection()
            .filter(|_| !self.closing && !self.close_prompt);
        if self.conversation_files.selection != selection {
            ctx.memory_mut(|mem| mem.surrender_focus(self.conversation_files.editor_id()));
            self.conversation_files = ConversationFilesUi {
                selection,
                ..Default::default()
            };
        }
        let active = self.conversation_files.open;
        if let Some(handle) = &self.handle {
            handle.search_park(active);
            handle.conversation_files_select(
                selection.filter(|_| active),
                active && self.conversation_files_uncovered(),
            );
            if let Some(view) = selection
                .and_then(|selection| handle.conversation_files_view(selection))
                .filter(|_| active)
            {
                if !view.pending
                    && view.problem.is_some()
                    && self.conversation_files.save.as_ref().is_some_and(|save| {
                        view.card
                            .as_ref()
                            .and_then(|card| card.export.as_ref())
                            .is_none_or(|status| status.request != save.request)
                    })
                {
                    self.conversation_files.save = None;
                }
                self.conversation_files.view = view;
            }
        }
        self.reading.files_surface(active);
    }

    pub(super) fn conversation_files_ingress(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        frozen: bool,
    ) {
        self.conversation_files.submit_key = false;
        if !self.conversation_files.open || frozen || !self.conversation_files_uncovered() {
            return;
        }
        let focused = ctx.memory(|memory| memory.has_focus(self.conversation_files.editor_id()));
        for event in &input.events {
            if let egui::Event::Ime(event) = event {
                self.conversation_files.composing =
                    matches!(event, egui::ImeEvent::Preedit(text) if !text.is_empty());
            }
        }
        if self.conversation_files.composing
            || input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Ime(_)))
        {
            return;
        }
        let mut back = false;
        let mut submit = false;
        let conflict = self.conversation_files.save.is_some();
        input.events.retain(|event| match event {
            egui::Event::Key {
                key: egui::Key::Escape,
                pressed: true,
                repeat: false,
                ..
            } if !conflict => {
                back = true;
                false
            }
            egui::Event::Key {
                key: egui::Key::Enter,
                pressed: true,
                repeat: false,
                ..
            } if focused => {
                submit = true;
                false
            }
            _ => true,
        });
        if back {
            self.conversation_files_back(ctx);
            self.input_consumed = true;
        } else {
            self.conversation_files.submit_key = submit;
        }
    }

    fn conversation_files_uncovered(&self) -> bool {
        !self.closing
            && !self.close_prompt
            && !self.add_open
            && !self.help_open
            && !self.details_open
            && !self.decision_open
            && !self.scope_recovery_open
            && !self.scope_invite_open
            && self.problem.is_none()
            && self.file_picker.is_none()
            && !self.image_viewer.covered(self.frame)
            && !self.forwarding.open()
            && self.revisions.reading_uncovered()
            && self.groups.reading_uncovered(self.frame)
            && !self.image_export_conflict()
    }

    pub(super) fn conversation_files_header(&mut self, ui: &egui::Ui, response: egui::Response) {
        qualify_widget!(self, "conversation-files-open", response);
        if response.clicked() && self.conversation_files_uncovered() {
            if self.conversation_files.open {
                if self.conversation_files.save.is_none() {
                    self.conversation_files_back(ui.ctx());
                }
            } else if let Some(selection) = self.conversation_files.selection
                && let Some(handle) = &self.handle
            {
                self.conversation_files.return_focus =
                    ui.ctx().memory(|mem| mem.focused()).or(Some(response.id));
                self.conversation_files.open = true;
                self.conversation_files.editor_focus = true;
                self.reading.files_surface(true);
                handle.search_park(true);
                handle.conversation_files_select(Some(selection), true);
                self.conversation_files_refresh();
            }
        }
    }

    fn conversation_files_refresh(&mut self) {
        if let (Some(handle), Some(selection)) = (&self.handle, self.conversation_files.selection) {
            match handle.conversation_files_begin(selection, self.conversation_files.query.clone())
            {
                Ok(()) => {
                    self.conversation_files.view = ConversationFilesView {
                        pending: true,
                        ..Default::default()
                    };
                    self.conversation_files.serial = self.conversation_files.serial.wrapping_add(1);
                    self.conversation_files.selected_row = None;
                    self.conversation_files.problem = None;
                }
                Err(error) => self.conversation_files.problem = Some(error.to_string()),
            }
        }
    }

    fn conversation_files_back(&mut self, ctx: &egui::Context) {
        let state = &mut self.conversation_files;
        if let (Some(handle), Some(selection)) = (&self.handle, state.selection) {
            if let Some(card) = &state.view.card {
                let result = if card.message.is_some() {
                    state.view.page.as_ref().map(|page| {
                        handle.conversation_files_open(
                            selection,
                            &page.cursor,
                            card.original.reference(),
                            None,
                        )
                    })
                } else {
                    Some(handle.conversation_files_back(selection))
                };
                match result.transpose() {
                    Ok(_) => {
                        if card.message.is_none() {
                            state.view.card = None;
                            if let Some(id) = state.selected_row {
                                ctx.memory_mut(|mem| mem.request_focus(id));
                            }
                        }
                        state.serial = state.serial.wrapping_add(1);
                        state.problem = None;
                    }
                    Err(error) => state.problem = Some(error.to_string()),
                }
                return;
            }
            handle.conversation_files_select(None, false);
            handle.search_park(false);
        }
        ctx.memory_mut(|mem| {
            mem.surrender_focus(state.editor_id());
            if let Some(id) = state.return_focus.take() {
                mem.request_focus(id);
            }
        });
        state.open = false;
        state.view = ConversationFilesView::default();
        state.save = None;
        self.reading.files_surface(false);
    }

    pub(super) fn conversation_files_panel(&mut self, ui: &mut egui::Ui) -> bool {
        if !self.conversation_files.open {
            return false;
        }
        self.last_editor = None;
        let enabled = self.conversation_files_uncovered() && !self.input_consumed;
        let available = enabled && !self.conversation_files.view.pending;
        let conflict = self.conversation_files.conflict_visible();
        ui.horizontal_wrapped(|ui| {
            let back = ui.add_enabled(
                enabled && self.conversation_files.save.is_none(),
                egui::Button::new("Назад"),
            );
            qualify_widget!(self, "conversation-files-back", back);
            if back.clicked() {
                self.conversation_files_back(ui.ctx());
            }
            ui.strong("Файлы переписки");
        });
        if !self.conversation_files.open {
            return true;
        }
        let problem = self.conversation_files.problem.as_ref().or(self
            .conversation_files
            .view
            .problem
            .as_ref());
        if let Some(problem) = problem {
            ui.colored_label(ui.visuals().warn_fg_color, safe(problem));
        }
        let Some(selection) = self.conversation_files.selection else {
            return true;
        };
        if let Some(card) = self.conversation_files.view.card.clone() {
            self.conversation_files_card(ui, selection, &card, available, conflict);
        } else {
            ui.horizontal_wrapped(|ui| {
                let id = self.conversation_files.editor_id();
                let field = ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.conversation_files.query)
                        .id(id)
                        .hint_text("Имя файла")
                        .char_limit(96),
                );
                qualify_widget!(self, "conversation-files-query", field);
                if self.conversation_files.editor_focus {
                    field.request_focus();
                    self.conversation_files.editor_focus = false;
                }
                let apply = ui.add_enabled(enabled, egui::Button::new("Найти по имени"));
                qualify_widget!(self, "conversation-files-filter", apply);
                let refresh = ui.add_enabled(enabled, egui::Button::new("Обновить"));
                qualify_widget!(self, "conversation-files-refresh", refresh);
                if apply.clicked() || refresh.clicked() || self.conversation_files.submit_key {
                    self.conversation_files_refresh();
                }
            });
            ui.small("Сохранённая история · От старых к новым");
            if let Some(page) = self.conversation_files.view.page.clone() {
                if page.changed {
                    ui.small("История изменилась. Можно обновить список.");
                }
                if page.partial {
                    ui.small("Сохранённая история неполная");
                }
                let status = match page.progress {
                    Progress::Scanning => "Читаю сохранённую историю…",
                    Progress::Continue => "Осталась непрочитанная часть среза",
                    Progress::Unavailable => "Часть истории недоступна",
                    Progress::Complete if page.total == 0 && !page.partial => {
                        "Файлов в сохранённой истории нет"
                    }
                    Progress::Complete => "Конец сохранённого среза",
                };
                ui.small(status);
                if matches!(page.progress, Progress::Continue | Progress::Unavailable) {
                    let label = if page.progress == Progress::Continue {
                        "Продолжить"
                    } else {
                        "Повторить чтение"
                    };
                    let next = ui.add_enabled(available, egui::Button::new(label));
                    qualify_widget!(self, "conversation-files-next", next);
                    if next.clicked()
                        && let Some(handle) = &self.handle
                        && let Err(error) =
                            handle.conversation_files_continue(selection, &page.cursor)
                    {
                        self.conversation_files.problem = Some(error.to_string());
                    }
                }
                egui::ScrollArea::vertical()
                    .id_salt((
                        "conversation-files-list",
                        page.cursor.token,
                        page.cursor.page,
                    ))
                    .show(ui, |ui| {
                        for row in &page.rows {
                            let response = ui
                                .push_id((&row.event, &row.attachment), |ui| {
                                    ui.add_enabled(
                                        available,
                                        egui::Button::new(format!(
                                            "{} · {} · {}",
                                            safe(&row.name),
                                            files::size_label(row.size),
                                            direction(row.direction)
                                        ))
                                        .wrap(),
                                    )
                                })
                                .inner;
                            qualify_widget!(
                                self,
                                format!("conversation-files-row:{}", row.event),
                                response
                            );
                            if response.clicked()
                                && let Some(handle) = &self.handle
                            {
                                match handle.conversation_files_open(
                                    selection,
                                    &page.cursor,
                                    row.reference(),
                                    None,
                                ) {
                                    Ok(()) => {
                                        self.conversation_files.selected_row = Some(response.id);
                                        self.conversation_files.serial =
                                            self.conversation_files.serial.wrapping_add(1);
                                        self.conversation_files.problem = None;
                                    }
                                    Err(error) => {
                                        self.conversation_files.problem = Some(error.to_string())
                                    }
                                }
                            }
                        }
                    });
            } else if self.conversation_files.view.pending {
                ui.spinner();
            }
            if self.conversation_files.view.problem.is_some()
                && let Some(handle) = &self.handle
            {
                let retry =
                    ui.add_enabled(available, egui::Button::new("Проверить последний запрос"));
                if retry.clicked()
                    && let Err(error) = handle.conversation_files_retry(selection)
                {
                    self.conversation_files.problem = Some(error.to_string());
                }
            }
        }
        true
    }

    fn conversation_files_card(
        &mut self,
        ui: &mut egui::Ui,
        selection: ReadingSelection,
        card: &Card,
        enabled: bool,
        conflict: bool,
    ) {
        let Some(capture) = self.conversation_files.capture() else {
            return;
        };
        let event = &card.original.event;
        let is_message = card.message.is_some();
        egui::ScrollArea::vertical()
            .id_salt(("conversation-file", &capture.original, is_message))
            .show(ui, |ui| {
                if let Some(point) = card.message {
                    ui.small("Сообщение");
                    workspace::group_bubble(
                        ui,
                        match card.original.direction {
                            Direction::Own => GroupHistoryOrigin::Own,
                            Direction::Incoming => GroupHistoryOrigin::Incoming,
                            Direction::Unknown => GroupHistoryOrigin::Unknown,
                        },
                        |ui| {
                            ui.small(direction(card.original.direction));
                            let name = ui.add(egui::Label::new(safe(&card.original.name)).wrap());
                            self.reading.visible(ui, &name, Some(point));
                            qualify_widget!(
                                self,
                                format!("conversation-files-message:{event}"),
                                name
                            );
                            ui.small(files::size_label(card.original.size));
                        },
                    );
                } else {
                    ui.heading(safe(&card.original.name));
                    ui.small(format!(
                        "{} · {}",
                        direction(card.original.direction),
                        files::size_label(card.original.size)
                    ));
                    let binding = self.reading.search_binding(selection);
                    let message = ui.add_enabled(
                        enabled && !conflict && binding.is_some(),
                        egui::Button::new("К сообщению"),
                    );
                    qualify_widget!(self, "conversation-files-message-open", message);
                    if message.clicked()
                        && let Some(handle) = &self.handle
                    {
                        match handle.conversation_files_open(
                            selection,
                            &capture.cursor,
                            capture.original.clone(),
                            binding,
                        ) {
                            Ok(()) => {
                                self.conversation_files.serial =
                                    self.conversation_files.serial.wrapping_add(1)
                            }
                            Err(error) => self.conversation_files.problem = Some(error.to_string()),
                        }
                    }
                }
                ui.small(copy_label(card.copy));
                if let Some(bytes) = card.downloaded.filter(|bytes| *bytes != card.original.size) {
                    ui.small(format!(
                        "{} из {}",
                        files::size_label(bytes),
                        files::size_label(card.original.size)
                    ));
                }
                ui.push_id(&capture, |ui| {
                    self.conversation_files_actions(
                        ui,
                        selection,
                        card,
                        &capture,
                        enabled && !conflict,
                    );
                    self.conversation_files_export_prompt(ui, selection, card, &capture, enabled);
                });
            });
    }

    fn conversation_files_actions(
        &mut self,
        ui: &mut egui::Ui,
        selection: ReadingSelection,
        card: &Card,
        capture: &Capture,
        enabled: bool,
    ) {
        ui.horizontal_wrapped(|ui| {
            let download = match card.copy {
                CopyState::Missing { downloadable: true } => Some(("Скачать", false)),
                CopyState::Known {
                    state: Transfer::Downloading,
                    ..
                } => Some(("Приостановить", true)),
                CopyState::Known {
                    state: Transfer::Paused | Transfer::Blocked,
                    downloadable: true,
                    ..
                } => Some(("Продолжить скачивание", false)),
                _ => None,
            };
            if let Some((label, paused)) = download {
                let button = ui.add_enabled(enabled, egui::Button::new(label));
                qualify_widget!(self, "conversation-files-download", button);
                if button.clicked() {
                    self.conversation_files_invoke(selection, capture, Action::Download { paused });
                }
            }
            if matches!(
                card.copy,
                CopyState::Known {
                    state: Transfer::Local | Transfer::Verified,
                    ..
                }
            ) {
                let save = ui.add_enabled(
                    enabled && self.conversation_files.save.is_none(),
                    egui::Button::new("Сохранить как…"),
                );
                qualify_widget!(self, "conversation-files-save", save);
                if save.clicked() {
                    self.file_picker = Some(files::Picker::ConversationFiles(
                        capture.clone(),
                        card.original.name.clone(),
                    ));
                }
                if self.image_can_open() {
                    let surface = self.image_surface();
                    let (open, response) =
                        image_viewer::action(ui, &card.original.name, enabled, capture);
                    qualify_widget!(
                        self,
                        format!("image-open:{}", card.original.event),
                        response
                    );
                    let _ = &response;
                    if open && let Some(handle) = &self.handle {
                        match handle.conversation_files_image(
                            selection,
                            &capture.cursor,
                            &capture.original,
                            capture.shown,
                        ) {
                            Ok(access) => {
                                let direct = match selection.target {
                                    ReadingTarget::Direct(_) => {
                                        self.target.as_ref().map(PresentedTarget::generation)
                                    }
                                    ReadingTarget::Room(_) => None,
                                };
                                self.image_viewer.open(
                                    ui,
                                    self.frame,
                                    surface,
                                    direct,
                                    &card.original.name,
                                    access,
                                );
                            }
                            Err(error) => self.conversation_files.problem = Some(error.to_string()),
                        }
                    }
                }
            }
            if matches!(
                card.copy,
                CopyState::Known {
                    state: Transfer::Local
                        | Transfer::Verified
                        | Transfer::Paused
                        | Transfer::Blocked
                        | Transfer::Cleanup,
                    ..
                }
            ) {
                let remove = ui.add_enabled(
                    enabled && self.conversation_files.save.is_none(),
                    egui::Button::new("Удалить локальную копию"),
                );
                qualify_widget!(self, "conversation-files-remove", remove);
                if remove.clicked() {
                    self.conversation_files_invoke(selection, capture, Action::Retire);
                }
            }
        });
    }

    fn conversation_files_export_prompt(
        &mut self,
        ui: &mut egui::Ui,
        selection: ReadingSelection,
        card: &Card,
        capture: &Capture,
        enabled: bool,
    ) {
        let Some(save) = self.conversation_files.save.clone().filter(|save| {
            save.capture.cursor == capture.cursor && save.capture.original == capture.original
        }) else {
            return;
        };
        let Some(status) = card
            .export
            .as_ref()
            .filter(|status| status.request == save.request)
        else {
            ui.small("Проверяю исход сохранения…");
            return;
        };
        let dismissed = ui.push_id((save.request, &save.path), |ui| {
            match status.state.as_str() {
                "conflict" => {
                    ui.label(format!("Файл уже существует. Заменить «{}»?", safe(&save.path.to_string_lossy())));
                    let exact = match (save.capture.shown, capture.shown) {
                        (CopyState::Known { object: old, revision, .. }, CopyState::Known {
                            object, revision: current, state: Transfer::Local | Transfer::Verified, ..
                        }) => old == object && revision.checked_add(1) == Some(current),
                        _ => false,
                    };
                    let replace = ui.add_enabled(enabled && exact, egui::Button::new("Заменить файл"));
                    qualify_widget!(self, "conversation-files-replace", replace);
                    if replace.clicked() {
                        self.conversation_files_save(capture.clone(), save.path.clone(), Some(save.request));
                    }
                    let keep = ui.add_enabled(enabled, egui::Button::new("Сохранить прежний файл"));
                    qualify_widget!(self, "conversation-files-keep", keep);
                    keep.clicked().then_some(ExportAction::Keep)
                }
                "writing" => {
                    ui.small("Сохраняю файл…");
                    let cancel = ui.add_enabled(enabled, egui::Button::new("Отменить сохранение"));
                    qualify_widget!(self, "conversation-files-cancel-export", cancel);
                    cancel.clicked().then_some(ExportAction::Cancel)
                }
                _ => {
                    ui.small(match status.state.as_str() {
                        "saved" => "Файл сохранён",
                        "cancelled" => "Сохранение отменено",
                        "failed" => "Не удалось сохранить файл",
                        _ => "Подтверждение сохранения недоступно. Проверьте раздел операций с файлами.",
                    });
                    let close = ui.add_enabled(enabled, egui::Button::new("Закрыть результат"));
                    qualify_widget!(self, "conversation-files-close-export", close);
                    if close.clicked() {
                        if status.acknowledge {
                            return Some(ExportAction::Dismiss);
                        }
                        self.conversation_files.save = None;
                    }
                    None
                }
            }
        }).inner;
        if let Some(action) = dismissed
            && let Some(handle) = &self.handle
        {
            match handle.conversation_files_export_control(
                selection,
                &capture.cursor,
                capture.original.clone(),
                save.request,
                action,
            ) {
                Ok(()) if action != ExportAction::Cancel => self.conversation_files.save = None,
                Ok(()) => {}
                Err(error) => self.conversation_files.problem = Some(error.to_string()),
            }
        }
    }

    pub(super) fn conversation_files_save(
        &mut self,
        capture: Capture,
        path: PathBuf,
        conflict: Option<[u8; 32]>,
    ) {
        if !self.conversation_files.open
            || self.conversation_files.capture().as_ref() != Some(&capture)
            || !self.conversation_files_uncovered()
        {
            self.conversation_files.problem = Some("Показанный файл изменился".into());
            return;
        }
        let Some(selection) = self.conversation_files.selection else {
            return;
        };
        let result = (|| -> anyhow::Result<_> {
            let mut request = [0; 32];
            getrandom::fill(&mut request)
                .map_err(|_| anyhow::anyhow!("Идентификатор сохранения недоступен"))?;
            let destination = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Путь назначения недоступен"))?
                .to_owned();
            let handle = self
                .handle
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Аккаунт закрыт"))?;
            handle.conversation_files_action(
                selection,
                &capture.cursor,
                capture.original.clone(),
                capture.shown,
                Action::Export {
                    request,
                    path: destination,
                    conflict,
                },
            )?;
            Ok(request)
        })();
        match result {
            Ok(request) => {
                self.conversation_files.save = Some(Save {
                    capture,
                    path,
                    request,
                })
            }
            Err(error) => self.conversation_files.problem = Some(error.to_string()),
        }
    }

    fn conversation_files_invoke(
        &mut self,
        selection: ReadingSelection,
        capture: &Capture,
        action: Action,
    ) {
        if let Some(handle) = &self.handle
            && let Err(error) = handle.conversation_files_action(
                selection,
                &capture.cursor,
                capture.original.clone(),
                capture.shown,
                action,
            )
        {
            self.conversation_files.problem = Some(error.to_string());
        }
    }
}

fn direction(value: Direction) -> &'static str {
    match value {
        Direction::Own => "Вы",
        Direction::Incoming => "Входящее",
        Direction::Unknown => "Автор не установлен",
    }
}

fn copy_label(copy: CopyState) -> &'static str {
    match copy {
        CopyState::Missing { downloadable: true } => "Нет копии на этом устройстве",
        CopyState::Missing {
            downloadable: false,
        } => "Скачивание сейчас недоступно",
        CopyState::Unavailable => "Состояние локальной копии недоступно",
        CopyState::Retiring
        | CopyState::Known {
            state: Transfer::Retiring,
            ..
        } => "Копия удаляется",
        CopyState::Known {
            state: Transfer::Local,
            ..
        } => "Локальная копия",
        CopyState::Known {
            state: Transfer::Verified,
            ..
        } => "Копия проверена",
        CopyState::Known {
            state: Transfer::Downloading,
            ..
        } => "Скачивание",
        CopyState::Known {
            state: Transfer::Paused,
            ..
        } => "На паузе",
        CopyState::Known {
            state: Transfer::Blocked,
            ..
        } => "Скачивание остановлено",
        CopyState::Known {
            state: Transfer::Cleanup,
            ..
        } => "Не удалось удалить копию",
    }
}
