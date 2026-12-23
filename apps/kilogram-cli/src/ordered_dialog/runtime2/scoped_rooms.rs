//! Local member credentials and private carrier authorization sit alongside
//! the existing MLS snapshot. No Direct credential is a room credential.
use super::*;
use kilogram_protocol::groups_v1::{self as group, scoped};
use kilogram_protocol::channels_v1::Kind;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

mod admitted;
mod anchored_invitation;
mod recovered_identity;
pub(super) use anchored_invitation::{AnchoredOffer, Invitation};
mod returned_member;
pub(in crate::ordered_dialog::runtime2) use recovered_identity::{ConfirmedMember, MemberProof, ResumedMember};
pub(in crate::ordered_dialog::runtime2) use returned_member::ReturnedMember;

const VERSION: u8 = 1;
const RECOVERED_VERSION: u8 = 2;
const OFFER_DOMAIN: &[u8] = b"scoped-room/v1/offer";
const CANDIDATE_DOMAIN: &[u8] = b"scoped-room/v1/candidate";
const ANCHORED_INCOMING_PREFIX: &[u8] = b"KILOGRAM-SCOPE-ROOM-OFFER/2\0";
const INCOMING_PREFIX: &[u8] = b"KILOGRAM-SCOPE-ROOM-OFFER/1\0";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum Control {
    Offer(Box<group::Signed<Offer>>),
    Candidate { room: group::Id, candidate: Box<group::Signed<Candidate>> },
    Welcome { room: group::Id, offer: group::Id, welcome: Box<group::Packet>, binding: scoped::CarrierBinding },
    Decline { room: group::Id, offer: group::Id },
    Installed { room: group::Id, offer: group::Id, head: group::Head },
    BindOffer { member: group::Id, target: group::Id, signed: group::Signed<scoped::CarrierIntent> },
    BindAccepted { member: group::Id, target: group::Id, binding: scoped::CarrierBinding },
    BindInstalled { request: [u8; 16] },
    Finalized { room: group::Id, offer: group::Id, head: group::Head },
    BindFinalized { request: [u8; 16] },
    AnchoredOffer(Box<group::Signed<AnchoredOffer>>),
}

