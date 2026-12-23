use super::*;
use kilogram_cli::peer_app::{ReadingPage, SearchPreview, SearchProgress, SearchView};

#[derive(Default)]
pub(super) struct SearchUi {
    selection: Option<ReadingSelection>,
    open: bool,
    query: QueryInput,
    view: SearchView,
    focus_form: bool,
    return_focus: Option<egui::Id>,
    reset_pending: bool,
    issue: Option<String>,
    composing: bool,
    invalid_ingress: bool,
    submit_key: bool,
    preview_serial: Option<u64>,
    scroll_focus: bool,
}

#[derive(Default)]
struct QueryInput {
    text: String,
    rejected: bool,
}

impl egui::TextBuffer for QueryInput {
    fn is_mutable(&self) -> bool {
        true
    }
    fn as_str(&self) -> &str {
        &self.text
    }

    fn insert_text(&mut self, text: &str, char_index: usize) -> usize {
        if text.chars().any(char::is_control)
            || self.text.len() + text.len() > 256
            || self.text.chars().count() + text.chars().count() > 96
        {
            self.rejected = true;
            return 0;
        }
        self.text.insert_text(text, char_index)
    }

    fn delete_char_range(&mut self, range: std::ops::Range<usize>) {
        self.text.delete_char_range(range);
    }

    fn type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

impl SearchUi {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub fn reply_surface(&self) -> (bool, Option<u64>) {
        (self.open, self.preview().map(|preview| preview.serial))
    }
    fn editor_id(&self) -> egui::Id {
        egui::Id::new(("local-search-query", self.selection.map(|s| s.generation)))
    }

    pub fn results_shown(&self) -> bool {
        self.open && self.preview().is_none()
    }

    pub fn preview(&self) -> Option<&SearchPreview> {
        if self.open && !self.reset_pending {
            self.view.preview.as_ref()
        } else {
            None
        }
    }

    pub fn daily_page(&self) -> Option<&ReadingPage> {
        self.preview().map(|preview| preview.page.as_ref())
    }

    #[cfg(debug_assertions)]
    pub(super) fn qualification_view(&self) -> serde_json::Value {
        let original = self.preview().and_then(|preview| {
            let point = Some(preview.point);
            let shown = match preview.page.as_ref() {
                ReadingPage::Direct { rows, .. } => rows
                    .iter()
                    .find(|row| row.reading_point == point)
                    .map(|row| {
                        (
                            row.event_id.as_str(),
                            row.request_id.as_str(),
                            row.version.as_ref(),
                        )
                    }),
                ReadingPage::Room(page) => page
                    .rows
                    .iter()
                    .find(|row| row.reading_point == point)
                    .map(|row| (row.id.as_str(), row.request.as_str(), row.version.as_ref())),
            }?;
            let (event, request, version) = shown;
            Some(serde_json::json!({"event":event,"request":request,"version":version}))
        });
        serde_json::json!({
            "open": self.open,
            "page": self.view.page.as_deref().filter(|_| self.open && !self.reset_pending && self.view.fresh()),
            "opened": self.preview().map(|preview| kilogram_first_dialog::artifact::hex(&preview.point.event())),
            "original": original,
            "problem": self.issue.as_ref().or(self.view.problem.as_ref()),
            "timings": self.view.timings,
        })
    }

