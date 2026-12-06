use super::*;

pub(super) struct DraftAction {
    ticket: DraftTicket,
    versions: Vec<(String, DraftStamp)>,
    retired: Option<(String, DraftStamp)>,
}
impl AccountDesktopApp {
    pub(super) fn sync_drafts(&mut self) {
        let Some(snapshot) = self.view.as_ref().and_then(|v| v.composers.clone()) else {
            return;
        };
        self.unbound.persistence_expected = true;
        for draft in self.drafts.values_mut() {
            draft.persistence_expected = true;
        }
        if snapshot.loading {
            return;
        }
        if !snapshot.available {
            for draft in std::iter::once(&mut self.unbound).chain(self.drafts.values_mut()) {
                draft.save_problem =
                    Some(snapshot.problem.clone().unwrap_or_else(|| {
                        "Черновики недоступны; сохранение не подтверждено".into()
                    }));
            }
            return;
        }
        let Some(handle) = &self.handle else { return };
        for slot in &snapshot.slots {
            let key = slot.key().to_owned();
            let draft = if key == kilogram_first_dialog::composer::UNBOUND {
                &mut self.unbound
            } else {
                if !self.drafts.contains_key(&key) && self.drafts.len() >= snapshot.context_capacity {
                    continue;
                }
                self.drafts.entry(key.clone()).or_default()
            };
            draft.persistence_expected = true;
            if draft
                .context
                .as_ref()
                .is_some_and(|c| slot.binding.as_ref() != Some(c))
            {
                let scoped_successor = draft.context.as_ref().zip(slot.binding.as_ref()).is_some_and(|(old, next)| {
                    old.same_conversation(next) && self.view.as_ref().is_some_and(|view| {
                        view.contacts.iter().flat_map(|contact| &contact.conversations)
                            .any(|conversation| conversation.scoped && conversation.choice.draft_binding() == *next)
                    })
                }) && draft.reference.as_ref().is_none_or(|reference| {
                    let old = reference.stamp(draft.revision);
                    old.store == slot.stamp.store && old.slot != slot.stamp.slot
                });
                if !scoped_successor {
                    draft.save_problem =
                        Some("Сохранена другая привязка переписки; текст не перенесён".into());
                    continue;
                }
                let Ok(reference) = handle.draft_reference(slot) else { continue; };
                if draft.revision == 0 || draft.acknowledged == Some(draft.revision) {
                    draft.text = Zeroizing::new(slot.text.clone());
                    draft.reply = slot.reply;
                    draft.revision = slot.stamp.revision;
                    draft.acknowledged = Some(draft.revision);
                    draft.queued = Some(draft.revision);
                } else {
                    let Some(next) = draft.revision.max(slot.stamp.revision).checked_add(1) else {
                        draft.save_problem = Some("Счётчик черновика исчерпан".into());
                        continue;
                    };
                    draft.revision = next;
                    draft.acknowledged = None;
                    draft.queued = None;
                }
                draft.context = slot.binding.clone();
                draft.reference = Some(reference);
                draft.save_problem = None;
            }
            if draft.reference.is_none() {
                if draft.revision != 0
                    && (draft.text.as_str() != slot.text.as_str() || draft.reply != slot.reply)
                    && (!slot.text.is_empty() || slot.reply.is_some())
                {
                    draft.save_problem =
                        Some("Сохранённый черновик не заменён новым текстом из окна".into());
                    continue;
                }
                let Ok(reference) = handle.draft_reference(slot) else {
                    continue;
                };
                if draft.revision == 0 {
                    draft.text = Zeroizing::new(slot.text.clone());
                    draft.reply = slot.reply;
                    draft.revision = slot.stamp.revision;
                    draft.acknowledged = Some(draft.revision);
                    draft.queued = Some(draft.revision);
                } else {
                    let Some(next) = draft.revision.max(slot.stamp.revision).checked_add(1) else {
                        draft.save_problem = Some("Счётчик черновика исчерпан".into());
                        continue;
                    };
                    draft.revision = next;
                    draft.acknowledged = None;
                    draft.queued = None;
                }
                draft.reference = Some(reference);
                draft.context = slot.binding.clone();
            }
            let Some(reference) = &draft.reference else {
                continue;
            };
            let current = reference.stamp(draft.revision);
            if current.store != slot.stamp.store || current.slot != slot.stamp.slot {
                draft.save_problem =
                    Some("Привязка черновика изменилась; текст остаётся в окне".into());
                continue;
            }
            if let Some(clear) = &slot.clear
                && current == clear.stamp
                && slot.stamp == current
                && slot.text.is_empty()
                && slot.reply.is_none()
                && self
                    .pending
                    .get(&key)
                    .is_some_and(|p| p.reference().confirms_draft_clear(clear))
            {
                draft.text.zeroize();
                draft.reply = None;
                draft.acknowledged = Some(draft.revision);
                draft.queued = Some(draft.revision);
                draft.save_problem = None;
            } else if slot.stamp == current && slot.text.as_str() == draft.text.as_str() && slot.reply == draft.reply {
                draft.acknowledged = Some(draft.revision);
                draft.queued = Some(draft.revision);
                draft.save_problem = None;
            } else if slot.stamp.revision > draft.revision
                && draft.acknowledged == Some(draft.revision)
            {
                // This unchanged editor was already saved. Load the later
                // canonical result of our serialized discard/transfer, also
                // after exact-successor reconciliation of its lost reply.
                draft.text = Zeroizing::new(slot.text.clone());
                draft.reply = slot.reply;
                draft.revision = slot.stamp.revision;
                draft.acknowledged = Some(draft.revision);
                draft.queued = Some(draft.revision);
                draft.save_problem = None;
            } else if slot.stamp.revision >= draft.revision
                && draft.acknowledged != Some(draft.revision)
            {
                // A late local/IME edit can collide with the revision reserved
                // by the system operation. Keep its body and give it a NEW
                // version; never pretend the different canonical body saved it.
                draft.advance_after_fence(slot.stamp.revision);
            } else if snapshot.problem.is_some() {
                draft.save_problem = snapshot.problem.clone();
            }
        }
    }
    pub(super) fn publish_drafts(&mut self) {
        if self.closing {
            return;
        }
        let Some(handle) = &self.handle else { return };
        for draft in std::iter::once(&mut self.unbound).chain(self.drafts.values_mut()) {
            let Some(reference) = &draft.reference else {
                continue;
            };
            if draft.acknowledged == Some(draft.revision) || draft.queued == Some(draft.revision) {
                continue;
            }
            match handle.save_draft_value(reference, draft.revision, draft.text.clone(), draft.reply) {
                Ok(()) => {
                    draft.queued = Some(draft.revision);
                    draft.save_problem = None;
                }
                Err(e) => draft.save_problem = Some(e.to_string()),
            }
        }
    }
    fn write(draft: &Draft) -> Result<DraftWrite, String> {
        Ok(DraftWrite {
            reference: draft.reference.clone().ok_or_else(|| {
                "Черновик пока только в окне; сохранение не подтверждено".to_owned()
            })?,
            revision: draft.revision,
            text: draft.text.clone(),
            reply: draft.reply,
        })
    }
    pub(super) fn start_transfer(&mut self, key: &str) {
        if self.input_consumed || self.draft_action.is_some() || self.close_prompt || self.closing {
            return;
        }
        self.input_consumed = true;
        let outcome = (|| -> Result<DraftAction, String> {
            let handle = self.handle.as_ref().ok_or("Аккаунт не открыт")?;
            let target = self
                .gesture_target
                .as_ref()
                .filter(|t| t.key() == key)
                .ok_or("Переписка не показана")?;
            let source = Self::write(&self.unbound)?;
            let destination = Self::write(self.drafts.get(key).ok_or("Черновик ещё открывается")?)?;
            let versions = vec![
                (
                    source.reference.key().into(),
                    source.reference.stamp(source.revision),
                ),
                (
                    destination.reference.key().into(),
                    destination.reference.stamp(destination.revision),
                ),
            ];
            let ticket = handle
                .transfer_unbound(source, target, destination)
                .map_err(|e| e.to_string())?;
            Ok(DraftAction {
                ticket,
                versions,
                retired: None,
            })
        })();
        match outcome {
            Ok(action) => self.draft_action = Some(action),
            Err(e) => self.problem = Some(e),
        }
    }
    pub(super) fn save_current_draft(&mut self, key: Option<&str>) {
        if self.input_consumed || self.draft_action.is_some() || self.close_prompt || self.closing {
            return;
        }
        self.input_consumed = true;
        let result = (|| -> Result<DraftTicket, String> {
            let handle = self.handle.as_ref().ok_or("Аккаунт не открыт")?;
            let draft = if let Some(key) = key {
                self.drafts.get(key).ok_or("Черновик ещё открывается")?
            } else {
                &self.unbound
            };
            handle
                .flush_drafts(vec![Self::write(draft)?])
                .map_err(|e| e.to_string())
        })();
        match result {
            Ok(ticket) => {
                self.draft_action = Some(DraftAction {
                    ticket,
                    versions: vec![],
                    retired: None,
                })
            }
            Err(e) => self.problem = Some(e),
        }
    }
    pub(super) fn dormant_drafts(&mut self, ui: &mut egui::Ui, view: &AccountView) {
        let keys = self
            .drafts
            .iter()
            .filter(|(_, d)| {
                d.context.as_ref().is_some_and(|binding| {
                    !view
                        .contacts
                        .iter()
                        .flat_map(|c| &c.conversations)
                        .any(|c| c.choice.draft_binding() == *binding)
                })
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        if keys.is_empty() {
            return;
        }
        let mut retire = None;
        let panel = ui.collapsing("Прежние черновики", |ui| {
            ui.small("Переписки больше нет. Текст не переносится к другому собеседнику. Удаление освобождает место для нового черновика.");
            egui::ScrollArea::vertical().id_salt("dormant-drafts").max_height(180.0).show(ui, |ui| { for key in keys {
                let Some(draft) = self.drafts.get(&key) else { continue };
                ui.group(|ui| {
                    egui::ScrollArea::vertical().id_salt(("dormant-body", &key)).max_height(96.0).show(ui, |ui| { ui.label(draft.text.as_str()); });
                    ui.small(draft.status());
                    let button = ui.push_id(("retire-draft", &key, draft.reference.as_ref().map(|r| { let s=r.stamp(draft.revision); (s.store,s.slot,s.revision) })), |ui|
                        ui.add_enabled(!self.closing && !self.close_prompt && !self.input_consumed && self.draft_action.is_none(), egui::Button::new(if draft.reference.is_some() {"Удалить прежний черновик"} else {"Убрать текст только из окна"}))).inner;
                    qualify_widget!(self, format!("draft-retire:{key}"), button);
                    if button.clicked() { retire = Some(key.clone()); }
                });
            }});
        });
        qualify_widget!(self, "draft-dormant-open", panel.header_response);
        if let Some(key) = retire {
            self.retire_draft(&key);
        }
    }
    fn retire_draft(&mut self, key: &str) {
        if self.input_consumed || self.closing || self.close_prompt || self.draft_action.is_some() {
            return;
        }
        self.input_consumed = true;
        let Some(draft) = self.drafts.get(key) else {
            return;
        };
        // A purely volatile orphan has no durable slot to delete.
        if draft.reference.is_none() {
            self.drafts.remove(key);
            return;
        }
        let outcome = (|| -> Result<DraftAction, String> {
            let handle = self.handle.as_ref().ok_or("Аккаунт не открыт")?;
            let write = Self::write(draft)?;
            handle
                .save_draft_value(&write.reference, write.revision, write.text, write.reply)
                .map_err(|e| e.to_string())?;
            let ticket = handle
                .retire_dormant_draft(&write.reference, write.revision)
                .map_err(|e| e.to_string())?;
            Ok(DraftAction {
                ticket,
                versions: vec![],
                retired: Some((key.into(), write.reference.stamp(write.revision))),
            })
        })();
        match outcome {
            Ok(action) => self.draft_action = Some(action),
            Err(e) => self.problem = Some(e),
        }
    }
    pub(super) fn discard_current_draft(&mut self, key: Option<&str>) {
        if self.input_consumed || self.draft_action.is_some() || self.close_prompt || self.closing {
            return;
        }
        self.input_consumed = true;
        let outcome = (|| -> Result<DraftAction, String> {
            let handle = self.handle.as_ref().ok_or("Аккаунт не открыт")?;
            let draft = if let Some(key) = key {
                self.drafts.get(key).ok_or("Черновик не открыт")?
            } else {
                &self.unbound
            };
            let write = Self::write(draft)?;
            let versions = vec![(
                write.reference.key().into(),
                write.reference.stamp(write.revision),
            )];
            // Commit the currently displayed edit before exact deletion. Both
            // operations stay in the same service; no plaintext temp/export.
            handle
                .save_draft_value(&write.reference, write.revision, write.text, write.reply)
                .map_err(|e| e.to_string())?;
            let ticket = handle
                .discard_draft(&write.reference, write.revision)
                .map_err(|e| e.to_string())?;
            Ok(DraftAction {
                ticket,
                versions,
                retired: None,
            })
        })();
        match outcome {
            Ok(action) => self.draft_action = Some(action),
            Err(e) => self.problem = Some(e),
        }
    }
    pub(super) fn poll_draft_operations(&mut self) {
        if let Some(result) = self.draft_action.as_ref().and_then(|a| a.ticket.poll()) {
            if let Some(action) = self.draft_action.take() {
                match result {
                    Ok(()) => {
                        // Exact retirement is already durably acknowledged.
                        // A replacement epoch may exist by the next snapshot;
                        // only this unchanged old editor is being removed.
                        if let Some((key, expected)) = action.retired {
                            if self.drafts.get(&key).is_some_and(|d| {
                                d.reference
                                    .as_ref()
                                    .is_some_and(|r| r.stamp(d.revision) == expected)
                            }) {
                                self.drafts.remove(&key);
                            }
                        }
                        let snapshot = self
                            .handle
                            .as_ref()
                            .and_then(AppHandle::view)
                            .and_then(|v| v.composers);
                        if let Some(snapshot) = snapshot {
                            for (key, expected) in action.versions {
                                let Some(slot) = snapshot.slot(&key) else {
                                    continue;
                                };
                                let draft = if key == kilogram_first_dialog::composer::UNBOUND {
                                    &mut self.unbound
                                } else {
                                    let Some(d) = self.drafts.get_mut(&key) else {
                                        continue;
                                    };
                                    d
                                };
                                if draft
                                    .reference
                                    .as_ref()
                                    .is_some_and(|r| r.stamp(draft.revision) == expected)
                                    && expected.revision.checked_add(1) == Some(slot.stamp.revision)
                                    && expected.store == slot.stamp.store
                                    && expected.slot == slot.stamp.slot
                                {
                                    draft.text = Zeroizing::new(slot.text.clone());
                                    draft.reply = slot.reply;
                                    draft.revision = slot.stamp.revision;
                                    draft.acknowledged = Some(draft.revision);
                                    draft.queued = Some(draft.revision);
                                    draft.save_problem = None;
                                }
                            }
                        }
                    }
                    Err(e) => self.problem = Some(e),
                }
            }
            if self.close_after_draft_action {
                self.close_after_draft_action = false;
                self.start_close_save();
            }
        }
        if let Some(result) = self.draft_close.as_ref().and_then(DraftTicket::poll) {
            self.draft_close = None;
            let reconciling = self.draft_close_reconciling;
            self.draft_close_reconciling = false;
            match result {
                Ok(()) if reconciling => self.start_close_save(),
                Ok(()) => {
                    self.draft_flush_confirmed = true;
                    self.initiate_close();
                }
                Err(e) => {
                    self.draft_close_error = Some(e);
                    self.close_prompt = true;
                }
            }
        }
    }
    pub(super) fn start_close_save(&mut self) {
        if self.draft_close.is_some() {
            return;
        }
        self.close_prompt = true;
        self.draft_explicit_unsaved = false;
        if self.revisions.has_unqueued_edits(self.view.as_ref()) {
            self.draft_close_error = Some("Сохранение текста редакции ещё не подтверждено".into());
            return;
        }
        if self.groups.has_dirty_drafts(self.view.as_ref()) {
            self.draft_close_error = Some("Последняя правка в группе ещё не подтверждена".into());
            return;
        }
        let retry = self.draft_close_error.is_some();
        self.draft_close_error = None;
        if self.draft_action.is_some() {
            self.close_after_draft_action = true;
            return;
        }
        if retry {
            // Explicit retry first reconciles ONLY the retained predecessor or
            // attempted successor. Never write into an unknown replacement.
            match self
                .handle
                .as_ref()
                .ok_or_else(|| "Аккаунт не открыт".to_owned())
                .and_then(|h| h.check_draft_storage().map_err(|e| e.to_string()))
            {
                Ok(ticket) => {
                    self.draft_close_reconciling = true;
                    self.draft_close = Some(ticket);
                }
                Err(error) => self.draft_close_error = Some(error),
            }
            return;
        }
        if self.unbound.reference.is_none()
            && self.unbound.is_empty()
            && self
                .drafts
                .values()
                .all(|d| d.reference.is_none() && !d.has_value())
        {
            self.initiate_close();
            return;
        }
        let result = (|| -> Result<DraftTicket, String> {
            let handle = self.handle.as_ref().ok_or("Аккаунт не открыт")?;
            let mut writes = Vec::new();
            for draft in std::iter::once(&self.unbound).chain(self.drafts.values()) {
                if draft.reference.is_some() {
                    writes.push(Self::write(draft)?);
                } else if draft.has_value() {
                    return Err("Есть текст только в окне; его сохранение не подтверждено".into());
                }
            }
            handle.flush_drafts(writes).map_err(|e| e.to_string())
        })();
        match result {
            Ok(ticket) => self.draft_close = Some(ticket),
            Err(e) => self.draft_close_error = Some(e),
        }
    }
    pub(super) fn cancel_draft_close(&mut self) {
        self.draft_flush_confirmed = false;
        self.draft_explicit_unsaved = false;
        self.draft_close = None;
        self.draft_close_reconciling = false;
        self.close_after_draft_action = false;
        self.close_prompt = false;
        self.draft_close_error = None;
        if let Some(choice) = self.close_return.take() {
            self.choose(&choice);
        }
    }
    pub(super) fn has_dirty_drafts(&self) -> bool {
        self.revisions.has_unqueued_edits(self.view.as_ref()) || std::iter::once(&self.unbound)
            .chain(self.drafts.values())
            .any(|draft| {
                if draft.reference.is_some() {
                    draft.acknowledged != Some(draft.revision) || draft.save_problem.is_some()
                } else {
                    draft.has_value()
                }
            })
    }
    pub(super) fn check_draft_storage(&mut self) {
        if self.draft_action.is_some() {
            return;
        }
        match self
            .handle
            .as_ref()
            .ok_or_else(|| "Аккаунт не открыт".to_owned())
            .and_then(|h| h.check_draft_storage().map_err(|e| e.to_string()))
        {
            Ok(ticket) => {
                self.draft_action = Some(DraftAction {
                    ticket,
                    versions: vec![],
                    retired: None,
                })
            }
            Err(error) => self.problem = Some(error),
        }
    }
}
