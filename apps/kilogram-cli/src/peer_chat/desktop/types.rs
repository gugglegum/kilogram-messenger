use super::*;

#[derive(Clone)]
pub struct ChoiceRef {
    pub(super) scope: Arc<()>,
    pub(super) choice: decision::selection::Choice,
}
#[derive(Clone)]
pub struct ContactRef {
    pub(super) scope: Arc<()>,
    pub(super) relationship: String,
}
#[derive(Clone)]
pub struct CancelOffer {
    pub(super) scope: Arc<()>,
    pub(super) relationship: String,
    pub(super) metadata: String,
    pub(super) generation: u64,
}
impl CancelOffer {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}
#[derive(Clone)]
pub struct PresentedCancel {
    pub(super) offer: CancelOffer,
    pub(super) frame: u64,
}
impl PresentedCancel {
    pub fn generation(&self) -> u64 {
        self.offer.generation
    }
}
impl ChoiceRef {
    pub fn draft_binding(&self) -> kilogram_first_dialog::composer::ContextBinding {
        self.choice.binding.draft_binding()
    }
    pub fn generation(&self) -> u64 {
        self.choice.generation()
    }
    pub fn key(&self) -> String {
        artifact::hex(&self.choice.binding.context.context)
    }
    pub fn relationship_key(&self) -> String {
        artifact::hex(&self.choice.binding.context.relationship)
    }
    pub fn label(&self) -> &str {
        &self.choice.label
    }
}
#[derive(Clone)]
pub struct TargetOffer {
    pub(super) scope: Arc<()>,
    pub(super) target: Arc<decision::selection::Target>,
}
impl TargetOffer {
    pub fn key(&self) -> String {
        artifact::hex(&self.target.binding.context.context)
    }
    pub fn generation(&self) -> u64 {
        self.target.generation
    }
}
#[derive(Clone)]
pub struct PresentedTarget {
    pub(super) offer: TargetOffer,
    pub(super) frame: u64,
}
impl PresentedTarget {
    pub fn key(&self) -> String {
        self.offer.key()
    }
    pub fn generation(&self) -> u64 {
        self.offer.generation()
    }
}
#[derive(Clone)]
pub struct DecisionOffer {
    pub(super) scope: Arc<()>,
    pub(super) ticket: Arc<decision::Ticket>,
}
impl DecisionOffer {
    pub fn generation(&self) -> u64 {
        self.ticket.generation
    }
}
#[derive(Clone)]
pub struct PresentedDecision {
    pub(super) offer: DecisionOffer,
    pub(super) frame: u64,
}
impl PresentedDecision {
    pub fn generation(&self) -> u64 {
        self.offer.generation()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Decline,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Opening,
    Welcome,
    Creating,
    SavingRecovery,
    MigrationReview,
    Ready,
    Closing,
    Closed,
    Failed,
}
#[derive(Clone)]
pub struct ConversationView {
    pub waiting_revisions: u64,
    pub unavailable_revisions: u64,
    pub choice: ChoiceRef,
    pub scoped: bool,
    pub previous: bool,
    pub installed: bool,
    pub history_ready: bool,
    pub history_segment: u64,
    /// Local context initialization; independent of whether the peer is online.
    pub queue_ready: bool,
    pub has_history: bool,
    pub permission_current: bool,
    pub permission_expires: Option<u64>,
    pub permission_id: Option<String>,
    pub connected: bool,
    pub route: Option<String>,
    pub observed_at: Option<std::time::Instant>,
}
impl ConversationView {
    pub fn permission_is_current(&self) -> bool {
        self.permission_current
            && self.permission_expires.is_none_or(|expires| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .is_ok_and(|now| now.as_secs() < expires)
            })
    }
    pub fn route_label(&self) -> &'static str {
        if !self.permission_is_current() {
            return "Нет действующего разрешения";
        }
        if self
            .observed_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            return "Проверяю соединение";
        }
        if !self.connected {
            return "Соединяюсь с собеседником";
        }
        match self.route.as_deref() {
            Some("direct") => "Напрямую",
            Some("relay") => "Через ретранслятор",
            _ => "Связь установлена",
        }
    }
}
#[derive(Clone)]
pub struct ContactView {
    pub reference: ContactRef,
    pub cancel: Option<CancelOffer>,
    pub relationship: String,
    pub label: String,
    pub peer_account: Option<String>,
    pub active: bool,
    pub approved: bool,
    pub needs_decision: bool,
    pub setup: ContactSetup,
    pub conversations: Vec<ConversationView>,
}
/// Local presentation facts only, never consent or send authority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContactSetup {
    #[default]
    Unknown,
    Invitation,
    Approval,
    PeerReply,
    Exchange,
    LocalReady,
}
impl ContactSetup {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Invitation => "invitation",
            Self::Approval => "approval",
            Self::PeerReply => "peer_reply",
            Self::Exchange => "exchange",
            Self::LocalReady => "local_ready",
        }
    }
    pub(super) fn approved(self) -> bool {
        matches!(self, Self::PeerReply | Self::Exchange | Self::LocalReady)
    }
}
impl ContactView {
    /// Roster summary of initial setup or the primary conversation. An open
    /// chat must use conversation_label with its exact selected context.
    pub fn setup_label(&self, own_network_waiting: bool) -> &'static str {
        self.label_for(self.conversations.first(), own_network_waiting)
    }
    /// Presentation only; no permission, recipient or draft ACK is granted.
    pub fn conversation_label(
        &self,
        conversation: &ConversationView,
        own_network_waiting: bool,
    ) -> &'static str {
        self.label_for(Some(conversation), own_network_waiting)
    }
    fn label_for(
        &self,
        conversation: Option<&ConversationView>,
        own_network_waiting: bool,
    ) -> &'static str {
        match self.setup {
            ContactSetup::Unknown => return "Проверяю подготовку переписки…",
            ContactSetup::Invitation => {
                return "Приглашение готово. Отправьте одну ссылку собеседнику.";
            }
            ContactSetup::Approval => return "Нужно ваше решение. Сверьте аккаунт собеседника.",
            _ => {}
        }
        if let Some(conversation) = conversation.filter(|c| c.installed) {
            if conversation
                .observed_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
            {
                return "Проверяю готовность переписки…";
            }
            if !conversation.permission_is_current() {
                let expired = conversation.permission_expires.is_some_and(|expires| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .is_ok_and(|now| now.as_secs() >= expires)
                });
                return if expired {
                    "Разрешение истекло. История доступна локально."
                } else {
                    "Разрешение сейчас недоступно. История доступна локально."
                };
            }
            if own_network_waiting {
                return "Подготавливаю связь этого устройства. История доступна локально.";
            }
            if conversation.queue_ready {
                if !conversation.connected {
                    return "Можно отправлять в очередь. Связь с собеседником пока не установлена.";
                }
                return match conversation.route.as_deref() {
                    Some("direct") => "Можно писать · Напрямую",
                    Some("relay") => "Можно писать · Через ретранслятор",
                    _ => "Можно писать. Защищённая связь установлена.",
                };
            }
            return "Подготавливаю локальную переписку; текст остаётся в черновике.";
        }
        match self.setup {
            ContactSetup::PeerReply => "Вы разрешили переписку. Жду ответ собеседника.",
            ContactSetup::Exchange => "Разрешения получены. Завершаю защищённый обмен.",
            _ => "Подготавливаю локальную переписку; текст остаётся в черновике.",
        }
    }
}
#[derive(Clone)]
pub struct DecisionView {
    pub offer: DecisionOffer,
    pub text: String,
    pub renewal: bool,
    pub kind: DecisionKind,
    pub not_before: Option<u64>,
    pub expires: Option<u64>,
    /// UI association only. The full immutable ticket still authorizes input.
    pub relationship: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    Peer,
    Renewal,
    Recovery,
    Migration,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendState {
    Checking,
    Queued,
    Materialized,
    Delivered,
    RetryAvailable,
    Refused,
    NotFound,
    Unconfirmed,
    Blocked,
}
impl SendState {
    pub fn is_saved(&self) -> bool {
        matches!(self, Self::Queued | Self::Materialized | Self::Delivered)
    }
    pub(super) fn retains_evidence_over(&self, newer_sample: &Self) -> bool {
        matches!(
            (self, newer_sample),
            (Self::Delivered, Self::Queued | Self::Materialized)
                | (Self::Materialized, Self::Queued)
        ) || self.is_saved()
            && matches!(
                newer_sample,
                Self::Checking | Self::Unconfirmed | Self::NotFound
            )
    }
    /// Only request-specific evidence can release an uncertain original send.
    pub fn blocks_new_message(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Unconfirmed
                | Self::RetryAvailable
                | Self::NotFound
                | Self::Blocked
        )
    }
}
#[derive(Clone)]
pub struct PendingSend {
    pub reference: SendRef,
    pub text: Zeroizing<String>,
    pub state: SendState,
    pub event_id: Option<String>,
    pub draft_clear_pending: bool,
}
#[derive(Clone)]
pub struct SendRef {
    pub(super) scope: Arc<()>,
    pub(super) target: Arc<decision::selection::Target>,
    pub(super) request: [u8; 16],
    pub(super) action: u64,
    pub(super) original_text: Arc<Zeroizing<String>>,
    pub draft_revision: u64,
    pub(super) capture: Option<kilogram_first_dialog::composer::Capture>,
}
impl SendRef {
    pub fn same_request(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.scope, &other.scope)
            && self.target.binding == other.target.binding
            && self.request == other.request
    }
    pub fn request_id(&self) -> String {
        artifact::hex(&self.request)
    }
    pub fn context_key(&self) -> String {
        artifact::hex(&self.target.binding.context.context)
    }
    pub fn action_id(&self) -> u64 {
        self.action
    }
    pub fn original_text(&self) -> &str {
        self.original_text.as_str()
    }
    pub fn draft_capture(&self) -> Option<&kilogram_first_dialog::composer::Capture> {
        self.capture.as_ref()
    }
    pub fn confirms_draft_clear(
        &self,
        clear: &kilogram_first_dialog::composer::ClearReceipt,
    ) -> bool {
        self.request == clear.request
            && self
                .capture
                .as_ref()
                .is_some_and(|c| c.stamp == clear.stamp)
    }
}
#[derive(Clone)]
pub struct SendUpdate {
    pub reference: SendRef,
    pub state: SendState,
    pub protected: Option<bool>,
    pub event_id: Option<String>,
    pub draft_clear_pending: bool,
}
/// One presenter's CURRENT attempt, independent of stored predecessor snapshots
/// and short-lived inquiry actions. A presenter keeps at most one per context.
#[derive(Clone)]
pub struct SendPresentation {
    reference: SendRef,
    state: SendState,
    clear_pending: bool,
}
impl SendPresentation {
    pub fn new(reference: SendRef, state: SendState) -> Self {
        Self {
            reference,
            state,
            clear_pending: false,
        }
    }
    pub fn reference(&self) -> &SendRef {
        &self.reference
    }
    pub fn state(&self) -> &SendState {
        &self.state
    }
    pub fn blocks_new_message(&self) -> bool {
        self.clear_pending || self.state.blocks_new_message()
    }
    pub fn draft_clear_pending(&self) -> bool {
        self.clear_pending
    }
    /// Returns only the matching draft revision eligible for a durable ACK.
    /// Rejected predecessor updates never change either the slot or the draft.
    pub fn observe(&mut self, update: &SendUpdate) -> Option<u64> {
        if !self.reference.same_request(&update.reference) {
            return None;
        }
        if self.state.retains_evidence_over(&update.state) {
            // A pending projection can still describe this request as
            // materialized when the receipt already confirms delivery.
            return None;
        }
        self.state = update.state.clone();
        self.clear_pending = update.draft_clear_pending;
        // A protected preparation is not runtime queue admission. Keep the
        // draft until this exact request has queue/history evidence.
        (update.state.is_saved() && !update.draft_clear_pending)
            .then_some(self.reference.draft_revision)
    }
}
#[derive(Clone)]
pub struct ActionReceipt {
    pub(super) scope: Arc<()>,
    pub id: u64,
    pub completed: bool,
    pub problem: Option<String>,
    pub send: Option<SendUpdate>,
}
#[derive(Clone)]
pub struct HistoryRow {
    pub event_id: String,
    pub request_id: String,
    pub role: u64,
    pub ordinal: u64,
    pub text: Zeroizing<String>,
    pub incoming: bool,
    pub attachment: Option<HistoryAttachment>,
    pub version: Option<MessageVersion>,
    pub edit: Option<kilogram_first_dialog::composer::EditTarget>,
    pub projection_generation: u64,
    pub projection_update: bool,
    pub original_digest: Option<String>,
    pub reading_point: Option<kilogram_state::indexed_dialog::reading::Point>,
    pub reply: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct MessageVersion {
    pub event: String,
    pub version: u8,
    pub text: Option<String>,
    pub retracted: bool,
    #[serde(default)]
    pub conflict: bool,
    #[serde(default)]
    pub history_disposition: kilogram_state::indexed_dialog::revisions::HistoryDisposition,
    pub delivery: Option<RevisionDelivery>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct RevisionDelivery {
    pub stored: u8,
    pub recipients: u8,
    pub ended: u8,
}

#[derive(Clone)]
pub struct HistoryAttachment {
    pub id: String,
    pub name: String,
    pub size: u64,
}
#[derive(Clone)]
pub struct PageRef {
    pub(super) scope: Arc<()>,
    pub(super) context: String,
    pub(super) cursor: String,
}
#[derive(Clone)]
pub struct HistoryBatch {
    pub id: u64,
    pub context: String,
    pub rows: Vec<HistoryRow>,
    pub continuation: Option<PageRef>,
    pub background: bool,
    pub problem: Option<String>,
    pub(super) scope: Arc<()>,
    pub(super) fingerprint: String,
}
#[derive(Clone)]
pub struct CloseReport {
    pub owner_started: bool,
    pub primary: Option<String>,
    pub cleanup: Option<String>,
    pub graceful: bool,
    pub forced: bool,
    pub reaped: bool,
    pub eof: bool,
    pub empty_owned_job: bool,
    pub worker_joined: bool,
    pub lease_released: bool,
    pub helper_cleanup_confirmed: bool,
}
impl CloseReport {
    pub fn clean(&self) -> bool {
        self.primary.is_none()
            && self.cleanup.is_none()
            && !self.forced
            && (!self.owner_started
                || self.graceful && self.reaped && self.eof && self.helper_cleanup_confirmed)
            && self.empty_owned_job
            && self.worker_joined
            && self.lease_released
    }
}
#[derive(Clone)]
pub struct AccountView {
    pub revision: u64,
    pub lifecycle: Lifecycle,
    pub recovery_pending: bool,
    pub account: Option<String>,
    pub device: Option<String>,
    pub owner: Option<OwnerView>,
    pub notice: String,
    pub network_waiting: bool,
    pub network_issue: Option<String>,
    pub control_network_ready: bool,
    pub problem: Option<String>,
    pub contacts: Vec<ContactView>,
    pub recovered_catalogue: Option<crate::recovery_view::RecoveryPreview>,
    pub scoped_available: bool,
    pub scoped_upgrades: Vec<ScopedUpgradeView>,
    pub scoped_invites: Vec<ScopedInviteView>,
    pub scoped_link: Option<ScopedLink>,
    pub scoped_advance: Option<ScopedAdvanceView>,
    pub scoped_problem: Option<String>,
    pub scoped_recovery: Option<ScopedRecoveryStatus>,
    pub recovery_discovery: Option<RecoveryDiscoveryView>,
    pub scoped_disclosure: Option<ScopedDisclosureView>,
    /// A pending contact can be focused without granting any text recipient.
    pub focused_contact: Option<String>,
    pub selected: Option<TargetOffer>,
    pub decision: Option<DecisionView>,
    pub invitation: Option<Zeroizing<String>>,
    pub invitation_for: Option<String>,
    pub invitation_label: Option<String>,
    pub receipts: Vec<ActionReceipt>,
    pub pending: Vec<PendingSend>,
    pub history: Vec<HistoryBatch>,
    pub close: Option<CloseReport>,
    pub composers: Option<kilogram_first_dialog::composer::Snapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedUpgradeView {
    pub card: String,
    pub offer: String,
    pub displayed: Option<String>,
    pub own: Option<String>,
    pub peer: Option<String>,
    pub peer_name: Option<String>,
    pub old_own: String,
    pub old_peer: String,
    pub expires: u64,
    pub waiting: bool,
    pub reply_needed: bool,
    pub expired: bool,
    pub may_decline: bool,
    pub may_seal: bool,
}

pub enum ScopedUpgradeAction {
    Start { name: String },
    Reply { shown: String, name: String },
    Confirm { shown: String },
    Seal { shown: String },
    Decline { shown: String },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedInviteView {
    pub card: String,
    pub label: String,
    pub issuing: bool,
    pub expires: u64,
    pub expired: bool,
    pub can_copy: bool,
    pub peer_ready: bool,
    pub peer_name: Option<String>,
    pub peer: Option<String>,
    pub own: Option<String>,
    pub intent: Option<String>,
    pub offered: String,
    pub waiting: bool,
}

#[derive(Clone)]
pub struct ScopedLink {
    pub card: String,
    pub offer: String,
    pub text: Zeroizing<String>,
}

pub enum ScopedInviteAction {
    Start { alias: String, displayed_name: String, invitation: Option<Zeroizing<String>> },
    Confirm { card: String, shown: String, displayed_name: String },
}

#[derive(Clone, Serialize)]
pub struct ScopedAdvanceView {
    pub relationship: String,
    pub context: String,
    pub confirmation: Option<String>,
    pub former: Option<String>,
    pub successor: Option<String>,
    pub status: &'static str,
    pub can_start: bool,
    pub renew_permission: bool,
    #[serde(skip)]
    pub link: Option<Zeroizing<String>>,
}

pub enum ScopedAdvanceAction {
    Start { invitation: Option<Zeroizing<String>> },
    RenewPermission,
    Confirm { shown: String },
}

#[derive(Clone)]
pub struct ScopedDisclosureChoice {
    pub label: String,
    pub id: String,
    pub(super) scope: Arc<()>,
    pub(in crate::peer_chat) selector: crate::ordered_dialog::runtime2::scoped_disclosure::Selector,
}

pub enum ScopedDisclosureAction {
    Refresh,
    Preview([ScopedDisclosureChoice; 2]),
    Send {
        choices: [ScopedDisclosureChoice; 2],
        capture: kilogram_protocol::ordered_dialog_v2::ScopedLinkIntent,
    },
    Confirm(String),
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct ScopedDisclosureView {
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub generation: u64,
    pub sent: Option<ScopedDisclosureEntry>,
    pub received: Option<ScopedDisclosureEntry>,
    #[serde(default)]
    pub preview: Option<kilogram_protocol::ordered_dialog_v2::ScopedLinkIntent>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ScopedDisclosureEntry {
    pub id: String,
    pub identities: [kilogram_protocol::ordered_dialog_v2::ScopedLinkPin; 2],
    pub sender: kilogram_protocol::ordered_dialog_v2::ScopedLinkPin,
    pub recipient: kilogram_protocol::ordered_dialog_v2::ScopedLinkPin,
    pub expired: bool,
    pub confirmed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryDiscoveryView {
    pub generation: u64,
    pub enabled: bool,
    #[serde(default)]
    pub unavailable: bool,
    #[serde(default)]
    pub contacts: Vec<RecoveryDiscoveryContact>,
    #[serde(default)]
    pub preparations: Vec<kilogram_runtime_ipc::account3::RecoveryPreparationView>,
    #[serde(default)]
    pub rooms: Vec<RoomPreparationView>,
    #[serde(default)]
    pub room_replacements: Vec<RoomReplacementView>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryDiscoveryContact {
    pub card: String,
    pub slot: u8,
    pub scope: kilogram_state::indexed_dialog::RecoveryScope,
    pub allowed: bool,
    #[serde(default)]
    pub may_propose: bool,
    #[serde(default)]
    pub proposal_pending: bool,
    #[serde(default)]
    pub peer_proven: bool,
    #[serde(default)]
    pub propose_review: Option<String>,
    #[serde(default)]
    pub final_review: Option<String>,
    #[serde(default)]
    pub renewing_final: bool,
    #[serde(default)]
    pub refusal: Option<String>,
    #[serde(default)]
    pub refusal_state: Option<String>,
    #[serde(default)]
    pub reviewed: bool,
    #[serde(default)]
    pub directions_ready: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedRecoveryStatus {
    pub state: String,
    pub revision: Option<u64>,
    pub problem: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Clone)]
pub struct DraftRef {
    pub(super) scope: Arc<()>,
    pub(super) binding: Option<kilogram_first_dialog::composer::ContextBinding>,
    pub(super) stamp: kilogram_first_dialog::composer::Stamp,
}
impl DraftRef {
    pub fn matches_choice(&self, choice: &ChoiceRef) -> bool {
        Arc::ptr_eq(&self.scope, &choice.scope)
            && self.binding.as_ref() == Some(&choice.choice.binding.draft_binding())
    }
    pub fn key(&self) -> &str {
        self.binding
            .as_ref()
            .map_or(kilogram_first_dialog::composer::UNBOUND, |b| {
                b.context.as_str()
            })
    }
    pub fn stamp(&self, revision: u64) -> kilogram_first_dialog::composer::Stamp {
        kilogram_first_dialog::composer::Stamp {
            revision,
            ..self.stamp
        }
    }
}
pub struct DraftWrite {
    pub reference: DraftRef,
    pub revision: u64,
    pub text: Zeroizing<String>,
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
}
#[derive(Clone)]
pub struct OwnerView {
    pub pid: u32,
    pub instance: String,
    pub incarnation: String,
}
// Intentionally neither Debug nor Clone: one consumer owns this secret.
pub struct RecoveryWords(pub(super) Zeroizing<String>);
impl RecoveryWords {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

pub struct OpenOptions {
    pub home: PathBuf,
    pub helper_directory: PathBuf,
    pub relay: Option<String>,
    /// Only permits the existing loopback availability fixtures, after the
    /// worker independently verifies the repository's disposable GUI case.
    #[cfg(debug_assertions)]
    pub qualification: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPreparationView {
    pub room: String,
    pub title: String,
    pub head: kilogram_protocol::groups_v1::Head,
    pub creator: bool,
    pub holders: Vec<RoomHolderChoice>,
    pub channel: bool,
    pub policy: Option<RoomPolicyView>,
    pub listener: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy: Option<LegacyRoomPreparationView>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LegacyRoomPreparationAction {
    SelectHolder { seat: usize, displayed: String },
    SelectLocalSeat { displayed: String },
    ConfirmPlan { displayed: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LegacyRoomPreparationState {
    ChooseHolder,
    Invitation,
    WaitingForPlan,
    PlanReady,
    AwaitingParticipants,
    Applying,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyRoomPreparationView {
    pub state: LegacyRoomPreparationState,
    pub actions: Vec<LegacyRoomPreparationAction>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoomHolderChoice {
    pub leaf: String,
    pub position: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPolicyView {
    pub displayed: Option<String>,
    pub holder_position: usize,
    pub allow_cut: bool,
    pub approved: bool,
    pub ready: bool,
    pub scope: Option<kilogram_state::indexed_dialog::RecoveryScope>,
    pub allowed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "choice", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RoomPreparationAction {
    Listen { head: kilogram_protocol::groups_v1::Head, previous: Option<String>, allowed: bool },
    Prepare { head: kilogram_protocol::groups_v1::Head, holder: String, allow_cut: bool },
    Approve { displayed: String },
    Legacy { head: kilogram_protocol::groups_v1::Head, generation: u64, selected: LegacyRoomPreparationAction },
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoomReplacementView {
    pub scope: kilogram_state::indexed_dialog::RecoveryScope,
    pub title: String,
    pub allowed: bool,
    pub show_permission: bool,
    pub choice: Option<RoomReplacementChoice>,
    pub changed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "choice", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RoomReplacementChoice {
    ReserveCreator { displayed: String },
    ReserveMember { displayed: String },
    StageMemberIssuer { displayed: String, place: usize },
    RenewMemberIssuer { displayed: String, place: usize },
    ConfirmReturnedMember { displayed: String },
    StageHolder { displayed: String },
    ApproveCreator { displayed: String },
    RenewHolder { displayed: String },
    RenewCreator { displayed: String },
    RequestCut { displayed: String, saved_through: Option<u32> },
    ApproveCut { displayed: String, saved_through: Option<u32>, reader_position: usize },
    ResumeReaderRequest { displayed: String, saved_through: Option<u32> },
    ResumeHolderOffer { displayed: String, saved_through: Option<u32> },
    ResumePublisherStage { displayed: String, saved_through: Option<u32> },
    ResumePublisherRenew { displayed: String, saved_through: Option<u32> },
    ResumeHolderConfirm { displayed: String, saved_through: Option<u32> },
    ResumeReaderConfirm { displayed: String, saved_through: Option<u32> },
}
