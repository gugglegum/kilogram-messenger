use super::*;
use kilogram_first_dialog::composer::{EditSlot, EditTarget, RevisionResolution};
use kilogram_protocol::revisions_v1::Operation;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct RevisionUi {
    active: Option<String>,
    editor_visible: bool,
    hidden: bool,
    retract: Option<RetractionPreview>,
    editors: BTreeMap<String, (EditSlot, Draft)>,
    history: Option<(kilogram_first_dialog::composer::EditAddress, VersionPage)>,
    notice: Option<String>,
}

#[derive(Clone)]
struct RetractionPreview {
    selection: RevisionSelection,
    message: RevisionOffer,
    conversation: String,
    audience: String,
}

#[derive(Clone)]
pub(super) struct RevisionOffer {
    target: EditTarget,
    text: Zeroizing<String>,
}

#[cfg(debug_assertions)]
impl RevisionUi {
    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub(super) fn buffer(&self) -> Option<(&str, u64, bool)> {
        self.active
            .as_ref()
            .and_then(|key| self.editors.get(key))
            .map(|(_, draft)| {
                (
                    draft.text.as_str(),
                    draft.revision,
                    draft.queued == Some(draft.revision),
                )
            })
    }

    pub(super) fn retraction_preview(&self) -> Option<serde_json::Value> {
        self.retract.as_ref().map(|preview| serde_json::json!({
            "target":preview.message.target, "text":preview.message.text.as_str(),
            "conversation":preview.conversation,"audience":preview.audience,
        }))
    }
}

impl RevisionUi {
    pub(super) fn reading_uncovered(&self) -> bool {
        (!self.editor_visible || self.hidden) && self.history.is_none() && self.retract.is_none()
    }

