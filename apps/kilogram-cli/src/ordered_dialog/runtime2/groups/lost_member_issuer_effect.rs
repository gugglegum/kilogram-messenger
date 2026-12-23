//! Draft construction of the ordinary continuing-members effect for a
//! certified change of an ordinary room seat. The new leaf joins separately
//! through the exact authorized Welcome, after the issuer's durable result.
use super::*;
use kilogram_protocol::recovery_room_v1 as recovery;

impl Owner2 {
    pub(super) fn lost_member_issuer_change(
        &mut self, current: Record, staged: &db::groups::LostMemberIssuerStage,
        proof: recovery::LostMemberTransition, wall: u64,
    ) -> Result<Change> {
        let creator = current.creator();
        let id = current.id();
        let kind = current.kind()?;
        let body = &staged.staged;
        let parent = current.head;
        ensure!(current.phase == Phase::Active
            && current.local.as_ref().is_some_and(|own| own.data.peer == creator && current.roster.contains(own))
            && current.head == body.checkpoint.data.head && current.roster == body.checkpoint.data.roster,
            "Действующее участие изменилось");
        let next = Signed::new(&self.group_signer(id)?, kind.transition(), group::Transition {
            group: id, parent, head: body.issuer_stage.data.child, commit: body.commit.clone(),
            previous_roster: current.roster.clone(), roster: body.after.clone(),
            change: group::Change::RecoveredMember { proof: Box::new(proof.clone()) },
        }, group::MAX_CONTROL)?;
        self.check_transition(kind, true, &current, creator, &next)?;
        let recipients: Vec<_> = current.roster.iter().filter(|row| {
            row.data.peer != creator && body.after.contains(row)
        }).map(|row| row.data.peer).collect();
        let mut identity = self.scoped_room_for(&current)?.context("Контекстная комната недоступна")?;
        let mut change = Change::edit(current)?;
        self.seal_channel_epoch(&mut change, &group::Decision::Commit(next.clone()))?;
        self.install_group_epoch(&mut change, &next.data)?;
        self.retain_group_transition(&mut change, next.clone())?;
        let member = super::super::scoped_rooms::ReturnedMember::from_durable(
            db::groups::RecoveryPolicyProof { policy: proof.policy, receipts: proof.receipts },
            proof.prior_creator, proof.member, &change.apply.record,
        )?;
        identity.install_returned_member(&change.apply.record, member)?;
        change.apply.secrets = SecretChange::Replace(
            super::super::scoped_rooms::combine(&identity, &staged.provider())?.to_vec());
        if !recipients.is_empty() {
            let advance = self.group_packet(id, parent, [0; 32], Payload::Advance(next))?;
            // Same packet/outbox reserve as ordinary Advance, using the exact
            // wall captured by this compound Work so persisted expiry agrees
            // even when building this transition crosses a clock tick.
            let expires = wall.checked_add(group::DELIVERY_TTL).context("Срок подтверждения комнаты")?;
            change.queue_with_deadline(advance, &recipients, None, true, expires)?;
        }
        Ok(change)
    }
}
