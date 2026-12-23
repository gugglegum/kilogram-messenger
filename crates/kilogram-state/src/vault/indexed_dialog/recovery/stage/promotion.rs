//! Promote the exact approved rehearsal to a durable Prepared stage.
//! The caller remains in the serial Owner turn. No active lane is installed.
// Intended as a child of recovery/stage.rs, sharing its checked projections.
use super::*;
use kilogram_protocol::recovery_direct_v1::{Consent, FinalChoicesRetained, Prepared, Role};

#[derive(Clone, Serialize)]
pub enum NativePeerEvidence {
    Retained(Signed<FinalChoicesRetained>),
    Prepared(Signed<Prepared>),
}

#[derive(Clone, Serialize)]
pub struct PromoteNative {
    pub scope: Scope,
    pub settings_generation: u64,
    pub rehearsal: Id,
    pub local_history_salt: Id,
    pub archive: [Signed<kilogram_protocol::recovery_direct_v1::ArchiveVote>; 2],
    pub selection: Selection,
    pub consents: [Signed<Consent>; 2],
    pub peer_evidence: NativePeerEvidence,
    pub stage: Stage,
    pub wall: u64,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn checked_native_promotion(&mut self, work: &PromoteNative) -> Result<Option<Cutover>> {
        let Scope::Direct { slot, pair, generation } = work.scope else {
            return Err(Error::OwnerMismatch);
        };
        let requested = &work.selection.intent;
        if work.selection.slot != slot
            || requested.prior.pair != pair
            || requested.prior.generation != generation
        {
            return Err(Error::Conflict);
        }
        if let Some(selected) = self.read_cutover(slot)? {
            let existing = self.read_direct_recovery_stage(&selected)?.ok_or(Error::OwnerMismatch)?;
            return if selected.matches_selection(&work.selection) && existing.proof == work.stage.proof {
                Ok(None)
            } else {
                Err(Error::Conflict)
            };
        }
        if self.observe_provisional_refusal(slot)?.is_some() {
            return Err(Error::PolicyRejected("Direct recovery peer refused before preparation"));
        }
        let settings = self.read_recovery_settings()?;
        if !settings.allows(work.scope)
            || settings.generation != work.settings_generation
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("Direct recovery promotion no longer current"));
        }
        if self.read_live_direct_preparation(slot)?.is_some() {
            self.check_direct_archive_capacity(slot)?;
        }
        let current = self.proposal_source(work.scope, work.wall)?.ok_or(Error::OwnerMismatch)?;
        let basis = current.review_basis()?.ok_or(Error::OwnerMismatch)?;
        let local = basis.role.index();
        let rehearsal = self.read_native_checkpoint(slot)?.ok_or(Error::OwnerMismatch)?;
        if rehearsal.stamp()? != work.rehearsal
            || rehearsal.approved.iter().any(Option::is_none)
            || rehearsal.agreed_epochs != Some(requested.next_epochs)
            || rehearsal.opening.review != basis.review.digest().map_err(|_| invalid())?
        {
            return Err(Error::Conflict);
        }
        let votes = self.read_recovery_review(slot)?.ok_or(Error::OwnerMismatch)?;
        if votes.review != basis.review || !votes.paired_current(work.wall) {
            return Err(Error::Conflict);
        }
        let remote = votes.peer.as_ref().ok_or(Error::OwnerMismatch)?;
        let mut rehearsals = [&votes.own.signed, &remote.signed];
        if local != 0 {
            rehearsals.swap(0, 1);
        }
        let actual = basis.review.final_intent(
            basis.grants.each_ref(),
            work.archive.each_ref(),
            rehearsals,
            requested.next_epochs,
            work.wall,
        ).map_err(|_| invalid())?;
        if &actual != requested
            || self.direct_history_commitment(slot, &requested.prior, work.local_history_salt)?
                != work.archive[local].data.bound
        {
            return Err(Error::Conflict);
        }
        let mut cutover = Cutover::select(basis.role, &actual.prior, &work.selection)?;
        for (index, consent) in work.consents.iter().enumerate() {
            if consent.data.subject.role != [Role::Coordinator, Role::Partner][index] {
                return Err(Error::Conflict);
            }
            cutover.refresh_consent(consent.clone(), work.wall)?;
        }
        let verified = cutover.checked(&actual.prior)?;
        let peer_role = [Role::Coordinator, Role::Partner][1 - local];
        match &work.peer_evidence {
            NativePeerEvidence::Retained(proof) => verified.check_retained_choices(
                peer_role, proof, &work.selection.choice, work.consents.each_ref(), work.wall,
            ).map_err(|_| invalid())?,
            NativePeerEvidence::Prepared(proof) => {
                verified.verify_prepared(proof, peer_role).map_err(|_| invalid())?;
                cutover.record_prepared(proof.clone(), work.wall)?;
            }
        }
        work.stage.check(&verified, &cutover)?;
        if work.stage.data.routes.iter().any(|new| {
            current.ready.proof.routes().iter().any(|old| new.shares_material(old))
        }) {
            return Err(Error::PolicyRejected("Direct recovery requires new route directions"));
        }
        for lane in &work.stage.data.lanes {
            let permission = ParsedConsent2::parse(&lane.spec.consent).map_err(|_| invalid())?;
            if !(permission.interval().0..permission.interval().1).contains(&work.wall) {
                return Err(invalid());
            }
        }
        if !cutover.record_prepared(work.stage.proof.clone(), work.wall)? {
            return Err(Error::Integrity("First local Prepared disappeared"));
        }
        Ok(Some(cutover))
    }

    pub(in crate::vault::indexed_dialog) fn check_promote_direct_native(
        &mut self,
        work: &PromoteNative,
    ) -> Result<()> {
        self.checked_native_promotion(work).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_promote_direct_native(
        &mut self,
        work: &PromoteNative,
    ) -> Result<()> {
        let Some(cutover) = self.checked_native_promotion(work)? else {
            return Ok(());
        };
        self.remove_native_checkpoint(cutover.slot())?;
        self.write_prepared_stage(&cutover, &work.stage, work.wall)
    }
}
