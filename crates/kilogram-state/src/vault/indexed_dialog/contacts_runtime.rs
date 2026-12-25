//! Account catalogue and closed local layout transitions. There is one DB,
//! one transaction engine and one key allocation across all relationships.
use super::*;
use serde::{Deserialize, Serialize};
#[cfg(test)]
#[path = "contacts_runtime_tests.rs"]
mod tests;
pub(super) const ACCOUNT_BYTES: usize = 512 * 1024;
const PAIR_BYTES: usize = 96 * 1024;
const RECOVERY_CATALOGUE_BYTES: usize = 120 * 1024 + 256;
pub(super) const RECOVERY_CATALOGUE_PREPAID: u64 = RECOVERY_CATALOGUE_BYTES as u64 + 1097;

pub(super) fn operation_cap(operation: &AccountOperation) -> usize {
    if matches!(operation, AccountOperation::SaveDirectRecoveryStage(_)) {
        recovery::STAGE_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::PromoteDirectNative(_)) {
        recovery::PROMOTE_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveDirectNativeCheckpoint(_)) {
        recovery::NATIVE_CHECKPOINT_LIMIT
    } else if matches!(operation, AccountOperation::SaveRoomCandidateKeys(_)) {
        groups::CANDIDATE_KEY_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveLostMemberKeys(_)) {
        groups::LOST_MEMBER_KEY_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveLostMemberCandidate(_) | AccountOperation::ObserveLostMemberOffer(_)) {
        groups::LOST_MEMBER_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveLostMemberIssuerStage(_)) {
        groups::LOST_MEMBER_STAGE_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveObservedLostMemberWelcome(_) | AccountOperation::ConfirmLostMemberWelcome(_)) {
        groups::LOST_MEMBER_CONFIRM_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::CommitLostMemberIssuer(_)) {
        groups::LOST_MEMBER_COMMIT_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::ActivateLostRoomMember(_)) {
        groups::LOST_MEMBER_ACTIVATE_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::StoreLegacyConversionVote(_) | AccountOperation::StoreLegacyConversion(_)) {
        groups::LEGACY_CONVERSION_STORE_LIMIT
    } else if matches!(operation, AccountOperation::FinishLegacyConversion(_)) {
        groups::LEGACY_CONVERSION_FINISH_LIMIT
    } else if matches!(operation, AccountOperation::StoreObservedLegacyConversion(_) | AccountOperation::StoreLegacyConversionChoices(_)) {
        groups::LEGACY_CONVERSION_PREPARE_LIMIT
    } else if matches!(operation, AccountOperation::StoreLegacyLocalSeat(_)) {
        groups::LEGACY_LOCAL_SEAT_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveRoomResumeReader(_)) {
        groups::RESUME_READER_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::SaveRoomResumePublisherStage(_) | AccountOperation::SaveObservedRoomResumeReaderStage(_)) {
        groups::RESUME_STAGE_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::UpdateRoomResumeBroker(_)) {
        groups::RESUME_BROKER_OPERATION_LIMIT
    } else if matches!(operation, AccountOperation::StageRoomCreator(_)) {
        groups::ROOM_RECOVERY_STAGE_OP_LIMIT
    } else if matches!(operation, AccountOperation::Groups(_) | AccountOperation::Channel { .. } | AccountOperation::ReplaceRoomCreator(_) | AccountOperation::ActivateRoomCreator(_) | AccountOperation::ApplyContinuingRoomReader(_) | AccountOperation::ApplyResumedRoomReader(_)
        | AccountOperation::CommitResumedReaderAtPublisher(_) | AccountOperation::ApplyResumedReaderAtHolder(_)) {
        groups::OPERATION_LIMIT
    } else {
        2 * PAIR_BYTES
    }
}

