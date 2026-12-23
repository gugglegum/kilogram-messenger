//! Protected metadata for a holder's exact room cutover. The ordinary room
//! writer cannot use this to authorize publication, membership changes or Close.
use super::super::RecoveryScope;
use super::*;
use kilogram_protocol::recovery_room_v1 as recovery;

mod routes;
mod coordination;
mod introductions;
mod introduction_plan;
mod candidate_keys;
mod lost_member_catalogue;
mod legacy_local_seat;
pub use legacy_local_seat::{LegacyLocalSeat, StoreLegacyLocalSeat};
pub(in crate::vault::indexed_dialog) use legacy_local_seat::LEGACY_LOCAL_SEAT_OPERATION_LIMIT;
mod lost_member_keys;
pub use lost_member_keys::{LostMemberKeys, SaveLostMemberKeys};
pub(in crate::vault::indexed_dialog) use lost_member_keys::LOST_MEMBER_KEY_OPERATION_LIMIT;
mod candidate_intent;
mod lost_member_candidate;
mod lost_member_offer;
mod lost_member_stage;
mod lost_member_welcome;
mod lost_member_issuer_commit;
mod lost_member_effect;
mod lost_member_activate;
mod lost_member_issuer_result;
mod lost_member_candidate_result;
pub use lost_member_issuer_commit::{CommitLostMemberIssuer, CommittedLostMember};
pub use lost_member_activate::{ActivateLostMember, ActiveLostMember};
pub use lost_member_issuer_result::AcknowledgeLostMemberActivation;
pub use lost_member_candidate_result::ConfirmLostMemberActivationReceipt;
pub(in crate::vault::indexed_dialog) use lost_member_issuer_commit::LOST_MEMBER_COMMIT_OPERATION_LIMIT;
pub(in crate::vault::indexed_dialog) use lost_member_activate::LOST_MEMBER_ACTIVATE_OPERATION_LIMIT;
pub use lost_member_welcome::{SaveObservedLostMemberWelcome, ObservedLostMemberWelcome, ConfirmedLostMemberWelcome, ConfirmLostMemberWelcome};
pub(in crate::vault::indexed_dialog) use lost_member_welcome::LOST_MEMBER_CONFIRM_OPERATION_LIMIT;
mod lost_member_direction;
pub use lost_member_stage::{LostMemberIssuerStage, SaveLostMemberIssuerStage};
pub use lost_member_direction::LostMemberIssuerDirection;
pub(in crate::vault::indexed_dialog) use lost_member_stage::LOST_MEMBER_STAGE_OPERATION_LIMIT;
pub use lost_member_candidate::{LostMemberCandidateState, SaveLostMemberCandidate};
pub use lost_member_offer::ObservedLostMemberOffer;
pub(in crate::vault::indexed_dialog) use lost_member_candidate::LOST_MEMBER_OPERATION_LIMIT;
mod holder_direction;
mod holder_observation;
mod holder_confirmation;
mod holder_stage_choice;
mod candidate_renewal;
mod resumed_reader;
mod reader_resume_reservation;
mod resume_stage_store;
pub use resume_stage_store::{ObservedResumeOffer, ObservedReaderResumeStage, PublisherResumeStage, SaveObservedResumeOffer, SaveResumeHolderVote, SaveResumePublisherStage, SaveObservedReaderResumeStage, SaveResumeReaderVote};
mod resume_broker_store;
pub use resume_broker_store::{ReaderResumeBroker, ReaderResumeBrokerEffect, UpdateReaderResumeBroker, SaveObservedResumeCheckpoints};
mod resume_publisher_commit;
pub use resume_publisher_commit::{CommittedReaderAtPublisher, CommitReaderResumeAtPublisher};
mod resume_holder_commit;
pub use resume_holder_commit::{HolderResumeReceipt, ApplyReaderResumeAtHolder};
pub(in crate::vault::indexed_dialog) use reader_resume_reservation::RESUME_READER_OPERATION_LIMIT;
pub(in crate::vault::indexed_dialog) use resume_stage_store::RESUME_STAGE_OPERATION_LIMIT;
pub(in crate::vault::indexed_dialog) use resume_broker_store::RESUME_BROKER_OPERATION_LIMIT;
pub use reader_resume_reservation::{ReaderResumeCandidate, SaveReaderResumeCandidate};
pub use resumed_reader::{ApplyResumedReader, ResumeBoundary};
pub use holder_stage_choice::SaveHolderStageChoice;
pub use candidate_renewal::{CandidateRenewal, CandidateRenewalAction, SaveCandidateRenewal};
mod candidate_observed_stage;
mod continuing_reader;
mod reader_observation;
mod reader_cuts;
mod active_creator;
pub use reader_cuts::{RoomCutProgress, SaveRoomCutProgress};
pub use active_creator::ActiveCreatorContinuation;
pub use continuing_reader::{ApplyContinuingReader, ReaderEvidence, ReaderGap};
pub use reader_observation::{ReaderBoundary, SaveObservedReaderDecision};
mod candidate_confirmation;
pub use holder_confirmation::{ReadyHolderCommit, SaveHolderConfirmation};
pub use candidate_observed_stage::SaveObservedCandidateStage;
pub use candidate_confirmation::{ActivateCreatorCandidate, CandidateConfirmation, SaveCandidateConfirmation};
pub use candidate_keys::{CandidateKeys, SaveRoomCandidateKeys};
pub(in crate::vault::indexed_dialog) use candidate_keys::CANDIDATE_KEY_OPERATION_LIMIT;
pub use candidate_intent::{CandidateIntent, CandidateProposal, SaveCandidateIntent};
pub use holder_direction::{SaveHolderDirection, SelectedHolderDirection};
pub use holder_observation::{ObservedCreatorOffer, SaveObservedCreatorOffer};
pub use introduction_plan::{ReadyRoomDirections, RoomIntroductionPlan, SaveRoomIntroductionPlan};
pub use coordination::{RoomPolicyProgress, SaveRoomPolicyProgress};
pub use introductions::{RoomIntroductionPair, SaveRoomIntroductionPair};
pub use routes::{ActiveRoomRoute, LiveRoomRoute, RoomLocalDirection, SaveLiveRoomRoute, SaveRoomLocalDirection};

