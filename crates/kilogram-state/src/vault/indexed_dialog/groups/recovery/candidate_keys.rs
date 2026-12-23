//! Candidate workspace before the holder contributes its new direction.
//! Issuing one fresh private KeyPackage precedes any outbound candidate frame.
use super::*;
use crate::ScopedRecoveryDescriptor;
use kilogram_protocol::recovery_route_v1::ReadKey;

#[derive(Clone, Serialize, Deserialize)]
pub struct CandidateKeys {
    pub request: group::RequestId,
    pub room: Id,
    pub leaf: recovery::SuccessorLeafProof,
    pub package: group::Limited<u8, { group::MAX_CONTROL }>,
    keys: super::super::ScopedPairKeys,
    direction: ReadKey,
    publication: Id,
    provider: Vec<u8>,
}

impl Drop for CandidateKeys {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.publication.zeroize();
        self.provider.zeroize();
    }
}

impl CandidateKeys {
    pub fn from_prepared_credential(
        room: Id,
        request: group::RequestId,
        leaf: recovery::SuccessorLeafProof,
        package: group::Limited<u8, { group::MAX_CONTROL }>,
        keys: super::super::ScopedPairKeys,
        direction: ReadKey,
        publication: Zeroizing<Id>,
        provider: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        let value = Self { room, request, leaf, package, keys, direction, publication: *publication, provider: provider.to_vec() };
        value.check_private()?;
        Ok(value)
    }

    fn check_private(&self) -> Result<()> {
        use kilogram_identity::DeviceIdentity;
        if self.room == [0; 32] || self.request == [0; 16]
            || self.publication == [0; 32]
            || self.leaf.leaf().data.group != self.room
            || &self.leaf.leaf().data.peer.device != self.keys.signing().device_id().as_bytes()
            || self.direction.record_key() != DeviceIdentity::from_secret_bytes(self.publication).device_id().as_bytes()
            || self.package.is_empty()
            || self.provider.is_empty()
            || self.provider.len() > group::SNAPSHOT_LIMIT
        {
            return Err(Error::Integrity("room candidate private key package"));
        }
        Ok(())
    }

    pub fn check_descriptor(&self, known: &ScopedRecoveryDescriptor, policy: &recovery::VerifiedPolicy) -> Result<()> {
        self.check_private()?;
        if self.keys.authority_nonce()?.protected_bytes() != &known.derivation_nonce {
            return Err(Error::OwnerMismatch);
        }
        policy.verify_creator_candidate(&self.leaf).map_err(|_| Error::PolicyRejected("room candidate authority changed"))?;
        Ok(())
    }

    pub fn proposed_direction(&self) -> &ReadKey { &self.direction }

    pub fn scoped_keys(&self) -> super::super::ScopedPairKeys { self.keys.clone() }

    pub fn publication(&self) -> Zeroizing<Id> { Zeroizing::new(self.publication) }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> { Zeroizing::new(self.provider.clone()) }
}
const CANDIDATE_KEYS: &[u8] = b"vault room creator keys/v1";
const CANDIDATE_KEY_BYTES: usize = group::SNAPSHOT_LIMIT + 96 * 1024;
pub(in crate::vault::indexed_dialog) const CANDIDATE_KEY_OPERATION_LIMIT: usize = CANDIDATE_KEY_BYTES + 2048;

#[derive(Clone, Serialize)]
pub struct SaveRoomCandidateKeys {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub pending: CandidateKeys,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_room_candidate_keys(&mut self, room: Id) -> Result<Option<CandidateKeys>> {
        self.get(retained_key(room, CANDIDATE_KEYS)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), CANDIDATE_KEY_BYTES))
            .transpose()
    }

    pub(super) fn remove_room_candidate_keys(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, CANDIDATE_KEYS)?)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_candidate_keys(
        &mut self,
        save: &SaveRoomCandidateKeys,
    ) -> Result<bool> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation
            || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room candidate permission changed"));
        }
        let (room, prepared, descriptor) = self.restored_creator_room(save.scope)?.ok_or(Error::OwnerMismatch)?;
        if room.room != save.pending.room {
            return Err(Error::OwnerMismatch);
        }
        let signed = prepared.policy();
        let known = &signed.data;
        let policy = recovery::Policy::verify(signed, prepared.receipts(), &known.members, known.creator, known.roster)
            .map_err(|_| Error::Conflict)?;
        save.pending.check_descriptor(&descriptor, &policy)?;
        if self.group_ids()?.len() >= RECORD_LIMIT {
            return Err(Error::Quota);
        }
        if let Some(known) = self.read_room_candidate_keys(room.room)? {
            let before = Zeroizing::new(runtime2::packed(&known, CANDIDATE_KEY_BYTES)?);
            let replay = Zeroizing::new(runtime2::packed(&save.pending, CANDIDATE_KEY_BYTES)?);
            return if before == replay { Ok(false) } else { Err(Error::Conflict) };
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_room_candidate_keys(
        &mut self,
        save: &SaveRoomCandidateKeys,
    ) -> Result<()> {
        if !self.check_save_room_candidate_keys(save)? { return Ok(()); }
        let raw = Zeroizing::new(runtime2::packed(&save.pending, CANDIDATE_KEY_BYTES)?);
        self.put(
            retained_key(save.pending.room, CANDIDATE_KEYS)?,
            &raw, (CANDIDATE_KEY_BYTES - raw.len()) as u64, true,
        )
    }
}

impl RuntimeRepository {
    pub fn room_candidate_keys(&self, scope: RecoveryScope) -> Result<Option<CandidateKeys>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| {
            let Some((room, ready, descriptor)) = work.restored_creator_room(scope)? else { return Ok(None); };
            let Some(saved) = work.read_room_candidate_keys(room.room)? else { return Ok(None); };
            let signed = ready.policy();
            let pinned = &signed.data;
            let policy = recovery::Policy::verify(signed, ready.receipts(), &pinned.members, pinned.creator, pinned.roster)
                .map_err(|_| Error::Conflict)?;
            saved.check_descriptor(&descriptor, &policy)?;
            Ok(Some(saved))
        })
    }
}
