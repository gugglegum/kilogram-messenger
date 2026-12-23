//! Capture exact user choices for a returning reader on the existing local
//! Room recovery surface. The UI never obtains private package material.
use super::*;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn room_resume_lookup_needed(
        &mut self, scope: db::RecoveryScope, generation: u64, wall: u64,
    ) -> Result<bool> {
        let db::RecoveryScope::Room { room, leaf, .. } = scope else { return Ok(false); };
        let Some(record) = self.repository.group_record(room)? else { return Ok(false); };
        if record.kind()? != Kind::Channel || record.phase != Phase::Active
            || !record.local.as_ref().is_some_and(|own| own.data.id == leaf)
            || self.repository.resumed_reader_boundary(room)?.is_some()
        { return Ok(false); }
        if self.repository.room_observed_reader_decision(room)?.is_none() {
            return Ok(false);
        }
        // A current explicit Cut takes priority in the scheduler. Once
        // the creator change is known, read the holder's replay checkpoint
        // even at the exact old parent. That parent can itself have left
        // the window. No choice is displayed without both signatures and
        // a proof that this reader's retained position predates the floor.
        let turn = StreamTurn::bounded();
        Ok(self.resume_context(scope, generation, wall, &turn.0).is_ok())
    }

    pub(in crate::ordered_dialog::runtime2) fn capture_room_resume_choices(
        &mut self, scopes: Vec<db::RecoveryScope>, generation: u64,
    ) -> Result<Vec<crate::peer_app::RoomReplacementView>> {
        use crate::peer_app::{RoomReplacementChoice as Choice, RoomReplacementView};
        let wall = now()?;
        let mut results = Vec::new();
        for scope in scopes {
            let turn = StreamTurn::bounded();
            let Ok(current) = self.resume_context(scope, generation, wall, &turn.0) else { continue; };
            let room = current.record.id();
            let prior = &current.prior.policy.data;
            let choice = if current.own == prior.holder {
                if let Some(broker) = self.repository.reader_resume_broker(room)?
                    && let Some(stage) = broker.stage && broker.holder_confirmation.is_none()
                    && (stage.publisher_stage.data.offered..stage.publisher_stage.data.expires).contains(&wall)
                {
                    Some(Choice::ResumeHolderConfirm { displayed: hex(&stage.display()?),
                        saved_through: stage.offer.request.data.recorded_cursor.map(|value| value.height) })
                } else if let Some(known) = self.repository.observed_resume_offer_by_room(room)?
                    && known.holder_vote.is_none()
                {
                    self.check_resume_current_participants(&current, &known.checkpoints, &known.offer, recovery::ResumeRoomRole::Holder)?;
                    Some(Choice::ResumeHolderOffer { displayed: hex(&known.display()?),
                        saved_through: known.offer.request.data.recorded_cursor.map(|value| value.height) })
                } else { None }
            } else if current.own == current.cutover.proof.leaf().data.id {
                if let Some(saved) = self.repository.room_publisher_resume_stage(scope)? {
                    if wall >= saved.envelope.publisher_stage.data.expires {
                        Some(Choice::ResumePublisherRenew { displayed: hex(&saved.envelope.display()?),
                            saved_through: saved.envelope.offer.request.data.recorded_cursor.map(|value| value.height) })
                    } else { None }
                } else if let Some(known) = self.repository.observed_resume_offer_by_room(room)?
                    && known.holder_vote.is_some()
                {
                    self.check_resume_current_participants(&current, &known.checkpoints, &known.offer, recovery::ResumeRoomRole::Publisher)?;
                    Some(Choice::ResumePublisherStage { displayed: hex(&known.display()?),
                        saved_through: known.offer.request.data.recorded_cursor.map(|value| value.height) })
                } else { None }
            } else if let Some(stage) = self.repository.reader_resume_stage_state(scope)? {
                if stage.confirmation.is_none()
                    && (stage.envelope.publisher_stage.data.offered..stage.envelope.publisher_stage.data.expires).contains(&wall)
                {
                    Some(Choice::ResumeReaderConfirm { displayed: hex(&stage.envelope.display()?),
                        saved_through: stage.envelope.offer.request.data.recorded_cursor.map(|value| value.height) })
                } else { None }
            } else if self.repository.reader_resume_candidate(scope)?.is_none()
                && let Some(checkpoints) = self.repository.observed_room_resume_checkpoints(room)?
            {
                self.resume_reader_display(&current, &checkpoints).ok().map(|(shown, position)|
                    Choice::ResumeReaderRequest { displayed: hex(&shown), saved_through: position.map(|value| value.height) })
            } else { None };
            if choice.is_some() {
                results.push(RoomReplacementView { scope, title: current.record.title().to_owned(), allowed: true,
                    show_permission: false, choice, changed: false });
            }
        }
        Ok(results)
    }

    pub(in crate::ordered_dialog::runtime2) fn request_room_resume_reader(
        &mut self, scope: db::RecoveryScope, generation: u64, displayed: Id, action: Id, turn: &StreamTurn,
    ) -> Result<()> {
        let db::RecoveryScope::Room { room, .. } = scope else { anyhow::bail!("Выбрана другая комната"); };
        let selected = self.repository.observed_room_resume_checkpoints(room)?.context("Текущая позиция канала недоступна")?;
        self.reserve_room_resume_reader(scope, generation, selected, displayed, action, turn).map(|_| ())
    }
}