    pub(super) fn shown_offer(&self, event: &str, edit: Option<&EditTarget>, text: &str) -> Option<RevisionOffer> {
        let target = edit.filter(|target| self.active.as_deref() == Some(event)
            || self.retract.as_ref().is_some_and(|preview| preview.message.target.original == target.original))?;
        Some(RevisionOffer { target: target.clone(), text: Zeroizing::new(text.to_owned()) })
    }
    fn slots(view: Option<&AccountView>) -> &[EditSlot] {
        view.and_then(|view| view.composers.as_ref())
            .filter(|snapshot| snapshot.available)
            .map(|snapshot| snapshot.revisions.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn has_unqueued_edits(&self, view: Option<&AccountView>) -> bool {
        let slots = Self::slots(view);
        // The revision presenter drains accepted Save commands before the
        // document writer flushes. Require a separate choice only for bytes
        // that have not reached that queue.
        self.editors.values().any(|(slot, draft)| {
            draft.queued != Some(draft.revision) && Self::unconfirmed(slots, slot, draft)
        })
    }

    fn retire_saved_editors(&mut self, slots: &[EditSlot], current: &str) {
        self.editors
            .retain(|key, (slot, draft)| key == current || Self::unconfirmed(slots, slot, draft));
    }

    fn unconfirmed(slots: &[EditSlot], slot: &EditSlot, draft: &Draft) -> bool {
        draft.acknowledged != Some(draft.revision)
            && !slots.iter().any(|saved| {
                saved.stamp.store == slot.stamp.store
                    && saved.stamp.slot == slot.stamp.slot
                    && saved.stamp.revision == draft.revision
                    && saved.text.as_str() == draft.text.as_str()
            })
    }
}

pub(super) enum RowAction {
    Open {
        target: EditTarget,
        text: Zeroizing<String>,
        retract: bool,
    },
    History(String),
    Reply(String, kilogram_protocol::replies_v1::Version),
    Forward(String, kilogram_cli::peer_app::ForwardSelection),
}

pub(super) fn visible_text<'a>(original: &'a str, version: Option<&'a MessageVersion>) -> &'a str {
    match version {
        Some(version) if version.retracted => "Сообщение отозвано автором",
        Some(version) => version.text.as_deref().unwrap_or(original),
        None => original,
    }
}

fn version_row(ui: &mut egui::Ui, item: &MessageVersion) -> egui::Response {
    ui.push_id(("revision-version", &item.event), |ui| {
        ui.small(if item.version == 0 {
            "Исходное сообщение".to_owned()
        } else {
            format!("Версия {}", item.version)
        });
        use kilogram_cli::peer_app::HistoryDisposition;
        match item.history_disposition {
            HistoryDisposition::Applied => {}
            HistoryDisposition::WithdrawnByConflict => {
                ui.small("Эта версия перестала действовать после конфликта");
            }
            HistoryDisposition::ConflictEvidence => {
                ui.small("Конфликтующая редакция");
            }
        }
        history_message(ui, visible_text("", Some(item)))
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_workspace_message_menu_identity_tracks_selection_and_visible_predecessor() {
        let selection = egui::Id::new(("direct", 1));
        let initial = MessageVersion {
            event: "original".into(),
            version: 0,
            text: None,
            retracted: false,
            conflict: false,
            history_disposition: HistoryDisposition::Applied,
            delivery: None,
        };
        let revised = MessageVersion { event: "revision".into(), version: 1, ..initial.clone() };
        let old = message_menu_id(selection, "original", Some(&initial), None);
        assert_ne!(old, message_menu_id(selection, "original", Some(&revised), None));
        assert_ne!(old, message_menu_id(selection, "another-original", Some(&initial), None));
        assert_ne!(old, message_menu_id(egui::Id::new(("direct", 2)), "original", Some(&initial), None));
    }

    fn texts<'a>(shape: &'a egui::Shape, output: &mut Vec<&'a str>) {
        match shape {
            egui::Shape::Text(text) => output.push(text.galley.text()),
            egui::Shape::Vec(children) => children.iter().for_each(|child| texts(child, output)),
            _ => {}
        }
    }

    #[test]
    fn message_revisions_conflicting_versions_render_distinct_widgets() -> anyhow::Result<()> {
        let rows: Vec<MessageVersion> = serde_json::from_value(serde_json::json!([
            {"event":"proof-edit","version":1,"text":"Текст конфликтующей правки", "retracted":false,
             "history_disposition":"conflict_evidence"},
            {"event":"proof-retract","version":1,"text":null,"retracted":true,
             "history_disposition":"conflict_evidence"}
        ]))?;
        let mut ids = Vec::new();
        let frame = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ids = rows.iter().map(|row| version_row(ui, row).id).collect();
            });
        });
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        let mut painted = Vec::new();
        frame.shapes.iter().for_each(|shape| texts(&shape.shape, &mut painted));
        assert_eq!(painted.iter().filter(|text| **text == "Конфликтующая редакция").count(), 2);
        assert!(painted.contains(&"Текст конфликтующей правки"));
        assert!(painted.contains(&"Сообщение отозвано автором"));
        Ok(())
    }

    #[test]
    fn revision_history_pagination_renderer_reaches_the_last_proof() -> anyhow::Result<()> {
        let owner_fixture = std::env::var_os("KILOGRAM_REVISION_PAGE_FIXTURE_IN");
        let pages: Vec<VersionPage> = if let Some(path) = &owner_fixture {
            serde_json::from_slice(&std::fs::read(path)?)?
        } else {
            let pages = (0..6).map(|page| {
                let offset = page * 2;
                let rows = (offset..offset + 2).map(|index| serde_json::json!({
                    "event":format!("{index:064x}"), "version":index.min(9),
                    "text":(index < 9).then(|| format!("Version {index}")), "retracted":index >= 9,
                    "history_disposition":match index { 9 => "withdrawn_by_conflict", 10.. => "conflict_evidence", _ => "applied" },
                })).collect::<Vec<_>>();
                serde_json::json!({"original":"original","versions":rows,"next":(page < 5).then_some(offset + 2),
                    "cursor":(page < 5).then(|| format!("{page:064x}")),"conflict":{"present":true}})
            }).collect::<Vec<_>>();
            serde_json::from_value(serde_json::json!(pages))?
        };
        assert_eq!(pages.len(), 6);
        let mut offset = 0;
        let mut events = std::collections::BTreeSet::new();
        let ctx = egui::Context::default();
        for (index, page) in pages.iter().enumerate() {
            assert_eq!(page.original, pages[0].original);
            assert_eq!(page.versions.len(), 2);
            assert!(page.versions.iter().all(|version| events.insert(&version.event)));
            let mut ids = Vec::new();
            let frame = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ids = page.versions.iter().map(|version| version_row(ui, version).id).collect();
                });
            });
            assert_eq!(ids.len(), 2);
            assert_ne!(ids[0], ids[1]);
            if let Some(next) = page.next {
                assert_eq!(next, offset + page.versions.len());
                assert_eq!(page.cursor.as_ref().map(String::len), Some(64));
                offset = next;
                continue;
            }
            assert_eq!(offset, 10);
            assert_eq!(index, 5);
            assert!(page.cursor.is_none());
            assert!(page.versions.iter().all(|version| version.version == 9 && version.retracted
                && version.history_disposition == kilogram_cli::peer_app::HistoryDisposition::ConflictEvidence));
            let mut painted = Vec::new();
            frame.shapes.iter().for_each(|shape| texts(&shape.shape, &mut painted));
            assert_eq!(painted.iter().filter(|text| **text == "Конфликтующая редакция").count(), 2);
            assert_eq!(painted.iter().filter(|text| **text == "Сообщение отозвано автором").count(), 2);
            println!("REVISION_HISTORY_PAGINATION renderer owner_fixture={} rows={} final_event={} distinct_widgets=true no_continuation=true",
                owner_fixture.is_some(), events.len(), page.versions[1].event);
        }
        assert_eq!(events.len(), 12);
        Ok(())
    }
}

