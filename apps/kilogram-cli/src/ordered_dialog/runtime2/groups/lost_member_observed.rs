//! Preserve one authenticated candidate offer for a later explicit issuer
//! choice. A transport turn can observe the offer and cannot approve it.
use super::*;
use super::lost_member_probe::IssuedLostMemberCheckpoint;
use crate::ordered_dialog::runtime2::recovery_readout::StreamTurn;
use kilogram_protocol::recovery_room_v1 as recovery;

pub(in crate::ordered_dialog::runtime2) struct ObservedMemberReply {
    pub staged: Option<db::groups::ObservedLostMemberWelcome>,
    permit: IssuedLostMemberCheckpoint,
}

impl ObservedMemberReply {
    pub fn check(&self) -> Result<()> { self.permit.check() }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn observe_proven_lost_member_offer(
        &mut self, hello: &recovery::LostMemberProbe, subject: &recovery::LostMemberAdmission,
        claim: &Signed<recovery::LostMemberClaim>, checkpoint: Signed<recovery::LostMemberCheckpoint>,
        candidate: recovery::LostMemberCandidate, turn: &StreamTurn,
    ) -> Result<ObservedMemberReply> {
        turn.check()?;
        let current = self.issue_lost_member_checkpoint(hello, subject.endpoints, subject, claim, turn)?;
        current.check()?;
        ensure!(current.checkpoint == checkpoint
            && candidate.intent.data.request == hello.request
            && candidate.leaf.grant() == &claim.data.grant[..],
            "Запрос возвращения относится к другому удостоверению или составу");
        let shown = &checkpoint.data;
        let scope = db::RecoveryScope::Room { room: shown.room, leaf: shown.issuer.leaf, revision: shown.revision };
        let generation = self.repository.recovery_settings()?.generation;
        let wall = now()?;
        if let Some(selected) = self.repository.room_lost_member_issuer_stage(shown.room)? {
            ensure!(selected.staged.checkpoint == checkpoint && selected.staged.candidate == candidate,
                "Сначала сверяйте уже подготовленное место");
            let record = self.repository.group_record(shown.room)?.context("Комната недоступна")?;
            let staged = if (selected.staged.issuer_stage.data.confirmed_at..selected.staged.issuer_stage.data.expires).contains(&wall) {
                ensure!(record.current_scoped()?
                    && record.head == shown.head, "Подготовленный состав комнаты изменился");
                let pinned = self.repository.room_recovery_current_policy(shown.room)?.context("Политика комнаты изменилась")?;
                let roster = group::digest(b"kg/room-recovery/roster/v1", &group::encode(&record.roster, group::MAX_CONTROL)?);
                let checked = pinned.validate(&record, roster)?;
                let origin = pinned.policy.data.scoped_recovery_opening();
                checked.check_scoped_opening(&origin, record.kind()?, shown.genesis)?;
                selected.staged.checked(&checked, None)?;
                Some(db::groups::ObservedLostMemberWelcome { origin, stage: selected.staged.clone() })
            } else {
                None
            };
            return Ok(ObservedMemberReply { staged, permit: current });
        }
        if let Some(known) = self.repository.room_lost_member_offer(scope, wall)? {
            ensure!(known.checkpoint == checkpoint && known.candidate == candidate,
                "Показанное участие изменилось");
            return Ok(ObservedMemberReply { staged: None, permit: current });
        }
        let observed = db::groups::ObservedLostMemberOffer {
            scope, settings_generation: generation, admitted: wall, checkpoint, candidate,
        };
        let change = db::AccountOperation::ObserveLostMemberOffer(Box::new(observed));
        self.commit_room_recovery_work(
            shared_admin::random()?, wall, wall.checked_add(15).context("Срок запроса комнаты")?, change, turn,
        )?;
        Ok(ObservedMemberReply { staged: None, permit: current })
    }
}
