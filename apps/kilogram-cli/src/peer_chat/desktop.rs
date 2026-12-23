//! In-process typed presenter port. No account keys, writer or lease is exposed.
use super::*;
use super::decision::selection::MAX_DISPLAY_CHOICES;
use std::collections::BTreeMap;
use std::sync::Condvar;
use std::thread::JoinHandle;

#[path = "desktop/types.rs"]
mod types;
pub use types::*;
#[path = "desktop/session.rs"]
mod session;
#[cfg(debug_assertions)]
pub(crate) use session::qualification_home;
pub use session::AppHandle;
#[path = "desktop/archive.rs"]
mod archive;
pub(in crate::peer_chat) use archive::ArchiveRead;
pub use archive::{ArchiveContent, ArchiveFileAction, ArchiveFileReply, ArchiveResult, ArchivedFile, ArchivedLocalCopy, ArchivedOriginal, ArchivedPage, SavedFileRef};
#[cfg(test)]
pub(crate) use session::{assert_delayed_files_replies, assert_delayed_reply_response, assert_delayed_search_replies};
#[path = "desktop/drafts.rs"]
mod drafts;
#[path = "desktop/files.rs"]
mod files;
pub use files::{FileCard, FileStatus};
#[path = "desktop/image_preview.rs"]
mod image_preview;
pub use image_preview::ImageAccess;
#[path = "desktop/forwarding.rs"]
mod forwarding;
pub use forwarding::{ForwardAction, ForwardContent, ForwardResult, ForwardState, ForwardStatus};
pub(super) use files::FileIntent;
#[path = "desktop/groups.rs"]
mod groups;
pub use groups::{GroupAction, GroupCard, GroupDelivery, GroupExport, GroupFile, GroupFileAction, GroupIdentity, GroupImport, GroupInvitation, GroupMember, GroupPage, GroupPhase, GroupRoute, GroupRow, GroupsView, PresentedGroup};
pub(super) use groups::{GroupCommand, GroupEdit};
#[path = "desktop/revisions.rs"]
mod revisions;
pub use revisions::{RevisionAction, RevisionSelection, VersionPage};
pub(super) use revisions::RevisionCommand;
#[path = "desktop/reading.rs"]
mod reading;
#[path = "desktop/reactions.rs"]
mod reactions;
#[path = "desktop/replies.rs"]
mod replies;
pub use replies::{ReplyAction, ReplyCard, ReplyResult, ReplyTargetRow};
pub use reactions::ReactionView;
#[cfg(test)]
pub(crate) use reactions::assert_delayed_reaction_summary;
pub(in crate::peer_chat) use reactions::{ReactionKey, ReactionWork};
#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
pub use replies::ReplyTestPort;
#[cfg(all(debug_assertions, feature = "verification-scoped-fixture"))]
pub use reactions::ReactionTestPort;
pub use reading::{ReadingPage, ReadingRoomProjection, ReadingSelection, ReadingView};
pub(super) use reading::ReadingWork;
#[path = "desktop/search.rs"]
mod search;
pub use search::{SearchPreview, SearchProgress, SearchView};
pub(super) use search::{SearchJob, SearchReply};
#[path = "desktop/conversation_files.rs"]
mod conversation_files;
#[path = "desktop/notifications.rs"]
pub(crate) mod notifications;
pub use conversation_files::ConversationFilesView;
pub use crate::ordered_dialog::runtime2::conversation_files as conversation_file_types;
pub(in crate::peer_chat) use conversation_files::{Job as ConversationFilesJob, Reply as ConversationFilesReply};

