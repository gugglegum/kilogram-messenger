use super::{Error, Head, Id, Leaf, Peer, Result, Signed, digest, encode};
use crate::{channels_v1::Kind, ordered_dialog_v2::RootVerifiedCredential};
use kilogram_identity::{DeviceIdentity, ScopedGrant, ScopedPurpose, VerifiedScopedGrant};
use serde::{Deserialize, Serialize};

const LEAF_PROOF_CAP: usize = 2048;
const CARRIER_CAP: usize = 2048;
const CARRIER_BIND: &[u8] = b"scoped-room-carrier/v1/consent";
pub const TERMINAL_IDENTITY_PREFIX: &[u8] = b"KILOGRAM-SCOPE-ROOM-TERMINAL/1\0";
pub const RECOVERED_TERMINAL_IDENTITY_PREFIX: &[u8] = b"KILOGRAM-SCOPE-ROOM-TERMINAL/2\0";

/// Retained alongside the signed roster leaf. Only the leaf, including its
/// exact grant digest, has to be repeated as the MLS BasicCredential.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedLeafProof {
    leaf: Signed<Leaf>,
    grant: Vec<u8>,
}

impl ScopedLeafProof {
    pub fn from_grant(
        kind: Kind,
        creator: Peer,
        leaf: Signed<Leaf>,
        grant: &VerifiedScopedGrant,
    ) -> Result<Self> {
        let value = Self {
            leaf,
            grant: grant.encode().map_err(|_| Error::Signature)?,
        };
        value.verify(kind, value.leaf.data.group, creator)?;
        encode(&value, LEAF_PROOF_CAP)?;
        Ok(value)
    }

    pub fn verify(&self, kind: Kind, room: Id, creator: Peer) -> Result<VerifiedScopedGrant> {
        encode(self, LEAF_PROOF_CAP)?;
        let grant = ScopedGrant::decode(&self.grant).map_err(|_| Error::Signature)?;
        let floor = grant.floor();
        let leaf = &self.leaf.data;
        if floor.scope.purpose != purpose(kind)
            || floor.scope.id != room
            || leaf.group != room
            || leaf.id != floor.scope.incarnation
            || leaf.peer != peer(&grant)?
            || leaf.signature_key == [0; 32]
        {
            return Err(Error::Binding);
        }
        kind.check_leaf(room, creator, &self.leaf)
            .map_err(|_| Error::Signature)?;
        Ok(grant)
    }

    pub fn leaf(&self) -> &Signed<Leaf> {
        &self.leaf
    }

    pub fn carrier_leaf(&self, kind: Kind, room: Id, creator: Peer) -> Result<CarrierLeaf<'_>> {
        Ok(CarrierLeaf::checked(self.leaf(), self.verify(kind, room, creator)?, kind, creator))
    }
}

/// Proof already admitted for this room, kind and effective creator. The
/// recovery module may construct it only after checking a durable decision.
/// Accepting a new scoped grant alone does not admit a replacement leaf.
pub struct CarrierLeaf<'a> {
    leaf: &'a Signed<Leaf>,
    floor: kilogram_identity::ScopedAuthorityFloor,
    kind: Kind,
    creator: Peer,
}

impl<'a> CarrierLeaf<'a> {
    pub(crate) fn checked(leaf: &'a Signed<Leaf>, grant: VerifiedScopedGrant, kind: Kind, creator: Peer) -> Self {
        Self { leaf, floor: grant.floor(), kind, creator }
    }

    fn matches(&self, kind: Kind, room: Id, creator: Peer) -> bool {
        self.kind == kind && self.leaf.data.group == room && self.creator == creator
    }
}

pub fn peer(grant: &VerifiedScopedGrant) -> Result<Peer> {
    let (active, _) = grant.active_credential().map_err(|_| Error::Signature)?;
    let floor = grant.floor();
    if matches!(floor.scope.purpose, ScopedPurpose::Direct) {
        return Err(Error::Binding);
    }
    Ok(Peer {
        account: *floor.authority.as_bytes(),
        device: *active.device_id().as_bytes(),
        certificate: floor.digest,
    })
}

