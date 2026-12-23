//! Replace the completed recovery control state only after the current two
//! ordinary lanes have admitted the successor. Retain the terminal proof
//! without retaining the retired discovery publisher or a second workspace.
use super::*;
use kilogram_protocol::{groups_v1, recovery_direct_v1::Subject};

const TERMINAL_CAP: usize = 3 * SELECTED_DIRECT_BYTES + 512;
type Terminals = groups_v1::Limited<Cutover, 3>;

fn terminal_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS { return Err(Error::OwnerMismatch); }
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery completed generations/v1", &[slot]))
}

impl RuntimeRepository {
    pub fn direct_recovery_generation_floor(&self, slot: u8) -> Result<u64> {
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(0); }
        self.read_groups(|work| work.direct_recovery_generation_floor(slot))
    }

    /// Same predecessor identity through live readback and authorized retirement
    /// of its control workspace. This projection does not re-enable a route.
    pub fn direct_recovery_installed_phase(
        &self,
        slot: u8,
        before: &kilogram_protocol::recovery_direct_v1::Predecessor,
    ) -> Result<Option<CutoverPhase>> {
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            if let Some(selected) = work.read_cutover(slot)?
                && &selected.intent().prior == before
            {
                return Ok(match selected.phase() {
                    current @ (CutoverPhase::LocalCommitted | CutoverPhase::BothCommitted) => Some(current),
                    _ => None,
                });
            }
            Ok(work.direct_recovery_terminals(slot)?.iter()
                .any(|value| &value.intent().prior == before).then_some(CutoverPhase::BothCommitted))
        })
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn direct_recovery_terminals(&mut self, slot: u8) -> Result<Terminals> {
        let values = self.get(terminal_key(slot)?)?.map_or_else(
            || Ok(Terminals::default()),
            |raw| runtime2::unpack(&raw, TERMINAL_CAP),
        )?;
        if values.windows(2).any(|pair| pair[0].generation() >= pair[1].generation())
            || values.iter().any(|value| value.slot() != slot || value.phase() != CutoverPhase::BothCommitted)
        {
            return Err(Error::Integrity("completed Direct recovery order"));
        }
        for value in values.iter() {
            value.verify()?;
        }
        Ok(values)
    }

    pub(super) fn direct_recovery_generation_floor(&mut self, slot: u8) -> Result<u64> {
        Ok(self.direct_recovery_terminals(slot)?.last().map_or(0, Cutover::generation))
    }

    // Owner independently holds a current ordinary lease on this two-lane
    // pair while recording explicit new preparation. Vault validates the
    // installed counterpart before it removes any terminal control row.
    pub(super) fn check_reprepare_completed_direct(
        &mut self, permission: &PreparationPermission, selected: Subject,
    ) -> Result<Cutover> {
        let slot = permission.slot;
        let current = self.read_cutover(slot)?.ok_or(Error::OwnerMismatch)?;
        let PreparationTarget::Scoped(address) = permission.target else { return Err(Error::OwnerMismatch); };
        if current.phase() != CutoverPhase::BothCommitted || current.local_subject()? != selected
            || current.generation() <= self.direct_recovery_generation_floor(slot)?
            || self.read_direct_recovery_stage(&current)?.is_none()
            || self.read_native_checkpoint(slot)?.is_some()
            || self.read_provisional_route(slot)?.is_some()
        {
            return Err(Error::PolicyRejected("Direct recovery requires durable bilateral result"));
        }
        let first = scoped_contacts::ScopedSlot::from_ordinal(slot * 2).ok_or(Error::OwnerMismatch)?;
        let installed = self.root.contacts.as_ref().and_then(|row| row.scoped.as_ref())
            .ok_or(Error::OwnerMismatch)?.pair(first)?;
        if installed.card != address.card || installed.wire != address.wire || installed.scope != current.intent().prior.scope {
            return Err(Error::OwnerMismatch);
        }
        for lane in 0..2 {
            let tag = first.tag() + lane as u8;
            let head = self.rt_head(tag)?;
            if !head.active || head.blocked.is_some() || head.epoch != Some(permission.epochs[lane])
                || head.role as usize != permission.role.index() || head.context != address.wire[lane]
                || self.root.direct_recovery_frozen(tag) || self.scoped_authority_changed(tag)?
            {
                return Err(Error::PolicyRejected("ordinary successor permission changed"));
            }
        }
        self.check_direct_archive_capacity(slot)?;
        Ok(current)
    }

    pub(super) fn retire_completed_direct(&mut self, permission: &PreparationPermission, selected: Subject) -> Result<()> {
        let completed = self.check_reprepare_completed_direct(permission, selected)?;
        let slot = permission.slot;
        let old = &completed.intent().prior;
        let settings = self.read_recovery_settings()?;
        self.apply_recovery_settings(&Update { expected: settings.generation,
            edit: Edit::Scope { scope: Scope::Direct { slot, pair: old.pair, generation: old.generation }, allowed: false },
        })?;
        let mut terminals = self.direct_recovery_terminals(slot)?;
        terminals.push(completed).map_err(|_| Error::Quota)?;
        let raw = Zeroizing::new(runtime2::packed(&terminals, TERMINAL_CAP)?);
        self.put(terminal_key(slot)?, &raw, (TERMINAL_CAP - raw.len()) as u64, true)?;
        for key in [stage::key(slot)?, proposal::key(slot)?, peer_proposal::key(slot)?, review::key(slot)?,
            selection_key(slot)?, prepared_key(slot)?]
        {
            if self.get(key)?.is_some() { self.remove(key)?; }
        }
        if self.read_progress(slot)?.is_some() {
            self.remove_preparation_progress(slot)?;
        }
        self.advance_scoped_metadata()
    }
}
