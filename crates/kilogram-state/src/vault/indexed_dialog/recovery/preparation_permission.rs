//! Explicit local preparation permission, distinct from DHT consent.
//! Permission cannot be created from an incoming recovery frame.
use super::*;
use crate::RecoveryPairAddress;
use kilogram_protocol::recovery_direct_v1::Role;

const PERMISSION_BYTES: usize = 512;
const WINDOW: u64 = 10 * 60;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparationPermission {
    pub slot: u8,
    pub action: Id,
    pub target: PreparationTarget,
    pub epochs: [Id; 2],
    pub role: Role,
    pub allowed_from: u64,
    pub until: u64,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
pub struct EditPreparationPermission {
    pub slot: u8,
    pub previous: Option<Id>,
    pub permission: Option<PreparationPermission>,
    pub completed: Option<kilogram_protocol::recovery_direct_v1::Subject>,
    pub wall: u64,
}

fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery direct local permit/v1", &[slot]),
    )
}

impl PreparationPermission {
    pub fn address(&self) -> RecoveryPairAddress {
        match self.target {
            PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => address,
        }
    }

    fn validate(&self) -> Result<()> {
        let address = self.address();
        if self.action == [0; 32]
            || address.card == [0; 32]
            || address.wire.contains(&[0; 32])
            || address.wire[0] == address.wire[1]
            || self.epochs.contains(&[0; 32])
            || self.epochs[0] == self.epochs[1]
            || self
                .until
                .checked_sub(self.allowed_from)
                .is_none_or(|span| !(1..=WINDOW).contains(&span))
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub fn current(&self, wall: u64) -> bool {
        (self.allowed_from..self.until).contains(&wall)
    }
}

impl RuntimeRepository {
    pub fn recovery_preparation_permission(
        &self,
        slot: u8,
    ) -> Result<Option<PreparationPermission>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        self.read_groups(|work| work.read_preparation_permission(slot))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_preparation_permission(
        &mut self,
        slot: u8,
    ) -> Result<Option<PreparationPermission>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        let prior: Option<PreparationPermission> = self
            .get(key(slot)?)?
            .map(|raw| runtime2::unpack(&raw, PERMISSION_BYTES))
            .transpose()?;
        if let Some(selected) = prior {
            selected.validate()?;
            if selected.slot != slot {
                return Err(Error::Integrity("recovery preparation permission slot"));
            }
        }
        Ok(prior)
    }

    pub(in crate::vault::indexed_dialog) fn check_preparation_permission(
        &mut self,
        change: &EditPreparationPermission,
    ) -> Result<()> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Err(Error::PolicyRejected(
                "Direct recovery layout is not active",
            ));
        }
        let previous = self.read_preparation_permission(change.slot)?;
        if previous.map(|prior| prior.action) != change.previous {
            return Err(Error::Conflict);
        }
        if let Some(next) = &change.permission {
            next.validate()?;
            if change.slot != next.slot || !next.current(change.wall) || change.wall < self.account_profile()?.wall_high_water {
                return Err(Error::Conflict);
            }
            if let Some(completed) = change.completed {
                self.check_reprepare_completed_direct(next, completed)?;
            } else if previous.is_some_and(|prior| {
                prior.target != next.target || prior.epochs != next.epochs || prior.role != next.role
            }) {
                return Err(Error::Conflict);
            }
        } else if change.completed.is_some() || self
            .read_progress(change.slot)?
            .is_some_and(|progress| !progress.can_discard())
        {
            return Err(Error::PolicyRejected(
                "Direct preparation still needs paired reconciliation",
            ));
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn save_preparation_permission(
        &mut self,
        change: &EditPreparationPermission,
    ) -> Result<()> {
        if let Some(next) = &change.permission {
            if let Some(completed) = change.completed {
                self.retire_completed_direct(next, completed)?;
            }
            let raw = runtime2::packed(next, PERMISSION_BYTES)?;
            self.put(
                key(change.slot)?,
                &raw,
                (PERMISSION_BYTES - raw.len()) as u64,
                true,
            )?;
        } else if change.previous.is_some() {
            if self.read_progress(change.slot)?.is_some() {
                self.remove_preparation_progress(change.slot)?;
            }
            self.remove(key(change.slot)?)?;
        }
        Ok(())
    }
}
