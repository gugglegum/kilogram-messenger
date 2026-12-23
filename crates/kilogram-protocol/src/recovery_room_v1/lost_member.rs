//! Same-room return for a previously prepared ordinary member.
//! MLS is performed by the Owner after scoped authentication and consent.
use super::*;

mod probe;
pub use probe::{LostMemberProbe, LostMemberProbePeer};
mod address_turn;
mod readback;
mod activation;
mod transition;
pub use readback::{LostMemberReadback, LostMemberReadbackHello};
pub use activation::LostMemberActivated;
pub use transition::LostMemberTransition;
pub use address_turn::RoomIssuerLookup;
mod introduction;
pub use introduction::{LostMemberIssuerAddress, LostMemberIssuerIntroduction};
mod stage_transfer;
pub use stage_transfer::{LostMemberWelcomeHeader, LostMemberWelcomePart};

const MEMBER_RETURN: &[u8] = b"room-recovery/1/lost-member";
const MEMBER_CHECKPOINT: &[u8] = b"room-recovery/1/lost-member-checkpoint";
const MEMBER_STAGE: &[u8] = b"room-recovery/1/lost-member-stage";
const MEMBER_INSTALLED: &[u8] = b"room-recovery/1/lost-member-installed";
const MEMBER_TURN: &[u8] = b"room-recovery/1/lost-member-turn";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberCheckpoint {
    pub room: Id,
    pub genesis: Id,
    pub policy: Id,
    pub revision: u64,
    pub head: Head,
    pub roster: wire::Roster,
    pub issuer: Membership,
    pub old_member: Membership,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberIntent {
    pub request: RequestId,
    pub checkpoint: Id,
    pub previous: Membership,
    pub replacement: Membership,
    pub package: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberCandidate {
    pub intent: Signed<LostMemberIntent>,
    pub leaf: SuccessorLeafProof,
    pub package: Limited<u8, { wire::MAX_CONTROL }>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberStage {
    pub request: RequestId,
    pub intent: Id,
    pub parent: Head,
    pub child: Head,
    pub roster: Id,
    pub commit: Id,
    pub welcome: Id,
    pub readback: Id,
    pub confirmed_at: u64,
    pub expires: u64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberInstalled {
    pub request: RequestId,
    pub stage: Id,
    pub child: Head,
}

/// Fresh connection evidence kept separately from the durable Intent and
/// Installed receipt. The transport derives both challenges and the exporter.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberSession {
    pub room: Id,
    pub checkpoint: Id,
    pub request: RequestId,
    pub intent: Option<Id>,
    pub issuer: bool,
    pub endpoints: [Id; 2],
    pub challenges: [Id; 2],
    pub exporter: Id,
}

pub struct CheckedLostMember<'a> {
    current: &'a LostMemberCheckpoint,
    candidate: &'a LostMemberCandidate,
    digest: Id,
}

fn confirmed_member(roster: &wire::Roster, pin: Membership) -> Option<&Signed<wire::Leaf>> {
    roster.iter().find(|row| row.data.id == pin.leaf && row.data.peer.device == pin.device
        && &row.data.peer.account == pin.floor.authority.as_bytes() && row.data.peer.certificate == pin.floor.digest)
}

impl LostMemberIntent {
    pub fn invitation(request: RequestId, room: Id, old: Id, head: Head) -> Result<Id> {
        Ok(wire::digest(MEMBER_RETURN, &wire::encode(&(request, room, old, head), CAP)?))
    }

    pub fn sign(&self, identity: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        if identity.device_id().as_bytes() != &self.replacement.device { return Err(Error::Binding); }
        Signed::new(identity, MEMBER_RETURN, self.clone(), CAP)
    }
}

impl VerifiedPolicy {
    fn lost_member_checkpoint_signer(&self, known: &LostMemberCheckpoint,
        replacement: Option<&ConfirmedCreatorLeaf>) -> Result<wire::Peer> {
        let kind = match self.policy.kind {
            Kind::Group => crate::channels_v1::Kind::Group,
            Kind::Channel => crate::channels_v1::Kind::Channel,
        };
        let old = self.exact_member(known.old_member.leaf)?;
        if known.room != self.policy.room || known.genesis != self.policy.genesis
            || known.policy != self.digest || known.revision != self.policy.revision
            || known.head.id == [0; 32] || known.head.epoch < self.policy.head.epoch
            || replacement.is_none() && known.head != self.policy.head
            || known.head.epoch == self.policy.head.epoch && (known.head != self.policy.head
                || wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(&known.roster, CAP)?) != self.policy.roster)
            || known.old_member != old || old.leaf == self.creator.leaf
            || confirmed_member(&known.roster, old).is_none()
        {
            return Err(Error::Binding);
        }
        let (issuer, leaf) = if let Some(replacement) = replacement {
            let changed_head = replacement.holder_stage.data.head;
            if known.head != changed_head {
                return Err(Error::Binding);
            }
            let proof = self.check_creator_successor(&replacement.intent, &replacement.proof, self.policy.head,
                self.policy.roster, replacement.intent.data.key_package)?;
            let decision = proof.check_decision(&replacement.holder_stage.data, &replacement.decision)?;
            let grant = replacement.check(self, self.policy.head, self.policy.roster, changed_head, decision)?;
            let leaf = replacement.proof.leaf();
            (Membership { leaf: leaf.data.id, device: leaf.data.peer.device, floor: grant.floor() }, leaf)
        } else {
            (self.creator, confirmed_member(&known.roster, self.creator).ok_or(Error::Binding)?)
        };
        if known.issuer != issuer || !known.roster.contains(leaf) || issuer.leaf == old.leaf { return Err(Error::Binding); }
        let peer = leaf.data.peer;
        for member in known.roster.iter() { kind.check_leaf(known.room, peer, member)?; }
        Ok(peer)
    }

    pub fn sign_lost_member_checkpoint(&self, known: &LostMemberCheckpoint, replacement: Option<&ConfirmedCreatorLeaf>,
        signer: &kilogram_identity::DeviceIdentity) -> Result<Signed<LostMemberCheckpoint>> {
        let issuer = self.lost_member_checkpoint_signer(known, replacement)?;
        if signer.device_id().as_bytes() != &issuer.device { return Err(Error::Binding); }
        Signed::new(signer, MEMBER_CHECKPOINT, known.clone(), CAP)
    }

    pub fn check_lost_member_checkpoint(&self, known: &Signed<LostMemberCheckpoint>,
        replacement: Option<&ConfirmedCreatorLeaf>) -> Result<(Id, wire::Peer)> {
        let issuer = self.lost_member_checkpoint_signer(&known.data, replacement)?;
        known.verify(issuer.device, MEMBER_CHECKPOINT, CAP)?;
        Ok((wire::digest(MEMBER_CHECKPOINT, &wire::encode(&known.data, CAP)?), issuer))
    }

    pub fn check_lost_member_issuer_session(&self,
        known: &Signed<LostMemberCheckpoint>, replacement: Option<&ConfirmedCreatorLeaf>,
        expected: &LostMemberSession, presented: &Signed<LostMemberSession>) -> Result<()> {
        let (checkpoint, issuer) = self.check_lost_member_checkpoint(known, replacement)?;
        if !expected.issuer || expected.room != known.data.room || expected.checkpoint != checkpoint
            || expected.active_binding().is_err() || &presented.data != expected
        {
            return Err(Error::Binding);
        }
        presented.verify(issuer.device, MEMBER_TURN, CAP)
    }

    pub fn check_lost_member_candidate<'a>(&self, known: &'a Signed<LostMemberCheckpoint>,
        replacement: Option<&ConfirmedCreatorLeaf>, candidate: &'a LostMemberCandidate) -> Result<CheckedLostMember<'a>> {
        let current = &known.data;
        let (checkpoint, issuer) = self.check_lost_member_checkpoint(known, replacement)?;
        let intent = &candidate.intent.data;
        let kind = match self.policy.kind {
            Kind::Group => crate::channels_v1::Kind::Group,
            Kind::Channel => crate::channels_v1::Kind::Channel,
        };
        let grant = candidate.leaf.verify_against_prior(kind, current.room, issuer, current.old_member)?;
        let leaf = &candidate.leaf.leaf().data;
        if intent.request == [0; 16] || leaf.peer == issuer || intent.previous != current.old_member
            || intent.checkpoint != checkpoint
            || leaf.invitation != LostMemberIntent::invitation(intent.request, current.room, intent.previous.leaf, current.head)?
            || intent.replacement != (Membership { leaf: leaf.id, device: leaf.peer.device, floor: grant.floor() })
            || current.roster.iter().any(|entry| entry.data.id == leaf.id || entry.data.peer.device == leaf.peer.device)
            || candidate.package.is_empty() || intent.package != wire::digest(b"kg/room-recovery/key-package/v1", &candidate.package)
        { return Err(Error::Binding); }
        candidate.intent.verify(leaf.peer.device, MEMBER_RETURN, CAP)?;
        Ok(CheckedLostMember { current, candidate, digest: wire::digest(MEMBER_RETURN, &wire::encode(intent, CAP)?) })
    }
}

impl LostMemberSession {
    fn active_binding(&self) -> Result<()> {
        if self.room == [0; 32] || self.checkpoint == [0; 32] || self.request == [0; 16]
            || self.intent == Some([0; 32]) || self.endpoints.contains(&[0; 32])
            || self.endpoints[0] == self.endpoints[1] || self.challenges.contains(&[0; 32])
            || self.challenges[0] == self.challenges[1] || self.exporter == [0; 32]
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn sign(&self, signer: &kilogram_identity::DeviceIdentity) -> Result<Signed<Self>> {
        self.active_binding()?;
        Signed::new(signer, MEMBER_TURN, self.clone(), CAP)
    }
}

impl CheckedLostMember<'_> {
    pub fn check_candidate_session(&self, expected: &LostMemberSession,
        presented: &Signed<LostMemberSession>) -> Result<()> {
        expected.active_binding()?;
        let candidate = &self.candidate.intent.data;
        if expected.issuer || expected.room != self.current.room || expected.checkpoint != candidate.checkpoint
            || expected.request != candidate.request || expected.intent != Some(self.digest) || &presented.data != expected
        {
            return Err(Error::Binding);
        }
        presented.verify(candidate.replacement.device, MEMBER_TURN, CAP)
    }

    fn check_stage_shape(&self, stage: &LostMemberStage, after: &wire::Roster) -> Result<()> {
        let accepted = self.candidate.leaf.leaf();
        let previous = self.current.old_member.leaf;
        let expected = wire::Roster::new(self.current.roster.iter().map(|leaf| {
            if leaf.data.id == previous { accepted.clone() } else { leaf.clone() }
        }).collect())?;
        if stage.intent != self.digest || stage.request != self.candidate.intent.data.request
            || stage.parent != self.current.head || stage.parent.epoch.checked_add(1) != Some(stage.child.epoch)
            || stage.child.id == [0; 32] || after != &expected
            || stage.roster != wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(after, CAP)?)
            || stage.commit == [0; 32] || stage.welcome == [0; 32] || stage.readback == [0; 32] || stage.confirmed_at == 0
            || stage.expires.checked_sub(stage.confirmed_at).is_none_or(|span| !(1..=10 * 60).contains(&span))
        { return Err(Error::Binding); }
        Ok(())
    }

    fn check_stage(&self, stage: &LostMemberStage, after: &wire::Roster, commit: &[u8], welcome: &[u8]) -> Result<()> {
        self.check_stage_shape(stage, after)?;
        if !(1..=CAP).contains(&commit.len()) || !(1..=CAP).contains(&welcome.len())
            || stage.commit != wire::digest(MEMBER_STAGE, commit) || stage.welcome != wire::digest(MEMBER_STAGE, welcome)
        { return Err(Error::Binding); }
        Ok(())
    }

    pub fn check_staged(&self, issuer: &Signed<LostMemberStage>, after: &wire::Roster, commit: &[u8], welcome: &[u8]) -> Result<()> {
        self.check_stage(&issuer.data, after, commit, welcome)?;
        issuer.verify(self.current.issuer.device, MEMBER_STAGE, CAP)
    }

    pub fn check_confirmed(&self, issuer: &Signed<LostMemberStage>, member: &Signed<LostMemberStage>,
        after: &wire::Roster, commit: &[u8], welcome: &[u8]) -> Result<Id> {
        self.check_staged(issuer, after, commit, welcome)?;
        if issuer.data != member.data { return Err(Error::Binding); }
        member.verify(self.candidate.intent.data.replacement.device, MEMBER_STAGE, CAP)?;
        Ok(wire::digest(MEMBER_STAGE, &wire::encode(&issuer.data, CAP)?))
    }

    pub fn check_installed(&self, receipt: &Signed<LostMemberInstalled>, stage: &LostMemberStage, staged: Id) -> Result<()> {
        if receipt.data != (LostMemberInstalled { request: stage.request, stage: staged, child: stage.child }) {
            return Err(Error::Binding);
        }
        receipt.verify(self.current.issuer.device, MEMBER_INSTALLED, CAP)
    }
}