pub struct AccountCreationClaim {
    pub account: Id,
    pub claim: Id,
    pub signing_secret: Zeroizing<Id>,
    pub encryption_secret: Zeroizing<Id>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct RuntimeRelationship {
    pub relationship: Id,
    pub peer: Option<RuntimePeerPin>,
    pub policy_generation: u64,
    /// Application-owned public ceremony state, authenticated inside the DB.
    /// The closed owner validates its identity/contexts before this storage call.
    pub metadata: Vec<u8>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct RuntimeAccountProfile {
    pub version: u8,
    pub incarnation: Id,
    pub account: Id,
    pub claim: Id,
    pub enrollment: RuntimeEnrollment,
    pub policy_generation: u64,
    pub next_author_sequence: u64,
    pub wall_high_water: u64,
    pub directory: contacts::Directory,
    pub relationships: Vec<RuntimeRelationship>,
}
pub struct RuntimeAccountMaterial {
    pub profile: RuntimeAccountProfile,
    pub signing: Zeroizing<Id>,
    pub encryption: Zeroizing<Id>,
}
pub struct RuntimeDeviceMaterial {
    pub account: Id,
    pub incarnation: Id,
    pub enrollment: RuntimeEnrollment,
    pub wall_high_water: u64,
    pub contacts: bool,
    pub contexts: Vec<Id>,
    pub signing: Zeroizing<Id>,
    pub encryption: Zeroizing<Id>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AttachmentUpgrade {
    pub source_generation: u64,
    pub source_digest: Id,
    pub token: Id,
}

pub struct AttachmentLayout {
    pub generation: u64,
    pub digest: Id,
    pub upgrade: Option<AttachmentUpgrade>,
}

#[derive(Clone, Serialize)]
pub enum AccountOperation {
    /// Caller already owns the same profile/DB and has durably fenced v1 UI
    /// downgrade before requesting this sole conversion transaction.
    ConvertRuntime6 {
        relationship: contacts::Relationship,
        metadata: Vec<u8>,
    },
    Register {
        relationship: contacts::Relationship,
        metadata: Vec<u8>,
    },
    SaveRelationship {
        relationship: Id,
        expected_metadata: Id,
        metadata: Vec<u8>,
        transition: RelationshipTransition,
    },
    PinOwnAuthority {
        revision: u64,
        raw: Vec<u8>,
        expected_policy: u64,
    },
    InitializeAttachments(AttachmentUpgrade),
    Attachments(AttachmentChange),
    InitializeGroups(groups::GroupsUpgrade),
    Groups(Box<groups::Apply>),
    GroupArchive(groups::Archive),
    InitializeGroupFiles(groups::GroupsUpgrade),
    GroupFile(group_attachments::Change),
    GroupFileEvent {
        group: Box<groups::Apply>,
        file: group_attachments::Change,
    },
    InitializeChannels(groups::GroupsUpgrade),
    Channel {
        group: Box<groups::Apply>,
        channel: Box<groups::ChannelApply>,
        file: Option<group_attachments::Change>,
    },
    ChannelIntent {
        intent: kilogram_protocol::channels_v1::PublicationIntent,
        file: Option<group_attachments::Intent>,
        cancel: bool,
    },
    InitializeRevisions(groups::GroupsUpgrade),
    InitializeScopedIdentity(groups::GroupsUpgrade),
    PrepareScopedPair(Box<ScopedPairPrepare>, ScopedPairKeys),
    RecordScopedCutover {
        card: Id,
        slot: u8,
        decision: ScopedCutoverDecision,
        wall: u64,
    },
    InstallScopedPair(Box<ScopedPairInstall>),
    PinScopedAuthority {
        target: contacts::ContextRef,
        raw: Vec<u8>,
    },
    RetireScopedCutover {
        target: contacts::ContextRef,
        intent: Id,
    },
    ScopedDisclosure(Box<ScopedDisclosureChange>),
    StageScopedAdvance(Box<ScopedAdvanceStage>),
    ActivateScopedAdvance { target: contacts::ContextRef, request: [u8; 16], wall: u64 },
    RenewScopedPermission(Box<ScopedPermissionRenewal>),
    ReserveScopedRecovery { revision: u64 },
    ReconcileScopedAdvance { stage: Box<ScopedAdvanceStage>, wall: u64 },
    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    ScopedCounterFixture { context: u8, expected: u64 },
    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    ScopedQuotaFixture { context: u8, reserve: bool },
    InitializeReading(groups::GroupsUpgrade),
    Reading(reading::Mark),
    InitializeReplies(groups::GroupsUpgrade),
    InitializeReactions(groups::GroupsUpgrade),
    InitializeForwarding(groups::GroupsUpgrade),
    ReactionIntent(super::reactions::SetDesired),
    RetireReactionIntent { request: [u8; 16], domain: super::reactions::Domain },
    ReclaimReactionProjection(Id),
    RecordDirectReactionResult(super::reactions::DirectResult),
    InitializeNotifications(groups::GroupsUpgrade),
    NotificationPreferences(notifications::Update),
    InitializeRecoveredScopedIdentity { upgrade: groups::GroupsUpgrade, publication: u64 },
    InitializeRecoveryCatalogue { marker: groups::GroupsUpgrade, metadata: Box<crate::ScopedRecoveryCompanion> },
    InitializeRecoveryContinuity(groups::GroupsUpgrade),
    RecoverySettings(recovery::Update),
    SaveDirectRecoveryPreparation { ready: Box<recovery::ReadyDirect>, wall: u64 },
    RecoveryPreparationPermission(recovery::EditPreparationPermission),
    SaveDirectRecoveryPreparationProgress(Box<recovery::SavePreparationProgress>),
    SelectDirectRecovery(Box<recovery::Selection>),
    ConfirmDirectRecovery(Box<recovery::ConsentUpdate>),
    SaveDirectRecoveryStage(Box<recovery::SaveStage>),
    RecordDirectRecoveryPeerPrepared(recovery::PeerPrepared),
    ReserveRecoveryRoute(recovery::RouteReserve),
    SaveRoomRecoveryPolicy(Box<groups::SaveRecoveryPolicy>),
    ReplaceRoomCreator(Box<groups::ReplaceCreator>),
    CommitDirectRecovery(recovery::CommitLocal),
    RecordDirectRecoveryPeerCommit(recovery::PeerCommit),
    StartLocalRecoveryProposal(Box<recovery::StoreLocalProposal>),
    StoreRecoveryPeerCandidate(Box<recovery::StorePeerCandidate>),
    EditDirectRecoveryReview(Box<recovery::EditReview>),
    SaveDirectNativeCheckpoint(Box<recovery::SaveNativeCheckpoint>),
    PromoteDirectNative(Box<recovery::PromoteNative>),
    SaveRoomPolicyChoice(Box<groups::SaveRoomPolicyChoice>),
    StageRoomCreator(Box<groups::StoreRoomHolderStage>),
    SaveLiveRoomRoute(Box<groups::SaveLiveRoomRoute>),
    SaveRoomLocalDirection(Box<groups::SaveRoomLocalDirection>),
    SaveRoomPolicyProgress(Box<groups::SaveRoomPolicyProgress>),
    SaveRoomIntroductionPair(Box<groups::SaveRoomIntroductionPair>),
    SaveRoomIntroductionPlan(Box<groups::SaveRoomIntroductionPlan>),
    SaveRoomCandidateKeys(Box<groups::SaveRoomCandidateKeys>),
    SaveRoomCandidateIntent(Box<groups::SaveCandidateIntent>),
    SaveRoomHolderDirection(Box<groups::SaveHolderDirection>),
    SaveRoomCreatorOffer(Box<groups::SaveObservedCreatorOffer>),
    SaveRoomHolderConfirmation(Box<groups::SaveHolderConfirmation>),
    SaveRoomHolderStageChoice(Box<groups::SaveHolderStageChoice>),
    SaveRoomCandidateRenewal(Box<groups::SaveCandidateRenewal>),
    SaveRoomObservedStage(Box<groups::SaveObservedCandidateStage>),
    SaveRoomCandidateConfirmation(Box<groups::SaveCandidateConfirmation>),
    ActivateRoomCreator(Box<groups::ActivateCreatorCandidate>),
    SaveRoomObservedReader(Box<groups::SaveObservedReaderDecision>),
    SaveRoomCut(Box<groups::SaveRoomCutProgress>),
    ApplyContinuingRoomReader(Box<groups::ApplyContinuingReader>),
    RenewStagedDirectRecovery(Box<recovery::RenewStagedConsent>),
    ApplyResumedRoomReader(Box<groups::ApplyResumedReader>),
    SaveRoomResumeReader(Box<groups::SaveReaderResumeCandidate>),
    SaveObservedRoomResumeOffer(Box<groups::SaveObservedResumeOffer>),
    SaveRoomResumeHolderVote(Box<groups::SaveResumeHolderVote>),
    SaveRoomResumePublisherStage(Box<groups::SaveResumePublisherStage>),
    SaveObservedRoomResumeReaderStage(Box<groups::SaveObservedReaderResumeStage>),
    SaveRoomResumeReaderVote(Box<groups::SaveResumeReaderVote>),
    CommitResumedReaderAtPublisher(Box<groups::CommitReaderResumeAtPublisher>),
    ApplyResumedReaderAtHolder(Box<groups::ApplyReaderResumeAtHolder>),
    UpdateRoomResumeBroker(Box<groups::UpdateReaderResumeBroker>),
    SaveObservedRoomResumeCheckpoints(Box<groups::SaveObservedResumeCheckpoints>),
    SaveDirectRecoveryRefusal(recovery::SaveDirectRecoveryRefusal),
    CancelProvisionalDirectFinal(recovery::CancelProvisionalDirectFinal),
    SaveObservedProvisionalRefusal(recovery::SaveObservedProvisionalRefusal),
    ResumeRefusedDirectConsent(recovery::ResumeRefusedConsent),
    SaveLostMemberKeys(Box<groups::SaveLostMemberKeys>),
    SaveLostMemberCandidate(Box<groups::SaveLostMemberCandidate>),
    ObserveLostMemberOffer(Box<groups::ObservedLostMemberOffer>),
    SaveLostMemberIssuerStage(Box<groups::SaveLostMemberIssuerStage>),
    SaveObservedLostMemberWelcome(Box<groups::SaveObservedLostMemberWelcome>),
    ConfirmLostMemberWelcome(Box<groups::ConfirmLostMemberWelcome>),
    CommitLostMemberIssuer(Box<groups::CommitLostMemberIssuer>),
    ActivateLostRoomMember(Box<groups::ActivateLostMember>),
    AcknowledgeLostMemberActivation(Box<groups::AcknowledgeLostMemberActivation>),
    ConfirmLostMemberActivationReceipt(Box<groups::ConfirmLostMemberActivationReceipt>),
    StoreLegacyLocalSeat(Box<groups::StoreLegacyLocalSeat>),
    StoreLegacyConversion(Box<groups::StoreLegacyConversion>),
    StoreLegacyConversionVote(Box<groups::StoreLegacyConversionVote>),
    CancelLegacyConversion(groups::CancelLegacyConversion),
    FinishLegacyConversion(Box<groups::FinishLegacyRoomConversion>),
    StoreObservedLegacyConversion(Box<groups::StoreObservedLegacyConversion>),
    StoreLegacyConversionChoices(Box<groups::StoreLegacyConversionChoices>),
}
#[derive(Clone, Serialize)]
pub enum RelationshipTransition {
    Keep,
    BindPeer(contacts::Peer),
    StartInstall,
    BeginRenewal,
    FinishRenewal{consents:[Id;2]},
    CancelPending,
    RetireFailed,
}
pub(super) fn account_key() -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Account,
        *blake3::hash(b"kg:runtime-contacts:account/v1\0").as_bytes(),
    )
}
fn recovery_catalogue_key() -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Account,
        *blake3::hash(b"kg:runtime-contacts:recovered-catalogue/v2\0").as_bytes(),
    )
}
impl RuntimeAccountProfile {
    fn check(&self, root: &Root) -> Result<()> {
        let directory = &root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .directory;
        self.enrollment.check()?;
        if self.version != 1
            || self.account != root.account
            || self.claim != root.claim
            || self.incarnation != root.incarnation
            || self.policy_generation == 0
            || self.directory != *directory
            || self.relationships.len() != directory.relationships.len()
        {
            return Err(Error::Integrity("account catalogue binding"));
        }
        for (pair, entry) in directory.relationships.iter().zip(&self.relationships) {
            if entry.relationship != pair.id
                || entry.metadata.len() > PAIR_BYTES
                || entry.policy_generation == 0
            {
                return Err(Error::Integrity("account pair metadata binding"));
            }
            match (&pair.peer, &entry.peer) {
                (Some(a), Some(b)) if a.account == b.account && a.certificate == b.certificate => {}
                (None, None) => {}
                (Some(_), None) if !pair.active => {}
                _ => return Err(Error::Integrity("account peer pin binding")),
            }
        }
        Ok(())
    }
    pub(super) fn projection(&self, c: u8) -> Result<RuntimeProfile> {
        let resolved = self.directory.context(c)?;
        let pair = usize::from(resolved.ordinal()) / 2;
        let relation = self
            .directory
            .relationships
            .get(pair)
            .ok_or(Error::OwnerMismatch)?;
        let entry = self
            .relationships
            .get(pair)
            .ok_or(Error::Integrity("account pair missing"))?;
        Ok(RuntimeProfile {
            version: 1,
            incarnation: self.incarnation,
            account: self.account,
            claim: self.claim,
            contexts: relation.contexts,
            enrollment: self.enrollment.clone(),
            peer: entry.peer.clone(),
            policy_generation: entry.policy_generation,
            next_author_sequence: self.next_author_sequence,
            wall_high_water: self.wall_high_water,
        })
    }
}
impl RuntimeRepository {
    pub fn recovered_catalogue(&self) -> Result<Option<(u64, crate::RecoveryCatalogue)>> {
        Ok(self.recovered_metadata()?.and_then(|metadata| {
            metadata.catalogue().cloned().map(|catalogue| (metadata.revision(), catalogue))
        }))
    }

    pub fn recovered_metadata(&self) -> Result<Option<crate::ScopedRecoveryCompanion>> {
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        self.read_groups(|work| work.recovered_metadata())
    }

    pub fn scoped_pair_keys(&self, c: u8) -> Result<ScopedPairKeys> {
        self.read_groups(|work| work.scoped_pair_keys(c))
    }

    pub fn pending_scoped_advance(&self, target: contacts::ContextRef) -> Result<Option<ScopedAdvanceStage>> {
        self.read_groups(|work| work.read_scoped_advance_stage(target))
    }

    pub fn scoped_advance_ready_stage(&self, target: contacts::ContextRef, request: [u8; 16], wall: u64)
        -> Result<Option<ScopedAdvanceStage>>
    {
        self.read_groups(|work| Ok(work.check_scoped_activation(target, request, wall)?.map(|(_, stage)| stage)))
    }

    pub fn scoped_advance_basis(&self, target: contacts::ContextRef) -> Result<ScopedAdvanceBasis> {
        self.read_groups(|work| work.scoped_advance_basis(target))
    }

    pub fn scoped_permission_basis(&self, target: contacts::ContextRef) -> Result<ScopedAdvanceBasis> {
        self.read_groups(|work| work.scoped_permission_basis(target))
    }

    pub fn scoped_advance_outcome(&self, target: contacts::ContextRef) -> Result<Option<[u8; 16]>> {
        let context = self.resolve_context(target)?.ordinal();
        self.read_groups(|work| Ok(work.scoped_active_boundary(context)?
            .map(|epoch| epoch.authorization.claim().request)))
    }

    pub fn scoped_pairs(&self) -> Result<Vec<super::ScopedPairSummary>> {
        if !self.store.root.layout.scoped() {
            return Ok(Vec::new());
        }
        self.read_groups(|work| work.scoped_pairs())
    }

    pub fn retired_scoped_cutover(&self, target: contacts::ContextRef) -> Result<Option<super::ScopedRetiredCutover>> {
        if !self.store.root.layout.scoped() {
            return Ok(None);
        }
        self.read_groups(|work| work.retired_cutover(target))
    }

    pub fn scoped_recovery_companion(&self) -> Result<crate::ScopedRecoveryCompanion> {
        self.read_groups(|work| work.scoped_recovery_companion())
    }

