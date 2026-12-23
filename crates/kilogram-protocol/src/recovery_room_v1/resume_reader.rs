//! A continuing reader whose provider cannot reach the retained publisher
//! replacement parent may accept a fresh reader leaf on the same channel.
//! The ordinary publisher authority and the previous holder remain distinct.
use super::*;
use crate::channels_v1::Kind as RoomKind;

const RESUME: &[u8] = b"room-recovery/1/resume-reader";
const RESUME_STAGE: &[u8] = b"room-recovery/1/resume-reader-stage";
const CHECKPOINT: &[u8] = b"room-recovery/1/resume-checkpoint";
const RESUME_CONSENT_SECONDS: u64 = 10 * 60;
const COMMITTED: &[u8] = b"room-recovery/1/resume-committed";

/// A claim of current authority and membership by the effective publisher
/// and its pinned holder. It includes no old MLS provider or message bodies.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeCheckpoint {
    pub room: Id,
    pub genesis: Id,
    pub prior_decision: Id,
    pub revision: u64,
    pub parent: Head,
    pub replay_from: Head,
    pub roster: wire::Roster,
    pub reader: Id,
}

impl ResumeCheckpoint {
    pub fn sign(&self, signing: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        Signed::new(signing, CHECKPOINT, self.clone(), CAP)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeReader {
    pub request: RequestId,
    pub room: Id,
    pub genesis: Id,
    pub policy_revision: u64,
    pub prior_decision: Id,
    pub old_reader: Id,
    pub new_reader: Membership,
    pub recorded_head: Head,
    pub recorded_cursor: Option<ReaderPosition>,
    pub known_gap_digest: Option<Id>,
    pub parent: Head,
    pub roster: Id,
    pub package: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeOffer {
    pub request: Signed<ResumeReader>,
    pub successor: SuccessorLeafProof,
    pub package: Limited<u8, { wire::MAX_CONTROL }>,
}

pub struct CheckedResumeOffer {
    intent: ResumeReader,
    actors: [Id; 3],
}

impl CheckedResumeOffer {
    pub fn check_local_vote(&self, role: ResumeRoomRole, vote: &Signed<ResumeReader>) -> Result<()> {
        let index = match role { ResumeRoomRole::Publisher => 0, ResumeRoomRole::Holder => 1 };
        if vote.data != self.intent { return Err(Error::Binding); }
        vote.verify(self.actors[index], RESUME, CAP)
    }

    pub fn sign_local_vote(
        &self, role: ResumeRoomRole, signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<ResumeReader>> {
        let index = match role { ResumeRoomRole::Publisher => 0, ResumeRoomRole::Holder => 1 };
        if signer.device_id().as_bytes() != &self.actors[index] { return Err(Error::Binding); }
        self.intent.sign(signer)
    }

    pub fn authorize(self, votes: [&Signed<ResumeReader>; 3]) -> Result<AuthorizedResume> {
        let [publisher, holder, reader] = self.actors;
        for (vote, device) in votes.into_iter().zip(self.actors) {
            if vote.data != self.intent { return Err(Error::Binding); }
            vote.verify(device, RESUME, CAP)?;
        }
        let digest = wire::digest(RESUME, &wire::encode(&self.intent, CAP)?);
        Ok(AuthorizedResume { intent: self.intent, digest, publisher, holder, reader })
    }
}

pub struct AuthorizedResume {
    intent: ResumeReader,
    digest: Id,
    publisher: Id,
    holder: Id,
    reader: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeReaderStage {
    pub intent: Id,
    pub head: Head,
    pub roster: Id,
    pub commit: Id,
    pub welcome: Id,
    pub offered: u64,
    pub expires: u64,
}

impl ResumeReader {
    pub fn package_invitation(request: RequestId, room: Id, old_reader: Id, parent: Head) -> Result<Id> {
        Ok(wire::digest(b"kg/room-recovery/resume-reader-package/v1", &wire::encode(
            &(request, room, old_reader, parent), CAP,
        )?))
    }

    pub fn sign(&self, signing: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        Signed::new(signing, RESUME, self.clone(), CAP)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum ResumeRoomRole {
    Publisher,
    Holder,
}

impl VerifiedPolicy {
    /// Validate a checkpoint before signing locally or displaying a request.
    /// Both current signers use their installed roster. A returning reader
    /// instead verifies the two independent signatures on the same roster.
    fn resume_checkpoint_members(
        &self, cutover: &ConfirmedCreatorLeaf, checkpoint: &ResumeCheckpoint,
    ) -> Result<[Membership; 3]> {
        let reader = self.exact_member(checkpoint.reader)?;
        let certified_head = cutover.decision.data.stage.head;
        let creator = cutover.check(self, self.policy.head, self.policy.roster, certified_head, checkpoint.prior_decision)?;
        let creator = Membership {
            leaf: cutover.proof.leaf().data.id,
            device: cutover.proof.leaf().data.peer.device,
            floor: creator.floor(),
        };
        let has_member = |pin: Membership| {
            checkpoint.roster.iter().any(|row| row.data.id == pin.leaf
                && row.data.peer.device == pin.device && row.data.peer.certificate == pin.floor.digest
                && &row.data.peer.account == pin.floor.authority.as_bytes())
        };
        if self.policy.kind != Kind::Channel || !self.policy.allow_cut
            || checkpoint.room != self.policy.room || checkpoint.genesis != self.policy.genesis
            || checkpoint.revision != self.policy.revision
            || checkpoint.parent.id == [0; 32] || checkpoint.parent.epoch < certified_head.epoch
            || checkpoint.replay_from.id == [0; 32] || checkpoint.replay_from.epoch > checkpoint.parent.epoch
            || (checkpoint.replay_from.epoch == checkpoint.parent.epoch && checkpoint.replay_from != checkpoint.parent)
            || checkpoint.replay_from.epoch < self.policy.head.epoch
            || (checkpoint.replay_from.epoch == self.policy.head.epoch && checkpoint.replay_from != self.policy.head)
            || (checkpoint.parent.epoch == certified_head.epoch && checkpoint.parent != certified_head)
            || reader.leaf == self.holder.leaf || reader.leaf == self.creator.leaf
            || !checkpoint.roster.contains(cutover.proof.leaf())
            || !has_member(self.holder) || !has_member(reader)
        {
            return Err(Error::Binding);
        }
        Ok([creator, self.holder, reader])
    }

    pub fn sign_resume_checkpoint(
        &self, cutover: &ConfirmedCreatorLeaf, checkpoint: &ResumeCheckpoint,
        role: ResumeRoomRole, signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<ResumeCheckpoint>> {
        let [creator, holder, _] = self.resume_checkpoint_members(cutover, checkpoint)?;
        let member = match role { ResumeRoomRole::Publisher => creator, ResumeRoomRole::Holder => holder };
        if signer.device_id().as_bytes() != &member.device { return Err(Error::Binding); }
        checkpoint.sign(signer)
    }

    pub fn check_resume_checkpoint_signature(
        &self, cutover: &ConfirmedCreatorLeaf, signed: &Signed<ResumeCheckpoint>, role: ResumeRoomRole,
    ) -> Result<()> {
        let [creator, holder, _] = self.resume_checkpoint_members(cutover, &signed.data)?;
        let member = match role { ResumeRoomRole::Publisher => creator, ResumeRoomRole::Holder => holder };
        signed.verify(member.device, CHECKPOINT, CAP)
    }

    /// Current observations come from the Owner's authenticated roster.
    /// The caller checks that the current room and the reader's local Head
    /// have reached the displayed authority fence before atomic application.
    pub fn check_reader_resume_offer(
        &self, cutover: &ConfirmedCreatorLeaf, checkpoints: [&Signed<ResumeCheckpoint>; 2], offer: &ResumeOffer,
    ) -> Result<CheckedResumeOffer> {
        if offer.package.is_empty() { return Err(Error::Binding); }
        let chosen = &offer.request.data;
        self.check_initial_reader_request(cutover, chosen.prior_decision, &offer.request, &offer.successor,
            chosen.parent, checkpoints, wire::digest(b"kg/room-recovery/key-package/v1", &offer.package))
    }

    pub fn check_resume_reader(
        &self,
        cutover: &ConfirmedCreatorLeaf,
        durable_decision: Id,
        expected: &ResumeReader,
        votes: [&Signed<ResumeReader>; 3],
        replacement: &SuccessorLeafProof,
        current: Head,
        checkpoint: [&Signed<ResumeCheckpoint>; 2],
        package: Id,
    ) -> Result<AuthorizedResume> {
        if &votes[2].data != expected { return Err(Error::Binding); }
        self.check_initial_reader_request(cutover, durable_decision, votes[2], replacement, current, checkpoint, package)?
            .authorize(votes)
    }

    fn check_initial_reader_request(
        &self,
        cutover: &ConfirmedCreatorLeaf,
        durable_decision: Id,
        proposed: &Signed<ResumeReader>,
        replacement: &SuccessorLeafProof,
        current: Head,
        checkpoint: [&Signed<ResumeCheckpoint>; 2],
        package: Id,
    ) -> Result<CheckedResumeOffer> {
        let expected = &proposed.data;
        let current_checkpoint = &checkpoint[0].data;
        let roster = &current_checkpoint.roster;
        let current_creator = cutover.proof.leaf().data.peer;
        let [creator, holder, reader] = self.resume_checkpoint_members(cutover, current_checkpoint)?;
        if checkpoint[1].data != *current_checkpoint
            || current_checkpoint.prior_decision != durable_decision
            || current_checkpoint.reader != expected.old_reader || current_checkpoint.parent != current
        { return Err(Error::Binding); }
        checkpoint[0].verify(creator.device, CHECKPOINT, CAP)?;
        checkpoint[1].verify(holder.device, CHECKPOINT, CAP)?;
        if expected.request == [0; 16]
            || expected.room != self.policy.room
            || expected.genesis != self.policy.genesis
            || expected.policy_revision != self.policy.revision
            || expected.prior_decision != durable_decision
            || expected.recorded_head.id == [0; 32]
            || expected.recorded_head.epoch >= current_checkpoint.replay_from.epoch
            || expected.recorded_head.epoch < self.policy.head.epoch
            || (expected.recorded_head.epoch == self.policy.head.epoch && expected.recorded_head != self.policy.head)
            || expected.recorded_cursor.is_some_and(|cursor| cursor.epoch != expected.recorded_head.epoch
                || cursor.height == 0 || cursor.height as usize > crate::channels_v1::EPOCH_PUBLICATIONS
                || cursor.event == [0; 32])
            || expected.parent != current
            || expected.roster != wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(roster, CAP)?)
            || expected.package != package || package == [0; 32]
        { return Err(Error::Binding); }
        let successor = replacement.verify_reader_candidate(RoomKind::Channel, expected.room, current_creator, reader)?;
        let leaf = replacement.leaf();
        let invitation = ResumeReader::package_invitation(expected.request, expected.room, expected.old_reader, expected.parent)?;
        if leaf.data.invitation != invitation { return Err(Error::Binding); }
        if expected.new_reader != (Membership { leaf: leaf.data.id, device: leaf.data.peer.device, floor: successor.floor() })
            || roster.iter().any(|row| row.data.id == leaf.data.id || row.data.peer.device == leaf.data.peer.device)
        {
            return Err(Error::Binding);
        }
        proposed.verify(leaf.data.peer.device, RESUME, CAP)?;
        Ok(CheckedResumeOffer { intent: expected.clone(), actors: [creator.device, holder.device, leaf.data.peer.device] })
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum ResumeStageRole { Publisher, Holder, Reader }

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeStageEnvelope {
    pub checkpoints: [Signed<ResumeCheckpoint>; 2],
    pub offer: ResumeOffer,
    pub votes: [Signed<ResumeReader>; 3],
    pub publisher_stage: Signed<ResumeReaderStage>,
    pub after: wire::Roster,
    pub commit: Limited<u8, { wire::MAX_CONTROL }>,
    pub welcome: Limited<u8, { wire::MAX_CONTROL }>,
    pub survivors: Limited<wire::scoped::ScopedLeafProof, { wire::MEMBERS - 2 }>,
}

impl ResumeStageEnvelope {
    /// Callers separately validate the signatures and current membership of
    /// both stages. This only relates the two immutable phase payloads.
    pub fn is_renewal_of(&self, before: &Self) -> bool {
        let renewed = &self.publisher_stage.data;
        let mut previous = before.publisher_stage.data.clone();
        if renewed.offered < previous.expires { return false; }
        previous.offered = renewed.offered;
        previous.expires = renewed.expires;
        previous == *renewed && self.checkpoints == before.checkpoints && self.offer == before.offer
            && self.votes == before.votes && self.after == before.after
            && self.commit == before.commit && self.welcome == before.welcome && self.survivors == before.survivors
    }

    pub fn checked(&self, policy: &VerifiedPolicy, prior: &ConfirmedCreatorLeaf) -> Result<AuthorizedResume> {
        if self.offer.request != self.votes[2] { return Err(Error::Binding); }
        let resume = policy.check_reader_resume_offer(prior, self.checkpoints.each_ref(), &self.offer)?
            .authorize(self.votes.each_ref())?;
        resume.check_stage_signature(&self.publisher_stage, ResumeStageRole::Publisher)?;
        resume.check_material(&self.publisher_stage.data, &self.checkpoints[0].data.roster, &self.after,
            &self.offer.successor, &self.commit, &self.welcome)?;
        let creator = prior.proof.leaf().data.peer;
        let reader = self.offer.successor.leaf();
        let opening = &policy.policy.opening.data;
        // The policy has already authenticated its exact roster and scoped grants.
        // A later roster entry still needs the ordinary current-publisher proof.
        let additional = self.after.iter().filter(|row| {
            row.data.peer != creator && *row != reader && !opening.roster.contains(row)
        });
        if self.survivors.len() != additional.clone().count() { return Err(Error::Binding); }
        for existing in additional {
            let proof = self.survivors.iter().find(|proof| proof.leaf() == existing).ok_or(Error::Binding)?;
            proof.verify(RoomKind::Channel, self.offer.request.data.room, creator)?;
        }
        Ok(resume)
    }

    pub fn display(&self) -> Result<Id> {
        Ok(wire::digest(b"kg/room-recovery/display-resume-stage/v1", &wire::encode(&self.publisher_stage, CAP)?))
    }
}

impl AuthorizedResume {
    fn stage_actor(&self, role: ResumeStageRole) -> Id {
        match role { ResumeStageRole::Publisher => self.publisher, ResumeStageRole::Holder => self.holder,
            ResumeStageRole::Reader => self.reader }
    }

    fn check_stage_body(&self, data: &ResumeReaderStage) -> Result<()> {
        if data.intent != self.digest || self.intent.parent.epoch.checked_add(1) != Some(data.head.epoch)
            || [data.head.id, data.roster, data.commit, data.welcome].contains(&[0; 32])
            || data.offered == 0 || data.offered >= data.expires || data.expires - data.offered > RESUME_CONSENT_SECONDS
        { return Err(Error::Binding); }
        Ok(())
    }

    pub fn create_stage(
        &self, child: Head, after: &wire::Roster, commit: &[u8], welcome: &[u8], now: u64,
    ) -> Result<ResumeReaderStage> {
        let data = ResumeReaderStage { intent: self.digest, head: child,
            roster: wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(after, CAP)?),
            commit: wire::digest(b"kg/room-recovery/resume-commit/v1", commit),
            welcome: wire::digest(b"kg/room-recovery/resume-welcome/v1", welcome),
            offered: now, expires: now.checked_add(RESUME_CONSENT_SECONDS).ok_or(Error::Binding)?,
        };
        self.check_stage_body(&data)?;
        Ok(data)
    }

    pub fn sign_stage(
        &self, data: ResumeReaderStage, role: ResumeStageRole, now: u64, signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<ResumeReaderStage>> {
        self.check_stage_body(&data)?;
        if !(data.offered..data.expires).contains(&now) || signer.device_id().as_bytes() != &self.stage_actor(role) {
            return Err(Error::Binding);
        }
        data.sign(signer)
    }

    pub fn check_stage_signature(&self, stage: &Signed<ResumeReaderStage>, role: ResumeStageRole) -> Result<()> {
        self.check_stage_body(&stage.data)?;
        stage.verify(self.stage_actor(role), RESUME_STAGE, CAP)
    }

    pub fn check_stage(&self, data: &ResumeReaderStage, approvals: [&Signed<ResumeReaderStage>; 3]) -> Result<Id> {
        self.check_stage_body(data)?;
        for (approval, role) in approvals.into_iter().zip([ResumeStageRole::Publisher, ResumeStageRole::Holder, ResumeStageRole::Reader]) {
            if &approval.data != data { return Err(Error::Binding); }
            self.check_stage_signature(approval, role)?;
        }
        Ok(wire::digest(RESUME_STAGE, &wire::encode(data, CAP)?))
    }
}

/// Durable member proof. The actual Commit and Welcome are checked against
/// these signed digests before this proof is installed in protected state.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeCertificate {
    pub prior: ConfirmedCreatorLeaf,
    pub replacement: SuccessorLeafProof,
    pub checkpoints: [Signed<ResumeCheckpoint>; 2],
    pub request: ResumeReader,
    pub votes: [Signed<ResumeReader>; 3],
    pub stage: ResumeReaderStage,
    pub confirmations: [Signed<ResumeReaderStage>; 3],
}

impl ResumeCertificate {
    pub fn checked(&self, policy: &VerifiedPolicy) -> Result<(AuthorizedResume, Id)> {
        let resume = policy.check_resume_reader(&self.prior, self.request.prior_decision, &self.request,
            self.votes.each_ref(), &self.replacement, self.request.parent, self.checkpoints.each_ref(), self.request.package)?;
        let durable = resume.check_stage(&self.stage, self.confirmations.each_ref())?;
        Ok((resume, durable))
    }

    pub fn check_durable(&self, policy: &VerifiedPolicy, readback: &Signed<ResumeCommitted>) -> Result<Id> {
        let (authorized, durable) = self.checked(policy)?;
        authorized.check_committed(&self.stage, durable, readback)?;
        Ok(durable)
    }

    pub fn carrier_leaf(&self, policy: &VerifiedPolicy, creator: wire::Peer) -> Result<wire::scoped::CarrierLeaf<'_>> {
        self.checked(policy)?;
        let grant = kilogram_identity::ScopedGrant::decode(self.replacement.grant()).map_err(|_| Error::Binding)?;
        let leaf = self.replacement.leaf();
        if leaf.data.peer == creator { return Err(Error::Binding); }
        RoomKind::Channel.check_leaf(self.request.room, creator, leaf)?;
        Ok(wire::scoped::CarrierLeaf::checked(leaf, grant, RoomKind::Channel, creator))
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeCommitted {
    pub request: RequestId,
    pub stage: Id,
    pub child: Head,
}

impl AuthorizedResume {
    /// Called only on readback of an installed publisher-side provider.
    pub fn sign_committed(&self, stage: &ResumeReaderStage, durable: Id,
        signing: &kilogram_identity::DeviceIdentity) -> Result<Signed<ResumeCommitted>> {
        if signing.device_id().as_bytes() != &self.publisher || durable == [0; 32] { return Err(Error::Binding); }
        let value = ResumeCommitted { request: self.intent.request, stage: durable, child: stage.head };
        Signed::new(signing, COMMITTED, value, CAP)
    }

    pub fn check_committed(&self, stage: &ResumeReaderStage, durable: Id, signed: &Signed<ResumeCommitted>) -> Result<()> {
        if signed.data != (ResumeCommitted { request: self.intent.request, stage: durable, child: stage.head }) {
            return Err(Error::Binding);
        }
        signed.verify(self.publisher, COMMITTED, CAP)
    }
}

impl ResumeReaderStage {
    pub fn sign(&self, signing: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        Signed::new(signing, RESUME_STAGE, self.clone(), CAP)
    }
}

impl AuthorizedResume {
    /// Validate the exact public result before the application rehearses its
    /// candidate-local Welcome, or changes any installed provider.
    pub fn check_material(&self, stage: &ResumeReaderStage, before: &wire::Roster,
        after: &wire::Roster, successor: &SuccessorLeafProof, commit: &[u8], welcome: &[u8]) -> Result<()> {
        if commit.is_empty() || welcome.is_empty() || commit.len() > CAP || welcome.len() > CAP
            || successor.leaf().data.id != self.intent.new_reader.leaf
            || self.intent.roster != wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(before, CAP)?)
            || stage.roster != wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(after, CAP)?)
            || stage.commit != wire::digest(b"kg/room-recovery/resume-commit/v1", commit)
            || stage.welcome != wire::digest(b"kg/room-recovery/resume-welcome/v1", welcome)
            || !before.iter().map(|member| if member.data.id == self.intent.old_reader { successor.leaf() } else { member })
                .eq(after.iter())
        { return Err(Error::Binding); }
        Ok(())
    }
}
