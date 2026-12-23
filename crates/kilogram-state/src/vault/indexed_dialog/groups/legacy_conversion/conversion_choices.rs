//! Bounded old-carrier preparation before any MLS turn is permitted.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

#[derive(Clone, Serialize, Deserialize)]
pub struct LegacyConversionChoices {
    pub(super) request: group::Signed<conversion::ConversionRequest>,
    pub(super) offers: group::Limited<group::Signed<conversion::ConversionSeatOffer>, { group::MEMBERS }>,
    pub(super) plan: Option<conversion::Plan>,
    pub(super) approvals: group::Limited<conversion::Approval, { group::MEMBERS }>,
    pub progress: CoordinatorProgress,
}

impl LegacyConversionChoices {
    pub fn from_local_choice(before: &Record, seat: &LegacyLocalSeat) -> Result<Self> {
        let own = before.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if own.data.peer != before.creator() || seat.offer.data.seat.old != own.data.id {
            return Err(Error::Conflict);
        }
        let mut value = Self::from_request(seat.request.clone(), before.opening()?, before.head, &before.roster)?;
        if !value.observe_offer(before.opening()?, before.head, &before.roster, own.data.peer, seat.offer.clone())? {
            return Err(Error::Conflict);
        }
        Ok(value)
    }

    pub fn plan(&self) -> Option<&conversion::Plan> { self.plan.as_ref() }

    pub fn approved_package(&self, old: Id) -> Result<&group::Limited<u8, { group::MAX_CONTROL }>> {
        let approval = self.plan.as_ref().and_then(|plan| plan.seats.iter().find(|row| row.old == old))
            .ok_or(Error::OwnerMismatch)?;
        let verified = self.offers.iter().find(|offer| &offer.data.seat == approval).ok_or(Error::Conflict)?;
        Ok(&verified.data.package)
    }

    pub fn has_approval(&self, leaf: Id) -> bool {
        self.approvals.iter().any(|entry| entry.old.data.old == leaf)
    }

    pub fn from_request(
        request: group::Signed<conversion::ConversionRequest>,
        opening: &group::Signed<group::Genesis>, head: group::Head, old_roster: &group::Roster,
    ) -> Result<Self> {
        conversion::ConversionRequest::verify(&request, opening, head, old_roster)
            .map_err(|_| Error::Conflict)?;
        Ok(Self {
            request, offers: Default::default(), plan: None, approvals: Default::default(),
            progress: CoordinatorProgress::default(),
        })
    }

    pub fn request(&self) -> &group::Signed<conversion::ConversionRequest> { &self.request }

    pub fn observe_offer(
        &mut self, opening: &group::Signed<group::Genesis>, head: group::Head, old_roster: &group::Roster,
        actor: group::Peer, offer: group::Signed<conversion::ConversionSeatOffer>,
    ) -> Result<bool> {
        let current = conversion::ConversionRequest::verify(&self.request, opening, head, old_roster)
            .map_err(|_| Error::Conflict)?;
        current.verify_offer(&offer, actor).map_err(|_| Error::Conflict)?;
        let seat = offer.data.seat.old;
        if let Some(known) = self.offers.iter().find(|row| row.data.seat.old == seat) {
            return if known == &offer { Ok(false) } else { Err(Error::Conflict) };
        }
        if self.plan.is_some() { return Err(Error::Conflict); }
        let mut offers = self.offers.to_vec();
        offers.push(offer);
        offers.sort_unstable_by_key(|row| row.data.seat.old);
        self.offers = group::Limited::new(offers).map_err(|_| Error::Quota)?;
        Ok(true)
    }

    pub fn candidate_plan(
        &self, opening: &group::Signed<group::Genesis>, head: group::Head, old_roster: &group::Roster,
    ) -> Result<Option<conversion::Plan>> {
        if self.offers.len() != old_roster.len() { return Ok(None); }
        let current = conversion::ConversionRequest::verify(&self.request, opening, head, old_roster)
            .map_err(|_| Error::Conflict)?;
        Ok(Some(current.plan(&self.offers).map_err(|_| Error::Conflict)?))
    }

    pub fn confirm_coordinator_plan(
        &mut self, opening: &group::Signed<group::Genesis>, head: group::Head, old_roster: &group::Roster,
        exact_plan: conversion::Plan,
    ) -> Result<bool> {
        if self.candidate_plan(opening, head, old_roster)?.as_ref() != Some(&exact_plan) {
            return Err(Error::Conflict);
        }
        if let Some(known) = &self.plan {
            return if known == &exact_plan { Ok(false) } else { Err(Error::Conflict) };
        }
        self.plan = Some(exact_plan);
        Ok(true)
    }

    pub fn observe_approval(
        &mut self, opening: &group::Signed<group::Genesis>, head: group::Head, old_roster: &group::Roster,
        actor: group::Peer, approval: conversion::Approval,
    ) -> Result<bool> {
        let plan = self.plan.as_ref().ok_or(Error::OwnerMismatch)?;
        let checked = plan.check(opening, head, old_roster).map_err(|_| Error::Conflict)?;
        let local = old_roster.iter().find(|row| row.data.peer == actor).ok_or(Error::OwnerMismatch)?;
        checked.verify_approval(local.data.id, &approval).map_err(|_| Error::Conflict)?;
        if let Some(known) = self.approvals.iter().find(|row| row.old.data.old == local.data.id) {
            return if known == &approval { Ok(false) } else { Err(Error::Conflict) };
        }
        let mut approvals = self.approvals.to_vec();
        approvals.push(approval);
        approvals.sort_unstable_by_key(|row| row.old.data.old);
        self.approvals = group::Limited::new(approvals).map_err(|_| Error::Quota)?;
        Ok(true)
    }

    pub fn fully_approved(
        &self, opening: &group::Signed<group::Genesis>, head: group::Head, old_roster: &group::Roster,
    ) -> Result<Option<(&conversion::Plan, &[conversion::Approval])>> {
        let Some(plan) = &self.plan else { return Ok(None); };
        if self.approvals.len() != old_roster.len() { return Ok(None); }
        let checked = plan.check(opening, head, old_roster).map_err(|_| Error::Conflict)?;
        checked.check_approvals(&self.approvals).map_err(|_| Error::Conflict)?;
        Ok(Some((plan, &self.approvals)))
    }
}