pub(super) fn row_actions(
    ui: &mut egui::Ui,
    selection: egui::Id,
    event: &str,
    text: &str,
    version: Option<&MessageVersion>,
    edit: Option<&EditTarget>,
    reply: Option<kilogram_protocol::replies_v1::Version>,
    forward: Option<kilogram_cli::peer_app::ForwardSelection>,
    #[cfg(debug_assertions)] qualification: &mut Option<qualification::Qualification>,
) -> Option<RowAction> {
    if let Some(version) = version {
        if version.conflict {
            ui.small("Две подлинные редакции конфликтуют. Показана общая версия.");
        } else if !version.retracted && version.version > 0 {
            ui.small("Изменено");
        }
    }
    let mut action = None;
    if version.is_some() || edit.is_some() || reply.is_some() || forward.is_some() {
        let file = match forward {
            Some(kilogram_cli::peer_app::ForwardSelection::File { object, revision }) => Some((object, revision)),
            _ => None,
        };
        let menu_id = message_menu_id(selection, event, version, edit).with(file);
        ui.push_id(menu_id, |ui| {
            let menu = ui.menu_button("⋯", |ui| {
                if let Some(selection) = forward {
                    let forward = ui.small_button("Переслать…");
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_mut() {
                        q.record(format!("forward-select:{event}"), &forward);
                    }
                    if forward.clicked() {
                        action = Some(RowAction::Forward(event.to_owned(), selection));
                        ui.close();
                    }
                }
                if let Some(version) = reply {
                    let reply = ui.small_button("Ответить");
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_mut() {
                        q.record(format!("reply-select:{event}"), &reply);
                    }
                    if reply.clicked() {
                        action = Some(RowAction::Reply(event.to_owned(), version));
                        ui.close();
                    }
                }
                if version.is_some() || edit.is_some() {
                    let history = ui.small_button("История изменений");
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_mut() {
                        q.record(format!("revision-history:{event}"), &history);
                    }
                    if history.clicked() {
                        action = Some(RowAction::History(event.to_owned()));
                        ui.close();
                    }
                }
                if let Some(edit) = edit {
                    let modify = ui.add_enabled(
                        edit.version <= kilogram_protocol::revisions_v1::MAX_EDITS,
                        egui::Button::new("Редактировать").small(),
                    );
                    let retract = ui.small_button("Отозвать…");
                    #[cfg(debug_assertions)]
                    if let Some(q) = qualification.as_mut() {
                        q.record(format!("revision-edit:{event}"), &modify);
                        q.record(format!("revision-retract:{event}"), &retract);
                    }
                    if modify.clicked() || retract.clicked() {
                        action = Some(RowAction::Open {
                            target: edit.clone(),
                            text: Zeroizing::new(text.to_owned()),
                            retract: retract.clicked(),
                        });
                        ui.close();
                    }
                }
            });
            let button = menu.response.on_hover_text("Действия с сообщением");
            let _ = &button;
            #[cfg(debug_assertions)]
            if let Some(q) = qualification.as_mut() {
                q.record(format!("revision-actions:{event}"), &button);
            }
        });
    }
    action
}

fn message_menu_id(
    selection: egui::Id,
    event: &str,
    version: Option<&MessageVersion>,
    edit: Option<&EditTarget>,
) -> egui::Id {
    selection.with((
        "revision-row",
        event,
        version.map(|v| (&v.event, v.version, v.retracted, v.conflict)),
        edit.map(|target| (target.predecessor, target.version)),
    ))
}

