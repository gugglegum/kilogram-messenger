//! Install a fully verified same-room conversion and preserve its old epoch.
use super::*;
use super::super::super::recovery_readout::StreamTurn;
use crate::ordered_dialog::runtime2::scoped_rooms::{LocalKeys, RoomIdentity};
use db::groups::{FinishLegacyRoomConversion, LocalConversionStage};
use kilogram_protocol::{legacy_room_conversion_v1 as conversion, scoped_room_admission_v2::AdmissionOrigin};

impl Owner2 {
    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2::groups) fn finish_legacy_conversion(
        &mut self, room: Id, expected_stage: Id,
        receipts: group::Limited<Signed<conversion::Installed>, { group::MEMBERS }>, anchor: Signed<AdmissionOrigin>, action: Id,
    ) -> Result<()> {
        self.finish_legacy_conversion_on(room, expected_stage, receipts, anchor, action, &StreamTurn::bounded().0)
    }

    pub(super) fn finish_legacy_conversion_on(
        &mut self, room: Id, expected_stage: Id,
        receipts: group::Limited<Signed<conversion::Installed>, { group::MEMBERS }>, anchor: Signed<AdmissionOrigin>,
        action: Id, permit: &StreamTurn,
    ) -> Result<()> {
        permit.check()?;
        let saved = self.repository.legacy_conversion_stage(room)?.context("Подготовленный переход недоступен")?;
        let record = self.group_record_exact(room, saved.turn.plan.old_head)?;
        let local = record.local.as_ref().context("Действующее место недоступно")?;
        ensure!(saved.stamp()? == expected_stage && saved.before_revision == record.revision
            && self.group_self()? == local.data.peer && record.roster.contains(local),
            "Подготовленный переход изменился");
        let next = saved.turn.prepared.last().context("Переход ещё не записан локально")?;
        let checked = saved.turn.plan.check(record.opening()?, record.head, &record.roster)?;
        let creator = checked.check_durable_final(next.stage.data.child, &next.after, &receipts)?;
        let seat = self.repository.legacy_room_local_seat(room)?.context("Выбранное новое место недоступно")?;
        let proof = &seat.offer.data.seat.scoped;
        ensure!(saved.local_leaf == proof.leaf().data.id && next.after.contains(proof.leaf()),
            "Локальное новое место изменилось");
        let keys = seat.keys();
        let identity = RoomIdentity::from_converted(
            proof.clone(), LocalKeys::new(&keys.signing(), &keys.authority_nonce()?),
            saved.turn.plan.seats.iter().map(|member| member.scoped.clone()).collect(),
        )?;
        identity.verify_roster(record.kind()?, room, creator, &next.after)?;
        let wall = now()?;
        let previous = record.head;
        let mut change = Change::edit(record.clone())?;
        Self::finish_group_epoch(&mut change, next.stage.data.child);
        change.apply.record.roster = next.after.clone();
        change.apply.record.local = Some(proof.leaf().clone());
        change.apply.secrets = SecretChange::Replace(
            crate::ordered_dialog::runtime2::scoped_rooms::combine(&identity, &saved.provider())?.to_vec(),
        );
        let decision = saved.install_record(&record, &mut change.apply.record, &receipts, &anchor)?;
        let channel = self.legacy_conversion_channel(&record, &saved, decision, next.stage.data.child)?;
        let work = FinishLegacyRoomConversion {
            room, old_head: previous, old_revision: record.revision, wall,
            consent_version: saved.consent_version, settings_generation: self.repository.recovery_settings()?.generation,
            displayed: next.stage.data.plan, receipts, channel_prefix: saved.turn.prefix.clone(), anchor,
            group: Box::new(change.apply), channel: channel.map(Box::new),
        };
        self.commit_room_recovery_work(action, wall, wall.checked_add(15).context("Срок решения изменился")?,
            db::AccountOperation::FinishLegacyConversion(Box::new(work)), permit)
    }

    fn legacy_conversion_channel(
        &self, record: &Record, saved: &LocalConversionStage, decision: Id, child: Head,
    ) -> Result<Option<db::groups::ChannelApply>> {
        let Some(proof) = saved.turn.prefix.as_ref() else {
            ensure!(record.kind()? == Kind::Group, "Нет подтверждённого префикса канала");
            return Ok(None);
        };
        let prior = self.repository.channel_state(record.id())?.context("Состояние канала недоступно")?;
        let mut old = self.repository.channel_epoch(record.id(), record.head)?;
        ensure!(prior.intents.is_empty() && old.positions == proof.prefix.data.positions
            && old.waiting_decision.is_none() && old.skipped.is_empty()
            && old.prefix.as_ref().is_none_or(|value| value == &proof.prefix),
            "Подтверждённый префикс канала изменился");
        old.prefix = Some(proof.prefix.clone());
        Ok(Some(db::groups::ChannelApply {
            state: Some(db::groups::ChannelState { membership: decision, cursors: Default::default(),
                intents: Default::default(), skipped: prior.skipped }),
            epochs: group::Limited::new(vec![old, db::groups::ChannelEpoch::new(child)])?,
            windows: Some(Default::default()), reaction: None,
        }))
    }
}
