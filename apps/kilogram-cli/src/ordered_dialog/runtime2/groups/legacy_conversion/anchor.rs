//! Only the selected and staged successor can sign the scoped opening.
use super::*;
use kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2::groups) fn sign_legacy_conversion_anchor(&mut self, room: Id, expected_stage: Id)
        -> Result<Signed<AdmissionOrigin>> {
        let stage = self.repository.legacy_conversion_stage(room)?.context("Подготовленный переход недоступен")?;
        let record = self.group_record_exact(room, stage.turn.plan.old_head)?;
        let prior = record.local.as_ref().context("Действующее место недоступно")?;
        let own = self.group_self()?;
        ensure!(own == record.creator() && prior.data.peer == own && stage.stamp()? == expected_stage,
            "Выбранный создатель изменился");
        let seat = self.repository.legacy_room_local_seat(room)?.context("Новое место недоступно")?;
        let origin = stage.anchor_body(&record)?;
        ensure!(seat.offer.data.seat.scoped.leaf().data.id == stage.local_leaf
            && seat.offer.data.seat.scoped.leaf().data.peer == origin.creator,
            "Новое место создателя изменилось");
        let anchor = origin.sign_anchor(&seat.keys().signing())?;
        stage.check_anchor(&record, &anchor)?;
        Ok(anchor)
    }
}
