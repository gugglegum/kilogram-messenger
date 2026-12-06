use super::*;
use std::{
    collections::BTreeSet,
    sync::{Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub struct Edit {
    pub binding: Option<ContextBinding>,
    pub stamp: Stamp,
    pub text: Zeroizing<String>,
    pub reply: Option<kilogram_protocol::replies_v1::CapturedTarget>,
}
impl Edit {
    fn key(&self) -> &str {
        self.binding
            .as_ref()
            .map_or(UNBOUND, |b| b.context.as_str())
    }
}
struct Mailbox {
    edits: BTreeMap<String, Edit>,
    first: Option<Instant>,
    last: Option<Instant>,
    retry_after: Option<Instant>,
    failures: u8,
}
struct Shared {
    mailbox: Mutex<Mailbox>,
    snapshot: Mutex<Snapshot>,
    changed: Arc<dyn Fn() + Send + Sync>,
}
enum Action {
    Reconcile,
    Register(Vec<ContextBinding>, Option<BTreeSet<String>>),
    Load(String),
    Prepare {
        relationship: String,
        binding: send_intent::Binding,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
        capture: Option<Capture>,
    },
    Transition {
        relationship: String,
        intent: send_intent::Intent,
        phase: send_intent::Phase,
    },
    Remove {
        relationship: String,
        intent: send_intent::Intent,
    },
    Transfer {
        source: Stamp,
        destination: Capture,
        expected_destination: Zeroizing<String>,
    },
    Discard {
        binding: Option<ContextBinding>,
        stamp: Stamp,
    },
    Retire {
        binding: ContextBinding,
        stamp: Stamp,
    },
    Flush(Vec<(Option<ContextBinding>, Stamp)>),
    InitializeGroups(String),
    SaveGroup { group: String, stamp: Stamp, text: Zeroizing<String>, reply: Option<kilogram_protocol::replies_v1::CapturedTarget> },
    PrepareGroup { group: String, intent: GroupIntent },
    FinishGroup { group: String, intent: GroupIntent, receipt: Option<[u8; 32]> },
    RetireGroup { group: String, stamp: Option<Stamp> },
    InitializeRevisions(String),
    OpenEdit { address: EditAddress, target: EditTarget, text: Zeroizing<String> },
    ContinueEdit { expected: EditSlot, address: EditAddress, target: EditTarget },
    SaveEdit { key: String, stamp: Stamp, text: Zeroizing<String> },
    PrepareEdit { key: String, original: OriginalRevision },
    FinishEdit { key: String, original: OriginalRevision, resolution: RevisionResolution },
    CloseEdit { key: String, stamp: Stamp },
    RetireReplyOriginal { relationship: String, intent: send_intent::Intent },
}
enum Reply {
    Done,
    Intent(Option<send_intent::Intent>),
}
enum Command {
    Wake,
    Action(Action, mpsc::SyncSender<Result<Reply, String>>),
    Stop(bool, mpsc::SyncSender<Result<(), String>>),
}

#[derive(Clone)]
pub struct Handle {
    sender: mpsc::SyncSender<Command>,
    shared: Arc<Shared>,
}
pub struct Service {
    pub handle: Handle,
    worker: Option<JoinHandle<()>>,
    pub joined: bool,
}
/// A bounded local IO receipt. Polling it never touches disk or OS input.
pub struct Ticket {
    receiver: mpsc::Receiver<Result<Reply, String>>,
}
impl Ticket {
    pub fn poll(&self) -> Option<Result<(), String>> {
        match self.receiver.try_recv() {
            Ok(r) => Some(r.map(|_| ())),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("Подтверждение сохранения недоступно".into()))
            }
        }
    }
}
impl Service {
    pub fn start(
        input: Result<(ProfileBinding, Descriptor)>,
        ownership: SetupOwnership,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        if let Ok((binding, _)) = &input {
            ensure!(
                ownership.owns_profile(&binding.home),
                "Composer/retained profile lease mismatch"
            );
        }
        let (sender, receiver) = mpsc::sync_channel(16);
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox {
                edits: BTreeMap::new(),
                first: None,
                last: None,
                retry_after: None,
                failures: 0,
            }),
            snapshot: Mutex::new(Snapshot {
                available: false,
                loading: true,
                observation: 0,
                generation: 0,
                context_capacity: LEGACY_DIRECT_DRAFTS,
                original_relationships: vec![],
                slots: vec![],
                groups: vec![],
                revisions: vec![],
                problem: Some("Открываю черновики…".into()),
            }),
            changed,
        });
        let handle = Handle {
            sender,
            shared: shared.clone(),
        };
        let worker = std::thread::Builder::new()
            .name("kilogram-composer".into())
            .spawn(move || {
                let _retained_lease = ownership;
                let mut writer = input
                    .and_then(|(b, d)| {
                        ensure!(d.ready, "Composer initialization is not Ready");
                        io::Writer::open(io::Storage::new(b, d))
                    })
                    .map_err(|_| "Черновики недоступны; данные сохранены для проверки".to_owned());
                publish(&shared, &writer, None, false);
                loop {
                    let wait = if shared.mailbox.lock().is_ok_and(|m| m.edits.is_empty()) {
                        Duration::from_secs(3600)
                    } else {
                        Duration::from_millis(250)
                    };
                    match receiver.recv_timeout(wait) {
                        Ok(Command::Wake) => {}
                        Ok(Command::Action(action, reply)) => {
                            let reconciliation = matches!(action, Action::Reconcile);
                            let result = run(&mut writer, &shared, action);
                            let problem = result.as_ref().err().cloned();
                            publish(&shared, &writer, problem, reconciliation && result.is_ok());
                            let _delivered = reply.send(result);
                        }
                        Ok(Command::Stop(abandon, reply)) => {
                            // Explicitly abandoning the UI durability guarantee
                            // drops only coalesced editor values. All serialized
                            // original operations have already completed/joined.
                            let result = if abandon {
                                shared
                                    .mailbox
                                    .lock()
                                    .map(|mut m| {
                                        m.edits.clear();
                                        m.first = None;
                                        m.last = None;
                                    })
                                    .map_err(|_| "Draft mailbox unavailable at close".to_owned())
                            } else {
                                flush(&mut writer, &shared)
                            };
                            publish(&shared, &writer, result.as_ref().err().cloned(), false);
                            let _delivered = reply.send(result);
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    let due = shared.mailbox.lock().is_ok_and(|m| {
                        !m.edits.is_empty()
                            && m.retry_after.is_none_or(|t| Instant::now() >= t)
                            && (m
                                .last
                                .is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
                                || m.first
                                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(2)))
                    });
                    if due {
                        let result = flush(&mut writer, &shared);
                        publish(&shared, &writer, result.as_ref().err().cloned(), false);
                    }
                }
            })?;
        Ok(Self {
            handle,
            worker: Some(worker),
            joined: false,
        })
    }
    pub fn finish(&mut self) -> Result<()> {
        self.finish_inner(false)
    }
    /// Only after the UI's explicit unsaved-close decision and producer joins.
    /// This never removes an original, rewrites a file or detaches this worker.
    pub fn abandon_unsaved_drafts_and_finish(&mut self) -> Result<()> {
        self.finish_inner(true)
    }
    fn finish_inner(&mut self, abandon: bool) -> Result<()> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        let (send, recv) = mpsc::sync_channel(1);
        let issued = self.handle.sender.send(Command::Stop(abandon, send));
        let outcome = if issued.is_ok() {
            recv.recv()
                .map_err(|_| anyhow::anyhow!("Composer shutdown reply missing"))
                .and_then(|r| r.map_err(anyhow::Error::msg))
        } else {
            Err(anyhow::anyhow!("Composer worker unavailable"))
        };
        let joined = worker
            .join()
            .map_err(|_| anyhow::anyhow!("Composer worker panicked"));
        self.joined = joined.is_ok();
        outcome.and(joined)
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        let _joined = self.finish();
    }
}
impl Handle {
    #[cfg(test)]
    pub(super) fn test_locked_mailbox_batch(&self, edits: Vec<Edit>) -> Result<bool> {
        let held = self
            .shared
            .mailbox
            .lock()
            .map_err(|_| anyhow::anyhow!("Test mailbox"))?;
        Ok(self.begin_flush_edits(edits).is_err() && held.edits.is_empty())
    }
    fn begin(&self, action: Action) -> Result<Ticket> {
        let (send, receiver) = mpsc::sync_channel(1);
        self.sender
            .try_send(Command::Action(action, send))
            .map_err(|_| anyhow::anyhow!("Сохранение занято; текст пока только в окне"))?;
        Ok(Ticket { receiver })
    }
    pub fn begin_flush(&self, expected: Vec<(Option<ContextBinding>, Stamp)>) -> Result<Ticket> {
        let snapshot = self
            .shared
            .snapshot
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Черновики заняты; повторите сохранение"))?;
        ensure!(expected.len() <= snapshot.context_capacity + 1, "Draft flush capacity");
        drop(snapshot);
        self.begin(Action::Flush(expected))
    }
    /// One render-safe admission of the complete close/save-now snapshot. No
    /// per-slot Wake can make the worker contend with the remaining values.
    /// Backpressure refuses BEFORE modifying the desired mailbox; a successful
    /// ticket still requires the ordinary worker's protected flush/readback.
    pub fn begin_flush_edits(&self, edits: Vec<Edit>) -> Result<Ticket> {
        let mut keys = BTreeSet::new();
        let capacity = {
            let snapshot = self
                .shared
                .snapshot
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Черновики заняты; повторите сохранение"))?;
            ensure!(
                snapshot.available,
                "Черновики недоступны; сохранение не подтверждено"
            );
            let capacity = snapshot.context_capacity + 1;
            ensure!(edits.len() <= capacity, "Draft flush capacity");
            for edit in &edits {
                ensure!(
                    edit.text.len() <= BODY_CAP && keys.insert(edit.key().to_owned()),
                    "Draft batch body/duplicate bound"
                );
                let slot = snapshot.slot(edit.key()).context("Draft slot not opened")?;
                ensure!(
                    slot.binding == edit.binding
                        && slot.stamp.store == edit.stamp.store
                        && slot.stamp.slot == edit.stamp.slot,
                    "Draft binding/epoch changed"
                );
            }
            capacity
        };
        let mut mailbox = self
            .shared
            .mailbox
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Сохранение занято; текст пока только в окне"))?;
        keys.extend(mailbox.edits.keys().cloned());
        ensure!(keys.len() <= capacity, "Draft mailbox capacity");
        for edit in &edits {
            if let Some(prior) = mailbox.edits.get(edit.key()) {
                ensure!(
                    prior.stamp.store == edit.stamp.store
                        && prior.stamp.slot == edit.stamp.slot
                        && prior.stamp.revision <= edit.stamp.revision,
                    "Stale draft mailbox edit"
                );
            }
        }
        let expected = edits.iter().map(|e| (e.binding.clone(), e.stamp)).collect();
        // Nonblocking enqueue while holding the mailbox: the worker cannot
        // observe this barrier before ALL captured values are present.
        let ticket = self.begin(Action::Flush(expected))?;
        for edit in edits {
            mailbox.edits.insert(edit.key().to_owned(), edit);
        }
        if !mailbox.edits.is_empty() {
            mailbox.first.get_or_insert_with(Instant::now);
            mailbox.last = Some(Instant::now());
        }
        Ok(ticket)
    }
    pub fn begin_reconcile(&self) -> Result<Ticket> {
        self.begin(Action::Reconcile)
    }
    pub fn reconcile(&self) -> Result<()> {
        self.call(Action::Reconcile).map(|_| ())
    }
    pub fn begin_transfer(
        &self,
        source: Stamp,
        destination: Capture,
        expected_destination: Zeroizing<String>,
    ) -> Result<Ticket> {
        self.begin(Action::Transfer {
            source,
            destination,
            expected_destination,
        })
    }
    pub fn begin_discard(&self, binding: Option<ContextBinding>, stamp: Stamp) -> Result<Ticket> {
        self.begin(Action::Discard { binding, stamp })
    }
    pub fn begin_retire(&self, binding: ContextBinding, stamp: Stamp) -> Result<Ticket> {
        self.begin(Action::Retire { binding, stamp })
    }
    pub fn retire(&self, binding: ContextBinding, stamp: Stamp) -> Result<()> {
        self.call(Action::Retire { binding, stamp }).map(|_| ())
    }
    fn call(&self, action: Action) -> Result<Reply> {
        let (send, recv) = mpsc::sync_channel(1);
        self.sender
            .send(Command::Action(action, send))
            .map_err(|_| anyhow::anyhow!("Composer worker stopped"))?;
        recv.recv()
            .context("Composer reply missing")?
            .map_err(anyhow::Error::msg)
    }
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.shared.snapshot.lock().ok().map(|s| s.clone())
    }

    pub(super) fn idle_relationship(&self, relationship: &str) -> bool {
        self.shared.snapshot.try_lock().is_ok_and(|snapshot| {
            snapshot.available && !snapshot.loading && snapshot.problem.is_none()
                && !snapshot.original_relationships.iter().any(|original| original == relationship)
        })
    }
    pub fn initialize_groups(&self, migration: String) -> Result<()> {
        self.call(Action::InitializeGroups(migration)).map(|_| ())
    }

    pub fn save_group(&self, group: String, stamp: Stamp, text: Zeroizing<String>) -> Result<()> {
        self.save_group_value(group, stamp, text, None)
    }

    pub fn save_group_value(&self, group: String, stamp: Stamp, text: Zeroizing<String>,
        reply: Option<kilogram_protocol::replies_v1::CapturedTarget>) -> Result<()> {
        self.call(Action::SaveGroup { group, stamp, text, reply }).map(|_| ())
    }

    pub fn initialize_revisions(&self, migration: String) -> Result<()> {
        self.call(Action::InitializeRevisions(migration)).map(|_| ())
    }

    pub fn open_edit(&self, address: EditAddress, target: EditTarget, text: Zeroizing<String>) -> Result<()> {
        self.call(Action::OpenEdit { address, target, text }).map(|_| ())
    }
    pub fn continue_edit(&self, expected: EditSlot, address: EditAddress, target: EditTarget) -> Result<()> {
        self.call(Action::ContinueEdit { expected, address, target }).map(|_| ())
    }

    pub fn save_edit(&self, key: String, stamp: Stamp, text: Zeroizing<String>) -> Result<()> {
        self.call(Action::SaveEdit { key, stamp, text }).map(|_| ())
    }

    pub fn prepare_edit(&self, key: String, original: OriginalRevision) -> Result<()> {
        self.call(Action::PrepareEdit { key, original }).map(|_| ())
    }

    pub fn finish_edit(&self, key: String, original: OriginalRevision, resolution: RevisionResolution) -> Result<()> {
        self.call(Action::FinishEdit { key, original, resolution }).map(|_| ())
    }

    pub fn close_edit(&self, key: String, stamp: Stamp) -> Result<()> {
        self.call(Action::CloseEdit { key, stamp }).map(|_| ())
    }

    pub fn prepare_group(&self, group: String, intent: GroupIntent) -> Result<()> {
        self.call(Action::PrepareGroup { group, intent }).map(|_| ())
    }

    /// The account coordinator supplies a verified Vault event ID after
    /// exact readback. An explicit abandon releases the original only.
    pub fn finish_group(&self, group: String, intent: GroupIntent, receipt: Option<[u8; 32]>) -> Result<()> {
        self.call(Action::FinishGroup { group, intent, receipt }).map(|_| ())
    }

    pub fn retire_group(&self, group: String, stamp: Option<Stamp>) -> Result<()> {
        self.call(Action::RetireGroup { group, stamp }).map(|_| ())
    }
    /// Render-safe: memory only, bounded by the fixed nine editor slots.
    pub fn save(
        &self,
        binding: Option<ContextBinding>,
        stamp: Stamp,
        text: Zeroizing<String>,
    ) -> Result<()> {
        self.save_value(binding, stamp, text, None)
    }

    pub fn save_value(&self, binding: Option<ContextBinding>, stamp: Stamp, text: Zeroizing<String>,
        reply: Option<kilogram_protocol::replies_v1::CapturedTarget>) -> Result<()> {
        ensure!(text.len() <= BODY_CAP, "Draft4096 byte bound");
        let edit = Edit {
            binding,
            stamp,
            text,
            reply,
        };
        let key = edit.key().to_owned();
        let capacity = {
            let snapshot = self
                .shared
                .snapshot
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Draft snapshot busy"))?;
            let slot = snapshot.slot(&key).context("Draft slot not opened")?;
            ensure!(
                slot.binding == edit.binding
                    && slot.stamp.store == stamp.store
                    && slot.stamp.slot == stamp.slot,
                "Draft binding/epoch changed"
            );
            snapshot.context_capacity + 1
        };
        let mut m = self
            .shared
            .mailbox
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Сохранение занято; текст пока только в окне"))?;
        ensure!(
            m.edits.contains_key(&key) || m.edits.len() < capacity,
            "Draft mailbox capacity"
        );
        if let Some(prior) = m.edits.get(&key) {
            ensure!(
                prior.stamp.store == stamp.store
                    && prior.stamp.slot == stamp.slot
                    && (prior.stamp.revision < stamp.revision
                        || prior.stamp.revision == stamp.revision && prior.text == edit.text && prior.reply == edit.reply),
                "Stale draft mailbox edit"
            );
        }
        m.edits.insert(key, edit);
        let now = Instant::now();
        m.first.get_or_insert(now);
        m.last = Some(now);
        drop(m);
        let _wake = self.sender.try_send(Command::Wake);
        Ok(())
    }
    pub fn register(&self, bindings: Vec<ContextBinding>) -> Result<()> {
        self.call(Action::Register(bindings, None)).map(|_| ())
    }

    pub fn register_scoped(&self, bindings: Vec<ContextBinding>, scoped_contexts: BTreeSet<String>) -> Result<()> {
        self.call(Action::Register(bindings, Some(scoped_contexts))).map(|_| ())
    }
    pub fn flush(&self) -> Result<()> {
        self.call(Action::Flush(vec![])).map(|_| ())
    }
    pub fn transfer(&self, source: Stamp, destination: Capture) -> Result<()> {
        let expected_destination = Zeroizing::new(
            self.snapshot()
                .and_then(|s| s.slot(&destination.binding.context).map(|d| d.text.clone()))
                .context("Destination draft snapshot")?,
        );
        self.call(Action::Transfer {
            source,
            destination,
            expected_destination,
        })
        .map(|_| ())
    }
    pub fn discard(&self, binding: Option<ContextBinding>, stamp: Stamp) -> Result<()> {
        self.call(Action::Discard { binding, stamp }).map(|_| ())
    }
    pub(crate) fn load_intent(&self, rel: &str) -> Result<Option<send_intent::Intent>> {
        match self.call(Action::Load(rel.into()))? {
            Reply::Intent(i) => Ok(i),
            Reply::Done => anyhow::bail!("Composer intent reply mismatch"),
        }
    }
    pub(crate) fn prepare(
        &self,
        view: &AccountIntentView,
        slot: u8,
        request: [u8; 16],
        text: Zeroizing<String>,
        capture: Option<Capture>,
    ) -> Result<send_intent::Intent> {
        match self.call(Action::Prepare {
            relationship: view.relationship.clone(),
            binding: view.binding.clone(),
            slot,
            request,
            text,
            capture,
        })? {
            Reply::Intent(Some(i)) => Ok(i),
            _ => anyhow::bail!("Composer prepare reply mismatch"),
        }
    }
    pub(crate) fn transition(
        &self,
        rel: &str,
        intent: &mut send_intent::Intent,
        phase: send_intent::Phase,
    ) -> Result<()> {
        self.call(Action::Transition {
            relationship: rel.into(),
            intent: intent.clone(),
            phase,
        })?;
        intent.phase = phase;
        Ok(())
    }
    pub(crate) fn remove(&self, rel: &str, intent: &send_intent::Intent) -> Result<()> {
        self.call(Action::Remove {
            relationship: rel.into(),
            intent: intent.clone(),
        })
        .map(|_| ())
    }

    pub(crate) fn retire_reply_original(&self, relationship: &str, intent: &send_intent::Intent) -> Result<()> {
        self.call(Action::RetireReplyOriginal { relationship: relationship.into(), intent: intent.clone() }).map(|_| ())
    }
}
fn publish(
    shared: &Shared,
    writer: &Result<io::Writer, String>,
    problem: Option<String>,
    clear_problem: bool,
) {
    let mut snapshot = match writer {
        Ok(w) => Snapshot {
            available: !w.blocked,
            loading: false,
            observation: 0,
            generation: w.doc.generation,
            context_capacity: w.doc.direct_draft_limit(),
            original_relationships: w.doc.originals.keys().cloned().collect(),
            slots: w.doc.slots.values().cloned().collect(),
            groups: w.doc.groups.iter().flat_map(|groups| groups.slots.values().cloned()).collect(),
            revisions: w.doc.revisions.iter().flat_map(|revisions| revisions.slots.values().cloned()).collect(),
            problem,
        },
        Err(e) => Snapshot {
            available: false,
            loading: false,
            observation: 0,
            generation: 0,
            context_capacity: LEGACY_DIRECT_DRAFTS,
            original_relationships: vec![],
            slots: vec![],
            groups: vec![],
            revisions: vec![],
            problem: Some(e.clone()),
        },
    };
    let changed = if let Ok(mut slot) = shared.snapshot.lock() {
        snapshot.observation = slot.observation;
        if !clear_problem && snapshot.problem.is_none() && snapshot.generation == slot.generation {
            snapshot.problem = slot.problem.clone();
        }
        if *slot == snapshot {
            false
        } else {
            if let Some(next) = slot.observation.checked_add(1) {
                snapshot.observation = next;
            } else {
                snapshot.available = false;
                snapshot.problem = Some("Счётчик наблюдений черновика исчерпан".into());
            }
            *slot = snapshot;
            true
        }
    } else {
        false
    };
    if changed {
        (shared.changed)();
    }
}
fn writer(w: &mut Result<io::Writer, String>) -> Result<&mut io::Writer, String> {
    w.as_mut().map_err(|e| e.clone())
}
fn flush(w: &mut Result<io::Writer, String>, shared: &Shared) -> Result<(), String> {
    let mut m = shared
        .mailbox
        .lock()
        .map_err(|_| "Draft mailbox unavailable".to_owned())?;
    if m.edits.is_empty() {
        return Ok(());
    }
    let edits = std::mem::take(&mut m.edits);
    m.first = None;
    m.last = None;
    drop(m);
    let result = writer(w).and_then(|w| {
        w.update(|doc| {
            for edit in edits.values() {
                // Only an explicit retirement can remove a registered slot.
                // A previously admitted mailbox edit cannot resurrect it (or
                // its replacement epoch), and receives no durable ACK.
                if doc.slots.get(edit.key()).is_none_or(|s| {
                    s.stamp.store != edit.stamp.store || s.stamp.slot != edit.stamp.slot
                }) {
                    continue;
                }
                let current = slot_mut(doc, &edit.binding, edit.stamp)?;
                // A proved later fence or exact system-clear supersedes an old
                // mailbox replay; it must not poison future original operations.
                if edit.stamp.revision < current.stamp.revision
                    || edit.stamp.revision == current.stamp.revision
                        && current.text.is_empty()
                        && current
                            .clear
                            .as_ref()
                            .is_some_and(|c| c.stamp == edit.stamp)
                {
                    continue;
                }
                save(doc, edit)?;
            }
            Ok(())
        })
        .map_err(|_| "Черновик не сохранён; последняя правка остаётся в окне".to_owned())
    });
    if result.is_err()
        && let Ok(mut m) = shared.mailbox.lock()
    {
        for (key, edit) in edits {
            if m.edits
                .get(&key)
                .is_none_or(|new| new.stamp.revision < edit.stamp.revision)
            {
                m.edits.insert(key, edit);
            }
        }
        let now = Instant::now();
        m.first.get_or_insert(now);
        m.last = Some(now);
        m.failures = m.failures.saturating_add(1).min(5);
        m.retry_after = Some(now + Duration::from_secs((1u64 << m.failures).min(30)));
    } else if result.is_ok()
        && let Ok(mut m) = shared.mailbox.lock()
    {
        m.failures = 0;
        m.retry_after = None;
    }
    result
}
fn slot_mut<'a>(
    doc: &'a mut Document,
    binding: &Option<ContextBinding>,
    stamp: Stamp,
) -> Result<&'a mut Slot> {
    let key = binding.as_ref().map_or(UNBOUND, |b| b.context.as_str());
    let slot = doc.slots.get_mut(key).context("Draft slot not opened")?;
    ensure!(
        slot.binding == *binding
            && slot.stamp.store == stamp.store
            && slot.stamp.slot == stamp.slot,
        "Draft binding/epoch changed"
    );
    Ok(slot)
}
fn save(doc: &mut Document, edit: &Edit) -> Result<()> {
    ensure!(edit.text.len() <= BODY_CAP, "Draft body bound");
    if let Some(reply) = edit.reply {
        ensure!(edit.binding.is_some() && matches!(reply, kilogram_protocol::replies_v1::CapturedTarget::Direct { .. }), "Reply draft scope");
        reply.reference().check()?;
    }
    let slot = slot_mut(doc, &edit.binding, edit.stamp)?;
    ensure!(
        edit.stamp.revision > slot.stamp.revision
            || edit.stamp.revision == slot.stamp.revision
                && slot.text.as_str() == edit.text.as_str() && slot.reply == edit.reply,
        "Stale draft revision"
    );
    if edit.stamp.revision > slot.stamp.revision {
        slot.text.zeroize();
        slot.text = edit.text.as_str().to_owned();
        slot.reply = edit.reply;
        slot.stamp.revision = edit.stamp.revision;
    }
    Ok(())
}
fn run(
    w: &mut Result<io::Writer, String>,
    shared: &Shared,
    action: Action,
) -> Result<Reply, String> {
    if matches!(action, Action::Reconcile) {
        writer(w)?
            .reconcile()
            .map_err(|_| "Сохранение не подтверждено; данные оставлены для проверки".to_owned())?;
        return Ok(Reply::Done);
    }
    if let Action::Flush(expected) = &action {
        flush(w, shared)?;
        writer(w)?.update(|_| Ok(())).map_err(|_| {
            "Сохранение не подтверждено; сохранённое состояние недоступно".to_owned()
        })?;
        if !expected.is_empty() {
            let w = writer(w)?;
            for (binding, stamp) in expected {
                let slot = slot_mut(&mut w.doc, binding, *stamp)
                    .map_err(|_| "Черновик изменился до сохранения".to_owned())?;
                if slot.stamp.revision < stamp.revision {
                    return Err("Последняя правка ещё не сохранена".into());
                }
            }
        }
        return Ok(Reply::Done);
    }
    // Explicit local operations are barriers; never substitute a captured send
    // body for a newer pending editor snapshot.
    if !matches!(action, Action::Load(_)) {
        flush(w, shared)?;
    }
    let w = writer(w)?;
    let result = (|| -> Result<Reply> {
        match action {
            Action::Reconcile => anyhow::bail!("Reconciliation dispatcher mismatch"),
            Action::InitializeRevisions(token) => {
                w.update(|doc| doc.initialize_revisions(token))?;
                Ok(Reply::Done)
            }
            Action::OpenEdit { address, target, text } => {
                w.update(|doc| doc.open_edit(address, target, text.as_str()))?;
                Ok(Reply::Done)
            }
            Action::ContinueEdit { expected, address, target } => {
                w.update(|doc| doc.continue_edit(&expected, address, target))?;
                Ok(Reply::Done)
            }
            Action::SaveEdit { key, stamp, text } => {
                w.update(|doc| doc.save_edit(&key, stamp, text.as_str()))?;
                Ok(Reply::Done)
            }
            Action::PrepareEdit { key, original } => {
                w.update(|doc| doc.prepare_edit(&key, original))?;
                Ok(Reply::Done)
            }
            Action::FinishEdit { key, original, resolution } => {
                w.update(|doc| doc.finish_edit(&key, original, resolution))?;
                Ok(Reply::Done)
            }
            Action::CloseEdit { key, stamp } => {
                w.update(|doc| doc.close_edit(&key, stamp))?;
                Ok(Reply::Done)
            }
            Action::InitializeGroups(migration) => {
                canonical(&migration)?;
                w.update(|doc| {
                    if let Some(groups) = &doc.groups {
                        ensure!(groups.migration == migration, "Group composer migration changed");
                    } else {
                        doc.groups = Some(GroupDrafts { version: 1, migration, slots: BTreeMap::new() });
                    }
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::SaveGroup { group, stamp, text, reply } => {
                canonical(&group)?;
                ensure!(text.len() <= GROUP_BODY_CAP, "Group draft size");
                if let Some(reply) = reply {
                    ensure!(matches!(reply, kilogram_protocol::replies_v1::CapturedTarget::Room { .. }), "Room reply draft scope");
                    reply.reference().check()?;
                }
                w.update(|doc| {
                    ensure!(stamp.store == doc.epoch && stamp.slot != [0;16] && stamp.revision != 0,
                        "Group draft stamp");
                    let slots = &mut doc.groups.as_mut().context("Group drafts unavailable")?.slots;
                    if let Some(slot) = slots.get_mut(&group) {
                        ensure!(slot.stamp.slot == stamp.slot, "Group draft slot changed");
                        if slot.stamp.revision == stamp.revision {
                            ensure!(slot.text == *text && slot.reply == reply, "Conflicting group draft edit");
                        }
                        if slot.stamp.revision < stamp.revision {
                            slot.stamp = stamp;
                            slot.text.zeroize();
                            slot.text = text.as_str().to_owned();
                            slot.reply = reply;
                        }
                    } else {
                        ensure!(slots.len() < GROUP_DRAFT_LIMIT, "Group draft capacity");
                        slots.insert(group.clone(), GroupDraft {
                            group, stamp,
                            text: text.as_str().to_owned(), pending: None, reply, accepted_revision: 0,
                        });
                    }
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::PrepareGroup { group, intent } => {
                w.update(|doc| {
                    let slot = doc.groups.as_mut().and_then(|groups| groups.slots.get_mut(&group)).context("Group draft missing")?;
                    if let Some(pending) = &slot.pending {
                        ensure!(*pending == intent, "Another original operation still protects this draft");
                    } else {
                        ensure!(slot.stamp.store == intent.stamp.store && slot.stamp.slot == intent.stamp.slot
                            && slot.stamp.revision >= intent.stamp.revision
                            && slot.accepted_revision < intent.stamp.revision
                            && (slot.stamp.revision != intent.stamp.revision || (slot.text == intent.text && slot.reply == intent.reply)),
                            "Captured group draft changed");
                        slot.pending = Some(intent);
                    }
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::FinishGroup { group, intent, receipt } => {
                w.update(|doc| {
                    let slot = doc.groups.as_mut().and_then(|groups| groups.slots.get_mut(&group)).context("Group draft missing")?;
                    ensure!(slot.pending.as_ref() == Some(&intent), "Group original changed");
                    if let Some(event) = receipt {
                        ensure!(event != [0; 32], "Group receipt event");
                        slot.accepted_revision = intent.stamp.revision;
                        if slot.stamp == intent.stamp {
                            slot.stamp.revision = slot.stamp.revision.checked_add(1).context("Group draft revision")?;
                            slot.text.zeroize();
                            slot.text.clear();
                            slot.reply = None;
                        }
                    }
                    slot.pending = None;
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::RetireGroup { group, stamp } => {
                canonical(&group)?;
                w.update(|doc| {
                    let slots = &mut doc.groups.as_mut().context("Group drafts unavailable")?.slots;
                    if let Some(slot) = slots.get(&group) {
                        ensure!(slot.pending.is_none() && stamp == Some(slot.stamp),
                            "Group draft changed or still has an unresolved send");
                        slots.remove(&group);
                    }
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Load(rel) => {
                if w.blocked || !w.storage.read().is_ok_and(|d| d == w.doc) {
                    w.blocked = true;
                    anyhow::bail!("Composer changed/unavailable")
                }
                Ok(Reply::Intent(w.doc.originals.get(&rel).cloned()))
            }
            Action::Register(bindings, scoped) => {
                if scoped.is_some() {
                    let header = crate::account::Profile::read_header(&w.doc.binding.home)?;
                    ensure!(header.scoped_identity.as_ref().is_some_and(|marker| marker.ready),
                        "Scoped draft layout is not Ready");
                }
                w.update(|doc| {
                    if scoped.is_some() { doc.version = 2; }
                    ensure!(bindings.len() <= doc.direct_draft_limit(), "Draft context capacity");
                    for binding in bindings {
                        binding.validate()?;
                        ensure!(
                            binding.account == doc.binding.account
                                && binding.incarnation == doc.binding.incarnation,
                            "Draft context owner"
                        );
                        if let Some(old) = doc.slots.get_mut(&binding.context) {
                            if old.binding.as_ref() == Some(&binding) {
                                continue;
                            }
                            let advances = scoped.as_ref().is_some_and(|contexts| contexts.contains(&binding.context))
                                && old.binding.as_ref().is_some_and(|previous| previous.same_conversation(&binding));
                            ensure!(advances, "Dormant draft belongs to another peer/context");
                            let context = kilogram_runtime_ipc::ordered2::id(&binding.context)?;
                            if doc.originals.values().any(|original| original.context == context) {
                                // The original still owns the former binding and its stamp.
                                continue;
                            }
                            old.stamp.revision = old.stamp.revision.checked_add(1).context("Draft revision exhausted")?;
                            old.stamp.slot = token()?;
                            old.binding = Some(binding);
                            old.clear = None;
                            continue;
                        }
                        ensure!(doc.slots.len() <= doc.direct_draft_limit(), "Preserved draft capacity reached");
                        doc.slots.insert(
                            binding.context.clone(),
                            Slot {
                                binding: Some(binding),
                                stamp: Stamp {
                                    store: doc.epoch,
                                    slot: token()?,
                                    revision: 0,
                                },
                                text: String::new(),
                                clear: None,
                                reply: None,
                            },
                        );
                    }
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Prepare {
                relationship,
                binding,
                slot,
                request,
                mut text,
                capture,
            } => {
                let intent = w.update(|doc| {
                    let proposed = send_intent::Intent::account(
                        binding,
                        slot,
                        request,
                        std::mem::take(&mut *text),
                        capture,
                    )?;
                    proposed.validate_account(&doc.binding, &relationship)?;
                    if let Some(old) = doc.originals.get(&relationship) {
                        ensure!(*old == proposed, "Another protected original exists");
                        return Ok(old.clone());
                    }
                    ensure!(doc.originals.len() < 4, "Protected original capacity");
                    if let Some(c) = &proposed.capture {
                        let edit = Edit {
                            binding: Some(c.binding.clone()),
                            stamp: c.stamp,
                            text: Zeroizing::new(proposed.text.clone()),
                            reply: c.reply,
                        };
                        let current = slot_mut(doc, &edit.binding, edit.stamp)?;
                        if current.stamp.revision <= c.stamp.revision {
                            save(doc, &edit)?;
                        }
                    }
                    doc.originals.insert(relationship, proposed.clone());
                    Ok(proposed)
                })?;
                Ok(Reply::Intent(Some(intent)))
            }
            Action::Transition {
                relationship,
                intent,
                phase,
            } => {
                w.update(|doc| {
                    let mut next = intent.clone();
                    next.phase = phase;
                    let old = doc
                        .originals
                        .get(&relationship)
                        .context("Protected original missing")?;
                    ensure!(*old == intent || *old == next, "Protected original changed");
                    ensure!(
                        old.phase == phase
                            || matches!(
                                (old.phase, phase),
                                (
                                    send_intent::Phase::Prepared,
                                    send_intent::Phase::Accepted { .. }
                                ) | (
                                    send_intent::Phase::Prepared
                                        | send_intent::Phase::Accepted { .. },
                                    send_intent::Phase::Conflict
                                )
                            ),
                        "Original transition refused"
                    );
                    if let send_intent::Phase::Accepted { queue_sequence } = phase {
                        ensure!(queue_sequence > 0, "Queue sequence");
                        if let Some(c) = &intent.capture {
                            let slot = slot_mut(doc, &Some(c.binding.clone()), c.stamp)?;
                            ensure!(
                                slot.stamp.revision >= c.stamp.revision,
                                "Original draft fence"
                            );
                            if slot.stamp.revision == c.stamp.revision && slot.reply == c.reply {
                                slot.text.zeroize();
                                slot.reply = None;
                            }
                            slot.clear = Some(ClearReceipt {
                                request: intent.request,
                                stamp: c.stamp,
                            });
                        }
                    }
                    doc.originals.insert(relationship, next);
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::RetireReplyOriginal { relationship, intent } => {
                w.update(|doc| {
                    ensure!(intent.capture.as_ref().is_some_and(|capture| capture.reply.is_some())
                        && doc.originals.get(&relationship) == Some(&intent), "Terminal reply original changed");
                    doc.originals.remove(&relationship);
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Remove {
                relationship,
                intent,
            } => {
                w.update(|doc| {
                    ensure!(
                        matches!(intent.phase, send_intent::Phase::Accepted { .. })
                            && doc.originals.get(&relationship) == Some(&intent),
                        "Accepted original changed"
                    );
                    doc.originals.remove(&relationship);
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Retire { binding, stamp } => {
                w.update(|doc| {
                    let slot = slot_mut(doc, &Some(binding.clone()), stamp)?;
                    ensure!(slot.stamp == stamp, "Draft changed before retirement");
                    ensure!(
                        !doc.originals
                            .values()
                            .any(|i| i.capture.as_ref().is_some_and(|c| c.binding == binding
                                && c.stamp.store == stamp.store
                                && c.stamp.slot == stamp.slot)),
                        "Original operation still protects this draft"
                    );
                    doc.slots.remove(&binding.context);
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Discard { binding, stamp } => {
                w.update(|doc| {
                    let s = slot_mut(doc, &binding, stamp)?;
                    ensure!(
                        s.stamp.revision == stamp.revision,
                        "Draft changed before discard"
                    );
                    s.stamp.revision = s
                        .stamp
                        .revision
                        .checked_add(1)
                        .context("Draft revision exhausted")?;
                    s.text.zeroize();
                    s.reply = None;
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Transfer {
                source,
                destination,
                expected_destination,
            } => {
                w.update(|doc| {
                    let from = slot_mut(doc, &None, source)?;
                    ensure!(
                        from.stamp.revision == source.revision,
                        "Unbound draft changed"
                    );
                    let text = Zeroizing::new(from.text.clone());
                    let to = slot_mut(doc, &Some(destination.binding.clone()), destination.stamp)?;
                    ensure!(
                        to.stamp.revision == destination.stamp.revision
                            && to.text.as_str() == expected_destination.as_str()
                            && to.text.len() + text.len() <= BODY_CAP,
                        "Destination draft changed/full"
                    );
                    to.stamp.revision = to
                        .stamp
                        .revision
                        .checked_add(1)
                        .context("Draft revision exhausted")?;
                    to.text.push_str(&text);
                    let from = slot_mut(doc, &None, source)?;
                    from.stamp.revision = from
                        .stamp
                        .revision
                        .checked_add(1)
                        .context("Draft revision exhausted")?;
                    from.text.zeroize();
                    Ok(())
                })?;
                Ok(Reply::Done)
            }
            Action::Flush(_) => Ok(Reply::Done),
        }
    })();
    result.map_err(|_| {
        "Операция черновика не подтверждена; исходное состояние сохранено для проверки".to_owned()
    })
}
