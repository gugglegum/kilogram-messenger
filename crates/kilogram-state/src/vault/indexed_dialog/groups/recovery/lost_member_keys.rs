//! One exact candidate key selection before any outbound membership claim.
use super::*;
use kilogram_identity::{ScopedGrant, VerifiedScopedGrant};

const INITIAL_KEYS: &[u8] = b"vault room lost ordinary member local credential/v1";
const INITIAL_KEYS_CAP: usize = kilogram_identity::MAX_SCOPED_GRANT_BYTES + 1024;
pub(in crate::vault::indexed_dialog) const LOST_MEMBER_KEY_OPERATION_LIMIT: usize = INITIAL_KEYS_CAP + 2048;

#[derive(Clone, Serialize, Deserialize)]
pub struct LostMemberKeys {
    room: Id,
    previous_leaf: Id,
    request: group::RequestId,
    grant: group::Limited<u8, { kilogram_identity::MAX_SCOPED_GRANT_BYTES }>,
    keys: super::super::ScopedPairKeys,
}

impl LostMemberKeys {
    pub fn from_grant(
        room: Id, previous_leaf: Id, request: group::RequestId,
        grant: &VerifiedScopedGrant, keys: super::super::ScopedPairKeys,
    ) -> Result<Self> {
        let value = Self {
            room, previous_leaf, request,
            grant: group::Limited::new(grant.encode().map_err(|_| Error::Integrity("room member grant"))?)
                .map_err(|_| Error::Bound("room member grant"))?,
            keys,
        };
        value.grant()?;
        Ok(value)
    }

    pub fn request(&self) -> group::RequestId { self.request }
    pub fn keys(&self) -> super::super::ScopedPairKeys { self.keys.clone() }

    pub fn grant(&self) -> Result<VerifiedScopedGrant> {
        let grant = ScopedGrant::decode(&self.grant).map_err(|_| Error::Integrity("room member grant"))?;
        let (certificate, _) = grant.active_credential().map_err(|_| Error::Integrity("room member credential"))?;
        if self.room == [0; 32] || self.previous_leaf == [0; 32] || self.request == [0; 16]
            || grant.floor().scope.id != self.room
            || certificate.device_id() != self.keys.signing().device_id()
            || certificate.encryption_public_key() != self.keys.encryption().public_key()
        {
            return Err(Error::Integrity("room member recovery key selection"));
        }
        Ok(grant)
    }
}

#[derive(Clone, Serialize)]
pub struct SaveLostMemberKeys {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub pending: LostMemberKeys,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn check_lost_member_keys_for_scope(&mut self, scope: RecoveryScope, pending: &LostMemberKeys) -> Result<()> {
        let (saved, position, descriptor) = self.restored_room_member(scope)?.ok_or(Error::OwnerMismatch)?;
        let proof = position.policy();
        let body = &proof.data;
        let vetted = recovery::Policy::verify(proof, position.receipts(), &body.members, body.creator, body.roster)
            .map_err(|_| Error::Conflict)?;
        let previous = vetted.exact_member(pending.previous_leaf).map_err(|_| Error::Conflict)?;
        let grant = pending.grant()?;
        if pending.room != saved.room || saved.leaf != Some(pending.previous_leaf)
            || pending.keys.authority_nonce()?.protected_bytes() != &descriptor.derivation_nonce
            || grant.floor().revision <= previous.floor.revision
            || grant.check_floor(previous.floor).is_err()
            || grant.active_credential().map_err(|_| Error::Integrity("room member credential"))?
                .0.device_id().as_bytes() == &previous.device
        {
            return Err(Error::OwnerMismatch);
        }
        Ok(())
    }

    pub(super) fn read_lost_member_keys(&mut self, scope: RecoveryScope) -> Result<Option<LostMemberKeys>> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        let Some(raw) = self.get(retained_key(room, INITIAL_KEYS)?)?.map(Zeroizing::new) else { return Ok(None); };
        let pending = runtime2::unpack(&raw, INITIAL_KEYS_CAP)?;
        self.check_lost_member_keys_for_scope(scope, &pending)?;
        Ok(Some(pending))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_lost_member_keys(
        &mut self, save: &SaveLostMemberKeys,
    ) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room member recovery no longer permitted"));
        }
        self.check_lost_member_keys_for_scope(save.scope, &save.pending)?;
        let raw = Zeroizing::new(runtime2::packed(&save.pending, INITIAL_KEYS_CAP)?);
        if let Some(prior) = self.get(retained_key(save.pending.room, INITIAL_KEYS)?)?.map(Zeroizing::new) {
            return if prior == raw { Ok(None) } else { Err(Error::Conflict) };
        }
        // The candidate package extension is a distinct, bounded entry. It
        // must reuse these exact keys and has its own reservation before send.
        Ok(Some(raw))
    }

    pub(in crate::vault::indexed_dialog) fn save_lost_member_keys(&mut self, save: &SaveLostMemberKeys) -> Result<()> {
        let Some(raw) = self.check_save_lost_member_keys(save)? else { return Ok(()); };
        self.put(retained_key(save.pending.room, INITIAL_KEYS)?, &raw, (INITIAL_KEYS_CAP - raw.len()) as u64, true)
    }
}

impl RuntimeRepository {
    pub fn lost_member_keys(&self, scope: RecoveryScope) -> Result<Option<LostMemberKeys>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_lost_member_keys(scope))
    }
}

impl<'a, N, V> Work<'a, N, V>
where N: ReadableTable<&'static [u8], &'static [u8]>,
      V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn remove_lost_member_keys(&mut self, scope: RecoveryScope) -> Result<()> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.remove(retained_key(room, INITIAL_KEYS)?)
    }
}