impl AccountDesktopApp {
    fn request_revision(&mut self, selected: &RevisionSelection, action: RevisionAction) -> bool {
        let Some(handle) = &self.handle else {
            return false;
        };
        match handle.revise(selected, action) {
            Ok(()) => true,
            Err(error) => {
                self.revisions.notice = Some(error.to_string());
                false
            }
        }
    }

    pub(super) fn revision_row(&mut self, selected: &RevisionSelection, action: RowAction,
        conversation: &str, audience: &str) {
        if self.closing
            || self.close_prompt
            || self.input_consumed
            || self.add_open
            || self.decision_open
        {
            return;
        }
        match action {
            RowAction::Reply(event, version) => self.reply_capture(event, version),
            RowAction::Forward(event, version) => self.forward_from(selected, &event, version),
            RowAction::Open {
                target,
                text,
                retract,
            } => {
                if self.request_revision(
                    selected,
                    RevisionAction::Begin {
                        target: target.clone(),
                        text: text.clone(),
                    },
                ) {
                    let key = kilogram_first_dialog::artifact::hex(&target.original.event);
                    self.revisions.active = Some(key.clone());
                    self.revisions.editor_visible = true;
                    self.revisions.retract = retract.then(|| RetractionPreview {
                        selection: selected.clone(),
                        message: RevisionOffer { target, text },
                        conversation: conversation.to_owned(),
                        audience: audience.to_owned(),
                    });
                    self.revisions.hidden = false;
                }
            }
            RowAction::History(event) => {
                self.request_revision(
                    selected,
                    RevisionAction::History {
                        event,
                        offset: 0,
                        cursor: None,
                    },
                );
            }
        }
        self.input_consumed = true;
    }

