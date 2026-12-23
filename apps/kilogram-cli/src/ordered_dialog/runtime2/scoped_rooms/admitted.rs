//! Proof of one roster entry from the current signed Scoped opening.
//! The retained Record keeps that exact opening; no prior Legacy record is
//! created in a client's profile when joining at a later Head.
use super::*;
use kilogram_protocol::scoped_room_admission_v2::AdmissionOrigin;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct AdmittedMember {
    origin: Box<group::Signed<AdmissionOrigin>>,
    leaf: group::Signed<group::Leaf>,
}

impl AdmittedMember {
    pub(super) fn from_opening(
        origin: &group::Signed<AdmissionOrigin>, selected: &group::Signed<group::Leaf>,
    ) -> Result<Self> {
        let verified = AdmissionOrigin::check_retained(origin)?;
        let index = origin.data.roster.iter().position(|row| row == selected)
            .context("Участие отсутствует в подтверждённом составе")?;
        ensure!(verified.get(index).is_some());
        Ok(Self { origin: Box::new(origin.clone()), leaf: selected.clone() })
    }

    pub(super) fn leaf(&self) -> &group::Signed<group::Leaf> { &self.leaf }

    pub(super) fn check_record(&self, record: &db::groups::Record) -> Result<()> {
        let opening = &self.origin.data;
        ensure!(record.id() == opening.room && record.genesis_digest()? == opening.genesis_digest
            && record.creator_at(opening.head) == opening.creator
            && (record.head == opening.head || record.head.epoch > opening.head.epoch));
        AdmissionOrigin::check_retained(&self.origin)?;
        Ok(())
    }

    pub(super) fn verify(
        &self, kind: Kind, room: group::Id, creator: group::Peer,
    ) -> Result<kilogram_identity::VerifiedScopedGrant> {
        ensure!(room == self.origin.data.room && Kind::from(self.origin.data.kind) == kind);
        kind.check_leaf(room, creator, &self.leaf)?;
        Ok(AdmissionOrigin::retained_grant(&self.origin, &self.leaf)?)
    }

    pub(super) fn carrier_leaf(
        &self, kind: Kind, room: group::Id, creator: group::Peer,
    ) -> Result<scoped::CarrierLeaf<'_>> {
        self.verify(kind, room, creator)?;
        Ok(AdmissionOrigin::retained_carrier_for(&self.origin, &self.leaf, creator)?)
    }
}
