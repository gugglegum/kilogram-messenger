//! Protected local vote and directions for the exact prepared Direct card.
//! An approved vote allows only the bounded native preparation exchange.
use super::*;
use kilogram_identity::{DeviceIdentity, ScopedGrant, VerifiedScopedGrant};
use kilogram_protocol::{
    groups_v1::Signed,
    recovery_direct_v1::{RehearsalVote, Review, Role},
    recovery_route_v1::ReadKey,
};
use zeroize::{Zeroize, Zeroizing};

const CAP: usize = 12 * 1024;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct VotedDirection {
    pub signed: Signed<RehearsalVote>,
    pub direction: ReadKey,
}

impl VotedDirection {
    fn check(
        &self,
        review: &Review,
        role: Role,
        grant: &VerifiedScopedGrant,
        wall: u64,
    ) -> Result<()> {
        review
            .check_vote(role, grant, &self.signed, wall)
            .map_err(|_| invalid())?;
        Review::check_direction(&self.signed, &self.direction).map_err(|_| invalid())
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct StoredReview {
    pub review: Review,
    pub own: VotedDirection,
    publisher: Id,
    pub peer: Option<VotedDirection>,
}

impl StoredReview {
    pub fn new(review: Review, own: VotedDirection, publisher: Zeroizing<Id>) -> Self {
        Self {
            review,
            own,
            publisher: *publisher,
            peer: None,
        }
    }

    pub fn publisher(&self) -> Zeroizing<Id> {
        Zeroizing::new(self.publisher)
    }

    pub fn own_current(&self, wall: u64) -> bool {
        (self.own.signed.data.not_before..self.own.signed.data.expires).contains(&wall)
    }

    pub fn paired_current(&self, wall: u64) -> bool {
        self.own_current(wall)
            && self.peer.as_ref().is_some_and(|peer| {
                (peer.signed.data.not_before..peer.signed.data.expires).contains(&wall)
            })
    }
}

impl Drop for StoredReview {
    fn drop(&mut self) {
        self.publisher.zeroize();
    }
}

#[derive(Clone, Serialize)]
pub struct EditReview {
    pub scope: Scope,
    pub settings_generation: u64,
    pub wall: u64,
    pub action: ReviewEdit,
}

#[derive(Clone, Serialize)]
pub enum ReviewEdit {
    Approve { displayed: Id, record: StoredReview },
    Peer(VotedDirection),
}

pub struct ReviewBasis {
    pub review: Review,
    pub role: Role,
    pub grants: [VerifiedScopedGrant; 2],
}

impl ProposalSource {
    pub fn review_basis(&self) -> Result<Option<ReviewBasis>> {
        let Some(peer) = &self.observed else {
            return Ok(None);
        };
        let role = self.ready.proof.role();
        let local = self.outgoing.as_ref().map_or_else(
            || self.ready.proof.verified_grant(role).map_err(|_| invalid()),
            LocalProposal::grant,
        )?;
        let remote = ScopedGrant::decode(&peer.successor).map_err(|_| invalid())?;
        let grants = if role == Role::Coordinator {
            [local, remote]
        } else {
            [remote, local]
        };
        let review = Review::from_grants(
            &self.ready.proof.anchor().initial,
            peer.request,
            grants.each_ref(),
        )
        .map_err(|_| invalid())?;
        Ok(Some(ReviewBasis {
            review,
            role,
            grants,
        }))
    }
}

fn invalid() -> Error {
    Error::PolicyRejected("Direct recovery rehearsal proof changed")
}

pub(super) fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery rehearsal review/v1", &[slot]),
    )
}

impl RuntimeRepository {
    pub fn direct_recovery_review(&self, slot: u8) -> Result<Option<StoredReview>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| work.read_recovery_review(slot))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_recovery_review(&mut self, slot: u8) -> Result<Option<StoredReview>> {
        self.get(key(slot)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_recovery_review(
        &mut self,
        edit: &EditReview,
    ) -> Result<Option<StoredReview>> {
        let Scope::Direct { slot, .. } = edit.scope else {
            return Err(Error::OwnerMismatch);
        };
        if self.read_recovery_settings()?.generation != edit.settings_generation {
            return Err(Error::Conflict);
        }
        let source = self
            .proposal_source(edit.scope, edit.wall)?
            .ok_or(Error::OwnerMismatch)?;
        let basis = source.review_basis()?.ok_or(Error::OwnerMismatch)?;
        let local = basis.role.index();
        let remote = if basis.role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        let existing = self.read_recovery_review(slot)?;
        let next = match &edit.action {
            ReviewEdit::Approve { displayed, record } => {
                if *displayed
                    != basis
                        .review
                        .displayed(record.own.signed.data.decision)
                        .map_err(|_| invalid())?
                    || record.review != basis.review
                    || record.peer.is_some()
                    || record.publisher == [0; 32]
                    || record.own.direction.record_key()
                        != DeviceIdentity::from_secret_bytes(record.publisher)
                            .device_id()
                            .as_bytes()
                    || source
                        .ready
                        .proof
                        .routes()
                        .iter()
                        .any(|key| record.own.direction.shares_material(key))
                {
                    return Err(Error::Conflict);
                }
                record
                    .own
                    .check(&basis.review, basis.role, &basis.grants[local], edit.wall)?;
                if let Some(mut already) = existing {
                    if already.review != record.review
                        || already.publisher != record.publisher
                        || already.own.direction != record.own.direction
                    {
                        return Err(Error::Conflict);
                    }
                    if already.own.signed == record.own.signed {
                        return Ok(None);
                    }
                    if edit.wall < already.own.signed.data.expires
                        || already.own.signed.data.decision.checked_add(1)
                            != Some(record.own.signed.data.decision)
                    {
                        return Err(Error::Conflict);
                    }
                    already.own = record.own.clone();
                    already
                } else {
                    if record.own.signed.data.decision != 1 {
                        return Err(Error::Conflict);
                    }
                    record.clone()
                }
            }
            ReviewEdit::Peer(peer) => {
                let mut existing = existing.ok_or(Error::OwnerMismatch)?;
                if existing.review != basis.review
                    || existing.own.direction.shares_material(&peer.direction)
                    || source
                        .ready
                        .proof
                        .routes()
                        .iter()
                        .any(|key| peer.direction.shares_material(key))
                {
                    return Err(Error::Conflict);
                }
                existing
                    .own
                    .check(&basis.review, basis.role, &basis.grants[local], edit.wall)?;
                peer.check(
                    &basis.review,
                    remote,
                    &basis.grants[remote.index()],
                    edit.wall,
                )?;
                if let Some(retained) = &existing.peer {
                    if retained == peer {
                        return Ok(None);
                    }
                    if retained.direction != peer.direction
                        || peer.signed.data.decision <= retained.signed.data.decision
                    {
                        return Err(Error::Conflict);
                    }
                }
                existing.peer = Some(peer.clone());
                existing
            }
        };
        Ok(Some(next))
    }

    pub(in crate::vault::indexed_dialog) fn apply_recovery_review(
        &mut self,
        edit: &EditReview,
    ) -> Result<()> {
        let Some(value) = self.check_recovery_review(edit)? else {
            return Ok(());
        };
        let Scope::Direct { slot, .. } = edit.scope else {
            return Err(Error::OwnerMismatch);
        };
        let bytes = Zeroizing::new(runtime2::packed(&value, CAP)?);
        self.put(key(slot)?, &bytes, (CAP - bytes.len()) as u64, true)
    }
}
