//! Protected renewal of the exact existing Stage. Renewal changes neither
//! MLS material nor the deadline for the old discovery route.
use super::*;

const HOLDER_CHOICE: &[u8] = b"vault room holder stage choice/v1";
const HOLDER_CHOICE_CAP: usize = 6 * 1024;

#[derive(Clone, Serialize)]
pub struct SaveHolderStageChoice {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub expected: u64,
    pub choice: group::Signed<recovery::RoomStageChoice>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn room_holder_choice(&mut self, room: Id) -> Result<Option<group::Signed<recovery::RoomStageChoice>>> {
        self.get(retained_key(room, HOLDER_CHOICE)?)?
            .map(|raw| runtime2::unpack(&raw, HOLDER_CHOICE_CAP)).transpose()
    }

    pub(super) fn remove_room_holder_choice(&mut self, room: Id) -> Result<()> {
        if self.room_holder_choice(room)?.is_some() { self.remove(retained_key(room, HOLDER_CHOICE)?)?; }
        Ok(())
    }

    fn store_room_holder_choice(&mut self, room: Id, choice: &group::Signed<recovery::RoomStageChoice>) -> Result<()> {
        let raw = runtime2::packed(choice, HOLDER_CHOICE_CAP)?;
        self.put(retained_key(room, HOLDER_CHOICE)?, &raw, 0, true)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_holder_stage_choice(&mut self, save: &SaveHolderStageChoice) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = save.scope else { return Err(Error::OwnerMismatch); };
        let preferences = self.read_recovery_settings()?;
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let pinned = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let staged = self.read_room_holder_stage(room)?.ok_or(Error::OwnerMismatch)?;
        let previous = self.room_holder_choice(room)?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || preferences.generation != save.settings_generation || !preferences.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water || pinned.policy.data.holder != leaf
            || pinned.policy.data.revision != revision || staged.predecessor != self.room_provider_stamp(room)?
            || !record.local.as_ref().is_some_and(|own| own.data.id == leaf && record.roster.contains(own))
        {
            return Err(Error::PolicyRejected("room replacement permission changed"));
        }
        let roster = roster_digest(&record)?;
        let policy = pinned.validate(&record, roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &staged.key_package);
        let intent = policy.check_creator_successor(&staged.intent, &staged.successor, record.head, roster, package)
            .map_err(|_| Error::Conflict)?;
        intent.check_room_stage_choice(&staged.stage, &save.choice).map_err(|_| Error::Conflict)?;
        if previous.as_ref() == Some(&save.choice) { return Ok(false); }
        if previous.as_ref().map_or(0, |row| row.data.revision) != save.expected
            || save.expected.checked_add(1) != Some(save.choice.data.revision)
            || save.choice.data.side != recovery::Side::Holder || save.choice.data.issued != save.wall
            || save.wall < previous.as_ref().map_or(staged.expires, |row| row.data.expires)
        {
            return Err(Error::PolicyRejected("previous room stage consent still current or changed"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_holder_stage_choice(&mut self, save: &SaveHolderStageChoice) -> Result<()> {
        if !self.check_save_holder_stage_choice(save)? { return Ok(()); }
        let RecoveryScope::Room { room, .. } = save.scope else { return Err(Error::OwnerMismatch); };
        self.store_room_holder_choice(room, &save.choice)
    }
}

impl RuntimeRepository {
    pub fn room_holder_choice(&self, room: Id) -> Result<Option<group::Signed<recovery::RoomStageChoice>>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_holder_choice(room))
    }
}
