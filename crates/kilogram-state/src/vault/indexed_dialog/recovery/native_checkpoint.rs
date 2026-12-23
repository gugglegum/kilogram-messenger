//! Protected progress for one exact native opening. The application-specific
//! round bytes are interpreted only by the serial Owner, never by IPC.
use super::*;
use kilogram_protocol::{
    groups_v1::{self as wire, Signed},
    recovery_direct_v1::{Aborted, Consent, NativeOpening, Opened, RehearsalStatus, Role},
};
use zeroize::{Zeroize, Zeroizing};

mod observed_refusal;
pub use observed_refusal::{ObservedProvisionalRefusal, SaveObservedProvisionalRefusal};

const CAP: usize = 320 * 1024;
pub(in crate::vault::indexed_dialog) const OPERATION_LIMIT: usize = CAP + 2048;

#[derive(Clone, Serialize, Deserialize)]
pub struct NativeCheckpoint {
    pub opening: NativeOpening,
    pub approved: [Option<Signed<Opened>>; 2],
    pub agreed_epochs: Option<[Id; 2]>,
    /// Both final decisions are durable. Only the exact successor lookup is enabled.
    pub final_readout: Option<NativeFinalReadout>,
    /// Strictly local protected round state. Outbound frames use a distinct
    /// fixed public representation without providers or private keys.
    pub round: Vec<u8>,
}

impl Drop for NativeCheckpoint {
    fn drop(&mut self) {
        self.round.zeroize();
    }
}

impl NativeCheckpoint {
    pub fn stamp(&self) -> Result<Id> {
        let body = Zeroizing::new(runtime2::packed(self, CAP)?);
        Ok(wire::digest(b"kg/vault/direct-native-rehearsal/v1", &body))
    }
}

#[derive(Clone, Serialize)]
pub struct SaveNativeCheckpoint {
    pub scope: Scope,
    pub expected: Option<Id>,
    pub settings_generation: u64,
    pub wall: u64,
    pub value: NativeCheckpoint,
    /// Only a fresh authenticated peer statement of absence may replace a
    /// one-signature opening for which no native frame has been saved.
    pub empty_peer: Option<Signed<RehearsalStatus>>,
}

fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed direct native rehearsal/v1", &[slot]),
    )
}

