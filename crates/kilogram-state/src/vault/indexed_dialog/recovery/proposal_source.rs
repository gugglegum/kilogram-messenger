//! Resolve current protected preparation. The digest, local keys and other
//! descriptors are service-internal. No desktop projection carries these.
use super::proposal::LocalProposal;
use super::*;

pub struct ProposalSource {
    pub ready: ReadyDirect,
    pub retained_keys: Option<crate::indexed_dialog::ScopedPairKeys>,
    pub outgoing: Option<LocalProposal>,
    pub observed: Option<PeerCandidate>,
}

impl RuntimeRepository {
    pub fn direct_recovery_proposal_source(
        &self,
        scope: Scope,
        wall: u64,
    ) -> Result<Option<ProposalSource>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| work.proposal_source(scope, wall))
    }

    pub fn direct_recovery_incoming_source(
        &self,
        pair: Id,
        generation: u64,
        wall: u64,
    ) -> Result<Option<(Scope, ProposalSource)>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| {
            let settings = work.read_recovery_settings()?;
            if !settings.enabled || wall < work.account_profile()?.wall_high_water {
                return Ok(None);
            }
            let mut matching = settings.grants.iter().filter(|scope| {
                matches!(scope, Scope::Direct { pair: pinned, generation: prior, .. }
                    if pinned == &pair && prior.checked_add(1) == Some(generation))
            });
            let Some(&scope) = matching.next() else {
                return Ok(None);
            };
            if matching.next().is_some() {
                return Err(Error::Integrity("ambiguous Direct recovery proposal"));
            }
            let Scope::Direct { slot, .. } = scope else { return Err(Error::OwnerMismatch); };
            if work.observe_provisional_refusal(slot)?.is_some() {
                return Ok(None);
            }
            Ok(work
                .proposal_source(scope, wall)?
                .map(|source| (scope, source)))
        })
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn proposal_source(&mut self, scope: Scope, wall: u64) -> Result<Option<ProposalSource>> {
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = scope
        else {
            return Err(Error::OwnerMismatch);
        };
        if self.root.layout != RootLayout::RuntimeRecovery20
            || !self.read_recovery_settings()?.allows(scope)
            || wall < self.account_profile()?.wall_high_water
            || self.read_cutover(slot)?.is_some()
        {
            return Ok(None);
        }
        let Some(proof) = self.exact_direct_preparation(slot, pair, generation)? else {
            return Ok(None);
        };
        let (descriptor, retained_keys) =
            if let Some(row) = self.read_live_direct_preparation(slot)? {
                if row.proof != proof {
                    return Err(Error::Conflict);
                }
                let progress = self.read_progress(slot)?.ok_or(Error::OwnerMismatch)?;
                progress.check_complete(&row)?;
                (row.descriptor, Some(progress.own_scoped_keys()))
            } else {
                let metadata = self.recovered_metadata()?.ok_or(Error::OwnerMismatch)?;
                let floor = proof.anchor().initial.floors[proof.role().index()];
                let descriptor = metadata
                    .descriptors()
                    .iter()
                    .find(|row| {
                        row.scope == floor.scope
                            && &row.authority == floor.authority.as_bytes()
                            && row.device_revision == floor.revision
                    })
                    .ok_or(Error::OwnerMismatch)?
                    .clone();
                proof.validate_descriptor(&descriptor)?;
                (descriptor, None)
            };
        let outgoing = self.read_local_proposal(slot)?;
        if let Some(outgoing) = &outgoing {
            outgoing.check(&proof)?;
        }
        let observed = self.read_peer_candidate(slot)?;
        if let Some(observed) = &observed {
            observed.check(&proof)?;
        }
        Ok(Some(ProposalSource {
            ready: ReadyDirect { proof, descriptor },
            retained_keys,
            outgoing,
            observed,
        }))
    }
}
