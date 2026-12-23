//! A fresh bounded turn for a single confirmed ordinary room replacement.
//! The issuer signature over the durable transition is the installed result.
use super::*;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberReadbackHello {
    pub room: Id,
    pub previous: Id,
    pub request: RequestId,
    pub staged: Id,
    pub challenge: Id,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum LostMemberReadback {
    AwaitingRenewal { request: RequestId, stage: Id },
    Committed(Box<Signed<wire::Transition>>),
}

impl LostMemberReadbackHello {
    pub fn from_stage(
        stage: &LostMemberStagedWelcome,
        challenge: Id,
    ) -> Result<Self> {
        let stage_id = stage.display()?;
        if challenge == [0; 32] { return Err(Error::Binding); }
        Ok(Self {
            room: stage.checkpoint.data.room,
            previous: stage.candidate.intent.data.previous.leaf,
            request: stage.candidate.intent.data.request,
            staged: stage_id,
            challenge,
        })
    }

    pub fn from_committed(
        proof: &LostMemberCommitProof, challenge: Id,
    ) -> Result<Self> {
        if challenge == [0; 32] { return Err(Error::Binding); }
        let canonical = (&proof.checkpoint.data, &proof.candidate.intent.data, &proof.issuer_stage.data);
        Ok(Self {
            room: proof.checkpoint.data.room,
            previous: proof.candidate.intent.data.previous.leaf,
            request: proof.candidate.intent.data.request,
            staged: wire::digest(b"room-recovery/1/display-lost-member-stage", &wire::encode(&canonical, CAP)?),
            challenge,
        })
    }

    pub fn bind(
        &self, policy: &VerifiedPolicy, checkpoint: &Signed<LostMemberCheckpoint>,
        candidate: &LostMemberCandidate, approved: &Signed<LostMemberStage>,
        replacement_creator: Option<&ConfirmedCreatorLeaf>,
    ) -> Result<SessionBinding> {
        let checked = policy.check_lost_member_candidate(checkpoint, replacement_creator, candidate)?;
        approved.verify(checkpoint.data.issuer.device, MEMBER_STAGE, CAP)?;
        let canonical = (&checkpoint.data, &candidate.intent.data, &approved.data);
        let selected = wire::digest(b"room-recovery/1/display-lost-member-stage", &wire::encode(&canonical, CAP)?);
        if self.selected_shape(checkpoint, candidate, approved, checked.digest, selected).is_err() {
            return Err(Error::Binding);
        }
        Ok(SessionBinding {
            room: self.room, genesis: checkpoint.data.genesis, policy: policy.digest(), request: self.request,
            parent: approved.data.parent, selected,
            leaves: [checkpoint.data.issuer.leaf, candidate.intent.data.replacement.leaf],
            purpose: Purpose::ReadReturnedMember,
        })
    }

    fn selected_shape(
        &self, checkpoint: &Signed<LostMemberCheckpoint>, candidate: &LostMemberCandidate,
        approved: &Signed<LostMemberStage>, intent: Id, displayed: Id,
    ) -> Result<()> {
        if self.challenge == [0; 32] || self.staged != displayed || checkpoint.data.room != self.room
            || candidate.intent.data.request != self.request || approved.data.request != self.request
            || self.previous != checkpoint.data.old_member.leaf || candidate.intent.data.previous.leaf != self.previous
            || approved.data.intent != intent || approved.data.parent != checkpoint.data.head
            || approved.data.child.epoch != approved.data.parent.epoch.checked_add(1).ok_or(Error::Binding)?
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
}
