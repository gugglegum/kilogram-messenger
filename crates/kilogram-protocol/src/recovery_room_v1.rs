//! Room recovery control. These proofs do not parse or install an MLS Welcome.
//! The Owner supplies current membership, policy and the authorized MLS result.
use kilogram_identity::{ScopedAuthorityFloor, ScopedPurpose, VerifiedScopedGrant};
use serde::{Deserialize, Serialize};

use crate::groups_v1::{self as wire, Error, Head, Id, Limited, RequestId, Result, Signed};

mod routes;
mod introduction;
mod coordination;
mod candidate_hello;
mod stage_material;
mod stage_choice;
mod resume_reader;
mod lost_member;
pub use lost_member::{LostMemberProbe, LostMemberProbePeer, RoomIssuerLookup, LostMemberReadback, LostMemberReadbackHello, LostMemberActivated, LostMemberTransition};
pub use lost_member::{LostMemberIssuerAddress, LostMemberIssuerIntroduction, LostMemberWelcomeHeader, LostMemberWelcomePart, CheckedLostMember, LostMemberAdmission, LostMemberCandidate, LostMemberCheckpoint,
    LostMemberClaim, LostMemberCommitProof, LostMemberInstalled, LostMemberIntent, LostMemberSession,
    LostMemberStage, LostMemberStagedWelcome};
mod resume_transport;
pub use resume_transport::{ReaderResumeControl, ResumeBrokerControl, ResumeBrokerReadback, ResumeHello,
    ResumeReaderPosition, ResumeReaderReadback, ResumeReceipt, ResumeTurn, resume_readback_selection};
pub use resume_reader::{AuthorizedResume, CheckedResumeOffer, ResumeOffer, ResumeCertificate, ResumeCheckpoint, ResumeCommitted, ResumeReader, ResumeReaderStage, ResumeRoomRole, ResumeStageEnvelope, ResumeStageRole};
pub use stage_choice::RoomStageChoice;
mod continuing_reader;
mod cut_transport;
pub use cut_transport::{CutHello, CutPeer};
pub use continuing_reader::{ReaderDecision, ReaderHello};
pub use stage_material::{CreatorReadback, CreatorReadHello, CreatorRenewalVote, CreatorStageEnvelope, CreatorStageMaterial};
pub use candidate_hello::{CandidateHello, CandidateOffer};
pub use coordination::{Coordination, CoordinationReply, RoomCoordinationHello};
mod preparation;
mod session;
mod successor_leaf;
pub use introduction::Introduction;
pub use preparation::EstablishRouteHello;
pub use session::{Purpose, SessionBinding, SessionProof, Side};
pub use successor_leaf::{ConfirmedCreatorLeaf, SuccessorLeafProof, successor_leaf_id};
pub use routes::{ReadyRoute, RoomRoute};

const POLICY: &[u8] = b"room-recovery/1/policy";
const RECEIVED_POLICY: &[u8] = b"room-recovery/1/policy-received";
const CHECKPOINT: &[u8] = b"room-recovery/1/checkpoint";
const INTENT: &[u8] = b"room-recovery/1/intent";
const STAGE: &[u8] = b"room-recovery/1/stage";
const DECISION: &[u8] = b"room-recovery/1/decision";
const CUT: &[u8] = b"room-recovery/1/cut";
const CAP: usize = wire::MAX_CONTROL;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    Group,
    Channel,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub leaf: Id,
    pub device: Id,
    pub floor: ScopedAuthorityFloor,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub room: Id,
    pub genesis: Id,
    pub opening: Box<Signed<crate::scoped_room_admission_v2::AdmissionOrigin>>,
    pub kind: Kind,
    pub revision: u64,
    pub head: Head,
    pub roster: Id,
    pub members: Limited<Membership, { wire::MEMBERS }>,
    pub creator: Id,
    pub holder: Id,
    pub allow_cut: bool,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct PolicyReceipt {
    pub digest: Id,
    pub leaf: Id,
}

pub struct VerifiedPolicy {
    policy: Policy,
    digest: Id,
    creator: Membership,
    holder: Membership,
}

