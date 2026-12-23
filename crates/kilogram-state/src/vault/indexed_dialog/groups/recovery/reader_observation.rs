//! A continuing reader can retain the switch proof while its old current
//! branch is still readable. This record never advances a Head by itself.
use super::*;

const READER_OBSERVATION: &[u8] = b"vault room reader observed replacement/v1";
const READER_BOUNDARY: &[u8] = b"vault room reader applied replacement/v1";
const OBSERVATION_CAP: usize = group::MAX_CONTROL + 24 * 1024;

#[derive(Clone, Serialize)]
pub struct SaveObservedReaderDecision {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub wall: u64,
    pub retained: group::Head,
    pub value: recovery::ReaderDecision,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ReaderBoundary {
    pub request: group::RequestId,
    pub decision: Id,
    pub previous: group::Head,
    pub child: group::Head,
    pub cut: Option<ReaderGap>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn room_observed_reader_decision(&mut self, room: Id) -> Result<Option<recovery::ReaderDecision>> {
        self.get(retained_key(room, READER_OBSERVATION)?)?
            .map(|raw| runtime2::unpack(&raw, OBSERVATION_CAP))
            .transpose()
    }

    pub(super) fn room_reader_boundary(&mut self, room: Id) -> Result<Option<ReaderBoundary>> {
        self.get(retained_key(room, READER_BOUNDARY)?)?
            .map(|raw| runtime2::unpack(&raw, META_CAP))
            .transpose()
    }

    pub(super) fn save_reader_boundary(&mut self, room: Id, boundary: ReaderBoundary) -> Result<()> {
        let raw = runtime2::packed(&boundary, META_CAP)?;
        self.put(retained_key(room, READER_BOUNDARY)?, &raw, 0, true)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_observed_reader(&mut self, save: &SaveObservedReaderDecision) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = save.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let pinned = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let old = &pinned.policy.data;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water || current.head != save.retained
            || current.phase != Phase::Active || old.revision != revision || old.holder == leaf || old.creator == leaf
            || !current.local.as_ref().is_some_and(|own| own.data.id == leaf && current.roster.contains(own))
        {
            return Err(Error::PolicyRejected("continuing room permission changed"));
        }
        let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)
            .map_err(|_| Error::Conflict)?;
        let reader = policy.exact_member(leaf).map_err(|_| Error::Conflict)?;
        let own = current.local.as_ref().ok_or(Error::OwnerMismatch)?;
        if own.data.peer.device != reader.device || own.data.peer.certificate != reader.floor.digest
            || &own.data.peer.account != reader.floor.authority.as_bytes()
        {
            return Err(Error::Conflict);
        }
        let (child, _) = save.value.check(&policy).map_err(|_| Error::Conflict)?;
        if let Some(known) = self.room_observed_reader_decision(room)? {
            if known == save.value { return Ok(false); }
            return Err(Error::PolicyRejected("another reader decision is retained"));
        }
        if current.head.epoch >= child.epoch { return Err(Error::Conflict); }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_observed_reader(&mut self, save: &SaveObservedReaderDecision) -> Result<()> {
        if !self.check_save_observed_reader(save)? { return Ok(()); }
        let raw = runtime2::packed(&save.value, OBSERVATION_CAP)?;
        self.put(retained_key(save.value.proof.intent.data.room, READER_OBSERVATION)?, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn room_observed_reader_decision(&self, room: Id) -> Result<Option<recovery::ReaderDecision>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_observed_reader_decision(room))
    }

    pub fn room_reader_boundary(&self, room: Id) -> Result<Option<ReaderBoundary>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_reader_boundary(room))
    }
}
