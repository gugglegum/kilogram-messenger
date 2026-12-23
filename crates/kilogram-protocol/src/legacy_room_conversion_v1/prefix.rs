//! Draft old channel boundary for the exact authorized Legacy conversion.
//! The old publisher can sign the immutable plan before it is replaced.
use super::*;
use crate::channels_v1 as channel;

const PREFIX_SEEN: &[u8] = b"room-scoped-conversion/1/prefix-seen";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LegacyPrefixSeen {
    pub plan: Id,
    pub request: RequestId,
    pub parent: Head,
    pub prefix: Id,
    pub leaf: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LegacyChannelConversionPrefix {
    pub prefix: Signed<channel::EpochPrefix>,
    pub readers: Limited<Signed<LegacyPrefixSeen>, { group::MEMBERS - 1 }>,
}

impl Checked<'_> {
    pub fn legacy_channel_prefix(
        &self,
        positions: Limited<channel::Position, { channel::EPOCH_PUBLICATIONS }>,
        signer: &DeviceIdentity,
    ) -> Result<Signed<channel::EpochPrefix>> {
        let publisher = exact(self.start, self.creator)?;
        if self.kind != Kind::Channel || signer.device_id().as_bytes() != &publisher.data.peer.device {
            return Err(Error::Binding);
        }
        let prefix = channel::EpochPrefix {
            channel: self.plan.room,
            parent: self.plan.old_head,
            // This identifies a *conversion plan* inside the separate typed
            // conversion envelope. It cannot authorize an ordinary Advance.
            decision: self.digest,
            positions,
        };
        prefix.check(self.plan.room, self.plan.old_head, self.digest)?;
        Signed::new(signer, channel::PREFIX, prefix, channel::PREFIX_LIMIT)
    }

    fn checked_legacy_prefix(&self, prefix: &Signed<channel::EpochPrefix>) -> Result<Id> {
        if self.kind != Kind::Channel { return Err(Error::Binding); }
        prefix.data.check(self.plan.room, self.plan.old_head, self.digest)?;
        prefix.verify(exact(self.start, self.creator)?.data.peer.device, channel::PREFIX, channel::PREFIX_LIMIT)?;
        let exact = group::encode(prefix, channel::PREFIX_LIMIT)?;
        Ok(group::digest(PREFIX_SEEN, &exact))
    }

    pub fn confirm_legacy_prefix(
        &self,
        prefix: &Signed<channel::EpochPrefix>,
        leaf: Id,
        retained: &[channel::Position],
        signer: &DeviceIdentity,
    ) -> Result<Signed<LegacyPrefixSeen>> {
        let expected = exact(self.start, leaf)?;
        if leaf == self.creator || signer.device_id().as_bytes() != &expected.data.peer.device
            || retained != &prefix.data.positions[..]
        {
            return Err(Error::Binding);
        }
        let seen = LegacyPrefixSeen { plan: self.digest, request: self.plan.request,
            parent: self.plan.old_head, prefix: self.checked_legacy_prefix(prefix)?, leaf };
        Signed::new(signer, PREFIX_SEEN, seen, group::MAX_CONTROL)
    }

    pub fn verify_legacy_conversion_publisher_prefix(&self, prefix: &Signed<channel::EpochPrefix>) -> Result<()> {
        self.checked_legacy_prefix(prefix).map(|_| ())
    }

    pub fn verify_legacy_conversion_reader_prefix(
        &self, prefix: &Signed<channel::EpochPrefix>, previous: Id, receipt: &Signed<LegacyPrefixSeen>,
    ) -> Result<()> {
        if previous == self.creator { return Err(Error::Binding); }
        let expected = LegacyPrefixSeen { plan: self.digest, request: self.plan.request,
            parent: self.plan.old_head, prefix: self.checked_legacy_prefix(prefix)?, leaf: previous };
        if receipt.data != expected { return Err(Error::Binding); }
        receipt.verify(exact(self.start, previous)?.data.peer.device, PREFIX_SEEN, group::MAX_CONTROL)
    }

    pub fn check_legacy_conversion_prefix(&self, evidence: &LegacyChannelConversionPrefix) -> Result<()> {
        if evidence.readers.len() + 1 != self.plan.seats.len() {
            return Err(Error::Binding);
        }
        self.verify_legacy_conversion_publisher_prefix(&evidence.prefix)?;
        for (seat, receipt) in self.plan.seats.iter().filter(|seat| seat.old != self.creator).zip(evidence.readers.iter()) {
            self.verify_legacy_conversion_reader_prefix(&evidence.prefix, seat.old, receipt)?;
        }
        Ok(())
    }
}
