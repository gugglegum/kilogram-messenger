//! An opening suitable for an already authorized scoped recovery packet.
//! The room's Legacy Genesis never appears in this wire union.
use crate::{
    channels_v1::Kind, groups_v1 as group, scoped_room_admission_v2::AdmissionOrigin,
};
use group::{Error, Genesis, Head, Id, Peer, Result, Signed};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ScopedRoomRecoveryOrigin {
    ScopedGenesis(Box<Signed<Genesis>>),
    ScopedAnchor(Box<Signed<AdmissionOrigin>>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedAnchorCheckpoint {
    pub head: Head,
    pub issuer: Peer,
    pub digest: Id,
}

impl ScopedRoomRecoveryOrigin {
    pub fn room(&self) -> Id {
        match self {
            Self::ScopedGenesis(opening) => opening.data.group,
            Self::ScopedAnchor(anchor) => anchor.data.room,
        }
    }

    pub fn original_digest(&self) -> Result<Id> {
        match self {
            Self::ScopedGenesis(opening) =>
                Ok(*blake3::hash(&group::encode(opening, group::MAX_CONTROL)?).as_bytes()),
            Self::ScopedAnchor(anchor) => Ok(anchor.data.genesis_digest),
        }
    }

    pub fn from_anchor(anchor: Signed<AdmissionOrigin>) -> Result<Self> {
        AdmissionOrigin::check_retained(&anchor)?;
        Ok(Self::ScopedAnchor(Box::new(anchor)))
    }

    pub fn checkpoint(&self) -> Result<Option<ScopedAnchorCheckpoint>> {
        match self {
            Self::ScopedGenesis(_) => Ok(None),
            Self::ScopedAnchor(anchor) => Ok(Some(ScopedAnchorCheckpoint {
                head: anchor.data.head,
                issuer: anchor.data.creator,
                digest: group::digest(b"kg/room/legacy-conversion/scoped-anchor/v1",
                    &group::encode(anchor, group::MAX_CONTROL)?),
            })),
        }
    }

    /// The caller obtains the exact anchor issuer/Head from an independently
    /// pinned policy or validated continuation, never from this union.
    pub fn check(
        &self, room: Id, kind: Kind, original: Id, checkpoint: Option<ScopedAnchorCheckpoint>,
    ) -> Result<()> {
        if self.room() != room || self.original_digest()? != original {
            return Err(Error::Binding);
        }
        match self {
            Self::ScopedGenesis(opening) => {
                if checkpoint.is_some() || Kind::genesis_mode(opening)? != (kind, true) {
                    return Err(Error::Binding);
                }
                // Older independently recovered creator proofs may select
                // an issuer after the original creator. The caller verifies
                // that chain and the current issuer separately.
            }
            Self::ScopedAnchor(anchor) => {
                let expected = checkpoint.ok_or(Error::Binding)?;
                AdmissionOrigin::check_retained(anchor)?;
                if Kind::from(anchor.data.kind) != kind || anchor.data.creator != expected.issuer
                    || self.checkpoint()? != Some(expected)
                {
                    return Err(Error::Binding);
                }
            }
        }
        Ok(())
    }
}
