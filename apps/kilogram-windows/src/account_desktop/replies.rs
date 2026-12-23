use super::*;
use kilogram_protocol::replies_v1::{CapturedTarget, Version};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DraftVersion {
    Direct(u64),
    Room(Option<DraftStamp>, u64),
}

struct PendingReply {
    serial: u64,
    binding: u64,
    action: ReplyAction,
    draft: Option<DraftVersion>,
}

#[derive(Default)]
pub(super) struct ReplyUi {
    selection: Option<ReadingSelection>,
    surface: (bool, Option<u64>),
    binding: Option<u64>,
    projection: Option<u64>,
    room_head: Option<kilogram_protocol::groups_v1::Head>,
    pending: Option<PendingReply>,
    preview: Option<(String, Option<(ReplyCard, String)>)>,
    open: Option<(ReadingPoint, ReplyTargetRow)>,
    open_serial: Option<u64>,
    room_file_refresh_at: Option<Instant>,
    captured: Option<(CapturedTarget, ReplyCard)>,
    loaded_draft: Option<CapturedTarget>,
    return_focus: Option<egui::Id>,
    notice: Option<String>,
}

pub(super) fn version(
    event: &str,
    file: bool,
    shown: Option<&MessageVersion>,
    allowed: bool,
) -> Option<Version> {
    if !allowed || shown.is_some_and(|version| version.retracted || version.conflict) {
        return None;
    }
    if file {
        Some(Version::FileCard)
    } else if let Some(shown) = shown.filter(|shown| shown.event != event) {
        kilogram_runtime_ipc::ordered2::id(&shown.event)
            .ok()
            .map(Version::Edit)
    } else {
        Some(Version::OriginalText)
    }
}

fn version_label(version: Version) -> &'static str {
    match version {
        Version::OriginalText => "Исходный текст",
        Version::Edit(_) => "Редакция сообщения",
        Version::FileCard => "Карточка вложения",
    }
}

