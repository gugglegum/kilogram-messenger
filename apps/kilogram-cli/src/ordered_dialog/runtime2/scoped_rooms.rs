//! Local member credentials and private carrier authorization sit alongside
//! the existing MLS snapshot. No Direct credential is a room credential.
use super::*;
use kilogram_protocol::groups_v1::{self as group, scoped};
use kilogram_protocol::channels_v1::Kind;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const VERSION: u8 = 1;
const OFFER_DOMAIN: &[u8] = b"scoped-room/v1/offer";
const CANDIDATE_DOMAIN: &[u8] = b"scoped-room/v1/candidate";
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
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Incoming {
    pub contact: db::contacts::ContextRef,
    pub offer: group::Signed<Offer>,
    pub declined: bool,
}

impl Incoming {
    pub(super) fn store(&self) -> Result<Vec<u8>> {
        Ok([INCOMING_PREFIX, group::encode(self, group::MAX_CONTROL)?.as_slice()].concat())
    }

    pub(super) fn load(raw: &[u8]) -> Result<Option<Self>> {
        let Some(payload) = raw.strip_prefix(INCOMING_PREFIX) else { return Ok(None); };
        Ok(Some(group::decode(payload, group::MAX_CONTROL)?))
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
        envelope: &group::Signed<Self>, invitation: &group::Signed<Offer>,
        credentials: [&wire::RootVerifiedCredential; 2], wall: u64,
    ) -> Result<scoped::CarrierIntent> {
        let offer = &invitation.data;
        let room = offer.genesis.data.group;
        let creator = offer.genesis.data.creator;
        let kind = Offer::verify(invitation, offer.direct, credentials, wall)?;
        let entrant = &envelope.data.proof;
        let leaf = &entrant.leaf().data;
        ensure!(envelope.data.offer == Offer::reference(invitation)? && leaf.id == offer.entrant
            && leaf.invitation == offer.id && !envelope.data.package.is_empty(), "Scoped candidate invitation changed");
        entrant.verify(kind, room, creator)?;
        envelope.verify(leaf.peer.device, CANDIDATE_DOMAIN, group::MAX_CONTROL)?;
        let publisher = offer.roster.iter().find(|proof| proof.leaf().data.peer == creator).context("Missing room creator leaf")?;
        let approval = &envelope.data.route;
        let expected = scoped::CarrierIntent::capture(room, kind, creator, offer.head, [publisher, entrant],
            offer.direct, credentials, approval.data.request, approval.data.expires)?;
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
    proof: scoped::ScopedLeafProof,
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
    local: scoped::ScopedLeafProof,
    keys: LocalKeys,
    proofs: group::Limited<scoped::ScopedLeafProof, {group::MEMBERS}>,
    routes: group::Limited<Route, {group::MEMBERS - 1}>,
    retired: group::Limited<RetiredRoute, {group::MEMBERS - 1}>,
    control: Option<PendingControl>,
    bind: Option<PendingBind>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingControl {
    pub contact: db::contacts::ContextRef,
    pub offer: group::Signed<Offer>,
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
        Ok(Self { version: VERSION, local: local.clone(), keys, proofs: group::Limited::new(vec![local])?,
            routes: Default::default(), retired: Default::default(), control: None, bind: None })
    }

    pub(super) fn local(&self) -> &group::Signed<group::Leaf> { self.local.leaf() }

    pub(super) fn proofs(&self) -> group::Limited<scoped::ScopedLeafProof, {group::MEMBERS}> { self.proofs.clone() }

    pub(super) fn pending(&self) -> Option<&PendingControl> { self.control.as_ref() }

    pub(super) fn set_pending(&mut self, pending: Option<PendingControl>) { self.control = pending; }

    pub(super) fn pending_bind(&self) -> Option<&PendingBind> { self.bind.as_ref() }

    pub(super) fn set_bind(&mut self, bind: Option<PendingBind>) { self.bind = bind; }

    pub(super) fn proof(&self, leaf: group::Id) -> Result<&scoped::ScopedLeafProof> {
        self.proofs.iter().find(|proof| proof.leaf().data.id == leaf).context("Участник больше не входит в состав комнаты")
    }

    pub(super) fn add_proof(&mut self, proof: scoped::ScopedLeafProof) -> Result<()> {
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
        ensure!(self.version == VERSION && self.local().data.peer.device == *signer.device_id().as_bytes(), "Scoped room signing identity changed");
        Ok(signer)
    }

    pub(super) fn recovery_descriptor(&self, record: &db::groups::Record) -> Result<kilogram_state::ScopedRecoveryDescriptor> {
        let kind = record.kind()?;
        let creator = record.genesis.data.creator;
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
        let creator = record.genesis.data.creator;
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
        ensure!(self.local().data.peer == record.genesis.data.creator && record.local.as_ref() == Some(self.local())
            && !record.roster.iter().any(|leaf| leaf.data.peer == target), "Removal carrier is limited to a retired leaf");
        self.verify_roster(record.kind()?, record.id(), record.genesis.data.creator, &record.roster)?;
        let entry = self.retired.iter().find(|entry| entry.route.direct_slot == direct && entry.proof.leaf().data.peer == target)
            .context("No removal carrier for this retired leaf")?;
        self.check_route(record, direct, credentials, wall, &entry.route, &entry.proof)
    }

    fn check_route(
        &self, record: &db::groups::Record, direct: db::contacts::ContextRef,
        credentials: [&wire::RootVerifiedCredential; 2], wall: u64,
        route: &Route, other: &scoped::ScopedLeafProof,
    ) -> Result<group::Peer> {
        let kind = record.kind()?;
        let creator = record.genesis.data.creator;
        let own = self.local();
        let peer = other.leaf().data.peer;
        ensure!(kind == Kind::Group || own.data.peer == creator || peer == creator, "Channel carrier is not a publisher/subscriber pair");
        let intent = route.approval.intent();
        ensure!(intent.room == record.id() && Kind::from(intent.kind) == kind
            && intent.direct_context == direct.context && wall < intent.expires,
            "Room carrier context or permission changed");
        let known_certificates = credentials.map(wire::RootVerifiedCredential::reference);
        ensure!(intent.direct_credentials == known_certificates, "Room carrier device generation changed");
        let aligned = |leaves| scoped::CarrierIntent::capture(record.id(), kind, creator, intent.head, leaves,
            direct.context, credentials, intent.request, intent.expires).is_ok_and(|captured| captured == *intent);
        let ordered = if aligned([&self.local, other]) { [&self.local, other] } else { [other, &self.local] };
        ensure!(aligned(ordered), "Room carrier bound to a different incarnation");
        route.approval.check(ordered, creator, wall)?;
        verify_ancestor(record, intent.head)?;
        Ok(peer)
    }
}

pub(super) fn verify_ancestor(record: &db::groups::Record, captured: group::Head) -> Result<()> {
        let mut expected = record.closure.as_ref().map_or(record.head, |closure| closure.data.parent);
        for (parent, child, _) in record.transitions.iter().rev() {
            if expected == captured { break; }
            if *child == expected { expected = *parent; }
        }
        ensure!(expected == captured, "Room carrier head proof is unavailable");
        Ok(())
}

#[derive(Serialize, Deserialize)]
struct ScopedSnapshot {
    identity: RoomIdentity,
    mls: Vec<u8>,
}

pub(super) const PREFIX: &[u8] = b"KILOGRAM-SCOPE-MLS/1\0";
pub(super) const TERMINAL_PREFIX: &[u8] = group::scoped::TERMINAL_IDENTITY_PREFIX;

pub(super) fn terminal(raw: &[u8]) -> Result<Option<RoomIdentity>> {
    let Some(payload) = raw.strip_prefix(TERMINAL_PREFIX) else { return Ok(None); };
    let state: RoomIdentity = group::decode(payload, group::SNAPSHOT_LIMIT)?;
    ensure!(state.pending().is_none(), "Terminal room has an active invitation");
    state.signer()?;
    Ok(Some(state))
}

pub(super) fn store_terminal(mut identity: RoomIdentity) -> Result<Vec<u8>> {
    identity.set_pending(None);
    identity.set_bind(None);
    let raw = Zeroizing::new(group::encode(&identity, group::SNAPSHOT_LIMIT - TERMINAL_PREFIX.len())?);
    Ok([TERMINAL_PREFIX, raw.as_slice()].concat())
}

pub(super) fn split(raw: &[u8]) -> Result<Option<(RoomIdentity, Zeroizing<Vec<u8>>)>> {
    let Some(payload) = raw.strip_prefix(PREFIX) else { return Ok(None); };
    let value: ScopedSnapshot = group::decode(payload, group::SNAPSHOT_LIMIT)?;
    value.identity.signer()?;
    Ok(Some((value.identity, Zeroizing::new(value.mls))))
}

pub(super) fn combine(identity: &RoomIdentity, mls: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    #[derive(Serialize)]
    struct Borrowed<'a> { identity: &'a RoomIdentity, mls: &'a [u8] }
    let raw = Zeroizing::new(group::encode(&Borrowed { identity, mls }, group::SNAPSHOT_LIMIT - PREFIX.len())?);
    let mut snapshot = Zeroizing::new(Vec::with_capacity(PREFIX.len() + raw.len()));
    snapshot.extend_from_slice(PREFIX);
    snapshot.extend_from_slice(&raw);
    Ok(snapshot)
}
