//! Pre-recovery preparation persists the exact account slot and is never
//! exported until its paired durable Ready proofs have been installed.
use super::preparation_progress::PreparationProgress;
use super::*;

const PENDING_BYTES: usize = 20 * 1024;
const SLOT_COUNT: usize = contacts::MAX_RELATIONSHIPS;

#[derive(Clone, Serialize)]
pub struct SaveProgress {
    pub slot: u8,
    pub expected: Option<Id>,
    pub permission: Option<Id>,
    pub next: Option<PreparationProgress>,
    pub ready: Option<ReadyDirect>,
    pub wall: u64,
}

fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= SLOT_COUNT {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery direct pending/v1", &[slot]),
    )
}

impl RuntimeRepository {
    pub fn direct_recovery_preparation_progress(
        &self,
        slot: u8,
    ) -> Result<Option<PreparationProgress>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| work.read_progress(slot))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_progress(&mut self, slot: u8) -> Result<Option<PreparationProgress>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        let progress: Option<PreparationProgress> = self
            .get(key(slot)?)?
            .map(|raw| runtime2::unpack(&raw, PENDING_BYTES))
            .transpose()?;
        if progress.as_ref().is_some_and(|row| row.slot() != slot) {
            return Err(Error::Integrity("recovery preparation slot mismatch"));
        }
        Ok(progress)
    }

    pub(super) fn remove_preparation_progress(&mut self, slot: u8) -> Result<()> {
        self.remove(key(slot)?)
    }

    fn check_progress_source(&mut self, progress: &PreparationProgress) -> Result<()> {
        let target = progress.target();
        let first = progress.slot().checked_mul(2).ok_or(Error::OwnerMismatch)?;
        let (position, address) = match target {
            PreparationTarget::Legacy(address) => {
                let profile = self.account_profile()?;
                let retained = profile
                    .directory
                    .relationships
                    .get(usize::from(progress.slot()))
                    .ok_or(Error::OwnerMismatch)?;
                if retained.id != address.card
                    || retained.contexts != address.wire
                    || !retained.active
                    || retained.retired
                    || retained.renewing
                    || !retained.irreversible
                {
                    return Err(Error::Conflict);
                }
                (first, address)
            }
            PreparationTarget::Scoped(address) => {
                let basis = self.scoped_advance_basis(contacts::ContextRef {
                    relationship: address.card,
                    context: address.wire[0],
                })?;
                if basis.scope != progress.carrier().terms.scope
                    || basis.wire != progress.carrier().terms.lanes
                    || basis.epochs != progress.carrier().terms.epochs
                    || usize::from(basis.local_role) != progress.role().index()
                {
                    return Err(Error::Conflict);
                }
                progress.check_scoped_floors(basis.known)?;
                (
                    scoped_contacts::ScopedSlot::from_ordinal(first)
                        .ok_or(Error::OwnerMismatch)?
                        .tag(),
                    address,
                )
            }
        };
        for lane in 0..2 {
            let head = self.rt_head(position + lane as u8)?;
            if !head.active
                || head.blocked.is_some()
                || head.context != address.wire[lane]
                || head.epoch != Some(progress.carrier().selected_epochs[lane])
                || usize::from(head.role) != progress.role().index()
            {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn check_save_preparation_progress(
        &mut self,
        update: &SaveProgress,
    ) -> Result<()> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Err(Error::PolicyRejected("recovery layout is not active"));
        }
        let prior = self.read_progress(update.slot)?;
        let actual = prior.as_ref().map(PreparationProgress::stamp).transpose()?;
        if actual != update.expected {
            return Err(Error::Conflict);
        }
        match (&update.next, &update.ready) {
            (None, None) => {
                if prior.as_ref().is_some_and(|old| !old.can_discard()) {
                    return Err(Error::PolicyRejected(
                        "retain a durable recovery preparation",
                    ));
                }
            }
            (Some(next), ready) => {
                if next.slot() != update.slot
                    || update.wall < self.account_profile()?.wall_high_water
                {
                    return Err(Error::Conflict);
                }
                let permission = self
                    .read_preparation_permission(update.slot)?
                    .ok_or(Error::OwnerMismatch)?;
                if Some(permission.action) != update.permission
                    || !permission.current(update.wall)
                    || permission.target != next.target()
                    || permission.role != next.role()
                    || permission.epochs != next.carrier().selected_epochs
                {
                    return Err(Error::PolicyRejected(
                        "Direct recovery preparation permission changed",
                    ));
                }
                self.check_progress_source(next)?;
                if next.carrier().terms.generation != self.direct_recovery_generation_floor(update.slot)? {
                    return Err(Error::Conflict);
                }
                if let Some(old) = &prior {
                    next.check_successor(old)?;
                }
                if next.peer_completed() && ready.is_none() {
                    return Err(Error::Conflict);
                }
                if let Some(ready) = ready {
                    next.check_complete(ready)?;
                    self.check_save_direct_preparation(ready, update.wall)?;
                }
            }
            (None, Some(_)) => return Err(Error::Conflict),
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_save_preparation_progress(
        &mut self,
        update: &SaveProgress,
    ) -> Result<()> {
        // A newly exportable exact preparation changes the companion
        // even if the existing local Ready bytes already match.
        let promote_existing = if let (Some(next), Some(ready)) = (&update.next, &update.ready) {
            next.peer_completed()
                && !self
                    .read_progress(update.slot)?
                    .is_some_and(|prior| prior.peer_completed())
                && self.read_live_direct_preparation(update.slot)?.as_ref() == Some(ready)
        } else {
            false
        };
        let location = key(update.slot)?;
        if let Some(next) = &update.next {
            let raw = Zeroizing::new(runtime2::packed(next, PENDING_BYTES)?);
            self.put(location, &raw, (PENDING_BYTES - raw.len()) as u64, true)?;
        } else if update.expected.is_some() {
            self.remove(location)?;
        }
        if let Some(ready) = &update.ready {
            self.save_direct_preparation(ready, update.wall)?;
        }
        if promote_existing {
            self.advance_scoped_metadata()?;
        }
        Ok(())
    }
}
