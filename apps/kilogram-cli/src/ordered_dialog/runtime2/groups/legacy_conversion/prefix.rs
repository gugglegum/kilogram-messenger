//! A Legacy channel can leave its old epoch only on a complete signed prefix.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

pub(in crate::ordered_dialog::runtime2) struct PendingPrefixReceipt {
    displayed: Id,
    receipt: Signed<conversion::LegacyPrefixSeen>,
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2::groups) fn legacy_prefix_receipt(
        &mut self, room: Id, displayed: Id,
    ) -> Result<Option<Signed<conversion::LegacyPrefixSeen>>> {
        let Some(pending) = self.legacy_prefix_receipts.get(&room) else { return Ok(None); };
        if pending.displayed != displayed {
            return Ok(None);
        }
        let receipt = pending.receipt.clone();
        let (record, _) = self.legacy_prefix_approval(room, displayed)?;
        ensure!(record.head == receipt.data.parent && record.local.as_ref().is_some_and(|leaf|
            leaf.data.id == receipt.data.leaf), "Квитанция относится к другому месту читателя");
        Ok(Some(receipt))
    }

    pub(super) fn seal_legacy_conversion_prefix(
        &mut self, room: Id, displayed: Id,
    ) -> Result<Signed<channel::EpochPrefix>> {
        let (record, vote) = self.legacy_prefix_approval(room, displayed)?;
        let local = self.group_self()?;
        ensure!(record.creator() == local && record.local.as_ref().is_some_and(|own| own.data.peer == local),
            "Префикс подтверждает действующий издатель");
        let exact = self.repository.channel_epoch(room, record.head)?;
        let checked = vote.plan.check(record.opening()?, record.head, &record.roster)?;
        let signed = checked.legacy_channel_prefix(exact.positions, &self.group_signer(room)?)?;
        ensure!(exact.prefix.as_ref().is_none_or(|known| known == &signed), "Уже принято другое решение о префиксе");
        Ok(signed)
    }

    pub(in crate::ordered_dialog::runtime2::groups) fn confirm_legacy_conversion_prefix(
        &mut self, room: Id, displayed: Id, prefix: &Signed<channel::EpochPrefix>,
    ) -> Result<Signed<conversion::LegacyPrefixSeen>> {
        let (record, vote) = self.legacy_prefix_approval(room, displayed)?;
        let local = record.local.as_ref().context("Действующее место читателя недоступно")?;
        ensure!(local.data.peer == self.group_self()? && record.creator() != local.data.peer,
            "Требуется действующий читатель");
        let existing = self.repository.channel_epoch(room, record.head)?;
        ensure!(existing.prefix.as_ref().is_none_or(|known| known == prefix), "Уже принято другое решение о префиксе");
        let checked = vote.plan.check(record.opening()?, record.head, &record.roster)?;
        let receipt = checked.confirm_legacy_prefix(prefix, local.data.id, &existing.positions, &self.group_signer(room)?)?;
        if self.legacy_prefix_receipts.len() == store::RECORD_LIMIT && !self.legacy_prefix_receipts.contains_key(&room) {
            let records = self.repository.group_records()?;
            self.legacy_prefix_receipts.retain(|id, pending| records.iter().any(|record|
                record.id() == *id && record.phase == Phase::Active && record.head == pending.receipt.data.parent));
        }
        ensure!(self.legacy_prefix_receipts.contains_key(&room) || self.legacy_prefix_receipts.len() < store::RECORD_LIMIT,
            "Слишком много подготавливаемых каналов");
        // The last frame of an ordinary room turn cannot send another reply.
        // Keep this exact verified receipt available in the next normal turn.
        self.legacy_prefix_receipts.insert(room, PendingPrefixReceipt { displayed, receipt: receipt.clone() });
        Ok(receipt)
    }

    fn legacy_prefix_approval(&mut self, room: Id, displayed: Id) -> Result<(Record, db::groups::LegacyConversionVote)> {
        let vote = self.repository.legacy_conversion_vote(room)?.context("Состав ещё не подтверждён локально")?;
        let record = self.group_record_exact(room, vote.plan.old_head)?;
        let local = record.local.as_ref().context("Действующее место недоступно")?;
        let choice = self.repository.legacy_room_local_seat(room)?.context("Выбранное новое место недоступно")?;
        let existing = self.repository.channel_epoch(room, record.head)?;
        let state = self.repository.channel_state(room)?.context("Состояние канала недоступно")?;
        ensure!(record.kind()? == Kind::Channel && !record.current_scoped()? && record.phase == Phase::Active
            && record.revision == vote.parent_revision && record.closure.is_none() && record.conflict.is_none()
            && record.pending.is_none() && record.debts.is_empty() && record.unconfirmed == 0
            && state.intents.is_empty() && existing.waiting_decision.is_none() && existing.skipped.is_empty()
            && db::groups::LegacyConversionVote::display(&choice.request, &vote.plan, local.data.id, vote.generation)? == displayed,
            "Состав или проверенный префикс канала изменился");
        Ok((record, vote))
    }
}
