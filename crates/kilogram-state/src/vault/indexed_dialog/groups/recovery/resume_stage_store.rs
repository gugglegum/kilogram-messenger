//! One immutable publisher stage and bounded public relay state per room.
//! Lifecycle observations never install a new member or provider.
use super::*;

const OFFER: &[u8] = b"vault room resume observed offer/v1";
const PUB_STAGE: &[u8] = b"vault room resume publisher stage/v1";
const READER_STAGE: &[u8] = b"vault room resume reader stage/v1";
const PUBLIC_CAP: usize = group::MAX_CONTROL * 3 + 48 * 1024;
const SEALED_CAP: usize = PUBLIC_CAP + group::SNAPSHOT_LIMIT + 2048;
pub(in crate::vault::indexed_dialog) const RESUME_STAGE_OPERATION_LIMIT: usize = SEALED_CAP + 2048;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedResumeOffer {
    pub checkpoints: [group::Signed<recovery::ResumeCheckpoint>; 2],
    pub offer: recovery::ResumeOffer,
    pub holder_vote: Option<group::Signed<recovery::ResumeReader>>,
}

impl ObservedResumeOffer {
    pub fn display(&self) -> Result<Id> {
        Ok(group::digest(b"kg/room-recovery/display-earlier-offer/v1", &encode(&(
            &self.checkpoints, &self.offer.request, &self.offer.successor,
        ))?))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PublisherResumeStage {
    pub envelope: recovery::ResumeStageEnvelope,
    pub predecessor: Id,
    provider: Vec<u8>,
}

impl Drop for PublisherResumeStage {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.provider.zeroize();
    }
}

impl PublisherResumeStage {
    pub fn new(envelope: recovery::ResumeStageEnvelope, predecessor: Id, provider: Zeroizing<Vec<u8>>) -> Result<Self> {
        let value = Self { envelope, predecessor, provider: provider.to_vec() };
        value.check_private()?;
        Ok(value)
    }

    fn check_private(&self) -> Result<()> {
        if self.predecessor == [0; 32] || self.provider.is_empty() || self.provider.len() > group::SNAPSHOT_LIMIT {
            return Err(Error::Integrity("resume publisher workspace"));
        }
        Ok(())
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> { Zeroizing::new(self.provider.clone()) }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedReaderResumeStage {
    pub envelope: recovery::ResumeStageEnvelope,
    pub confirmation: Option<group::Signed<recovery::ResumeReaderStage>>,
}

#[derive(Clone, Serialize)]
pub struct SaveObservedResumeOffer {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub value: ObservedResumeOffer,
}

#[derive(Clone, Serialize)]
pub struct SaveResumeHolderVote {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub displayed: Id,
    pub vote: group::Signed<recovery::ResumeReader>,
}

#[derive(Clone, Serialize)]
pub struct SaveResumePublisherStage {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub displayed: Id,
    pub sealed: PublisherResumeStage,
}

#[derive(Clone, Serialize)]
pub struct SaveObservedReaderResumeStage {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub envelope: recovery::ResumeStageEnvelope,
}

#[derive(Clone, Serialize)]
pub struct SaveResumeReaderVote {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_revision: u64,
    pub wall: u64,
    pub displayed: Id,
    pub signed: group::Signed<recovery::ResumeReaderStage>,
}

pub(super) struct CurrentResumePublisher {
    pub(super) record: Record,
    pub(super) cutover: recovery::ConfirmedCreatorLeaf,
    pub(super) policy: recovery::VerifiedPolicy,
    pub(super) role: recovery::ResumeRoomRole,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn resume_current_record(&mut self, scope: RecoveryScope, generation: u64, revision: u64, wall: u64) -> Result<Record> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        let settings = self.read_recovery_settings()?;
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        if settings.generation != generation || !settings.allows(scope) || wall < self.account_profile()?.wall_high_water
            || record.revision != revision || record.phase != Phase::Active
            || record.kind()? != kilogram_protocol::channels_v1::Kind::Channel || record.closure.is_some() || record.conflict.is_some()
        {
            return Err(Error::PolicyRejected("resume room authority changed"));
        }
        Ok(record)
    }

    pub(super) fn resume_current_publisher(&mut self, scope: RecoveryScope, record: Record) -> Result<CurrentResumePublisher> {
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Err(Error::OwnerMismatch); };
        let own = record.local.as_ref().filter(|row| record.roster.contains(row)).ok_or(Error::OwnerMismatch)?;
        let (pinned, cutover, role) = if let Some(active) = self.active_creator_continuation(room)? {
            if active.scope != scope { return Err(Error::Conflict); }
            active.checked(&record)?;
            (active.prior.clone(), active.certificate.clone(), recovery::ResumeRoomRole::Publisher)
        } else {
            let pinned = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
            let holder = pinned.policy.data.holder;
            if leaf != holder || own.data.id != holder { return Err(Error::Conflict); }
            let commit = self.room_recovery_decision(room)?.ok_or(Error::OwnerMismatch)?;
            (pinned, commit.certificate(), recovery::ResumeRoomRole::Holder)
        };
        let old = &pinned.policy.data;
        if old.revision != revision || !old.allow_cut { return Err(Error::Conflict); }
        let verified = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)
            .map_err(|_| Error::Conflict)?;
        if role == recovery::ResumeRoomRole::Holder {
            let holder = verified.exact_member(old.holder).map_err(|_| Error::Conflict)?;
            if own.data.peer.device != holder.device || own.data.peer.certificate != holder.floor.digest
                || &own.data.peer.account != holder.floor.authority.as_bytes()
            { return Err(Error::Conflict); }
        }
        let change = record.creator_history.transition_to(cutover.holder_stage.data.head).ok_or(Error::Conflict)?;
        if change.after != record.creator() { return Err(Error::Conflict); }
        cutover.check(&verified, change.parent, old.roster, change.child, change.decision).map_err(|_| Error::Conflict)?;
        Ok(CurrentResumePublisher { record, cutover, policy: verified, role })
    }