impl Policy {
    /// `current` is the canonical projection of the retained authenticated
    /// roster and its scoped grants, in roster order, for this policy Head.
    pub fn verify(
        signed: &Signed<Self>,
        receipts: &[Signed<PolicyReceipt>],
        current: &[Membership],
        current_creator: Id,
        current_roster: Id,
    ) -> Result<VerifiedPolicy> {
        let value = &signed.data;
        value.check_current_opening()?;
        if [
            value.room,
            value.genesis,
            value.head.id,
            value.roster,
            value.creator,
            value.holder,
        ]
        .contains(&[0; 32])
            || value.revision == 0
            || current.len() < 2
            || value.creator == value.holder
            || value.roster != current_roster
            || value.creator != current_creator
            || &value.members[..] != current
            || current.len() != receipts.len()
        {
            return Err(Error::Binding);
        }
        let purpose = match value.kind {
            Kind::Group => ScopedPurpose::Group,
            Kind::Channel => ScopedPurpose::Channel,
        };
        for (index, member) in current.iter().enumerate() {
            if [member.leaf, member.device, member.floor.scope.incarnation].contains(&[0; 32])
                || member.floor.revision == 0
                || member.floor.scope.id != value.room
                || member.floor.scope.purpose != purpose
                || current[..index].iter().any(|other| {
                    member.leaf == other.leaf
                        || member.device == other.device
                        || member.floor.authority == other.floor.authority
                })
            {
                return Err(Error::Binding);
            }
        }
        let creator = *current
            .iter()
            .find(|member| member.leaf == value.creator)
            .ok_or(Error::Binding)?;
        let holder = *current
            .iter()
            .find(|member| member.leaf == value.holder)
            .ok_or(Error::Binding)?;
        signed.verify(creator.device, POLICY, CAP)?;
        let digest = wire::digest(POLICY, &wire::encode(value, CAP)?);
        for (receipt, member) in receipts.iter().zip(current) {
            if receipt.data
                != (PolicyReceipt {
                    digest,
                    leaf: member.leaf,
                })
            {
                return Err(Error::Binding);
            }
            receipt.verify(member.device, RECEIVED_POLICY, CAP)?;
        }
        Ok(VerifiedPolicy {
            policy: value.clone(),
            digest,
            creator,
            holder,
        })
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub room: Id,
    pub genesis: Id,
    pub head: Head,
    pub roster: Id,
    pub policy: Id,
    pub policy_revision: u64,
    pub membership_revision: u64,
    pub creator: Membership,
    pub holder: Membership,
    pub terminal: bool,
}

impl VerifiedPolicy {
    pub fn check_checkpoint(
        &self,
        creator: &Signed<Checkpoint>,
        holder: &Signed<Checkpoint>,
        floor: u64,
        current: Head,
        roster: Id,
    ) -> Result<()> {
        let row = &creator.data;
        if &holder.data != row
            || row.room != self.policy.room
            || row.genesis != self.policy.genesis
            || row.policy != self.digest
            || row.policy_revision != self.policy.revision
            || row.membership_revision < floor
            || row.head != current
            || row.roster != roster
            || row.head.epoch < self.policy.head.epoch
            || row.terminal
            || row.creator != self.creator
            || row.holder != self.holder
        {
            return Err(Error::Binding);
        }
        creator.verify(self.creator.device, CHECKPOINT, CAP)?;
        holder.verify(self.holder.device, CHECKPOINT, CAP)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub request: RequestId,
    pub room: Id,
    pub genesis: Id,
    pub parent: Head,
    pub roster: Id,
    pub policy: Id,
    pub old_leaf: Id,
    pub new_leaf: Membership,
    pub key_package: Id,
    pub next_routes: [Id; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub intent: Id,
    pub roster: Id,
    pub head: Head,
    pub commit: Id,
    pub welcome: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub request: RequestId,
    pub stage: Stage,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReaderPosition {
    pub epoch: u64,
    pub height: u32,
    pub event: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cut {
    pub room: Id,
    pub genesis: Id,
    pub decision: Id,
    pub policy_revision: u64,
    pub reader: Id,
    pub from: Head,
    pub cursor: Option<ReaderPosition>,
    pub to: Head,
    pub commit: Id,
    pub known_gap_digest: Option<Id>,
    pub revision: u64,
}

pub struct CheckedIntent {
    intent: Intent,
    digest: Id,
    holder: Membership,
    members: Limited<Membership, { wire::MEMBERS }>,
    policy_revision: u64,
    allow_cut: bool,
}

impl VerifiedPolicy {
    /// The caller verifies the exact current parent and KeyPackage/leaf before
    /// requesting any stage. It also checks the same values at final commit.
    pub fn check_intent(
        &self,
        proof: &Signed<Intent>,
        next: &VerifiedScopedGrant,
        parent: Head,
        roster: Id,
        key_package: Id,
    ) -> Result<CheckedIntent> {
        let intent = &proof.data;
        let credential = next.active_credential().map_err(|_| Error::Binding)?.0;
        if intent.request == [0; 16]
            || intent.room != self.policy.room
            || intent.genesis != self.policy.genesis
            || intent.parent != parent
            || intent.roster != roster
            || parent.epoch < self.policy.head.epoch
            || intent.policy != self.digest
            || intent.old_leaf != self.creator.leaf
            || intent.key_package != key_package
            || key_package == [0; 32]
            || intent.new_leaf.floor != next.floor()
            || next.floor().revision <= self.creator.floor.revision
            || credential.device_id().as_bytes() != &intent.new_leaf.device
            || self.policy.members.iter().any(|member| {
                member.leaf == intent.new_leaf.leaf || member.device == intent.new_leaf.device
            })
            || intent.new_leaf.leaf != successor_leaf_id(next)?
            || intent.next_routes.contains(&[0; 32])
            || intent.next_routes[0] == intent.next_routes[1]
        {
            return Err(Error::Binding);
        }
        next.check_floor(self.creator.floor)
            .map_err(|_| Error::Binding)?;
        proof.verify(intent.new_leaf.device, INTENT, CAP)?;
        Ok(CheckedIntent {
            intent: intent.clone(),
            digest: wire::digest(INTENT, &wire::encode(intent, CAP)?),
            holder: self.holder,
            members: self.policy.members.clone(),
            policy_revision: self.policy.revision,
            allow_cut: self.policy.allow_cut && self.policy.kind == Kind::Channel,
        })
    }
}

impl CheckedIntent {
    pub fn check_holder_stage(&self, holder: &Signed<Stage>) -> Result<()> {
        let row = &holder.data;
        if row.intent != self.digest
            || self.intent.parent.epoch.checked_add(1) != Some(row.head.epoch)
            || [row.roster, row.head.id, row.commit, row.welcome].contains(&[0; 32])
        {
            return Err(Error::Binding);
        }
        holder.verify(self.holder.device, STAGE, CAP)
    }

    pub fn check_stage(&self, holder: &Signed<Stage>, confirmed: &Signed<Stage>) -> Result<()> {
        self.check_holder_stage(holder)?;
        if holder.data != confirmed.data {
            return Err(Error::Binding);
        }
        confirmed.verify(self.intent.new_leaf.device, STAGE, CAP)
    }

    pub fn check_decision(&self, stage: &Stage, result: &Signed<Decision>) -> Result<Id> {
        if result.data.request != self.intent.request
            || stage.intent != self.digest
            || &result.data.stage != stage
        {
            return Err(Error::Binding);
        }
        result.verify(self.holder.device, DECISION, CAP)?;
        Ok(wire::digest(DECISION, &wire::encode(result, CAP)?))
    }

    pub fn check_cut(
        &self,
        creator: &Signed<Cut>,
        holder: &Signed<Cut>,
        reader: &Signed<Cut>,
        expected: &Cut,
        decision: &Signed<Decision>,
    ) -> Result<()> {
        if creator.data != *expected || holder.data != *expected || reader.data != *expected {
            return Err(Error::Binding);
        }
        self.check_cut_vote(creator, decision, CutRole::Creator)?;
        self.check_cut_vote(holder, decision, CutRole::Holder)?;
        self.check_cut_vote(reader, decision, CutRole::Reader)
    }
}

// Methods for recovery_room_v1.rs. Signed subjects use the same canonical
// encoding and domains as verification. Policy receipt signs the exact
// proposal digest, not a local displayed name or a live socket.
impl Policy {
    pub fn scoped_recovery_opening(&self) -> crate::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin {
        crate::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin::ScopedAnchor(self.opening.clone())
    }

    fn check_current_opening(&self) -> Result<()> {
        use crate::scoped_room_admission_v2::AdmissionOrigin;
        let body = &self.opening.data;
        let kind = match self.kind {
            Kind::Group => crate::channels_v1::Kind::Group,
            Kind::Channel => crate::channels_v1::Kind::Channel,
        };
        let grants = AdmissionOrigin::check_retained(&self.opening)?;
        if body.room != self.room || body.genesis_digest != self.genesis || body.head != self.head
            || crate::channels_v1::Kind::from(body.kind) != kind
            || self.roster != wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(&body.roster, CAP)?)
            || body.roster.len() != self.members.len()
            || !body.roster.iter().zip(grants.iter()).zip(self.members.iter()).all(|((leaf, grant), member)| {
                leaf.data.id == member.leaf && leaf.data.peer.device == member.device && grant.floor() == member.floor
                    && (leaf.data.peer == body.creator) == (member.leaf == self.creator)
            })
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn check_proposal(signed: &Signed<Self>, creator: Id) -> Result<()> {
        let value = &signed.data;
        if value.revision == 0 || !value.members.iter().any(|entry| entry.leaf == value.creator && entry.device == creator)
            || value.creator == value.holder || !value.members.iter().any(|entry| entry.leaf == value.holder)
        {
            return Err(Error::Binding);
        }
        signed.verify(creator, POLICY, CAP)?;
        value.check_current_opening()
    }

    pub fn check_local_approval(
        signed: &Signed<Self>, receipt: &Signed<PolicyReceipt>, creator: Id, local: Id,
    ) -> Result<()> {
        let value = &signed.data;
        let digest = wire::digest(POLICY, &wire::encode(value, CAP)?);
        if receipt.data.digest != digest
            || !value.members.iter().any(|row| row.leaf == value.creator && row.device == creator)
            || !value.members.iter().any(|row| row.leaf == receipt.data.leaf && row.device == local)
        {
            return Err(Error::Binding);
        }
        Self::check_proposal(signed, creator)?;
        receipt.verify(local, RECEIVED_POLICY, CAP)
    }

    pub fn propose(&self, signing: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        let creator = self.members.iter().find(|member| member.leaf == self.creator)
            .ok_or(Error::Binding)?;
        if signing.device_id().as_bytes() != &creator.device {
            return Err(Error::Binding);
        }
        self.check_current_opening()?;
        Signed::new(signing, POLICY, self.clone(), CAP)
    }

    pub fn approve(
        signed: &Signed<Self>,
        signing: &kilogram_identity::DeviceIdentity,
        leaf: Id,
        current: Head,
        roster: Id,
    ) -> Result<Signed<PolicyReceipt>> {
        let value = &signed.data;
        if value.head != current || value.roster != roster {
            return Err(Error::Binding);
        }
        let creator = value.members.iter().find(|member| member.leaf == value.creator)
            .ok_or(Error::Binding)?;
        Self::check_proposal(signed, creator.device)?;
        let member = value.members.iter().find(|member| member.leaf == leaf).ok_or(Error::Binding)?;
        if signing.device_id().as_bytes() != &member.device {
            return Err(Error::Binding);
        }
        let digest = wire::digest(POLICY, &wire::encode(value, CAP)?);
        Signed::new(signing, RECEIVED_POLICY, PolicyReceipt { digest, leaf }, CAP)
    }
}

impl Intent {
    pub fn sign(&self, signing: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        if signing.device_id().as_bytes() != &self.new_leaf.device {
            return Err(Error::Binding);
        }
        Signed::new(signing, INTENT, self.clone(), CAP)
    }
}

impl CheckedIntent {
    pub fn digest(&self) -> Id { self.digest }

    pub fn sign_stage(
        &self,
        signing: &kilogram_identity::DeviceIdentity,
        stage: Stage,
        holder: bool,
    ) -> Result<Signed<Stage>> {
        let expected = if holder { self.holder.device } else { self.intent.new_leaf.device };
        if signing.device_id().as_bytes() != &expected || stage.intent != self.digest {
            return Err(Error::Binding);
        }
        Signed::new(signing, STAGE, stage, CAP)
    }

    pub fn decide(
        &self,
        signing: &kilogram_identity::DeviceIdentity,
        holder: &Signed<Stage>,
        candidate: &Signed<Stage>,
    ) -> Result<Signed<Decision>> {
        self.check_stage(holder, candidate)?;
        if signing.device_id().as_bytes() != &self.holder.device {
            return Err(Error::Binding);
        }
        Signed::new(signing, DECISION, Decision {
            request: self.intent.request,
            stage: holder.data.clone(),
        }, CAP)
    }
}

impl VerifiedPolicy {
    pub fn digest(&self) -> Id { self.digest }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum CutRole { Creator, Holder, Reader }

impl CheckedIntent {
    fn cut_device(&self, value: &Cut, decision: &Signed<Decision>, role: CutRole) -> Result<Id> {
        let reader = self.members.iter().find(|row| row.leaf == value.reader).ok_or(Error::Binding)?;
        let decision_id = self.check_decision(&decision.data.stage, decision)?;
        if value.revision == 0 || !self.allow_cut || value.room != self.intent.room || value.genesis != self.intent.genesis
            || value.policy_revision != self.policy_revision || value.decision != decision_id
            || reader.leaf == self.holder.leaf || reader.leaf == self.intent.old_leaf
            || value.from != self.intent.parent || value.to != decision.data.stage.head
            || value.commit != decision.data.stage.commit || value.from.epoch >= value.to.epoch
            || value.cursor.is_some_and(|point| point.epoch > value.from.epoch || point.event == [0; 32])
        { return Err(Error::Binding); }
        Ok(match role { CutRole::Creator => self.intent.new_leaf.device, CutRole::Holder => self.holder.device, CutRole::Reader => reader.device })
    }

    pub fn sign_cut_vote(&self, value: &Cut, decision: &Signed<Decision>, role: CutRole,
        key: &kilogram_identity::DeviceIdentity) -> Result<Signed<Cut>> {
        if key.device_id().as_bytes() != &self.cut_device(value, decision, role)? { return Err(Error::Binding); }
        Signed::new(key, CUT, value.clone(), CAP)
    }

    pub fn check_cut_vote(&self, vote: &Signed<Cut>, decision: &Signed<Decision>, role: CutRole) -> Result<()> {
        vote.verify(self.cut_device(&vote.data, decision, role)?, CUT, CAP)
    }
}