const META_CAP: usize = 96 * 1024;
const HOLDER_RESULT_CAP: usize = group::MAX_CONTROL * 2 + 24 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct RecoveryPolicyProof {
    pub policy: group::Signed<recovery::Policy>,
    pub receipts: group::Limited<group::Signed<recovery::PolicyReceipt>, { group::MEMBERS }>,
}

#[derive(Clone, Serialize)]
pub struct ReplaceCreator {
    pub expected_revision: u64,
    pub wall: u64,
    pub settings_generation: u64,
    pub intent: group::Signed<recovery::Intent>,
    pub successor: recovery::SuccessorLeafProof,
    pub key_package: group::Limited<u8, { group::MAX_CONTROL }>,
    pub stage: group::Signed<recovery::Stage>,
    pub confirmed: group::Signed<recovery::Stage>,
    pub decision: group::Signed<recovery::Decision>,
    pub commit: group::Limited<u8, { group::MAX_CONTROL }>,
    pub welcome: group::Limited<u8, { group::MAX_CONTROL }>,
    pub group: Box<Apply>,
    pub channel: Option<Box<ChannelApply>>,
}

impl RecoveryPolicyProof {
    pub fn validate(&self, before: &Record, roster: Id) -> Result<recovery::VerifiedPolicy> {
        let policy = &self.policy.data;
        let kind = match before.kind()? {
            kilogram_protocol::channels_v1::Kind::Group => recovery::Kind::Group,
            kilogram_protocol::channels_v1::Kind::Channel => recovery::Kind::Channel,
        };
        if kind != policy.kind
            || before.id() != policy.room
            || before.head != policy.head
            || before.roster.len() != policy.members.len()
            || before.phase != Phase::Active
            || before.genesis_digest()? != policy.genesis
            || policy.opening.data.roster != before.roster || policy.opening.data.creator != before.creator()
        {
            return Err(Error::Conflict);
        }
        let creator = before
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == before.creator())
            .ok_or(Error::Integrity("effective creator leaf"))?;
        // The policy is signed for scoped identities that the Owner verified
        // during preparation. Bind the signed membership to the actual roster.
        for (leaf, member) in before.roster.iter().zip(policy.members.iter()) {
            if leaf.data.id != member.leaf
                || leaf.data.peer.device != member.device
                || &leaf.data.peer.account != member.floor.authority.as_bytes()
                || leaf.data.peer.certificate != member.floor.digest
            {
                return Err(Error::Conflict);
            }
        }
        recovery::Policy::verify(
            &self.policy,
            &self.receipts,
            &policy.members,
            creator.data.id,
            roster,
        )
        .map_err(|_| Error::PolicyRejected("room recovery policy changed"))
    }
}

