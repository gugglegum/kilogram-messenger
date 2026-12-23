//! The holder may expose the read half only after exact candidate admission.
//! Crash or lost reply does not authorize choosing a second key.
use super::*;
use kilogram_protocol::recovery_route_v1::ReadKey;

const HOLDER_DIRECTION: &[u8] = b"vault room selected holder direction/v1";
const HOLDER_DIRECTION_BYTES: usize = 6 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct SelectedHolderDirection {
    pub request: group::RequestId,
    pub selected: Id,
    pub policy: Id,
    pub key: ReadKey,
    publisher: Id,
}

impl Drop for SelectedHolderDirection {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.publisher.zeroize();
    }
}

impl SelectedHolderDirection {
    pub fn from_candidate(binding: recovery::SessionBinding, key: ReadKey, publisher: Zeroizing<Id>) -> Result<Self> {
        let value = Self { request: binding.request, selected: binding.selected, policy: binding.policy, key, publisher: *publisher };
        value.check(binding)?;
        Ok(value)
    }

    pub(super) fn check(&self, binding: recovery::SessionBinding) -> Result<()> {
        if self.request != binding.request || self.selected != binding.selected || self.policy != binding.policy {
            return Err(Error::PolicyRejected("previous room candidate needs reconciliation"));
        }
        if self.publisher == [0; 32]
            || self.key.record_key() != kilogram_identity::DeviceIdentity::from_secret_bytes(self.publisher).device_id().as_bytes()
        {
            return Err(Error::Integrity("room holder direction key"));
        }
        Ok(())
    }

    pub fn publisher(&self) -> Zeroizing<Id> { Zeroizing::new(self.publisher) }
}

#[derive(Clone, Serialize)]
pub struct SaveHolderDirection {
    pub expected_revision: u64,
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub hello: recovery::CandidateHello,
    pub next: SelectedHolderDirection,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_selected_holder_direction(&mut self, room: Id) -> Result<Option<SelectedHolderDirection>> {
        self.get(retained_key(room, HOLDER_DIRECTION)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), HOLDER_DIRECTION_BYTES))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_holder_direction(&mut self, save: &SaveHolderDirection) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = save.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room holder permission changed"));
        }
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let saved = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        if saved.policy.data.holder != leaf || saved.policy.data.revision != revision
            || record.revision != save.expected_revision
            || !record.local.as_ref().is_some_and(|own| own.data.id == leaf && record.roster.contains(own))
        {
            return Err(Error::Conflict);
        }
        let policy = saved.validate(&record, roster_digest(&record)?)?;
        let (scope, _) = policy.check_candidate_hello(&save.hello).map_err(|_| Error::Conflict)?;
        save.next.check(scope)?;
        if let Some(known) = self.read_selected_holder_direction(room)? {
            known.check(scope)?;
            if known.key == save.next.key && known.publisher == save.next.publisher { return Ok(false); }
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_holder_direction(&mut self, save: &SaveHolderDirection) -> Result<()> {
        if !self.check_save_holder_direction(save)? { return Ok(()); }
        let sealed = Zeroizing::new(runtime2::packed(&save.next, HOLDER_DIRECTION_BYTES)?);
        self.put(retained_key(save.hello.room, HOLDER_DIRECTION)?, &sealed, 0, true)
    }
}

impl RuntimeRepository {
    pub fn selected_holder_direction(&self, selected: recovery::SessionBinding) -> Result<Option<SelectedHolderDirection>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            let Some(value) = work.read_selected_holder_direction(selected.room)? else { return Ok(None); };
            value.check(selected)?;
            Ok(Some(value))
        })
    }
}
