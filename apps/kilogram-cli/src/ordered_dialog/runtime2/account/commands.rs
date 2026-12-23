use super::*;

fn import_scoped_locators(owner: &mut super::super::owner::Owner2, card: Id, contexts: [Id; 2], locators: [String; 2]) -> Result<()> {
    let decode = |index: usize| -> Result<_> {
        let context = owner.repository.resolve_context(db::contacts::ContextRef {
            relationship: card, context: contexts[index],
        })?.ordinal();
        ensure!(db::scoped_context_index(context).is_some(), "Expected scoped locator lane");
        Ok((context, kilogram_first_dialog::artifact::unhex(&locators[index], 8192)?))
    };
    let locators = [decode(0)?, decode(1)?];
    for (context, raw) in &locators {
        owner.validate_peer_locator(*context, raw)?;
    }
    for (context, raw) in locators {
        owner.import_locator(context, raw)?;
    }
    Ok(())
}
use kilogram_first_dialog::{
    account::{Migration, Profile},
    model::Record,
};
use kilogram_state::StateDirectoryLock;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
enum Command {
    Catalogue,
    NetworkStart,
    AttachmentLayout,
    InitializeAttachments { token: String },
    GroupsLayout,
    InitializeGroups { token: String },
    GroupFilesLayout,
    InitializeGroupFiles { token: String },
    ChannelsLayout,
    InitializeChannels { token: String },
    RevisionsLayout,
    InitializeRevisions { token: String },
    ScopedIdentityLayout,
    InitializeScopedIdentity { token: String },
    ReadingLayout,
    InitializeReading { token: String },
    RepliesLayout,
    InitializeReplies { token: String },
    ReactionsLayout,
    InitializeReactions { token: String },
    ForwardingLayout,
    InitializeForwarding { token: String },
    NotificationsLayout,
    RecoveryContinuityLayout,
    InitializeRecoveryContinuity { token: String },
    RecoveryDiscoverySettings {
        expected: u64,
        enabled: bool,
        #[serde(default)]
        scope: Option<db::RecoveryScope>,
        action: String,
    },
    RecoveryPrepare {
        target: ContextRef3,
        request: kilogram_runtime_ipc::account3::RecoveryPrepareAction,
        action: String,
    },
    RecoveryReplaceRoom { scope: db::RecoveryScope, expected: u64, request: crate::peer_app::RoomReplacementChoice, action: String },
    RecoveryPrepareRoom { room: String, request: crate::peer_app::RoomPreparationAction, action: String },
    RecoveryPropose {
        scope: db::RecoveryScope,
        expected: u64,
        action: String,
    },
    InitializeNotifications { token: String },
    Notifications { request: super::super::notifications::Request },
    RecoveryReview { scope: db::RecoveryScope, expected: u64, displayed: String, action: String },
    RecoveryFinal { scope: db::RecoveryScope, expected: u64, displayed: String, action: String },
    RecoveryRefuse { scope: db::RecoveryScope, expected: u64, displayed: String, action: String },
    ForwardDestination { target: db::reading::Target },
    ForwardStatus,
    ForwardPrepare {
        revision: u64,
        capture: String,
        source: db::forwarding::Source,
        destination: db::forwarding::Destination,
    },
    ForwardSend { revision: u64, capture: String },
    ForwardCancel { revision: u64, capture: Option<String> },
    ForwardDismiss { revision: u64, capture: String },
    ReadingOverview { targets: Vec<db::reading::Target>, expanded: Option<db::reading::Target>,
        #[serde(default)] with_projection: bool },
    ReadingMark { operation: String, mark: db::reading::Mark },
    ReadingOpen { target: db::reading::Target, binding: u64, point: db::reading::Point,
        #[serde(default)] reply_projection: bool },
    ReplyCapture { target: db::reading::Target, event: String, version: kilogram_protocol::replies_v1::Version },
    ReactionCapture {
        target: db::reading::Target, binding: u64, event: String,
        version: kilogram_protocol::replies_v1::Version, choice: Option<kilogram_protocol::reactions_v1::Choice>,
    },
    ReactionSubmit { capture: super::super::reactions::Capture },
    ReactionReadback { command: db::reactions::SetDesired },
    ReactionSummary { target: db::reading::Target, binding: u64, event: String, version: kilogram_protocol::replies_v1::Version },
    ReplyPreview { target: db::reading::Target, binding: u64, event: String },
    ReplyOpen { target: db::reading::Target, binding: u64, token: String },
    DirectReply { target: ContextRef3, request: String, captured: kilogram_protocol::replies_v1::CapturedTarget, text: String, send: bool },
    RoomReply { group: String, head: kilogram_protocol::groups_v1::Head, request: String,
        captured: kilogram_protocol::replies_v1::CapturedTarget, stamp: String, text: String, send: bool,
        #[serde(default)] cancel: bool },
    SearchBegin { target: db::reading::Target, query: String },
    SearchStep {
        token: String,
        step: u64,
        next_page: bool,
        #[cfg(debug_assertions)]
        #[serde(default)]
        measure: bool,
    },
    SearchStatus { token: String },
    SearchOpen { token: String, page: u64, event: String, binding: u64 },
    SearchCancel { token: String },
    ConversationFiles { request: super::super::conversation_files::Work },
    PrepareScopedPair {
        generation: u64,
        operation: String,
        preparation: db::ScopedPairPrepare,
        sealed: String,
    },
    InstallScopedPair {
        generation: u64,
        operation: String,
        install: db::ScopedPairInstall,
    },
    ScopedCutoverStatus { target: ContextRef3 },
    ScopedCutoverDecide { target: ContextRef3, intent: String, decline: bool },
    ScopedCutoverImport { target: ContextRef3, intent: String, decision: db::ScopedCutoverDecision },
    ScopedCutoverRetire { target: ContextRef3, intent: String },
    ScopedCutoverLocators { target: ContextRef3, intent: String, locators: [String; 2] },
    ScopedDirectLocators { relationship: String, scope: String, locators: [String; 2] },
    ScopedAdvanceOffer {
        target: ContextRef3, request: String, counterpart: Option<wire::ScopedPairOffer>,
        #[serde(default)] renew_permission: bool,
    },
    ScopedAdvanceInspect { target: ContextRef3, counterpart: wire::ScopedPairOffer },
    ScopedAdvanceScope { target: ContextRef3 },
    ScopedAdvanceApprove {
        target: ContextRef3,
        prepared: super::super::owner_scoped::advance::PreparedAdvanceOffer,
        counterpart: wire::ScopedPairOffer,
        displayed: String,
    },
    ScopedAdvanceRound {
        target: ContextRef3,
        draft: super::super::owner_scoped::advance::AdvanceDraftBasis,
        endpoints: [String; 2],
        binding: String,
        locators: [String; 2],
        own: super::super::owner_scoped::advance::AdvanceRound,
        remote: super::super::owner_scoped::advance::AdvanceRound,
        protected: String,
        continuation: Option<super::super::owner_scoped::advance::AdvanceReady>,
    },
    ScopedAdvanceReady { target: ContextRef3, request: String },
    ScopedAdvancePacket {
        target: ContextRef3,
        offer: wire::ScopedPairOffer,
        prepared: Option<super::super::owner_scoped::advance::PreparedAdvanceOffer>,
        completed: Option<super::super::owner_scoped::advance::CompletedPermission>,
        continuation: Option<super::super::owner_scoped::advance::CompletedPermission>,
        ticket: String, sender: String, recipient: String, content: String,
    },
    ScopedAdvanceFinish { target: ContextRef3, request: String, peer: super::super::owner_scoped::advance::AdvanceReady },
    ScopedAdvanceRenewPermission { target: ContextRef3, draft: super::super::owner_scoped::advance::AdvanceDraftBasis },
    ScopedAdvanceStatus { target: ContextRef3, request: String },
    ScopedRecovery { request: String, action: super::super::scoped_recovery::Operation, sealed: String },
    ScopedRecoveryStatus { request: String },
    ChannelCreate { request: String, title: String },
    ChannelPublish {
        group: String, audience: kilogram_protocol::channels_v1::Audience,
        request: String, stamp: String, text: String,
    },
    ChannelRequest {
        group: String, audience: kilogram_protocol::channels_v1::Audience,
        request: String, stamp: String, text: String,
        #[serde(default)]
        cancel: bool,
    },
    Groups,
    GroupHistory { group: String, before: Option<String> },
    GroupHistoryAfter { group: String, after: db::groups::Position },
    GroupRevision { group: String, head: kilogram_protocol::groups_v1::Head, revision: kilogram_protocol::revisions_v1::Revision },
    GroupRevisionStatus { group: String, revision: kilogram_protocol::revisions_v1::Revision },
    GroupRevisionCancel { group: String, revision: kilogram_protocol::revisions_v1::Revision },
    GroupVersionHistory { group: String, event: String, offset: usize, cursor: Option<String> },
    GroupRevisionTarget { group: String, head: kilogram_protocol::groups_v1::Head, event: String },
    GroupRevisionAudit { group: String, event: String },
    GroupCreate { request: String, title: String },
    ScopedRoomCreate { request: String, title: String, channel: bool },
    GroupInvite { group: String, head: kilogram_protocol::groups_v1::Head, target: ContextRef3 },
    GroupJoin { group: String, head: kilogram_protocol::groups_v1::Head, invitation: String, accept: bool },
    ScopedRoomAccept { group: String, head: kilogram_protocol::groups_v1::Head, candidate: String },
    ScopedRoomBind { group: String, head: kilogram_protocol::groups_v1::Head, member: String, target: ContextRef3 },
    ScopedRoomConfirmBind { group: String, head: kilogram_protocol::groups_v1::Head, request: String },
    ScopedDisclosureView { target: ContextRef3 },
    ScopedDisclosureCapture { target: ContextRef3, choices: [super::super::scoped_disclosure::Selector; 2], request: String },
    ScopedDisclosureSend { target: ContextRef3, choices: [super::super::scoped_disclosure::Selector; 2], captured: wire::ScopedLinkIntent },
    ScopedDisclosureConfirm { target: ContextRef3, offer: String },
    GroupSend { group: String, head: kilogram_protocol::groups_v1::Head, request: String, text: String },
    GroupRequest { group: String, head: kilogram_protocol::groups_v1::Head, request: String, text: String },
    GroupLeave { group: String, head: kilogram_protocol::groups_v1::Head },
    GroupRemove { group: String, head: kilogram_protocol::groups_v1::Head, member: String },
    GroupAttachment { group: String, head: kilogram_protocol::groups_v1::Head },
    GroupFileImport { group: String, head: kilogram_protocol::groups_v1::Head, path: std::path::PathBuf },
    GroupFileForward { group: String, head: kilogram_protocol::groups_v1::Head, object: String, revision: u64, target: String, target_head: kilogram_protocol::groups_v1::Head },
    ChannelFileForwardPersonal {
        group: String,
        head: kilogram_protocol::groups_v1::Head,
        object: String,
        revision: u64,
        target: ContextRef3,
        consent: String,
    },
    GroupFileSend { group: String, head: kilogram_protocol::groups_v1::Head, request: String, object: String, revision: u64 },
    GroupFileStatus { group: String, head: kilogram_protocol::groups_v1::Head, request: String, object: String, revision: u64, expected: Option<String> },
    GroupFileCancelIntent { group: String, head: kilogram_protocol::groups_v1::Head, request: String, object: String, revision: u64 },
    GroupFileDownload { group: String, head: kilogram_protocol::groups_v1::Head, event: String, revision: Option<u64>, paused: bool },
    GroupFileRetire { group: String, head: kilogram_protocol::groups_v1::Head, object: String, revision: u64 },
    GroupFileExport { group: String, head: kilogram_protocol::groups_v1::Head, event: String, object: String, revision: u64, id: String, path: String, conflict: Option<String> },
    GroupFileExportStatus { group: String, id: String },
    GroupFileExportAck { group: String, head: kilogram_protocol::groups_v1::Head, id: String, manual: bool },
    GroupFileExportCheck { group: String, head: kilogram_protocol::groups_v1::Head, id: String, discard: bool },
    GroupFileExportCancel { group: String, head: kilogram_protocol::groups_v1::Head, id: String },
    GroupArchiveStart { group: String, head: kilogram_protocol::groups_v1::Head, revision: u64 },
    GroupArchiveStep { group: String, head: kilogram_protocol::groups_v1::Head },
    Files { target: ContextRef3 },
    ImportFile { target: ContextRef3, path: String },
    SendFile { target: ContextRef3, object: String, revision: u64, request: String },
    DownloadFile { target: ContextRef3, event: String, paused: bool },
    ExportFile { target: ContextRef3, id: String, event: String, destination: String, replace: bool, conflict: Option<String> },
    RetireFile { target: ContextRef3, object: String, revision: u64 },
    CancelFileExport { target: ContextRef3, id: String },
    ExportStatus { target: ContextRef3, id: String },
    CheckFileExport { target: ContextRef3, id: String, discard: bool },
    AcknowledgeExport { target: ContextRef3, id: String, manual: bool },
    FileActionStatus { id: String },
    FileRequest { target: ContextRef3, request: String },
    Metadata {
        relationship: String,
        offset: usize,
    },
    Register {
        operation: String,
        expected_generation: u64,
        pair: PairRecord,
    },
    Save {
        operation: String,
        expected_hash: String,
        pair: PairRecord,
    },
    Approve {
        relationship: String,
        record_hash: String,
        expected_hash: String,
    },
    BeginInstall {
        relationship: String,
        record_hash: String,
    },
    Install {
        relationship: String,
        record_hash: String,
    },
    Cancel {
        relationship: String,
        expected_hash: String,
        operation: String,
    },
    ContextStatus {
        target: ContextRef3,
    },
    ContextStatuses {
        targets: Vec<ContextRef3>,
    },
    Send {
        target: ContextRef3,
        request: String,
        text: String,
        captured_peer: Option<String>,
    },
    ScopedSendCheck { target: ContextRef3, captured_peer: String, request: Option<String> },
    Request {
        target: ContextRef3,
        request: String,
    },
    DirectRevision { target: ContextRef3, revision: kilogram_protocol::revisions_v1::Revision },
    DirectRevisionStatus { target: ContextRef3, revision: kilogram_protocol::revisions_v1::Revision },
    DirectVersionHistory { target: ContextRef3, event: String, offset: usize, cursor: Option<String> },
    DirectRevisionTarget { target: ContextRef3, event: String },
    ArchivedDirectGenerations { target: ContextRef3 },
    ArchivedDirectPage { target: ContextRef3, generation: u64, cursor: Option<String> },
    ArchivedDirectFile {
        target: ContextRef3,
        source: super::super::attachments::ArchivedFileSource,
        work: super::super::attachments::ArchivedFileWork,
    },
    History {
        target: ContextRef3,
        cursor: Option<String>,
        limit: usize,
        #[serde(default)]
        projected: bool,
    },
    HistoryPosition {
        target: ContextRef3,
        completed: Option<String>,
    },
    HistoryFollow {
        target: ContextRef3,
        completed: String,
        projected: bool,
    },
    HistoryPoint {
        target: ContextRef3,
        event: String,
    },
    ExportLocator {
        target: ContextRef3,
    },
    ImportLocator {
        target: ContextRef3,
        raw: String,
    },
    ImportAuthority {
        raw: String,
    },
    ImportScopedAuthority {
        target: ContextRef3,
        raw: String,
    },
    Continuity {
        relationship: String,
        record_hash: String,
        action: String,
        packet: Option<kilogram_first_dialog::renewal_wire::Packet>,
        slot: u8,
        cursor: Option<String>,
        expected_current: Option<[String; 2]>,
    },
}
fn reference(target: &ContextRef3) -> Result<db::contacts::ContextRef> {
    target.validate()?;
    Ok(db::contacts::ContextRef {
        relationship: parse_id(&target.relationship)?,
        context: parse_id(&target.context)?,
    })
}
fn resolve(owner: &owner::Owner2, target: &ContextRef3) -> Result<u8> {
    Ok(owner
        .repository
        .resolve_context(reference(target)?)?
        .ordinal())
}
fn metadata_hash(raw: &[u8]) -> String {
    blake3::hash(raw).to_hex().to_string()
}
fn record_hash(record: &Record) -> Result<String> {
    Ok(metadata_hash(&serde_json::to_vec(record)?))
}
fn loaded(owner: &mut owner::Owner2, id: &str, doc: &Profile3Document) -> Result<PairRecord> {
    let id = parse_id(id)?;
    let p = owner.repository.account_profile()?;
    let entry = p
        .relationships
        .iter()
        .find(|r| r.relationship == id)
        .context("Unknown saved contact")?;
    let pair: PairRecord = serde_json::from_slice(&entry.metadata)?;
    pair.validate(&doc.home, &doc.public)?;
    let r = p
        .directory
        .relationships
        .iter()
        .find(|r| r.id == id)
        .context("Directory contact")?;
    ensure!(
        parse_id(&pair.record.invitation)? == r.invitation
            && pair
                .record
                .contexts
                .each_ref()
                .map(|id| parse_id(id))
                .into_iter()
                .collect::<Result<Vec<_>>>()?
                == r.contexts,
        "Canonical contact record/directory binding"
    );
    ensure!(
        peer(&pair.record)? == r.peer,
        "Canonical contact peer binding"
    );
    Ok(pair)
}
fn peer(record: &Record) -> Result<Option<db::contacts::Peer>> {
    record
        .peer
        .as_ref()
        .map(|p| {
            p.validate()?;
            let verified = wire::ParsedCredentialBundle::parse(
                &kilogram_first_dialog::artifact::unhex(&p.credential, 16 * 1024)?,
            )?
            .verify_root()?;
            Ok(db::contacts::Peer {
                account: *p.account.as_bytes(),
                device: *p.device.as_bytes(),
                certificate: verified.cert_ref(),
            })
        })
        .transpose()
}
fn relation(pair: &PairRecord) -> Result<db::contacts::Relationship> {
    let contexts = [
        parse_id(&pair.record.contexts[0])?,
        parse_id(&pair.record.contexts[1])?,
    ];
    let invitation = parse_id(&pair.record.invitation)?;
    let id = db::contacts::relationship_id(invitation, contexts)?;
    ensure!(hex(&id) == pair.relationship, "Relationship identifier");
    Ok(db::contacts::Relationship {
        id,
        invitation,
        contexts,
        peer: peer(&pair.record)?,
        active: false,
        irreversible: false,
        retired: false,
        renewing: false,
    })
}
fn commit_pair(
    owner: &mut owner::Owner2,
    operation: &str,
    expected: Option<u64>,
    op: db::AccountOperation,
) -> Result<Json> {
    let generation = expected.unwrap_or_else(|| owner.repository.generation());
    let result = owner
        .repository
        .account_commit(generation, parse_id(operation)?, op, &mut || Ok(()));
    if owner.repository.requires_reopen() {
        owner.needs_reopen = true;
    }
    result?;
    owner.refresh_registered_contexts()?;
    owner.catalogue_changes.send_replace(());
    Ok(json!({"generation":owner.repository.generation(),"operation":operation}))
}
fn update(
    owner: &mut owner::Owner2,
    old: &PairRecord,
    next: &PairRecord,
    operation: &str,
    transition: db::RelationshipTransition,
) -> Result<Json> {
    commit_pair(
        owner,
        operation,
        None,
        db::AccountOperation::SaveRelationship {
            relationship: parse_id(&old.relationship)?,
            expected_metadata: *blake3::hash(&serde_json::to_vec(old)?).as_bytes(),
            metadata: serde_json::to_vec(next)?,
            transition,
        },
    )
}
fn selected_record(
    owner: &mut owner::Owner2,
    id: &str,
    hash: &str,
    doc: &Profile3Document,
) -> Result<PairRecord> {
    let pair = loaded(owner, id, doc)?;
    ensure!(
        record_hash(&pair.record)? == hash,
        "Saved displayed contact changed"
    );
    Ok(pair)
}
fn history_if_ready<T>(read: std::result::Result<T, db::Error>, sources: u64) -> Result<Option<T>> {
    match read {
        Ok(position) => Ok(Some(position)),
        // A newly installed context can precede its authenticated history Init.
        // Missing history with existing sources, corruption and bad cursors
        // remain errors; this flag never invents an empty authenticated page.
        Err(db::Error::HistoryUnavailable) if sources == 0 => Ok(None),
        Err(error) => Err(error.into()),
    }
}
#[test]
fn desktop_history_readiness_waits_only_for_fresh_missing_index() -> Result<()> {
    assert!(history_if_ready(Ok(()), 0)?.is_some());
    assert!(history_if_ready(Ok(()), 1)?.is_some());
    assert!(history_if_ready::<()>(Err(db::Error::HistoryUnavailable), 0)?.is_none());
    for (error, sources) in [
        (db::Error::HistoryUnavailable, 1),
        (db::Error::Integrity("fixture corruption"), 0),
        (db::Error::InvalidCursor, 0),
    ] {
        assert!(history_if_ready::<()>(Err(error), sources).is_err());
    }
    Ok(())
}
fn status(owner: &mut owner::Owner2, c: u8) -> Result<Json> {
    if !owner.repository.installed(c)? {
        return Ok(json!({"installed":false,"active":false,"connected":false}));
    }
    let s = owner.snapshot(c)?;
    let counts = owner.repository.counts(c)?;
    let history = history_if_ready(owner.repository.history_position(c, None), counts.sources)?;
    let history_segment = owner.repository.direct_history_segment(c)?;
    let current = owner.require(c, false);
    let connected = if let Ok((snapshot, _)) = &current {
        owner.live_lease(c, snapshot).is_ok()
    } else {
        false
    };
    let path = owner.leases[context_index(c)]
        .as_ref()
        .filter(|_| connected)
        .and_then(|lease| {
            lease
                .connection
                .paths()
                .iter()
                .find(|p| p.is_selected())
                .map(|p| match p.remote_addr() {
                    iroh::TransportAddr::Ip(_) => "direct",
                    iroh::TransportAddr::Relay(_) => "relay",
                    _ => "unknown",
                })
        });
    let permission = wire::ParsedConsent2::parse(&s.spec.consent)?;
    let (not_before, expires) = permission.interval();
    let legacy_retained = owner.repository.legacy_originals_closed(c, s.head.role)?;
    let accepts_originals = current.is_ok() && !legacy_retained && !s.scoped_advance_pending;
    let (waiting_revisions, unavailable_revisions) = owner.repository.revision_counts(db::revisions::Location::Contact(c))?;
    Ok(
        json!({"installed":true,"history_ready":history.is_some(),"history_view":history.map(|position| hex(&position.view)),
        "history_segment":history_segment,"context":hex(&s.head.context),"role":s.head.role,"active":s.head.active,"phase":s.head.phase,
        "connected":connected,"permission_current":current.is_ok(),"permission_error":current.err().map(|e|format!("{e:#}")),
        "identity_mode":if db::scoped_context_index(c).is_some() { "scoped" } else { "legacy" },
        "accepts_originals":accepts_originals,"legacy_retained":legacy_retained,
        "counts":counts,"selected_route":path,"native_generation":s.head.native_generation,
        "waiting_revisions":waiting_revisions,"unavailable_revisions":unavailable_revisions,
        "consent":hex(&permission.reference()),"not_before":not_before,"expires":expires,"generation":s.head.generation}),
    )
}
pub(super) fn frame(
    owner: &mut owner::Owner2,
    raw: &[u8],
    instance: Id,
    doc: &Profile3Document,
) -> Result<Vec<u8>> {
    ensure!(
        owner.repository.is_contacts(),
        "Account IPC requires its typed layout"
    );
    let value = wire::decode(raw, 32 * 1024)?;
    let fields = value.list()?;
    ensure!(
        fields.len() >= 2 && fields[0].uint()? == 3,
        "Account IPC version"
    );
    let opcode = fields[1].uint()?;
    let result = match opcode {
        1 => {
            let f = value.fields(3)?;
            b(serde_json::to_vec(&execute(
                owner,
                f[2].bytes()?,
                instance,
                doc,
            )?)?)
        }
        2 => {
            let f = value.fields(4)?;
            b(owner.account_import_begin(usize::try_from(f[2].uint()?)?, f[3].fixed()?)?)
        }
        3 => {
            let f = value.fields(5)?;
            owner.public_import_part(
                f[2].fixed()?,
                usize::try_from(f[3].uint()?)?,
                f[4].bytes()?,
            )?;
            a([])
        }
        4 => {
            let f = value.fields(3)?;
            let raw = owner.account_import_take(f[2].fixed()?)?;
            b(serde_json::to_vec(&execute(owner, &raw, instance, doc)?)?)
        }
        _ => anyhow::bail!("Unsupported account command frame"),
    };
    Ok(wire::encode(&a([u(3), u(opcode), result]), 48 * 1024)?)
}
#[cfg(test)]
pub(in crate::ordered_dialog::runtime2) fn fixture_search_open(
    owner: &mut owner::Owner2,
    document: &Profile3Document,
    page: &super::super::search::SearchPage,
    event: Id,
    binding: u64,
) -> Result<Json> {
    let request = json!({"op":"search-open", "token":page.token, "page":page.page,
        "event":hex(&event), "binding":binding});
    execute(owner, &serde_json::to_vec(&request)?, [0; 32], document)
}

fn execute(
    owner: &mut owner::Owner2,
    raw: &[u8],
    instance: Id,
    doc: &Profile3Document,
) -> Result<Json> {
    ensure!(raw.len() <= 96 * 1024, "Account command cap");
    let command: Command = serde_json::from_slice(raw)?;
    match command {
        Command::ConversationFiles { request } => owner.conversation_files(instance, request),
        Command::Files { target } => owner.file_view(resolve(owner, &target)?),
        Command::ImportFile { target, path } => {
            ensure!(!path.is_empty() && path.len() <= 4096, "Attachment source path bound");
            let id = owner.import_file(resolve(owner, &target)?, path.into())?;
            Ok(json!({"id":hex(&id),"state":"preparing"}))
        }
        Command::SendFile { target, object, revision, request } => {
            let request = kilogram_first_dialog::artifact::unhex(&request, 16)?;
            let request = request.as_slice().try_into().map_err(|_| anyhow::anyhow!("File request ID"))?;
            let outcome = owner.queue_file(resolve(owner, &target)?, parse_id(&object)?, revision, request)?;
            Ok(json!({"state":"queued","event":outcome.event.map(|event|hex(&event))}))
        }
        Command::DownloadFile { target, event, paused } => {
            owner.download_file(resolve(owner, &target)?, parse_id(&event)?, paused)?;
            Ok(json!({"accepted":true}))
        }
        Command::ExportFile { target, id, event, destination, replace, conflict } => {
            let id = owner.export_file(resolve(owner, &target)?, parse_id(&id)?, parse_id(&event)?, destination, replace,
                conflict.as_deref().map(parse_id).transpose()?)?;
            Ok(json!({"id":hex(&id),"state":"writing"}))
        }
        Command::RetireFile { target, object, revision } => {
            let object = parse_id(&object)?;
            let context = resolve(owner, &target)?;
            if owner.file_copy(context, object)?.revision == revision && owner.file_has_reader(object) {
                return Ok(json!({"state":"read-in-progress"}));
            }
            owner.retire_file(context, object, revision)?;
            Ok(json!({"id":hex(&object),"state":"retiring"}))
        }
        Command::CancelFileExport { target, id } => {
            owner.cancel_file_export(resolve(owner, &target)?, parse_id(&id)?)?;
            Ok(json!({"state":"cancelling"}))
        }
        Command::ExportStatus { target, id } => {
            let (state, acknowledge) = owner.file_export_status(resolve(owner, &target)?, parse_id(&id)?)?;
            Ok(json!({"state":state,"acknowledge":acknowledge}))
        }
        Command::CheckFileExport { target, id, discard } => {
            let id = parse_id(&id)?;
            let context = resolve(owner, &target)?;
            ensure!(owner.repository.attachment_export_context(id)? == Some(context), "Save selection changed");
            owner.check_file_export(id, discard)?;
            Ok(json!({"state":"checking-export","id":hex(&id)}))
        }
        Command::AcknowledgeExport { target, id, manual } => {
            owner.acknowledge_file_export(resolve(owner, &target)?, parse_id(&id)?, manual)?;
            Ok(json!({"accepted":true}))
        }
        Command::FileActionStatus { id } => Ok(json!({"state":owner.file_outcome(parse_id(&id)?)})),
        Command::FileRequest { target, request } => {
            let request = kilogram_first_dialog::artifact::unhex(&request, 16)?;
            let request = request.as_slice().try_into().map_err(|_| anyhow::anyhow!("File request ID"))?;
            let c = resolve(owner, &target)?;
            match owner.repository.request_body(c, request)? {
                None => Ok(json!({"state":"absent"})),
                Some((outcome, db::HistoryBody::File(_))) => Ok(json!({"state":"queued","event":outcome.event.map(|event|hex(&event))})),
                Some(_) => anyhow::bail!("File request kind conflict"),
            }
        }
        Command::AttachmentLayout => attachment_layout(&mut owner.repository),
        Command::InitializeAttachments { token } => {
            ensure!(!owner.account_network_requested, "Attachment conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.attachments.context("Missing attachment initialization")?;
            ensure!(!header.ready && header.token == token, "Exact attachment initialization token");
            let upgrade = attachment_upgrade(&header)?;
            let layout = owner.repository.attachment_layout()?;
            if layout.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeAttachments(upgrade))?;
            }
            attachment_layout(&mut owner.repository)
        }
        Command::GroupsLayout => groups_layout(&mut owner.repository),
        Command::InitializeGroups { token } => {
            ensure!(!owner.account_network_requested, "Groups conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.groups.context("Missing groups initialization")?;
            ensure!(!header.ready && header.token == token, "Exact groups initialization token");
            let upgrade = groups_upgrade(&header)?;
            let layout = owner.repository.groups_layout()?;
            if layout.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeGroups(upgrade))?;
            }
            groups_layout(&mut owner.repository)
        }
        Command::GroupFilesLayout => group_layout_json(owner.repository.group_files_layout()?),
        Command::InitializeGroupFiles { token } => {
            ensure!(!owner.account_network_requested, "Group files conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.group_files.context("Missing group files initialization")?;
            ensure!(!header.ready && header.token == token, "Exact group files initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.group_files_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeGroupFiles(upgrade))?;
            }
            group_layout_json(owner.repository.group_files_layout()?)
        }
        Command::ChannelsLayout => group_layout_json(owner.repository.channels_layout()?),
        Command::InitializeChannels { token } => {
            ensure!(!owner.account_network_requested, "Channel conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.channels.context("Missing channel initialization")?;
            ensure!(!header.ready && header.token == token, "Exact channel initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.channels_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeChannels(upgrade))?;
            }
            group_layout_json(owner.repository.channels_layout()?)
        }
        Command::RevisionsLayout => group_layout_json(owner.repository.revisions_layout()?),
        Command::InitializeRevisions { token } => {
            ensure!(!owner.account_network_requested, "Message revisions conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.revisions.context("Missing message revisions initialization")?;
            ensure!(!header.ready && header.token == token, "Message revisions initialization token changed");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.revisions_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeRevisions(upgrade))?;
            }
            group_layout_json(owner.repository.revisions_layout()?)
        }
        Command::ScopedIdentityLayout => group_layout_json(owner.repository.scoped_identity_layout()?),
        Command::InitializeScopedIdentity { token } => {
            ensure!(!owner.account_network_requested, "Scoped identity conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.scoped_identity.context("Missing scoped identity initialization")?;
            ensure!(!header.ready && header.token == token, "Exact scoped identity initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.scoped_identity_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeScopedIdentity(upgrade))?;
            }
            group_layout_json(owner.repository.scoped_identity_layout()?)
        }
        Command::ReadingLayout => group_layout_json(owner.repository.reading_layout()?),
        Command::InitializeReading { token } => {
            ensure!(!owner.account_network_requested, "Reading conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.reading.context("Missing reading initialization")?;
            ensure!(!header.ready && header.token == token, "Exact reading initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.reading_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeReading(upgrade))?;
            }
            group_layout_json(owner.repository.reading_layout()?)
        }
        Command::RepliesLayout => group_layout_json(owner.repository.replies_layout()?),
        Command::InitializeReplies { token } => {
            ensure!(!owner.account_network_requested, "Replies conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.replies.context("Missing replies initialization")?;
            ensure!(!header.ready && header.token == token, "Exact replies initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.replies_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeReplies(upgrade))?;
            }
            group_layout_json(owner.repository.replies_layout()?)
        }
        Command::ReactionsLayout => group_layout_json(owner.repository.reactions_layout()?),
        Command::InitializeReactions { token } => {
            ensure!(!owner.account_network_requested, "Reactions conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.reactions.context("Missing reactions initialization")?;
            ensure!(!header.ready && header.token == token, "Exact reactions initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.reactions_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeReactions(upgrade))?;
            }
            group_layout_json(owner.repository.reactions_layout()?)
        }
        Command::ForwardingLayout => group_layout_json(owner.repository.forwarding_layout()?),
        Command::NotificationsLayout => group_layout_json(owner.repository.notifications_layout()?),
        Command::InitializeNotifications { token } => {
            ensure!(!owner.account_network_requested, "Notifications conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.notifications.context("Missing notifications initialization")?;
            ensure!(!header.ready && header.token == token, "Exact notifications initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.notifications_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeNotifications(upgrade))?;
            }
            group_layout_json(owner.repository.notifications_layout()?)
        }
        Command::RecoveryContinuityLayout => group_layout_json(owner.repository.recovery_continuity_layout()?),
        Command::InitializeRecoveryContinuity { token } => {
            ensure!(!owner.account_network_requested, "Recovery continuity conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.recovery_continuity.context("Missing recovery continuity initialization")?;
            ensure!(!header.ready && header.token == token, "Exact recovery continuity initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.recovery_continuity_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeRecoveryContinuity(upgrade))?;
            }
            group_layout_json(owner.repository.recovery_continuity_layout()?)
        }
        Command::RecoveryDiscoverySettings { expected, enabled, scope, action } => {
            let result = owner.set_recovery_network(expected, enabled, scope, parse_id(&action)?)?;
            Ok(serde_json::to_value(result)?)
        }
        Command::RecoveryPrepare { target, request, action } => {
            use kilogram_runtime_ipc::account3::RecoveryPrepareAction as Prepare;
            let target = reference(&target)?;
            let action = parse_id(&action)?;
            match request {
                Prepare::Allow { previous } => owner.allow_recovery_preparation(
                    target, previous.as_deref().map(parse_id).transpose()?, action,
                )?,
                Prepare::Approve { displayed } => owner.approve_recovery_preparation(target, parse_id(&displayed)?, action)?,
                Prepare::Cancel { permission } => owner.cancel_recovery_preparation(target, parse_id(&permission)?, action)?,
            }
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::RecoveryReplaceRoom { scope, expected, request, action } => {
            use crate::peer_app::RoomReplacementChoice as Choice;
            let action = parse_id(&action)?;
            match request {
                Choice::ReserveCreator { displayed } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.reserve_room_candidate_keys(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::ReserveMember { displayed } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.reserve_lost_member_keys(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::StageMemberIssuer { displayed, .. } | Choice::RenewMemberIssuer { displayed, .. } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.approve_observed_lost_member(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::ConfirmReturnedMember { displayed } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.approve_observed_lost_member_welcome(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::StageHolder { displayed } => owner.approve_observed_room_creator_offer(scope, expected, parse_id(&displayed)?, action)?,
                Choice::ApproveCreator { displayed } => owner.approve_observed_room_candidate_stage(scope, expected, parse_id(&displayed)?, action)?,
                Choice::RenewHolder { displayed } => owner.approve_holder_stage_renewal(scope, expected, parse_id(&displayed)?, action)?,
                Choice::RenewCreator { displayed } => owner.approve_candidate_stage_renewal(scope, expected, parse_id(&displayed)?, action)?,
                Choice::RequestCut { displayed, .. } => owner.accept_room_reader_cut(scope, expected, parse_id(&displayed)?, action)?,
                Choice::ApproveCut { displayed, .. } => owner.endorse_room_reader_cut(scope, expected, parse_id(&displayed)?, action)?,
                Choice::ResumeReaderRequest { displayed, .. } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.request_room_resume_reader(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::ResumeHolderOffer { displayed, .. } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.approve_holder_resume_offer(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::ResumePublisherStage { displayed, .. } | Choice::ResumePublisherRenew { displayed, .. } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.prepare_publisher_resume_stage(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::ResumeHolderConfirm { displayed, .. } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.approve_holder_resume_stage(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
                Choice::ResumeReaderConfirm { displayed, .. } => {
                    let turn = super::super::recovery_readout::StreamTurn::bounded();
                    owner.approve_reader_resume_stage(scope, expected, parse_id(&displayed)?, action, &turn.0)?;
                }
            }
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::RecoveryPrepareRoom { room, request, action } => {
            use crate::peer_app::RoomPreparationAction as Choice;
            let room = parse_id(&room)?;
            let action = parse_id(&action)?;
            match request {
                Choice::Prepare { head, holder, allow_cut } => {
                    owner.start_room_policy_preparation(room, head, parse_id(&holder)?, allow_cut, action)?;
                }
                Choice::Listen { head, previous, allowed } => owner.allow_room_preparation(
                    room, head, previous.as_deref().map(parse_id).transpose()?, allowed, action,
                )?,
                Choice::Approve { displayed } => owner.approve_observed_room_policy(room, parse_id(&displayed)?, action)?,
                Choice::Legacy { head, generation, selected } => {
                    owner.choose_legacy_room_preparation(room, head, generation, selected, action)?;
                }
            }
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::RecoveryPropose { scope, expected, action } => {
            let action = parse_id(&action)?;
            owner.begin_recovery_proposal(scope, expected, action)?;
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::RecoveryReview { scope, expected, displayed, action } => {
            let action = parse_id(&action)?;
            owner.approve_recovery_review(scope, expected, parse_id(&displayed)?, action)?;
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::RecoveryRefuse { scope, expected, displayed, action } => {
            let action = parse_id(&action)?;
            owner.refuse_staged_direct(scope, expected, parse_id(&displayed)?, action)?;
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::RecoveryFinal { scope, expected, displayed, action } => {
            let action = parse_id(&action)?;
            owner.approve_native_final(scope, expected, parse_id(&displayed)?, action)?;
            Ok(serde_json::json!({"accepted":hex(&action)}))
        }
        Command::Notifications { request } => {
            ensure!(raw.len() <= 8 * 1024, "Notification request bound");
            Ok(serde_json::to_value(owner.notification_request(instance, request)?)?)
        }
        Command::InitializeForwarding { token } => {
            ensure!(!owner.account_network_requested, "Forwarding conversion at account startup only");
            let header = Profile::read_header(&doc.home)?.forwarding.context("Missing forwarding initialization")?;
            ensure!(!header.ready && header.token == token, "Exact forwarding initialization token");
            let upgrade = groups_upgrade(&header)?;
            if owner.repository.forwarding_layout()?.upgrade.as_ref() != Some(&upgrade) {
                commit_pair(owner, &token, Some(header.source_generation), db::AccountOperation::InitializeForwarding(upgrade))?;
            }
            group_layout_json(owner.repository.forwarding_layout()?)
        }
        Command::ForwardDestination { target } =>
            Ok(serde_json::to_value(owner.capture_forward_destination(target)?)?),
        Command::ForwardStatus => owner.forward_status(),
        Command::ForwardPrepare { revision, capture, source, destination } =>
            owner.prepare_forward(revision, parse_id(&capture)?, source, destination),
        Command::ForwardSend { revision, capture } => owner.send_forward(revision, parse_id(&capture)?),
        Command::ForwardCancel { revision, capture } =>
            owner.cancel_forward(revision, capture.as_deref().map(parse_id).transpose()?),
        Command::ForwardDismiss { revision, capture } => owner.dismiss_forward(revision, parse_id(&capture)?),
        Command::ReadingOverview { targets, expanded, with_projection } => {
            ensure!(targets.iter().collect::<std::collections::BTreeSet<_>>().len() == targets.len(), "Duplicate reading targets");
            let summaries = owner.repository.reading_summaries(&targets, expanded)?;
            Ok(if with_projection {
                json!({"summaries":summaries,"projection":owner.repository.projection_generation()})
            } else { json!(summaries) })
        }
        Command::ReadingMark { operation, mark } => {
            let target = mark.target;
            let generation = owner.repository.generation();
            let result = owner.repository.account_commit(generation, parse_id(&operation)?,
                db::AccountOperation::Reading(mark), &mut || Ok(()));
            if owner.repository.requires_reopen() {
                owner.needs_reopen = true;
            }
            result?;
            Ok(json!(owner.repository.reading_summaries(&[target], Some(target))?.pop().flatten()))
        }
        Command::ReadingOpen { target, binding, point, reply_projection } => {
            let mut page = reading_open(owner, target, binding, point)?;
            if reply_projection {
                page["projection"] = json!(owner.repository.projection_generation());
            }
            Ok(page)
        }
        Command::ReplyCapture { target, event, version } => {
            let mut captured = owner.capture_reply_target(target, parse_id(&event)?, version)?;
            captured["projection"] = json!(owner.repository.projection_generation());
            Ok(captured)
        }
        Command::ReactionCapture { target, binding, event, version, choice } =>
            Ok(serde_json::to_value(owner.capture_reaction(target, binding, parse_id(&event)?, version, choice)?)?),
        Command::ReactionSubmit { capture } => Ok(serde_json::to_value(owner.submit_reaction(capture)?)?),
        Command::ReactionReadback { command } => Ok(serde_json::to_value(owner.reaction_readback(command)?)?),
        Command::ReactionSummary { target, binding, event, version } =>
            Ok(serde_json::to_value(owner.reaction_summary(target, binding, parse_id(&event)?, version)?)?),
        Command::ReplyPreview { target, binding, event } => owner.preview_reply(target, binding, parse_id(&event)?),
        Command::ReplyOpen { target, binding, token } => {
            let point = owner.reply_preview_point(target, binding, parse_id(&token)?)?;
            let mut page = reading_open(owner, target, binding, point)?;
            page["reply_point"] = json!(point);
            page["projection"] = json!(owner.repository.projection_generation());
            page["at_end"] = json!(true);
            Ok(page)
        }
        Command::DirectReply { target, request, captured, text, send } => {
            let c = resolve(owner, &target)?;
            let request = group_request_id(&request)?;
            if send { owner.queue_direct_reply(c, request, captured, text) }
            else { owner.direct_reply_status(c, request, &kilogram_protocol::replies_v1::Text { target: captured.reference(), body: text }) }
        }
        Command::RoomReply { group, head, request, captured, stamp, text, send, cancel } => {
            use kilogram_protocol::{channels_v1::{Audience, Kind}, group_files_v1::LeafIdentity, replies_v1 as replies};
            let replies::CapturedTarget::Room { reference, audience, leaf } = captured else { anyhow::bail!("Вид переписки изменился"); };
            let id = parse_id(&group)?;
            let request = group_request_id(&request)?;
            let stamp = parse_id(&stamp)?;
            let body = replies::Text { target: reference, body: text };
            let record = owner.repository.group_record(id)?.context("Переписка недоступна")?;
            let kind = record.kind()?;
            let found = match kind {
                Kind::Group => owner.group_reply_status(id, head, request, body.clone())?,
                Kind::Channel => owner.channel_reply_request(id, audience, request, stamp, &body)?,
            };
            if cancel && found.is_none() && kind == Kind::Channel {
                owner.cancel_channel_reply(&record, audience, request, stamp, &body)?;
            }
            if !send || found.is_some() { return Ok(json!({"event":found.map(|event|hex(&event))})); }
            let local = record.local.as_ref().context("Действующее участие недоступно")?;
            ensure!(LeafIdentity::from_leaf(local)? == leaf, "Лист участия изменился");
            let event = match kind {
                Kind::Group => {
                    ensure!(Audience::new(record.head.id, &record.roster)? == audience, "Состав группы изменился");
                    owner.send_group_reply(id, head, request, body)?
                }
                Kind::Channel => owner.publish_channel_reply(id, audience, request, stamp, body)?,
            };
            Ok(json!({"event":hex(&event)}))
        }
        Command::SearchBegin { target, query } => owner.search_begin(target, &query),
        Command::SearchStep { token, step, next_page, #[cfg(debug_assertions)] measure } => {
            #[cfg(debug_assertions)]
            if measure {
                let wall_us = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_micros();
                let start = std::time::Instant::now();
                let mut reply = owner.search_step(&token, step, next_page)?;
                let elapsed_us = start.elapsed().as_micros();
                reply["timing"] = json!({"token":token,"step":step,"wall_us":wall_us,"elapsed_us":elapsed_us});
                return Ok(reply);
            }
            owner.search_step(&token, step, next_page)
        }
        Command::SearchStatus { token } => owner.search_status(&token),
        Command::SearchOpen { token, page, event, binding } => {
            let event_id = parse_id(&event)?;
            let (target, point, hit) = owner.search_point(&token, page, event_id)?;
            let mut view = reading_open(owner, target, binding, point)
                .map_err(|_| anyhow::anyhow!("Позиция результата недоступна"))?;
            let (field, key) = if matches!(point, db::reading::Point::Direct(_)) {
                ("items", "event_id")
            } else {
                ("rows", "id")
            };
            let row = view[field].as_array()
                .and_then(|rows| rows.iter().find(|row| row[key] == event))
                .context("Позиция результата недоступна")?;
            ensure!(hit.agrees_with(&row["version"]), "Версия результата изменилась");
            view["search_point"] = json!(point);
            Ok(view)
        }
        Command::SearchCancel { token } => {
            owner.search.cancel(&token);
            Ok(Json::Null)
        }
        Command::ScopedCutoverStatus { target } => {
            let target = reference(&target)?;
            let Some(status) = owner.repository.scoped_cutover_read(target)? else {
                if let Some(terminal) = owner.repository.retired_scoped_cutover(target)? {
                    return Ok(json!({
                        "state":"refused", "intent":hex(&terminal.intent.digest()?),
                        "contexts":terminal.intent.scoped_wire.map(|wire| hex(&wire)),
                        "local":terminal.local, "peer":terminal.peer,
                    }));
                }
                return Ok(json!({"state":"absent"}));
            };
            Ok(json!({
                "state": if status.ready { "ready" } else { "prepared" },
                "intent": hex(&status.intent.digest()?),
                "contexts": status.intent.scoped_wire.map(|wire| hex(&wire)),
                "local": status.local, "peer": status.peer,
            }))
        }
        Command::PrepareScopedPair { generation, operation, preparation, sealed } => {
            let sealed = kilogram_first_dialog::artifact::unhex(&sealed, 4096)?;
            owner.prepare_scoped_pair(preparation, &sealed, generation, parse_id(&operation)?)?;
            Ok(json!({"state":"prepared"}))
        }
        Command::InstallScopedPair { generation, operation, install } => {
            owner.install_scoped_pair(install, generation, parse_id(&operation)?)?;
            Ok(json!({"state":"ready"}))
        }
        Command::ScopedCutoverDecide { target, intent, decline } => {
            let decision = owner.decide_scoped_cutover(reference(&target)?, parse_id(&intent)?, decline)?;
            Ok(json!({"decision":decision}))
        }
        Command::ScopedCutoverImport { target, intent, decision } => {
            owner.import_peer_scoped_cutover(reference(&target)?, parse_id(&intent)?, decision)?;
            Ok(json!({"imported":true}))
        }
        Command::ScopedCutoverRetire { target, intent } => {
            owner.retire_scoped_cutover(reference(&target)?, parse_id(&intent)?)?;
            Ok(json!({"state":"refused"}))
        }
        Command::ScopedCutoverLocators { target, intent, locators } => {
            let target = reference(&target)?;
            let current = owner.repository.scoped_cutover_read(target)?.context("No scoped cutover")?;
            ensure!(current.ready && current.intent.digest()? == parse_id(&intent)?, "Scoped locator cutover changed");
            import_scoped_locators(owner, target.relationship, current.intent.scoped_wire, locators)?;
            Ok(json!({"imported":true}))
        }
        Command::ScopedDirectLocators { relationship, scope, locators } => {
            let card = parse_id(&relationship)?;
            let scope = parse_id(&scope)?;
            let pair = owner.repository.scoped_pairs()?.into_iter().find(|pair| {
                pair.ready && pair.address.card == card && pair.address.scope.id == scope
            }).context("Scoped locator relationship changed")?;
            import_scoped_locators(owner, card, pair.address.wire, locators)?;
            Ok(json!({"imported":true}))
        }
        Command::ScopedAdvanceOffer { target, request, counterpart, renew_permission } => {
            let prepared = owner.prepare_advance_offer(&doc.public.account_root_dir, reference(&target)?,
                group_request_id(&request)?, counterpart, renew_permission)?;
            Ok(serde_json::to_value(prepared)?)
        }
        Command::ScopedAdvanceInspect { target, counterpart } => {
            let (devices, role) = owner.inspect_advance_offer(reference(&target)?, &counterpart)?;
            Ok(json!({"devices":devices.map(|device|hex(&device)),"role":role}))
        }
        Command::ScopedAdvanceScope { target } => {
            let basis = owner.repository.scoped_permission_basis(reference(&target)?)?;
            Ok(json!({"scope":hex(&basis.scope.id)}))
        }
        Command::ScopedAdvanceApprove { target, prepared, counterpart, displayed } => {
            let approval = owner.approve_advance_offer(&doc.public.account_root_dir, reference(&target)?,
                &prepared, &counterpart, parse_id(&displayed)?)?;
            Ok(serde_json::to_value(approval)?)
        }
        Command::ScopedAdvanceRound { target, draft, endpoints, binding, locators, own, remote, protected, continuation } => {
            let [a, b] = endpoints.each_ref().map(|value| parse_id(value));
            let [first, second] = locators.each_ref().map(|value| parse_id(value));
            let protected = zeroize::Zeroizing::new(kilogram_first_dialog::artifact::unhex(&protected, 96 * 1024)?);
            let result = owner.advance_round(&doc.public.account_root_dir, reference(&target)?, &draft,
                [a?, b?], parse_id(&binding)?, [first?, second?], own, &remote, &protected, continuation.as_ref())?;
            Ok(json!({"own":result.own,"protected":hex(&result.protected),"staged":result.staged}))
        }
        Command::ScopedAdvanceReady { target, request } => {
            Ok(serde_json::to_value(owner.scope_advance_ready(reference(&target)?, group_request_id(&request)?)?)?)
        }
        Command::ScopedAdvancePacket { target, offer, prepared, completed, continuation, ticket, sender, recipient, content } => {
            let proof = owner.scope_advance_packet(reference(&target)?, &offer, prepared.as_ref(), completed.as_ref(), continuation.as_ref(), parse_id(&ticket)?,
                parse_id(&sender)?, parse_id(&recipient)?, parse_id(&content)?)?;
            Ok(serde_json::to_value(proof)?)
        }
        Command::ScopedAdvanceFinish { target, request, peer } => {
            owner.scope_advance_finish(reference(&target)?, group_request_id(&request)?, peer)?;
            Ok(json!({"state":"changed"}))
        }
        Command::ScopedAdvanceRenewPermission { target, draft } => {
            owner.renew_scoped_permission(reference(&target)?, &draft)?;
            Ok(json!({"state":"renewed"}))
        }
        Command::ScopedAdvanceStatus { target, request } => {
            let target = reference(&target)?;
            let request = group_request_id(&request)?;
            let changed = owner.repository.scoped_advance_outcome(target)? == Some(request);
            let staged = !changed && owner.repository.pending_scoped_advance(target)?
                .is_some_and(|stage| stage.authorization.claim().request == request);
            Ok(json!({"state": if changed { "changed" } else if staged { "staged" } else { "absent" }}))
        }
        Command::ScopedRecovery { request, action, sealed } => {
            let sealed = kilogram_first_dialog::artifact::unhex(&sealed, 8192)?;
            owner.begin_scoped_recovery(doc, parse_id(&request)?, action, &sealed)
        }
        Command::ScopedRecoveryStatus { request } => owner.scoped_recovery_status(parse_id(&request)?),
        Command::Groups => owner.group_view(),
        Command::GroupHistory { group, before } => owner.group_page(parse_id(&group)?, before.as_deref().map(parse_id).transpose()?),
        Command::GroupHistoryAfter { group, after } => owner.group_page_after(parse_id(&group)?, after),
        Command::GroupRevision { group, head, revision } => {
            let event = owner.send_group_revision(parse_id(&group)?, head, revision)?;
            Ok(json!({"state":"event","event":hex(&event)}))
        }
        Command::GroupRevisionStatus { group, revision } => {
            let event = owner.group_revision_request(parse_id(&group)?, &revision)?;
            Ok(match event {
                Some(event) => json!({"state":"event","event":hex(&event)}),
                None => json!({"state":"absent"}),
            })
        }
        Command::GroupRevisionCancel { group, revision } => {
            owner.cancel_group_revision(parse_id(&group)?, &revision)?;
            Ok(json!({"released":true}))
        }
        Command::GroupVersionHistory { group, event, offset, cursor } => {
            owner.group_version_history(parse_id(&group)?, parse_id(&event)?, offset, cursor.as_deref().map(parse_id).transpose()?)
        }
        Command::GroupRevisionTarget { group, head, event } => {
            let record = owner.group_record_exact(parse_id(&group)?, head)?;
            owner.group_version_target(&record, parse_id(&event)?)
        }
        Command::GroupRevisionAudit { group, event } => owner.group_revision_audit(parse_id(&group)?, parse_id(&event)?),
        Command::GroupCreate { request, title } => {
            let group = owner.create_group(group_request_id(&request)?, title)?;
            Ok(json!({"group":hex(&group)}))
        }
        Command::ScopedRoomCreate { request, title, channel } => {
            use kilogram_protocol::channels_v1::Kind;
            let kind = if channel { Kind::Channel } else { Kind::Group };
            let group = owner.create_scoped_room(&doc.public.account_root_dir, group_request_id(&request)?, title, kind)?;
            Ok(json!({"group":hex(&group)}))
        }
        Command::ChannelCreate { request, title } => {
            let id = owner.create_channel(group_request_id(&request)?, title)?;
            Ok(json!({"group":hex(&id)}))
        }
        Command::ChannelPublish { group, audience, request, stamp, text } => {
            let event = owner.publish_channel_text(parse_id(&group)?, audience, group_request_id(&request)?, parse_id(&stamp)?, text)?;
            Ok(json!({"event":hex(&event)}))
        }
        Command::ChannelRequest { group, audience, request, stamp, text, cancel } => {
            let (id, request, stamp) = (parse_id(&group)?, group_request_id(&request)?, parse_id(&stamp)?);
            let event = owner.channel_text_request(id, audience, request, stamp, &text)?;
            if cancel && event.is_none() {
                owner.cancel_channel_text(id, audience, request, stamp, &text)?;
            }
            Ok(json!({"event":event.map(|value|hex(&value))}))
        }
        Command::GroupInvite { group, head, target } => {
            let selected = resolve(owner, &target)?;
            owner.invite_group(parse_id(&group)?, head, selected)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupJoin { group, head, invitation, accept } => {
            owner.join_room(&doc.public.account_root_dir, parse_id(&group)?, head, parse_id(&invitation)?, accept)?;
            Ok(json!({"accepted":true}))
        }
        Command::ScopedRoomAccept { group, head, candidate } => {
            owner.accept_scoped_room_candidate(parse_id(&group)?, head, parse_id(&candidate)?)?;
            Ok(json!({"accepted":true}))
        }
        Command::ScopedRoomBind { group, head, member, target } => {
            let context = resolve(owner, &target)?;
            owner.propose_scoped_bind(parse_id(&group)?, head, parse_id(&member)?, context)?;
            Ok(json!({"accepted":true}))
        }
        Command::ScopedRoomConfirmBind { group, head, request } => {
            owner.confirm_scoped_bind(parse_id(&group)?, head, group_request_id(&request)?)?;
            Ok(json!({"accepted":true}))
        }
        Command::ScopedDisclosureView { target } => {
            let context = owner.repository.resolve_context(db::contacts::ContextRef { relationship: parse_id(&target.relationship)?, context: parse_id(&target.context)? })?;
            ensure!(db::scoped_context_index(context.ordinal()).is_some(), "Контекстная переписка изменилась");
            owner.disclosure_view(context.reference())
        }
        Command::ScopedDisclosureCapture { target, choices, request } => {
            let c = resolve(owner, &target)?;
            Ok(serde_json::to_value(owner.capture_disclosure(c, &choices, group_request_id(&request)?)?)?)
        }
        Command::ScopedDisclosureSend { target, choices, captured } => {
            let c = resolve(owner, &target)?;
            let offer = owner.send_disclosure(c, &choices, captured)?;
            Ok(json!({"offer":hex(&offer)}))
        }
        Command::ScopedDisclosureConfirm { target, offer } => {
            let c = resolve(owner, &target)?;
            owner.confirm_disclosure(c, parse_id(&offer)?)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupSend { group, head, request, text } => {
            let event = owner.send_group(parse_id(&group)?, head, group_request_id(&request)?, text)?;
            Ok(json!({"event":hex(&event)}))
        }
        Command::GroupRequest { group, head, request, text } => {
            let event = owner.group_request(parse_id(&group)?, head, group_request_id(&request)?, &text)?;
            Ok(json!({"event":event.map(|value|hex(&value))}))
        }
        Command::GroupLeave { group, head } => {
            owner.leave_group(parse_id(&group)?, head)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupRemove { group, head, member } => {
            owner.exclude_group_member(parse_id(&group)?, head, parse_id(&member)?)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupAttachment { group, head } => owner.group_attachment(parse_id(&group)?, head),
        Command::GroupFileImport { group, head, path } => {
            let id = owner.import_group_file(parse_id(&group)?, head, path)?;
            Ok(json!({"object":hex(&id)}))
        }
        Command::GroupFileForward { group, head, object, revision, target, target_head } => {
            let group = parse_id(&group)?;
            owner.group_record_exact(group, head)?;
            let id = owner.forward_group_file(group, parse_id(&object)?, revision, parse_id(&target)?, target_head)?;
            Ok(json!({"object":hex(&id)}))
        }
        Command::ChannelFileForwardPersonal { group, head, object, revision, target, consent } => {
            let context = resolve(owner, &target)?;
            let id = owner.forward_channel_file_to_contact(
                parse_id(&group)?, head, parse_id(&object)?, revision, context, parse_id(&consent)?,
            )?;
            Ok(json!({"object":hex(&id)}))
        }
        Command::GroupFileSend { group, head, request, object, revision } => {
            let intent = db::group_attachments::Intent {
                group: parse_id(&group)?, head, request: group_request_id(&request)?,
                object: parse_id(&object)?, revision,
            };
            Ok(json!({"event":hex(&owner.send_group_file(intent)?)}))
        }
        Command::GroupFileStatus { group, head, request, object, revision, expected } => {
            let intent = db::group_attachments::Intent {
                group: parse_id(&group)?, head, request: group_request_id(&request)?,
                object: parse_id(&object)?, revision,
            };
            let event = owner.group_file_request(intent)?;
            if let Some(expected) = expected {
                ensure!(event == Some(parse_id(&expected)?), "Квитанция исходного файлового сообщения изменилась");
            }
            Ok(json!({"event":event.map(|event| hex(&event))}))
        }
        Command::GroupFileCancelIntent { group, head, request, object, revision } => {
            owner.cancel_group_file_intent(db::group_attachments::Intent {
                group: parse_id(&group)?, head, request: group_request_id(&request)?,
                object: parse_id(&object)?, revision,
            })?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupFileDownload { group, head, event, revision, paused } => {
            owner.download_group_file(parse_id(&group)?, head, parse_id(&event)?, revision, paused)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupFileRetire { group, head, object, revision } => {
            let group = parse_id(&group)?;
            owner.group_record_exact(group, head)?;
            owner.retire_group_file(group, parse_id(&object)?, revision)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupFileExport { group, head, event, object, revision, id, path, conflict } => {
            let group = parse_id(&group)?;
            owner.group_record_exact(group, head)?;
            let id = owner.export_group_file(group, parse_id(&event)?, parse_id(&object)?, revision, parse_id(&id)?, path, conflict.as_deref().map(parse_id).transpose()?)?;
            Ok(json!({"id":hex(&id)}))
        }
        Command::GroupFileExportStatus { group, id } => {
            let (state, acknowledge) = owner.group_export_status(parse_id(&group)?, parse_id(&id)?)?;
            Ok(json!({"state":state,"acknowledge":acknowledge}))
        }
        Command::GroupFileExportAck { group, head, id, manual } => {
            let group = parse_id(&group)?;
            owner.group_record_exact(group, head)?;
            owner.acknowledge_group_export(group, parse_id(&id)?, manual)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupFileExportCheck { group, head, id, discard } => {
            let group = parse_id(&group)?;
            let id = parse_id(&id)?;
            owner.group_record_exact(group, head)?;
            ensure!(owner.repository.group_export(group, id)?.is_some(), "Save selection changed");
            owner.check_file_export(id, discard)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupFileExportCancel { group, head, id } => {
            let group = parse_id(&group)?;
            let id = parse_id(&id)?;
            owner.group_record_exact(group, head)?;
            ensure!(owner.repository.group_export(group, id)?.is_some(), "Save selection changed");
            owner.cancel_export(id)?;
            Ok(json!({"accepted":true}))
        }
        Command::GroupArchiveStart { group, head, revision } => {
            Ok(json!({"done":owner.archive_group(parse_id(&group)?, head, Some(revision))?}))
        }
        Command::GroupArchiveStep { group, head } => {
            Ok(json!({"done":owner.archive_group(parse_id(&group)?, head, None)?}))
        }
        Command::NetworkStart => {
            let profile = Profile::read_header(&doc.home)?;
            match (profile.recovery_continuity.as_ref(), owner.repository.recovery_continuity_layout()?.upgrade) {
                (Some(ready), Some(marker)) => ensure!(ready.ready && groups_upgrade(ready)? == marker, "Recovery continuity profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Recovery continuity profile/DB fence mismatch"),
            }
            match (profile.notifications.as_ref(), owner.repository.notifications_layout()?.upgrade) {
                (Some(ready), Some(marker)) => ensure!(ready.ready && groups_upgrade(ready)? == marker, "Notifications profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Notifications profile/DB fence mismatch"),
            }
            match (profile.forwarding.as_ref(), owner.repository.forwarding_layout()?.upgrade) {
                (Some(forwarding), Some(marker)) => {
                    ensure!(forwarding.ready && groups_upgrade(forwarding)? == marker, "Forwarding profile has not reached Ready");
                    owner.repository.forwarding_slot()?;
                }
                (None, None) => (),
                _ => anyhow::bail!("Forwarding profile/DB fence mismatch"),
            }
            match (profile.replies.as_ref(), owner.repository.replies_layout()?.upgrade) {
                (Some(replies), Some(marker)) => ensure!(replies.ready && groups_upgrade(replies)? == marker, "Replies profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Replies profile/DB fence mismatch"),
            }
            match (profile.reading.as_ref(), owner.repository.reading_layout().ok().and_then(|layout| layout.upgrade)) {
                (Some(reading), Some(marker)) => ensure!(reading.ready && groups_upgrade(reading)? == marker, "Reading profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Reading profile/DB fence mismatch"),
            }
            match (profile.scoped_identity.as_ref(), owner.repository.scoped_identity_layout().ok().and_then(|layout| layout.upgrade)) {
                (Some(scoped), Some(marker)) => ensure!(scoped.ready && groups_upgrade(scoped)? == marker, "Scoped identity profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Scoped identity profile/DB fence mismatch"),
            }
            match (profile.revisions.as_ref(), owner.repository.revisions_layout().ok().and_then(|layout| layout.upgrade)) {
                (Some(revisions), Some(marker)) => ensure!(revisions.ready && groups_upgrade(revisions)? == marker, "Message revisions profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Message revisions profile/DB fence mismatch"),
            }
            match (profile.channels.as_ref(), owner.repository.channels_layout().ok().and_then(|layout| layout.upgrade)) {
                (Some(channels), Some(marker)) => ensure!(channels.ready && groups_upgrade(channels)? == marker, "Channel profile has not reached Ready"),
                (None, None) => (),
                _ => anyhow::bail!("Channel profile/DB fence mismatch"),
            }
            if owner.repository.attachment_layout()?.upgrade.is_some() {
                match (profile.group_files.as_ref(), owner.repository.group_files_layout()?.upgrade) {
                    (Some(files), Some(marker)) => ensure!(files.ready && groups_upgrade(files)? == marker, "Group files profile has not reached Ready"),
                    (None, None) => (),
                    _ => anyhow::bail!("Group files profile/DB fence mismatch"),
                }
            } else {
                ensure!(profile.group_files.is_none(), "Group files profile/DB fence mismatch");
            }
            if let Some(upgrade) = owner.repository.attachment_layout()?.upgrade {
                let header = profile.attachments.context("Missing attachment profile fence")?;
                ensure!(header.ready && attachment_upgrade(&header)? == upgrade, "Attachment profile has not reached Ready");
                match (profile.groups, owner.repository.groups_layout()?.upgrade) {
                    (Some(groups), Some(marker)) => ensure!(groups.ready && groups_upgrade(&groups)? == marker, "Groups profile has not reached Ready"),
                    (None, None) => (),
                    _ => anyhow::bail!("Groups profile/DB fence mismatch"),
                }
                owner.start_files(&doc.home)?;
            }
            owner.account_network_requested = true;
            owner.catalogue_changes.send_replace(());
            Ok(json!({"network_requested":true}))
        }
        Command::Catalogue => {
            let p = owner.repository.account_profile()?;
            let mut pairs = Vec::new();
            for r in &p.directory.relationships {
                let pair = loaded(owner, &hex(&r.id), doc)?;
                let bytes = serde_json::to_vec(&pair)?;
                pairs.push(json!({"relationship":hex(&r.id),"contexts":r.contexts.map(|id|hex(&id)),"peer":r.peer.as_ref().map(|p|json!({"account":hex(&p.account),"device":hex(&p.device),"certificate":hex(&p.certificate)})),"label":pair.label,
                    "active":r.active,"irreversible":r.irreversible,"retired":r.retired,"approved":pair.approved,
                    "metadata_hash":metadata_hash(&bytes),"metadata_length":bytes.len()}));
            }
            let retained = owner.repository.recovered_catalogue()?;
            let mut labels = std::collections::BTreeMap::new();
            let mut statuses = std::collections::BTreeMap::new();
            if let Some((_, catalogue)) = &retained {
                for prepared in catalogue.prepared_direct() {
                    use kilogram_state::PreparationTarget;
                    let slot = prepared.slot();
                    let prior = &prepared.anchor().initial;
                    let status = match owner.repository.direct_recovery_installed_phase(slot, prior)? {
                        Some(db::DirectRecoveryPhase::LocalCommitted) => "Устройство заменено, ждём подтверждения собеседника",
                        Some(db::DirectRecoveryPhase::BothCommitted) => "Смена устройства подтверждена",
                        _ => continue,
                    };
                    let source = match prepared.target() {
                        PreparationTarget::Legacy(source) | PreparationTarget::Scoped(source) => source,
                    };
                    let label = catalogue.contacts().iter().find(|row| row.slot == slot)
                        .context("Отсутствует исходное имя восстановленной связи")?.label.clone();
                    labels.insert((source.card, prior.scope.id, prior.scope.incarnation, prior.lanes), label);
                    statuses.insert(slot, status);
                }
            }
            let scoped = owner.repository.scoped_pairs()?.into_iter().map(|pair| json!({
                "relationship": hex(&pair.address.card), "contexts": pair.address.wire.map(|wire| hex(&wire)),
                "scope": hex(&pair.address.scope.id), "incarnation":hex(&pair.address.scope.incarnation),
                "ready":pair.ready, "authority_changed":pair.authority_changed,
                "own":hex(&pair.local_authority), "peer":hex(&pair.peer_authority),
                "peer_device":hex(&pair.peer_device), "peer_certificate":hex(&pair.peer_certificate),
                "label": labels.get(&(pair.address.card, pair.address.scope.id, pair.address.scope.incarnation, pair.address.wire)),
            })).collect::<Vec<_>>();
            let recovered = retained.map(|(_, catalogue)| {
                let mut preview = crate::recovery_view::RecoveryPreview::from_catalogue(&catalogue);
                for row in &mut preview.contacts {
                    if let Some(status) = row.slot.and_then(|slot| statuses.get(&slot)) {
                        row.status = (*status).into();
                    }
                }
                preview
            });
            Ok(
                json!({"version":3,"pid":std::process::id(),"instance":hex(&instance),"account":hex(&p.account),"incarnation":hex(&p.incarnation),
                "claim":hex(&p.claim),"device":hex(&p.enrollment.device),"certificate":hex(&wire::hash(b"",&p.enrollment.certificate)),
                "generation":owner.repository.generation(),"pairs":pairs,"scoped_pairs":scoped,"recovered_catalogue":recovered,"recovery_discovery":owner.discovery_settings_view()?,
                "network_ready":owner.endpoint.is_some(),"network_requested":owner.account_network_requested,"network_waiting":owner.account_network_waiting,"resources":owner.resources.snapshot(),"window":owner.window.account_snapshot()}),
            )
        }
        Command::Metadata {
            relationship,
            offset,
        } => {
            let pair = loaded(owner, &relationship, doc)?;
            let bytes = serde_json::to_vec(&pair)?;
            ensure!(offset <= bytes.len(), "Metadata offset");
            let end = (offset + 4096).min(bytes.len());
            Ok(
                json!({"hash":metadata_hash(&bytes),"length":bytes.len(),"bytes":hex(&bytes[offset..end])}),
            )
        }
        Command::Register {
            operation,
            expected_generation,
            pair,
        } => {
            pair.validate(&doc.home, &doc.public)?;
            for entry in owner.repository.account_profile()?.relationships {
                let old: PairRecord = serde_json::from_slice(&entry.metadata)?;
                ensure!(old.label != pair.label, "Contact label already exists");
            }
            ensure!(
                !pair.approved && pair.home == doc.home.join("contacts").join(&pair.relationship),
                "New contact phase/location"
            );
            ensure!(
                pair.record.consent.is_none()
                    && pair.record.renewal.is_none()
                    && pair.record.connection.is_none(),
                "New contact has prior protocol state"
            );
            let relationship = relation(&pair)?;
            commit_pair(
                owner,
                &operation,
                Some(expected_generation),
                db::AccountOperation::Register {
                    relationship,
                    metadata: serde_json::to_vec(&pair)?,
                },
            )
        }
        Command::Save {
            operation,
            expected_hash,
            pair,
        } => {
            pair.validate(&doc.home, &doc.public)?;
            let old = loaded(owner, &pair.relationship, doc)?;
            ensure!(
                metadata_hash(&serde_json::to_vec(&old)?) == expected_hash,
                "Contact CAS conflict"
            );
            ensure!(
                pair.home == old.home
                    && pair.label == old.label
                    && pair.record.local_id == old.record.local_id
                    && pair.record.invitation == old.record.invitation
                    && pair.record.contexts == old.record.contexts
                    && pair.record.public == old.record.public
                    && pair.record.joined == old.record.joined
                    && pair.approved == old.approved
                    && old
                        .record
                        .peer
                        .as_ref()
                        .is_none_or(|p| pair.record.peer.as_ref() == Some(p)),
                "Immutable contact/approval binding"
            );
            let transition = if old.record.peer.is_none() && pair.record.peer.is_some() {
                db::RelationshipTransition::BindPeer(peer(&pair.record)?.context("New peer")?)
            } else {
                db::RelationshipTransition::Keep
            };
            update(owner, &old, &pair, &operation, transition)
        }
        Command::Approve {
            relationship,
            record_hash,
            expected_hash,
        } => {
            let old = selected_record(owner, &relationship, &record_hash, doc)?;
            ensure!(old.record.peer.is_some(), "No peer identity to approve");
            // Replay after a lost reply is limited to the exact complete
            // unapproved predecessor, including the sealed endpoint binding.
            let mut predecessor = old.clone();
            predecessor.approved = false;
            ensure!(
                metadata_hash(&serde_json::to_vec(&predecessor)?) == expected_hash,
                "Approval contact/network changed"
            );
            if old.approved {
                return Ok(json!({"already_approved":true}));
            }
            let mut next = old.clone();
            next.approved = true;
            update(
                owner,
                &old,
                &next,
                &hex(&shared_admin::random::<32>()?),
                db::RelationshipTransition::Keep,
            )
        }
        Command::BeginInstall {
            relationship,
            record_hash,
        } => {
            let pair = selected_record(owner, &relationship, &record_hash, doc)?;
            ensure!(
                pair.approved,
                "Explicit peer approval required before Root ceremony"
            );
            if owner
                .repository
                .account_profile()?
                .directory
                .relationships
                .iter()
                .any(|r| hex(&r.id) == relationship && r.active)
            {
                return Ok(json!({"already_active":true}));
            }
            update(
                owner,
                &pair,
                &pair,
                &hex(&shared_admin::random::<32>()?),
                db::RelationshipTransition::StartInstall,
            )
        }
        Command::Install {
            relationship,
            record_hash,
        } => {
            let pair = selected_record(owner, &relationship, &record_hash, doc)?;
            ensure!(pair.approved, "Peer approval required");
            let saved = pair
                .record
                .consent
                .as_ref()
                .and_then(|s| s.final_artifact.as_ref())
                .context("Canonical final consent reference")?;
            let path = pair.home.join("consent").join(&saved.name);
            kilogram_first_dialog::account::public_path(&doc.home, &doc.public, &path)?;
            // Reference names are validated by Record; paths cannot select keys/DB.
            let bytes = kilogram_first_dialog::model::read(
                &path,
                kilogram_first_dialog::artifact::FILE_CAP,
            )?;
            ensure!(
                metadata_hash(&bytes) == saved.digest,
                "Final consent changed"
            );
            let envelope = kilogram_first_dialog::consent_artifact::Envelope::decode(&bytes)?;
            ensure!(
                envelope.kind == kilogram_first_dialog::consent_artifact::Kind::Final
                    && envelope.contexts == pair.record.contexts
                    && envelope.invitation == pair.record.invitation,
                "Final contact binding"
            );
            let raws = envelope.payloads()?;
            let mut peers = None;
            for (i, raw) in raws.iter().enumerate() {
                let v = wire::decode(raw, 96 * 1024)?;
                let f = v.fields(6)?;
                ensure!(
                    f[0].uint()? == 2 && f[1].fixed::<32>()? == parse_id(&pair.record.contexts[i])?,
                    "Final context binding"
                );
                let p = [
                    wire::ParsedCredentialBundle::parse(f[2].bytes()?)?.verify_root()?,
                    wire::ParsedCredentialBundle::parse(f[3].bytes()?)?.verify_root()?,
                ];
                wire::verify_membership(f[1].fixed()?, &p, f[4].bytes()?)?;
                let consent = wire::ParsedConsent2::parse(f[5].bytes()?)?;
                consent.verify(&p)?;
                let (nb, end) = consent.interval();
                ensure!(
                    consent.origin() == &wire::Origin::Fresh && nb <= now()? && now()? < end,
                    "Final consent not current"
                );
                let refs = p.each_ref().map(|p| p.cert_ref());
                ensure!(
                    peers.as_ref().is_none_or(|old| old == &refs),
                    "Finals peer pair mismatch"
                );
                peers = Some(refs);
            }
            // Both complete signed finals checked BEFORE either closed install.
            for raw in &raws {
                admin::install(&mut owner.repository, raw)?;
            }
            let first = owner
                .repository
                .resolve_context(db::contacts::ContextRef {
                    relationship: parse_id(&relationship)?,
                    context: parse_id(&pair.record.contexts[0])?,
                })?
                .ordinal();
            owner.invalidate_context(first);
            owner.invalidate_context(first + 1);
            owner.catalogue_changes.send_replace(());
            Ok(json!({"installed":[true,true]}))
        }
        Command::Cancel {
            relationship,
            expected_hash,
            operation,
        } => {
            let pair = loaded(owner, &relationship, doc)?;
            ensure!(
                metadata_hash(&serde_json::to_vec(&pair)?) == expected_hash,
                "Cancel changed contact"
            );
            update(
                owner,
                &pair,
                &pair,
                &operation,
                db::RelationshipTransition::CancelPending,
            )
        }
        Command::ContextStatus { target } => {
            let c = resolve(owner, &target)?;
            status(owner, c)
        }
        Command::ContextStatuses { targets } => {
            ensure!((1..=4).contains(&targets.len()), "Context status batch cap");
            let mut rows = Vec::with_capacity(targets.len());
            for target in targets {
                let context = resolve(owner, &target)?;
                rows.push(status(owner, context)?);
            }
            Ok(json!(rows))
        }
        Command::ScopedSendCheck { target, captured_peer, request } => {
            let c = resolve(owner, &target)?;
            ensure!(db::scoped_context_index(c).is_some(), "Expected a scoped conversation");
            if let Some(request) = request {
                let request = group_request_id(&request)?;
                if owner.repository.request(c, request)?.is_some() {
                    return Ok(json!("request_known"));
                }
                if owner.repository.request(c ^ 1, request)?.is_some() {
                    return Ok(json!("context_conflict"));
                }
            }
            let captured_peer = parse_id(&captured_peer)?;
            let (snapshot, _) = owner.require(c, false)?;
            ensure!(
                !snapshot.scoped_advance_pending
                    && snapshot.profile.peer.as_ref().is_some_and(|peer| peer.certificate == captured_peer),
                "ScopedCapturedPeerChanged"
            );
            Ok(json!(true))
        }
        Command::Send {
            target,
            request,
            text,
            captured_peer,
        } => {
            let c = resolve(owner, &target)?;
            ensure!(
                db::scoped_context_index(c).is_some() == captured_peer.is_some(),
                "Scoped send needs the captured peer binding"
            );
            let bytes = kilogram_first_dialog::artifact::unhex(&request, 16)?;
            let id = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("Request ID"))?;
            let captured_peer = captured_peer.as_deref().map(parse_id).transpose()?;
            let receipt = owner.queue_with_binding(c, id, text, captured_peer)?;
            Ok(
                json!({"queue_sequence":receipt.queue_sequence,"event_id":receipt.event.map(|id|hex(&id)),"accepted":true,"target":target}),
            )
        }
        Command::Request { target, request } => {
            let c = resolve(owner, &target)?;
            let id = kilogram_first_dialog::artifact::unhex(&request, 16)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("Request ID"))?;
            let status = owner.repository.request_body(c, id)?;
            let delivery = owner.repository.request_delivery(c, id)?;
            Ok(match status {
                Some((s, _)) => {
                    json!({"accepted":true,"queue_sequence":s.queue_sequence,"event_id":s.event.map(|id|hex(&id)),"delivery":delivery})
                }
                None => json!({"accepted":false}),
            })
        }
        Command::DirectRevision { target, revision } => {
            let c = resolve(owner, &target)?;
            owner.queue_direct_revision(c, revision)
        }
        Command::DirectRevisionStatus { target, revision } => {
            let c = resolve(owner, &target)?;
            owner.direct_revision_status(c, &revision)
        }
        Command::DirectVersionHistory { target, event, offset, cursor } => {
            let c = resolve(owner, &target)?;
            owner.direct_version_history(c, parse_id(&event)?, offset, cursor.as_deref().map(parse_id).transpose()?)
        }
        Command::DirectRevisionTarget { target, event } => {
            let c = resolve(owner, &target)?;
            let snapshot = owner.snapshot(c)?;
            let Some(row) = owner.repository.history_point(c, parse_id(&event)?)? else { return Ok(Json::Null); };
            owner.direct_version_target(&snapshot, &row)
        }
        Command::ArchivedDirectGenerations { target } => {
            let generations = owner.repository.archived_direct_generations(reference(&target)?)?;
            Ok(json!({"target":target,"generations":generations}))
        }
        Command::ArchivedDirectFile { target, source, work } => {
            owner.archived_file_work(reference(&target)?, source, work)
        }
        Command::ArchivedDirectPage { target, generation, cursor } => {
            let cursor = cursor.as_deref().map(db::HistoryCursor::from_base64).transpose()?;
            let context = reference(&target)?;
            let page = owner.repository.archived_direct_page(context, generation, cursor.as_ref(), 2)?;
            let value = json!({"target":target,"generation":generation,"page":page});
            ensure!(serde_json::to_vec(&value)?.len() <= 46 * 1024, "Размер страницы прежней истории");
            Ok(value)
        }
        Command::History {
            target,
            cursor,
            limit,
            projected,
        } => {
            ensure!((1..=8).contains(&limit), "History page cap");
            let c = resolve(owner, &target)?;
            let cursor = cursor
                .map(|s| db::HistoryCursor::from_base64(&s))
                .transpose()?;
            let projected = projected && owner.repository.revisions_layout()?.upgrade.is_some();
            history_response(owner, c, &target, cursor.as_ref(), limit, projected)
        }
        Command::HistoryPoint { target, event } => {
            let c = resolve(owner, &target)?;
            let event = parse_id(&event)?;
            let Some(row) = owner.repository.history_point(c, event)? else { return Ok(Json::Null); };
            let revision = row.revision;
            let mut value = history_row_value(row);
            if revision {
                value["revision"] = json!(owner.repository.direct_revision_payload(c,event)?);
                value["dependency_unavailable"] = json!(owner.repository.revision_is_unavailable(db::revisions::Location::Contact(c),event)?);
            }
            Ok(value)
        }
        Command::HistoryPosition { target, completed } => {
            let c = resolve(owner, &target)?;
            let completed = completed
                .map(|s| db::HistoryCursor::from_base64(&s))
                .transpose()?;
            let position = owner.repository.history_position(c, completed.as_ref())?;
            Ok(
                json!({"context":hex(&position.context),"view":hex(&position.view),"frontiers":position.frontiers,"next":position.next,"cursor":position.cursor.to_base64()}),
            )
        }
        Command::HistoryFollow { target, completed, projected } => {
            let context = resolve(owner, &target)?;
            let completed = db::HistoryCursor::from_base64(&completed)?;
            let position = owner.repository.history_position(context, Some(&completed))?;
            if position.next == position.frontiers {
                return Ok(Json::Null);
            }
            let projected = projected && owner.repository.revisions_layout()?.upgrade.is_some();
            history_response(owner, context, &target, Some(&position.cursor), 8, projected)
        }
        Command::ExportLocator { target } => {
            let c = resolve(owner, &target)?;
            let (endpoint, address) = owner.endpoint.clone().context("LocatorUnavailable")?;
            ensure!(endpoint == instance, "Runtime locator instance");
            Ok(json!({"raw":hex(&owner.export_locator(c,instance,&address)?)}))
        }
        Command::ImportLocator { target, raw } => {
            let c = resolve(owner, &target)?;
            owner.import_locator(c, kilogram_first_dialog::artifact::unhex(&raw, 8192)?)?;
            Ok(json!({"imported":true}))
        }
        Command::ImportAuthority { raw } => {
            owner.import_authority(kilogram_first_dialog::artifact::unhex(&raw, 16 * 1024)?)?;
            Ok(json!({"imported":true}))
        }
        Command::ImportScopedAuthority { target, raw } => {
            owner.import_scoped_authority(reference(&target)?,
                kilogram_first_dialog::artifact::unhex(&raw, 1024)?)?;
            Ok(json!({"imported":true}))
        }
        Command::Continuity {
            relationship,
            record_hash,
            action,
            packet,
            slot,
            cursor,
            expected_current,
        } => {
            let pair = selected_record(owner, &relationship, &record_hash, doc)?;
            if matches!(action.as_str(), "sign" | "decline") {
                let pending = pair
                    .record
                    .renewal
                    .as_ref()
                    .and_then(|r| r.pending.as_ref())
                    .context("Canonical renewal decision")?;
                ensure!(
                    packet.as_ref().is_some_and(|p| p == &pending.packet)
                        && expected_current.as_ref() == Some(&pending.baseline)
                        && pending.approved == (action == "sign"),
                    "Canonical exact renewal approval/decline"
                );
            }
            let base = owner
                .repository
                .resolve_context(db::contacts::ContextRef {
                    relationship: parse_id(&relationship)?,
                    context: parse_id(&pair.record.contexts[0])?,
                })?
                .ordinal();
            if action == "install" {
                let approved = pair
                    .record
                    .renewal
                    .as_ref()
                    .and_then(|r| r.pending.as_ref());
                let active = pair.record.renewal.as_ref().and_then(|r| r.active.as_ref());
                ensure!(
                    packet.as_ref().is_some_and(|p| {
                        approved.is_some_and(|t| t.approved && t.packet == *p)
                            || active.is_some_and(|a| a == p)
                    }),
                    "Canonical complete renewal install"
                );
                let checked = super::super::continuity::execute_pair(
                    &mut owner.repository,
                    &owner.device,
                    [base, base + 1],
                    "validate-install",
                    packet.clone(),
                    slot,
                    cursor.as_deref(),
                    8,
                    expected_current.clone(),
                )?;
                let p = owner.repository.account_profile()?;
                let entry = p
                    .directory
                    .relationships
                    .iter()
                    .find(|r| hex(&r.id) == relationship)
                    .context("Renewal directory")?;
                if checked["references"] != checked["target"] || entry.renewing {
                    update(
                        owner,
                        &pair,
                        &pair,
                        &kilogram_first_dialog::artifact::id()?,
                        db::RelationshipTransition::BeginRenewal,
                    )?;
                    owner.invalidate_context(base);
                    owner.invalidate_context(base + 1);
                }
            }
            let result = super::super::continuity::execute_pair(
                &mut owner.repository,
                &owner.device,
                [base, base + 1],
                &action,
                packet,
                slot,
                cursor.as_deref(),
                8,
                expected_current,
            );
            if action == "install" {
                owner.invalidate_context(base);
                owner.invalidate_context(base + 1);
                if result.is_ok() {
                    let p = owner.repository.account_profile()?;
                    if p.directory
                        .relationships
                        .iter()
                        .any(|r| hex(&r.id) == relationship && r.renewing)
                    {
                        let consents = [
                            *blake3::hash(&owner.repository.snapshot(base)?.spec.consent)
                                .as_bytes(),
                            *blake3::hash(&owner.repository.snapshot(base + 1)?.spec.consent)
                                .as_bytes(),
                        ];
                        update(
                            owner,
                            &pair,
                            &pair,
                            &kilogram_first_dialog::artifact::id()?,
                            db::RelationshipTransition::FinishRenewal { consents },
                        )?;
                    }
                }
                if owner.repository.requires_reopen() {
                    owner.needs_reopen = true;
                }
                owner.catalogue_changes.send_replace(());
            }
            result
        }
    }
}

fn reading_open(owner: &mut owner::Owner2, target: db::reading::Target, binding: u64, point: db::reading::Point) -> Result<Json> {
    let cursor = owner.repository.reading_point(target, binding, point)?;
    match (target, point) {
        (db::reading::Target::Direct(reference), db::reading::Point::Direct(_)) => {
            let cursor = cursor.context("Reading position")?;
            let c = owner.repository.resolve_context(reference)?.ordinal();
            let target = ContextRef3 { relationship: hex(&reference.relationship), context: hex(&reference.context) };
            let mut page = history_response(owner, c, &target, Some(&cursor), 1, true)?;
            let completed = db::HistoryCursor::from_base64(page["cursor"].as_str().context("Reading page cursor")?)?;
            let follow = owner.repository.history_position(c, Some(&completed))?;
            page["at_end"] = json!(follow.next == follow.frontiers);
            Ok(page)
        }
        (db::reading::Target::Room(id), db::reading::Point::Room(position)) => owner.group_page_around(id, position),
        _ => anyhow::bail!("Reading position"),
    }
}

fn history_response(owner: &mut owner::Owner2, c: u8, target: &ContextRef3,
    cursor: Option<&db::HistoryCursor>, limit: usize, projected: bool) -> Result<Json> {
    let revisable = projected && owner.repository.revisions_required(db::revisions::Location::Contact(c), [0; 32])?;
    let snapshot = if projected { owner.snapshot(c).ok() } else { None };
    let mut limit = if projected { limit.min(4) } else { limit };
    loop {
        let page = owner.repository.history(c, cursor, limit)?;
        let mut rows = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for mut row in page.items {
            let update = projected && row.revision;
            if update {
                let Some(payload) = owner.repository.direct_revision_payload(c, row.id)? else { continue; };
                let Some(original) = owner.repository.history_point(c, payload.original.event)? else { continue; };
                row = original;
            }
            if !seen.insert(row.id) { continue; }
            let reading_point = (!update).then(|| page.reading_points.iter().find(|point| point.event == row.id)).flatten();
            let version = if revisable && row.attachment.is_none() {
                owner.direct_version_projection(c, row.id)?
            } else { Json::Null };
            let edit = snapshot.as_ref().map(|snapshot| owner.direct_version_target(snapshot, &row)).transpose()?;
            let digest = projected.then(||blake3::hash(row.text.as_bytes()).to_hex().to_string());
            let mut value = history_row_value(row);
            if !version.is_null() {
                if version["retracted"] == true || version["conflict"] == true {
                    if let Some(fields) = value.as_object_mut() { fields.remove("reply"); }
                }
                if limit == 1 && (version["text"].is_string() || version["retracted"] == true) { value["text"] = json!(""); }
                value["version"] = version;
            }
            if let Some(edit) = edit.filter(|edit| !edit.is_null()) { value["edit"] = edit; }
            if let Some(digest) = digest { value["original_digest"] = json!(digest); }
            if let Some(snapshot) = &snapshot { value["projection_generation"] = json!(snapshot.root_generation); }
            if update { value["projection_update"] = json!(true); }
            if let Some(point) = reading_point { value["reading_point"] = json!(db::reading::Point::Direct(*point)); }
            rows.push(value);
        }
        let response = json!({"items":rows,"cursor":page.cursor.to_base64(),"finished":page.finished,
            "has_more":!page.finished,"authenticated_local_history":true,"target":target});
        if !projected || serde_json::to_vec(&response)?.len() <= 46 * 1024 { return Ok(response); }
        ensure!(limit > 1, "Граница страницы редакций");
        limit /= 2;
    }
}

fn history_row_value(row: db::HistoryRow) -> Json {
    let mut value = json!({"event_id":hex(&row.id),"role":row.role,"ordinal":row.ordinal,"sequence":row.sequence,
        "request_id":hex(&row.request),"text":row.text});
    if let Some(file) = row.attachment {
        value["kind"] = json!("file");
        value["attachment"] = json!({"id":hex(&file.attachment),"name":file.name,"size":file.size});
    }
    if row.revision { value["kind"] = json!("revision"); }
    if row.reply.is_some() { value["reply"] = json!(true); }
    value
}

fn attachment_upgrade(header: &kilogram_first_dialog::account::AttachmentHeader) -> Result<db::AttachmentUpgrade> {
    Ok(db::AttachmentUpgrade {
        source_generation: header.source_generation,
        source_digest: parse_id(&header.source_digest)?,
        token: parse_id(&header.token)?,
    })
}

fn attachment_layout(repository: &mut db::RuntimeRepository) -> Result<Json> {
    let layout = repository.attachment_layout()?;
    Ok(json!({"generation":layout.generation,"digest":hex(&layout.digest),
        "upgrade":layout.upgrade.map(|upgrade|json!({"source_generation":upgrade.source_generation,
            "source_digest":hex(&upgrade.source_digest),"token":hex(&upgrade.token)}))}))
}
fn groups_upgrade(header: &kilogram_first_dialog::account::GroupHeader) -> Result<db::groups::GroupsUpgrade> {
    Ok(db::groups::GroupsUpgrade {
        source_generation: header.source_generation,
        source_digest: parse_id(&header.source_digest)?,
        token: parse_id(&header.token)?,
    })
}
fn group_request_id(request: &str) -> Result<kilogram_protocol::groups_v1::RequestId> {
    let bytes = kilogram_first_dialog::artifact::unhex(request, 16)?;
    let request = bytes.as_slice().try_into().map_err(|_| anyhow::anyhow!("Group request ID"))?;
    ensure!(request != [0; 16], "Group request ID");
    Ok(request)
}

fn groups_layout(repository: &mut db::RuntimeRepository) -> Result<Json> {
    let attachments = repository.attachment_layout()?;
    if attachments.upgrade.is_none() {
        return Ok(Json::Null);
    }
    group_layout_json(repository.groups_layout()?)
}

fn group_layout_json(layout: db::groups::Layout) -> Result<Json> {
    Ok(json!({"generation":layout.generation,"digest":hex(&layout.digest),
        "upgrade":layout.upgrade.map(|upgrade|json!({"source_generation":upgrade.source_generation,
            "source_digest":hex(&upgrade.source_digest),"token":hex(&upgrade.token)}))}))
}

/// Same lock/master/incarnation, one closed conversion. The caller has already
/// written the public v2 downgrade fence while holding the original Setup lock.
pub fn migrate(profile: &mut Profile) -> Result<()> {
    let migration: Migration = profile
        .header
        .migration
        .clone()
        .context("No migration operation")?;
    let info = profile.header.public.as_ref().context("Migration public")?;
    ensure!(
        metadata_hash(&kilogram_first_dialog::model::read(
            &profile.home.join("peer-network.sealed"),
            16 * 1024
        )?) == migration.network_hash,
        "Original network record changed"
    );
    let mut repo = db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&info.state_dir)?,
        db::ExpectedOwner {
            account: *info.account_id.as_bytes(),
            claim: parse_id(&info.claim)?,
        },
        db::Config::default(),
    )?;
    let bytes = serde_json::to_vec(&migration.pair)?;
    let mut relationship = relation(&migration.pair)?;
    relationship.active = migration.old.consent.as_ref().is_some_and(|s| {
        s.slots
            .iter()
            .all(|s| s.importing == kilogram_first_dialog::consent::Outcome::Accepted)
    });
    relationship.irreversible = migration.old.consent.is_some();
    if !repo.is_contacts() {
        ensure!(
            repo.generation() == migration.generation,
            "Migration old DB changed"
        );
        let p = repo.profile()?;
        ensure!(
            p.enrollment.device == *info.device_id.as_bytes()
                && p.contexts == relationship.contexts,
            "Migration source owner"
        );
        repo.account_commit(
            migration.generation,
            parse_id(&migration.operation)?,
            db::AccountOperation::ConvertRuntime6 {
                relationship: relationship.clone(),
                metadata: bytes.clone(),
            },
            &mut || Ok(()),
        )?;
    }
    let actual = repo.account_profile()?;
    ensure!(
        actual.directory.relationships == vec![relationship]
            && actual.relationships.len() == 1
            && actual.relationships[0].metadata == bytes
            && actual.account == *info.account_id.as_bytes()
            && actual.claim == parse_id(&info.claim)?
            && actual.enrollment.device == *info.device_id.as_bytes(),
        "Conversion actual readback conflict"
    );
    drop(repo);
    profile.finish_migration()
}