fn purpose(kind: Kind) -> ScopedPurpose {
    match kind {
        Kind::Group => ScopedPurpose::Group,
        Kind::Channel => ScopedPurpose::Channel,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CarrierIntent {
    pub room: Id,
    pub kind: ScopedRoomKind,
    pub head: Head,
    pub leaves: [Id; 2],
    pub direct_context: Id,
    pub direct_credentials: [Id; 2],
    pub request: [u8; 16],
    pub expires: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ScopedRoomKind {
    Group,
    Channel,
}

impl From<Kind> for ScopedRoomKind {
    fn from(value: Kind) -> Self {
        match value {
            Kind::Group => Self::Group,
            Kind::Channel => Self::Channel,
        }
    }
}

impl From<ScopedRoomKind> for Kind {
    fn from(value: ScopedRoomKind) -> Self {
        match value {
            ScopedRoomKind::Group => Self::Group,
            ScopedRoomKind::Channel => Self::Channel,
        }
    }
}

impl CarrierIntent {
    pub fn capture(
        room: Id,
        kind: Kind,
        creator: Peer,
        head: Head,
        leaves: [&ScopedLeafProof; 2],
        direct_context: Id,
        direct: [&RootVerifiedCredential; 2],
        request: [u8; 16],
        expires: u64,
    ) -> Result<Self> {
        let first = leaves[0].carrier_leaf(kind, room, creator)?;
        let second = leaves[1].carrier_leaf(kind, room, creator)?;
        Self::capture_admitted(room, kind, creator, head, [&first, &second], direct_context, direct, request, expires)
    }

    pub fn capture_admitted(
        room: Id,
        kind: Kind,
        creator: Peer,
        head: Head,
        leaves: [&CarrierLeaf<'_>; 2],
        direct_context: Id,
        direct: [&RootVerifiedCredential; 2],
        request: [u8; 16],
        expires: u64,
    ) -> Result<Self> {
        let first = leaves[0].floor;
        let second = leaves[1].floor;
        if !leaves.iter().all(|leaf| leaf.matches(kind, room, creator))
            || head.id == [0; 32]
            || direct_context == [0; 32]
            || room == [0; 32]
            || request == [0; 16]
            || expires == 0
            || first.authority == second.authority
            || first.scope.incarnation == second.scope.incarnation
            || direct[0].cert_ref() == direct[1].cert_ref()
        {
            return Err(Error::Binding);
        }
        Ok(Self {
            room,
            kind: kind.into(),
            head,
            leaves: [leaf_ref(leaves[0].leaf)?, leaf_ref(leaves[1].leaf)?],
            direct_context,
            direct_credentials: direct.map(RootVerifiedCredential::reference),
            request,
            expires,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CarrierBinding {
    intent: CarrierIntent,
    signatures: [[[u8; 32]; 2]; 2],
}

impl CarrierBinding {
    pub fn sign(intent: &CarrierIntent, device: &DeviceIdentity) -> Result<Signed<CarrierIntent>> {
        Signed::new(device, CARRIER_BIND, intent.clone(), CARRIER_CAP)
    }

    pub fn verify_signer(
        approval: &Signed<CarrierIntent>,
        leaf: &ScopedLeafProof,
        kind: Kind,
        room: Id,
        creator: Peer,
    ) -> Result<()> {
        let leaf = leaf.carrier_leaf(kind, room, creator)?;
        Self::verify_admitted_signer(approval, &leaf, creator)
    }

    pub fn verify_admitted_signer(approval: &Signed<CarrierIntent>, leaf: &CarrierLeaf<'_>, creator: Peer) -> Result<()> {
        if !leaf.matches(approval.data.kind.into(), approval.data.room, creator) {
            return Err(Error::Binding);
        }
        approval.verify(leaf.leaf.data.peer.device, CARRIER_BIND, CARRIER_CAP)
    }

    pub fn verify(
        approvals: [Signed<CarrierIntent>; 2],
        captured: &CarrierIntent,
        leaves: [&ScopedLeafProof; 2],
        creator: Peer,
        now: u64,
    ) -> Result<Self> {
        let kind = captured.kind.into();
        let first = leaves[0].carrier_leaf(kind, captured.room, creator)?;
        let second = leaves[1].carrier_leaf(kind, captured.room, creator)?;
        Self::verify_admitted(approvals, captured, [&first, &second], creator, now)
    }

    pub fn verify_admitted(
        approvals: [Signed<CarrierIntent>; 2],
        captured: &CarrierIntent,
        leaves: [&CarrierLeaf<'_>; 2],
        creator: Peer,
        now: u64,
    ) -> Result<Self> {
        if now >= captured.expires
            || [leaf_ref(leaves[0].leaf)?, leaf_ref(leaves[1].leaf)?] != captured.leaves
        {
            return Err(Error::Binding);
        }
        for (approval, leaf) in approvals.iter().zip(leaves) {
            if &approval.data != captured {
                return Err(Error::Binding);
            }
            Self::verify_admitted_signer(approval, leaf, creator)?;
        }
        Ok(Self { intent: captured.clone(), signatures: approvals.map(|approval| approval.signature) })
    }

    pub fn intent(&self) -> &CarrierIntent {
        &self.intent
    }

    pub fn check(&self, leaves: [&ScopedLeafProof; 2], creator: Peer, wall: u64) -> Result<()> {
        let kind = self.intent.kind.into();
        let first = leaves[0].carrier_leaf(kind, self.intent.room, creator)?;
        let second = leaves[1].carrier_leaf(kind, self.intent.room, creator)?;
        self.check_admitted([&first, &second], creator, wall)
    }

    pub fn check_admitted(&self, leaves: [&CarrierLeaf<'_>; 2], creator: Peer, wall: u64) -> Result<()> {
        let approvals = std::array::from_fn(|index| Signed {
            author: leaves[index].leaf.data.peer.device,
            data: self.intent.clone(),
            signature: self.signatures[index],
        });
        Self::verify_admitted(approvals, self.intent(), leaves, creator, wall).map(|_| ())
    }
}

fn leaf_ref(leaf: &Signed<Leaf>) -> Result<Id> {
    Ok(digest(
        b"scoped-room-carrier/v1/leaf",
        &encode(leaf, LEAF_PROOF_CAP)?,
    ))
}

/// V2 separates the sealed MLS provider bytes from the local role certificate.
/// The Vault's compound writer compares these exact provider bytes with the
/// previous durable holder stage before exposing the new active snapshot.
const RECOVERED_MLS_PREFIX: &[u8] = b"KILOGRAM-SCOPE-MLS/2\0";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveredSnapshot<'a> {
    pub identity: &'a [u8],
    pub mls: &'a [u8],
}

pub fn borrowed_recovered_snapshot(raw: &[u8]) -> Result<Option<RecoveredSnapshot<'_>>> {
    use zeroize::Zeroizing;
    let Some(payload) = raw.strip_prefix(RECOVERED_MLS_PREFIX) else {
        return Ok(None);
    };
    if raw.len() > super::SNAPSHOT_LIMIT {
        return Err(Error::Limit);
    }
    let value: RecoveredSnapshot<'_> =
        postcard::from_bytes(payload).map_err(|_| Error::Encoding)?;
    if value.identity.is_empty() || value.mls.is_empty() {
        return Err(Error::Binding);
    }
    let canonical = Zeroizing::new(encode(
        &value,
        super::SNAPSHOT_LIMIT - RECOVERED_MLS_PREFIX.len(),
    )?);
    if canonical.as_slice() != payload {
        return Err(Error::Encoding);
    }
    Ok(Some(value))
}

pub fn recovered_snapshot(value: RecoveredSnapshot<'_>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    use zeroize::Zeroizing;
    if value.identity.is_empty() || value.mls.is_empty() {
        return Err(Error::Binding);
    }
    let payload = Zeroizing::new(encode(
        &value,
        super::SNAPSHOT_LIMIT - RECOVERED_MLS_PREFIX.len(),
    )?);
    let mut raw = Zeroizing::new(Vec::with_capacity(
        RECOVERED_MLS_PREFIX.len() + payload.len(),
    ));
    raw.extend_from_slice(RECOVERED_MLS_PREFIX);
    raw.extend_from_slice(&payload);
    Ok(raw)
}
