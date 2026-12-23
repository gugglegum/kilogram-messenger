//! Committed room-scoped proof, never constructed solely from a new grant.
use super::*;
use kilogram_protocol::recovery_room_v1 as recovery;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct ReturnedMember {
    pinned: db::groups::RecoveryPolicyProof,
    previous_creator: Option<recovery::ConfirmedCreatorLeaf>,
    committed: recovery::LostMemberCommitProof,
}

impl ReturnedMember {
    pub(super) fn from_transition(value: &recovery::LostMemberTransition) -> Self {
        Self { pinned: db::groups::RecoveryPolicyProof { policy: value.policy.clone(), receipts: value.receipts.clone() },
            previous_creator: value.prior_creator.clone(), committed: value.member.clone() }
    }

    pub(in crate::ordered_dialog::runtime2) fn from_durable(
        pinned: db::groups::RecoveryPolicyProof,
        previous_creator: Option<recovery::ConfirmedCreatorLeaf>,
        committed: recovery::LostMemberCommitProof,
        current: &db::groups::Record,
    ) -> Result<Self> {
        let value = Self { pinned, previous_creator, committed };
        value.check_record(current)?;
        value.verify(current.kind()?, current.id(), current.creator())?;
        Ok(value)
    }

    fn checked_policy(&self) -> Result<recovery::VerifiedPolicy> {
        let policy = &self.pinned.policy;
        let body = &policy.data;
        Ok(recovery::Policy::verify(
            policy, &self.pinned.receipts, &body.members, body.creator, body.roster,
        )?)
    }

    pub(super) fn leaf(&self) -> &group::Signed<group::Leaf> {
        self.committed.candidate.leaf.leaf()
    }

    pub(super) fn check_record(&self, current: &db::groups::Record) -> Result<()> {
        let parent = &self.committed.checkpoint.data;
        let installed = self.committed.issuer_stage.data.child;
        let genesis = current.genesis_digest()?;
        ensure!(current.id() == parent.room && genesis == parent.genesis && current.head.epoch >= installed.epoch
            && (current.head.epoch != installed.epoch || current.head == installed),
            "Решение о возвращении участника относится к другой комнате или эпохе");
        if let Some(succession) = &self.previous_creator {
            let saved = current.creator_history.transition_to(succession.holder_stage.data.head)
                .context("Смена издателя больше не подтверждена")?;
            ensure!(saved.parent == succession.intent.data.parent
                && saved.after == succession.proof.leaf().data.peer);
        }
        Ok(())
    }

    pub(super) fn verify(&self, kind: Kind, room: group::Id, creator: group::Peer) -> Result<kilogram_identity::VerifiedScopedGrant> {
        let checkpoint = &self.committed.checkpoint.data;
        ensure!(room == checkpoint.room && self.leaf().data.peer != creator);
        self.committed.carrier_leaf(&self.checked_policy()?, self.previous_creator.as_ref(), kind, creator)?;
        Ok(kilogram_identity::ScopedGrant::decode(self.committed.candidate.leaf.grant())?)
    }

    pub(super) fn carrier_leaf(&self, kind: Kind, room: group::Id, creator: group::Peer) -> Result<scoped::CarrierLeaf<'_>> {
        ensure!(room == self.committed.checkpoint.data.room);
        Ok(self.committed.carrier_leaf(&self.checked_policy()?, self.previous_creator.as_ref(), kind, creator)?)
    }
}
