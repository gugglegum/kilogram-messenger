//! One protected earlier-position request. Retries reuse its key package and
//! consent; a new display or network session cannot generate another vote.
use super::*;

const READER_CANDIDATE: &[u8] = b"vault room resume reader workspace/v1";
const RESERVATION_CAP: usize = group::SNAPSHOT_LIMIT + 112 * 1024;
pub(in crate::vault::indexed_dialog) const RESUME_READER_OPERATION_LIMIT: usize = RESERVATION_CAP + 2048;

#[derive(Clone, Serialize, Deserialize)]
pub struct ReaderResumeCandidate {
    pub checkpoints: [group::Signed<recovery::ResumeCheckpoint>; 2],
    pub offer: recovery::ResumeOffer,
    keys: super::super::ScopedPairKeys,
    provider: Vec<u8>,
}

impl Drop for ReaderResumeCandidate {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.provider.zeroize();
    }
}

impl ReaderResumeCandidate {
    pub fn from_credential(
        checkpoints: [group::Signed<recovery::ResumeCheckpoint>; 2],
        offer: recovery::ResumeOffer,
        keys: super::super::ScopedPairKeys,
        provider: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        let value = Self { checkpoints, offer, keys, provider: provider.to_vec() };
        value.check_private()?;
        Ok(value)
    }

    fn check_private(&self) -> Result<()> {
        let successor = &self.offer.successor;
        let credential = kilogram_identity::ScopedGrant::decode(successor.grant()).map_err(|_| Error::Conflict)?;
        let (certificate, _) = credential.active_credential().map_err(|_| Error::Conflict)?;
        if self.provider.is_empty() || self.provider.len() > group::SNAPSHOT_LIMIT
            || certificate.device_id() != self.keys.signing().device_id()
            || certificate.encryption_public_key() != self.keys.encryption().public_key()
        {
            return Err(Error::Integrity("resume reader private workspace"));
        }
        Ok(())
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> { Zeroizing::new(self.provider.clone()) }

    pub fn scoped_keys(&self) -> super::super::ScopedPairKeys { self.keys.clone() }
}

#[derive(Clone, Serialize)]
pub struct SaveReaderResumeCandidate {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub candidate: ReaderResumeCandidate,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_reader_resume_candidate(&mut self, room: Id) -> Result<Option<ReaderResumeCandidate>> {
        self.get(retained_key(room, READER_CANDIDATE)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), RESERVATION_CAP)).transpose()
    }

    pub(super) fn clear_reader_resume_candidate(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, READER_CANDIDATE)?)
    }

    pub(super) fn exact_reader_resume_capture(
        &mut self, scope: RecoveryScope, current: &Record, candidate: &ReaderResumeCandidate,
    ) -> Result<()> {
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Err(Error::OwnerMismatch); };
        let saved = self.room_observed_reader_decision(room)?.ok_or(Error::OwnerMismatch)?;
        let pinned = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let old = &pinned.policy.data;
        let request = &candidate.offer.request.data;
        if current.id() != room || current.phase != Phase::Active
            || current.kind()? != kilogram_protocol::channels_v1::Kind::Channel
            || current.conflict.is_some() || current.closure.is_some() || revision != old.revision
            || current.head != request.recorded_head || request.old_reader != leaf
            || leaf == old.creator || leaf == old.holder
        {
            return Err(Error::PolicyRejected("resume reader position changed"));
        }
        let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)
            .map_err(|_| Error::Conflict)?;
        let reader = policy.exact_member(leaf).map_err(|_| Error::Conflict)?;
        if !current.local.as_ref().is_some_and(|own| own.data.id == leaf && current.roster.contains(own)
            && own.data.peer.device == reader.device && own.data.peer.certificate == reader.floor.digest
            && &own.data.peer.account == reader.floor.authority.as_bytes())
        {
            return Err(Error::OwnerMismatch);
        }
        let epoch = self.channel_epoch(room, current.head)?;
        if epoch.prefix.is_some() || epoch.waiting_decision.is_some() || request.known_gap_digest.is_some() {
            return Err(Error::PolicyRejected("known channel decision must be reconciled first"));
        }
        let saved_cursor = epoch.positions.last().map(|position| recovery::ReaderPosition {
            epoch: current.head.epoch, height: position.sequence, event: position.event,
        });
        if saved_cursor != request.recorded_cursor { return Err(Error::Conflict); }
        policy.check_reader_resume_offer(&saved.proof, candidate.checkpoints.each_ref(), &candidate.offer)
            .map_err(|_| Error::Conflict)?;
        candidate.check_private()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_reader_resume_candidate(
        &mut self, save: &SaveReaderResumeCandidate,
    ) -> Result<bool> {
        let RecoveryScope::Room { room, .. } = save.scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        let current = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water || save.expected_revision != current.revision
        {
            return Err(Error::PolicyRejected("resume reader permission changed"));
        }
        self.exact_reader_resume_capture(save.scope, &current, &save.candidate)?;
        if let Some(prior) = self.read_reader_resume_candidate(room)? {
            let before = Zeroizing::new(runtime2::packed(&prior, RESERVATION_CAP)?);
            let supplied = Zeroizing::new(runtime2::packed(&save.candidate, RESERVATION_CAP)?);
            return if before == supplied { Ok(false) } else { Err(Error::Conflict) };
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_reader_resume_candidate(&mut self, save: &SaveReaderResumeCandidate) -> Result<()> {
        if self.check_save_reader_resume_candidate(save)? {
            let raw = Zeroizing::new(runtime2::packed(&save.candidate, RESERVATION_CAP)?);
            self.put(retained_key(save.candidate.offer.request.data.room, READER_CANDIDATE)?,
                &raw, (RESERVATION_CAP - raw.len()) as u64, true)?;
            let mut profile = self.account_profile()?;
            profile.wall_high_water = profile.wall_high_water.max(save.wall);
            self.save_account(&profile)?;
        }
        Ok(())
    }
}

impl RuntimeRepository {
    pub fn reader_resume_candidate(&self, scope: RecoveryScope) -> Result<Option<ReaderResumeCandidate>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
            let Some(candidate) = work.read_reader_resume_candidate(room)? else { return Ok(None); };
            let current = work.group_record(room)?.ok_or(Error::OwnerMismatch)?;
            work.exact_reader_resume_capture(scope, &current, &candidate)?;
            Ok(Some(candidate))
        })
    }
}