    fn validate_observed_resume(&self, current: &CurrentResumePublisher, value: &ObservedResumeOffer) -> Result<()> {
        let checkpoint = &value.checkpoints[0].data;
        if checkpoint.parent != current.record.head || checkpoint.roster != current.record.roster {
            return Err(Error::Conflict);
        }
        let checked = current.policy.check_reader_resume_offer(&current.cutover, value.checkpoints.each_ref(), &value.offer)
            .map_err(|_| Error::Conflict)?;
        if let Some(vote) = &value.holder_vote {
            checked.check_local_vote(recovery::ResumeRoomRole::Holder, vote).map_err(|_| Error::Conflict)?;
        }
        Ok(())
    }

    pub(super) fn observed_resume_offer(&mut self, room: Id) -> Result<Option<ObservedResumeOffer>> {
        self.get(retained_key(room, OFFER)?)?.map(|raw| runtime2::unpack(&raw, PUBLIC_CAP)).transpose()
    }

    pub(super) fn publisher_resume_stage(&mut self, room: Id) -> Result<Option<PublisherResumeStage>> {
        self.get(retained_key(room, PUB_STAGE)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), SEALED_CAP)).transpose()
    }

    pub(super) fn clear_pending_resume_publisher(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, PUB_STAGE)?)?;
        self.clear_observed_resume_offer(room)
    }

    pub(super) fn clear_observed_resume_offer(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, OFFER)?)
    }

    fn reader_resume_stage(&mut self, room: Id) -> Result<Option<ObservedReaderResumeStage>> {
        self.get(retained_key(room, READER_STAGE)?)?.map(|raw| runtime2::unpack(&raw, PUBLIC_CAP)).transpose()
    }

    pub(super) fn clear_observed_reader_resume_stage(&mut self, room: Id) -> Result<()> {
        self.remove(retained_key(room, READER_STAGE)?)
    }

    pub(super) fn set_resume_wall_floor(&mut self, wall: u64) -> Result<()> {
        let mut profile = self.account_profile()?;
        if wall <= profile.wall_high_water { return Ok(()); }
        profile.wall_high_water = wall;
        self.save_account(&profile)
    }

    fn save_resume_public<T: Serialize>(&mut self, room: Id, name: &[u8], value: &T, wall: u64) -> Result<()> {
        let raw = runtime2::packed(value, PUBLIC_CAP)?;
        self.put(retained_key(room, name)?, &raw, 0, true)?;
        self.set_resume_wall_floor(wall)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_observed_resume_offer(&mut self, update: &SaveObservedResumeOffer) -> Result<()> {
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let current = self.resume_current_publisher(update.scope, record)?;
        self.validate_observed_resume(&current, &update.value)?;
        if let Some(before) = self.observed_resume_offer(current.record.id())? {
            if before.checkpoints != update.value.checkpoints || before.offer != update.value.offer
                || before.holder_vote.is_some() && before.holder_vote != update.value.holder_vote
            { return Err(Error::Conflict); }
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn save_observed_resume_offer(&mut self, update: &SaveObservedResumeOffer) -> Result<()> {
        self.check_save_observed_resume_offer(update)?;
        self.save_resume_public(update.value.offer.request.data.room, OFFER, &update.value, update.wall)
    }

    fn resume_holder_vote(&mut self, update: &SaveResumeHolderVote) -> Result<(Id, ObservedResumeOffer)> {
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let current = self.resume_current_publisher(update.scope, record)?;
        if current.role != recovery::ResumeRoomRole::Holder { return Err(Error::OwnerMismatch); }
        let mut offer = self.observed_resume_offer(current.record.id())?.ok_or(Error::OwnerMismatch)?;
        if offer.display()? != update.displayed || offer.holder_vote.as_ref().is_some_and(|known| known != &update.vote) {
            return Err(Error::Conflict);
        }
        offer.holder_vote = Some(update.vote.clone());
        self.validate_observed_resume(&current, &offer)?;
        Ok((current.record.id(), offer))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_resume_holder_vote(&mut self, update: &SaveResumeHolderVote) -> Result<()> {
        self.resume_holder_vote(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_resume_holder_vote(&mut self, update: &SaveResumeHolderVote) -> Result<()> {
        let (room, offer) = self.resume_holder_vote(update)?;
        self.save_resume_public(room, OFFER, &offer, update.wall)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_resume_publisher_stage(&mut self, update: &SaveResumePublisherStage) -> Result<bool> {
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let current = self.resume_current_publisher(update.scope, record)?;
        if current.role != recovery::ResumeRoomRole::Publisher { return Err(Error::OwnerMismatch); }
        let room = current.record.id();
        let known = self.observed_resume_offer(room)?.ok_or(Error::OwnerMismatch)?;
        self.validate_observed_resume(&current, &known)?;
        let staged = &update.sealed.envelope;
        if known.offer != staged.offer || known.checkpoints != staged.checkpoints
            || known.holder_vote.as_ref() != Some(&staged.votes[1]) || staged.publisher_stage.data.offered != update.wall
        { return Err(Error::Conflict); }
        let provider = self.get(key(Namespace::GroupSecrets, room)?)?.map(Zeroizing::new).ok_or(Error::OwnerMismatch)?;
        if group::digest(b"kg/room-recovery/staged-provider/v1", &provider) != update.sealed.predecessor {
            return Err(Error::Conflict);
        }
        staged.checked(&current.policy, &current.cutover).map_err(|_| Error::Conflict)?;
        update.sealed.check_private()?;
        if let Some(before) = self.publisher_resume_stage(room)? {
            if before.envelope == update.sealed.envelope && before.provider == update.sealed.provider
                && before.predecessor == update.sealed.predecessor
            {
                return Ok(false);
            }
            before.envelope.checked(&current.policy, &current.cutover).map_err(|_| Error::Conflict)?;
            if before.envelope.display().map_err(|_| Error::Conflict)? != update.displayed
                || !staged.is_renewal_of(&before.envelope) || before.provider != update.sealed.provider
                || before.predecessor != update.sealed.predecessor
                || self.committed_resume_for_room(room, staged.offer.request.data.old_reader)?.is_some()
            {
                return Err(Error::Conflict);
            }
        } else if known.display()? != update.displayed {
            return Err(Error::Conflict);
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_resume_publisher_stage(&mut self, update: &SaveResumePublisherStage) -> Result<()> {
        if self.check_save_resume_publisher_stage(update)? {
            let raw = Zeroizing::new(runtime2::packed(&update.sealed, SEALED_CAP)?);
            self.put(retained_key(update.sealed.envelope.offer.request.data.room, PUB_STAGE)?,
                &raw, (SEALED_CAP - raw.len()) as u64, true)?;
            self.set_resume_wall_floor(update.wall)?;
        }
        Ok(())
    }

    fn validate_reader_resume_stage(&mut self, scope: RecoveryScope, record: &Record,
        envelope: &recovery::ResumeStageEnvelope) -> Result<recovery::AuthorizedResume> {
        let saved = self.read_reader_resume_candidate(record.id())?.ok_or(Error::OwnerMismatch)?;
        self.exact_reader_resume_capture(scope, record, &saved)?;
        if saved.offer != envelope.offer || saved.checkpoints != envelope.checkpoints { return Err(Error::Conflict); }
        let pinned = self.room_recovery_policy(record.id())?.ok_or(Error::OwnerMismatch)?;
        let known = self.room_observed_reader_decision(record.id())?.ok_or(Error::OwnerMismatch)?;
        let old = &pinned.policy.data;
        let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &old.members, old.creator, old.roster)
            .map_err(|_| Error::Conflict)?;
        envelope.checked(&policy, &known.proof).map_err(|_| Error::Conflict)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_observed_reader_resume_stage(&mut self, update: &SaveObservedReaderResumeStage) -> Result<bool> {
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        self.validate_reader_resume_stage(update.scope, &record, &update.envelope)?;
        if let Some(known) = self.reader_resume_stage(record.id())? {
            if known.envelope == update.envelope { return Ok(false); }
            if !update.envelope.is_renewal_of(&known.envelope) { return Err(Error::Conflict); }
        }
        if !(update.envelope.publisher_stage.data.offered..update.envelope.publisher_stage.data.expires).contains(&update.wall) {
            return Err(Error::PolicyRejected("resume stage consent expired"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_observed_reader_resume_stage(&mut self, update: &SaveObservedReaderResumeStage) -> Result<()> {
        if !self.check_save_observed_reader_resume_stage(update)? { return Ok(()); }
        let value = ObservedReaderResumeStage { envelope: update.envelope.clone(), confirmation: None };
        self.save_resume_public(update.envelope.offer.request.data.room, READER_STAGE, &value, update.wall)
    }

    fn confirmed_resume_reader(&mut self, update: &SaveResumeReaderVote) -> Result<(Id, ObservedReaderResumeStage)> {
        let record = self.resume_current_record(update.scope, update.settings_generation, update.expected_revision, update.wall)?;
        let mut state = self.reader_resume_stage(record.id())?.ok_or(Error::OwnerMismatch)?;
        let exact = self.validate_reader_resume_stage(update.scope, &record, &state.envelope)?;
        if state.envelope.display().map_err(|_| Error::Conflict)? != update.displayed
            || state.envelope.publisher_stage.data != update.signed.data
            || !(update.signed.data.offered..update.signed.data.expires).contains(&update.wall)
            || state.confirmation.as_ref().is_some_and(|known| known != &update.signed)
        { return Err(Error::Conflict); }
        exact.check_stage_signature(&update.signed, recovery::ResumeStageRole::Reader).map_err(|_| Error::Conflict)?;
        state.confirmation = Some(update.signed.clone());
        Ok((record.id(), state))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_resume_reader_vote(&mut self, update: &SaveResumeReaderVote) -> Result<()> {
        self.confirmed_resume_reader(update).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_resume_reader_vote(&mut self, update: &SaveResumeReaderVote) -> Result<()> {
        let (room, state) = self.confirmed_resume_reader(update)?;
        self.save_resume_public(room, READER_STAGE, &state, update.wall)
    }
}

impl RuntimeRepository {
    pub fn observed_resume_offer(&self, scope: RecoveryScope) -> Result<Option<ObservedResumeOffer>> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        self.observed_resume_offer_by_room(room)
    }

    pub fn observed_resume_offer_by_room(&self, room: Id) -> Result<Option<ObservedResumeOffer>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.observed_resume_offer(room))
    }

    pub fn room_publisher_resume_stage(&self, scope: RecoveryScope) -> Result<Option<PublisherResumeStage>> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            let record = work.group_record(room)?.ok_or(Error::OwnerMismatch)?;
            let current = work.resume_current_publisher(scope, record)?;
            if current.role != recovery::ResumeRoomRole::Publisher { return Err(Error::OwnerMismatch); }
            work.publisher_resume_stage(room)
        })
    }

    pub fn reader_resume_stage_state(&self, scope: RecoveryScope) -> Result<Option<ObservedReaderResumeStage>> {
        let RecoveryScope::Room { room, .. } = scope else { return Err(Error::OwnerMismatch); };
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            let Some(state) = work.reader_resume_stage(room)? else { return Ok(None); };
            let record = work.group_record(room)?.ok_or(Error::OwnerMismatch)?;
            work.validate_reader_resume_stage(scope, &record, &state.envelope)?;
            Ok(Some(state))
        })
    }

    pub fn observed_reader_resume_stage(&self, scope: RecoveryScope) -> Result<Option<recovery::ResumeStageEnvelope>> {
        Ok(self.reader_resume_stage_state(scope)?.map(|value| value.envelope))
    }
}
