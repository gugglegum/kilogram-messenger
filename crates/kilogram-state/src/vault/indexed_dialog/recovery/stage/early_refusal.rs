//! Cancellation after both final choices became durable but
//! before this Owner saved Prepared. This Work is not wired into dispatch.
//! An earlier cancellation needs a separate exact review tombstone.
use super::*;

#[derive(Clone, Serialize)]
pub struct CancelProvisionalDirectFinal {
    pub scope: Scope,
    pub settings_generation: u64,
    pub checkpoint: Id,
    pub displayed: Subject,
    pub wall: u64,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn checked_cancel_provisional_final(
        &mut self,
        work: &CancelProvisionalDirectFinal,
    ) -> Result<Option<(Cutover, TerminalRefusal)>> {
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = work.scope
        else {
            return Err(Error::OwnerMismatch);
        };
        let settings = self.read_recovery_settings()?;
        if settings.generation != work.settings_generation
            || !settings.permitted(work.scope)
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected(
                "Direct recovery cancellation no longer current",
            ));
        }
        if let Some(selected) = self.read_cutover(slot)? {
            let result = self
                .read_terminal_refusal(&selected)?
                .ok_or(Error::Conflict)?;
            if selected.prepared(selected.local_role()).is_none()
                && result.cancelled_checkpoint == Some(work.checkpoint)
                && result.local.data.subject == work.displayed
                && selected.intent().prior.pair == pair
                && selected.intent().prior.generation == generation
            {
                return Ok(None);
            }
            return Err(Error::Conflict);
        }

        let checkpoint = self
            .read_native_checkpoint(slot)?
            .ok_or(Error::OwnerMismatch)?;
        let projection = checkpoint
            .final_readout
            .as_ref()
            .ok_or(Error::OwnerMismatch)?;
        let intent = &projection.selection.intent;
        if checkpoint.stamp()? != work.checkpoint
            || projection.selection.slot != slot
            || checkpoint.agreed_epochs != Some(intent.next_epochs)
            || intent.prior.pair != pair
            || intent.prior.generation != generation
        {
            return Err(Error::Conflict);
        }
        let retained = self
            .exact_direct_preparation(slot, pair, generation)?
            .ok_or(Error::OwnerMismatch)?;
        let role = retained.role();
        let review = self
            .read_recovery_review(slot)?
            .ok_or(Error::OwnerMismatch)?;
        let peer = review.peer.as_ref().ok_or(Error::OwnerMismatch)?;
        if review.review.digest().map_err(|_| invalid())? != checkpoint.opening.review
            || review.own.signed.data.role != role
            || peer.signed.data.role == role
        {
            return Err(Error::Conflict);
        }
        let keys = if let Some(proposal) = self.read_local_proposal(slot)? {
            proposal.check(&retained)?;
            proposal.keys()
        } else {
            let progress = self.read_progress(slot)?.ok_or(Error::OwnerMismatch)?;
            let row = self
                .read_live_direct_preparation(slot)?
                .ok_or(Error::OwnerMismatch)?;
            if row.proof != retained {
                return Err(Error::Conflict);
            }
            progress.check_complete(&row)?;
            progress.own_scoped_keys()
        };
        let mut selected =
            Cutover::select(role, &retained.anchor().initial, &projection.selection)?;
        let checked = selected.checked(&retained.anchor().initial)?;
        if checked.subject(role) != work.displayed {
            return Err(Error::Conflict);
        }
        // Historical choices prove which readout may be retained. Do not
        // renew them or require old wall-clock validity for a local refusal.
        for (consent, role) in projection
            .consents
            .iter()
            .zip([Role::Coordinator, Role::Partner])
        {
            checked
                .verify_consent(consent, role, consent.data.not_before, 1)
                .map_err(|_| invalid())?;
        }
        let signer = keys.signing();
        let local = checked.aborted(&signer, role).map_err(|_| invalid())?;
        selected.record_abort(local.clone())?;
        let peer_refusal = self.observe_provisional_refusal(slot)?;
        if let Some(known) = &peer_refusal {
            if known.checkpoint != work.checkpoint {
                return Err(Error::Integrity("unmatched provisional Direct refusal"));
            }
            selected.record_abort(known.proof.clone())?;
        }
        let mut directions = [review.own.direction.clone(), peer.direction.clone()];
        if role != Role::Coordinator {
            directions.swap(0, 1);
        }
        let terminal = TerminalRefusal {
            session_key: signer.secret_bytes(),
            publisher: *review.publisher(),
            directions,
            local,
            peer: peer_refusal.map(|known| known.proof),
            cancelled_checkpoint: Some(work.checkpoint),
        };
        terminal.check(&selected)?;
        Ok(Some((selected, terminal)))
    }

    pub(in crate::vault::indexed_dialog) fn check_cancel_provisional_direct_final(
        &mut self,
        work: &CancelProvisionalDirectFinal,
    ) -> Result<()> {
        self.checked_cancel_provisional_final(work).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn cancel_provisional_direct_final(
        &mut self,
        work: &CancelProvisionalDirectFinal,
    ) -> Result<()> {
        let Some((selected, terminal)) = self.checked_cancel_provisional_final(work)? else {
            return Ok(());
        };
        let slot = selected.slot();
        let raw = Zeroizing::new(runtime2::packed(&terminal, REFUSAL_CAP)?);
        // No local Prepared was emitted from NativeCheckpoint. Going through
        // this Work cannot release any already durable Prepared provider.
        self.remove_native_checkpoint(slot)?;
        self.write_cutover(&selected, work.wall)?;
        self.put(
            terminal_refusal_key(slot)?,
            &raw,
            (REFUSAL_CAP - raw.len()) as u64,
            true,
        )
    }
}
