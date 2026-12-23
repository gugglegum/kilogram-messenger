//! A private invitation after the room's opening no longer describes its
//! current publisher. Legacy wire offers keep their original codec.
use super::*;
use group::scoped::{CarrierLeaf, ScopedLeafProof};
use kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin;

const DOMAIN: &[u8] = b"scoped-room/v2/anchored-invitation";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct AnchoredOffer {
    pub id: Id,
    pub origin: Box<group::Signed<AdmissionOrigin>>,
    pub entrant: Id,
    pub direct: Id,
    pub credentials: [Id; 2],
    pub expires: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) enum Invitation {
    Original(group::Signed<Offer>),
    Anchored(Box<group::Signed<AnchoredOffer>>),
}

#[derive(Clone, Copy)]
pub(in crate::ordered_dialog::runtime2) struct InvitationHeader {
    pub id: Id,
    pub head: group::Head,
    pub room: Id,
    pub creator: group::Peer,
    pub entrant: Id,
    pub direct: Id,
    pub expires: u64,
}

impl AnchoredOffer {
    pub(in crate::ordered_dialog::runtime2) fn sign(self, signer: &kilogram_identity::DeviceIdentity)
        -> Result<group::Signed<Self>> {
        ensure!(self.origin.data.creator.device == *signer.device_id().as_bytes());
        AdmissionOrigin::check_retained(&self.origin)?;
        Ok(group::Signed::new(signer, DOMAIN, self, group::MAX_CONTROL)?)
    }

    fn verify(
        invite: &group::Signed<Self>, direct: Id, credentials: [&wire::RootVerifiedCredential; 2],
        wall: u64,
    ) -> Result<Kind> {
        let value = &invite.data;
        AdmissionOrigin::check_retained(&value.origin)?;
        let origin = &value.origin.data;
        ensure!(value.id != [0; 32] && value.entrant != [0; 32]
            && value.direct == direct && value.credentials == credentials.map(wire::RootVerifiedCredential::reference)
            && wall < value.expires && value.expires - wall <= group::INVITATION_TTL
            && origin.roster.len() < group::MEMBERS
            && origin.roster.iter().all(|member| member.data.id != value.entrant),
            "Приглашение относится к другому составу или разрешению");
        invite.verify(origin.creator.device, DOMAIN, group::MAX_CONTROL)?;
        Ok(origin.kind.into())
    }
}

impl Invitation {
    pub(in crate::ordered_dialog::runtime2) fn header(&self) -> InvitationHeader {
        match self {
            Self::Original(invite) => InvitationHeader {
                id: invite.data.id, head: invite.data.head, room: invite.data.genesis.data.group,
                creator: invite.data.genesis.data.creator, entrant: invite.data.entrant,
                direct: invite.data.direct, expires: invite.data.expires,
            },
            Self::Anchored(invite) => InvitationHeader {
                id: invite.data.id, head: invite.data.origin.data.head, room: invite.data.origin.data.room,
                creator: invite.data.origin.data.creator, entrant: invite.data.entrant,
                direct: invite.data.direct, expires: invite.data.expires,
            },
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn verify(&self, direct: Id, credentials: [&wire::RootVerifiedCredential; 2], wall: u64) -> Result<Kind> {
        match self {
            Self::Original(invite) => Offer::verify(invite, direct, credentials, wall),
            Self::Anchored(invite) => AnchoredOffer::verify(invite, direct, credentials, wall),
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn reference(&self) -> Result<Id> {
        match self {
            Self::Original(invite) => Offer::reference(invite),
            Self::Anchored(invite) => Ok(group::digest(DOMAIN, &group::encode(&**invite, group::MAX_CONTROL)?)),
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn room_origin(&self) -> db::groups::RoomOrigin {
        match self {
            Self::Original(invite) => db::groups::RoomOrigin::Original(invite.data.genesis.clone()),
            Self::Anchored(invite) => db::groups::RoomOrigin::Admitted(invite.data.origin.clone()),
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn roster(&self) -> Result<group::Roster> {
        match self {
            Self::Original(invite) =>
                Ok(group::Roster::new(invite.data.roster.iter().map(|proof| proof.leaf().clone()).collect())?),
            Self::Anchored(invite) => Ok(invite.data.origin.data.roster.clone()),
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn publisher(&self, kind: Kind) -> Result<CarrierLeaf<'_>> {
        let shown = self.header();
        match self {
            Self::Original(invite) => {
                let publisher = invite.data.roster.iter().find(|proof| proof.leaf().data.peer == shown.creator)
                    .context("Приглашение не содержит автора комнаты")?;
                Ok(publisher.carrier_leaf(kind, shown.room, shown.creator)?)
            }
            Self::Anchored(invite) => {
                let publisher = invite.data.origin.data.roster.iter().find(|leaf| leaf.data.peer == shown.creator)
                    .context("Приглашение не содержит автора комнаты")?;
                Ok(AdmissionOrigin::retained_leaf(&invite.data.origin, publisher.data.id)?)
            }
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn carrier(&self, proof: &ScopedLeafProof, kind: Kind, credentials: [&wire::RootVerifiedCredential; 2],
        request: [u8; 16], expires: u64,
    ) -> Result<scoped::CarrierIntent> {
        let shown = self.header();
        let publisher = self.publisher(kind)?;
        let entrant = proof.carrier_leaf(kind, shown.room, shown.creator)?;
        Ok(scoped::CarrierIntent::capture_admitted(shown.room, kind, shown.creator, shown.head,
            [&publisher, &entrant], shown.direct, credentials, request, expires)?)
    }
}
