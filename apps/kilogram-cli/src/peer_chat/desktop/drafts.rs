//! Memory-only facade admission; all protection/filesystem work belongs to the
//! retained account's joined composer service.
use super::*;
use kilogram_first_dialog::composer::{Capture, Handle, Slot, Ticket};

impl Port {
    pub(in crate::peer_chat) fn install_composers(&self, handle: Handle) -> Result<()> {
        let mut slot = self
            .composers
            .lock()
            .map_err(|_| anyhow::anyhow!("Composer presenter ownership"))?;
        ensure!(slot.is_none(), "Composer already installed");
        *slot = Some(handle);
        drop(slot);
        self.refresh_composers();
        Ok(())
    }
    fn composer_handle(&self) -> Result<Handle> {
        self.composers
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Сохранение занято; текст пока только в окне"))?
            .clone()
            .context("Черновики ещё открываются")
    }
    pub(in crate::peer_chat) fn refresh_composers(&self) {
        let Some(handle) = self.composers.lock().ok().and_then(|h| h.clone()) else {
            return;
        };
        let Some(snapshot) = handle.snapshot() else {
            return;
        };
        // Called only by the account/IO worker, never the render path. Publish
        // before returning an original-acceptance reply, without dropping ACKs
        // on transient presenter contention. A late install callback cannot
        // replace a newer snapshot/error with an older one.
        self.update(|s| {
            if s.view
                .composers
                .as_ref()
                .is_none_or(|old| old.observation <= snapshot.observation)
            {
                s.view.composers = Some(snapshot);
            }
        });
    }
    pub(in crate::peer_chat) fn action_capture(
        &self,
        action: Option<u64>,
    ) -> Result<Option<Capture>> {
        let Some(id) = action else { return Ok(None) };
        let installed = self
            .composers
            .lock()
            .map_err(|_| anyhow::anyhow!("Draft ownership"))?
            .is_some();
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Original action unavailable"))?;
        let original = state
            .send_refs
            .get(&id)
            .context("Исходное действие недоступно; новая отправка не создана")?;
        ensure!(
            !installed || !original.new_message || original.reference.capture.is_some(),
            "Неизвестная привязка черновика; новая отправка не создана"
        );
        Ok(original.reference.capture.clone())
    }
}
impl AppHandle {
    pub fn check_draft_storage(&self) -> Result<Ticket> {
        self.scope(&self.port.scope)?;
        self.port.composer_handle()?.begin_reconcile()
    }
    pub fn show_unbound(&self) -> Result<()> {
        self.revoke_views()?;
        self.port.try_update(|s| {
            s.preferred_contact = None;
            s.preferred_context = None;
            s.explicit_unbound = true;
            s.view.selected = None;
        })
    }
    pub fn draft_reference(&self, shown: &Slot) -> Result<DraftRef> {
        self.scope(&self.port.scope)?;
        let state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Черновик ещё открывается"))?;
        let snapshot = state
            .view
            .composers
            .as_ref()
            .filter(|s| s.available)
            .context("Черновики недоступны; текст пока только в окне")?;
        let actual = snapshot
            .slot(shown.key())
            .context("Черновик другой переписки")?;
        ensure!(
            actual.binding == shown.binding
                && actual.stamp.store == shown.stamp.store
                && actual.stamp.slot == shown.stamp.slot,
            "Черновик изменился"
        );
        Ok(DraftRef {
            scope: self.port.scope.clone(),
            binding: shown.binding.clone(),
            stamp: shown.stamp,
        })
    }
    fn validate_draft(&self, reference: &DraftRef) -> Result<()> {
        self.scope(&reference.scope)?;
        let state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Черновик занят"))?;
        let snapshot = state
            .view
            .composers
            .as_ref()
            .filter(|s| s.available)
            .context("Черновики недоступны; текст пока только в окне")?;
        let actual = snapshot
            .slot(reference.key())
            .context("Черновик другой переписки")?;
        ensure!(
            actual.binding == reference.binding
                && actual.stamp.store == reference.stamp.store
                && actual.stamp.slot == reference.stamp.slot,
            "Устаревший черновик"
        );
        Ok(())
    }
    pub fn save_draft(
        &self,
        reference: &DraftRef,
        revision: u64,
        text: Zeroizing<String>,
    ) -> Result<()> {
        self.save_draft_value(reference, revision, text, None)
    }

