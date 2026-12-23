//! The key package and its private MLS snapshot have one durable owner.
//! Learning the holder's read direction adds a separately bounded record.
use super::*;
use crate::{PreparedRoom, RecoveryCardState, RecoveryRoom, RecoveryRoomRole, ScopedRecoveryDescriptor};
use kilogram_protocol::recovery_route_v1::ReadKey;

const CANDIDATE_INTENT: &[u8] = b"vault room creator intent/v1";
const INTENT_BYTES: usize = 8 * 1024;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CandidateIntent {
    pub created: u64,
    pub intent: group::Signed<recovery::Intent>,
    pub holder_direction: ReadKey,
}

#[derive(Clone, Serialize)]
pub struct SaveCandidateIntent {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub value: CandidateIntent,
}

pub struct CandidateProposal {
    pub keys: CandidateKeys,
    pub selected: CandidateIntent,
}

impl CandidateProposal {
    pub fn checked(&self, policy: &recovery::VerifiedPolicy, room: &RecoveryRoom) -> Result<recovery::CheckedIntent> {
        let intent = &self.selected.intent;
        let holder = &self.selected.holder_direction;
        let candidate = self.keys.proposed_direction();
        if self.selected.created == 0 || intent.data.request != self.keys.request
            || intent.data.room != room.room || self.keys.room != room.room
            || holder.shares_material(candidate)
            || [holder.commitment().ok(), candidate.commitment().ok()] != intent.data.next_routes.map(Some)
        {
            return Err(Error::Conflict);
        }
        let package = group::digest(b"kg/room-recovery/key-package/v1", &self.keys.package);
        policy.check_creator_successor(intent, &self.keys.leaf, room.head, intent.data.roster, package)
            .map_err(|_| Error::PolicyRejected("room candidate authorization changed"))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn restored_creator_room(
        &mut self,
        scope: RecoveryScope,
    ) -> Result<Option<(RecoveryRoom, PreparedRoom, ScopedRecoveryDescriptor)>> {
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Ok(None); };
        if self.root.layout != RootLayout::RuntimeRecovery20
            || self.group_record(room)?.is_some() || self.get(retired_key(room)?)?.is_some()
        {
            return Ok(None);
        }
        let Some(metadata) = self.recovered_metadata()? else { return Ok(None); };
        let catalogue = metadata.catalogue().ok_or(Error::Integrity("recovery catalogue missing"))?;
        let Some(row) = catalogue.rooms().iter().find(|saved| {
            saved.room == room && saved.leaf == Some(leaf) && saved.state == RecoveryCardState::Active
                && matches!(saved.role, Some(RecoveryRoomRole::Creator | RecoveryRoomRole::Publisher))
        }) else { return Ok(None); };
        let Some(prepared) = catalogue.prepared_rooms().iter().find(|value| {
            let pinned = &value.policy().data;
            value.room() == room && pinned.creator == leaf && pinned.revision == revision
        }) else { return Ok(None); };
        let descriptor = metadata.descriptors().iter().find(|value| Some(value.scope) == row.scoped)
            .ok_or(Error::Integrity("recovery room descriptor missing"))?;
        Ok(Some((row.clone(), prepared.clone(), descriptor.clone())))
    }

    pub(super) fn read_room_candidate_intent(&mut self, room: Id) -> Result<Option<CandidateIntent>> {
        self.get(retained_key(room, CANDIDATE_INTENT)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), INTENT_BYTES))
            .transpose()
    }

    pub(super) fn remove_room_candidate_intent(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, CANDIDATE_INTENT)?)
    }

    pub(super) fn check_room_candidate(
        &mut self,
        scope: RecoveryScope,
        selected: CandidateIntent,
    ) -> Result<CandidateProposal> {
        let (room, prepared, descriptor) = self.restored_creator_room(scope)?.ok_or(Error::OwnerMismatch)?;
        let keys = self.read_room_candidate_keys(room.room)?.ok_or(Error::OwnerMismatch)?;
        let signed = prepared.policy();
        let body = &signed.data;
        let pinned = recovery::Policy::verify(signed, prepared.receipts(), &body.members, body.creator, body.roster)
            .map_err(|_| Error::Conflict)?;
        keys.check_descriptor(&descriptor, &pinned)?;
        let result = CandidateProposal { keys, selected };
        result.checked(&pinned, &room)?;
        Ok(result)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_candidate_intent(&mut self, save: &SaveCandidateIntent) -> Result<bool> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water || save.value.created > save.wall
        {
            return Err(Error::PolicyRejected("room candidate permission changed"));
        }
        self.check_room_candidate(save.scope, save.value.clone())?;
        if let Some(known) = self.read_room_candidate_intent(save.value.intent.data.room)? {
            if known == save.value { return Ok(false); }
            return Err(Error::PolicyRejected("previous room candidate needs reconciliation"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_room_candidate_intent(&mut self, save: &SaveCandidateIntent) -> Result<()> {
        if !self.check_save_room_candidate_intent(save)? { return Ok(()); }
        let sealed = Zeroizing::new(runtime2::packed(&save.value, INTENT_BYTES)?);
        self.put(retained_key(save.value.intent.data.room, CANDIDATE_INTENT)?, &sealed, 0, true)
    }
}

impl RuntimeRepository {
    pub fn restored_creator_room(&self, scope: RecoveryScope) -> Result<Option<(RecoveryRoom, PreparedRoom, ScopedRecoveryDescriptor)>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.restored_creator_room(scope))
    }

    pub fn room_candidate_proposal(&self, scope: RecoveryScope) -> Result<Option<CandidateProposal>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| {
            let Some((room, _, _)) = work.restored_creator_room(scope)? else { return Ok(None); };
            let Some(selected) = work.read_room_candidate_intent(room.room)? else { return Ok(None); };
            work.check_room_candidate(scope, selected).map(Some)
        })
    }
}
