//! Restore the catalogue binding for an ordinary room seat.
use super::*;
use crate::{PreparedRoom, RecoveryCardState, RecoveryRoom, RecoveryRoomRole, ScopedRecoveryDescriptor};

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn restored_room_member(
        &mut self,
        scope: RecoveryScope,
    ) -> Result<Option<(RecoveryRoom, PreparedRoom, ScopedRecoveryDescriptor)>> {
        let RecoveryScope::Room { room, leaf, revision } = scope else {
            return Ok(None);
        };
        if self.root.layout != RootLayout::RuntimeRecovery20
            || self.group_record(room)?.is_some()
            || self.get(retired_key(room)?)?.is_some()
        {
            return Ok(None);
        }
        let Some(metadata) = self.recovered_metadata()? else {
            return Ok(None);
        };
        let catalogue = metadata.catalogue().ok_or(Error::Integrity("recovery catalogue missing"))?;
        let Some(saved) = catalogue.rooms().iter().find(|saved| {
            saved.room == room
                && saved.leaf == Some(leaf)
                && saved.state == RecoveryCardState::Active
                && matches!(saved.role, Some(RecoveryRoomRole::Member | RecoveryRoomRole::Reader))
        }) else {
            return Ok(None);
        };
        let Some(prepared) = catalogue.prepared_rooms().iter().find(|prepared| {
            let policy = &prepared.policy().data;
            prepared.room() == room && policy.revision == revision && policy.creator != leaf
        }) else {
            return Ok(None);
        };
        let descriptor = metadata.descriptors().iter().find(|value| Some(value.scope) == saved.scoped)
            .ok_or(Error::Integrity("recovery room descriptor missing"))?;
        prepared.verify_catalogue(saved)?;
        prepared.verify_descriptor(descriptor)?;
        Ok(Some((saved.clone(), prepared.clone(), descriptor.clone())))
    }
}

impl RuntimeRepository {
    pub fn restored_room_member(
        &self,
        scope: RecoveryScope,
    ) -> Result<Option<(RecoveryRoom, PreparedRoom, ScopedRecoveryDescriptor)>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        self.read_groups(|work| work.restored_room_member(scope))
    }
}