#[cfg(test)]
impl Control {
    pub(super) fn diagnostic_label(&self) -> &'static str {
        match self {
            Self::Offer(_) => "offer",
            Self::Candidate { .. } => "candidate",
            Self::Welcome { .. } => "welcome",
            Self::Decline { .. } => "decline",
            Self::Installed { .. } => "installed",
            Self::BindOffer { .. } => "bind-offer",
            Self::BindAccepted { .. } => "bind-accepted",
            Self::BindInstalled { .. } => "bind-installed",
            Self::Finalized { .. } => "finalized",
            Self::BindFinalized { .. } => "bind-finalized",
            Self::AnchoredOffer(_) => "anchored-offer",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Incoming {
    pub contact: db::contacts::ContextRef,
    pub offer: Invitation,
    pub declined: bool,
}

impl Incoming {
    pub(super) fn store(&self) -> Result<Vec<u8>> {
        match &self.offer {
            Invitation::Original(offer) => Ok([INCOMING_PREFIX,
                &group::encode(&(&self.contact, offer, self.declined), group::MAX_CONTROL)?].concat()),
            Invitation::Anchored(_) => Ok([ANCHORED_INCOMING_PREFIX,
                &group::encode(self, group::MAX_CONTROL)?].concat()),
        }
    }

    pub(super) fn load(raw: &[u8]) -> Result<Option<Self>> {
        if let Some(payload) = raw.strip_prefix(INCOMING_PREFIX) {
            let (contact, offer, declined) = group::decode(payload, group::MAX_CONTROL)?;
            return Ok(Some(Self { contact, offer: Invitation::Original(offer), declined }));
        }
        let Some(payload) = raw.strip_prefix(ANCHORED_INCOMING_PREFIX) else { return Ok(None); };
        let current: Self = group::decode(payload, group::MAX_CONTROL)?;
        ensure!(matches!(current.offer, Invitation::Anchored(_)));
        Ok(Some(current))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Offer {
    pub id: group::Id,
    pub genesis: group::Signed<group::Genesis>,
    pub head: group::Head,
    pub entrant: group::Id,
    pub direct: group::Id,
    pub credentials: [group::Id; 2],
    pub roster: group::Limited<scoped::ScopedLeafProof, {group::MEMBERS}>,
    pub expires: u64,
}

impl Offer {
    pub(super) fn sign(self, signer: &kilogram_identity::DeviceIdentity) -> Result<group::Signed<Self>> {
        ensure!(self.genesis.data.creator.device == *signer.device_id().as_bytes(), "Only the scoped room creator may issue an invitation");
        Ok(group::Signed::new(signer, OFFER_DOMAIN, self, group::MAX_CONTROL)?)
    }

    pub(super) fn verify(
        envelope: &group::Signed<Self>, direct: group::Id,
        credentials: [&wire::RootVerifiedCredential; 2], wall: u64,
    ) -> Result<Kind> {
        let offer = &envelope.data;
        let id = offer.genesis.data.group;
        let creator = offer.genesis.data.creator;
        let (kind, scoped) = Kind::genesis_mode(&offer.genesis)?;
        ensure!(scoped, "Scoped room invitation uses a legacy genesis");
        ensure!(offer.head.id != [0; 32] && offer.id != [0; 32] && offer.entrant != [0; 32]
            && offer.direct == direct && offer.credentials == credentials.map(wire::RootVerifiedCredential::reference)
            && wall < offer.expires && offer.expires.saturating_sub(wall) <= group::INVITATION_TTL,
            "Scoped room invitation target or expiry");
        ensure!(!offer.roster.is_empty() && offer.roster.len() < group::MEMBERS, "Scoped room invitation roster capacity");
        envelope.verify(creator.device, OFFER_DOMAIN, group::MAX_CONTROL)?;
        let mut members = std::collections::BTreeSet::new();
        let mut authorities = std::collections::BTreeSet::new();
        for proof in offer.roster.iter() {
            let leaf = &proof.leaf().data;
            ensure!(leaf.id != offer.entrant && members.insert(leaf.id) && authorities.insert(leaf.peer.account),
                "Scoped room invitation leaf collision");
            proof.verify(kind, id, creator)?;
        }
        ensure!(offer.roster.iter().any(|proof| proof.leaf().data.peer == creator), "Scoped room invitation creator leaf");
        Ok(kind)
    }

    pub(super) fn reference(offer: &group::Signed<Self>) -> Result<group::Id> {
        Ok(group::digest(OFFER_DOMAIN, &group::encode(offer, group::MAX_CONTROL)?))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Candidate {
    pub offer: group::Id,
    pub proof: scoped::ScopedLeafProof,
    pub package: group::Limited<u8, {group::MAX_CONTROL}>,
    pub route: group::Signed<scoped::CarrierIntent>,
}

impl Candidate {
    pub(super) fn sign(self, signer: &kilogram_identity::DeviceIdentity) -> Result<group::Signed<Self>> {
        ensure!(self.proof.leaf().data.peer.device == *signer.device_id().as_bytes(), "Scoped candidate signing leaf");
        Ok(group::Signed::new(signer, CANDIDATE_DOMAIN, self, group::MAX_CONTROL)?)
    }

    pub(super) fn verify(
        envelope: &group::Signed<Self>, invitation: &Invitation,
        credentials: [&wire::RootVerifiedCredential; 2], wall: u64,
    ) -> Result<scoped::CarrierIntent> {
        let offer = invitation.header();
        let room = offer.room;
        let creator = offer.creator;
        let kind = invitation.verify(offer.direct, credentials, wall)?;
        let entrant = &envelope.data.proof;
        let leaf = &entrant.leaf().data;
        ensure!(envelope.data.offer == invitation.reference()? && leaf.id == offer.entrant
            && leaf.invitation == offer.id && !envelope.data.package.is_empty(), "Scoped candidate invitation changed");
        entrant.verify(kind, room, creator)?;
        envelope.verify(leaf.peer.device, CANDIDATE_DOMAIN, group::MAX_CONTROL)?;
        let approval = &envelope.data.route;
        let expected = invitation.carrier(entrant, kind, credentials, approval.data.request, approval.data.expires)?;
        ensure!(expected == approval.data && wall < expected.expires
            && Some(expected.expires) == offer.expires.checked_add(group::DELIVERY_TTL),
            "Scoped candidate carrier changed");
        scoped::CarrierBinding::verify_signer(approval, entrant, kind, room, creator)?;
        Ok(expected)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    direct_slot: db::contacts::ContextRef,
    leaf: group::Id,
    approval: scoped::CarrierBinding,
    finalized: Option<InstalledInvitation>,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct InstalledInvitation {
    pub offer: group::Id,
    pub parent: group::Head,
    pub head: group::Head,
}

#[derive(Serialize, Deserialize)]
struct RetiredRoute {
    route: Route,
    proof: MemberProof,
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalKeys {
    signing: [u8; 32],
    nonce: [u8; 32],
}

impl LocalKeys {
    pub(super) fn new(signing: &kilogram_identity::DeviceIdentity, nonce: &kilogram_identity::ScopedAuthorityNonce) -> Self {
        Self { signing: signing.secret_bytes(), nonce: *nonce.protected_bytes() }
    }

    pub(super) fn signer(&self) -> kilogram_identity::DeviceIdentity {
        kilogram_identity::DeviceIdentity::from_secret_bytes(self.signing)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RoomIdentity {
    version: u8,
    local: MemberProof,
    keys: LocalKeys,
    proofs: group::Limited<MemberProof, {group::MEMBERS}>,
    routes: group::Limited<Route, {group::MEMBERS - 1}>,
    retired: group::Limited<RetiredRoute, {group::MEMBERS - 1}>,
    control: Option<PendingControl>,
    bind: Option<PendingBind>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingControl {
    pub contact: db::contacts::ContextRef,
    pub offer: Invitation,
    pub candidate: Option<group::Signed<Candidate>>,
    pub staged: Control,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingBind {
    pub contact: db::contacts::ContextRef,
    pub member: group::Id,
    pub target: group::Id,
    pub offer: group::Signed<scoped::CarrierIntent>,
    pub expires: u64,
    pub phase: BindPhase,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum BindPhase {
    Offered,
    Received,
    Accepted(scoped::CarrierBinding),
    Installed,
}

impl PendingBind {
    pub(super) fn outgoing(&self) -> Option<Control> {
        Some(match &self.phase {
            BindPhase::Offered => Control::BindOffer { member: self.member, target: self.target, signed: self.offer.clone() },
            BindPhase::Received => return None,
            BindPhase::Accepted(binding) => Control::BindAccepted {
                member: self.member, target: self.target, binding: binding.clone(),
            },
            BindPhase::Installed => Control::BindInstalled { request: self.offer.data.request },
        })
    }
}

impl RoomIdentity {
    pub(super) fn singleton(local: scoped::ScopedLeafProof, keys: LocalKeys) -> Result<Self> {
        ensure!(local.leaf().data.peer.device == *keys.signer().device_id().as_bytes(), "Scoped room local signing identity");
        Self::new(MemberProof::Ordinary(local), keys, VERSION)
    }

    pub(super) fn from_converted(local: scoped::ScopedLeafProof, keys: LocalKeys,
        members: Vec<scoped::ScopedLeafProof>) -> Result<Self> {
        let mut result = Self::new(MemberProof::Ordinary(local.clone()), keys, RECOVERED_VERSION)?;
        for member in members.into_iter().filter(|row| row != &local) { result.add_proof(member)?; }
        Ok(result)
    }

    fn new(local: MemberProof, keys: LocalKeys, version: u8) -> Result<Self> {
        ensure!(local.leaf().data.peer.device == *keys.signer().device_id().as_bytes(), "Scoped room local signing identity");
        Ok(Self { version, local: local.clone(), keys, proofs: group::Limited::new(vec![local])?,
            routes: Default::default(), retired: Default::default(), control: None, bind: None })
    }

    pub(super) fn local(&self) -> &group::Signed<group::Leaf> { self.local.leaf() }

    pub(super) fn proofs(&self) -> Result<group::Limited<scoped::ScopedLeafProof, {group::MEMBERS}>> {
        let values = self.proofs.iter().map(|proof| proof.as_ordinary().map(Clone::clone)).collect::<Result<Vec<_>>>()?;
        Ok(group::Limited::new(values)?)
    }

    pub(super) fn has_recovery_proofs(&self) -> bool { self.version == RECOVERED_VERSION }

    pub(super) fn check_record(&self, record: &db::groups::Record) -> Result<()> {
        self.local.check_record(record)?;
        for value in self.proofs.iter() { value.check_record(record)?; }
        Ok(())
    }

    pub(super) fn install_recovered_creator(
        &mut self,
        record: &db::groups::Record,
        proof: recovered_identity::ConfirmedMember,
    ) -> Result<()> {
        let member = MemberProof::Confirmed(Box::new(proof));
        member.check_record(record)?;
        ensure!(record.roster.contains(member.leaf()) && record.creator() == member.leaf().data.peer
            && member.leaf().data.id != self.local.leaf().data.id,
            "Сохранённый новый создатель изменился");
        self.retire_members(&record.roster);
        self.control = None;
        self.bind = None;
        self.add_member(member)?;
        self.version = RECOVERED_VERSION;
        self.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)
    }

    pub(super) fn recovered_creator(
        record: &db::groups::Record,
        proof: recovered_identity::ConfirmedMember,
        keys: LocalKeys,
        opening: &group::Signed<kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin>,
    ) -> Result<Self> {
        let mut state = Self::new(MemberProof::Confirmed(Box::new(proof)), keys, RECOVERED_VERSION)?;
        ensure!(record.local.as_ref() == Some(state.local()) && record.creator() == state.local().data.peer,
            "Назначение нового создателя изменилось");
        state.add_policy_survivors(record, opening)?;
        state.check_record(record)?;
        state.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)?;
        Ok(state)
    }

    pub(super) fn resumed_reader(
        record: &db::groups::Record, reader: ResumedMember, keys: LocalKeys, publisher: ConfirmedMember,
        opening: &group::Signed<kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin>,
        other: Vec<scoped::ScopedLeafProof>,
    ) -> Result<Self> {
        let mut identity = Self::new(MemberProof::Resumed(Box::new(reader)), keys, RECOVERED_VERSION)?;
        ensure!(record.local.as_ref() == Some(identity.local()) && record.creator() != identity.local().data.peer,
            "Назначение вернувшегося читателя изменилось");
        identity.add_member(MemberProof::Confirmed(Box::new(publisher)))?;
        let own = identity.local().data.id;
        for leaf in record.roster.iter().filter(|leaf| {
            leaf.data.id != own && leaf.data.peer != record.creator() && opening.data.roster.contains(leaf)
        }) {
            let proof = admitted::AdmittedMember::from_opening(opening, leaf)?;
            identity.add_member(MemberProof::Admitted(Box::new(proof)))?;
        }
        for proof in other { identity.add_proof(proof)?; }
        identity.check_record(record)?;
        identity.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)?;
        Ok(identity)
    }

    pub(super) fn install_resumed_reader(&mut self, record: &db::groups::Record, proof: ResumedMember) -> Result<()> {
        let member = MemberProof::Resumed(Box::new(proof));
        member.check_record(record)?;
        ensure!(record.roster.contains(member.leaf()) && record.creator() != member.leaf().data.peer
            && record.local.as_ref() == Some(self.local()), "Участие читателя изменилось");
        self.retire_members(&record.roster);
        self.control = None;
        self.bind = None;
        self.add_member(member)?;
        self.version = RECOVERED_VERSION;
        self.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)
    }

    pub(super) fn returned_member(
        record: &db::groups::Record, returned: ReturnedMember, keys: LocalKeys,
        opening: &group::Signed<kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin>,
    ) -> Result<Self> {
        let mut identity = Self::new(MemberProof::Returned(Box::new(returned)), keys, RECOVERED_VERSION)?;
        ensure!(record.local.as_ref() == Some(identity.local()) && record.creator() != identity.local().data.peer);
        identity.add_policy_survivors(record, opening)?;
        identity.check_record(record)?;
        identity.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)?;
        Ok(identity)
    }

    fn add_policy_survivors(&mut self, record: &db::groups::Record,
        opening: &group::Signed<kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin>,
    ) -> Result<()> {
        let own = self.local().data.id;
        for leaf in record.roster.iter().filter(|leaf| leaf.data.id != own) {
            let member = admitted::AdmittedMember::from_opening(opening, leaf)?;
            self.add_member(MemberProof::Admitted(Box::new(member)))?;
        }
        Ok(())
    }

    pub(super) fn install_returned_member(&mut self, record: &db::groups::Record, returned: ReturnedMember) -> Result<()> {
        let value = MemberProof::Returned(Box::new(returned));
        value.check_record(record)?;
        ensure!(record.roster.contains(value.leaf()) && record.creator() != value.leaf().data.peer
            && record.local.as_ref() == Some(self.local()), "Участие в комнате изменилось");
        self.retire_members(&record.roster);
        self.control = None;
        self.bind = None;
        self.add_member(value)?;
        self.version = RECOVERED_VERSION;
        self.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)
    }

    pub(super) fn pending(&self) -> Option<&PendingControl> { self.control.as_ref() }

    pub(super) fn set_pending(&mut self, pending: Option<PendingControl>) {
        if pending.as_ref().is_some_and(|entry| matches!(entry.offer, Invitation::Anchored(_))) {
            self.version = RECOVERED_VERSION;
        }
        self.control = pending;
    }

    pub(super) fn add_invited_members(&mut self, invitation: &Invitation) -> Result<()> {
        match invitation {
            Invitation::Original(invite) => {
                for proof in invite.data.roster.iter() { self.add_proof(proof.clone())?; }
            }
            Invitation::Anchored(invite) => {
                for leaf in invite.data.origin.data.roster.iter() {
                    let proof = admitted::AdmittedMember::from_opening(&invite.data.origin, leaf)?;
                    self.add_member(MemberProof::Admitted(Box::new(proof)))?;
                }
                self.version = RECOVERED_VERSION;
            }
        }
        Ok(())
    }

    pub(super) fn current_invitation_origin(
        &self, record: &db::groups::Record,
    ) -> Result<kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin> {
        self.check_record(record)?;
        let kind = record.kind()?;
        let creator = record.creator();
        self.verify_roster(kind, record.id(), creator, &record.roster)?;
        let grants = record.roster.iter().map(|leaf| {
            let proof = self.proof(leaf.data.id)?;
            ensure!(proof.leaf() == leaf);
            Ok(group::Limited::new(proof.verify(kind, record.id(), creator)?.encode()?)?)
        }).collect::<Result<Vec<_>>>()?;
        Ok(kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin {
            room: record.id(), genesis_digest: record.genesis_digest()?, kind: kind.into(),
            title: record.title().to_owned(), head: record.head, creator, roster: record.roster.clone(),
            grants: group::Limited::new(grants)?,
        })
    }

    pub(super) fn pending_bind(&self) -> Option<&PendingBind> { self.bind.as_ref() }

    pub(super) fn set_bind(&mut self, bind: Option<PendingBind>) { self.bind = bind; }

    pub(super) fn ordinary_surviving_proof(&self, leaf: group::Id) -> Result<&scoped::ScopedLeafProof> {
        self.proof(leaf)?.as_ordinary()
    }

    pub(super) fn proof(&self, leaf: group::Id) -> Result<&MemberProof> {
        self.proofs.iter().find(|proof| proof.leaf().data.id == leaf).context("Участник больше не входит в состав комнаты")
    }

    pub(super) fn add_proof(&mut self, proof: scoped::ScopedLeafProof) -> Result<()> {
        self.add_member(MemberProof::Ordinary(proof))
    }

    fn add_member(&mut self, proof: MemberProof) -> Result<()> {
        ensure!(self.proofs.iter().all(|known| known.leaf().data.id != proof.leaf().data.id
            && known.leaf().data.peer.account != proof.leaf().data.peer.account), "Scoped room leaf already exists");
        self.proofs.push(proof)?;
        Ok(())
    }

    pub(super) fn install_carrier(&mut self, direct_slot: db::contacts::ContextRef, member: group::Id,
        approval: scoped::CarrierBinding,
    ) -> Result<()> {
        ensure!(self.proofs.iter().any(|proof| proof.leaf().data.id == member) && member != self.local().data.id,
            "Scoped carrier peer is absent");
        ensure!(!self.routes.iter().any(|route| route.leaf == member || route.direct_slot == direct_slot),
            "Scoped carrier is already installed");
        self.routes.push(Route { direct_slot, leaf: member, approval, finalized: None })?;
        Ok(())
    }

    pub(super) fn finalizes(&self, contact: db::contacts::ContextRef, value: InstalledInvitation) -> bool {
        self.routes.iter().any(|route| route.direct_slot == contact && route.finalized == Some(value))
    }

    pub(super) fn has_binding(&self, contact: db::contacts::ContextRef, request: [u8; 16], head: group::Head, wall: u64) -> bool {
        self.routes.iter().any(|route| {
            let intent = route.approval.intent();
            route.direct_slot == contact && intent.request == request && intent.head == head && wall < intent.expires
        })
    }

    pub(super) fn finish_invitation(&mut self, contact: db::contacts::ContextRef, value: InstalledInvitation) -> Result<()> {
        let route = self.routes.iter_mut().find(|route| route.direct_slot == contact)
            .context("Confirmed invitation route disappeared")?;
        ensure!(route.finalized.is_none_or(|old| old == value), "Conflicting invitation finalization");
        route.finalized = Some(value);
        Ok(())
    }

    pub(super) fn retire_members(&mut self, roster: &group::Roster) {
        self.proofs.retain(|proof| proof.leaf().data.id == self.local.leaf().data.id || roster.contains(proof.leaf()));
        self.routes.retain(|route| roster.iter().any(|leaf| leaf.data.id == route.leaf));
        if self.bind.as_ref().is_some_and(|bind| ![bind.member, bind.target].iter()
            .all(|id| roster.iter().any(|leaf| leaf.data.id == *id)))
        {
            self.bind = None;
        }
    }

    pub(super) fn replace_carrier(&mut self, direct: db::contacts::ContextRef, member: group::Id,
        binding: scoped::CarrierBinding) -> Result<()>
    {
        self.routes.retain(|route| route.leaf != member);
        self.install_carrier(direct, member, binding)
    }

    pub(super) fn retain_removal_route(&mut self, record: &db::groups::Record, member: group::Id, wall: u64) -> Result<()> {
        self.retired.retain(|entry| wall < entry.route.approval.intent().expires
            && record.debts.iter().any(|debt| debt.membership && debt.target == entry.proof.leaf().data.peer && wall < debt.expires));
        if let Some(route) = self.routes.iter().find(|route| route.leaf == member)
            && let Some(proof) = self.proofs.iter().find(|proof| proof.leaf().data.id == member)
        {
            self.retired.push(RetiredRoute { route: route.clone(), proof: proof.clone() })?;
        }
        Ok(())
    }

    pub(super) fn removal_targets(&self, direct: db::contacts::ContextRef) -> impl Iterator<Item = group::Peer> + '_ {
        self.retired.iter().filter(move |entry| entry.route.direct_slot == direct)
            .map(|entry| entry.proof.leaf().data.peer)
    }

    pub(super) fn has_removal_routes(&self) -> bool { !self.retired.is_empty() }

    pub(super) fn apply_transition(&mut self, kind: Kind, creator: group::Peer, next: &group::Transition) -> Result<()> {
        self.verify_roster(kind, next.group, creator, &next.previous_roster)?;
        if let group::Change::ScopedAdd { proof, .. } = &next.change {
            self.add_proof(proof.as_ref().clone())?;
        }
        self.retire_members(&next.roster);
        if let group::Change::RecoveredMember { proof } = &next.change {
            self.add_member(MemberProof::Returned(Box::new(ReturnedMember::from_transition(proof))))?;
            self.version = RECOVERED_VERSION;
        }
        self.verify_roster(kind, next.group, creator, &next.roster)
    }

    pub(super) fn carrier(&self, device: group::Id) -> Option<(db::contacts::ContextRef, u64)> {
        let leaf = self.proofs.iter().find(|proof| proof.leaf().data.peer.device == device)?.leaf().data.id;
        self.routes.iter().find(|route| route.leaf == leaf).map(|route| (route.direct_slot, route.approval.intent().expires))
    }

    pub(super) fn carries(&self, direct: db::contacts::ContextRef) -> bool {
        self.routes.iter().any(|route| route.direct_slot == direct)
    }

    pub(super) fn signer(&self) -> Result<kilogram_identity::DeviceIdentity> {
        let signer = self.keys.signer();
        ensure!(matches!(self.version, VERSION | RECOVERED_VERSION) && self.local().data.peer.device == *signer.device_id().as_bytes(), "Scoped room signing identity changed");
        Ok(signer)
    }

    pub(super) fn recovery_descriptor(&self, record: &db::groups::Record) -> Result<kilogram_state::ScopedRecoveryDescriptor> {
        let kind = record.kind()?;
        let creator = record.creator();
        let room = record.id();
        let local = self.local.verify(kind, room, creator)?.floor();
        let mut peers = Vec::new();
        for proof in self.proofs.iter().filter(|proof| proof.leaf() != self.local()) {
            let floor = proof.verify(kind, room, creator)?.floor();
            peers.push(kilogram_state::ScopedRecoveryPeerPin {
                scope: floor.scope, authority: *floor.authority.as_bytes(),
                revision: floor.revision, digest: floor.digest,
            });
        }
        Ok(kilogram_state::ScopedRecoveryDescriptor {
            scope: local.scope, authority: *local.authority.as_bytes(),
            device_revision: local.revision, inactive: record.phase != db::groups::Phase::Active,
            derivation_nonce: self.keys.nonce, peers, wire: None, transition: None,
        })
    }

    pub(super) fn verify_roster(&self, kind: Kind, id: group::Id, creator: group::Peer, roster: &group::Roster) -> Result<()> {
        let local = self.local.verify(kind, id, creator)?;
        ensure!(local.active_credential()?.0.device_id() == self.signer()?.device_id(), "Scoped local room credential");
        ensure!(self.proofs.len() == roster.len(), "Room grant cardinality");
        let mut member_ids = std::collections::BTreeSet::new();
        for proof in self.proofs.iter() {
            let leaf = proof.leaf();
            ensure!(member_ids.insert(leaf.data.id) && roster.contains(leaf), "Unapproved room leaf");
            proof.verify(kind, id, creator)?;
        }
        Ok(())
    }

    pub(super) fn carry(
        &self,
        record: &db::groups::Record,
        direct: db::contacts::ContextRef,
        credentials: [&wire::RootVerifiedCredential; 2],
        wall: u64,
    ) -> Result<group::Peer> {
        let kind = record.kind()?;
        let creator = record.creator();
        self.verify_roster(kind, record.id(), creator, &record.roster)?;
        let own = self.local();
        ensure!(record.local.as_ref() == Some(own), "Local signed leaf changed");
        let route = self.routes.iter().find(|route| route.direct_slot == direct).context("Carrier binding has not been confirmed")?;
        let other = self.proofs.iter().find(|proof| proof.leaf().data.id == route.leaf).context("Carrier peer left the roster")?;
        self.check_route(record, direct, credentials, wall, route, other)
    }

    pub(super) fn carry_removal(
        &self, record: &db::groups::Record, direct: db::contacts::ContextRef,
        credentials: [&wire::RootVerifiedCredential; 2], wall: u64, target: group::Peer,
    ) -> Result<group::Peer> {
        ensure!(self.local().data.peer == record.creator() && record.local.as_ref() == Some(self.local())
            && !record.roster.iter().any(|leaf| leaf.data.peer == target), "Removal carrier is limited to a retired leaf");
        self.verify_roster(record.kind()?, record.id(), record.creator(), &record.roster)?;
        let entry = self.retired.iter().find(|entry| entry.route.direct_slot == direct && entry.proof.leaf().data.peer == target)
            .context("No removal carrier for this retired leaf")?;
        self.check_route(record, direct, credentials, wall, &entry.route, &entry.proof)
    }

    fn check_route(
        &self, record: &db::groups::Record, direct: db::contacts::ContextRef,
        credentials: [&wire::RootVerifiedCredential; 2], wall: u64,
        route: &Route, other: &MemberProof,
    ) -> Result<group::Peer> {
        let kind = record.kind()?;
        let creator = record.creator();
        let own = self.local();
        let peer = other.leaf().data.peer;
        ensure!(kind == Kind::Group || own.data.peer == creator || peer == creator, "Channel carrier is not a publisher/subscriber pair");
        let intent = route.approval.intent();
        ensure!(intent.room == record.id() && Kind::from(intent.kind) == kind
            && intent.direct_context == direct.context && wall < intent.expires,
            "Room carrier context or permission changed");
        let known_certificates = credentials.map(wire::RootVerifiedCredential::reference);
        ensure!(intent.direct_credentials == known_certificates, "Room carrier device generation changed");
        let local = self.local.carrier_leaf(kind, record.id(), creator)?;
        let admitted_peer = other.carrier_leaf(kind, record.id(), creator)?;
        let aligned = |leaves| scoped::CarrierIntent::capture_admitted(record.id(), kind, creator, intent.head, leaves,
            direct.context, credentials, intent.request, intent.expires).is_ok_and(|captured| captured == *intent);
        let ordered = if aligned([&local, &admitted_peer]) {
            [&local, &admitted_peer]
        } else {
            [&admitted_peer, &local]
        };
        ensure!(aligned(ordered), "Room carrier bound to a different incarnation");
        route.approval.check_admitted(ordered, creator, wall)?;
        verify_ancestor(record, intent.head)?;
        Ok(peer)
    }
}

pub(super) fn verify_ancestor(record: &db::groups::Record, captured: group::Head) -> Result<()> {
        let mut expected = record.closure.as_ref().map_or(record.head, |closure| closure.data.parent);
    // A replacement is an independent checked transition in the same room.
    // Normal membership history and replacement history share the epoch order.
    while expected != captured {
        let Some(parent) = record.creator_history.transition_to(expected).map(|row| row.parent)
            .or_else(|| record.transitions.iter().rev().find(|(_, child, _)| *child == expected).map(|row| row.0))
        else { break; };
        ensure!(parent.epoch < expected.epoch, "Room carrier transition is not ordered");
        expected = parent;
    }
        ensure!(expected == captured, "Room carrier head proof is unavailable");
        Ok(())
}

// The scoped room snapshot has a separate header after the creator proof
// changes. The preceding bytes remain canonical for every ordinary room.

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRetiredRoute {
    route: Route,
    proof: scoped::ScopedLeafProof,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyIdentity {
    version: u8,
    local: scoped::ScopedLeafProof,
    keys: LocalKeys,
    proofs: group::Limited<scoped::ScopedLeafProof, { group::MEMBERS }>,
    routes: group::Limited<Route, { group::MEMBERS - 1 }>,
    retired: group::Limited<LegacyRetiredRoute, { group::MEMBERS - 1 }>,
    control: Option<LegacyPendingControl>,
    bind: Option<PendingBind>,
}

impl LegacyIdentity {
    fn current(self) -> Result<RoomIdentity> {
        ensure!(
            self.version == VERSION,
            "Версия удостоверений комнаты изменилась"
        );
        let proofs = self
            .proofs
            .into_vec()
            .into_iter()
            .map(MemberProof::Ordinary)
            .collect();
        let retired = self
            .retired
            .into_vec()
            .into_iter()
            .map(|value| RetiredRoute {
                route: value.route,
                proof: MemberProof::Ordinary(value.proof),
            })
            .collect();
        Ok(RoomIdentity {
            version: self.version,
            local: MemberProof::Ordinary(self.local),
            keys: self.keys,
            proofs: group::Limited::new(proofs)?,
            routes: self.routes,
            retired: group::Limited::new(retired)?,
            control: self.control.map(LegacyPendingControl::current),
            bind: self.bind,
        })
    }
}

#[derive(Serialize)]
struct LegacyRetiredRef<'a> {
    route: &'a Route,
    proof: &'a scoped::ScopedLeafProof,
}

#[derive(Serialize, Deserialize)]
struct LegacyPendingControl {
    contact: db::contacts::ContextRef,
    offer: group::Signed<Offer>,
    candidate: Option<group::Signed<Candidate>>,
    staged: Control,
}

impl LegacyPendingControl {
    fn current(self) -> PendingControl {
        PendingControl { contact: self.contact, offer: Invitation::Original(self.offer),
            candidate: self.candidate, staged: self.staged }
    }
}

#[derive(Serialize)]
struct LegacyPendingControlRef<'a> {
    contact: &'a db::contacts::ContextRef,
    offer: &'a group::Signed<Offer>,
    candidate: &'a Option<group::Signed<Candidate>>,
    staged: &'a Control,
}

#[derive(Serialize)]
struct LegacyIdentityRef<'a> {
    version: u8,
    local: &'a scoped::ScopedLeafProof,
    keys: &'a LocalKeys,
    proofs: Vec<&'a scoped::ScopedLeafProof>,
    routes: &'a group::Limited<Route, { group::MEMBERS - 1 }>,
    retired: Vec<LegacyRetiredRef<'a>>,
    control: Option<LegacyPendingControlRef<'a>>,
    bind: &'a Option<PendingBind>,
}

impl RoomIdentity {
    fn legacy(&self) -> Result<LegacyIdentityRef<'_>> {
        Ok(LegacyIdentityRef {
            version: self.version,
            local: self.local.as_ordinary()?,
            keys: &self.keys,
            proofs: self
                .proofs
                .iter()
                .map(MemberProof::as_ordinary)
                .collect::<Result<_>>()?,
            routes: &self.routes,
            retired: self
                .retired
                .iter()
                .map(|old| {
                    Ok(LegacyRetiredRef {
                        route: &old.route,
                        proof: old.proof.as_ordinary()?,
                    })
                })
                .collect::<Result<_>>()?,
            control: self.control.as_ref().map(|pending| {
                let Invitation::Original(offer) = &pending.offer else {
                    anyhow::bail!("Устаревший формат не поддерживает приглашение от текущего состава");
                };
                Ok(LegacyPendingControlRef { contact: &pending.contact, offer, candidate: &pending.candidate, staged: &pending.staged })
            }).transpose()?,
            bind: &self.bind,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct LegacyScopedSnapshot {
    identity: LegacyIdentity,
    mls: Vec<u8>,
}

pub(super) const PREFIX: &[u8] = b"KILOGRAM-SCOPE-MLS/1\0";
pub(super) const TERMINAL_PREFIX: &[u8] = group::scoped::TERMINAL_IDENTITY_PREFIX;
const RECOVERED_TERMINAL_PREFIX: &[u8] = group::scoped::RECOVERED_TERMINAL_IDENTITY_PREFIX;

pub(super) fn terminal(raw: &[u8]) -> Result<Option<RoomIdentity>> {
    let state: RoomIdentity = if let Some(payload) = raw.strip_prefix(TERMINAL_PREFIX) {
        group::decode::<LegacyIdentity>(payload, group::SNAPSHOT_LIMIT)?.current()?
    } else if let Some(payload) = raw.strip_prefix(RECOVERED_TERMINAL_PREFIX) {
        let state: RoomIdentity = group::decode(payload, group::SNAPSHOT_LIMIT)?;
        ensure!(
            state.version == RECOVERED_VERSION,
            "Версия закрытой комнаты изменилась"
        );
        state
    } else {
        return Ok(None);
    };
    ensure!(
        state.pending().is_none(),
        "Terminal room has an active invitation"
    );
    state.signer()?;
    Ok(Some(state))
}

fn prefix_snapshot<T: Serialize>(prefix: &[u8], value: &T) -> Result<Zeroizing<Vec<u8>>> {
    let raw = Zeroizing::new(group::encode(value, group::SNAPSHOT_LIMIT - prefix.len())?);
    let mut snapshot = Zeroizing::new(Vec::with_capacity(prefix.len() + raw.len()));
    snapshot.extend_from_slice(prefix);
    snapshot.extend_from_slice(&raw);
    Ok(snapshot)
}

pub(super) fn store_terminal(mut identity: RoomIdentity) -> Result<Vec<u8>> {
    identity.set_pending(None);
    identity.set_bind(None);
    let encoded = if identity.version == VERSION {
        prefix_snapshot(TERMINAL_PREFIX, &identity.legacy()?)?
    } else {
        prefix_snapshot(RECOVERED_TERMINAL_PREFIX, &identity)?
    };
    Ok(encoded.to_vec())
}

pub(super) fn split(raw: &[u8]) -> Result<Option<(RoomIdentity, Zeroizing<Vec<u8>>)>> {
    let (identity, mls) = if let Some(payload) = raw.strip_prefix(PREFIX) {
        let value: LegacyScopedSnapshot = group::decode(payload, group::SNAPSHOT_LIMIT)?;
        (value.identity.current()?, value.mls)
    } else if let Some(value) = scoped::borrowed_recovered_snapshot(raw)? {
        let identity: RoomIdentity = group::decode(value.identity, group::SNAPSHOT_LIMIT)?;
        ensure!(
            identity.version == RECOVERED_VERSION,
            "Версия восстановленной комнаты изменилась"
        );
        (identity, value.mls.to_vec())
    } else {
        return Ok(None);
    };
    identity.signer()?;
    Ok(Some((identity, Zeroizing::new(mls))))
}

pub(super) fn combine(identity: &RoomIdentity, mls: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    #[derive(Serialize)]
    struct Borrowed<'a, T> {
        identity: T,
        mls: &'a [u8],
    }
    if identity.version == VERSION {
        prefix_snapshot(
            PREFIX,
            &Borrowed {
                identity: identity.legacy()?,
                mls,
            },
        )
    } else {
        let raw = Zeroizing::new(group::encode(identity, group::SNAPSHOT_LIMIT)?);
        Ok(scoped::recovered_snapshot(scoped::RecoveredSnapshot {
            identity: &raw,
            mls,
        })?)
    }
}

#[cfg(test)]
mod recovery_codec_tests {
    use super::*;
    use kilogram_identity::{
        AccountRootState, DeviceCapability, DeviceEncryptionIdentity, DeviceIdentity,
        ScopedAuthorityNonce, ScopedIdentityScope, ScopedPurpose,
    };

    #[test]
    fn ordinary_scoped_room_snapshot_uses_the_previous_exact_encoding() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let root = AccountRootState::create(&parent.path().join("root"))?;
        let authority = DeviceIdentity::generate()?;
        let cert = root.issue_device_certificate(
            authority.device_id(),
            DeviceEncryptionIdentity::generate()?.public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        let local = DeviceIdentity::generate()?;
        let nonce = ScopedAuthorityNonce::generate()?;
        let room = [103; 32];
        let member = [104; 32];
        let scope = ScopedIdentityScope {
            purpose: ScopedPurpose::Group,
            id: room,
            incarnation: member,
        };
        let grant = root.prepare_scoped_grant(
            &cert,
            scope,
            &nonce,
            1,
            Some((
                local.device_id(),
                DeviceEncryptionIdentity::generate()?.public_key(),
            )),
        )?;
        let peer = scoped::peer(&grant)?;
        let leaf = group::Signed::new(
            &local,
            group::LEAF,
            group::Leaf {
                group: room,
                id: member,
                peer,
                invitation: [0; 32],
                signature_key: [105; 32],
            },
            1024,
        )?;
        let proof = scoped::ScopedLeafProof::from_grant(Kind::Group, peer, leaf, &grant)?;
        let legacy = LegacyIdentity {
            version: VERSION,
            local: proof.clone(),
            keys: LocalKeys::new(&local, &nonce),
            proofs: group::Limited::new(vec![proof.clone()])?,
            routes: Default::default(),
            retired: Default::default(),
            control: None,
            bind: None,
        };
        let terminal_before = prefix_snapshot(TERMINAL_PREFIX, &legacy)?;
        let mls = vec![1, 2, 3];
        let before = prefix_snapshot(
            PREFIX,
            &LegacyScopedSnapshot {
                identity: legacy,
                mls: mls.clone(),
            },
        )?;
        let current = RoomIdentity::singleton(proof, LocalKeys::new(&local, &nonce))?;
        assert_eq!(&*combine(&current, &mls)?, &*before);
        assert_eq!(store_terminal(current)?, terminal_before.to_vec());
        let (opened, value) = split(&before)?.context("ordinary scoped snapshot missing")?;
        assert_eq!(value.to_vec(), mls);
        assert_eq!(&*combine(&opened, &value)?, &*before);
        assert!(scoped::borrowed_recovered_snapshot(&before)?.is_none());

        let encoded = scoped::recovered_snapshot(scoped::RecoveredSnapshot {
            identity: &[4, 5],
            mls: &mls,
        })?;
        let split =
            scoped::borrowed_recovered_snapshot(&encoded)?.context("recovered snapshot missing")?;
        assert_eq!(split.identity, &[4, 5]);
        assert_eq!(split.mls, &mls);
        let mut trailing = encoded.to_vec();
        trailing.push(0);
        assert!(scoped::borrowed_recovered_snapshot(&trailing).is_err());
        Ok(())
    }
}
