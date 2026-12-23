//! Pre-loss address introduction for exactly two current members. The room
//! creator can carry it over the existing links. No direction key is inside.
use super::*;
use crate::recovery_route_v1::Address;

const INTRODUCTION: &[u8] = b"room-recovery/1/endpoint-introduction";
const INTRO_WINDOW: u64 = 10 * 60;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Introduction {
    pub request: RequestId,
    pub room: Id,
    pub policy: Id,
    pub head: Head,
    pub member: Id,
    pub counterpart: Id,
    pub endpoint: Id,
    pub address: Address,
    pub issued: u64,
    pub expires: u64,
}

impl VerifiedPolicy {
    fn introduction_member(&self, value: &Introduction, wall: u64) -> Result<&Membership> {
        if value.request == [0; 16]
            || value.room != self.policy.room
            || value.policy != self.digest
            || value.head != self.policy.head
            || value.endpoint == [0; 32]
            || value.member == value.counterpart
            || ![value.member, value.counterpart].contains(&self.holder.leaf)
            || !self.policy.members.iter().any(|entry| entry.leaf == value.counterpart)
            || !(value.issued..value.expires).contains(&wall)
            || value.expires - value.issued > INTRO_WINDOW
        {
            return Err(Error::Binding);
        }
        self.policy.members.iter().find(|entry| entry.leaf == value.member).ok_or(Error::Binding)
    }

    pub fn sign_introduction(
        &self,
        value: Introduction,
        owner: &kilogram_identity::DeviceIdentity,
        wall: u64,
    ) -> Result<Signed<Introduction>> {
        let member = self.introduction_member(&value, wall)?;
        if owner.device_id().as_bytes() != &member.device {
            return Err(Error::Binding);
        }
        Signed::new(owner, INTRODUCTION, value, CAP)
    }

    /// An authenticated hint for opening a room recovery session. Authority
    /// remains bound to the peer's current leaf proof and the TLS exporter in
    /// that new session, and to the caller's independent local route consent.
    pub fn check_introduction(
        &self,
        expected_member: Id,
        expected_counterpart: Id,
        request: RequestId,
        signed: &Signed<Introduction>,
        wall: u64,
    ) -> Result<()> {
        let value = &signed.data;
        let member = self.introduction_member(value, wall)?;
        if value.member != expected_member
            || value.counterpart != expected_counterpart
            || value.request != request
        {
            return Err(Error::Binding);
        }
        signed.verify(member.device, INTRODUCTION, CAP)
    }
}