    pub fn save_draft_value(&self, reference: &DraftRef, revision: u64, text: Zeroizing<String>,
        reply: Option<kilogram_protocol::replies_v1::CapturedTarget>) -> Result<()> {
        self.validate_draft(reference)?;
        self.port.composer_handle()?.save_value(
            reference.binding.clone(),
            reference.stamp(revision),
            text,
            reply,
        )
    }
    pub fn flush_drafts(&self, writes: Vec<DraftWrite>) -> Result<Ticket> {
        let mut keys = std::collections::BTreeSet::new();
        for w in &writes {
            self.validate_draft(&w.reference)?;
            ensure!(keys.insert(w.reference.key()), "Duplicate draft flush");
        }
        let handle = self.port.composer_handle()?;
        let mut edits = Vec::new();
        for w in writes {
            let stamp = w.reference.stamp(w.revision);
            edits.push(kilogram_first_dialog::composer::Edit {
                binding: w.reference.binding,
                stamp,
                text: w.text,
                reply: w.reply,
            });
        }
        handle.begin_flush_edits(edits)
    }
    pub fn discard_draft(&self, reference: &DraftRef, revision: u64) -> Result<Ticket> {
        self.validate_draft(reference)?;
        self.port
            .composer_handle()?
            .begin_discard(reference.binding.clone(), reference.stamp(revision))
    }
    /// Only a removed relationship's exact displayed slot can free capacity.
    /// Expired/current contacts are still current, not dormant.
    pub fn retire_dormant_draft(&self, reference: &DraftRef, revision: u64) -> Result<Ticket> {
        self.validate_draft(reference)?;
        let binding = reference
            .binding
            .as_ref()
            .context("Unbound draft cannot retire")?;
        let state = self
            .port
            .state
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Черновик занят"))?;
        ensure!(
            !state
                .view
                .contacts
                .iter()
                .flat_map(|c| &c.conversations)
                .any(|c| c.choice.draft_binding() == *binding),
            "Переписка ещё существует; черновик не удалён"
        );
        self.port
            .composer_handle()?
            .begin_retire(binding.clone(), reference.stamp(revision))
    }
    pub fn transfer_unbound(
        &self,
        source: DraftWrite,
        target: &PresentedTarget,
        destination: DraftWrite,
    ) -> Result<Ticket> {
        self.validate_draft(&source.reference)?;
        self.validate_draft(&destination.reference)?;
        self.scope(&target.offer.scope)?;
        ensure!(
            source.reference.binding.is_none()
                && source.reply.is_none() && destination.reply.is_none()
                && target.frame != 0
                && self.ui.prompts.selection.is_current(&target.offer.target),
            "Переписка не показана; перенос не выполнен"
        );
        let binding = destination
            .reference
            .binding
            .as_ref()
            .context("Нет адресата черновика")?;
        ensure!(
            *binding == target.offer.target.binding.draft_binding(),
            "Другой адресат переноса"
        );
        let handle = self.port.composer_handle()?;
        let source_stamp = source.reference.stamp(source.revision);
        let destination_stamp = destination.reference.stamp(destination.revision);
        handle.save(source.reference.binding, source_stamp, source.text)?;
        handle.save(
            destination.reference.binding.clone(),
            destination_stamp,
            destination.text.clone(),
        )?;
        handle.begin_transfer(
            source_stamp,
            Capture {
                binding: binding.clone(),
                stamp: destination_stamp,
                reply: None,
            },
            destination.text,
        )
    }
    pub(super) fn capture_draft(
        &self,
        binding: &decision::selection::Binding,
        revision: u64,
        text: &str,
        reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
    ) -> Result<Capture> {
        let stable = binding.draft_binding();
        let state = self.port.lock_send_presentation()?;
        let snapshot = state
            .view
            .composers
            .as_ref()
            .filter(|s| s.available)
            .context("Черновик ещё не открыт; отправка не создана")?;
        let slot = snapshot
            .slot(&stable.context)
            .context("Черновик ещё не открыт; отправка не создана")?;
        ensure!(
            slot.binding.as_ref() == Some(&stable),
            "Черновик другого адресата"
        );
        ensure!(
            revision > slot.stamp.revision || revision == slot.stamp.revision && slot.text == text && slot.reply == reply,
            "Текст изменился или уже сохранён как отправка; новый запрос не создан"
        );
        Ok(Capture {
            binding: stable,
            stamp: kilogram_first_dialog::composer::Stamp {
                revision,
                ..slot.stamp
            },
            reply,
        })
    }
}
