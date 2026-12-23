//! The original Legacy Genesis remains the room identity. The consent set
//! is retained locally to authorize an explicit effective-mode transition.
use crate::{channels_v1::Kind, groups_v1 as group};
use group::{Error, Genesis, Head, Id, Limited, Peer, RequestId, Result, Roster, Signed, scoped::ScopedLeafProof};
use kilogram_identity::DeviceIdentity;
use serde::{Deserialize, Serialize};

const PLAN: &[u8] = b"room-scoped-conversion/1/plan";
const OLD_CONSENT: &[u8] = b"room-scoped-conversion/1/legacy-consent";
const NEW_CONSENT: &[u8] = b"room-scoped-conversion/1/scoped-consent";
const SEAT_STAGE: &[u8] = b"room-scoped-conversion/1/seat-stage";
const ALL_INSTALLED: &[u8] = b"room-scoped-conversion/1/all-installed";
const PACKAGE: &[u8] = b"kg/room-recovery/key-package/v1";

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Seat {
    pub old: Id,
    pub scoped: ScopedLeafProof,
    pub package: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub room: Id,
    pub genesis: Id,
    pub old_head: Head,
    pub old_roster: Id,
    pub request: RequestId,
    pub holder: Id,
    pub seats: Limited<Seat, { group::MEMBERS }>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Consent {
    pub plan: Id,
    pub request: RequestId,
    pub old: Id,
    pub scoped: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    pub old: Signed<Consent>,
    pub scoped: Signed<Consent>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub plan: Id,
    pub request: RequestId,
    pub index: u8,
    pub parent: Head,
    pub child: Head,
    pub committer: Id,
    pub removed: Id,
    pub added: Id,
    pub before: Id,
    pub after: Id,
    pub commit: Id,
    pub welcome: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Installed {
    pub plan: Id,
    pub request: RequestId,
    pub head: Head,
    pub leaf: Id,
}

pub struct Checked<'a> {
    plan: &'a Plan,
    start: &'a Roster,
    digest: Id,
    creator: Id,
    creator_peer: Peer,
    kind: Kind,
}

fn digest<T: Serialize>(domain: &[u8], data: &T) -> Result<Id> {
    Ok(group::digest(domain, &group::encode(data, group::MAX_CONTROL)?))
}

fn exact(roster: &Roster, leaf: Id) -> Result<&Signed<group::Leaf>> {
    roster.iter().find(|row| row.data.id == leaf).ok_or(Error::Binding)
}

impl Plan {
    pub fn check<'a>(&'a self, genesis: &Signed<Genesis>, head: Head, before: &'a Roster) -> Result<Checked<'a>> {
        let (kind, scoped) = Kind::genesis_mode(genesis)?;
        let original = genesis.data.creator;
        let creator = before.iter().find(|leaf| leaf.data.peer == original).ok_or(Error::Binding)?.data.id;
        if scoped || self.room != genesis.data.group || self.genesis != digest(PLAN, genesis)? || self.old_head != head
            || self.old_roster != digest(PLAN, before)? || self.request == [0; 16] || self.holder == creator
            || !(2..=group::MEMBERS).contains(&self.seats.len()) || self.seats.len() != before.len()
            || self.seats.windows(2).any(|pair| pair[0].old >= pair[1].old)
        {
            return Err(Error::Binding);
        }
        exact(before, self.holder)?;
        let publisher = self.seats.iter().find(|row| row.old == creator).ok_or(Error::Binding)?.scoped.leaf().data.peer;
        let mut devices = std::collections::BTreeSet::new();
        let mut authorities = std::collections::BTreeSet::new();
        let mut leaves = std::collections::BTreeSet::new();
        for seat in self.seats.iter() {
            exact(before, seat.old)?;
            let new = seat.scoped.leaf();
            // Legacy membership evidence is not a scoped identity seed.
            if seat.package == [0; 32] || before.contains(new)
                || before.iter().any(|old| old.data.peer.device == new.data.peer.device || old.data.id == new.data.id)
                || !devices.insert(new.data.peer.device) || !authorities.insert(new.data.peer.account)
                || !leaves.insert(new.data.id)
            {
                return Err(Error::Binding);
            }
            seat.scoped.verify(kind, self.room, publisher)?;
        }
        Ok(Checked { plan: self, start: before, digest: digest(PLAN, self)?, creator, creator_peer: publisher, kind })
    }
}

impl Checked<'_> {
    fn seat(&self, previous: Id) -> Result<&Seat> {
        self.plan.seats.iter().find(|seat| seat.old == previous).ok_or(Error::Binding)
    }

    pub fn consent(&self, previous: Id) -> Result<Consent> {
        let scoped = self.seat(previous)?.scoped.leaf().data.id;
        Ok(Consent { plan: self.digest, request: self.plan.request, old: previous, scoped })
    }

    pub fn sign_old(&self, previous: Id, signer: &DeviceIdentity) -> Result<Signed<Consent>> {
        if signer.device_id().as_bytes() != &exact(self.start, previous)?.data.peer.device { return Err(Error::Binding); }
        Signed::new(signer, OLD_CONSENT, self.consent(previous)?, group::MAX_CONTROL)
    }

    pub fn sign_scoped(&self, previous: Id, signer: &DeviceIdentity) -> Result<Signed<Consent>> {
        if signer.device_id().as_bytes() != &self.seat(previous)?.scoped.leaf().data.peer.device { return Err(Error::Binding); }
        Signed::new(signer, NEW_CONSENT, self.consent(previous)?, group::MAX_CONTROL)
    }

    pub fn check_approvals(&self, approvals: &[Approval]) -> Result<()> {
        if approvals.len() != self.plan.seats.len() { return Err(Error::Binding); }
        for (seat, approval) in self.plan.seats.iter().zip(approvals) {
            self.verify_approval(seat.old, approval)?;
        }
        Ok(())
    }

    fn target(&self, index: usize) -> Result<&Seat> {
        if index == 0 { return self.seat(self.creator); }
        self.plan.seats.iter().filter(|seat| seat.old != self.creator).nth(index - 1).ok_or(Error::Binding)
    }

    fn roster_through(&self, count: usize) -> Result<Roster> {
        let mut leaves = self.start.iter().cloned().collect::<Vec<_>>();
        for index in 0..count {
            let seat = self.target(index)?;
            let row = leaves.iter_mut().find(|old| old.data.id == seat.old).ok_or(Error::Binding)?;
            *row = seat.scoped.leaf().clone();
        }
        Roster::new(leaves)
    }

    pub fn check_package(&self, previous: Id, package: &[u8]) -> Result<()> {
        if !(1..=group::MAX_CONTROL).contains(&package.len()) || group::digest(PACKAGE, package) != self.seat(previous)?.package {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn check_stage(&self, index: usize, parent: Head, before: &Roster, after: &Roster,
        stage: &Signed<Stage>, commit: &[u8], welcome: &[u8], approvals: &[Approval]) -> Result<()> {
        self.check_approvals(approvals)?;
        let (expected, signer) = self.stage_body(index, parent, stage.data.child, before, after, commit, welcome)?;
        if stage.data != expected { return Err(Error::Binding); }
        stage.verify(signer, SEAT_STAGE, group::MAX_CONTROL)
    }

    pub fn check_durable_final(&self, final_head: Head, final_roster: &Roster,
        receipts: &[Signed<Installed>]) -> Result<Peer> {
        let seats = self.plan.seats.len();
        let epoch = self.plan.old_head.epoch.checked_add(seats as u64).ok_or(Error::Binding)?;
        if receipts.len() != seats || final_head.epoch != epoch || final_head.id == [0; 32]
            || self.roster_through(seats)? != *final_roster
        { return Err(Error::Binding); }
        for (seat, receipt) in self.plan.seats.iter().zip(receipts) {
            self.verify_installed_seat(seat, final_head, receipt)?;
        }
        Ok(self.creator_peer)
    }

    pub fn verify_conversion_installed(
        &self, previous: Id, final_head: Head, final_roster: &Roster, receipt: &Signed<Installed>,
    ) -> Result<()> {
        let seats = self.plan.seats.len();
        if self.plan.old_head.epoch.checked_add(seats as u64) != Some(final_head.epoch)
            || final_head.id == [0; 32] || self.roster_through(seats)? != *final_roster
        {
            return Err(Error::Binding);
        }
        self.verify_installed_seat(self.seat(previous)?, final_head, receipt)
    }

    fn verify_installed_seat(&self, seat: &Seat, final_head: Head, receipt: &Signed<Installed>) -> Result<()> {
        let leaf = seat.scoped.leaf();
        let expected = Installed { plan: self.digest, request: self.plan.request, head: final_head, leaf: leaf.data.id };
        if receipt.data != expected { return Err(Error::Binding); }
        receipt.verify(leaf.data.peer.device, ALL_INSTALLED, group::MAX_CONTROL)
    }
}

/// The MLS executor receives only an exact already selected seat, predecessor,
/// and package stamp. The whole Legacy plan stays on the authorized carrier.
pub struct SeatStep<'a> {
    pub committer: &'a Signed<group::Leaf>,
    pub removed: Id,
    pub added: &'a Signed<group::Leaf>,
    pub package: Id,
    pub after: Roster,
}

impl Checked<'_> {
    pub fn seat_step<'a>(&'a self, index: usize, predecessor: Head, before: &'a Roster) -> Result<SeatStep<'a>> {
        let epoch = self.plan.old_head.epoch.checked_add(u64::try_from(index).map_err(|_| Error::Binding)?)
            .ok_or(Error::Binding)?;
        if index >= self.plan.seats.len() || before != &self.roster_through(index)?
            || predecessor.epoch != epoch || predecessor.id == [0; 32]
            || index == 0 && predecessor != self.plan.old_head
        {
            return Err(Error::Binding);
        }
        let seat = self.target(index)?;
        let committer = if index == 0 { self.plan.holder } else { self.seat(self.creator)?.scoped.leaf().data.id };
        Ok(SeatStep { committer: exact(before, committer)?, removed: seat.old, added: seat.scoped.leaf(),
            package: seat.package, after: self.roster_through(index + 1)? })
    }

    fn stage_body(&self, index: usize, parent: Head, child: Head, before: &Roster, after: &Roster,
        commit: &[u8], welcome: &[u8]) -> Result<(Stage, Id)> {
        if !(1..=group::MAX_CONTROL).contains(&welcome.len()) { return Err(Error::Binding); }
        self.stage_body_with_digest(index, parent, child, before, after, commit, group::digest(SEAT_STAGE, welcome))
    }

    pub fn sign_stage(&self, index: usize, parent: Head, child: Head, before: &Roster, after: &Roster,
        commit: &[u8], welcome: &[u8], signer: &DeviceIdentity) -> Result<Signed<Stage>> {
        let (body, expected) = self.stage_body(index, parent, child, before, after, commit, welcome)?;
        if signer.device_id().as_bytes() != &expected { return Err(Error::Binding); }
        Signed::new(signer, SEAT_STAGE, body, group::MAX_CONTROL)
    }

    pub fn sign_installed(&self, previous: Id, head: Head, roster: &Roster, signer: &DeviceIdentity) -> Result<Signed<Installed>> {
        let seats = self.plan.seats.len();
        let local = self.seat(previous)?.scoped.leaf();
        if self.plan.old_head.epoch.checked_add(seats as u64) != Some(head.epoch) || head.id == [0; 32]
            || self.roster_through(seats)? != *roster || !roster.contains(local)
            || signer.device_id().as_bytes() != &local.data.peer.device
        {
            return Err(Error::Binding);
        }
        let installed = Installed { plan: self.digest, request: self.plan.request, head, leaf: local.data.id };
        Signed::new(signer, ALL_INSTALLED, installed, group::MAX_CONTROL)
    }
}

mod prefix;
pub use prefix::{LegacyChannelConversionPrefix, LegacyPrefixSeen};
mod seed;
pub use seed::{Control, ControlKind, ConversionRequest, ConversionSeatOffer, CurrentRequest, ReplacementPlace};

mod welcome;
