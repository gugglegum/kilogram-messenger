//! A protected room can retain its original signed opening or a signed current
//! admission. An admitted member has no attributable history before its anchor.
use super::*;
use kilogram_protocol::{channels_v1::Kind, scoped_room_admission_v2::AdmissionOrigin};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RoomOrigin {
    Original(group::Signed<group::Genesis>),
    Admitted(Box<group::Signed<AdmissionOrigin>>),
}

impl From<kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin> for RoomOrigin {
    fn from(value: kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin) -> Self {
        use kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin;
        match value {
            ScopedRoomRecoveryOrigin::ScopedGenesis(row) => Self::Original(*row),
            ScopedRoomRecoveryOrigin::ScopedAnchor(row) => Self::Admitted(row),
        }
    }
}

impl RoomOrigin {
    pub fn room(&self) -> Id {
        match self { Self::Original(row) => row.data.group, Self::Admitted(row) => row.data.room }
    }

    pub fn display_title(&self) -> &str {
        match self { Self::Original(row) => &row.data.title, Self::Admitted(row) => &row.data.title }
    }

    pub fn kind(&self) -> Result<Kind> {
        match self {
            Self::Original(row) => Kind::from_genesis(row).map_err(|_| Error::Integrity("group genesis")),
            Self::Admitted(row) => Ok(Kind::from(row.data.kind)),
        }
    }

    pub fn first_known_creator(&self) -> group::Peer {
        match self { Self::Original(row) => row.data.creator, Self::Admitted(row) => row.data.creator }
    }

    pub fn genesis_digest(&self) -> Result<Id> {
        match self {
            Self::Original(row) => Ok(*blake3::hash(&postcard::to_allocvec(row)
                .map_err(|_| Error::Integrity("group genesis"))?).as_bytes()),
            Self::Admitted(row) => Ok(row.data.genesis_digest),
        }
    }

    pub fn signed_opening(&self) -> Result<&group::Signed<group::Genesis>> {
        match self {
            Self::Original(row) => Ok(row),
            Self::Admitted(_) => Err(Error::PolicyRejected("room opening predates this admission")),
        }
    }

    pub(super) fn check(&self, head: group::Head) -> Result<()> {
        match self {
            Self::Original(row) => Kind::genesis_mode(row).map(|_| ()).map_err(|_| Error::Integrity("group genesis")),
            Self::Admitted(row) => {
                AdmissionOrigin::check_retained(row).map_err(|_| Error::Integrity("room admission origin"))?;
                if head.epoch < row.data.head.epoch || head.epoch == row.data.head.epoch && head != row.data.head {
                    return Err(Error::Integrity("room admission predecessor"));
                }
                Ok(())
            }
        }
    }

    pub(super) fn scoped_at(&self, head: group::Head) -> Result<bool> {
        match self {
            Self::Original(row) => Kind::genesis_mode(row).map(|(_, scoped)| scoped).map_err(|_| Error::Integrity("group genesis")),
            Self::Admitted(row) => if head.epoch < row.data.head.epoch || head.epoch == row.data.head.epoch && head != row.data.head {
                Err(Error::PolicyRejected("room admission has no earlier history"))
            } else { Ok(true) },
        }
    }
}
