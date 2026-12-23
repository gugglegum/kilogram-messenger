//! Draft protected publication for one staged member return. Only the read
//! half is delivered with the exact Welcome. Reopening retains one direction.
use super::*;
use kilogram_identity::DeviceIdentity;
use kilogram_protocol::recovery_route_v1::{Binding, ReadKey, Use};
use zeroize::Zeroize;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostMemberIssuerDirection {
    reader: ReadKey,
    publisher: Id,
}

impl Drop for LostMemberIssuerDirection {
    fn drop(&mut self) {
        self.publisher.zeroize();
    }
}

impl LostMemberIssuerDirection {
    pub fn from_local(reader: ReadKey, publisher: Zeroizing<Id>) -> Result<Self> {
        if *publisher == [0; 32]
            || reader.record_key() != DeviceIdentity::from_secret_bytes(*publisher).device_id().as_bytes()
        {
            return Err(Error::Conflict);
        }
        Ok(Self { reader, publisher: *publisher })
    }

    pub fn reader(&self) -> &ReadKey {
        &self.reader
    }

    pub(super) fn check(&self, stage: &recovery::LostMemberStagedWelcome) -> Result<()> {
        if self.reader != stage.issuer_readback
            || self.reader.commitment().ok() != Some(stage.issuer_stage.data.readback)
            || self.publisher == [0; 32]
            || self.reader.record_key() != DeviceIdentity::from_secret_bytes(self.publisher).device_id().as_bytes()
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn announcement(
        &self, scope: RecoveryScope, proof: &recovery::LostMemberCommitProof,
    ) -> Result<ActiveRoomRoute> {
        let RecoveryScope::Room { room, leaf, revision } = scope else {
            return Err(Error::OwnerMismatch);
        };
        let checkpoint = &proof.checkpoint.data;
        let stage = &proof.issuer_stage.data;
        if checkpoint.room != room || checkpoint.issuer.leaf != leaf || checkpoint.revision != revision
            || self.reader.commitment().ok() != Some(stage.readback)
            || self.reader.record_key() != DeviceIdentity::from_secret_bytes(self.publisher).device_id().as_bytes()
        {
            return Err(Error::Conflict);
        }
        let generation = revision.checked_add(1).ok_or(Error::Bound("room route generation"))?;
        Ok(ActiveRoomRoute {
            scope,
            binding: Binding { slot: stage.intent, generation, destination: 0 },
            purpose: Use::ReadReturnedMember,
            key: self.reader.clone(),
            publisher: Some(Zeroizing::new(self.publisher)),
            peer: proof.candidate.leaf.leaf().data.id,
        })
    }
}

pub(super) fn lost_member_readback_target(
    scope: RecoveryScope, observed: &recovery::LostMemberStagedWelcome,
) -> Result<ActiveRoomRoute> {
    let RecoveryScope::Room { room, leaf, revision } = scope else {
        return Err(Error::OwnerMismatch);
    };
    let stage = &observed.issuer_stage.data;
    let checkpoint = &observed.checkpoint.data;
    if checkpoint.room != room || checkpoint.old_member.leaf != leaf || checkpoint.revision != revision
        || observed.issuer_readback.commitment().ok() != Some(stage.readback)
    {
        return Err(Error::Conflict);
    }
    let generation = revision.checked_add(1).ok_or(Error::Bound("room route generation"))?;
    Ok(ActiveRoomRoute {
        scope,
        binding: Binding { slot: stage.intent, generation, destination: 0 },
        purpose: Use::ReadReturnedMember,
        key: observed.issuer_readback.clone(),
        publisher: None,
        peer: checkpoint.issuer.leaf,
    })
}

impl LostMemberIssuerDirection {
    pub(super) fn staged_announcement(&self, scope: RecoveryScope, stage: &recovery::LostMemberStagedWelcome)
        -> Result<ActiveRoomRoute>
    {
        self.check(stage)?;
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Err(Error::OwnerMismatch); };
        let body = &stage.checkpoint.data;
        if room != body.room || leaf != body.issuer.leaf || revision != body.revision { return Err(Error::Conflict); }
        Ok(ActiveRoomRoute {
            scope,
            binding: Binding { slot: stage.issuer_stage.data.intent,
                generation: revision.checked_add(1).ok_or(Error::Bound("room route generation"))?,
                destination: 0 },
            purpose: Use::ReadReturnedMember, key: self.reader.clone(),
            publisher: Some(Zeroizing::new(self.publisher)),
            peer: stage.candidate.leaf.leaf().data.id,
        })
    }
}