pub(in crate::vault::indexed_dialog) fn check_holder_replacement(
    before: &Record,
    policy: &RecoveryPolicyProof,
    operation: &ReplaceCreator,
) -> Result<Id> {
    let room = before.id();
    let intent = &operation.intent.data;
    let binding = &policy.policy.data;
    let next = &operation.group.record;
    if before.revision != operation.expected_revision
        || operation.group.before != Some(before.revision)
        || intent.room != room
        || next.origin != before.origin
        || next.id() != room
        || next.phase != Phase::Active
        || before.local.as_ref().map(|leaf| leaf.data.id) != Some(binding.holder)
        || next.local != before.local
        || operation.group.request.is_some()
        || !operation.group.history.is_empty()
        || next.events != before.events
        || next.gaps != before.gaps
        || next.debts != before.debts
        || next.seen != before.seen
    {
        return Err(Error::Conflict);
    }
    let roster = group::digest(b"kg/room-recovery/roster/v1", &encode(&before.roster)?);
    let policy = policy.validate(before, roster)?;
    let package = group::digest(b"kg/room-recovery/key-package/v1", &operation.key_package);
    let checked = policy
        .check_creator_successor(&operation.intent, &operation.successor, before.head, roster, package)
        .map_err(|_| Error::PolicyRejected("room recovery authority changed"))?;
    checked
        .check_stage(&operation.stage, &operation.confirmed)
        .map_err(|_| Error::Conflict)?;
    let stage = &operation.stage.data;
    if stage.head != next.head
        || stage.roster != group::digest(b"kg/room-recovery/roster/v1", &encode(&next.roster)?)
        || stage.commit != group::digest(b"kg/room-recovery/commit/v1", &operation.commit)
        || stage.welcome != group::digest(b"kg/room-recovery/welcome/v1", &operation.welcome)
        || !matches!(&operation.group.secrets, SecretChange::Replace(_))
        || operation.channel.is_some()
            != (before.kind()? == kilogram_protocol::channels_v1::Kind::Channel)
    {
        return Err(Error::Conflict);
    }
    let added = next
        .roster
        .iter()
        .find(|leaf| leaf.data.id == intent.new_leaf.leaf)
        .ok_or(Error::Conflict)?;
    if added != operation.successor.leaf()
        || added.data.peer.device != intent.new_leaf.device
        || &added.data.peer.account != intent.new_leaf.floor.authority.as_bytes()
        || next.roster.len() != before.roster.len()
        || next
            .roster
            .iter()
            .any(|leaf| leaf.data.id == intent.old_leaf)
        || before
            .roster
            .iter()
            .filter(|leaf| leaf.data.id != intent.old_leaf)
            .any(|leaf| !next.roster.contains(leaf))
    {
        return Err(Error::Conflict);
    }
    let decision = checked
        .check_decision(stage, &operation.decision)
        .map_err(|_| Error::Conflict)?;
    let mut creator = before.creator_history.clone();
    creator.append(
        before.origin.first_known_creator(),
        next.head,
        CreatorReplacement {
            parent: before.head,
            child: next.head,
            before: before.creator(),
            after: added.data.peer,
            decision,
        },
    )?;
    if creator != next.creator_history
        || next.creator() != added.data.peer
        || encode(&(
            &operation.intent,
            &operation.decision,
            &operation.commit,
            &operation.welcome,
        ))?
        .len()
            > META_CAP
    {
        return Err(Error::Conflict);
    }
    Ok(decision)
}

