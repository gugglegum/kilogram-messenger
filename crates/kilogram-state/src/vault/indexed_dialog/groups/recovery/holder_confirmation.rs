//! A returned candidate Stage is readied for a separate, quiescent commit.
//! It does not merge MLS or change the publisher within an inbound turn.
use super::*;

const HOLDER_CONFIRMATION: &[u8] = b"vault room candidate confirmation/v1";
const CONFIRMATION_CAP: usize = 6 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct ReadyHolderCommit {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub request: group::RequestId,
    pub displayed: Id,
    pub candidate: group::Signed<recovery::Stage>,
    pub renewed: Option<[group::Signed<recovery::RoomStageChoice>; 2]>,
}

#[derive(Clone, Serialize)]
pub struct SaveHolderConfirmation {
    pub wall: u64,
    pub value: ReadyHolderCommit,
}

impl ReadyHolderCommit {
    pub fn authorization_until(&self, stage: &RoomHolderStage, checked: &recovery::CheckedIntent, wall: u64) -> Result<u64> {
        if self.request != stage.intent.data.request || self.displayed != checked.digest() { return Err(Error::Conflict); }
        checked.check_stage(&stage.stage, &self.candidate).map_err(|_| Error::Conflict)?;
        if let Some([holder, candidate]) = &self.renewed {
            if wall < stage.expires || holder.data.issued < stage.expires { return Err(Error::Conflict); }
            checked.room_stage_consent(&stage.stage, [holder, candidate], wall)
                .map_err(|_| Error::PolicyRejected("room replacement renewal expired"))
        } else if (stage.created..stage.expires).contains(&wall) { Ok(stage.expires) }
        else { Err(Error::PolicyRejected("exact room confirmation window changed")) }
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn ready_room_holder_commit(&mut self, room: Id) -> Result<Option<ReadyHolderCommit>> {
        self.get(retained_key(room, HOLDER_CONFIRMATION)?)?
            .map(|raw| runtime2::unpack(&raw, CONFIRMATION_CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_holder_confirmation(&mut self, save: &SaveHolderConfirmation) -> Result<bool> {
        let value = &save.value;
        let RecoveryScope::Room { room, leaf, revision } = value.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        if settings.generation != value.settings_generation || !settings.allows(value.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room holder permission changed"));
        }
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let retained = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        if retained.policy.data.revision != revision || retained.policy.data.holder != leaf
            || !record.local.as_ref().is_some_and(|own| own.data.id == leaf && record.roster.contains(own))
        {
            return Err(Error::Conflict);
        }
        let stage = self.read_room_holder_stage(room)?.ok_or(Error::OwnerMismatch)?;
        if let Some([holder, _]) = &value.renewed {
            if self.room_holder_choice(room)?.as_ref() != Some(holder) { return Err(Error::Conflict); }
        }
        let roster = roster_digest(&record)?;
        let policy = retained.validate(&record, roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &stage.key_package);
        let checked = policy.check_creator_successor(&stage.intent, &stage.successor, record.head, roster, package)
            .map_err(|_| Error::Conflict)?;
        value.authorization_until(&stage, &checked, save.wall)?;
        if let Some(known) = self.ready_room_holder_commit(room)? {
            if known.scope == value.scope && known.request == value.request
                && known.displayed == value.displayed && known.candidate == value.candidate
            {
                if let Some([old, _]) = &known.renewed {
                    if value.renewed.as_ref().is_none_or(|[fresh, _]| fresh.data.revision < old.data.revision) {
                        return Err(Error::Conflict);
                    }
                }
                return Ok(known.settings_generation != value.settings_generation || known.renewed != value.renewed);
            }
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_holder_confirmation(&mut self, value: &SaveHolderConfirmation) -> Result<()> {
        if !self.check_save_holder_confirmation(value)? { return Ok(()); }
        let RecoveryScope::Room { room, .. } = value.value.scope else { return Err(Error::OwnerMismatch); };
        let raw = runtime2::packed(&value.value, CONFIRMATION_CAP)?;
        self.put(retained_key(room, HOLDER_CONFIRMATION)?, &raw, 0, true)
    }

    pub(super) fn remove_holder_confirmation(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, HOLDER_CONFIRMATION)?)
    }
}

impl RuntimeRepository {
    pub fn ready_room_holder_commit(&self, room: Id) -> Result<Option<ReadyHolderCommit>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.ready_room_holder_commit(room))
    }
}
