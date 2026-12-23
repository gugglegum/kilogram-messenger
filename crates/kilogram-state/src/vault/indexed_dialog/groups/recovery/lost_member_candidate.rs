//! Draft protected candidate side for groups/recovery/lost_member.rs. The
//! current ordinary session proof and local choice are Owner prerequisites.
use super::*;

const CANDIDATE: &[u8] = b"vault room lost ordinary member candidate/v1";
const CAP: usize = group::SNAPSHOT_LIMIT + 3 * group::MAX_CONTROL;
pub(in crate::vault::indexed_dialog) const LOST_MEMBER_OPERATION_LIMIT: usize = CAP + 2048;

#[derive(Clone, Serialize, Deserialize)]
pub struct LostMemberCandidateState {
    pub checkpoint: group::Signed<recovery::LostMemberCheckpoint>,
    pub prior_creator: Option<recovery::ConfirmedCreatorLeaf>,
    pub proposal: recovery::LostMemberCandidate,
    keys: super::super::ScopedPairKeys,
    provider: Vec<u8>,
}

impl Drop for LostMemberCandidateState {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.provider.zeroize();
    }
}

impl LostMemberCandidateState {
    pub fn from_approved_offer(
        checkpoint: group::Signed<recovery::LostMemberCheckpoint>,
        prior_creator: Option<recovery::ConfirmedCreatorLeaf>,
        proposal: recovery::LostMemberCandidate,
        keys: super::super::ScopedPairKeys,
        provider: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        let value = Self { checkpoint, prior_creator, proposal, keys, provider: provider.to_vec() };
        value.check_private()?;
        Ok(value)
    }

    fn check_private(&self) -> Result<()> {
        if self.provider.is_empty()
            || self.provider.len() > group::SNAPSHOT_LIMIT
            || self.keys.signing().device_id().as_bytes() != &self.proposal.intent.data.replacement.device
        {
            return Err(Error::Integrity("lost room member private candidate"));
        }
        Ok(())
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.provider.clone())
    }

    pub fn scoped_keys(&self) -> super::super::ScopedPairKeys {
        self.keys.clone()
    }
}

#[derive(Clone, Serialize)]
pub struct SaveLostMemberCandidate {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub pending: LostMemberCandidateState,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn check_lost_member_candidate_state(
        &mut self, scope: RecoveryScope, pending: &LostMemberCandidateState,
    ) -> Result<Id> {
        let (room, prepared, descriptor) = self.restored_room_member(scope)?.ok_or(Error::OwnerMismatch)?;
        pending.check_private()?;
        if pending.checkpoint.data.room != room.room
            || pending.checkpoint.data.genesis != room.genesis_digest
            || room.leaf != Some(pending.checkpoint.data.old_member.leaf)
            || pending.checkpoint.data.head.epoch < room.head.epoch
            || (pending.checkpoint.data.head.epoch == room.head.epoch && pending.checkpoint.data.head != room.head)
            || pending.keys.authority_nonce()?.protected_bytes() != &descriptor.derivation_nonce
        {
            return Err(Error::OwnerMismatch);
        }
        let signed = prepared.policy();
        let bound = &signed.data;
        let verified = recovery::Policy::verify(signed, prepared.receipts(), &bound.members, bound.creator, bound.roster)
            .map_err(|_| Error::Conflict)?;
        verified.check_lost_member_candidate(&pending.checkpoint, pending.prior_creator.as_ref(), &pending.proposal)
            .map_err(|_| Error::PolicyRejected("room member authority changed"))?;
        Ok(room.room)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_lost_member_candidate(
        &mut self, save: &SaveLostMemberCandidate,
    ) -> Result<Option<(Id, Zeroizing<Vec<u8>>)>> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation
            || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room member consent changed"));
        }
        let room = self.check_lost_member_candidate_state(save.scope, &save.pending)?;
        let key = retained_key(room, CANDIDATE)?;
        let raw = Zeroizing::new(runtime2::packed(&save.pending, CAP)?);
        if let Some(known) = self.get(key)?.map(Zeroizing::new) {
            return if known == raw { Ok(None) } else { Err(Error::Conflict) };
        }
        if self.group_ids()?.len() >= RECORD_LIMIT {
            return Err(Error::Quota);
        }
        Ok(Some((room, raw)))
    }

    pub(in crate::vault::indexed_dialog) fn save_lost_member_candidate(
        &mut self, save: &SaveLostMemberCandidate,
    ) -> Result<()> {
        let Some((room, raw)) = self.check_save_lost_member_candidate(save)? else {
            return Ok(());
        };
        self.put(retained_key(room, CANDIDATE)?, &raw, (CAP - raw.len()) as u64, true)
    }
}

impl RuntimeRepository {
    pub fn lost_member_candidate(
        &self, scope: RecoveryScope,
    ) -> Result<Option<LostMemberCandidateState>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.read_groups(|work| {
            let Some(raw) = work.get(retained_key(room, CANDIDATE)?)?.map(Zeroizing::new) else {
                return Ok(None);
            };
            let pending = runtime2::unpack(&raw, CAP)?;
            work.check_lost_member_candidate_state(scope, &pending)?;
            Ok(Some(pending))
        })
    }
}

impl<'a, N, V> Work<'a, N, V>
where N: ReadableTable<&'static [u8], &'static [u8]>,
      V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_lost_member_candidate(&mut self, scope: RecoveryScope) -> Result<Option<LostMemberCandidateState>> {
        let RecoveryScope::Room { room, .. } = scope else { return Ok(None); };
        let Some(raw) = self.get(retained_key(room, CANDIDATE)?)?.map(Zeroizing::new) else { return Ok(None); };
        let pending = runtime2::unpack(&raw, CAP)?;
        self.check_lost_member_candidate_state(scope, &pending)?;
        Ok(Some(pending))
    }

    pub(super) fn remove_lost_member_candidate(&mut self, scope: RecoveryScope) -> Result<()> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.remove(retained_key(room, CANDIDATE)?)
    }
}