// Append to groups/recovery.rs after the signed policy and holder validation.
// Only an exact holder decision may enter the alternate bookkeeping path.
#[derive(Clone, Serialize)]
pub struct SavePolicy {
    pub room: Id,
    pub expected_revision: u64,
    pub proof: RecoveryPolicyProof,
    pub wall: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HolderDecision {
    pub material: recovery::CreatorStageMaterial,
    pub intent: group::Signed<recovery::Intent>,
    pub successor: recovery::SuccessorLeafProof,
    pub holder_stage: group::Signed<recovery::Stage>,
    pub candidate_stage: group::Signed<recovery::Stage>,
    pub decision: group::Signed<recovery::Decision>,
    pub commit: group::Limited<u8, { group::MAX_CONTROL }>,
    pub welcome: group::Limited<u8, { group::MAX_CONTROL }>,
}

pub(super) fn retained_key(room: Id, domain: &[u8]) -> Result<Key> {
    Key::hash(
        ACCOUNT_OWNER as u8,
        Namespace::Recovery,
        group::digest(domain, &room),
    )
}

fn roster_digest(record: &Record) -> Result<Id> {
    Ok(group::digest(
        b"kg/room-recovery/roster/v1",
        &encode(&record.roster)?,
    ))
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_recovery_policy(&mut self, room: Id) -> Result<Option<RecoveryPolicyProof>> {
        self.get(retained_key(room, b"vault room recovery policy/v1")?)?
            .map(|raw| runtime2::unpack(&raw, META_CAP))
            .transpose()
    }

    fn room_recovery_decision(&mut self, room: Id) -> Result<Option<HolderDecision>> {
        self.get(retained_key(room, b"vault holder recovery result/v1")?)?
            .map(|raw| runtime2::unpack(&raw, HOLDER_RESULT_CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn has_exact_room_recovery_permission(
        &mut self,
        room: Id,
        leaf: Id,
        revision: u64,
    ) -> Result<bool> {
        let Some(policy) = self.room_recovery_policy(room)? else {
            return Ok(false);
        };
        let Some(record) = self.group_record(room)? else {
            return Ok(false);
        };
        if record
            .local
            .as_ref()
            .is_none_or(|own| own.data.id != leaf || !record.roster.contains(own))
            || policy.policy.data.revision != revision
            || policy.policy.data.holder != leaf
            || policy.policy.data.head != record.head
            || record.phase != Phase::Active
        {
            return Ok(false);
        }
        policy.validate(&record, roster_digest(&record)?)?;
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_recovery_policy(
        &mut self,
        save: &SavePolicy,
    ) -> Result<()> {
        let room = self.group_record(save.room)?.ok_or(Error::OwnerMismatch)?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || room.revision != save.expected_revision
            || save.wall < self.account_profile()?.wall_high_water
            || room
                .local
                .as_ref()
                .is_none_or(|member| !room.roster.contains(member))
        {
            return Err(Error::PolicyRejected(
                "room recovery policy no longer current",
            ));
        }
        save.proof.validate(&room, roster_digest(&room)?)?;
        let choice = self.room_policy_choice(save.room)?.ok_or(Error::OwnerMismatch)?;
        if choice.policy != save.proof.policy || !save.proof.receipts.contains(&choice.own) {
            return Err(Error::Conflict);
        }
        if let Some(previous) = self.room_recovery_policy(save.room)?
            && previous.policy.data.revision >= save.proof.policy.data.revision
        {
            return Err(Error::Conflict);
        }
        runtime2::packed(&save.proof, META_CAP)?;
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_save_room_recovery_policy(
        &mut self,
        save: &SavePolicy,
    ) -> Result<()> {
        let raw = Zeroizing::new(runtime2::packed(&save.proof, META_CAP)?);
        self.put(
            retained_key(save.room, b"vault room recovery policy/v1")?,
            &raw,
            0,
            true,
        )
    }

    pub(in crate::vault::indexed_dialog) fn check_replace_room_creator(
        &mut self,
        replace: &ReplaceCreator,
    ) -> Result<bool> {
        let id = replace.intent.data.room;
        if let Some(retained) = self.room_recovery_decision(id)? {
            if retained.intent == replace.intent
                && retained.decision == replace.decision
                && retained.successor == replace.successor
                && retained.holder_stage == replace.stage
                && retained.candidate_stage == replace.confirmed
                && retained.commit == replace.commit
                && retained.welcome == replace.welcome
            {
                return Ok(false);
            }
            return Err(Error::PolicyRejected("previous room recovery is retained"));
        }
        let room = self.group_record(id)?.ok_or(Error::OwnerMismatch)?;
        let policy = self.room_recovery_policy(id)?.ok_or(Error::OwnerMismatch)?;
        let staged = self.read_room_holder_stage(id)?.ok_or(Error::OwnerMismatch)?;
        let settings = self.read_recovery_settings()?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || replace.wall < self.account_profile()?.wall_high_water
            || settings.generation != replace.settings_generation
            || staged.predecessor != self.room_provider_stamp(id)?
            || !staged.matches_commit(replace)?
            || !settings.allows(RecoveryScope::Room {
                room: id,
                leaf: policy.policy.data.holder,
                revision: policy.policy.data.revision,
            })
        {
            return Err(Error::PolicyRejected(
                "room recovery permission no longer current",
            ));
        }
        check_holder_replacement(&room, &policy, replace)?;
        if !(staged.created..staged.expires).contains(&replace.wall) {
            let ready = self.ready_room_holder_commit(id)?.ok_or(Error::OwnerMismatch)?;
            if ready.settings_generation != replace.settings_generation || ready.candidate != replace.confirmed
                || !settings.allows(ready.scope) { return Err(Error::Conflict); }
            let package = group::digest(b"kg/room-recovery/key-package/v1", &staged.key_package);
            let verified = policy.validate(&room, roster_digest(&room)?)?;
            let exact = verified.check_creator_successor(&staged.intent, &staged.successor, room.head,
                policy.policy.data.roster, package).map_err(|_| Error::Conflict)?;
            let [holder, _] = ready.renewed.as_ref().ok_or(Error::OwnerMismatch)?;
            if self.room_holder_choice(id)?.as_ref() != Some(holder) { return Err(Error::Conflict); }
            ready.authorization_until(&staged, &exact, replace.wall)?;
        }
        self.group_check_with_creator_replacement(&replace.group, true)?;
        if let Some(channel) = &replace.channel {
            self.check_channel_apply(&replace.group, channel)?;
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn apply_replace_room_creator(
        &mut self,
        replace: ReplaceCreator,
    ) -> Result<()> {
        if !self.check_replace_room_creator(&replace)? {
            return Ok(());
        }
        let id = replace.intent.data.room;
        let stage = self.read_room_holder_stage(id)?.ok_or(Error::OwnerMismatch)?;
        self.remove(retained_key(id, ROOM_RECOVERY_WORK)?)?;
        self.remove_holder_confirmation(id)?;
        self.remove_room_holder_choice(id)?;
        let retained = HolderDecision {
            material: stage.material.clone(),
            intent: replace.intent,
            successor: replace.successor,
            holder_stage: replace.stage,
            candidate_stage: replace.confirmed,
            decision: replace.decision,
            commit: replace.commit,
            welcome: replace.welcome,
        };
        let raw = Zeroizing::new(runtime2::packed(&retained, HOLDER_RESULT_CAP)?);
        self.put(
            retained_key(id, b"vault holder recovery result/v1")?,
            &raw,
            0,
            true,
        )?;
        if let Some(change) = replace.channel {
            self.apply_channel(*replace.group, *change)?;
        } else {
            self.group_apply(*replace.group)?;
        }
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(replace.wall);
        self.save_account(&profile)
    }
}

impl RuntimeRepository {
    pub fn room_recovery_pinned_policy(&self, room: Id) -> Result<Option<RecoveryPolicyProof>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_recovery_policy(room))
    }

    pub fn room_recovery_current_policy(&self, room: Id) -> Result<Option<RecoveryPolicyProof>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        self.read_groups(|work| {
            let Some(proof) = work.room_recovery_policy(room)? else { return Ok(None); };
            let Some(record) = work.group_record(room)? else { return Ok(None); };
            if record.head != proof.policy.data.head || record.phase != Phase::Active
                || record.local.as_ref().is_none_or(|own| !record.roster.contains(own))
            {
                return Ok(None);
            }
            proof.validate(&record, roster_digest(&record)?)?;
            Ok(Some(proof))
        })
    }
}

// Protected state inside indexed_dialog/groups/recovery.rs. This single
// account-wide work slot cannot be silently recycled to another room.
const ROOM_RECOVERY_STAGE_CAP: usize = 320 * 1024;
pub(in crate::vault::indexed_dialog) const ROOM_RECOVERY_STAGE_OP_LIMIT: usize = ROOM_RECOVERY_STAGE_CAP + 2048;
const ROOM_RECOVERY_WORK: &[u8] = b"vault room holder prepared/v1";
#[derive(Clone, Serialize, Deserialize)]
pub struct RoomHolderStage {
    pub expected_revision: u64,
    pub predecessor: Id,
    pub created: u64,
    pub expires: u64,
    pub intent: group::Signed<recovery::Intent>,
    pub successor: recovery::SuccessorLeafProof,
    pub key_package: group::Limited<u8, { group::MAX_CONTROL }>,
    pub stage: group::Signed<recovery::Stage>,
    pub material: recovery::CreatorStageMaterial,
    pub commit: group::Limited<u8, { group::MAX_CONTROL }>,
    pub welcome: group::Limited<u8, { group::MAX_CONTROL }>,
    provider: Vec<u8>,
}

impl Drop for RoomHolderStage {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.provider.zeroize();
    }
}

impl RoomHolderStage {
    pub fn from_staged(
        expected_revision: u64,
        predecessor: Id,
        created: u64,
        expires: u64,
        intent: group::Signed<recovery::Intent>,
        successor: recovery::SuccessorLeafProof,
        key_package: group::Limited<u8, { group::MAX_CONTROL }>,
        stage: group::Signed<recovery::Stage>,
        material: recovery::CreatorStageMaterial,
        commit: group::Limited<u8, { group::MAX_CONTROL }>,
        welcome: group::Limited<u8, { group::MAX_CONTROL }>,
        provider: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        if provider.is_empty() || provider.len() > group::SNAPSHOT_LIMIT {
            return Err(Error::Bound("room recovery provider stage"));
        }
        let stage = Self {
            expected_revision, predecessor, created, expires, intent, successor, key_package, stage, material,
            commit, welcome, provider: provider.to_vec(),
        };
        let _bytes = Zeroizing::new(runtime2::packed(&stage, ROOM_RECOVERY_STAGE_CAP)?);
        Ok(stage)
    }

    pub fn envelope(&self) -> recovery::CreatorStageEnvelope {
        recovery::CreatorStageEnvelope { material: self.material.clone(), holder_stage: self.stage.clone(), welcome: self.welcome.clone() }
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.provider.clone())
    }

    fn matches_commit(&self, value: &ReplaceCreator) -> Result<bool> {
        let SecretChange::Replace(raw) = &value.group.secrets else { return Ok(false); };
        let snapshot = group::scoped::borrowed_recovered_snapshot(raw).map_err(|_| Error::Conflict)?;
        Ok(self.intent == value.intent
            && self.successor == value.successor
            && self.key_package == value.key_package
            && self.stage == value.stage
            && self.material.after == value.group.record.roster
            && self.commit == value.commit
            && self.welcome == value.welcome
            && snapshot.is_some_and(|value| value.mls == self.provider))
    }
}

#[derive(Clone, Serialize)]
pub struct StoreRoomHolderStage {
    pub scope: RecoveryScope,
    pub proof: RoomHolderStage,
    pub settings_generation: u64,
    pub wall: u64,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_provider_stamp(&mut self, room: Id) -> Result<Id> {
        let previous = Zeroizing::new(self.get(key(Namespace::GroupSecrets, room)?)?.ok_or(Error::OwnerMismatch)?);
        Ok(group::digest(b"kg/room-recovery/staged-provider/v1", &previous))
    }

    pub(super) fn room_provider_fenced(&mut self, room: Id, head: group::Head) -> Result<bool> {
        if self.root.layout != RootLayout::RuntimeRecovery20 { return Ok(false); }
        Ok(self.read_room_holder_stage(room)?.is_some_and(|stage| stage.intent.data.parent == head)
            || self.lost_member_issuer_stage(room)?.is_some_and(|stage| stage.staged.issuer_stage.data.parent == head))
    }

    fn read_room_holder_stage(&mut self, room: Id) -> Result<Option<RoomHolderStage>> {
        self.get(retained_key(room, ROOM_RECOVERY_WORK)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), ROOM_RECOVERY_STAGE_CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_room_holder_stage(&mut self, update: &StoreRoomHolderStage) -> Result<bool> {
        let RecoveryScope::Room { room, leaf, revision } = update.scope else {
            return Err(Error::OwnerMismatch);
        };
        let settings = self.read_recovery_settings()?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || settings.generation != update.settings_generation
            || !settings.allows(update.scope)
            || update.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room preparation permission changed"));
        }
        let old = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let anchor = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
        let candidate = &update.proof;
        if candidate.predecessor != self.room_provider_stamp(room)?
            || old.revision != candidate.expected_revision
            || old.phase != Phase::Active
            || old.local.as_ref().is_none_or(|member| member.data.id != leaf || !old.roster.contains(member))
            || anchor.policy.data.holder != leaf
            || anchor.policy.data.revision != revision
            || !(candidate.created..candidate.expires).contains(&update.wall)
            || candidate.expires.saturating_sub(candidate.created) > 10 * 60
            || candidate.provider.is_empty()
            || candidate.provider.len() > group::SNAPSHOT_LIMIT
        {
            return Err(Error::Conflict);
        }
        let roster = roster_digest(&old)?;
        let policy = anchor.validate(&old, roster)?;
        let package = group::digest(b"kg/room-recovery/key-package/v1", &candidate.key_package);
        let checked = policy.check_creator_successor(&candidate.intent, &candidate.successor, old.head, roster, package)
            .map_err(|_| Error::PolicyRejected("room preparation authority changed"))?;
        checked.check_holder_stage(&candidate.stage).map_err(|_| Error::Conflict)?;
        if candidate.material.origin != anchor.policy.data.scoped_recovery_opening() || candidate.material.before != old.roster {
            return Err(Error::Conflict);
        }
        candidate.envelope().checked(&policy, &candidate.intent, &candidate.successor, package).map_err(|_| Error::Conflict)?;
        let old_leaf = candidate.intent.data.old_leaf;
        let replacement = candidate.successor.leaf();
        if candidate.material.after.len() != old.roster.len()
            || !old.roster.iter().zip(candidate.material.after.iter()).all(|(before, after)| {
                if before.data.id == old_leaf { after == replacement } else { after == before }
            })
            || candidate.stage.data.roster != group::digest(b"kg/room-recovery/roster/v1", &encode(&candidate.material.after)?)
            || candidate.stage.data.commit != group::digest(b"kg/room-recovery/commit/v1", &candidate.commit)
            || candidate.stage.data.welcome != group::digest(b"kg/room-recovery/welcome/v1", &candidate.welcome)
        {
            return Err(Error::Conflict);
        }
        let new = Zeroizing::new(runtime2::packed(candidate, ROOM_RECOVERY_STAGE_CAP)?);
        if let Some(retained) = self.read_room_holder_stage(room)? {
            let old = Zeroizing::new(runtime2::packed(&retained, ROOM_RECOVERY_STAGE_CAP)?);
            if old == new { return Ok(false); }
            return Err(Error::PolicyRejected("previous room stage needs reconciliation"));
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_room_holder_stage(&mut self, update: &StoreRoomHolderStage) -> Result<()> {
        if !self.check_room_holder_stage(update)? { return Ok(()); }
        let room = update.proof.intent.data.room;
        let raw = Zeroizing::new(runtime2::packed(&update.proof, ROOM_RECOVERY_STAGE_CAP)?);
        self.put(
            retained_key(room, ROOM_RECOVERY_WORK)?,
            &raw,
            (ROOM_RECOVERY_STAGE_CAP - raw.len()) as u64,
            true,
        )
    }
}

impl RuntimeRepository {
    pub fn room_recovery_holder_stage(&self, room: Id, request: group::RequestId) -> Result<Option<RoomHolderStage>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            let Some(value) = work.read_room_holder_stage(room)? else { return Ok(None); };
            if value.intent.data.room != room { return Err(Error::Integrity("room stage owner")); }
            if value.intent.data.request != request { return Err(Error::Conflict); }
            Ok(Some(value))
        })
    }
}

// Protected explicit room policy decision. A receipt is returned to the
// protocol only after the Owner reads it back from this exact slot.
#[derive(Clone, Serialize, Deserialize)]
pub struct RoomPolicyChoice {
    pub policy: group::Signed<recovery::Policy>,
    pub own: group::Signed<recovery::PolicyReceipt>,
}

#[derive(Clone, Serialize)]
pub struct SaveRoomPolicyChoice {
    pub current_revision: u64,
    pub wall: u64,
    pub choice: RoomPolicyChoice,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_policy_choice(&mut self, room: Id) -> Result<Option<RoomPolicyChoice>> {
        self.get(retained_key(room, b"vault room policy choice/v1")?)?
            .map(|raw| runtime2::unpack(&raw, META_CAP))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_room_policy_choice(
        &mut self,
        value: &SaveRoomPolicyChoice,
    ) -> Result<bool> {
        let pin = &value.choice.policy.data;
        let current = self.group_record(pin.room)?.ok_or(Error::OwnerMismatch)?;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || current.phase != Phase::Active
            || current.revision != value.current_revision
            || value.wall < self.account_profile()?.wall_high_water
            || current.id() != pin.room
            || current.head != pin.head
            || current.genesis_digest()? != pin.genesis
            || roster_digest(&current)? != pin.roster
        {
            return Err(Error::PolicyRejected(
                "room recovery approval no longer current",
            ));
        }
        let creator = current
            .roster
            .iter()
            .find(|row| row.data.peer == current.creator())
            .ok_or(Error::OwnerMismatch)?;
        let own = current
            .local
            .as_ref()
            .filter(|row| current.roster.contains(row))
            .ok_or(Error::OwnerMismatch)?;
        if value.choice.own.data.leaf != own.data.id || creator.data.id != pin.creator {
            return Err(Error::OwnerMismatch);
        }
        recovery::Policy::check_local_approval(
            &value.choice.policy,
            &value.choice.own,
            creator.data.peer.device,
            own.data.peer.device,
        )
        .map_err(|_| Error::Conflict)?;
        if let Some(retained) = self.room_policy_choice(pin.room)? {
            if value.choice.policy == retained.policy && value.choice.own == retained.own {
                return Ok(false);
            }
            if retained.policy.data.revision >= pin.revision {
                return Err(Error::Conflict);
            }
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn save_room_policy_choice(
        &mut self,
        value: &SaveRoomPolicyChoice,
    ) -> Result<()> {
        if !self.check_room_policy_choice(value)? {
            return Ok(());
        }
        let room = value.choice.policy.data.room;
        let raw = Zeroizing::new(runtime2::packed(&value.choice, META_CAP)?);
        self.put(
            retained_key(room, b"vault room policy choice/v1")?,
            &raw,
            0,
            true,
        )
    }
}

impl RuntimeRepository {
    pub fn room_recovery_local_choice(&self, room: Id) -> Result<Option<RoomPolicyChoice>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        self.read_groups(|work| work.room_policy_choice(room))
    }
}

impl HolderDecision {
    pub fn certificate(&self) -> recovery::ConfirmedCreatorLeaf {
        recovery::ConfirmedCreatorLeaf {
            proof: self.successor.clone(),
            intent: self.intent.clone(),
            holder_stage: self.holder_stage.clone(),
            candidate_stage: self.candidate_stage.clone(),
            decision: self.decision.clone(),
        }
    }
}

impl RuntimeRepository {
    /// Local inspection of one durable decision. Service admission is a
    /// separate Owner operation with the authenticated current role and turn.
    pub fn latest_room_recovery_commit(&self, room: Id) -> Result<Option<HolderDecision>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_recovery_decision(room))
    }

    pub fn room_recovery_commit_record(
        &self,
        room: Id,
        request: group::RequestId,
    ) -> Result<Option<HolderDecision>> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        self.read_groups(|work| {
            let Some(value) = work.room_recovery_decision(room)? else {
                return Ok(None);
            };
            if value.intent.data.room != room
                || value.intent.data.request != value.decision.data.request
            {
                return Err(Error::Integrity("saved room recovery request binding"));
            }
            if value.intent.data.request != request {
                return Err(Error::Conflict);
            }
            Ok(Some(value))
        })
    }
}