    pub fn scoped_author_evidence(
        &self,
        c: u8,
        role: u8,
        sequence: u64,
    ) -> Result<Option<kilogram_protocol::ordered_dialog_v2::ScopedDirectAuthor>> {
        self.read_groups(|work| work.read_scoped_author(c, role, sequence))
    }

    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    pub fn verification_scoped_counter(&mut self, context: u8, expected: u64) -> Result<()> {
        let id = history_types::hash_parts(b"scoped counter fixture", &[&[context], &expected.to_be_bytes()]);
        self.account_commit(self.generation(), id, AccountOperation::ScopedCounterFixture { context, expected },
            &mut || Ok(()))?;
        Ok(())
    }

    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    pub fn verification_scoped_quota(&mut self, context: u8, reserve: bool) -> Result<()> {
        let generation = self.generation();
        let id = history_types::hash_parts(b"scoped quota fixture", &[&[context, u8::from(reserve)], &generation.to_be_bytes()]);
        self.account_commit(generation, id, AccountOperation::ScopedQuotaFixture { context, reserve }, &mut || Ok(()))?;
        Ok(())
    }

    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    pub fn verification_scoped_author(&self, context: u8, event: &[u8]) -> Result<()> {
        self.read_groups(|work| {
            let (key, evidence) = work.scoped_author(context, event)?.ok_or(Error::OwnerMismatch)?;
            let value = postcard::to_allocvec(&evidence).map_err(|_| Error::Bound("scoped author evidence"))?;
            work.check_scoped_author_write(key, &value)
        })
    }

    pub fn legacy_originals_closed(&self, c: u8, role: u8) -> Result<bool> {
        if !self.store.root.layout.scoped()
            || scoped_contacts::ScopedSlot::from_tag(c).is_some()
        {
            return Ok(false);
        }
        self.read_groups(|work| work.legacy_originals_closed_for_scoped(c, role))
    }

    pub fn scoped_cutover_read(&self, target: contacts::ContextRef) -> Result<Option<super::ScopedCutoverRead>> {
        if !self.store.root.layout.scoped() {
            self.resolve_context(target)?;
            return Ok(None);
        }
        self.read_groups(|work| work.scoped_cutover_read(target))
    }

    pub fn scoped_cutover_signer(&self, target: contacts::ContextRef, intent: Id) -> Result<kilogram_identity::DeviceIdentity> {
        self.read_groups(|work| work.cutover_signing_key(target, intent))
    }

    pub fn scoped_install_deadline(&self, install: &ScopedPairInstall) -> Result<Option<u64>> {
        self.read_groups(|work| {
            let (_, original) = work.scoped_install_candidate(install)?;
            Ok(original.cutover.is_none().then_some(original.intent.expires))
        })
    }

    pub fn attachment_layout(&mut self) -> Result<AttachmentLayout> {
        self.account_profile()?;
        let root = &self.store.root;
        let contacts = root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
        Ok(AttachmentLayout {
            generation: root.generation,
            digest: *blake3::hash(&root.encode()).as_bytes(),
            upgrade: contacts.attachment_upgrade.clone(),
        })
    }

