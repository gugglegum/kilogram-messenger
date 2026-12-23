//! Public proof carried inside a room recovery session. No private MLS
//! state or carrier key can appear in the creator or reader readback header.
use super::*;
use crate::{
    channels_v1::Kind as RoomKind, scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin,
};

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreatorStageMaterial {
    pub origin: ScopedRoomRecoveryOrigin,
    pub before: wire::Roster,
    pub after: wire::Roster,
}

impl VerifiedPolicy {
    pub fn check_scoped_opening(
        &self, origin: &ScopedRoomRecoveryOrigin, expected_kind: RoomKind, known_digest: Id,
    ) -> Result<()> {
        let kind = match self.policy.kind { Kind::Group => RoomKind::Group, Kind::Channel => RoomKind::Channel };
        if kind != expected_kind || known_digest != self.policy.genesis {
            return Err(Error::Binding);
        }
        if origin != &self.policy.scoped_recovery_opening() {
            return Err(Error::Binding);
        }
        Ok(())
    }
    pub fn check_creator_stage_material(
        &self,
        material: &CreatorStageMaterial,
        intent: &Signed<Intent>,
        replacement: &SuccessorLeafProof,
        stage: &Signed<Stage>,
        package: Id,
    ) -> Result<CheckedIntent> {
        let before = &material.before;
        let after = &material.after;
        let kind = match self.policy.kind { Kind::Group => RoomKind::Group, Kind::Channel => RoomKind::Channel };
        self.check_scoped_opening(&material.origin, kind, self.policy.genesis)?;
        if before != &self.policy.opening.data.roster
            || before.len() != self.policy.members.len() || before.len() != after.len()
        {
            return Err(Error::Binding);
        }
        for ((original, replacement_row), floor) in before.iter().zip(&**after).zip(&*self.policy.members) {
            if original.data.group != self.policy.room
                || original.data.id != floor.leaf
                || original.data.peer.device != floor.device
                || original.data.peer.certificate != floor.floor.digest
                || &original.data.peer.account != floor.floor.authority.as_bytes()
            {
                return Err(Error::Binding);
            }
            if original.data.id == self.creator.leaf {
                if replacement_row != replacement.leaf() {
                    return Err(Error::Binding);
                }
            } else if replacement_row != original {
                return Err(Error::Binding);
            }
        }
        let roster = wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(before, CAP)?);
        if roster != self.policy.roster
            || wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(after, CAP)?) != stage.data.roster
        {
            return Err(Error::Binding);
        }
        let checked = self.check_creator_successor(intent, replacement, self.policy.head, roster, package)?;
        checked.check_holder_stage(stage)?;
        Ok(checked)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreatorStageEnvelope {
    pub material: CreatorStageMaterial,
    pub holder_stage: Signed<Stage>,
    pub welcome: Limited<u8, { wire::MAX_CONTROL }>,
}

impl CreatorStageEnvelope {
    pub fn checked(
        &self,
        policy: &VerifiedPolicy,
        intent: &Signed<Intent>,
        candidate: &SuccessorLeafProof,
        package: Id,
    ) -> Result<CheckedIntent> {
        if self.welcome.is_empty()
            || self.holder_stage.data.welcome != wire::digest(b"kg/room-recovery/welcome/v1", &self.welcome)
        {
            return Err(Error::Binding);
        }
        policy.check_creator_stage_material(&self.material, intent, candidate, &self.holder_stage, package)
    }

    pub fn display(&self) -> Result<Id> {
        let value = (&self.holder_stage, &self.material.origin);
        Ok(wire::digest(b"kg/room-recovery/display-stage/v1", &wire::encode(&value, CAP)?))
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum CreatorReadback {
    Observed { request: RequestId },
    Staged { request: RequestId, displayed: Id },
    Confirmed { request: RequestId, displayed: Id },
    Committed(Box<ConfirmedCreatorLeaf>),
    RenewalOffer { envelope: Box<CreatorStageEnvelope>, holder: Signed<RoomStageChoice> },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CreatorRenewalVote {
    pub choices: [Signed<RoomStageChoice>; 2],
    pub confirmed: Signed<Stage>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreatorReadHello {
    pub candidate: CandidateHello,
    pub intent: Id,
}

impl VerifiedPolicy {
    pub fn check_creator_readback(&self, hello: &CreatorReadHello, renewal: bool) -> Result<(SessionBinding, Membership)> {
        if hello.intent == [0; 32] { return Err(Error::Binding); }
        let (mut value, candidate) = self.check_candidate_hello(&hello.candidate)?;
        let domain: &[u8] = if renewal {
            value.purpose = Purpose::ConfirmCreatorRenewal;
            b"room-recovery/1/exact-creator-renewal"
        } else {
            value.purpose = Purpose::CreatorReadback;
            b"room-recovery/1/exact-creator-readback"
        };
        value.selected = wire::digest(domain, &wire::encode(&(value.selected, hello.intent), CAP)?);
        Ok((value, candidate))
    }
}