    pub(super) fn revision_editor(
        &mut self,
        ctx: &egui::Context,
        view: &AccountView,
        selected: &RevisionSelection,
        offer: Option<&RevisionOffer>,
    ) {
        // The last target can outlive its confirmed slot after Close. Only a
        // matching editor drawn for this conversation covers its history.
        self.revisions.editor_visible = false;
        if self.revisions.retract.as_ref().is_some_and(|preview| !preview.selection.same_presentation(selected)) {
            self.revisions.retract = None;
            self.revisions.notice = Some("Переписка или состав изменились. Выберите строку заново для отзыва.".into());
        }
        if let Some((notice, page)) = self
            .handle
            .as_ref()
            .and_then(|handle| handle.take_revision_report(selected))
        {
            self.revisions.notice = notice;
            if let Some(page) = page {
                self.revisions.history = Some((selected.address(), page));
            }
        }
        if let Some((address, page)) = self
            .revisions
            .history
            .clone()
            .filter(|(address, _)| selected.matches(address))
        {
            let mut open = true;
            egui::Window::new("История изменений")
                .id(egui::Id::new("revision-history-window"))
                .open(&mut open)
                .default_width(420.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .show(ui, |ui| {
                            for item in &page.versions {
                                let response = version_row(ui, item);
                                qualify_widget!(
                                    self,
                                    format!("revision-event:{}", item.event),
                                    response
                                );
                                if item.history_disposition == kilogram_cli::peer_app::HistoryDisposition::Applied {
                                    qualify_widget!(self, format!("revision-version:{}:{}", page.original, item.version), response);
                                }
                                if let Some(version) = forwarding::history_selection(item) {
                                    let forward = ui.push_id((&page.original, &item.event, self.navigation_epoch),
                                        |ui| ui.small_button("Переслать эту версию…")).inner;
                                    qualify_widget!(self, format!("forward-version:{}", item.event), forward);
                                    if forward.clicked() && !self.forwarding.open() && !self.input_consumed {
                                        self.forward_from(selected, &page.original, version);
                                    }
                                }
                                if let Some(delivery) = &item.delivery {
                                    if delivery.recipients > 0
                                        && delivery.stored == delivery.recipients
                                    {
                                        let confirmed = ui.small("Доставка события подтверждена");
                                        qualify_widget!(
                                            self,
                                            format!(
                                                "revision-delivered:{}:{}",
                                                page.original, item.version
                                            ),
                                            confirmed
                                        );
                                    } else {
                                        ui.small(format!(
                                            "Квитанций о доставке события {} из {}",
                                            delivery.stored, delivery.recipients
                                        ));
                                    }
                                    if delivery.ended > 0 {
                                        ui.small(format!(
                                            "Доставка завершилась без квитанции у {} получателей",
                                            delivery.ended
                                        ));
                                    }
                                }
                            }
                        });
                    if page.conflict.is_some() {
                        ui.small("Подтверждён конфликт редакций");
                    }
                    if let Some(offset) = page.next {
                        let next = ui.button("Следующие версии");
                        qualify_widget!(self, "revision-history-next", next);
                        if next.clicked() {
                            self.request_revision(
                                selected,
                                RevisionAction::History {
                                    event: page.original.clone(),
                                    offset,
                                    cursor: page.cursor.clone(),
                                },
                            );
                        }
                    }
                    let close = ui.button("Закрыть историю");
                    qualify_widget!(self, "revision-history-close", close);
                    if close.clicked() {
                        self.revisions.history = None;
                    }
                });
            if !open && selected.matches(&address) {
                self.revisions.history = None;
            }
        }
        let slots = RevisionUi::slots(Some(view));
        let slot = if let Some(preview) = &self.revisions.retract {
            slots.iter().find(|slot| selected.matches(&slot.address)
                && slot.target.original == preview.message.target.original)
        } else { slots
            .iter()
            .find(|slot| {
                selected.matches(&slot.address)
                    && self
                        .revisions
                        .active
                        .as_ref()
                        .is_some_and(|key| key == &slot.key())
            })
            .or_else(|| slots.iter().find(|slot| selected.matches(&slot.address))) };
        let Some(saved) = slot else {
            return;
        };
        if self.revisions.hidden {
            egui::Window::new("Сохранённая редакция")
                .id(egui::Id::new("revision-dormant"))
                .show(ctx, |ui| {
                    if ui.button("Открыть редактор").clicked() {
                        self.revisions.hidden = false;
                    }
                });
            return;
        }
        self.revisions.editor_visible = true;
        let key = saved.key();
        self.revisions.retire_saved_editors(slots, &key);
        self.revisions.active = Some(key.clone());
        let mut editor = self
            .revisions
            .editors
            .remove(&key)
            .filter(|(slot, _)| {
                slot.stamp.store == saved.stamp.store && slot.stamp.slot == saved.stamp.slot
            })
            .unwrap_or_else(|| {
                (
                    saved.clone(),
                    Draft {
                        text: Zeroizing::new(saved.text.clone()),
                        revision: saved.stamp.revision,
                        acknowledged: Some(saved.stamp.revision),
                        queued: Some(saved.stamp.revision),
                        ..Draft::default()
                    },
                )
            });
        if saved.stamp.revision > editor.1.revision {
            editor.1.text = Zeroizing::new(saved.text.clone());
            editor.1.revision = saved.stamp.revision;
        }
        editor.1.acknowledged = Some(saved.stamp.revision);
        editor.0.address.clone_from(&saved.address);
        editor.0.target.clone_from(&saved.target);
        editor.0.pending.clone_from(&saved.pending);
        let retraction = self.revisions.retract.clone().filter(|preview| {
            preview.message.target.original == saved.target.original
        });
        let dialog_id = egui::Id::new(("revision-window", saved.stamp.slot));
        let mut open = true;
        let enabled = !self.closing && !self.close_prompt && !self.add_open && !self.decision_open;
        egui::Window::new("Редакция сообщения").id(dialog_id).open(&mut open)
            .default_width(420.0).show(ctx, |ui| {
                if let Some(notice) = &self.revisions.notice { ui.label(safe(notice)); }
                ui.small(format!("Показанная версия {}", saved.target.version.saturating_sub(1)));
                if let Some(preview) = &retraction {
                    ui.label(safe(&preview.conversation));
                    ui.label(safe(&preview.audience));
                    ui.small(format!("Отзываемая версия {}", preview.message.target.version.saturating_sub(1)));
                    egui::ScrollArea::vertical().id_salt("retract-preview").max_height(100.0).show(ui, |ui| {
                        let response = history_message(ui, &preview.message.text);
                        qualify_widget!(self, format!("revision-retract-preview:{key}"), response);
                    });
                    ui.label("В этой переписке появится отметка об отзыве. Исходный текст остаётся в локальной истории версий. Копии, которые уже сохранили участники, останутся у них.");
                } else {
                    let response = ui.add_enabled_ui(enabled, |ui| editor.1.edit(ui, dialog_id.with("body"))).inner;
                    qualify_widget!(self, "revision-editor", response);
                }
                editor.0.stamp.revision = editor.1.revision;
                if editor.1.queued != Some(editor.1.revision) && self.request_revision(selected, RevisionAction::Save {
                    key:key.clone(), stamp:editor.0.stamp, text:editor.1.text.clone(),
                }) { editor.1.queued = Some(editor.1.revision); }
                let pending = editor.0.pending.as_ref();
                let status = pending.map(|original| original.state);
                if let Some(status) = status {
                    let label = match status {
                        RevisionResolution::Unknown => "Результат не подтверждён. Исходный запрос сохранён.",
                        RevisionResolution::Absent => "Редакция не принята. Доступен явный повтор исходного запроса.",
                        RevisionResolution::Queued => "Редакция сохранена в очереди этого устройства.",
                        RevisionResolution::Event(_) => "Редакция в локальной истории. Подтверждение доставки проверяется отдельно.",
                        RevisionResolution::Terminal => "Версия изменилась до отправки. Редакция не стала сообщением.",
                    };
                    let response = ui.label(label);
                    qualify_widget!(self, "revision-status", response);
                }
                let clean = editor.1.acknowledged == Some(editor.1.revision);
                if retraction.is_none() && let Some(offer) = offer.filter(|offer| saved.can_continue_to(&selected.address(), &offer.target)) {
                    ui.small(format!("Текущая версия {}", offer.target.version.saturating_sub(1)));
                    egui::ScrollArea::vertical().id_salt("continuation-preview").max_height(70.0).show(ui, |ui| {
                        history_message(ui, &offer.text);
                    });
                    let resume = ui.add_enabled(enabled && clean, egui::Button::new("Продолжить правку текущей версии"));
                    qualify_widget!(self, "revision-continue", resume);
                    if resume.clicked() {
                        self.request_revision(selected, RevisionAction::Continue { expected: saved.clone(), target: offer.target.clone() });
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if status.is_none() {
                        let retract = retraction.is_some();
                        let current = retraction.as_ref().is_none_or(|preview| {
                            saved.target == preview.message.target && offer.is_some_and(|shown| shown.target == preview.message.target)
                        });
                        let submit = ui.add_enabled(enabled && current && (retract || !editor.1.text.trim().is_empty()),
                            egui::Button::new(if retract { "Подтвердить отзыв" } else { "Сохранить редакцию" }));
                        qualify_widget!(self, if retract { "revision-confirm-retract" } else { "revision-submit" }, submit);
                        if submit.clicked() && editor.1.queued == Some(editor.1.revision) {
                            let operation = if retract { Operation::Retract } else { Operation::Edit(editor.1.text.as_str().to_owned()) };
                            let selection = retraction.as_ref().map_or(selected, |preview| &preview.selection);
                            self.request_revision(selection, RevisionAction::Submit { slot:editor.0.clone(), operation });
                        }
                    }
                    if matches!(status, Some(RevisionResolution::Unknown | RevisionResolution::Queued | RevisionResolution::Absent)) {
                        let check = ui.add_enabled(enabled, egui::Button::new("Проверить редакцию"));
                        qualify_widget!(self, "revision-inspect", check);
                        if check.clicked() { self.request_revision(selected, RevisionAction::Inspect(editor.0.clone())); }
                    }
                    if status == Some(RevisionResolution::Absent) {
                        let retry = ui.add_enabled(enabled, egui::Button::new("Повторить исходную редакцию"));
                        qualify_widget!(self, "revision-retry", retry);
                        if retry.clicked() {
                            self.request_revision(selected, RevisionAction::Retry(editor.0.clone()));
                        }
                    }
                    if status.is_none_or(|status| !matches!(status, RevisionResolution::Unknown | RevisionResolution::Queued)) {
                        let label = if pending.is_some_and(|original| original.stamp != editor.0.stamp) {
                            "Удалить черновик редакции"
                        } else if status.is_none() {
                            "Отменить редакцию"
                        } else {
                            "Закрыть редактор"
                        };
                        let close = ui.add_enabled(enabled && clean, egui::Button::new(label));
                        qualify_widget!(self, "revision-close", close);
                        if close.clicked() { self.request_revision(selected, RevisionAction::Close { key:key.clone(),stamp:editor.0.stamp }); }
                    }
                });
                if !clean {
                    ui.small("Сохранение текста редакции ещё не подтверждено");
                    if ui.add_enabled(enabled, egui::Button::new("Сохранить текст редакции на устройстве")).clicked() {
                        editor.1.queued = None;
                    }
                }
            });
        if !open {
            self.revisions.hidden = true;
            self.revisions.retract = None;
        }
        self.revisions.editors.insert(key, editor);
    }
}
