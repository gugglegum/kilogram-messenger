//! Select a serialized identity opening for the current scoped room.
use super::*;
use kilogram_protocol::scoped_room_recovery_origin_v1::ScopedRoomRecoveryOrigin;

impl Record {
    pub fn from_recovery_opening(opening: ScopedRoomRecoveryOrigin, head: group::Head) -> Result<Self> {
        match opening {
            ScopedRoomRecoveryOrigin::ScopedGenesis(row) => Ok(Self::from_opening(*row, head)),
            ScopedRoomRecoveryOrigin::ScopedAnchor(row) => {
                let mut record = Self::from_admission(*row)?;
                record.origin.check(head)?;
                record.head = head;
                Ok(record)
            }
        }
    }

    pub fn scoped_recovery_opening(&self) -> Result<ScopedRoomRecoveryOrigin> {
        if !self.current_scoped()? {
            return Err(Error::PolicyRejected("room has no scoped recovery opening"));
        }
        match &self.origin {
            RoomOrigin::Admitted(anchor) => Ok(ScopedRoomRecoveryOrigin::ScopedAnchor(anchor.clone())),
            RoomOrigin::Original(opening) => {
                if let Some(mode) = &self.creator_history.1 {
                    mode.check(self)?;
                    return Ok(ScopedRoomRecoveryOrigin::ScopedAnchor(Box::new(mode.anchor().clone())));
                }
                Ok(ScopedRoomRecoveryOrigin::ScopedGenesis(Box::new(opening.clone())))
            }
        }
    }
}