impl RuntimeRepository {
    pub fn direct_native_checkpoint(&self, slot: u8) -> Result<Option<NativeCheckpoint>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| work.read_native_checkpoint(slot))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_native_checkpoint(&mut self, slot: u8) -> Result<Option<NativeCheckpoint>> {
        self.get(key(slot)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_native_checkpoint(
        &mut self,
        save: &SaveNativeCheckpoint,
    ) -> Result<bool> {
        let Scope::Direct { slot, .. } = save.scope else {
            return Err(Error::OwnerMismatch);
        };
        if self.read_recovery_settings()?.generation != save.settings_generation
            || self.observe_provisional_refusal(slot)?.is_some()
        {
            return Err(Error::Conflict);
        }
        let source = self
            .proposal_source(save.scope, save.wall)?
            .ok_or(Error::OwnerMismatch)?;
        let basis = source.review_basis()?.ok_or(Error::OwnerMismatch)?;
        let stored = self
            .read_recovery_review(slot)?
            .ok_or(Error::OwnerMismatch)?;
        if stored.review != basis.review || !stored.paired_current(save.wall) {
            return Err(Error::PolicyRejected(
                "Direct recovery rehearsal permission changed",
            ));
        }
        let remote = stored.peer.as_ref().ok_or(Error::OwnerMismatch)?;
        let local = basis.role.index();
        let votes = if local == 0 {
            [&stored.own.signed, &remote.signed]
        } else {
            [&remote.signed, &stored.own.signed]
        };
        if let Some(final_readout) = &save.value.final_readout {
            self.validate_native_readout(slot, &save.value, final_readout, &basis, &stored, save.wall)?;
        }
        let prior = self.read_native_checkpoint(slot)?;
        if let Some(prior) = &prior {
            let stamp = prior.stamp()?;
            if stamp == save.value.stamp()? {
                return Ok(false);
            }
            if save.expected != Some(stamp) {
                return Err(Error::Conflict);
            }
            if prior.agreed_epochs.is_some() && prior.agreed_epochs != save.value.agreed_epochs {
                return Err(Error::Conflict);
            }
            if prior.opening != save.value.opening {
                let remote = if local == 0 {
                    Role::Partner
                } else {
                    Role::Coordinator
                };
                let empty = save.empty_peer.as_ref().ok_or(Error::Conflict)?;
                if empty.data.opening.is_some()
                    || empty.data.paired
                    || empty.data.session.subject.role != remote
                    || prior.approved[remote.index()].is_some()
                    || !prior.round.is_empty()
                    || save.value.approved[remote.index()].is_some()
                    || !save.value.round.is_empty()
                {
                    return Err(Error::Conflict);
                }
                basis
                    .review
                    .verify_rehearsal_status(
                        &empty.data.session,
                        empty,
                        &basis.grants[remote.index()],
                    )
                    .map_err(|_| Error::PolicyRejected("Direct recovery opening status changed"))?;
                save.value
                    .opening
                    .check_session(&basis.review, &empty.data.session)
                    .and_then(|_| save.value.opening.check_votes(&basis.review, votes))
                    .map_err(|_| Error::PolicyRejected("Direct recovery opening changed"))?;
            } else if save.empty_peer.is_some()
                || prior
                    .approved
                    .iter()
                    .zip(&save.value.approved)
                    .any(|(before, after)| before.is_some() && before != after)
            {
                return Err(Error::Conflict);
            }
            // Renewal preserves the exact earlier Opening. The newly
            // current directions and identities must be the same.
            if save.value.opening.directions != votes.map(|vote| vote.data.direction) {
                return Err(Error::Conflict);
            }
        } else {
            if save.expected.is_some() || save.empty_peer.is_some() {
                return Err(Error::Conflict);
            }
            save.value
                .opening
                .check_votes(&basis.review, votes)
                .map_err(|_| Error::PolicyRejected("Direct recovery opening changed"))?;
        }
        if save.value.approved[local].is_none()
            || (!save.value.round.is_empty() && save.value.approved[1 - local].is_none())
            || save.value.agreed_epochs.is_some_and(|epochs| {
                save.value.round.is_empty()
                    || epochs[0] == epochs[1]
                    || epochs
                        .iter()
                        .any(|epoch| *epoch == [0; 32] || basis.review.prior.epochs.contains(epoch))
            })
        {
            return Err(Error::Conflict);
        }
        for role in [Role::Coordinator, Role::Partner] {
            let index = role.index();
            if let Some(approval) = &save.value.approved[index] {
                save.value
                    .opening
                    .verify_opened(&basis.review, approval, role, &basis.grants[index])
                    .map_err(|_| Error::PolicyRejected("Direct recovery opening proof changed"))?;
            }
        }
        save.value.stamp()?;
        Ok(true)
    }

    pub(super) fn remove_native_checkpoint(&mut self, slot: u8) -> Result<()> {
        self.remove(key(slot)?)?;
        self.remove_provisional_route(slot)?;
        self.clear_provisional_refusal(slot)
    }

    pub(in crate::vault::indexed_dialog) fn save_native_checkpoint(
        &mut self,
        save: &SaveNativeCheckpoint,
    ) -> Result<()> {
        if !self.check_native_checkpoint(save)? {
            return Ok(());
        }
        let Scope::Direct { slot, .. } = save.scope else {
            return Err(Error::OwnerMismatch);
        };
        let raw = Zeroizing::new(runtime2::packed(&save.value, CAP)?);
        self.put(key(slot)?, &raw, (CAP - raw.len()) as u64, true)?;
        if let Some(selected) = &save.value.final_readout {
            let stamp = wire::digest(b"kg/vault/direct-native-rehearsal/v1", &raw);
            self.write_provisional_route(slot, stamp, selected)?;
        }
        Ok(())
    }
}

// Protected NativeCheckpoint sidecar. Retention and serializable evidence are
// distinct from the ordinary peer Prepared phase.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativeFinalReadout {
    pub selection: Selection,
    pub consents: [Signed<Consent>; 2],
    pub archive: [Signed<kilogram_protocol::recovery_direct_v1::ArchiveVote>; 2],
    pub salt: Id,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn validate_native_readout(
        &mut self,
        slot: u8,
        checkpoint: &NativeCheckpoint,
        proofs: &NativeFinalReadout,
        basis: &ReviewBasis,
        review: &StoredReview,
        wall: u64,
    ) -> Result<()> {
        let requested = &proofs.selection.intent;
        let local = basis.role.index();
        if proofs.selection.slot != slot
            || checkpoint.agreed_epochs != Some(requested.next_epochs)
            || checkpoint.approved.iter().any(Option::is_none)
            || checkpoint.opening.review != basis.review.digest().map_err(|_| Error::Conflict)?
            || review.review != basis.review
            || !review.paired_current(wall)
        {
            return Err(Error::Conflict);
        }
        let remote = review.peer.as_ref().ok_or(Error::OwnerMismatch)?;
        let mut rehearsals = [&review.own.signed, &remote.signed];
        if local != 0 { rehearsals.swap(0, 1); }
        let verified = basis.review.final_intent(
            basis.grants.each_ref(), proofs.archive.each_ref(), rehearsals, requested.next_epochs, wall,
        ).map_err(|_| Error::Conflict)?;
        if &verified != requested
            || self.direct_history_commitment(slot, &requested.prior, proofs.salt)?
                != proofs.archive[local].data.bound
        {
            return Err(Error::Conflict);
        }
        let mut selected = Cutover::select(basis.role, &requested.prior, &proofs.selection)?;
        for (consent, role) in proofs.consents.iter().zip([Role::Coordinator, Role::Partner]) {
            if consent.data.subject.role != role { return Err(Error::Conflict); }
            selected.refresh_consent(consent.clone(), wall)?;
        }
        Ok(())
    }
}

