use super::{Error, Head, Id, Leaf, Peer, Result, Signed, digest, encode};
use crate::{channels_v1::Kind, ordered_dialog_v2::RootVerifiedCredential};
use kilogram_identity::{DeviceIdentity, ScopedGrant, ScopedPurpose, VerifiedScopedGrant};
use serde::{Deserialize, Serialize};

const LEAF_PROOF_CAP: usize = 2048;
const CARRIER_CAP: usize = 2048;
const CARRIER_BIND: &[u8] = b"scoped-room-carrier/v1/consent";
pub const TERMINAL_IDENTITY_PREFIX: &[u8] = b"KILOGRAM-SCOPE-ROOM-TERMINAL/1\0";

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
        let first = leaves[0].verify(kind, room, creator)?.floor();
        let second = leaves[1].verify(kind, room, creator)?.floor();
        if head.id == [0; 32]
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
            leaves: [leaf_ref(leaves[0].leaf())?, leaf_ref(leaves[1].leaf())?],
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
        if approval.data.room != room || Kind::from(approval.data.kind) != kind {
            return Err(Error::Binding);
        }
        let grant = leaf.verify(kind, room, creator)?;
        let (device, _) = grant.active_credential().map_err(|_| Error::Signature)?;
        approval.verify(*device.device_id().as_bytes(), CARRIER_BIND, CARRIER_CAP)
    }

    pub fn verify(
        approvals: [Signed<CarrierIntent>; 2],
        captured: &CarrierIntent,
        leaves: [&ScopedLeafProof; 2],
        creator: Peer,
        now: u64,
    ) -> Result<Self> {
        if now >= captured.expires
            || [leaf_ref(leaves[0].leaf())?, leaf_ref(leaves[1].leaf())?] != captured.leaves
        {
            return Err(Error::Binding);
        }
        for (approval, leaf) in approvals.iter().zip(leaves) {
            if &approval.data != captured {
                return Err(Error::Binding);
            }
            Self::verify_signer(approval, leaf, captured.kind.into(), captured.room, creator)?;
        }
        Ok(Self { intent: captured.clone(), signatures: approvals.map(|approval| approval.signature) })
    }

    pub fn intent(&self) -> &CarrierIntent {
        &self.intent
    }

    pub fn check(&self, leaves: [&ScopedLeafProof; 2], creator: Peer, wall: u64) -> Result<()> {
        let approvals = std::array::from_fn(|index| Signed {
            author: leaves[index].leaf().data.peer.device,
            data: self.intent.clone(),
            signature: self.signatures[index],
        });
        Self::verify(approvals, self.intent(), leaves, creator, wall).map(|_| ())
    }
}

fn leaf_ref(leaf: &Signed<Leaf>) -> Result<Id> {
    Ok(digest(
        b"scoped-room-carrier/v1/leaf",
        &encode(leaf, LEAF_PROOF_CAP)?,
    ))
}
