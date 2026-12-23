//! Current scoped admission origin. Existing participants keep the original
//! signed Genesis locally. A consenting newcomer learns the pinned digest,
//! current authorized roster and room-scoped credentials only.
use crate::{channels_v1::Kind, groups_v1 as group};
use group::scoped::{CarrierLeaf, ScopedRoomKind};
use group::{Error, Head, Id, Leaf, Limited, Peer, RequestId, Result, Roster, Signed};
use kilogram_identity::{DeviceIdentity, ScopedGrant, ScopedPurpose, VerifiedScopedGrant};
use serde::{Deserialize, Serialize};

const DOMAIN: &[u8] = b"scoped-room/v2/current-admission-origin";
const OFFER: &[u8] = b"scoped-room/v2/private-admission-offer";
const CAP: usize = 16 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdmissionOrigin {
    pub room: Id,
    pub genesis_digest: Id,
    pub kind: ScopedRoomKind,
    pub title: String,
    pub head: Head,
    pub creator: Peer,
    pub roster: Roster,
    pub grants: Limited<Limited<u8, { kilogram_identity::MAX_SCOPED_GRANT_BYTES }>, { group::MEMBERS }>,
}

/// Kept only in the two endpoints' invitation state. The room roster never
/// carries another participant's Direct consent binding.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdmissionOffer {
    pub origin: Id,
    pub request: RequestId,
    pub carrier_consent: Id,
    pub expires: u64,
}

pub struct VerifiedAdmission<'a> {
    origin: &'a AdmissionOrigin,
    grants: Vec<VerifiedScopedGrant>,
}

impl AdmissionOrigin {
    pub fn sign_anchor(self, signer: &DeviceIdentity) -> Result<Signed<Self>> {
        if signer.device_id().as_bytes() != &self.creator.device { return Err(Error::Binding); }
        let origin = Signed::new(signer, DOMAIN, self, CAP)?;
        Self::check_retained(&origin)?;
        Ok(origin)
    }

    pub fn sign_current_offer(
        self, signer: &DeviceIdentity, request: RequestId, carrier_consent: Id, expires: u64, wall: u64,
    ) -> Result<(Signed<Self>, Signed<AdmissionOffer>)> {
        let origin = self.sign_anchor(signer)?;
        let invitation = AdmissionOffer {
            origin: group::digest(DOMAIN, &group::encode(&origin, CAP)?),
            request, carrier_consent, expires,
        };
        let offer = Signed::new(signer, OFFER, invitation, CAP)?;
        Self::verify_for_invitee(&origin, &offer, origin.data.creator, origin.data.room,
            request, carrier_consent, Some(origin.data.genesis_digest), wall)?;
        Ok((origin, offer))
    }

    /// Reopen the already accepted origin. A fresh invitation always uses
    /// `verify_for_invitee` as well, with live carrier consent and a deadline.
    pub fn check_retained(value: &Signed<Self>) -> Result<Vec<VerifiedScopedGrant>> {
        let origin = &value.data;
        if origin.room == [0; 32] || origin.genesis_digest == [0; 32] || origin.head.id == [0; 32]
            || origin.title.is_empty() || origin.title.len() > 120 || origin.title.chars().any(char::is_control)
            || origin.roster.is_empty() || origin.roster.len() != origin.grants.len()
            || origin.roster.iter().filter(|leaf| leaf.data.peer == origin.creator).count() != 1
        {
            return Err(Error::Binding);
        }
        value.verify(origin.creator.device, DOMAIN, CAP)?;
        let kind = Kind::from(origin.kind);
        let purpose = match kind { Kind::Group => ScopedPurpose::Group, Kind::Channel => ScopedPurpose::Channel };
        let mut grants = Vec::with_capacity(origin.roster.len());
        for (index, (encoded, member)) in origin.grants.iter().zip(origin.roster.iter()).enumerate() {
            let grant = ScopedGrant::decode(encoded).map_err(|_| Error::Signature)?;
            let floor = grant.floor();
            if floor.scope.purpose != purpose || floor.scope.id != origin.room
                || group::scoped::peer(&grant)? != member.data.peer
                || origin.roster[..index].iter().any(|known| known.data.id == member.data.id
                    || known.data.peer.device == member.data.peer.device || known.data.peer.account == member.data.peer.account)
            {
                return Err(Error::Binding);
            }
            kind.check_leaf(origin.room, origin.creator, member)?;
            grants.push(grant);
        }
        Ok(grants)
    }

    pub fn retained_grant(value: &Signed<Self>, member: &Signed<Leaf>) -> Result<VerifiedScopedGrant> {
        let grants = Self::check_retained(value)?;
        value.data.roster.iter().zip(grants).find_map(|(leaf, grant)| (leaf == member).then_some(grant))
            .ok_or(Error::Binding)
    }

    pub fn retained_leaf(value: &Signed<Self>, member: Id) -> Result<CarrierLeaf<'_>> {
        let leaf = value.data.roster.iter().find(|leaf| leaf.data.id == member).ok_or(Error::Binding)?;
        Self::retained_carrier_for(value, leaf, value.data.creator)
    }

    pub fn retained_carrier_for<'a>(
        value: &Signed<Self>, leaf: &'a Signed<Leaf>, effective_creator: Peer,
    ) -> Result<CarrierLeaf<'a>> {
        let kind = Kind::from(value.data.kind);
        kind.check_leaf(value.data.room, effective_creator, leaf)?;
        let grant = Self::retained_grant(value, leaf)?;
        Ok(CarrierLeaf::checked(leaf, grant, kind, effective_creator))
    }

    pub fn verify_for_invitee<'a>(
        value: &'a Signed<Self>, offer: &Signed<AdmissionOffer>, expected_creator: Peer, expected_room: Id,
        expected_request: RequestId, expected_carrier: Id, known_origin: Option<Id>, wall: u64,
    ) -> Result<VerifiedAdmission<'a>> {
        let origin = &value.data;
        if origin.creator != expected_creator || origin.room != expected_room
            || offer.data.request != expected_request || offer.data.carrier_consent != expected_carrier
            || known_origin.is_some_and(|known| known != origin.genesis_digest)
            || offer.data.request == [0; 16] || offer.data.carrier_consent == [0; 32]
            || offer.data.expires <= wall
        {
            return Err(Error::Binding);
        }
        offer.verify(expected_creator.device, OFFER, CAP)?;
        if offer.data.origin != group::digest(DOMAIN, &group::encode(value, CAP)?) {
            return Err(Error::Binding);
        }
        let grants = Self::check_retained(value)?;
        Ok(VerifiedAdmission { origin, grants })
    }
}

impl<'a> VerifiedAdmission<'a> {
    pub fn admitted_leaf(&self, leaf: Id) -> Result<CarrierLeaf<'a>> {
        let Some((member, grant)) = self.origin.roster.iter().zip(&self.grants)
            .find(|(member, _)| member.data.id == leaf)
        else { return Err(Error::Binding); };
        let member: &'a Signed<Leaf> = member;
        Ok(CarrierLeaf::checked(member, grant.clone(), self.origin.kind.into(), self.origin.creator))
    }
}