impl ReplyUi {
    pub(super) fn image_surface(&self) -> Option<u64> {
        self.open.as_ref().and(self.open_serial)
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    #[cfg(debug_assertions)]
    pub fn qualification_view(&self) -> serde_json::Value {
        let subject = self.preview.as_ref().map(|(event, card)| {
            serde_json::json!({
                "reply":event,"verified":card.is_some(),
                "text":card.as_ref().map(|(card, _)| card.text.as_str()),
                "version":card.as_ref().map(|(card, _)| card.version),
            })
        });
        let shown = self.open.as_ref().map(|(point, row)| {
            let (event, text, file, current) = match row {
                ReplyTargetRow::Direct(row) => (&row.event_id, row.text.as_str(),
                    row.attachment.as_ref().map(|a| a.name.as_str()), row.version.as_ref()),
                ReplyTargetRow::Room(row) => (&row.id, row.text.as_str(),
                    row.file.as_ref().map(|f| f.name.as_str()), row.version.as_ref()),
            };
            serde_json::json!({
                "event":kilogram_first_dialog::artifact::hex(&point.event()),
                "text":file.unwrap_or_else(|| revisions::visible_text(text, current)),
                "file":file.is_some(), "version":version(event, file.is_some(), current, true),
            })
        });
        serde_json::json!({"preview":subject,"open":shown,"waiting":self.pending.is_some(),"notice":self.notice})
    }

    fn submit(
        &mut self,
        handle: &AppHandle,
        selection: ReadingSelection,
        binding: u64,
        action: ReplyAction,
        draft: Option<DraftVersion>,
    ) {
        self.notice = None;
        self.pending = None;
        match handle.reply_submit(selection, binding, action.clone()) {
            Ok(serial) => self.pending = Some(PendingReply { serial, binding, action, draft }),
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    fn preview_reply(&mut self, handle: &AppHandle, selection: ReadingSelection, binding: u64, event: String) {
        self.preview = None;
        self.submit(handle, selection, binding, ReplyAction::Preview { event }, None);
    }

    fn completion(
        &mut self,
        handle: &AppHandle,
        selection: ReadingSelection,
        binding: Option<u64>,
    ) -> Option<(PendingReply, Option<u64>, ReplyResult)> {
        let pending = self.pending.as_ref()?;
        if self.selection != Some(selection) || binding != Some(pending.binding) {
            self.pending = None;
            return None;
        }
        let (projection, result) = handle.reply_result(pending.serial, selection)?;
        Some((self.pending.take()?, projection, result))
    }

    fn preview_completed(&mut self, pending: PendingReply, preview: Option<(ReplyCard, String)>) {
        if let ReplyAction::Preview { event } = pending.action {
            self.preview = Some((event, preview));
        }
    }

    fn open_action(&self, source: &str) -> Option<ReplyAction> {
        let (_, preview) = self.preview.as_ref().filter(|(shown, _)| shown == source)?;
        let (_, token) = preview.as_ref()?;
        Some(ReplyAction::Open { token: token.to_owned() })
    }

    pub fn chip(
        &mut self,
        ui: &mut egui::Ui,
        event: &str,
        handle: Option<&AppHandle>,
        reading: &reading::ReadingUi,
        enabled: bool,
        #[cfg(debug_assertions)] qualification: &mut Option<qualification::Qualification>,
    ) {
        let button = ui.add_enabled(enabled, egui::Button::new("Ответ на сообщение").small());
        let selection = reading
            .search_selection()
            .zip(handle)
            .and_then(|(selection, handle)| {
                Some((selection, reading.search_binding(selection)?, handle))
            });
        #[cfg(debug_assertions)]
        if let Some(q) = qualification {
            q.record(format!("reply-preview:{event}"), &button);
        }
        if button.clicked()
            && let Some((selection, binding, handle)) = selection
        {
            self.preview_reply(handle, selection, binding, event.to_owned());
        }
        let Some((_, preview)) = self.preview.as_ref().filter(|(source, _)| source == event) else {
            return;
        };
        if let Some((card, _)) = preview {
            ui.small(version_label(card.version));
            let label = ui.add(egui::Label::new(safe(&card.text)).wrap());
            let open = ui.add_enabled(enabled, egui::Button::new("К сообщению").small());
            #[cfg(debug_assertions)]
            if let Some(q) = qualification {
                q.record(format!("reply-quote:{event}"), &label);
                q.record(format!("reply-open:{event}"), &open);
            }
            let _ = &label;
            if open.clicked()
                && let Some((selection, binding, handle)) = selection
                && let Some(action) = self.open_action(event)
            {
                self.return_focus = ui.ctx().memory(|memory| memory.focused());
                self.submit(handle, selection, binding, action, None);
            }
        } else {
            ui.small("Исходное сообщение или его версия недоступны на этом устройстве");
        }
    }

    pub fn composer(
        &self,
        ui: &mut egui::Ui,
        target: CapturedTarget,
        enabled: bool,
    ) -> egui::Response {
        ui.horizontal_wrapped(|ui| {
            let version = version_label(target.reference().version);
            ui.small(format!("Ответ · {version}"));
            if let Some((_, card)) = self.captured.as_ref().filter(|(shown, _)| *shown == target) {
                ui.add(egui::Label::new(safe(&card.text)).wrap());
            }
            ui.add_enabled(enabled, egui::Button::new("Убрать ссылку").small())
        })
        .inner
    }
}

impl AccountDesktopApp {
    fn reply_draft_version(&self) -> Option<DraftVersion> {
        if let Some(group) = &self.groups.selected {
            let (stamp, revision) = self.groups.reply_draft_version(group);
            return Some(DraftVersion::Room(stamp, revision));
        }
        self.active
            .as_ref()
            .and_then(|key| self.drafts.get(key))
            .map(|draft| DraftVersion::Direct(draft.revision))
    }

    fn current_reply_draft(&self) -> Option<CapturedTarget> {
        if let Some(group) = &self.groups.selected {
            return self.groups.reply_target(group);
        }
        self.active
            .as_ref()
            .and_then(|key| self.drafts.get(key))
            .and_then(|draft| draft.reply)
    }

    pub(super) fn reply_actions_allowed(&self) -> bool {
        !self.closing
            && !self.close_prompt
            && !self.input_consumed
            && !self.add_open
            && !self.help_open
            && !self.decision_open
            && !self.details_open
            && !self.archive.open()
            && !self.scope_recovery_open
            && !self.scope_invite_open
            && self.file_picker.is_none()
            && self.file_export.is_none()
            && self.problem.is_none()
            && !self.image_viewer.covered(self.frame)
            && self.groups.reading_uncovered(self.frame)
            && self.revisions.reading_uncovered()
    }

    pub(super) fn reply_capture(&mut self, event: String, version: Version) {
        if !self.reply_actions_allowed() {
            return;
        }
        if !self
            .view
            .as_ref()
            .and_then(|view| view.composers.as_ref())
            .is_some_and(|snapshot| snapshot.available)
        {
            self.replies.notice =
                Some("Хранилище черновиков недоступно. История остаётся доступной.".into());
            return;
        }
        let Some((selection, handle)) = self.reading.search_selection().zip(self.handle.as_ref())
        else {
            return;
        };
        let Some((binding, draft)) = self
            .reading
            .search_binding(selection)
            .zip(self.reply_draft_version())
        else {
            return;
        };
        self.replies.preview = None;
        self.replies.submit(
            handle,
            selection,
            binding,
            ReplyAction::Capture { event, version },
            Some(draft),
        );
    }

    pub(super) fn reply_begin_frame(&mut self) {
        let selection = if self.closing {
            None
        } else {
            self.reading.search_selection()
        };
        let surface = self.search.reply_surface();
        let binding = selection.and_then(|selection| self.reading.search_binding(selection));
        let room_head = self.groups.reply_head();
        let observed = self.reading.reply_projection();
        if self.replies.selection != selection
            || self.replies.surface != surface
            || self.replies.binding != binding
            || self.replies.room_head != room_head
        {
            self.replies = ReplyUi {
                selection,
                surface,
                binding,
                projection: observed,
                room_head,
                ..Default::default()
            };
            self.reading.reply_surface(false);
        }
        if let Some(revision) = observed
            && self
                .replies
                .projection
                .is_some_and(|shown| revision > shown)
        {
            self.replies.preview = None;
            self.replies.open = None;
            self.replies.room_file_refresh_at = None;
            self.replies.captured = None;
            self.replies.loaded_draft = None;
            self.replies.projection = Some(revision);
            self.reading.reply_surface(false);
        }
        let Some(handle) = &self.handle else { return };
        handle.reply_select(selection);
        let Some(selection) = selection else { return };
        if self.replies.pending.is_none() {
            if let Some((point, ReplyTargetRow::Room(row))) = &self.replies.open
                && row.file.is_some()
                && self.replies.room_file_refresh_at.is_some_and(|at| Instant::now() >= at)
                && let Some(binding) = binding
                && !self.closing
            {
                let point = *point;
                self.replies.room_file_refresh_at = Some(Instant::now() + Duration::from_secs(1));
                self.replies.submit(handle, selection, binding, ReplyAction::RefreshRoomFile { point }, None);
                return;
            }
            if self.reply_actions_allowed()
                && self.replies.preview.is_none()
                && !self.replies.is_open()
                && let Some(target) = self
                    .current_reply_draft()
                    .filter(|target| Some(*target) != self.replies.loaded_draft)
                && let Some(binding) = self.reading.search_binding(selection)
            {
                self.replies.loaded_draft = Some(target);
                self.replies.submit(
                    handle,
                    selection,
                    binding,
                    ReplyAction::Draft { target },
                    None,
                );
            }
            return;
        }
        let Some((pending, projection, result)) =
            self.replies.completion(handle, selection, self.reading.search_binding(selection))
        else {
            return;
        };
        if let Some(projected) = projection {
            if observed.is_some_and(|known| known > projected) {
                self.replies.loaded_draft = None;
                self.replies.notice = Some("История изменилась. Выберите сообщение заново.".into());
                return;
            }
            self.replies.projection = Some(projected);
        }
        if !matches!(pending.action, ReplyAction::RefreshRoomFile { .. }) && !self.reply_actions_allowed() {
            return;
        }
        if let ReplyResult::Preview(card) = result {
            self.replies.preview_completed(pending, card);
            return;
        }
        match (pending.action, result) {
            (ReplyAction::Capture { .. }, ReplyResult::Captured(target, card)) => {
                if pending.draft != self.reply_draft_version() {
                    self.replies.notice =
                        Some("Черновик изменился. Выберите сообщение для ответа заново.".into());
                    return;
                }
                if let Some(id) = self.groups.selected.clone() {
                    self.groups.set_reply(&id, Some(target));
                } else if let Some(draft) = self
                    .active
                    .as_ref()
                    .and_then(|key| self.drafts.get_mut(key))
                {
                    draft.set_reply(Some(target));
                }
                self.replies.captured = Some((target, card));
                self.replies.loaded_draft = Some(target);
            }
            (ReplyAction::Draft { target: requested }, ReplyResult::Draft(target, card)) => {
                if requested == target && self.current_reply_draft() == Some(target) {
                    self.replies.captured = Some((target, card));
                }
            }
            (ReplyAction::Open { token }, ReplyResult::Open(point, row))
                if self.replies.preview.as_ref().and_then(|(_, preview)| preview.as_ref())
                    .is_some_and(|(_, shown)| *shown == token) =>
            {
                self.replies.preview = None;
                self.replies.room_file_refresh_at = match &row {
                    ReplyTargetRow::Room(row) if row.file.is_some() => Some(Instant::now() + Duration::from_secs(1)),
                    _ => None,
                };
                self.replies.open = Some((point, row));
                self.replies.open_serial = Some(pending.serial);
                self.reading.reply_surface(true);
            }
            (ReplyAction::RefreshRoomFile { point }, ReplyResult::Open(returned, row))
                if point == returned && self.replies.open.as_ref().is_some_and(|(shown, _)| *shown == point) =>
            {
                self.replies.open = Some((point, row));
            }
            (ReplyAction::RefreshRoomFile { point }, ReplyResult::Refused(error))
                if self.replies.open.as_ref().is_some_and(|(shown, _)| *shown == point) =>
            {
                self.replies.notice = Some(error);
                self.replies.open = None;
                self.replies.room_file_refresh_at = None;
                self.reading.reply_surface(false);
            }
            (_, ReplyResult::Refused(error)) => self.replies.notice = Some(error),
            _ => {}
        }
    }

    fn reply_overlay(
        &mut self,
        ui: &mut egui::Ui,
        render: impl FnOnce(&mut Self, &mut egui::Ui, &ReplyTargetRow),
    ) -> bool {
        if let Some(notice) = &self.replies.notice {
            ui.add(egui::Label::new(safe(notice)).wrap());
        }
        let Some((point, row)) = self.replies.open.clone() else {
            return false;
        };
        let button = ui.button("Назад к ответу");
        qualify_widget!(self, "reply-back", button);
        if button.clicked() {
            self.replies.open = None;
            self.replies.pending = None;
            self.replies.room_file_refresh_at = None;
            self.reading.reply_surface(false);
            if let Some(focus) = self.replies.return_focus.take() {
                ui.ctx().memory_mut(|memory| memory.request_focus(focus));
            }
            return true;
        }
        egui::ScrollArea::vertical()
            .id_salt(("reply-target", point.event()))
            .show(ui, |ui| render(self, ui, &row));
        true
    }

    pub(super) fn direct_reply_overlay(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        target: Option<&PresentedTarget>,
        status: Option<&FileStatus>,
        label: &str,
    ) -> bool {
        self.reply_overlay(ui, |app, ui, target_row| {
            let ReplyTargetRow::Direct(row) = target_row else { return };
            let selection = target.cloned().map(RevisionSelection::Direct);
            let enabled = !app.closing && !app.close_prompt && !app.input_consumed && !app.add_open
                && !app.help_open && !app.details_open && app.problem.is_none()
                && !(app.decision_open && view.decision.is_some()) && app.draft_action.is_none();
            if let (Some(target), Some(status)) = (target, status)
                && (status.action.is_some() || !status.exports.is_empty())
            {
                app.file_activity(ui, target, status, enabled);
            }
            workspace::bubble(ui, !row.incoming, |ui| {
                if let Some(file) = &row.attachment {
                    let image_surface = app.image_surface();
                    let image_enabled = app.image_can_open();
                    files::DirectFileRow {
                        handle: app.handle.as_ref(),
                        target,
                        status,
                        search: &app.search,
                        reading: &mut app.reading,
                        picker: &mut app.file_picker,
                        problem: &mut app.problem,
                        image: image_enabled.then_some((&mut app.image_viewer, app.frame, image_surface)),
                        #[cfg(debug_assertions)]
                        qualification: &mut app.qualification,
                    }.show(ui, row, file, enabled, true);
                    if let Some((selected, version)) = selection.as_ref().zip(forwarding::direct_file_selection(status, &row.event_id))
                        && enabled && let Some(action) = revisions::row_actions(ui,
                            egui::Id::new(("reply-open-file", app.navigation_epoch)),
                            &row.event_id, "", None, None, None, Some(version),
                            #[cfg(debug_assertions)] &mut app.qualification)
                    {
                        app.revision_row(selected, action, label, "");
                    }
                } else {
                    app.reply_target_text(ui, view, &row.event_id, row.text.as_str(), row.version.as_ref(),
                        row.edit.as_ref(), row.reading_point, selection.as_ref().filter(|_| enabled),
                        label, &format!("Получатель · {label}"));
                }
                let can_react = enabled && app.reply_actions_allowed();
                reactions::show(ui, app.handle.as_ref(), &app.reading, &mut app.reactions,
                    reactions::surface(app.navigation_epoch, app.search.preview().map(|preview| preview.serial), app.replies.open_serial),
                    &row.event_id, version(&row.event_id, row.attachment.is_some(), row.version.as_ref(), true),
                    can_react, #[cfg(debug_assertions)] &mut app.qualification);
            });
        })
    }

    pub(super) fn room_reply_overlay(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        shown: &PresentedGroup,
        enabled: bool,
    ) -> bool {
        self.reply_overlay(ui, |app, ui, target_row| {
            let ReplyTargetRow::Room(row) = target_row else { return };
            let enabled = enabled && !app.details_open && !app.input_consumed && app.problem.is_none();
            let gesture = app.groups.reply_gesture(shown);
            if row.file.is_some() && (!shown.card.imports.is_empty() || !shown.card.exports.is_empty()
                || shown.card.file_import_notice.is_some())
            {
                app.group_file_operations(ui, view, shown, enabled && gesture.is_some());
            }
            workspace::group_bubble(ui, row.origin, |ui| {
                if let Some(file) = &row.file {
                    // File and replacement actions use the same presentation and
                    // the same immutable object/revision checks as the history row.
                    app.group_file_row(ui, view, shown, &row.id, file, enabled && gesture.is_some(), row.reading_point);
                    if let Some((selected, version)) = gesture.map(RevisionSelection::Group).zip(forwarding::room_file_selection(file))
                        && enabled && let Some(action) = revisions::row_actions(ui,
                            egui::Id::new(("reply-open-room-file", app.navigation_epoch)),
                            &row.id, "", None, None, None, Some(version),
                            #[cfg(debug_assertions)] &mut app.qualification)
                    {
                        app.revision_row(&selected, action, &shown.card.title, "");
                    }
                } else {
                    let selection = gesture.map(RevisionSelection::Group);
                    let audience = shown.card.members.iter().filter(|member| !member.local)
                        .map(|member| groups::member_label(view, &member.peer)).collect::<Vec<_>>().join(", ");
                    app.reply_target_text(ui, view, &row.id, &row.text, row.version.as_ref(), row.edit.as_ref(),
                        row.reading_point, selection.as_ref().filter(|_| enabled), &shown.card.title,
                        &format!("Получатели текущего состава · {audience}"));
                }
                let can_react = enabled && app.reply_actions_allowed();
                reactions::show(ui, app.handle.as_ref(), &app.reading, &mut app.reactions,
                    reactions::surface(app.navigation_epoch, app.search.preview().map(|preview| preview.serial), app.replies.open_serial),
                    &row.id, version(&row.id, row.file.is_some(), row.version.as_ref(), !row.waiting),
                    can_react, #[cfg(debug_assertions)] &mut app.qualification);
            });
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn reply_target_text(
        &mut self,
        ui: &mut egui::Ui,
        view: &AccountView,
        event: &str,
        text: &str,
        version: Option<&MessageVersion>,
        edit: Option<&kilogram_first_dialog::composer::EditTarget>,
        point: Option<ReadingPoint>,
        selection: Option<&RevisionSelection>,
        conversation: &str,
        audience: &str,
    ) {
        let text = revisions::visible_text(text, version);
        let response = history_message(ui, text);
        qualify_widget!(self, "reply-target", response);
        self.reading.visible(ui, &response, point);
        if let Some(selection) = selection {
            let offer = self.revisions.shown_offer(event, edit, text);
            if let Some(action) = revisions::row_actions(ui, egui::Id::new(("reply-open", self.navigation_epoch)),
                event, text, version, edit, None, forwarding::text_selection(version),
                #[cfg(debug_assertions)] &mut self.qualification)
            {
                self.revision_row(selection, action, conversation, audience);
            }
            self.revision_editor(ui.ctx(), view, selection, offer.as_ref());
        }
    }
}

#[cfg(all(test, debug_assertions, feature = "verification-reply-fixture"))]
mod tests {
    use super::*;

    #[test]
    fn reply_preview_refused_second_gesture_cannot_adopt_first_reply() -> anyhow::Result<()> {
        let port = ReplyTestPort::new()?;
        let handle = &port.0;
        let target = ReadingTarget::Room([71; 32]);
        let first = ReadingSelection { target, generation: 1 };
        let summary = ReadingSummary {
            target, binding: 24, revision: 1, anchor_revision: 0, cut: 0,
            untracked_history: false, exact_count: 0, overflow: false, exact: Vec::new(),
            first: None, overflow_last: None, anchor: None,
        };
        let result = |text: &str, token: &str| ReplyResult::Preview(Some((ReplyCard {
            text: Zeroizing::new(text.to_owned()), file: false, version: Version::OriginalText,
        }, token.to_owned())));
        port.select(Some(first), Some(summary.clone()));
        let mut ui = ReplyUi { selection: Some(first), ..Default::default() };
        ui.preview_reply(handle, first, 24, "raw-A".into());
        let (serial, _, binding, action) = port.take().ok_or_else(|| anyhow::anyhow!("first admission"))?;
        assert_eq!(binding, 24);
        assert!(matches!(action, ReplyAction::Preview { event } if event == "raw-A"));

        port.while_busy(|| ui.preview_reply(handle, first, 24, "raw-B".into()))?;
        assert_eq!(ui.notice.as_deref(), Some("Проверяю ответ"));
        assert!(port.take().is_none());
        port.finish(serial, first, result("Quote A", "token-A"));
        assert!(ui.completion(handle, first, Some(24)).is_none());
        assert!(ui.open_action("raw-A").is_none() && ui.open_action("raw-B").is_none());

        ui.preview_reply(handle, first, 24, "raw-B".into());
        let (serial, _, _, action) = port.take().ok_or_else(|| anyhow::anyhow!("retry admission"))?;
        assert!(matches!(action, ReplyAction::Preview { event } if event == "raw-B"));
        port.finish(serial, first, result("Quote B", "token-B"));
        let Some((pending, Some(1), ReplyResult::Preview(preview))) = ui.completion(handle, first, Some(24)) else {
            anyhow::bail!("retry result");
        };
        ui.preview_completed(pending, preview);
        assert_eq!(ui.preview.as_ref().and_then(|(_, card)| card.as_ref()).map(|(card, _)| card.text.as_str()), Some("Quote B"));
        assert!(matches!(ui.open_action("raw-B"), Some(ReplyAction::Open { token }) if token == "token-B"));
        assert!(ui.open_action("raw-A").is_none());

        ui.preview_reply(handle, first, 24, "raw-A".into());
        let (serial, _, _, _) = port.take().ok_or_else(|| anyhow::anyhow!("cancelled admission"))?;
        port.select(None, None);
        let returned = ReadingSelection { target, generation: 3 };
        port.select(Some(returned), Some(summary));
        port.finish(serial, first, result("Quote A after cancellation", "token-A"));
        assert!(ui.completion(handle, returned, Some(24)).is_none());
        assert!(ui.open_action("raw-A").is_none() && ui.open_action("raw-B").is_none());
        println!("REPLY_PREVIEW_REFUSAL same_binding_busy=true stale_unshown=true retry_exact_token=true selection_aba_cancelled=true");
        Ok(())
    }
}