// A small protected route projection. The discovery loop does not need to
// read, allocate or decode the two stored native providers on every poll.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ProvisionalRoute {
    pub checkpoint: Id,
    pub subject: kilogram_protocol::recovery_direct_v1::Subject,
    pub prior: Id,
    pub role: Role,
    pub directions: [kilogram_protocol::recovery_route_v1::ReadKey; 2],
}

const ROUTE_CAP: usize = 1024;

fn route_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed direct provisional lookup/v1", &[slot]),
    )
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_provisional_route(&mut self, slot: u8) -> Result<Option<ProvisionalRoute>> {
        self.get(route_key(slot)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), ROUTE_CAP))
            .transpose()
    }

    fn write_provisional_route(&mut self, slot: u8, checkpoint: Id, value: &NativeFinalReadout) -> Result<()> {
        let review = self
            .read_recovery_review(slot)?
            .ok_or(Error::OwnerMismatch)?;
        let peer = review.peer.as_ref().ok_or(Error::OwnerMismatch)?;
        let role = review.own.signed.data.role;
        let mut directions = [review.own.direction.clone(), peer.direction.clone()];
        if role != Role::Coordinator {
            directions.swap(0, 1);
        }
        let intent = &value.selection.intent;
        let selected = Cutover::select(role, &intent.prior, &value.selection)?;
        let subject = selected.local_subject()?;
        for (index, direction) in directions.iter().enumerate() {
            if direction.commitment().ok() != Some(intent.next_routes[index]) {
                return Err(Error::Conflict);
            }
        }
        let stored = ProvisionalRoute {
            checkpoint,
            subject,
            prior: intent.prior.pair,
            role,
            directions,
        };
        let raw = Zeroizing::new(runtime2::packed(&stored, ROUTE_CAP)?);
        self.put(route_key(slot)?, &raw, 0, true)
    }

    fn remove_provisional_route(&mut self, slot: u8) -> Result<()> {
        let key = route_key(slot)?;
        if self.get(key)?.is_some() {
            self.remove(key)?;
        }
        Ok(())
    }
}

impl RuntimeRepository {
    pub fn provisional_direct_cancellation(
        &self, scope: Scope,
    ) -> Result<Option<(Id, kilogram_protocol::recovery_direct_v1::Subject, Option<Signed<Aborted>>)>> {
        let Scope::Direct { slot, pair, generation } = scope else { return Ok(None); };
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            if !work.read_recovery_settings()?.permitted(scope) || work.read_cutover(slot)?.is_some() {
                return Ok(None);
            }
            let Some(route) = work.read_provisional_route(slot)? else { return Ok(None); };
            let ready = work.exact_direct_preparation(slot, pair, generation)?.ok_or(Error::OwnerMismatch)?;
            if route.prior != pair || route.role != ready.role() || route.subject.role != route.role
                || generation.checked_add(1) != Some(route.subject.generation) || route.checkpoint == [0; 32]
            {
                return Err(Error::Conflict);
            }
            let subject = route.subject;
            let stamp = route.checkpoint;
            let peer_refusal = work.observe_provisional_refusal(slot)?;
            if peer_refusal.as_ref().is_some_and(|known| known.checkpoint != stamp) {
                return Err(Error::Integrity("unmatched provisional Direct refusal"));
            }
            Ok(Some((stamp, subject, peer_refusal.map(|known| known.proof))))
        })
    }
}
