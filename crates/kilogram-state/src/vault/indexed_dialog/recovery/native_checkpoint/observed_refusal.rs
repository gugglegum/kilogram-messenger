//! Protected observation on the unpromoted side of an exact successor
//! exchange. Receiving a refusal does not authorize the local decision.
use super::*;

const OBSERVED_REFUSAL_CAP: usize = 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct ObservedProvisionalRefusal {
    pub checkpoint: Id,
    pub proof: Signed<Aborted>,
}

#[derive(Clone, Serialize)]
pub struct SaveObservedProvisionalRefusal {
    pub scope: Scope,
    pub settings_generation: u64,
    pub wall: u64,
    pub value: ObservedProvisionalRefusal,
}

fn observed_refusal_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS { return Err(Error::OwnerMismatch); }
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery observed provisional refusal/v1", &[slot]))
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog::recovery) fn observe_provisional_refusal(&mut self, slot: u8) -> Result<Option<ObservedProvisionalRefusal>> {
        self.get(observed_refusal_key(slot)?)?.map(|raw| runtime2::unpack(&raw, OBSERVED_REFUSAL_CAP)).transpose()
    }

    pub(super) fn clear_provisional_refusal(&mut self, slot: u8) -> Result<()> {
        let destination = observed_refusal_key(slot)?;
        if self.get(destination)?.is_some() { self.remove(destination)?; }
        Ok(())
    }

    fn checked_observed_provisional_refusal(&mut self, operation: &SaveObservedProvisionalRefusal) -> Result<Option<u8>> {
        let Scope::Direct { slot, pair, generation } = operation.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != operation.settings_generation || !settings.allows(operation.scope)
            || operation.wall < self.account_profile()?.wall_high_water || self.read_cutover(slot)?.is_some()
        {
            return Err(Error::PolicyRejected("Direct recovery provisional readout no longer current"));
        }
        let pending = self.read_native_checkpoint(slot)?.ok_or(Error::OwnerMismatch)?;
        let exact = pending.final_readout.as_ref().ok_or(Error::OwnerMismatch)?;
        let retained = self.exact_direct_preparation(slot, pair, generation)?.ok_or(Error::OwnerMismatch)?;
        if pending.stamp()? != operation.value.checkpoint || exact.selection.slot != slot {
            return Err(Error::Conflict);
        }
        let selected = Cutover::select(retained.role(), &retained.anchor().initial, &exact.selection)?;
        let remote = if selected.local_role() == Role::Coordinator { Role::Partner } else { Role::Coordinator };
        selected.checked(&retained.anchor().initial)?.verify_abort(&operation.value.proof, remote).map_err(|_| Error::PolicyRejected("invalid provisional Direct refusal"))?;
        if let Some(known) = self.observe_provisional_refusal(slot)? {
            return if known.checkpoint == operation.value.checkpoint && known.proof == operation.value.proof {
                Ok(None)
            } else { Err(Error::Conflict) };
        }
        Ok(Some(slot))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_provisional_refusal(&mut self, operation: &SaveObservedProvisionalRefusal) -> Result<()> {
        self.checked_observed_provisional_refusal(operation).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_provisional_refusal(&mut self, operation: &SaveObservedProvisionalRefusal) -> Result<()> {
        let Some(slot) = self.checked_observed_provisional_refusal(operation)? else { return Ok(()); };
        let raw = runtime2::packed(&operation.value, OBSERVED_REFUSAL_CAP)?;
        self.put(observed_refusal_key(slot)?, &raw, (OBSERVED_REFUSAL_CAP - raw.len()) as u64, true)
    }
}
