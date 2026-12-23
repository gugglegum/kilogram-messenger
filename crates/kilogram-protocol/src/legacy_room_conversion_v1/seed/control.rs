//! This header authorizes one bounded coordination frame on the exact live
//! old carrier. It grants no ordinary application or new room authority.
use super::*;

const CONTROL: &[u8] = b"room-scoped-conversion/1/legacy-carrier-control";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum ControlKind {
    Observe,
    Offer,
    Approve,
    Seat,
    Installed,
    Final,
    Readback,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Control {
    pub room: Id,
    pub parent: Head,
    pub request: RequestId,
    pub basis: Id,
    pub from: Id,
    pub to: Id,
    pub carrier: Id,
    pub kind: ControlKind,
    pub body: Id,
}

impl CurrentRequest<'_> {
    fn checked_control(&self, value: &Control, from: Peer, to: Peer, carrier: Id, bytes: &[u8]) -> Result<()> {
        let request = &self.signed.data;
        if value.room != request.room || value.parent != request.head || value.request != request.request
            || value.basis != self.digest || value.carrier != carrier || carrier == [0; 32]
            || !(1..=group::MAX_CONTROL).contains(&bytes.len()) || value.body != group::digest(CONTROL, bytes)
            || value.from == value.to || exact(self.roster, value.from)?.data.peer != from
            || exact(self.roster, value.to)?.data.peer != to
        {
            return Err(Error::Binding);
        }
        let outbound_only = matches!(value.kind, ControlKind::Observe | ControlKind::Final);
        let inbound_only = matches!(value.kind, ControlKind::Offer | ControlKind::Approve | ControlKind::Installed);
        // The old publisher relays exact inner protected MLS frames. A
        // reader may author only its own vote or fetch the accepted result.
        if value.from != self.creator && value.to != self.creator
            || outbound_only && value.from != self.creator
            || inbound_only && value.to != self.creator
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn sign_control(&self, value: Control, from: Peer, to: Peer, carrier: Id, bytes: &[u8], signer: &DeviceIdentity) -> Result<Signed<Control>> {
        self.checked_control(&value, from, to, carrier, bytes)?;
        if signer.device_id().as_bytes() != &from.device { return Err(Error::Binding); }
        Signed::new(signer, CONTROL, value, group::MAX_CONTROL)
    }

    pub fn verify_control(&self, value: &Signed<Control>, from: Peer, to: Peer, carrier: Id, bytes: &[u8]) -> Result<()> {
        self.checked_control(&value.data, from, to, carrier, bytes)?;
        value.verify(from.device, CONTROL, group::MAX_CONTROL)
    }

    pub fn control_digest(bytes: &[u8]) -> Result<Id> {
        if !(1..=group::MAX_CONTROL).contains(&bytes.len()) { return Err(Error::Binding); }
        Ok(group::digest(CONTROL, bytes))
    }
}