    pub fn highlight(
        &self,
        ui: &egui::Ui,
        response: egui::Response,
        point: Option<kilogram_cli::peer_app::ReadingPoint>,
    ) -> egui::Response {
        if self
            .preview()
            .is_some_and(|preview| Some(preview.point) == point)
        {
            ui.painter().rect_stroke(
                response.rect.expand(2.0),
                3.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Outside,
            );
        }
        response
    }
}

impl AccountDesktopApp {
    pub(super) fn search_begin_frame(&mut self, ctx: &egui::Context) {
        let selection = self.reading.search_selection();
        let previous_preview = self.search.preview_serial;
        let was_open = self.search.open;
        if self.search.selection != selection || self.closing {
            if self.search.selection.is_some() {
                let id = self.search.editor_id();
                ctx.memory_mut(|memory| memory.surrender_focus(id));
            }
            self.search = SearchUi {
                selection,
                ..Default::default()
            };
        }
        if let Some(handle) = &self.handle {
            handle.search_select(if self.closing { None } else { selection });
            if let Some(selection) = selection {
                if self.search.reset_pending && handle.search_query(selection, None).is_ok() {
                    self.search.reset_pending = false;
                }
                if let Some(view) = handle.search_view(selection) {
                    self.search.view = view;
                }
            }
        }
        let active = self
            .search
            .preview()
            .map(|preview| (preview.serial, preview.point));
        let serial = active.map(|(serial, _)| serial);
        let switched = previous_preview != serial || was_open != self.search.open;
        self.search.preview_serial = serial;
        self.search.scroll_focus |= switched && serial.is_some();
        self.reading
            .search_surface(serial.is_some(), switched, active.map(|(_, point)| point));
    }

    fn search_keyboard_allowed(&self) -> bool {
        self.search.selection.is_some()
            && !self.conversation_files.open()
            && self.handle.is_some()
            && !self.input_consumed
            && !self.closing
            && !self.close_prompt
            && !self.add_open
            && !self.help_open
            && !self.decision_open
            && !self.details_open
            && !self.scope_recovery_open
            && !self.scope_invite_open
            && self.file_picker.is_none()
            && self.file_export.is_none()
            && self.problem.is_none()
            && !self.image_viewer.covered(self.frame)
            && self.groups.reading_uncovered(self.frame)
            && self.revisions.reading_uncovered()
            && !self.archive.open()
            && !self.replies.is_open()
            && !self.forwarding.open()
    }

    fn show_search(&mut self, ctx: &egui::Context) {
        if !self.search.open {
            self.search.return_focus = ctx.memory(|memory| memory.focused());
            self.search.open = true;
            self.reading.search_surface(false, true, None);
        } else if self.search.preview().is_some() {
            self.search_back();
        }
        self.search.focus_form = true;
    }

    fn end_search(&mut self, ctx: &egui::Context) {
        let selection = self.search.selection;
        let previous = self.search.return_focus;
        let editor = self.search.editor_id();
        self.search = SearchUi {
            selection,
            reset_pending: true,
            ..Default::default()
        };
        ctx.memory_mut(|memory| {
            memory.surrender_focus(editor);
            if let Some(previous) = previous {
                memory.request_focus(previous);
            }
        });
        self.reading.search_surface(false, true, None);
    }

    fn search_back(&mut self) {
        if let (Some(handle), Some(selection)) = (&self.handle, self.search.selection) {
            if let Err(error) = handle.search_return(selection) {
                self.search.issue = Some(error.to_string());
                return;
            }
            self.search.view.preview = None;
            self.search.preview_serial = None;
            self.search.focus_form = true;
            self.reading.search_surface(false, true, None);
        }
    }

