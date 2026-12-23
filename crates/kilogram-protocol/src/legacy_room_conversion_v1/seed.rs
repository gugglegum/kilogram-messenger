//! Admission for the old authorized audience. The proposal does not open
//! a Welcome or authorize publishing from a replacement leaf.
use super::*;

const PROPOSE: &[u8] = b"room-scoped-conversion/1/request";
const OFFER: &[u8] = b"room-scoped-conversion/1/seat-offer";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReplacementPlace {
    pub old: Id,
    pub incarnation: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConversionRequest {
    pub room: Id,
    pub genesis: Id,
    pub head: Head,
    pub roster: Id,
    pub request: RequestId,
    pub holder: Id,
    pub publisher: ScopedLeafProof,
    pub seats: Limited<ReplacementPlace, { group::MEMBERS }>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConversionSeatOffer {
    pub basis: Id,
    pub seat: Seat,
    pub package: Limited<u8, { group::MAX_CONTROL }>,
}

pub struct CurrentRequest<'a> {
    signed: &'a Signed<ConversionRequest>,
    roster: &'a Roster,
    creator: Id,
    kind: Kind,
    digest: Id,
}

impl ConversionRequest {
    pub fn capture(genesis: &Signed<Genesis>, head: Head, roster: &Roster, request: RequestId,
        holder: Id, publisher: ScopedLeafProof, seats: Limited<ReplacementPlace, { group::MEMBERS }>,
    ) -> Result<Self> {
        let value = Self { room: genesis.data.group, genesis: digest(PLAN, genesis)?, head,
            roster: digest(PLAN, roster)?, request, holder, publisher, seats };
        value.check(genesis, head, roster)?;
        Ok(value)
    }

    fn check(&self, genesis: &Signed<Genesis>, head: Head, roster: &Roster) -> Result<(Id, Kind)> {
        let (kind, scoped) = Kind::genesis_mode(genesis)?;
        let old_creator = roster.iter().find(|row| row.data.peer == genesis.data.creator).ok_or(Error::Binding)?;
        let old_id = old_creator.data.id;
        if scoped || self.room != genesis.data.group || self.head != head || self.genesis != digest(PLAN, genesis)?
            || self.roster != digest(PLAN, roster)? || self.request == [0; 16] || self.holder == old_id
            || self.seats.len() != roster.len() || !(2..=group::MEMBERS).contains(&self.seats.len())
            || self.seats.windows(2).any(|pair| pair[0].old >= pair[1].old)
        {
            return Err(Error::Binding);
        }
        exact(roster, self.holder)?;
        let own = self.seats.iter().find(|row| row.old == old_id).ok_or(Error::Binding)?;
        let new_creator = self.publisher.leaf();
        self.publisher.verify(kind, self.room, new_creator.data.peer)?;
        if new_creator.data.id != own.incarnation || new_creator.data.peer == genesis.data.creator {
            return Err(Error::Binding);
        }
        let mut places = std::collections::BTreeSet::new();
        for seat in self.seats.iter() {
            exact(roster, seat.old)?;
            if seat.incarnation == [0; 32] || !places.insert(seat.incarnation)
                || roster.iter().any(|row| row.data.id == seat.incarnation)
            {
                return Err(Error::Binding);
            }
        }
        Ok((old_id, kind))
    }

    pub fn sign(self, genesis: &Signed<Genesis>, head: Head, roster: &Roster, signer: &DeviceIdentity) -> Result<Signed<Self>> {
        let (creator, _) = self.check(genesis, head, roster)?;
        if signer.device_id().as_bytes() != &exact(roster, creator)?.data.peer.device { return Err(Error::Binding); }
        Signed::new(signer, PROPOSE, self, group::MAX_CONTROL)
    }

    pub fn verify<'a>(selected: &'a Signed<Self>, genesis: &Signed<Genesis>, head: Head, roster: &'a Roster) -> Result<CurrentRequest<'a>> {
        let (creator, kind) = selected.data.check(genesis, head, roster)?;
        selected.verify(exact(roster, creator)?.data.peer.device, PROPOSE, group::MAX_CONTROL)?;
        Ok(CurrentRequest { signed: selected, roster, creator, kind, digest: digest(PROPOSE, selected)? })
    }
}

impl CurrentRequest<'_> {
    pub fn reference(&self) -> Id { self.digest }

    pub fn place(&self, previous: Id) -> Result<&ReplacementPlace> {
        self.signed.data.seats.iter().find(|row| row.old == previous).ok_or(Error::Binding)
    }

    fn check_offer(&self, offer: &ConversionSeatOffer) -> Result<Id> {
        let previous = offer.seat.old;
        let replacement = offer.seat.scoped.leaf();
        let selected = self.place(previous)?;
        if offer.basis != self.digest || replacement.data.id != selected.incarnation
            || offer.package.is_empty() || group::digest(PACKAGE, &offer.package) != offer.seat.package
            || previous == self.creator && offer.seat.scoped != self.signed.data.publisher
        {
            return Err(Error::Binding);
        }
        let request = &self.signed.data;
        offer.seat.scoped.verify(self.kind, request.room, request.publisher.leaf().data.peer)?;
        Ok(exact(self.roster, previous)?.data.peer.device)
    }

    pub fn sign_offer(&self, previous: Id, scoped: ScopedLeafProof, package: Vec<u8>, signer: &DeviceIdentity) -> Result<Signed<ConversionSeatOffer>> {
        let stamp = group::digest(PACKAGE, &package);
        let offer = ConversionSeatOffer { basis: self.digest, seat: Seat { old: previous, scoped, package: stamp },
            package: Limited::new(package)? };
        if signer.device_id().as_bytes() != &self.check_offer(&offer)? { return Err(Error::Binding); }
        // The single control cap includes the signed offer and KeyPackage.
        Signed::new(signer, OFFER, offer, group::MAX_CONTROL)
    }

    pub fn verify_offer(&self, offer: &Signed<ConversionSeatOffer>, current_sender: Peer) -> Result<()> {
        if exact(self.roster, offer.data.seat.old)?.data.peer != current_sender { return Err(Error::Binding); }
        offer.verify(self.check_offer(&offer.data)?, OFFER, group::MAX_CONTROL)
    }

    pub fn plan(&self, offers: &[Signed<ConversionSeatOffer>]) -> Result<Plan> {
        let request = &self.signed.data;
        if offers.len() != request.seats.len() { return Err(Error::Binding); }
        for (seat, selected) in request.seats.iter().zip(offers) {
            if selected.data.seat.old != seat.old { return Err(Error::Binding); }
            self.verify_offer(selected, exact(self.roster, seat.old)?.data.peer)?;
        }
        Ok(Plan { room: request.room, genesis: request.genesis, old_head: request.head, old_roster: request.roster,
            request: request.request, holder: request.holder,
            seats: Limited::new(offers.iter().map(|offer| offer.data.seat.clone()).collect())? })
    }
}

mod control;
pub use control::{Control, ControlKind};

mod vote;