const ISSUER_ADMISSION: &[u8] = b"room-recovery/1/lost-member-issuer-admission";
const MEMBER_ADMISSION: &[u8] = b"room-recovery/1/lost-member-candidate-admission";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberAdmission {
    pub room: Id,
    pub policy: Id,
    pub previous: Id,
    pub request: RequestId,
    pub endpoints: [Id; 2],
    pub challenges: [Id; 2],
    pub exporter: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberClaim {
    pub subject: LostMemberAdmission,
    pub grant: Limited<u8, { kilogram_identity::MAX_SCOPED_GRANT_BYTES }>,
}

impl VerifiedPolicy {
    fn check_lost_member_admission(&self, turn: &LostMemberAdmission) -> Result<Membership> {
        let previous = self.exact_member(turn.previous)?;
        if turn.room != self.policy.room || turn.policy != self.digest
            || turn.previous == self.creator.leaf || turn.request == [0; 16]
            || turn.endpoints.contains(&[0; 32]) || turn.endpoints[0] == turn.endpoints[1]
            || turn.challenges.contains(&[0; 32]) || turn.challenges[0] == turn.challenges[1]
            || turn.exporter == [0; 32]
        {
            return Err(Error::Binding);
        }
        Ok(previous)
    }

    fn live_lost_member_issuer(&self, creator: Option<&ConfirmedCreatorLeaf>) -> Result<Id> {
        let Some(creator) = creator else { return Ok(self.creator.device); };
        let head = creator.holder_stage.data.head;
        let checked = self.check_creator_successor(&creator.intent, &creator.proof, self.policy.head,
            self.policy.roster, creator.intent.data.key_package)?;
        let decision = checked.check_decision(&creator.holder_stage.data, &creator.decision)?;
        creator.check(self, self.policy.head, self.policy.roster, head, decision)?;
        Ok(creator.proof.leaf().data.peer.device)
    }

    pub fn sign_lost_member_issuer(
        &self, turn: LostMemberAdmission, creator: Option<&ConfirmedCreatorLeaf>,
        signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberAdmission>> {
        self.check_lost_member_admission(&turn)?;
        if signer.device_id().as_bytes() != &self.live_lost_member_issuer(creator)? { return Err(Error::Binding); }
        Signed::new(signer, ISSUER_ADMISSION, turn, CAP)
    }

    pub fn verify_lost_member_issuer(
        &self, expected: &LostMemberAdmission, signed: &Signed<LostMemberAdmission>,
        creator: Option<&ConfirmedCreatorLeaf>,
    ) -> Result<()> {
        self.check_lost_member_admission(expected)?;
        if &signed.data != expected { return Err(Error::Binding); }
        signed.verify(self.live_lost_member_issuer(creator)?, ISSUER_ADMISSION, CAP)
    }

    fn checked_member_admission(&self, value: &LostMemberClaim) -> Result<VerifiedScopedGrant> {
        let previous = self.check_lost_member_admission(&value.subject)?;
        let next = kilogram_identity::ScopedGrant::decode(&value.grant).map_err(|_| Error::Binding)?;
        next.check_floor(previous.floor).map_err(|_| Error::Binding)?;
        if next.floor().revision <= previous.floor.revision
            || next.active_credential().map_err(|_| Error::Binding)?.0.device_id().as_bytes() == &previous.device
        { return Err(Error::Binding); }
        Ok(next)
    }

    pub fn sign_lost_member_claim(
        &self, value: LostMemberClaim, signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberClaim>> {
        let grant = self.checked_member_admission(&value)?;
        if grant.active_credential().map_err(|_| Error::Binding)?.0.device_id() != signer.device_id() {
            return Err(Error::Binding);
        }
        Signed::new(signer, MEMBER_ADMISSION, value, CAP)
    }

    pub fn verify_lost_member_claim(
        &self, expected: &LostMemberAdmission, signed: &Signed<LostMemberClaim>,
    ) -> Result<VerifiedScopedGrant> {
        if &signed.data.subject != expected { return Err(Error::Binding); }
        let grant = self.checked_member_admission(&signed.data)?;
        let (certificate, _) = grant.active_credential().map_err(|_| Error::Binding)?;
        signed.verify(*certificate.device_id().as_bytes(), MEMBER_ADMISSION, CAP)?;
        Ok(grant)
    }
}

impl CheckedLostMember<'_> {
    pub fn stage_with(
        &self, child: Head, after: &wire::Roster, commit: &[u8], welcome: &[u8],
        readback: &crate::recovery_route_v1::ReadKey, now: u64, issuer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberStage>> {
        if issuer.device_id().as_bytes() != &self.current.issuer.device { return Err(Error::Binding); }
        let stage = LostMemberStage {
            request: self.candidate.intent.data.request,
            intent: self.digest,
            parent: self.current.head,
            child,
            roster: wire::digest(b"kg/room-recovery/roster/v1", &wire::encode(after, CAP)?),
            commit: wire::digest(MEMBER_STAGE, commit),
            welcome: wire::digest(MEMBER_STAGE, welcome),
            readback: readback.commitment()?,
            confirmed_at: now,
            expires: now.checked_add(10 * 60).ok_or(Error::Binding)?,
        };
        self.check_stage(&stage, after, commit, welcome)?;
        Signed::new(issuer, MEMBER_STAGE, stage, CAP)
    }

    pub fn confirm_member_stage(
        &self, issuer: &Signed<LostMemberStage>, after: &wire::Roster, commit: &[u8], welcome: &[u8],
        now: u64, member: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberStage>> {
        if member.device_id().as_bytes() != &self.candidate.intent.data.replacement.device
            || !(issuer.data.confirmed_at..issuer.data.expires).contains(&now)
        {
            return Err(Error::Binding);
        }
        self.check_staged(issuer, after, commit, welcome)?;
        Signed::new(member, MEMBER_STAGE, issuer.data.clone(), CAP)
    }

    pub fn installed_receipt(
        &self, issuer: &Signed<LostMemberStage>, confirmed: &Signed<LostMemberStage>,
        after: &wire::Roster, commit: &[u8], welcome: &[u8],
        now: u64, signer: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<LostMemberInstalled>> {
        if signer.device_id().as_bytes() != &self.current.issuer.device
            || !(issuer.data.confirmed_at..issuer.data.expires).contains(&now)
        {
            return Err(Error::Binding);
        }
        let staged = self.check_confirmed(issuer, confirmed, after, commit, welcome)?;
        let receipt = LostMemberInstalled { request: issuer.data.request, stage: staged, child: issuer.data.child };
        Signed::new(signer, MEMBER_INSTALLED, receipt, CAP)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberCommitProof {
    pub checkpoint: Signed<LostMemberCheckpoint>,
    pub candidate: LostMemberCandidate,
    pub issuer_stage: Signed<LostMemberStage>,
    pub member_stage: Signed<LostMemberStage>,
    pub installed: Signed<LostMemberInstalled>,
    pub after: wire::Roster,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberStagedWelcome {
    pub issuer_readback: crate::recovery_route_v1::ReadKey,
    pub checkpoint: Signed<LostMemberCheckpoint>,
    pub candidate: LostMemberCandidate,
    pub issuer_stage: Signed<LostMemberStage>,
    pub after: wire::Roster,
    pub commit: Limited<u8, { wire::MAX_CONTROL }>,
    pub welcome: Limited<u8, { wire::MAX_CONTROL }>,
}

impl LostMemberStagedWelcome {
    pub fn display_request(checkpoint: &Signed<LostMemberCheckpoint>, candidate: &LostMemberCandidate) -> Result<Id> {
        let contents = (&checkpoint.data, &candidate.intent.data);
        Ok(wire::digest(b"room-recovery/1/display-lost-member-request", &wire::encode(&contents, CAP)?))
    }

    pub fn display(&self) -> Result<Id> {
        let contents = (&self.checkpoint.data, &self.candidate.intent.data, &self.issuer_stage.data);
        Ok(wire::digest(b"room-recovery/1/display-lost-member-stage", &wire::encode(&contents, CAP)?))
    }

    pub fn checked<'a>(&'a self, policy: &VerifiedPolicy, creator: Option<&ConfirmedCreatorLeaf>) -> Result<CheckedLostMember<'a>> {
        let candidate = policy.check_lost_member_candidate(&self.checkpoint, creator, &self.candidate)?;
        candidate.check_staged(&self.issuer_stage, &self.after, &self.commit, &self.welcome)?;
        if self.issuer_readback.commitment()? != self.issuer_stage.data.readback {
            return Err(Error::Binding);
        }
        Ok(candidate)
    }
}

impl LostMemberCommitProof {
    pub fn check(&self, policy: &VerifiedPolicy, creator: Option<&ConfirmedCreatorLeaf>) -> Result<Id> {
        let checked = policy.check_lost_member_candidate(&self.checkpoint, creator, &self.candidate)?;
        let stage = &self.issuer_stage.data;
        checked.check_stage_shape(stage, &self.after)?;
        if self.member_stage.data != *stage {
            return Err(Error::Binding);
        }
        self.issuer_stage.verify(self.checkpoint.data.issuer.device, MEMBER_STAGE, CAP)?;
        self.member_stage.verify(self.candidate.intent.data.replacement.device, MEMBER_STAGE, CAP)?;
        let exact = wire::digest(MEMBER_STAGE, &wire::encode(stage, CAP)?);
        checked.check_installed(&self.installed, stage, exact)?;
        Ok(exact)
    }

    pub fn verify_commit(&self, policy: &VerifiedPolicy, creator: Option<&ConfirmedCreatorLeaf>, commit: &[u8]) -> Result<Id> {
        if !(1..=CAP).contains(&commit.len()) || wire::digest(MEMBER_STAGE, commit) != self.issuer_stage.data.commit {
            return Err(Error::Binding);
        }
        self.check(policy, creator)
    }

    pub fn carrier_leaf<'a>(&'a self, policy: &VerifiedPolicy, previous_creator: Option<&ConfirmedCreatorLeaf>,
        kind: crate::channels_v1::Kind, current_creator: wire::Peer) -> Result<wire::scoped::CarrierLeaf<'a>>
    {
        self.check(policy, previous_creator)?;
        let (_, issuer) = policy.check_lost_member_checkpoint(&self.checkpoint, previous_creator)?;
        let replacement = &self.candidate.leaf;
        if replacement.leaf().data.peer == current_creator { return Err(Error::Binding); }
        kind.check_leaf(self.checkpoint.data.room, current_creator, replacement.leaf())?;
        let grant = replacement.verify_against_prior(kind, self.checkpoint.data.room, issuer, self.checkpoint.data.old_member)?;
        Ok(wire::scoped::CarrierLeaf::checked(replacement.leaf(), grant, kind, current_creator))
    }
}