    pub(super) fn search_ingress(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        frozen: bool,
    ) {
        self.search.submit_key = false;
        if frozen || !self.search_keyboard_allowed() || self.ime.waiting() {
            return;
        }
        let focus =
            self.search.open && ctx.memory(|memory| memory.has_focus(self.search.editor_id()));
        if focus {
            let field = ctx.read_response(self.search.editor_id());
            let leaving = input.events.iter().any(|event| matches!(event,
                egui::Event::PointerButton { pos, pressed:true, button:egui::PointerButton::Primary, .. }
                    if field.as_ref().is_none_or(|field| !field.rect.contains(*pos))));
            input.events.retain(|event| {
                let text = match event {
                    egui::Event::Text(text)
                    | egui::Event::Paste(text)
                    | egui::Event::Ime(
                        egui::ImeEvent::Preedit(text) | egui::ImeEvent::Commit(text),
                    ) => text,
                    _ => return true,
                };
                if leaving {
                    return false;
                }
                if text.len() > 256
                    || text.chars().count() > 96
                    || text.chars().any(char::is_control)
                {
                    self.search.invalid_ingress = true;
                    self.search.composing = false;
                    return false;
                }
                true
            });
        }
        let composing = self.search.composing
            || input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Ime(_)));
        let mut open = false;
        let mut escape = false;
        let mut submit = false;
        input.events.retain(|event| {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            match key {
                egui::Key::F if modifiers.command && !composing => {
                    open = true;
                    false
                }
                egui::Key::Escape if self.search.open && !composing => {
                    escape = true;
                    false
                }
                egui::Key::Enter if focus => {
                    submit = !composing && !modifiers.shift;
                    false
                }
                _ => true,
            }
        });
        if open {
            self.show_search(ctx);
            ctx.memory_mut(|memory| memory.request_focus(self.search.editor_id()));
            // A simultaneous Enter belongs to neither the old composer nor a
            // query that has yet to be edited in the newly focused field.
            input.events.retain(|event| {
                !matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        ..
                    }
                )
            });
        }
        if escape {
            if self.search.preview().is_some() {
                self.search_back();
            } else {
                self.end_search(ctx);
            }
        }
        if focus {
            for event in &input.events {
                match event {
                    egui::Event::Ime(egui::ImeEvent::Preedit(text)) => {
                        self.search.composing = !text.is_empty()
                    }
                    egui::Event::Ime(egui::ImeEvent::Disabled | egui::ImeEvent::Commit(_)) => {
                        self.search.composing = false
                    }
                    _ => {}
                }
            }
        }
        self.search.submit_key = submit && !escape;
    }

    pub(super) fn search_header(&mut self, ui: &mut egui::Ui, response: egui::Response) {
        qualify_widget!(self, "search-open-panel", response);
        if response.clicked() && self.search_keyboard_allowed() {
            self.show_search(ui.ctx());
        }
    }

    pub(super) fn search_panel(&mut self, ui: &mut egui::Ui) {
        let Some(selection) = self.search.selection.filter(|_| self.search.open) else {
            return;
        };
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        let editor = self.search.editor_id();
        let keyboard = self.search_keyboard_allowed();
        let preview = self.search.preview().is_some();
        let mut cancelled = false;
        let mut back = false;
        let mut submit = self.search.submit_key;
        let mut attempted_edit = false;
        let previous_query = self.search.query.text.clone();
        ui.horizontal_wrapped(|ui| {
            if preview {
                let button = ui.button("К результатам");
                qualify_widget!(self, "search-back", button);
                back = button.clicked();
            } else {
                self.search.query.rejected = false;
                let response = ui.add_enabled(
                    keyboard,
                    egui::TextEdit::singleline(&mut self.search.query)
                        .id(editor)
                        .desired_width(ui.available_width().clamp(110.0, 245.0))
                        .hint_text("Текст или имя файла"),
                );
                qualify_widget!(self, "search-query", response);
                if self.search.focus_form && keyboard {
                    response.request_focus();
                    self.search.focus_form = false;
                }
                attempted_edit = response.changed() || self.search.query.rejected;
                let button = ui.add_enabled(
                    keyboard && !self.search.composing,
                    egui::Button::new("Найти"),
                );
                qualify_widget!(self, "search-submit", button);
                submit |= button.clicked();
            }
            let cancel = ui.button("Отмена");
            qualify_widget!(self, "search-cancel", cancel);
            cancelled = cancel.clicked();
        });
        if cancelled {
            self.end_search(ui.ctx());
            return;
        }
        if back {
            self.search_back();
            return;
        }
        let invalid = std::mem::take(&mut self.search.invalid_ingress);
        if attempted_edit || invalid {
            self.search.view = SearchView::default();
            self.search.reset_pending = true;
            self.search.issue = None;
            if self.search.query.rejected || invalid {
                self.search.query.text = previous_query;
                self.search.issue =
                    Some("Введите одну строку длиной до 96 символов и 256 байт".into());
                submit = false;
            }
        }
        if submit && !preview && keyboard && !self.search.composing {
            self.search.view = SearchView::default();
            let query = self.search.query.text.clone();
            self.search.issue = handle
                .search_query(selection, Some(query))
                .err()
                .map(|e| e.to_string());
            self.search.reset_pending = self.search.issue.is_some();
        }
        if let Some(issue) = self
            .search
            .issue
            .as_ref()
            .or(self.search.view.problem.as_ref())
        {
            let response = ui.small(safe(issue));
            qualify_widget!(self, "search-problem", response);
        }
        if preview {
            if self.search.scroll_focus {
                ui.memory_mut(|memory| memory.surrender_focus(editor));
                self.search.scroll_focus = false;
            }
            return;
        }
        let view = &self.search.view;
        let Some(page) = view.page.clone().filter(|_| !self.search.reset_pending) else {
            if view.pending {
                ui.small("Ищу в локальной истории…");
            }
            return;
        };
        let fresh = view.fresh();
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        let status = match (page.progress, fresh) {
            (_, false) => "Проверяю актуальность результатов".to_owned(),
            (SearchProgress::Scanning, true) => format!(
                "Ищу от начала локальной истории · {} / {}",
                page.scanned, page.total
            ),
            (SearchProgress::Complete, true) if page.matches == 0 && !page.coverage_limited => {
                "В просмотренной локальной истории совпадений нет".to_owned()
            }
            (SearchProgress::Unavailable, true) => format!(
                "Часть истории недоступна · проверено {} / {}",
                page.scanned, page.total
            ),
            _ => format!(
                "Проверено {} / {} · совпадений в просмотренной части {}",
                page.scanned, page.total, page.matches
            ),
        };
        let response = ui.small(status);
        qualify_widget!(self, "search-status", response);
        if page.coverage_limited {
            ui.small("Часть публикаций или сообщений отсутствует в локальном срезе");
        }
        if !fresh {
            return;
        }
        if page.progress == SearchProgress::Continue {
            let button = ui.add_enabled(
                keyboard && !view.pending,
                egui::Button::new("Продолжить поиск"),
            );
            qualify_widget!(self, "search-continue", button);
            if button.clicked() {
                self.search.issue = handle
                    .search_continue(selection, &page.token, page.page)
                    .err()
                    .map(|e| e.to_string());
            }
        }
        if !page.hits.is_empty() {
            ui.small("Текст на момент локальной проверки");
        }
        let binding = self.reading.search_binding(selection);
        if !page.hits.is_empty() && binding.is_none() {
            ui.small("Переход к строке истории недоступен");
        }
        let enabled = keyboard && !view.pending;
        egui::ScrollArea::vertical()
            .id_salt(("search-results", &page.token, page.page))
            .max_height(ui.available_height().max(0.0))
            .show(ui, |ui| {
                for hit in &page.hits {
                    ui.push_id((&page.token, page.page, &hit.event), |ui| {
                        ui.small(if hit.file {
                            "Файл"
                        } else {
                            "Сообщение"
                        });
                        let excerpt = ui.add(egui::Label::new(safe(&hit.excerpt)).wrap());
                        qualify_widget!(self, format!("search-hit:{}", hit.event), excerpt);
                        let open = ui.add_enabled(
                            enabled && binding.is_some(),
                            egui::Button::new("Открыть в истории"),
                        );
                        qualify_widget!(self, format!("search-open:{}", hit.event), open);
                        if let Some(binding) = binding.filter(|_| open.clicked()) {
                            self.search.issue = handle
                                .search_open(selection, &page.token, page.page, &hit.event, binding)
                                .err()
                                .map(|e| e.to_string());
                        }
                    });
                    ui.separator();
                }
            });
    }
}