pub(in crate::peer_chat) struct Port {
    pub scope: Arc<()>,
    state: Mutex<State>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    create: (Mutex<bool>, Condvar),
    confirmation: Mutex<Option<decision::Input>>,
    pub confirming: AtomicBool,
    secret: Mutex<Option<RecoveryWords>>,
    reads: Mutex<Option<mpsc::SyncSender<Read>>>,
    archive: Mutex<archive::ArchivePort>,
    composers: Mutex<Option<kilogram_first_dialog::composer::Handle>>,
    abandon_unsaved_drafts: AtomicBool,
    files: Mutex<files::FilePort>,
    image_client: Mutex<Option<kilogram_runtime_ipc::account3::Client3>>,
    forwarding: Mutex<forwarding::ForwardPort>,
    groups: Mutex<groups::GroupPort>,
    revisions: Mutex<revisions::RevisionPort>,
    reading: Mutex<reading::ReadingPort>,
    replies: Mutex<replies::ReplyPort>,
    reactions: Mutex<reactions::ReactionPort>,
    search: Mutex<search::SearchPort>,
    conversation_files: Mutex<conversation_files::FilesPort>,
    notifications: Mutex<notifications::NotificationPort>,
}
struct State {
    view: AccountView,
    next: u64,
    presented_frame: u64,
    queries: BTreeMap<String, u64>,
    applied: BTreeMap<String, String>,
    send_refs: BTreeMap<u64, SendAction>,
    // At most one entry per physical context. Receipt ACK must not forget an
    // ambiguous business request, nor may an older projection replace it.
    sends: BTreeMap<String, SendUpdate>,
    samples: BTreeMap<String, std::time::Instant>,
    preferred_contact: Option<String>,
    preferred_context: Option<String>,
    explicit_unbound: bool,
    invitation_contact: Option<String>,
}
struct SendAction {
    reference: SendRef,
    new_message: bool,
}
impl State {
    fn observe_send(&mut self, update: SendUpdate, adopt: bool) {
        let key = update.reference.context_key();
        if self.sends.get(&key).is_some_and(|s| {
            s.reference.same_request(&update.reference)
                && s.state.retains_evidence_over(&update.state)
        }) {
            return;
        }
        if self
            .sends
            .get(&key)
            .is_some_and(|s| s.reference.same_request(&update.reference))
            || adopt && !self.sends.contains_key(&key) && self.sends.len() < MAX_DISPLAY_CHOICES
        {
            self.sends.insert(key, update);
        }
    }
}
impl Port {
    pub(in crate::peer_chat) fn abandons_unsaved_drafts(&self) -> bool {
        self.abandon_unsaved_drafts.load(Ordering::Acquire)
    }
    pub(in crate::peer_chat) fn explicit_unbound(&self) -> bool {
        self.state.lock().map_or(true, |s| s.explicit_unbound)
    }
    #[cfg(test)]
    pub(in crate::peer_chat) fn fixture() -> Self {
        Self::new(Arc::new(|| {}))
    }
    #[cfg(test)]
    pub(in crate::peer_chat) fn fixture_admit(
        &self,
        ingress: &decision::Ingress,
        input: decision::Input,
        revision: u64,
    ) -> Result<SendRef> {
        let id = self.admit(ingress, input, Some((revision, None)), false)?;
        Ok(self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Test port"))?
            .send_refs[&id]
            .reference
            .clone())
    }
    #[cfg(test)]
    pub(in crate::peer_chat) fn fixture_view(&self) -> AccountView {
        self.state.lock().unwrap().view.clone()
    }
    fn new(repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            scope: Arc::new(()),
            files: Mutex::new(files::FilePort::default()),
            image_client: Mutex::new(None),
            forwarding: Mutex::new(forwarding::ForwardPort::default()),
            groups: Mutex::new(groups::GroupPort::default()),
            revisions: Mutex::new(revisions::RevisionPort::default()),
            reading: Mutex::new(reading::ReadingPort::default()),
            replies: Mutex::new(replies::ReplyPort::default()),
            reactions: Mutex::new(reactions::ReactionPort::default()),
            search: Mutex::new(search::SearchPort::default()),
            conversation_files: Mutex::new(conversation_files::FilesPort::default()),
            notifications: Mutex::new(notifications::NotificationPort::default()),
            archive: Mutex::new(archive::ArchivePort::default()),
            state: Mutex::new(State {
                next: 0,
                presented_frame: 0,
                queries: BTreeMap::new(),
                applied: BTreeMap::new(),
                send_refs: BTreeMap::new(),
                sends: BTreeMap::new(),
                samples: BTreeMap::new(),
                preferred_contact: None,
                preferred_context: None,
                explicit_unbound: false,
                invitation_contact: None,
                view: AccountView {
                    revision: 0,
                    lifecycle: Lifecycle::Opening,
                    recovery_pending: false,
                    account: None,
                    device: None,
                    owner: None,
                    notice: "Открываю аккаунт…".into(),
                    network_waiting: false,
                    network_issue: None,
                    control_network_ready: false,
                    problem: None,
                    contacts: Vec::new(),
                    recovered_catalogue: None,
                    recovery_discovery: None,
                    scoped_available: false,
                    scoped_upgrades: Vec::new(),
                    scoped_invites: Vec::new(),
                    scoped_link: None,
                    scoped_advance: None,
                    scoped_problem: None,
                    scoped_recovery: None,
                    scoped_disclosure: None,
                    focused_contact: None,
                    selected: None,
                    decision: None,
                    invitation: None,
                    invitation_for: None,
                    invitation_label: None,
                    receipts: Vec::new(),
                    pending: Vec::new(),
                    history: Vec::new(),
                    close: None,
                    composers: None,
                },
            }),
            repaint,
            create: (Mutex::new(false), Condvar::new()),
            confirmation: Mutex::new(None),
            confirming: AtomicBool::new(false),
            secret: Mutex::new(None),
            reads: Mutex::new(None),
            composers: Mutex::new(None),
            abandon_unsaved_drafts: AtomicBool::new(false),
        }
    }
    fn update(&self, apply: impl FnOnce(&mut State)) {
        if let Ok(mut state) = self.state.lock() {
            apply(&mut state);
            if let Some(next) = state.view.revision.checked_add(1) {
                state.view.revision = next;
            } else {
                state.view.lifecycle = Lifecycle::Failed;
                state.view.problem = Some("Счётчик представления исчерпан".into());
            }
        }
        (self.repaint)();
    }
    fn allocate(state: &mut State) -> Result<u64> {
        state.next = state
            .next
            .checked_add(1)
            .context("Action generation exhausted")?;
        Ok(state.next)
    }
    fn try_update(&self, apply: impl FnOnce(&mut State)) -> Result<()> {
        ensure!(self.try_update_view(apply)?, "Представление занято");
        Ok(())
    }
    fn try_update_view(&self, apply: impl FnOnce(&mut State)) -> Result<bool> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
            Err(std::sync::TryLockError::Poisoned(_)) => bail!("Представление недоступно"),
        };
        let revision = state
            .view
            .revision
            .checked_add(1)
            .context("View generation exhausted")?;
        apply(&mut state);
        state.view.revision = revision;
        drop(state);
        (self.repaint)();
        Ok(true)
    }
    fn lock_send_presentation(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        // A click can coincide with a brief background projection update.
        // Wait within one frame's budget, before admitting any request.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(4);
        loop {
            match self.state.try_lock() {
                Ok(state) => return Ok(state),
                Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::yield_now();
                }
                Err(std::sync::TryLockError::WouldBlock) => bail!("Представление занято; отправка не принята"),
                Err(std::sync::TryLockError::Poisoned(_)) => bail!("Представление недоступно"),
            }
        }
    }

    fn admit(
        &self,
        ingress: &decision::Ingress,
        mut input: decision::Input,
        draft_revision: Option<(u64, Option<kilogram_first_dialog::composer::Capture>)>,
        confirmation: bool,
    ) -> Result<u64> {
        let new_message = matches!(input.intent, decision::Intent::Message { .. });
        let mut state = if new_message {
            self.lock_send_presentation()?
        } else {
            self.state.try_lock().map_err(|_| anyhow::anyhow!("Представление занято; действие не принято"))?
        };
        ensure!(
            state.view.receipts.len() < 16,
            "Очередь действий занята; текст сохранён в черновике"
        );
        let id = Self::allocate(&mut state)?;
        let revision = state
            .view
            .revision
            .checked_add(1)
            .context("View generation exhausted")?;
        if let Some((draft_revision, capture)) = draft_revision {
            let request = match &input.intent {
                decision::Intent::Message { request }
                | decision::Intent::Request { request, .. } => *request,
                _ => bail!("No original send"),
            };
            let reference = SendRef {
                scope: self.scope.clone(),
                target: input.target.clone().context("No captured conversation")?,
                request,
                action: id,
                draft_revision,
                capture,
                original_text: Arc::new(Zeroizing::new(input.text.clone())),
            };
            if new_message {
                let key = reference.context_key();
                ensure!(!self.files.lock().map_err(|_| anyhow::anyhow!("File actions unavailable"))?.blocks_send(&key),
                    "Сначала проверьте отправку файла; текст остался в черновике");
                ensure!(
                    state
                        .view
                        .contacts
                        .iter()
                        .flat_map(|c| &c.conversations)
                        .any(|c| c.choice.choice.binding == reference.target.binding
                            && c.installed
                            && c.queue_ready
                            && c.permission_is_current()),
                    "Переписка ещё готовится; текст сохранён в черновике"
                );
                ensure!(
                    state
                        .sends
                        .get(&key)
                        .is_none_or(|s| !s.state.blocks_new_message() && !s.draft_clear_pending),
                    "Сначала проверьте исходную отправку; повтор не создан"
                );
                if self
                    .composers
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Draft ownership"))?
                    .is_some()
                {
                    ensure!(
                        state.view.composers.as_ref().is_some_and(|s| s.available)
                            && reference.capture.as_ref().is_some_and(
                                |c| c.binding == reference.target.binding.draft_binding()
                            ),
                        "Черновик ещё открывается или недоступен; отправка не создана"
                    );
                    let captured = reference.capture.as_ref().context("Captured draft")?;
                    let slot = state
                        .view
                        .composers
                        .as_ref()
                        .and_then(|s| s.slot(&key))
                        .context("Draft slot")?;
                    ensure!(
                        captured.stamp.store == slot.stamp.store
                            && captured.stamp.slot == slot.stamp.slot
                            && (captured.stamp.revision > slot.stamp.revision
                                || captured.stamp.revision == slot.stamp.revision
                                    && slot.text == reference.original_text()),
                        "Черновик изменился до приёма отправки; новый запрос не создан"
                    );
                }
                ensure!(
                    state.sends.contains_key(&key) || state.sends.len() < MAX_DISPLAY_CHOICES,
                    "Send context bound"
                );
            }
            state.send_refs.insert(
                id,
                SendAction {
                    reference,
                    new_message,
                },
            );
        }
        state.view.receipts.push(ActionReceipt {
            scope: self.scope.clone(),
            id,
            completed: false,
            problem: None,
            send: None,
        });
        input.action = Some(id);
        let queued = if confirmation {
            self.confirmation
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Decision input busy"))
                .and_then(|mut slot| {
                    ensure!(slot.is_none(), "Decision already queued");
                    *slot = Some(input);
                    Ok(())
                })
        } else {
            ingress.submit(input)
        };
        if let Err(e) = queued {
            state.view.receipts.retain(|r| r.id != id);
            state.send_refs.remove(&id);
            return Err(e);
        }
        state.view.revision = revision;
        if let Some(action) = state.send_refs.get(&id).filter(|s| s.new_message) {
            let update = SendUpdate {
                reference: action.reference.clone(),
                state: SendState::Checking,
                protected: None,
                event_id: None,
                draft_clear_pending: false,
            };
            state.sends.insert(update.reference.context_key(), update);
        }
        drop(state);
        (self.repaint)();
        Ok(id)
    }
    pub fn complete(&self, id: Option<u64>, problem: Option<String>) {
        let Some(id) = id else { return };
        self.update(|s| {
            if let Some(r) = s.view.receipts.iter_mut().find(|r| r.id == id) {
                r.completed = true;
                r.problem = problem;
            }
        });
    }
    pub fn send_problem(&self, id: Option<u64>, known_refusal: bool, problem: String) {
        let Some(id) = id else { return };
        self.update(|s| {
            if let Some(action) = s.send_refs.get(&id) {
                // A failed inquiry says NOTHING about the original admission.
                let update = action.new_message.then(|| SendUpdate {
                    reference: action.reference.clone(),
                    state: if known_refusal {
                        SendState::Refused
                    } else {
                        SendState::Unconfirmed
                    },
                    protected: known_refusal.then_some(false),
                    event_id: None,
                    draft_clear_pending: false,
                });
                if let Some(update) = &update {
                    s.observe_send(update.clone(), false);
                }
                if let Some(r) = s.view.receipts.iter_mut().find(|r| r.id == id) {
                    r.completed = true;
                    r.problem = Some(problem);
                    r.send = update;
                }
            }
        });
    }
    pub fn selected(&self, target: Arc<decision::selection::Target>) {
        self.update(|s| {
            s.preferred_contact = Some(artifact::hex(&target.binding.context.relationship));
            s.preferred_context = Some(artifact::hex(&target.binding.context.context));
            s.explicit_unbound = false;
            s.view.selected = Some(TargetOffer {
                scope: self.scope.clone(),
                target,
            })
        });
    }
    pub fn observed_catalogue(
        &self,
        ui: &Ui,
        catalogue: &Value,
        samples: BTreeMap<String, std::time::Instant>,
    ) {
        self.update(|s| s.samples = samples);
        self.catalogue(ui, catalogue, false);
    }
    pub fn catalogue(&self, ui: &Ui, catalogue: &Value, _sampled: bool) {
        let Ok(choices) = ui.prompts.selection.try_listed() else {
            return;
        };
        self.update(|s| {
            if let Some(waiting) = catalogue["network_waiting"].as_bool() {
                s.view.network_waiting = waiting;
            }
            if let Some(ready) = catalogue["control_network_ready"].as_bool() {
                s.view.control_network_ready = ready;
            }
            if let Some(available) = catalogue["scoped_available"].as_bool() {
                s.view.scoped_available = available;
            }
            if let Some(upgrades) = catalogue.get("scoped_upgrades")
                && let Ok(records) = serde_json::from_value(upgrades.clone()) {
                s.view.scoped_upgrades = records;
            }
            if let Some(invites) = catalogue.get("scoped_invites")
                && let Ok(records) = serde_json::from_value(invites.clone()) {
                s.view.scoped_invites = records;
            }
            if let Some(problem) = catalogue.get("scoped_problem") {
                s.view.scoped_problem = problem.as_str().map(str::to_owned);
            }
            if let (Some(pid), Some(instance), Some(incarnation)) = (
                catalogue["pid"]
                    .as_u64()
                    .and_then(|p| u32::try_from(p).ok()),
                catalogue["instance"].as_str(),
                catalogue["incarnation"].as_str(),
            ) {
                s.view.owner = Some(OwnerView {
                    pid,
                    instance: instance.into(),
                    incarnation: incarnation.into(),
                });
            }
            if s.invitation_contact.as_ref().is_some_and(|id| {
                catalogue["pairs"].as_array().is_some_and(|pairs| {
                    pairs
                        .iter()
                        .find(|p| p["relationship"].as_str() == Some(id.as_str()))
                        .is_none_or(|p| !p["peer"].is_null())
                })
            }) {
                s.view.invitation = None;
                s.view.invitation_for = None;
                s.view.invitation_label = None;
                s.invitation_contact = None;
            }
            s.view.recovery_discovery = serde_json::from_value(catalogue["recovery_discovery"].clone()).ok();
            let old = std::mem::take(&mut s.view.contacts);
            s.view.recovered_catalogue =
                serde_json::from_value(catalogue["recovered_catalogue"].clone()).unwrap_or_default();
            let mut rows = catalogue["pairs"].as_array().cloned().unwrap_or_default();
            let scoped = catalogue["scoped_pairs"].as_array();
            for entry in scoped.into_iter().flatten().filter(|entry| entry["ready"] == true) {
                if rows.iter().any(|row| row["relationship"] == entry["relationship"]) {
                    continue;
                }
                let fingerprint = entry["peer"].as_str().unwrap_or_default();
                let label = entry["label"].as_str().map_or_else(
                    || format!("Контакт {}", fingerprint.get(..8).unwrap_or(fingerprint)), str::to_owned);
                rows.push(json!({
                    "relationship":entry["relationship"], "contexts":entry["contexts"], "status":entry["status"],
                    "label":label,
                    "peer":{"account":entry["peer"]}, "active":true, "approved":true,
                }));
            }
            s.view.contacts = rows.iter()
                .take(4)
                .map(|p| {
                    let relationship = p["relationship"].as_str().unwrap_or_default().to_owned();
                    let previous = old.iter().find(|c| c.relationship == relationship);
                    let scoped_row = scoped.into_iter().flatten().find(|entry| {
                        entry["relationship"] == relationship && entry["ready"] == true
                    });
                    let conversations = choices
                        .iter()
                        .filter(|c| artifact::hex(&c.binding.context.relationship) == relationship)
                        .map(|choice| {
                            let context = artifact::hex(&choice.binding.context.context);
                            let scoped = scoped_row.is_some_and(|row| row["contexts"]
                                .as_array().is_some_and(|items| items.iter().any(|id| id == &context)));
                            let status = std::iter::once(p).chain(scoped_row)
                                .find_map(|row| row["contexts"].as_array()?
                                    .iter().position(|c| c.as_str() == Some(&context)).map(|slot| &row["status"][slot]))
                                .unwrap_or(&Value::Null);
                            let old_context = previous.and_then(|c| {
                                c.conversations.iter().find(|v| {
                                    v.choice.key() == artifact::hex(&choice.binding.context.context)
                                })
                            });
                            let last_segment = old_context.map_or(0, |v| v.history_segment);
                            // The desktop worker may still hold the previous catalogue
                            // when the history observer publishes the successor.
                            let status = if status["history_segment"].as_u64()
                                .is_some_and(|sample| sample < last_segment)
                            {
                                &Value::Null
                            } else {
                                status
                            };
                            let has_sample = status.is_object();
                            let history_segment = status["history_segment"].as_u64().unwrap_or(last_segment);
                            let sealed_predecessor = old_context
                                .is_some_and(|v| history_segment > v.history_segment);
                            if sealed_predecessor {
                                s.view.history.retain(|batch| batch.context != context);
                                s.applied.remove(&context);
                                s.queries.remove(&context);
                            }
                            ConversationView {
                                scoped,
                                previous: scoped_row.is_some() && !scoped,
                                waiting_revisions: status["waiting_revisions"].as_u64().unwrap_or_else(||old_context.map_or(0, |view|view.waiting_revisions)),
                                unavailable_revisions: status["unavailable_revisions"].as_u64().unwrap_or_else(||old_context.map_or(0, |view|view.unavailable_revisions)),
                                choice: ChoiceRef {
                                    scope: self.scope.clone(),
                                    choice: choice.clone(),
                                },
                                installed: if has_sample {
                                    status["installed"] == true
                                } else {
                                    old_context.is_some_and(|v| v.installed)
                                },
                                has_history: status["counts"]["sources"]
                                    .as_u64()
                                    .is_some_and(|n| n > 0)
                                    || (!sealed_predecessor && old_context.is_some_and(|v| v.has_history)),
                                history_ready: if has_sample {
                                    status["history_ready"] == true
                                } else {
                                    old_context.is_some_and(|v| v.history_ready)
                                },
                                history_segment,
                                queue_ready: if has_sample {
                                    status["phase"] == 3
                                        && status["active"] == true
                                        && status["history_ready"] == true
                                        && status["accepts_originals"] != false
                                } else {
                                    old_context.is_some_and(|v| v.queue_ready)
                                },
                                permission_current: if has_sample {
                                    status["permission_current"] == true
                                } else {
                                    old_context.is_some_and(|v| v.permission_current)
                                },
                                permission_expires: status["expires"]
                                    .as_u64()
                                    .or_else(|| old_context.and_then(|v| v.permission_expires)),
                                permission_id: if has_sample {
                                    status["consent"].as_str().map(str::to_owned)
                                } else {
                                    old_context.and_then(|v| v.permission_id.clone())
                                },
                                connected: if has_sample {
                                    status["connected"] == true
                                } else {
                                    old_context.is_some_and(|v| v.connected)
                                },
                                route: status["selected_route"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .or_else(|| old_context.and_then(|v| v.route.clone())),
                                observed_at: s
                                    .samples
                                    .get(&artifact::hex(&choice.binding.context.context))
                                    .copied()
                                    .or_else(|| old_context.and_then(|v| v.observed_at)),
                            }
                        })
                        .collect();
                    ContactView {
                        reference: ContactRef {
                            scope: self.scope.clone(),
                            relationship: relationship.clone(),
                        },
                        cancel: if !previous.is_some_and(|c| c.setup.approved())
                            && p["active"] == false
                            && p["irreversible"] == false
                            && p["retired"] == false
                            && p["approved"] == false
                        {
                            p["metadata_hash"]
                                .as_str()
                                .filter(|h| {
                                    h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit())
                                })
                                .and_then(|metadata| {
                                    if let Some(old) = previous
                                        .and_then(|c| c.cancel.as_ref())
                                        .filter(|old| old.metadata == metadata)
                                    {
                                        Some(old.clone())
                                    } else {
                                        catalogue["generation"].as_u64().map(|generation| {
                                            CancelOffer {
                                                scope: self.scope.clone(),
                                                relationship: relationship.clone(),
                                                metadata: metadata.into(),
                                                generation,
                                            }
                                        })
                                    }
                                })
                        } else {
                            None
                        },
                        relationship,
                        label: p["label"].as_str().unwrap_or("Собеседник").into(),
                        peer_account: p["peer"]["account"].as_str().map(str::to_owned),
                        active: p["active"] == true,
                        approved: p["approved"] == true,
                        needs_decision: previous.is_some_and(|c| c.needs_decision),
                        setup: previous.map_or(ContactSetup::Unknown, |c| c.setup),
                        conversations,
                    }
                })
                .collect();
        });
    }

    pub fn scoped_link(&self, link: Option<ScopedLink>) {
        self.update(|state| { state.view.scoped_link = link; });
    }

    pub fn scoped_advance(&self, current: Option<ScopedAdvanceView>) {
        self.update(|state| { state.view.scoped_advance = current; });
    }

    pub fn scoped_recovery(&self, status: ScopedRecoveryStatus) {
        self.update(|state| { state.view.scoped_recovery = Some(status); });
    }

    pub fn refresh_scoped_recovery(&self, update: Option<ScopedRecoveryStatus>) {
        self.update(|state| {
            let Some(status) = &mut state.view.scoped_recovery else { return; };
            if !matches!(status.state.as_str(), "verified" | "saved" | "historical" | "currentness_unconfirmed") {
                return;
            }
            if let Some(value) = update
                && matches!(value.state.as_str(), "verified" | "saved" | "historical" | "currentness_unconfirmed")
            {
                *status = value;
            } else {
                status.state = "currentness_unconfirmed".into();
            }
        });
    }

    pub fn scoped_disclosure(&self, mut next: ScopedDisclosureView, clear_preview: bool) {
        self.update(|state| {
            if !state.view.selected.as_ref().is_some_and(|target|
                target.key() == next.context && target.generation() == next.generation)
            {
                return;
            }
            if !clear_preview && next.preview.is_none()
                && let Some(previous) = &state.view.scoped_disclosure
                && previous.context == next.context && previous.generation == next.generation
            {
                next.preview = previous.preview.clone();
            }
            state.view.scoped_disclosure = Some(next);
        });
    }

    pub fn scoped_disclosure_snapshot(&self) -> Option<ScopedDisclosureView> {
        self.state.lock().ok()?.view.scoped_disclosure.clone()
    }
    pub fn emit(&self, ui: &Ui, kind: &str, text: &str, value: Value) -> bool {
        if kind == "recovery" {
            if let Ok(mut secret) = self.secret.lock() {
                if secret.is_none() {
                    *secret = Some(RecoveryWords(Zeroizing::new(text.to_owned())));
                } else {
                    return false;
                }
            }
            self.update(|s| {
                s.view.lifecycle = Lifecycle::SavingRecovery;
                s.view.notice = "Сохраните слова восстановления".into();
            });
            return true;
        }
        self.update(|s| {
            if matches!(s.view.lifecycle, Lifecycle::Closing | Lifecycle::Closed)
                && !matches!(kind, "account_closed" | "result" | "operation_error")
            {
                return;
            }
            match kind {
                "ready" => {
                    s.view.lifecycle = Lifecycle::Ready;
                    s.view.account = value["account"].as_str().map(str::to_owned);
                    s.view.device = value["device"].as_str().map(str::to_owned);
                    s.view.notice = "Аккаунт открыт. История доступна на этом устройстве.".into();
                }
                "confirm" | "renewal" => {
                    let decision_kind = if kind == "renewal" {
                        DecisionKind::Renewal
                    } else {
                        match value["command"].as_str() {
                            Some("/saved") => DecisionKind::Recovery,
                            Some("/upgrade") => DecisionKind::Migration,
                            _ => DecisionKind::Peer,
                        }
                    };
                    if decision_kind == DecisionKind::Recovery {
                        s.view.lifecycle = Lifecycle::SavingRecovery;
                    }
                    if decision_kind == DecisionKind::Migration {
                        s.view.lifecycle = Lifecycle::MigrationReview;
                    }
                    if let Some(ticket) = ui.prompts.offer() {
                        s.view.decision = Some(DecisionView {
                            offer: DecisionOffer {
                                scope: self.scope.clone(),
                                ticket,
                            },
                            text: text
                                .split(" Введите ")
                                .next()
                                .unwrap_or(text)
                                .split(" /accept")
                                .next()
                                .unwrap_or(text)
                                .split(" /renew-accept")
                                .next()
                                .unwrap_or(text)
                                .into(),
                            renewal: kind == "renewal",
                            kind: decision_kind,
                            not_before: value["not_before"].as_u64(),
                            expires: value["expires"].as_u64(),
                            relationship: value["relationship"].as_str().map(str::to_owned),
                        });
                    }
                }
                "invitation" => {
                    if let Some(link) = value["invitation"].as_str() {
                        s.view.invitation = Some(Zeroizing::new(link.to_owned()));
                        s.invitation_contact = value["relationship"].as_str().map(str::to_owned);
                        s.view.invitation_for = s.invitation_contact.clone();
                        s.view.invitation_label = value["label"].as_str().map(str::to_owned);
                        s.view.notice =
                            "Приглашение готово. Отправьте одну ссылку собеседнику.".into();
                    }
                }
                "operation_error" | "renewal_error" | "history_gap" => {
                    s.view.problem =
                        Some(text.split(" /history").next().unwrap_or(text).to_owned());
                }
                "account_closed" => {
                    s.view.close = Some(CloseReport {
                        owner_started: true,
                        primary: None,
                        cleanup: None,
                        graceful: value["graceful"] == true,
                        forced: value["forced"] == true,
                        reaped: value["reaped"] == true,
                        eof: value["eof"] == true,
                        empty_owned_job: false,
                        worker_joined: false,
                        lease_released: false,
                        helper_cleanup_confirmed: value["helper_cleanup_confirmed"] == true,
                    });
                }
                "result" => {
                    if let Some(request) = value["request_id"].as_str() {
                        let refs: Vec<_> = s
                            .send_refs
                            .values()
                            .map(|a| &a.reference)
                            .filter(|r| {
                                r.request_id() == request
                                    && value["context"].as_str() == Some(r.context_key().as_str())
                                    && value["relationship"].as_str()
                                        == Some(
                                            artifact::hex(&r.target.binding.context.relationship)
                                                .as_str(),
                                        )
                            })
                            .cloned()
                            .collect();
                        for reference in refs {
                            let state = match value["state"].as_str() {
                                Some("queued") => SendState::Queued,
                                Some("materialized") => SendState::Materialized,
                                Some("delivered") => SendState::Delivered,
                                Some("retry_available") => SendState::RetryAvailable,
                                Some("unknown") => SendState::NotFound,
                                Some("refused") => SendState::Refused,
                                _ => SendState::Unconfirmed,
                            };
                            let update = SendUpdate {
                                reference: reference.clone(),
                                state,
                                protected: value["protected"].as_bool(),
                                event_id: value["event_id"].as_str().map(str::to_owned),
                                draft_clear_pending: value["draft_clear_pending"]
                                    .as_bool()
                                    .unwrap_or(false),
                            };
                            s.observe_send(update.clone(), false);
                            if let Some(receipt) = s
                                .view
                                .receipts
                                .iter_mut()
                                .find(|r| r.id == reference.action)
                            {
                                receipt.completed = true;
                                receipt.send = Some(update);
                            }
                        }
                    }
                }
                "network_unavailable" => {
                    s.view.network_issue = Some(text.into());
                    s.view.notice = text.into();
                }
                "network_restored" | "network_ready" => {
                    s.view.network_issue = None;
                    s.view.notice = text.into();
                }
                "notice" | "contact_added" | "contact_cancelled" | "renewal_pending"
                | "renewal_expired" => {
                    s.view.notice = text.split(" /chats").next().unwrap_or(text).into();
                }
                _ => {}
            }
        });
        true
    }
    pub fn preferred_contact(&self) -> Option<String> {
        self.state.try_lock().ok()?.preferred_contact.clone()
    }

    pub fn preferred_conversation(&self) -> Option<(String, Option<String>)> {
        let state = self.state.try_lock().ok()?;
        Some((state.preferred_contact.clone()?, state.preferred_context.clone()))
    }
    pub fn initial_relationship(&self) -> Option<String> {
        let state = self.state.try_lock().ok()?;
        state.view.decision.as_ref().filter(|d| d.kind == DecisionKind::Peer)?.relationship.clone()
    }
    /// Caller holds this pair's Local mutex (or conclusively observes absent
    /// membership). No UI snapshot or failed try_lock supplies that authority.
    pub fn contact_setup(&self, ui: &Ui, id: &str, subject: Option<&str>, phase: ContactSetup) {
        let old = self.state.try_lock().ok().and_then(|s| s.view.decision.as_ref()
            .filter(|d| d.kind == DecisionKind::Peer && d.relationship.as_deref() == Some(id))
            .map(|d| d.offer.ticket.clone()));
        let retired = old.as_ref().filter(|ticket| !matches!(&ticket.subject,
            decision::Subject::Confirmation { command, subject: current } if command == "/accept" && subject == Some(current.as_str())))
            .filter(|ticket| ui.prompts.retire_initial(ticket).is_ok_and(|retired| retired)).cloned();
        let changed = self.state.lock().is_ok_and(|s| {
            retired.as_ref().is_some_and(|old| s.view.decision.as_ref().is_some_and(|d| Arc::ptr_eq(&d.offer.ticket, old)))
            || s.view.contacts.iter().find(|c| c.relationship == id).is_some_and(|c|
                c.setup != phase || c.needs_decision != subject.is_some() || phase.approved() && c.cancel.is_some())
        });
        if !changed { return; }
        self.update(|s| {
            if retired.as_ref().is_some_and(|old| s.view.decision.as_ref().is_some_and(|d| Arc::ptr_eq(&d.offer.ticket, old))) {
                s.view.decision = None;
            }
            if let Some(contact) = s.view.contacts.iter_mut().find(|c| c.relationship == id) {
                contact.needs_decision = subject.is_some();
                contact.setup = phase;
                if phase.approved() { contact.cancel = None; }
            }
        });
    }
    pub fn confirm(&self, ui: &Ui, text: &str, command: &str) -> Result<()> {
        ensure!(
            !self.confirming.swap(true, Ordering::AcqRel),
            "Another human decision is already pending"
        );
        let subject = hash(&serde_json::to_vec(&(command, text))?);
        let result = (|| -> Result<()> {
            ui.check_open()?;
            ui.prompts.reserve_confirmation(command, &subject)?;
            ui.prompts.publish_confirmation(command, &subject, || {
                self.emit(ui, "confirm", text, json!({"command":command}))
            })?;
            loop {
                ui.check_open()?;
                if ui.prompts.offer().is_none() {
                    ui.prompts.publish_confirmation(command, &subject, || {
                        self.emit(ui, "confirm", text, json!({"command":command}))
                    })?;
                }
                let input = self
                    .confirmation
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Decision input"))?
                    .take();
                if let Some(input) = input {
                    let result =
                        ui.prompts
                            .apply_confirmation(&input, command, &subject, &ui.stop, || {
                                ensure!(
                                    !matches!(input.intent, decision::Intent::Decline),
                                    "Приглашение отклонено"
                                );
                                Ok(())
                            });
                    self.complete(input.action, result.as_ref().err().map(|e| e.to_string()));
                    result?;
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })();
        self.confirming.store(false, Ordering::Release);
        ui.prompts.release_confirmation(command, &subject);
        self.update(|s| s.view.decision = None);
        result
    }
    pub fn observer_page(
        &self,
        context: &str,
        rows: &[Value],
        cursor: &str,
        role: u64,
    ) -> Result<bool> {
        let fingerprint = hash(&serde_json::to_vec(&(context, rows, cursor))?);
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("History presentation"))?;
        if state.applied.get(context) == Some(&fingerprint) {
            return Ok(true);
        }
        if state
            .view
            .history
            .iter()
            .any(|b| b.background && b.context == context)
        {
            return Ok(false);
        }
        ensure!(
            state.view.history.iter().filter(|b| b.background).count() < 8,
            "History display capacity"
        );
        let revision = state
            .view
            .revision
            .checked_add(1)
            .context("View generation exhausted")?;
        let id = Self::allocate(&mut state)?;
        state.view.history.push(HistoryBatch {
            id,
            context: context.into(),
            rows: rows
                .iter()
                .map(|r| history_row(r, role))
                .collect::<Result<_>>()?,
            continuation: None,
            background: true,
            problem: None,
            scope: self.scope.clone(),
            fingerprint,
        });
        state.view.revision = revision;
        drop(state);
        (self.repaint)();
        Ok(false)
    }
    pub fn observer_checkpointed(&self, context: &str) {
        self.update(|s| {
            s.applied.remove(context);
        });
    }
    pub fn pending(
        &self,
        ui: &Ui,
        relationship: &str,
        projection: kilogram_first_dialog::send_recovery::Projection,
    ) {
        use kilogram_first_dialog::send_recovery::Progress;
        let Some(item) = projection.item else { return };
        let Some(choice) = ui.prompts.selection.listed().into_iter().find(|c| {
            c.binding.context.context == item.context
                && artifact::hex(&c.binding.context.relationship) == relationship
        }) else {
            return;
        };
        let state = match projection.progress {
            Progress::Queued => SendState::Queued,
            Progress::Materialized => SendState::Materialized,
            Progress::Delivered => SendState::Delivered,
            Progress::RetryAvailable => SendState::RetryAvailable,
            Progress::DraftRejected if item.capture.as_ref().is_some_and(|capture| capture.reply.is_some()) => SendState::Refused,
            Progress::Conflict | Progress::StorageBlocked => SendState::Blocked,
            _ => SendState::Unconfirmed,
        };
        let event_id = projection.event.map(|e| artifact::hex(&e));
        let reference = SendRef {
            scope: self.scope.clone(),
            target: Arc::new(decision::selection::Target {
                binding: choice.binding,
                generation: 0,
            }),
            request: item.request,
            action: 0,
            draft_revision: item.capture.as_ref().map_or(0, |c| c.stamp.revision),
            capture: item.capture.clone(),
            original_text: Arc::new(item.text.clone()),
        };
        if self.state.lock().is_ok_and(|s| {
            s.view.pending.iter().any(|p| {
                p.reference.request == item.request
                    && p.state == state
                    && p.event_id == event_id
                    && p.draft_clear_pending == projection.draft_clear_pending
            })
        }) {
            return;
        }
        self.update(|s| {
            s.observe_send(
                SendUpdate {
                    reference: reference.clone(),
                    state: state.clone(),
                    protected: None,
                    event_id: event_id.clone(),
                    draft_clear_pending: projection.draft_clear_pending,
                },
                true,
            );
            s.view.pending.retain(|p| {
                p.reference.target.binding.context.relationship
                    != reference.target.binding.context.relationship
            });
            s.view.pending.push(PendingSend {
                reference,
                text: item.text.clone(),
                state,
                event_id,
                draft_clear_pending: projection.draft_clear_pending,
            });
        });
    }
    pub fn observer_applied(&self, context: &str, rows: &[Value], cursor: &str) -> bool {
        let Ok(fingerprint) = serde_json::to_vec(&(context, rows, cursor)).map(|v| hash(&v)) else {
            return false;
        };
        self.state
            .lock()
            .is_ok_and(|s| s.applied.get(context) == Some(&fingerprint))
    }
    pub fn install_reads(&self, sender: mpsc::SyncSender<Read>) -> Result<()> {
        let mut slot = self
            .reads
            .lock()
            .map_err(|_| anyhow::anyhow!("History lane"))?;
        ensure!(slot.is_none(), "Duplicate history lane");
        *slot = Some(sender);
        Ok(())
    }
    pub fn read_result(&self, id: u64, context: &str, result: Result<(Value, u64)>) {
        self.update(|s| {
            if s.queries.get(context) != Some(&id) {
                return;
            }
            let (rows, continuation, problem) = match result.and_then(|(page, role)| {
                let raw = page["items"].as_array().context("History page")?;
                ensure!(raw.len() <= 32, "History page bound");
                let rows = raw
                    .iter()
                    .map(|r| history_row(r, role))
                    .collect::<Result<Vec<_>>>()?;
                let cursor = page["cursor"].as_str().context("History cursor")?;
                kilogram_runtime_ipc::ordered2::HistoryCursor2::from_checkpoint(cursor)?;
                let more = (page["finished"] == false).then(|| PageRef {
                    scope: self.scope.clone(),
                    context: context.into(),
                    cursor: cursor.into(),
                });
                Ok((rows, more))
            }) {
                Ok((rows, more)) => (rows, more, None),
                Err(e) => (
                    Vec::new(),
                    None,
                    Some(format!("Не удалось проверить страницу истории: {e}")),
                ),
            };
            s.view.history.push(HistoryBatch {
                id,
                context: context.into(),
                rows,
                continuation,
                background: false,
                problem,
                scope: self.scope.clone(),
                fingerprint: String::new(),
            });
        });
    }
}
pub(in crate::peer_chat) struct Read {
    pub id: u64,
    pub target: decision::selection::Binding,
    pub task: ReadTask,
}
pub(in crate::peer_chat) enum ReadTask {
    History { cursor: Option<String> },
    Archive(archive::ArchiveRead),
}
fn history_row(value: &Value, role: u64) -> Result<HistoryRow> {
    let text = value["text"].as_str().context("History text")?;
    ensure!(text.len() <= 4096, "History text cap");
    let attachment = if value["kind"] == "file" {
        ensure!(text.is_empty(), "File history cannot contain text");
        let file = &value["attachment"];
        let id = file["id"].as_str().context("Attachment ID")?;
        kilogram_runtime_ipc::ordered2::id(id)?;
        let metadata = kilogram_protocol::attachments_v1::FileMetadata::new(
            file["name"].as_str().context("Attachment name")?.into(),
            file["size"].as_u64().context("Attachment size")?,
        )?;
        Some(HistoryAttachment { id: id.into(), name: metadata.name().to_owned(), size: metadata.size() })
    } else {
        ensure!(value["kind"].is_null() || value["kind"] == "text", "Unknown history content kind");
        None
    };
    Ok(HistoryRow {
        event_id: value["event_id"].as_str().context("History ID")?.into(),
        request_id: value["request_id"].as_str().unwrap_or_default().into(),
        role: value["role"].as_u64().context("History role")?,
        ordinal: value["ordinal"].as_u64().unwrap_or(0),
        text: Zeroizing::new(text.into()),
        incoming: value["role"].as_u64() != Some(role),
        attachment,
        version: serde_json::from_value(value["version"].clone())?,
        edit: serde_json::from_value(value["edit"].clone())?,
        projection_generation: value["projection_generation"].as_u64().unwrap_or(0),
        projection_update: value["projection_update"].as_bool().unwrap_or(false),
        original_digest: value["original_digest"].as_str().map(str::to_owned),
        reading_point: serde_json::from_value(value["reading_point"].clone())?,
        reply: value["reply"] == true,
    })
}