    pub fn account_id(&self) -> Result<Id> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        Ok(self.store.root.account)
    }
    pub fn clock_high_water(&mut self) -> Result<u64> {
        if self.is_contacts() {
            Ok(self.account_profile()?.wall_high_water)
        } else {
            Ok(self.profile()?.wall_high_water)
        }
    }
    pub fn context_ids(&self) -> Result<Vec<Id>> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        (0..self.store.root.context_count())
            .map(|c| self.store.root.context_id(c as u8))
            .collect()
    }

    pub fn registered_context_slots(&self) -> Result<Vec<u8>> {
        let legacy = self.context_ids()?;
        let mut slots: Vec<_> = (0..legacy.len() as u8).collect();
        if let Some(directory) = self.store.root.contacts.as_ref().and_then(|r| r.scoped.as_ref()) {
            self.read_groups(|work| {
                for slot in directory.slots() {
                    if work.scoped_ready(slot.tag())? {
                        slots.push(slot.tag());
                    }
                }
                Ok(())
            })?;
        }
        Ok(slots)
    }

    pub fn context_slot_for_wire(&self, wire: Id) -> Result<u8> {
        self.registered_context_slots()?.into_iter().find(|c| {
            self.store.root.context_id(*c).is_ok_and(|context| context == wire)
        }).ok_or(Error::OwnerMismatch)
    }
    pub fn relationship_ready(&self, c: u8) -> Result<bool> {
        self.store.root.context_id(c)?;
        if scoped_contacts::ScopedSlot::from_tag(c).is_some() {
            return self.read_groups(|work| work.scoped_ready(c));
        }
        // While only staged, the ordinary Legacy lane is still the predecessor.
        // Its archive is sealed in the same Work as the local successor install.
        // An unavailable seal also withholds admission on this frozen lane.
        if self.store.root.direct_recovery_frozen(c)
            && self.sealed_legacy_predecessor(c / 2).unwrap_or(true)
        {
            return Ok(false);
        }
        Ok(self.store.root.contacts.as_ref().is_none_or(|root| {
            root.directory
                .relationships
                .get(usize::from(c) / 2)
                .is_some_and(|r| r.active && !r.retired && !r.renewing)
        }))
    }
    pub fn profile_for_context(&mut self, c: u8) -> Result<RuntimeProfile> {
        self.store.root.context_id(c)?;
        if scoped_contacts::ScopedSlot::from_tag(c).is_some() {
            return self.read_groups(|work| work.scoped_profile(c));
        }
        if self.is_contacts() {
            self.account_profile()?.projection(c)
        } else {
            self.profile()
        }
    }
    pub fn device_material(&mut self) -> Result<RuntimeDeviceMaterial> {
        let (account, incarnation, enrollment, wall_high_water) = if self.is_contacts() {
            let p = self.account_profile()?;
            (p.account, p.incarnation, p.enrollment, p.wall_high_water)
        } else {
            let p = self.profile()?;
            (p.account, p.incarnation, p.enrollment, p.wall_high_water)
        };
        Ok(RuntimeDeviceMaterial {
            account,
            incarnation,
            enrollment,
            wall_high_water,
            contexts: self.context_ids()?,
            contacts: self.is_contacts(),
            signing: Zeroizing::new(*self.store.root.signing),
            encryption: Zeroizing::new(*self.store.root.encryption),
        })
    }
    pub fn create_account(
        lock: StateDirectoryLock,
        claim: AccountCreationClaim,
        enrollment: RuntimeEnrollment,
        config: Config,
    ) -> Result<Self> {
        enrollment.check()?;
        let store = IndexedDialogVault::create_inner(
            lock,
            CreationClaim {
                account: claim.account,
                claim: claim.claim,
                signing_secret: claim.signing_secret,
                encryption_secret: claim.encryption_secret,
                contexts: [[0; 32]; 2],
            },
            config,
            Some(enrollment),
            None,
            true,
        )?;
        let mut this = Self { store, config };
        this.account_profile()?;
        Ok(this)
    }
    pub fn is_contacts(&self) -> bool {
        self.store.root.layout.is_contacts()
    }
    pub fn account_profile(&mut self) -> Result<RuntimeAccountProfile> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        if !self.is_contacts() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let tx = self.store.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.store.crypto, self.store.root.clone());
        w.account_profile()
    }
    pub fn account_material(&mut self) -> Result<RuntimeAccountMaterial> {
        Ok(RuntimeAccountMaterial {
            profile: self.account_profile()?,
            signing: Zeroizing::new(*self.store.root.signing),
            encryption: Zeroizing::new(*self.store.root.encryption),
        })
    }
    pub fn resolve_context(
        &self,
        reference: contacts::ContextRef,
    ) -> Result<contacts::ResolvedContext> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        let directory = self.store
            .root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let Some(slot) = directory.scoped.as_ref().and_then(|scoped| scoped.resolve(reference)) else {
            return directory.directory.resolve(reference);
        };
        Ok(contacts::ResolvedContext::scoped(reference, slot.tag()))
    }
    pub fn contact_snapshot(&mut self, reference: contacts::ContextRef) -> Result<RuntimeSnapshot> {
        let c = self.resolve_context(reference)?.ordinal();
        self.snapshot(c)
    }
    pub fn account_commit(
        &mut self,
        expected: u64,
        id: Id,
        operation: AccountOperation,
        gate: &mut dyn FnMut() -> Result<()>,
    ) -> Result<CommitReport> {
        let raw = Zeroizing::new(
            postcard::to_allocvec(&(expected, &operation))
                .map_err(|_| Error::Bound("account operation"))?,
        );
        if raw.len() > operation_cap(&operation) {
            return Err(Error::Bound("account operation"));
        }
        // Account AAD exists even before the first relationship. Legacy
        // conversion uses its original account domain, never a fake context.
        let digest = self
            .store
            .crypto
            .hash(63, b"runtime-contacts-operation/v1", &raw)?;
        self.store.commit_with_gate(
            expected,
            id,
            digest,
            CommitInput::Contacts(Box::new(operation)),
            raw.len() * 3 + 16 * 1024,
            Some(gate),
        )
    }
    pub(super) fn validate_profile(&mut self) -> Result<()> {
        if self.is_contacts() {
            self.account_profile().map(|_| ())
        } else {
            self.profile().map(|_| ())
        }
    }
}
impl IndexedDialogVault {
    pub(super) fn bootstrap_account(
        &self,
        tx: &redb::WriteTransaction,
        enrollment: RuntimeEnrollment,
    ) -> Result<Root> {
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        let profile = RuntimeAccountProfile {
            version: 1,
            incarnation: self.root.incarnation,
            account: self.root.account,
            claim: self.root.claim,
            enrollment,
            policy_generation: 1,
            next_author_sequence: 0,
            wall_high_water: 0,
            directory: contacts::Directory::default(),
            relationships: vec![],
        };
        w.save_account(&profile)?;
        w.root.check()?;
        w.tree.seal_changes()?;
        let root = w.root;
        let changed_nodes = w.tree.changed;
        let changed_values = w.changed;
        drop(nodes);
        drop(values);
        {
            let mut table = tx.open_table(NODES).map_err(db)?;
            for (key, value) in changed_nodes {
                if let Some(value) = value {
                    table.insert(key.as_slice(), value.as_slice()).map_err(db)?;
                }
            }
        }
        {
            let mut table = tx.open_table(VALUES).map_err(db)?;
            for (key, value) in changed_values {
                if let Some(value) = value {
                    table.insert(key.as_slice(), value.as_slice()).map_err(db)?;
                }
            }
        }
        Ok(root)
    }
}
impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    pub(super) fn recovered_metadata(&mut self) -> Result<Option<crate::ScopedRecoveryCompanion>> {
        let value: Option<crate::ScopedRecoveryCompanion> = self.get(recovery_catalogue_key()?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), RECOVERY_CATALOGUE_BYTES))
            .transpose()?;
        let imported = self.root.contacts.as_ref().and_then(|root| root.recovery.as_ref())
            .is_some_and(|recovery| recovery.imported);
        if value.is_some() != imported {
            return Err(Error::Integrity("recovery catalogue layout binding"));
        }
        if let Some(metadata) = &value {
            metadata.validate()?;
            if metadata.catalogue().is_none() || metadata.revision() > self.scoped_recovery_revision()? {
                return Err(Error::Integrity("recovery catalogue publication binding"));
            }
        }
        Ok(value)
    }

    pub(super) fn check_recovered_contact_slot(&mut self, slot: usize) -> Result<()> {
        if self.root.layout == RootLayout::RuntimeRecovery20
            && self.recovered_metadata()?.as_ref()
                .and_then(crate::ScopedRecoveryCompanion::catalogue)
                .is_some_and(|catalogue| catalogue.contacts().iter().any(|row| usize::from(row.slot) == slot))
        {
            return Err(Error::PolicyRejected("contact slot is reserved for recovery"));
        }
        Ok(())
    }

    pub(super) fn account_profile(&mut self) -> Result<RuntimeAccountProfile> {
        let raw = self
            .get_metadata(account_key()?)?
            .ok_or(Error::Integrity("account catalogue missing"))?;
        let profile: RuntimeAccountProfile = runtime2::unpack(&raw, ACCOUNT_BYTES)?;
        profile.check(&self.root)?;
        Ok(profile)
    }
    pub(super) fn save_account(&mut self, p: &RuntimeAccountProfile) -> Result<()> {
        p.check(&self.root)?;
        let raw = runtime2::packed(p, ACCOUNT_BYTES)?;
        self.put(
            account_key()?,
            &raw,
            (ACCOUNT_BYTES - raw.len()) as u64,
            false,
        )?;
        Ok(())
    }

    #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
    fn scoped_quota_fixture(&mut self, context: u8, reserve: bool) -> Result<()> {
        let slot = scoped_contacts::ScopedSlot::from_tag(context).ok_or(Error::OwnerMismatch)?;
        let key = runtime2::key(context, b"verification-scoped-quota")?;
        if !reserve { return self.remove(key).map(|_| ()); }
        if self.get(key)?.is_some() { return Err(Error::Conflict); }
        let logical = slot.ordinal() as usize;
        let (used, reserved) = self.root.all_totals()?;
        let scoped = self.root.ledger(context)?;
        let remaining = scoped.quota.checked_sub(used[logical])
            .and_then(|bytes| bytes.checked_sub(reserved[logical]))
            .and_then(|bytes| bytes.checked_sub(scoped.protected().ok()?))
            .ok_or(Error::Quota)?;
        let shared = if logical < self.root.context_count() {
            let contacts = self.root.contacts.as_ref().ok_or(Error::OwnerMismatch)?;
            self.root.ledger(slot.ordinal())?.protected()?.checked_add(contacts.upgrade_reserve.get(logical).copied().unwrap_or(0))
                .ok_or(Error::Quota)?
        } else { 0 };
        let charge = remaining.checked_sub(shared).and_then(|bytes| bytes.checked_sub(16 * 1024)).ok_or(Error::Quota)?;
        self.put(key, &[1], charge, false)
    }
    pub(super) fn runtime_projection(&mut self, c: u8) -> Result<RuntimeProfile> {
        if scoped_contacts::ScopedSlot::from_tag(c).is_some() {
            return self.scoped_profile(c);
        }
        self.account_profile()?.projection(c)
    }
    pub(super) fn save_projection(&mut self, p: &RuntimeProfile) -> Result<()> {
        let c = self.runtime_scope.ok_or(Error::Bound("runtime projection scope"))?;
        if scoped_contacts::ScopedSlot::from_tag(c).is_some() {
            return self.save_scoped_profile(c, p);
        }
        let mut account = self.account_profile()?;
        if p.account != account.account
            || p.incarnation != account.incarnation
            || p.claim != account.claim
        {
            return Err(Error::OwnerMismatch);
        }
        let pair = usize::from(c) / 2;
        let relation = account
            .directory
            .relationships
            .get_mut(pair)
            .ok_or(Error::OwnerMismatch)?;
        let entry = account
            .relationships
            .get_mut(pair)
            .ok_or(Error::OwnerMismatch)?;
        if p.contexts != relation.contexts
            || p.next_author_sequence < account.next_author_sequence
            || p.policy_generation < entry.policy_generation
            || p.wall_high_water < account.wall_high_water
        {
            return Err(Error::StaleGeneration);
        }
        if let Some(peer) = &p.peer {
            if relation.peer.as_ref().is_none_or(|old| {
                old.account != peer.account || old.certificate != peer.certificate
            }) {
                return Err(Error::Conflict);
            }
        }
        let shared_changed = account.enrollment.authority_revision
            != p.enrollment.authority_revision
            || account.enrollment.authority != p.enrollment.authority;
        if shared_changed {
            account.policy_generation = account
                .policy_generation
                .checked_add(1)
                .ok_or(Error::Bound("account policy generation"))?;
        }
        account.enrollment = p.enrollment.clone();
        account.next_author_sequence = p.next_author_sequence;
        account.wall_high_water = p.wall_high_water;
        entry.peer = p.peer.clone();
        entry.policy_generation = p.policy_generation;
        if relation.peer.is_some() && entry.peer.is_some() && !relation.renewing {
            let base = (pair * 2) as u8;
            if self.get(runtime2::key(base, b"spec")?)?.is_some()
                && self.get(runtime2::key(base + 1, b"spec")?)?.is_some()
            {
                relation.active = true;
            }
        }
        if shared_changed {
            for (index, entry) in account.relationships.iter_mut().enumerate() {
                if index != pair {
                    entry.policy_generation = entry
                        .policy_generation
                        .checked_add(1)
                        .ok_or(Error::Bound("account policy fanout"))?;
                }
            }
        }
        self.root
            .contacts
            .as_mut()
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .directory = account.directory.clone();
        self.refresh_crypto()?;
        self.save_account(&account)
    }
    pub(super) fn set_runtime_scope(&mut self, op: &RuntimeOperation) -> Result<()> {
        if !self.root.layout.is_contacts() {
            return Ok(());
        }
        let c = match op {
            RuntimeOperation::InstallContext { context, .. } => *context,
            RuntimeOperation::PinAuthority { account, .. } => {
                let directory = &self
                    .root
                    .contacts
                    .as_ref()
                    .ok_or(Error::UnsupportedRuntimeProfile)?
                    .directory;
                let pair = directory
                    .relationships
                    .iter()
                    .position(|r| r.peer.as_ref().is_some_and(|p| p.account == *account))
                    .or_else(|| {
                        (*account == self.root.account && !directory.relationships.is_empty())
                            .then_some(0)
                    })
                    .ok_or(Error::OwnerMismatch)?;
                (pair * 2) as u8
            }
            other => {
                other
                    .context_fence()
                    .ok_or(Error::Bound("runtime projection operation"))?
                    .0
            }
        };
        self.root.context_id(c)?;
        self.runtime_scope = Some(c);
        Ok(())
    }
    pub(super) fn account_check(&mut self, op: &AccountOperation, retry: bool) -> Result<()> {
        if let AccountOperation::InitializeReplies(upgrade) = op {
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            let valid = if retry {
                self.root.layout.replies() && contacts.replies_upgrade.as_ref() == Some(upgrade)
            } else {
                self.root.layout == RootLayout::RuntimeReading15
                    && upgrade.source_generation == self.root.generation
                    && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && upgrade.token != [0; 32]
            };
            return if valid { Ok(()) } else { Err(Error::Conflict) };
        }
        if let AccountOperation::InitializeReactions(upgrade) = op {
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            let valid = if retry {
                self.root.layout.reactions() && contacts.reactions_upgrade.as_ref() == Some(upgrade)
            } else {
                self.root.layout == RootLayout::RuntimeReplies16
                    && upgrade.source_generation == self.root.generation
                    && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && upgrade.token != [0; 32]
            };
            return if valid { Ok(()) } else { Err(Error::Conflict) };
        }
        if let AccountOperation::InitializeNotifications(upgrade) = op {
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            let valid = if retry {
                self.root.layout.notifications() && contacts.notifications_upgrade.as_ref() == Some(upgrade)
            } else {
                self.root.layout == RootLayout::RuntimeForwarding18
                    && upgrade.source_generation == self.root.generation
                    && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && upgrade.token != [0; 32]
            };
            return if valid { Ok(()) } else { Err(Error::Conflict) };
        }
        if let AccountOperation::InitializeForwarding(upgrade) = op {
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            let valid = if retry {
                self.root.layout.forwarding() && contacts.forwarding_upgrade.as_ref() == Some(upgrade)
            } else {
                self.root.layout == RootLayout::RuntimeReactions17
                    && upgrade.source_generation == self.root.generation
                    && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && upgrade.token != [0; 32]
            };
            return if valid { Ok(()) } else { Err(Error::Conflict) };
        }
        if let AccountOperation::InitializeReading(upgrade) = op {
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            return if if retry {
                self.root.layout.reading() && contacts.reading_upgrade.as_ref() == Some(upgrade)
            } else {
                self.root.layout == RootLayout::RuntimeScoped14
                    && upgrade.source_generation == self.root.generation
                    && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && upgrade.token != [0; 32]
            } { Ok(()) } else { Err(Error::Conflict) };
        }
        let scoped_initialization = match op {
            AccountOperation::InitializeScopedIdentity(upgrade) => Some(upgrade),
            AccountOperation::InitializeRecoveredScopedIdentity { upgrade, publication } => {
                if *publication == 0 || *publication == u64::MAX
                    || !self.account_profile()?.relationships.is_empty()
                {
                    return Err(Error::Conflict);
                }
                Some(upgrade)
            }
            _ => None,
        };
        if let Some(upgrade) = scoped_initialization {
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            let valid = if retry {
                self.root.layout.scoped()
                    && contacts.scoped_upgrade.as_ref() == Some(upgrade)
            } else {
                self.root.layout == RootLayout::RuntimeRevisions13
                    && upgrade.source_generation == self.root.generation
                    && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && upgrade.token != [0; 32]
            };
            if !valid {
                return Err(Error::Conflict);
            }
            return Ok(());
        }
        if let AccountOperation::InitializeAttachments(upgrade) = op {
            self.account_profile()?;
            let contacts = self.root.contacts.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?;
            return if self.root.layout == RootLayout::RuntimeContacts8
                && upgrade.source_generation == self.root.generation
                && upgrade.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                && upgrade.token != [0; 32]
                && !retry
                || self.root.layout == RootLayout::RuntimeAttachments9
                    && contacts.attachment_upgrade.as_ref() == Some(upgrade)
                    && retry
            {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if let AccountOperation::InitializeRecoveryCatalogue { marker, metadata } = op {
            metadata.validate()?;
            if metadata.catalogue().is_none() {
                return Err(Error::Conflict);
            }
            if retry {
                return if self.recovered_metadata()?.as_ref() == Some(metadata.as_ref())
                    && self.root.contacts.as_ref().and_then(|root| root.recovery.as_ref())
                        .is_some_and(|root| root.imported && &root.upgrade == marker)
                {
                    Ok(())
                } else {
                    Err(Error::Conflict)
                };
            }
            return if self.root.layout == RootLayout::RuntimeNotifications19
                && self.recovered_metadata()?.is_none()
                && self.root.context_count() == 0
                && self.scoped_recovery_revision()? == metadata.revision()
                && marker.source_generation == self.root.generation
                && marker.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                && marker.token != [0; 32]
            {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if let AccountOperation::InitializeRecoveryContinuity(marker) = op {
            self.account_profile()?;
            let valid = if retry {
                self.root.contacts.as_ref().and_then(|root| root.recovery.as_ref())
                    .is_some_and(|root| !root.imported && &root.upgrade == marker)
            } else {
                self.root.layout == RootLayout::RuntimeNotifications19
                    && marker.source_generation == self.root.generation
                    && marker.source_digest == *blake3::hash(&self.root.encode()).as_bytes()
                    && marker.token != [0; 32]
            };
            return if valid { Ok(()) } else { Err(Error::Conflict) };
        }
        if retry {
            return Ok(());
        }
        match op {
            AccountOperation::InitializeAttachments(_) | AccountOperation::InitializeScopedIdentity(_)
            | AccountOperation::InitializeRecoveredScopedIdentity { .. }
            | AccountOperation::InitializeRecoveryCatalogue { .. }
            | AccountOperation::InitializeRecoveryContinuity(_)
            | AccountOperation::InitializeReading(_) | AccountOperation::InitializeReplies(_) | AccountOperation::InitializeReactions(_) | AccountOperation::InitializeForwarding(_) | AccountOperation::InitializeNotifications(_) => Err(Error::Conflict),
            AccountOperation::RecoverySettings(update) => self.check_recovery_settings(update),
            AccountOperation::SaveRoomPolicyChoice(choice) => self.check_room_policy_choice(choice).map(|_| ()),
            AccountOperation::SaveRoomRecoveryPolicy(policy) => self.check_save_room_recovery_policy(policy),
            AccountOperation::StageRoomCreator(op) => self.check_room_holder_stage(op).map(|_| ()),
            AccountOperation::SaveLiveRoomRoute(op) => self.check_save_live_room_route(op).map(|_| ()),
            AccountOperation::SaveRoomLocalDirection(op) => self.check_save_room_local_direction(op),
            AccountOperation::SaveRoomPolicyProgress(op) => self.check_save_room_policy_progress(op).map(|_| ()),
            AccountOperation::SaveRoomIntroductionPair(op) => self.check_save_room_introduction_pair(op),
            AccountOperation::SaveRoomIntroductionPlan(op) => self.check_save_room_introduction_plan(op),
            AccountOperation::SaveRoomCandidateKeys(op) => self.check_save_room_candidate_keys(op).map(|_| ()),
            AccountOperation::SaveLostMemberKeys(op) => self.check_save_lost_member_keys(op).map(|_| ()),
            AccountOperation::SaveLostMemberCandidate(op) => self.check_save_lost_member_candidate(op).map(|_| ()),
            AccountOperation::ObserveLostMemberOffer(op) => self.check_save_lost_member_offer(op).map(|_| ()),
            AccountOperation::SaveLostMemberIssuerStage(op) => self.check_save_lost_member_issuer(op).map(|_| ()),
            AccountOperation::SaveObservedLostMemberWelcome(op) => self.check_save_lost_member_welcome(op).map(|_| ()),
            AccountOperation::ConfirmLostMemberWelcome(op) => self.check_confirm_lost_member_welcome(op).map(|_| ()),
            AccountOperation::CommitLostMemberIssuer(op) => self.check_commit_lost_member_issuer(op),
            AccountOperation::ActivateLostRoomMember(op) => self.check_activate_lost_member(op),
            AccountOperation::AcknowledgeLostMemberActivation(op) => self.check_ack_lost_member_result(op).map(|_| ()),
            AccountOperation::ConfirmLostMemberActivationReceipt(op) => self.check_member_activation_notice(op).map(|_| ()),
            AccountOperation::StoreObservedLegacyConversion(op) => self.check_store_observed_legacy_conversion(op).map(|_| ()),
            AccountOperation::StoreLegacyConversionChoices(op) => self.check_store_legacy_conversion_choices(op).map(|_| ()),
            AccountOperation::StoreLegacyLocalSeat(op) => self.check_store_legacy_local_seat(op).map(|_| ()),
            AccountOperation::StoreLegacyConversion(op) => self.check_store_legacy_conversion(op).map(|_| ()),
            AccountOperation::StoreLegacyConversionVote(op) => self.check_store_legacy_conversion_vote(op).map(|_| ()),
            AccountOperation::CancelLegacyConversion(op) => self.check_cancel_legacy_conversion(op),
            AccountOperation::FinishLegacyConversion(op) => self.check_finish_legacy_conversion(op),
            AccountOperation::SaveRoomCandidateIntent(op) => self.check_save_room_candidate_intent(op).map(|_| ()),
            AccountOperation::SaveRoomHolderDirection(op) => self.check_save_holder_direction(op).map(|_| ()),
            AccountOperation::SaveRoomCreatorOffer(op) => self.check_save_room_creator_offer(op).map(|_| ()),
            AccountOperation::SaveRoomHolderConfirmation(op) => self.check_save_holder_confirmation(op).map(|_| ()),
            AccountOperation::SaveRoomHolderStageChoice(op) => self.check_save_holder_stage_choice(op).map(|_| ()),
            AccountOperation::SaveRoomCandidateRenewal(op) => self.check_save_candidate_renewal(op),
            AccountOperation::SaveRoomObservedStage(op) => self.check_save_candidate_stage(op).map(|_| ()),
            AccountOperation::SaveRoomCandidateConfirmation(op) => self.check_save_candidate_confirmation(op).map(|_| ()),
            AccountOperation::ActivateRoomCreator(op) => self.check_activate_creator_candidate(op).map(|_| ()),
            AccountOperation::SaveRoomObservedReader(op) => self.check_save_observed_reader(op).map(|_| ()),
            AccountOperation::SaveRoomCut(op) => self.check_save_room_cut_progress(op),
            AccountOperation::ApplyContinuingRoomReader(op) => self.check_apply_continuing_reader(op).map(|_| ()),
            AccountOperation::ApplyResumedRoomReader(op) => self.check_apply_resumed_reader(op),
            AccountOperation::SaveRoomResumeReader(op) => self.check_save_reader_resume_candidate(op).map(|_| ()),
            AccountOperation::SaveObservedRoomResumeOffer(op) => self.check_save_observed_resume_offer(op).map(|_| ()),
            AccountOperation::SaveRoomResumeHolderVote(op) => self.check_save_resume_holder_vote(op).map(|_| ()),
            AccountOperation::SaveRoomResumePublisherStage(op) => self.check_save_resume_publisher_stage(op).map(|_| ()),
            AccountOperation::SaveObservedRoomResumeReaderStage(op) => self.check_save_observed_reader_resume_stage(op).map(|_| ()),
            AccountOperation::SaveRoomResumeReaderVote(op) => self.check_save_resume_reader_vote(op).map(|_| ()),
            AccountOperation::CommitResumedReaderAtPublisher(op) => self.check_commit_resume_publisher(op).map(|_| ()),
            AccountOperation::ApplyResumedReaderAtHolder(op) => self.check_apply_holder_resume(op).map(|_| ()),
            AccountOperation::UpdateRoomResumeBroker(op) => self.check_update_resume_broker(op).map(|_| ()),
            AccountOperation::SaveObservedRoomResumeCheckpoints(op) => self.check_save_observed_resume_checkpoints(op).map(|_| ()),
            AccountOperation::ReplaceRoomCreator(op) => self.check_replace_room_creator(op).map(|_| ()),
            AccountOperation::CommitDirectRecovery(op) => self.check_recovery_local_commit(op),
            AccountOperation::RecordDirectRecoveryPeerCommit(op) => self.check_recovery_peer_commit(op).map(|_| ()),
            AccountOperation::SaveDirectRecoveryRefusal(op) => self.check_direct_recovery_refusal(op),
            AccountOperation::CancelProvisionalDirectFinal(op) => self.check_cancel_provisional_direct_final(op),
            AccountOperation::SaveObservedProvisionalRefusal(op) => self.check_save_provisional_refusal(op),
            AccountOperation::ResumeRefusedDirectConsent(op) => self.check_resume_refused_consent(op),
            AccountOperation::ReserveRecoveryRoute(reserve) => self.check_route_reserve(reserve),
            AccountOperation::SaveDirectRecoveryStage(stage) => {
                self.check_direct_recovery_stage(stage).map(|_| ())
            }
            AccountOperation::RecordDirectRecoveryPeerPrepared(peer) => {
                self.check_direct_recovery_peer_prepared(peer).map(|_| ())
            }
            AccountOperation::SaveDirectRecoveryPreparation { ready, wall } => self.check_save_direct_preparation(ready, *wall),
            AccountOperation::RecoveryPreparationPermission(edit) => self.check_preparation_permission(edit),
            AccountOperation::StartLocalRecoveryProposal(proposal) => self.check_save_local_proposal(proposal).map(|_| ()),
            AccountOperation::StoreRecoveryPeerCandidate(proposal) => self.check_peer_candidate(proposal).map(|_| ()),
            AccountOperation::EditDirectRecoveryReview(review) => self.check_recovery_review(review).map(|_| ()),
            AccountOperation::SaveDirectNativeCheckpoint(save) => self.check_native_checkpoint(save).map(|_| ()),
            AccountOperation::PromoteDirectNative(work) => self.check_promote_direct_native(work),
            AccountOperation::SaveDirectRecoveryPreparationProgress(edit) => self.check_save_preparation_progress(edit),
            AccountOperation::SelectDirectRecovery(selection) => self.select_recovery_cutover(selection).map(|_| ()),
            AccountOperation::ConfirmDirectRecovery(edit) => self.edit_recovery_consent(edit).map(|_| ()),
            AccountOperation::RenewStagedDirectRecovery(edit) => self.check_renew_staged_consent(edit),
            AccountOperation::NotificationPreferences(_) if self.root.layout.notifications() => Ok(()),
            AccountOperation::NotificationPreferences(_) => Err(Error::UnsupportedRuntimeProfile),
            AccountOperation::Reading(mark) => self.reading_validate(mark),
            AccountOperation::ReactionIntent(intent) => self.check_reaction_desired(intent),
            AccountOperation::RetireReactionIntent { request, domain } => self.check_retire_reaction_intent(*request, *domain),
            AccountOperation::ReclaimReactionProjection(id) => self.check_reaction_reclaim(*id),
            AccountOperation::RecordDirectReactionResult(result) => self.check_direct_reaction_result(*result),
            AccountOperation::PrepareScopedPair(candidate, keys) => self.check_scoped_prepare(candidate, keys),
            AccountOperation::RecordScopedCutover { card, slot, decision, wall } => {
                self.check_scoped_decision(*card, *slot, decision, *wall)
            }
            AccountOperation::InstallScopedPair(install) => self.check_scoped_install(install),
            AccountOperation::PinScopedAuthority { target, raw } => {
                self.check_scoped_authority(*target, raw).map(|_| ())
            }
            AccountOperation::RetireScopedCutover { target, intent } => {
                self.check_retire_cutover(*target, *intent).map(|_| ())
            }
            AccountOperation::ScopedDisclosure(change) => self.check_scoped_disclosure(change).map(|_| ()),
            AccountOperation::StageScopedAdvance(stage) => self.check_scoped_advance(stage, stage.wall).map(|_| ()),
            AccountOperation::ReconcileScopedAdvance { stage, wall } => {
                if *wall < stage.authorization.claim().expires { return Err(Error::Conflict); }
                self.check_scoped_advance(stage, *wall).map(|_| ())
            }
            #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
            AccountOperation::ScopedCounterFixture { context, expected } => {
                if expected >= &(u64::MAX - 1) || self.scoped_profile(*context)?.next_author_sequence != *expected {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
            AccountOperation::ScopedQuotaFixture { context, .. } => self.scoped_profile(*context).map(|_| ()),
            AccountOperation::RenewScopedPermission(renewal) => self.check_scoped_permission_renewal(renewal).map(|_| ()),
            AccountOperation::ReserveScopedRecovery { revision } => {
                if self.scoped_recovery_revision()?.checked_add(1) != Some(*revision) {
                    return Err(Error::StaleGeneration);
                }
                Ok(())
            }
            AccountOperation::ActivateScopedAdvance { target, request, wall } => {
                self.check_scoped_activation(*target, *request, *wall).map(|_| ())
            }
            AccountOperation::InitializeGroups(upgrade) => {
                if self.root.layout != RootLayout::RuntimeAttachments9
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::InitializeGroupFiles(upgrade) => {
                if self.root.layout != RootLayout::RuntimeGroups10
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::InitializeChannels(upgrade) => {
                if self.root.layout != RootLayout::RuntimeGroupFiles11
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::InitializeRevisions(upgrade) => {
                if self.root.layout != RootLayout::RuntimeChannels12
                    || upgrade.source_generation != self.root.generation
                    || upgrade.source_digest != *blake3::hash(&self.root.encode()).as_bytes()
                    || upgrade.token == [0; 32]
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::Groups(operation) => {
                if operation.record.kind()? == kilogram_protocol::channels_v1::Kind::Channel {
                    return Err(Error::Conflict);
                }
                self.group_check(operation)
            }
            AccountOperation::Channel { group, channel, file } => {
                if let Some(file) = file {
                    let event = match file {
                        group_attachments::Change::Publish { event, .. }
                        | group_attachments::Change::Receive { event, .. } => event,
                        _ => return Err(Error::Conflict),
                    };
                    if !group.history.iter().any(|row| matches!(&row.event, groups::Application::File(_))
                        && row.event.id().ok().as_ref() == Some(event))
                    {
                        return Err(Error::Conflict);
                    }
                }
                self.group_check(group)?;
                self.check_channel_apply(group, channel)
            }
            AccountOperation::ChannelIntent { .. } => {
                if !self.root.layout.supports_channels() {
                    return Err(Error::UnsupportedRuntimeProfile);
                }
                Ok(())
            }
            AccountOperation::GroupFileEvent { group, file } => {
                let event = match file {
                    group_attachments::Change::Publish { event, .. }
                    | group_attachments::Change::Receive { event, .. } => event,
                    _ => return Err(Error::Conflict),
                };
                if !self.root.layout.supports_group_files()
                    || group.record.kind()? == kilogram_protocol::channels_v1::Kind::Channel
                    || !group.history.iter().any(|row| matches!(&row.event, groups::Application::File(_))
                        && row.event.id().ok().as_ref() == Some(event))
                {
                    return Err(Error::Conflict);
                }
                self.group_check(group)
            }
            AccountOperation::GroupFile(change) => {
                if matches!(change, group_attachments::Change::Receive { .. } | group_attachments::Change::Publish { .. }) {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::GroupArchive(operation) => self.group_archive_check(*operation),
            AccountOperation::Attachments(_) => {
                self.attachment_catalogue()?;
                Ok(())
            }
            AccountOperation::PinOwnAuthority {
                revision,
                raw,
                expected_policy,
            } => {
                let p = self.account_profile()?;
                if p.policy_generation != *expected_policy {
                    return Err(Error::StaleGeneration);
                }
                if raw.is_empty()
                    || raw.len() > 16 * 1024
                    || *revision < p.enrollment.authority_revision
                    || (*revision == p.enrollment.authority_revision
                        && *raw != p.enrollment.authority)
                {
                    return Err(Error::Conflict);
                }
                Ok(())
            }
            AccountOperation::ConvertRuntime6 {
                relationship,
                metadata,
            } => {
                if self.root.layout.is_contacts() {
                    let p = self.account_profile()?;
                    return if p.directory.relationships.first() == Some(relationship)
                        && p.relationships
                            .first()
                            .is_some_and(|e| e.metadata == *metadata)
                    {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                if self.root.layout != RootLayout::Runtime6
                    || relationship.contexts != self.root.contexts
                    || metadata.len() > PAIR_BYTES
                {
                    return Err(Error::UnsupportedRuntimeProfile);
                }
                let profile = self.runtime_profile()?;
                let directory = contacts::Directory {
                    relationships: vec![relationship.clone()],
                };
                directory.validate()?;
                match (&relationship.peer, &profile.peer) {
                    (Some(a), Some(b))
                        if a.account == b.account && a.certificate == b.certificate =>
                    {
                        Ok(())
                    }
                    (None, None) => Ok(()),
                    _ => Err(Error::Conflict),
                }
            }
            AccountOperation::Register {
                relationship,
                metadata,
            } => {
                if metadata.len() > PAIR_BYTES {
                    return Err(Error::Bound("pair metadata"));
                }
                let p = self.account_profile()?;
                if relationship.active || relationship.irreversible || relationship.retired || relationship.renewing {
                    return Err(Error::PolicyRejected("new relationship phase"));
                }
                if let Some((i, _)) = p
                    .directory
                    .relationships
                    .iter()
                    .enumerate()
                    .find(|(_, r)| r.id == relationship.id)
                {
                    return if p.directory.relationships[i] == *relationship
                        && p.relationships[i].metadata == *metadata
                    {
                        Ok(())
                    } else {
                        Err(Error::Conflict)
                    };
                }
                self.check_recovered_contact_slot(p.directory.relationships.len())?;
                let mut next = p.directory;
                next.append(relationship.clone())?;
                if let Some(scoped) = self.root.contacts.as_ref().and_then(|root| root.scoped.as_ref()) {
                    scoped.validate(&next).map_err(|_| Error::PolicyRejected("contact slots are already occupied"))?;
                }
                Ok(())
            }
            AccountOperation::SaveRelationship {
                relationship,
                expected_metadata,
                metadata,
                transition,
            } => {
                if metadata.len() > PAIR_BYTES {
                    return Err(Error::Bound("pair metadata"));
                }
                let p = self.account_profile()?;
                let entry = p
                    .relationships
                    .iter()
                    .find(|e| e.relationship == *relationship)
                    .ok_or(Error::OwnerMismatch)?;
                if *blake3::hash(&entry.metadata).as_bytes() != *expected_metadata {
                    return Err(Error::StaleGeneration);
                }
                let i = p
                    .directory
                    .relationships
                    .iter()
                    .position(|r| r.id == *relationship)
                    .ok_or(Error::OwnerMismatch)?;
                let r = &p.directory.relationships[i];
                match transition {
                    RelationshipTransition::Keep => Ok(()),
                    RelationshipTransition::BindPeer(peer) => {
                        if r.active
                            || r.irreversible
                            || r.retired
                            || r.peer.as_ref().is_some_and(|p| p != peer)
                        {
                            return Err(Error::Conflict);
                        }
                        let mut directory = p.directory.clone();
                        directory.relationships[i].peer = Some(peer.clone());
                        directory.validate()
                    }
                    RelationshipTransition::StartInstall
                        if r.peer.is_some() && !r.active && !r.retired && !r.renewing =>
                    {
                        Ok(())
                    }
                    RelationshipTransition::BeginRenewal if r.irreversible&&!r.retired&&(r.active||r.renewing)=>Ok(()),
                    RelationshipTransition::FinishRenewal{consents} if r.renewing&&!r.retired=>{
                        for (slot,expected) in consents.iter().enumerate(){
                            let raw=self.get(runtime2::key((i*2+slot) as u8,b"spec")?)?.ok_or(Error::Integrity("Renewal context missing"))?;
                            let spec:RuntimeContextSpec=runtime2::unpack(&raw,runtime2::SPEC_BYTES)?;
                            if blake3::hash(&spec.consent).as_bytes()!=expected{return Err(Error::Conflict);}
                        }Ok(())
                    }
                    RelationshipTransition::CancelPending
                        if !r.irreversible
                            && !r.active
                            && !r.retired
                            && i + 1 == p.directory.relationships.len()
                            && !(i == 0
                                && self
                                    .root
                                    .contacts
                                    .as_ref()
                                    .is_some_and(|r| r.legacy_origin)) =>
                    {
                        for c in i * 2..i * 2 + 2 {
                            let base = self.root.context_base(c)?;
                            if self.root.roots[base..base + 24]
                                .iter()
                                .any(|r| *r != Summary::default())
                            {
                                return Err(Error::Conflict);
                            }
                        }
                        Ok(())
                    }
                    RelationshipTransition::RetireFailed if r.irreversible && !r.active && !r.renewing => Ok(()),
                    _ => Err(Error::PolicyRejected("relationship lifecycle")),
                }
            }
        }
    }
    fn initialize_scoped_layout(&mut self, upgrade: groups::GroupsUpgrade, revision: u64) -> Result<()> {
        let contacts = self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?;
        contacts.scoped_upgrade = Some(upgrade);
        contacts.scoped = Some(Box::new(super::scoped_contacts::ScopedDirectory::empty_at_revision(revision)));
        self.root.layout = RootLayout::RuntimeScoped14;
        self.refresh_crypto()
    }

    pub(super) fn account_apply(&mut self, op: AccountOperation) -> Result<()> {
        match op {
            AccountOperation::InitializeAttachments(upgrade) => {
                let contacts = self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?;
                contacts.attachment_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeAttachments9;
                self.initialize_attachment_catalogue()
            }
            AccountOperation::Attachments(change) => self.apply_attachment_change(change),
            AccountOperation::InitializeGroups(upgrade) => self.group_initialize(upgrade),
            AccountOperation::InitializeGroupFiles(upgrade) => {
                self.preserve_legacy_group_originals()?;
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .group_file_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeGroupFiles11;
                Ok(())
            }
            AccountOperation::InitializeChannels(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .channel_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeChannels12;
                Ok(())
            }
            AccountOperation::InitializeRevisions(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .revision_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeRevisions13;
                Ok(())
            }
            AccountOperation::InitializeReading(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?.reading_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeReading15;
                self.initialize_reading()
            }
            AccountOperation::Reading(mark) => self.reading_apply(mark),
            AccountOperation::ReactionIntent(intent) => self.save_reaction_desired(intent),
            AccountOperation::RetireReactionIntent { request, .. } => self.set_reaction_request_state(request, super::reactions::RequestState::Retired),
            AccountOperation::ReclaimReactionProjection(id) => self.apply_reaction_reclaim(id),
            AccountOperation::RecordDirectReactionResult(result) => self.apply_direct_reaction_result(result),
            AccountOperation::InitializeReplies(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?.replies_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeReplies16;
                Ok(())
            }
            AccountOperation::InitializeReactions(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?.reactions_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeReactions17;
                Ok(())
            }
            AccountOperation::InitializeNotifications(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?.notifications_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeNotifications19;
                self.initialize_notifications()
            }
            AccountOperation::NotificationPreferences(update) => self.apply_notifications(update),
            AccountOperation::InitializeForwarding(upgrade) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?.forwarding_upgrade = Some(upgrade);
                self.root.layout = RootLayout::RuntimeForwarding18;
                self.initialize_forward_slot()
            }
            AccountOperation::InitializeScopedIdentity(upgrade) => self.initialize_scoped_layout(upgrade, 1),
            AccountOperation::InitializeRecoveredScopedIdentity { upgrade, publication } => {
                self.initialize_scoped_layout(upgrade, publication)
            }
            AccountOperation::InitializeRecoveryCatalogue { marker, metadata } => {
                let raw = Zeroizing::new(runtime2::packed(&metadata, RECOVERY_CATALOGUE_BYTES)?);
                self.put(
                    recovery_catalogue_key()?,
                    &raw,
                    (RECOVERY_CATALOGUE_BYTES - raw.len()) as u64,
                    true,
                )?;
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .recovery = Some(recovery_root::RecoveryRoot::new(marker, true));
                self.root.layout = RootLayout::RuntimeRecovery20;
                Ok(())
            }
            AccountOperation::InitializeRecoveryContinuity(marker) => {
                self.root.contacts.as_mut().ok_or(Error::UnsupportedRuntimeProfile)?
                    .recovery = Some(recovery_root::RecoveryRoot::new(marker, false));
                self.root.layout = RootLayout::RuntimeRecovery20;
                Ok(())
            }
            AccountOperation::RecoverySettings(update) => self.apply_recovery_settings(&update),
            AccountOperation::SaveRoomPolicyChoice(choice) => self.save_room_policy_choice(&choice),
            AccountOperation::SaveRoomRecoveryPolicy(policy) => self.apply_save_room_recovery_policy(&policy),
            AccountOperation::StageRoomCreator(op) => self.save_room_holder_stage(&op),
            AccountOperation::SaveLiveRoomRoute(op) => self.save_live_room_route(&op),
            AccountOperation::SaveRoomLocalDirection(op) => self.apply_save_room_local_direction(&op),
            AccountOperation::SaveRoomPolicyProgress(op) => self.apply_save_room_policy_progress(&op),
            AccountOperation::SaveRoomIntroductionPair(op) => self.save_room_introduction_pair(&op),
            AccountOperation::SaveRoomIntroductionPlan(op) => self.save_room_introduction_plan(&op),
            AccountOperation::SaveRoomCandidateKeys(op) => self.save_room_candidate_keys(&op),
            AccountOperation::SaveLostMemberKeys(op) => self.save_lost_member_keys(&op),
            AccountOperation::SaveLostMemberCandidate(op) => self.save_lost_member_candidate(&op),
            AccountOperation::ObserveLostMemberOffer(op) => self.save_lost_member_offer(&op),
            AccountOperation::SaveLostMemberIssuerStage(op) => self.save_lost_member_issuer(&op),
            AccountOperation::SaveObservedLostMemberWelcome(op) => self.save_lost_member_welcome(&op),
            AccountOperation::ConfirmLostMemberWelcome(op) => self.confirm_lost_member_welcome(&op),
            AccountOperation::CommitLostMemberIssuer(op) => self.commit_lost_member_issuer(*op),
            AccountOperation::ActivateLostRoomMember(op) => self.activate_lost_member(*op),
            AccountOperation::AcknowledgeLostMemberActivation(op) => self.ack_lost_member_result(&op),
            AccountOperation::ConfirmLostMemberActivationReceipt(op) => self.apply_member_activation_notice(&op),
            AccountOperation::StoreObservedLegacyConversion(op) => self.store_observed_legacy_conversion(&op),
            AccountOperation::StoreLegacyConversionChoices(op) => self.store_legacy_conversion_choices(&op),
            AccountOperation::StoreLegacyLocalSeat(op) => self.store_legacy_local_seat(&op),
            AccountOperation::StoreLegacyConversion(op) => self.store_legacy_conversion(&op),
            AccountOperation::StoreLegacyConversionVote(op) => self.store_legacy_conversion_vote(&op),
            AccountOperation::CancelLegacyConversion(op) => self.cancel_legacy_conversion(&op),
            AccountOperation::FinishLegacyConversion(op) => self.finish_legacy_conversion(*op),
            AccountOperation::SaveRoomCandidateIntent(op) => self.save_room_candidate_intent(&op),
            AccountOperation::SaveRoomHolderDirection(op) => self.save_holder_direction(&op),
            AccountOperation::SaveRoomCreatorOffer(op) => self.save_room_creator_offer(&op),
            AccountOperation::SaveRoomHolderConfirmation(op) => self.save_holder_confirmation(&op),
            AccountOperation::SaveRoomHolderStageChoice(op) => self.save_holder_stage_choice(&op),
            AccountOperation::SaveRoomCandidateRenewal(op) => self.save_candidate_renewal(&op),
            AccountOperation::SaveRoomObservedStage(op) => self.save_candidate_stage(&op),
            AccountOperation::SaveRoomCandidateConfirmation(op) => self.apply_save_candidate_confirmation(&op),
            AccountOperation::ActivateRoomCreator(op) => self.apply_activate_creator_candidate(*op),
            AccountOperation::SaveRoomObservedReader(op) => self.save_observed_reader(&op),
            AccountOperation::SaveRoomCut(op) => self.save_room_cut_progress(&op),
            AccountOperation::ApplyContinuingRoomReader(op) => self.apply_continuing_reader(*op),
            AccountOperation::ApplyResumedRoomReader(op) => self.apply_resumed_reader(*op),
            AccountOperation::SaveRoomResumeReader(op) => self.save_reader_resume_candidate(&op),
            AccountOperation::SaveObservedRoomResumeOffer(op) => self.save_observed_resume_offer(&op),
            AccountOperation::SaveRoomResumeHolderVote(op) => self.save_resume_holder_vote(&op),
            AccountOperation::SaveRoomResumePublisherStage(op) => self.save_resume_publisher_stage(&op),
            AccountOperation::SaveObservedRoomResumeReaderStage(op) => self.save_observed_reader_resume_stage(&op),
            AccountOperation::SaveRoomResumeReaderVote(op) => self.save_resume_reader_vote(&op),
            AccountOperation::CommitResumedReaderAtPublisher(op) => self.commit_resume_publisher(*op),
            AccountOperation::ApplyResumedReaderAtHolder(op) => self.apply_holder_resume(*op),
            AccountOperation::UpdateRoomResumeBroker(op) => self.update_resume_broker(&op),
            AccountOperation::SaveObservedRoomResumeCheckpoints(op) => self.save_observed_resume_checkpoints(&op),
            AccountOperation::ReplaceRoomCreator(op) => self.apply_replace_room_creator(*op),
            AccountOperation::CommitDirectRecovery(op) => self.apply_recovery_local_commit(&op),
            AccountOperation::RecordDirectRecoveryPeerCommit(op) => self.apply_recovery_peer_commit(&op),
            AccountOperation::SaveDirectRecoveryRefusal(op) => self.apply_direct_recovery_refusal(&op),
            AccountOperation::CancelProvisionalDirectFinal(op) => self.cancel_provisional_direct_final(&op),
            AccountOperation::SaveObservedProvisionalRefusal(op) => self.save_provisional_refusal(&op),
            AccountOperation::ResumeRefusedDirectConsent(op) => self.apply_resume_refused_consent(&op),
            AccountOperation::ReserveRecoveryRoute(reserve) => self.apply_route_reserve(&reserve),
            AccountOperation::SaveDirectRecoveryStage(stage) => self.apply_direct_recovery_stage(&stage),
            AccountOperation::RecordDirectRecoveryPeerPrepared(peer) => self.apply_direct_recovery_peer_prepared(&peer),
            AccountOperation::SaveDirectRecoveryPreparation { ready, wall } => self.save_direct_preparation(&ready, wall),
            AccountOperation::RecoveryPreparationPermission(edit) => self.save_preparation_permission(&edit),
            AccountOperation::StartLocalRecoveryProposal(proposal) => self.save_local_proposal(&proposal),
            AccountOperation::StoreRecoveryPeerCandidate(proposal) => self.store_peer_candidate(&proposal),
            AccountOperation::EditDirectRecoveryReview(review) => self.apply_recovery_review(&review),
            AccountOperation::SaveDirectNativeCheckpoint(save) => self.save_native_checkpoint(&save),
            AccountOperation::PromoteDirectNative(work) => self.apply_promote_direct_native(&work),
            AccountOperation::SaveDirectRecoveryPreparationProgress(edit) => self.apply_save_preparation_progress(&edit),
            AccountOperation::SelectDirectRecovery(selection) => self.apply_select_recovery_cutover(&selection),
            AccountOperation::ConfirmDirectRecovery(edit) => self.apply_recovery_consent(&edit),
            AccountOperation::RenewStagedDirectRecovery(edit) => self.apply_renew_staged_consent(&edit),
            AccountOperation::PrepareScopedPair(candidate, keys) => self.apply_scoped_prepare(&candidate, &keys),
            AccountOperation::RecordScopedCutover { slot, decision, .. } => self.apply_scoped_decision(slot, &decision),
            AccountOperation::InstallScopedPair(install) => self.apply_scoped_install(*install),
            AccountOperation::PinScopedAuthority { target, raw } => self.apply_scoped_authority(target, &raw),
            AccountOperation::RetireScopedCutover { target, intent } => self.apply_retire_cutover(target, intent),
            AccountOperation::ScopedDisclosure(change) => self.apply_scoped_disclosure(&change),
            AccountOperation::StageScopedAdvance(stage) => self.apply_scoped_advance_stage(&stage, stage.wall),
            AccountOperation::ReconcileScopedAdvance { stage, wall } => self.apply_scoped_advance_stage(&stage, wall),
            #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
            AccountOperation::ScopedCounterFixture { context, .. } => {
                let mut profile = self.scoped_profile(context)?;
                profile.next_author_sequence = u64::MAX - 1;
                self.save_scoped_profile(context, &profile)
            }
            #[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
            AccountOperation::ScopedQuotaFixture { context, reserve } => self.scoped_quota_fixture(context, reserve),
            AccountOperation::RenewScopedPermission(renewal) => self.apply_scoped_permission_renewal(&renewal),
            AccountOperation::ReserveScopedRecovery { .. } => self.advance_scoped_metadata(),
            AccountOperation::ActivateScopedAdvance { target, request, wall } => self.activate_scoped_advance(target, request, wall),
            AccountOperation::Groups(operation) => self.group_apply(*operation),
            AccountOperation::Channel { group, channel, file } => {
                self.apply_channel(*group, *channel)?;
                if let Some(file) = file {
                    self.apply_group_file(file)?;
                }
                Ok(())
            }
            AccountOperation::ChannelIntent { intent, file, cancel } => {
                self.change_channel_intent(intent, file, cancel)
            }
            AccountOperation::GroupFile(change) => self.apply_group_file(change),
            AccountOperation::GroupFileEvent { group, file } => {
                self.group_apply(*group)?;
                self.apply_group_file(file)
            }
            AccountOperation::GroupArchive(operation) => self.group_archive_apply(operation),
            AccountOperation::PinOwnAuthority { revision, raw, .. } => {
                let mut p = self.account_profile()?;
                if p.enrollment.authority_revision == revision && p.enrollment.authority == raw {
                    return Ok(());
                }
                p.enrollment.authority_revision = revision;
                p.enrollment.authority = raw;
                p.policy_generation = p
                    .policy_generation
                    .checked_add(1)
                    .ok_or(Error::Bound("account policy generation"))?;
                for entry in &mut p.relationships {
                    entry.policy_generation = entry
                        .policy_generation
                        .checked_add(1)
                        .ok_or(Error::Bound("account policy fanout"))?;
                }
                self.save_account(&p)
            }
            AccountOperation::ConvertRuntime6 {
                relationship,
                metadata,
            } => {
                if self.root.layout.is_contacts() {
                    return Ok(());
                }
                let p = self.runtime_profile()?;
                let mut extension = contacts_root::ContactsRoot::empty([
                    self.root.ledger[0].quota,
                    self.root.ledger[1].quota,
                ]);
                extension.legacy_origin = true;
                for c in 0..2 {
                    extension.upgrade_reserve[c] = self.root.roots[c * 24 + 21]
                        .count
                        .checked_mul(512)
                        .ok_or(Error::Bound("metadata upgrade funding"))?;
                }
                extension.directory.append(relationship.clone())?;
                self.root.layout = RootLayout::RuntimeContacts8;
                self.root.contacts = Some(Box::new(extension));
                let account = RuntimeAccountProfile {
                    version: 1,
                    incarnation: p.incarnation,
                    account: p.account,
                    claim: p.claim,
                    enrollment: p.enrollment,
                    policy_generation: 1,
                    next_author_sequence: p.next_author_sequence,
                    wall_high_water: p.wall_high_water,
                    directory: contacts::Directory {
                        relationships: vec![relationship.clone()],
                    },
                    relationships: vec![RuntimeRelationship {
                        relationship: relationship.id,
                        peer: p.peer,
                        policy_generation: p.policy_generation,
                        metadata,
                    }],
                };
                self.refresh_crypto()?;
                self.save_account(&account)
            }
            AccountOperation::Register {
                relationship,
                metadata,
            } => {
                let mut p = self.account_profile()?;
                if p.directory
                    .relationships
                    .iter()
                    .any(|r| r.id == relationship.id)
                {
                    return Ok(());
                }
                let before = self.root.context_count();
                p.directory.append(relationship.clone())?;
                if relationship.active {
                    return Err(Error::PolicyRejected(
                        "new relationship must await context installation",
                    ));
                }
                p.relationships.push(RuntimeRelationship {
                    relationship: relationship.id,
                    peer: None,
                    policy_generation: 1,
                    metadata,
                });
                let extension = self
                    .root
                    .contacts
                    .as_mut()
                    .ok_or(Error::UnsupportedRuntimeProfile)?;
                extension.directory = p.directory.clone();
                if before == 0 {
                    self.root.contexts = relationship.contexts;
                }
                for c in before..before + 2 {
                    // This is a new bounded context quota, never copied pending debt.
                    let quota = self
                        .root
                        .contacts
                        .as_ref()
                        .ok_or(Error::UnsupportedRuntimeProfile)?
                        .context_quotas[c % 2];
                    let ledger = credits::Ledger::new(quota)?;
                    if c < 2 {
                        self.root.ledger[c] = ledger;
                    } else {
                        let extension = self
                            .root
                            .contacts
                            .as_mut()
                            .ok_or(Error::UnsupportedRuntimeProfile)?;
                        extension.extra_ledgers[c - 2] = ledger;
                    }
                }
                self.refresh_crypto()?;
                self.save_account(&p)
            }
            AccountOperation::SaveRelationship {
                relationship,
                metadata,
                transition,
                ..
            } => {
                let mut p = self.account_profile()?;
                let index = p
                    .relationships
                    .iter()
                    .position(|e| e.relationship == relationship)
                    .ok_or(Error::OwnerMismatch)?;
                p.relationships[index].metadata = metadata;
                match transition {
                    RelationshipTransition::Keep => {}
                    RelationshipTransition::BindPeer(peer) => {
                        p.directory.relationships[index].peer = Some(peer)
                    }
                    RelationshipTransition::StartInstall => {
                        p.directory.relationships[index].irreversible = true
                    }
                    RelationshipTransition::BeginRenewal=>{
                        if !p.directory.relationships[index].renewing{
                            p.directory.relationships[index].active=false;p.directory.relationships[index].renewing=true;
                            p.relationships[index].policy_generation=p.relationships[index].policy_generation.checked_add(1).ok_or(Error::Bound("Renewal policy generation"))?;
                        }
                    }
                    RelationshipTransition::FinishRenewal{..}=>{
                        p.directory.relationships[index].renewing=false;p.directory.relationships[index].active=true;
                    }
                    RelationshipTransition::RetireFailed => {
                        p.directory.relationships[index].retired = true
                    }
                    RelationshipTransition::CancelPending => {
                        p.relationships.pop();
                        p.directory.relationships.pop();
                        for c in index * 2..index * 2 + 2 {
                            self.reading_release_direct(c as u8)?;
                            if c < 2 {
                                self.root.ledger[c] = credits::Ledger::migration_unfunded(0);
                            } else {
                                self.root
                                    .contacts
                                    .as_mut()
                                    .ok_or(Error::UnsupportedRuntimeProfile)?
                                    .extra_ledgers[c - 2] = credits::Ledger::migration_unfunded(0);
                            }
                        }
                        if index == 0 {
                            self.root.contexts = [[0; 32]; 2];
                        }
                    }
                }
                self.root
                    .contacts
                    .as_mut()
                    .ok_or(Error::UnsupportedRuntimeProfile)?
                    .directory = p.directory.clone();
                self.refresh_crypto()?;
                self.save_account(&p)
            }
        }
    }
    pub(super) fn refresh_crypto(&mut self) -> Result<()> {
        self.crypto = self.crypto.rebind(&self.root)?;
        self.tree.rebind(self.crypto.clone());
        self.checked_links = None;
        self.verified_values = verified_values::VerifiedValues::default();
        Ok(())
    }
}
