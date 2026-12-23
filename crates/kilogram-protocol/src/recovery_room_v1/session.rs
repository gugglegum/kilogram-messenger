//! A bounded authenticated turn for one room purpose. Its endpoint and
//! challenge fields never become part of the durable decision identity.
use super::*;

const SESSION: &[u8] = b"room-recovery/1/session";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Purpose {
    EstablishRoute,
    PrepareCreator,
    CreatorReadback,
    ReaderReadback,
    ResumeReader,
    CoordinatePolicy,
    CoordinateReaderCut,
    CoordinateCreatorCut,
    ConfirmCreatorRenewal,
    ResumeBroker,
    CoordinateMemberIssuerAddress,
    ReadReturnedMember,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum Side {
    Holder,
    Other,
}

impl Side {
    pub const fn index(self) -> usize {
        if matches!(self, Self::Holder) { 0 } else { 1 }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionBinding {
    pub room: Id,
    pub genesis: Id,
    pub policy: Id,
    pub request: RequestId,
    pub parent: Head,
    pub selected: Id,
    /// Members proposed by the session are checked against the exact policy,
    /// candidate/proof or continuing-reader decision before verification.
    pub leaves: [Id; 2],
    pub purpose: Purpose,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionProof {
    pub selected: SessionBinding,
    pub side: Side,
    pub endpoints: [Id; 2],
    pub challenges: [Id; 2],
    pub exporter: Id,
}

impl SessionProof {
    fn check(&self) -> Result<()> {
        let fields = self.selected;
        if [
            fields.room,
            fields.genesis,
            fields.policy,
            fields.parent.id,
            fields.selected,
            self.exporter,
        ]
        .contains(&[0; 32])
            || fields.request == [0; 16]
            || !distinct(fields.leaves)
            || !distinct(self.endpoints)
            || !distinct(self.challenges)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn sign(
        &self,
        signing: &kilogram_identity::DeviceIdentity,
        admitted: Membership,
    ) -> Result<Signed<Self>> {
        self.check()?;
        if admitted.leaf != self.selected.leaves[self.side.index()]
            || admitted.device != *signing.device_id().as_bytes()
            || admitted.floor.scope.id != self.selected.room
            || admitted.floor.scope.purpose == ScopedPurpose::Direct
        {
            return Err(Error::Binding);
        }
        Signed::new(signing, SESSION, *self, CAP)
    }

    pub fn verify(&self, signed: &Signed<Self>, admitted: Membership) -> Result<()> {
        self.check()?;
        if signed.data != *self
            || admitted.leaf != self.selected.leaves[self.side.index()]
            || admitted.floor.scope.id != self.selected.room
            || admitted.floor.scope.purpose == ScopedPurpose::Direct
        {
            return Err(Error::Binding);
        }
        signed.verify(admitted.device, SESSION, CAP)
    }
}

fn distinct(values: [Id; 2]) -> bool {
    !values.contains(&[0; 32]) && values[0] != values[1]
}
