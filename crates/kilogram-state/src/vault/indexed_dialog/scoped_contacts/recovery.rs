//! Installation after the same Work checked the exact retained authority,
//! current consent and both durable Prepared proofs.
use super::*;

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn install_recovery_successor(
        &mut self,
        candidate: &ScopedPairPrepare,
        keys: &ScopedPairKeys,
        lanes: &[ScopedAdvanceLane; 2],
        old_scoped: Option<(u64, [Id; 2])>,
        new_domains: [Id; 2],
        wall: u64,
    ) -> Result<()> {
        let first = candidate.first_slot()?;
        let binding = candidate.binding()?;
        if candidate.cutover.is_some() {
            return Err(Error::Conflict);
        }
        let own = binding
            .credential(candidate.local_role)
            .map_err(|_| Error::Conflict)?;
        if keys.signing().device_id() != own.certificate().device_id()
            || keys.encryption().public_key() != own.certificate().encryption_public_key()
            || keys.derivation_nonce == [0; 32]
        {
            return Err(Error::Conflict);
        }
        let (request_key, request) = prepare_request(candidate)?;
        if self.get(request_key)?.is_some() {
            return Err(Error::Conflict);
        }
        let prior_heads = if let Some((generation, epochs)) = old_scoped {
            let a = self.rt_head(first.tag())?;
            let b = self.rt_head(first.tag() + 1)?;
            if [a.epoch, b.epoch] != epochs.map(Some)
                || !a.active
                || !b.active
                || a.blocked.is_some()
                || b.blocked.is_some()
            {
                return Err(Error::Conflict);
            }
            let address = self
                .root
                .contacts
                .as_ref()
                .and_then(|entry| entry.scoped.as_ref())
                .ok_or(Error::OwnerMismatch)?
                .pair(first)?;
            if candidate.address() != *address {
                return Err(Error::OwnerMismatch);
            }
            self.detach_recovery_lanes(first, generation, epochs, new_domains)?;
            [a.generation, b.generation]
        } else {
            let roots = self
                .root
                .contacts
                .as_mut()
                .ok_or(Error::UnsupportedRuntimeProfile)?;
            roots
                .scoped
                .as_mut()
                .ok_or(Error::UnsupportedRuntimeProfile)?
                .register(
                    first.logical_slot(),
                    candidate.address(),
                    &roots.directory,
                    roots.context_quotas,
                )?;
            let recovery = roots
                .recovery
                .as_mut()
                .ok_or(Error::UnsupportedRuntimeProfile)?;
            for (index, domain) in new_domains.into_iter().enumerate() {
                if domain == [0; 32] || recovery.domain.contains(&Some(domain)) {
                    return Err(Error::Conflict);
                }
                recovery.domain[usize::from(first.ordinal()) + index] = Some(domain);
            }
            self.refresh_crypto()?;
            [0; 2]
        };
        let encoded = runtime2::packed(candidate, PAIR_METADATA_CAP)?;
        self.put(
            pending_key(first)?,
            &encoded,
            (PAIR_METADATA_CAP - encoded.len()) as u64,
            false,
        )?;
        let secrets = keys.encode();
        self.put(keys_key(first)?, secrets.as_slice(), 0, false)?;
        self.initialize_scoped_profiles(first, candidate)?;
        let peers = [
            binding.credential(0).map_err(|_| Error::Conflict)?,
            binding.credential(1).map_err(|_| Error::Conflict)?,
        ];
        for (index, lane) in lanes.iter().enumerate() {
            let slot = ScopedSlot::from_ordinal(first.ordinal() + index as u8)
                .ok_or(Error::OwnerMismatch)?;
            let c = slot.tag();
            if lane.spec.role != candidate.local_role
                || lane
                    .spec
                    .credentials
                    .iter()
                    .zip(&peers)
                    .any(|(raw, credential)| raw != credential.raw())
            {
                return Err(Error::Conflict);
            }
            let profile = self.scoped_profile(c)?;
            let mut initial =
                runtime2::RuntimeHead::new(candidate.intent.wire[index], candidate.local_role);
            initial.generation = prior_heads[index];
            let (profile, head) = lane.successor_state(&profile, &initial, wall)?;
            self.put_scoped_profile(slot, &profile)?;
            self.runtime_put_key(runtime2::key(c, b"head")?, &head, runtime2::HEAD_BYTES)?;
            self.runtime_put_key(runtime2::key(c, b"spec")?, &lane.spec, runtime2::SPEC_BYTES)?;
            let mut selected = lane.selection.clone();
            if candidate.local_role == 0 {
                selected.grant.clear();
                selected.proof.clear();
            }
            self.runtime_put_key(
                runtime2::key(c, b"selection")?,
                &selected,
                runtime2::SELECTION_BYTES,
            )?;
            self.runtime_put_key(
                runtime2::key(c, b"pre-native")?,
                &Some(&lane.pre_native),
                runtime2::PRE_NATIVE_BYTES,
            )?;
        }
        self.put(ready_key(first)?, &request.digest, 0, false)?;
        self.put(request_key, &request.encode(), 0, false)?;
        self.advance_scoped_metadata()
    }
}
