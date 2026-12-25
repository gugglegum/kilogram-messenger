use super::{
    admission::Link2,
    owner::{Owner2, Purpose2},
    *,
};
use db::attachment_store::{AttachmentIoError, AttachmentStore, ImportSource};
use db::{
    AttachmentChange as Change, AttachmentState as State, DownloadProblem, ExportContent, ExportIssue,
    ExportResult as Export,
};
use kilogram_protocol::attachments_v1::{
    DirectFeatureOffer, FeatureClaims, FeatureKind, FileBinding, FileEvent1, FileFeatureProof1, FileScope,
};
use kilogram_protocol::group_files_v1::{Audience, GroupFileBinding, GroupFileDescriptor, GroupFileScope};
use db::group_attachments::{Change as GroupChange, Copy as GroupCopy, FileRecord, State as GroupState};
use kilogram_state::local_save::{self, ExportObservation, LocalSaveError, SaveDestination};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};
use tokio::sync::oneshot;

mod forwarding;
pub(super) use forwarding::ForwardSourceFile;

type Job = Box<dyn FnOnce(anyhow::Result<&AttachmentStore>, &AtomicBool) + Send>;

#[derive(Clone, Copy)]
struct ImportPermission {
    consent: Id,
    scope: FileScope,
}

#[derive(Clone)]
pub(super) struct FileIo(mpsc::SyncSender<Job>);

impl FileIo {
    pub fn submit<T: Send + 'static>(
        &self,
        job: impl FnOnce(&AttachmentStore, &AtomicBool) -> Result<T> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        let (tx, rx) = oneshot::channel();
        self.0
            .try_send(Box::new(move |store, stop| {
                let _ = tx.send(store.and_then(|store| job(store, stop)));
            }))
            .map_err(|_| anyhow::anyhow!("Attachment IO queue is busy"))?;
        Ok(rx)
    }
}

pub(super) struct Files {
    io: FileIo,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    pending: Vec<Pending>,
    outcomes: std::collections::VecDeque<(Id, &'static str)>,
    copies_in_io: std::collections::BTreeMap<Id, Arc<AtomicBool>>,
    readers: std::collections::BTreeMap<Id, Weak<()>>,
    groups_in_io: std::collections::BTreeMap<Id, Arc<AtomicBool>>,
    group_imports: std::collections::BTreeMap<Id, Id>,
}

enum Pending {
    Open {
        context: u8,
        id: Id,
        result: oneshot::Receiver<Result<ImportSource>>,
    },
    Import {
        context: u8,
        id: Id,
        proof: Id,
        permission: Option<ImportPermission>,
        result: oneshot::Receiver<Result<kilogram_protocol::attachments_v1::FileDescriptor1>>,
    },
    Export {
        id: Id,
        cancel: Arc<AtomicBool>,
        created: Option<oneshot::Receiver<mpsc::SyncSender<bool>>>,
        result: oneshot::Receiver<Result<()>>,
    },
    CheckExport {
        id: Id,
        result: oneshot::Receiver<Result<ExportInspection>>,
    },
    Remove {
        object: Id,
        revision: u64,
        result: oneshot::Receiver<Result<()>>,
    },
    GroupOpen {
        id: Id,
        scope: GroupFileScope,
        result: oneshot::Receiver<Result<ImportSource>>,
    },
    GroupImport {
        id: Id,
        audience: Audience,
        result: oneshot::Receiver<Result<GroupFileDescriptor>>,
    },
    GroupRemove {
        object: Id,
        revision: u64,
        result: oneshot::Receiver<Result<()>>,
    },
    ForwardImport {
        revision: u64,
        object: Id,
        result: oneshot::Receiver<Result<db::forwarding::FileChange>>,
    },
    ForwardRemove {
        revision: u64,
        destination: db::forwarding::Destination,
        draft: db::forwarding::FileDraft,
        result: oneshot::Receiver<Result<()>>,
    },
}

impl Files {
    fn new(profile: &Path) -> Result<Self> {
        let profile = profile.to_owned();
        let (tx, rx) = mpsc::sync_channel::<Job>(4);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let join = thread::Builder::new()
            .name("kilogram-file-io".into())
            .spawn(move || {
                let mut store = None;
                while let Ok(job) = rx.recv() {
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                    if let Some(store) = &store {
                        job(Ok(store), &stopping);
                    } else {
                        match AttachmentStore::under_profile(&profile) {
                            Ok(opened) => job(Ok(store.insert(opened)), &stopping),
                            Err(error) => job(Err(error.into()), &stopping),
                        }
                    }
                }
            })?;
        Ok(Self {
            io: FileIo(tx),
            stop,
            join: Some(join),
            pending: Vec::new(),
            outcomes: std::collections::VecDeque::new(),
            copies_in_io: std::collections::BTreeMap::new(),
            readers: std::collections::BTreeMap::new(),
            groups_in_io: std::collections::BTreeMap::new(),
            group_imports: std::collections::BTreeMap::new(),
        })
    }

    fn finish(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.io.0.try_send(Box::new(|_, _| {}));
        if let Some(join) = self.join.take()
            && let Err(failure) = join.join()
        {
            std::panic::resume_unwind(failure);
        }
    }

    fn record(&mut self, id: Id, state: &'static str) {
        if self.outcomes.len() == 32 {
            self.outcomes.pop_front();
        }
        self.outcomes.push_back((id, state));
    }
}

enum Completion {
    Open(u8, Id, Result<ImportSource>),
    Import(
        u8,
        Id,
        Id,
        Option<ImportPermission>,
        Result<kilogram_protocol::attachments_v1::FileDescriptor1>,
    ),
    Export(Id, Result<()>),
    CheckExport(Id, Result<ExportInspection>),
    Remove(Id, u64, Result<()>),
    GroupOpen(Id, GroupFileScope, Result<ImportSource>),
    GroupImport(Id, Audience, Result<GroupFileDescriptor>),
    GroupRemove(Id, u64, Result<()>),
    ForwardImport(u64, Id, Result<db::forwarding::FileChange>),
    ForwardRemove(u64, db::forwarding::Destination, db::forwarding::FileDraft, Result<()>),
}

struct ExportInspection {
    observation: ExportObservation,
    discarded: bool,
    discard_error: Option<LocalSaveError>,
}

fn take_created(
    created: &mut Option<oneshot::Receiver<mpsc::SyncSender<bool>>>,
    cx: &mut std::task::Context<'_>,
) -> Option<mpsc::SyncSender<bool>> {
    match std::pin::Pin::new(created.as_mut()?).poll(cx) {
        std::task::Poll::Pending => None,
        std::task::Poll::Ready(result) => {
            *created = None;
            result.ok()
        }
    }
}

fn take_result<T>(
    rx: &mut oneshot::Receiver<Result<T>>,
    cx: &mut std::task::Context<'_>,
) -> Option<Result<T>> {
    match std::pin::Pin::new(rx).poll(cx) {
        std::task::Poll::Ready(result) => {
            Some(result.unwrap_or_else(|_| Err(anyhow::anyhow!("File worker stopped"))))
        }
        std::task::Poll::Pending => None,
    }
}

fn export_primary(error: &LocalSaveError) -> ExportIssue {
    match error {
        LocalSaveError::Cleanup { source, .. } => export_primary(source),
        LocalSaveError::DestinationExists(_) => ExportIssue::Conflict,
        LocalSaveError::Cancelled => ExportIssue::Cancelled,
        LocalSaveError::Io {
            operation: "publish the file",
            ..
        }
        | LocalSaveError::PublicationInterrupted => ExportIssue::Unknown,
        _ => ExportIssue::Refused,
    }
}

fn export_result(result: &Result<()>) -> Export {
    let Err(error) = result else {
        return Export::Saved;
    };
    match error.downcast_ref::<AttachmentIoError>() {
        Some(AttachmentIoError::Save(
            error @ LocalSaveError::Cleanup {
                path,
                cleanup_error,
                ..
            },
        )) => {
            let temporary_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| {
                    !name.is_empty()
                        && name.len() <= 255
                        && !name.contains(['/', '\\', ':', '\0'])
                        && !matches!(*name, "." | "..")
                })
                .map(str::to_owned);
            Export::WithCleanup {
                primary: export_primary(error),
                temporary_name,
                os_error: cleanup_error.raw_os_error(),
            }
        }
        Some(AttachmentIoError::Save(error)) => match export_primary(error) {
            ExportIssue::Refused => Export::Refused,
            ExportIssue::Conflict => Export::Conflict,
            ExportIssue::Cancelled => Export::Cancelled,
            ExportIssue::Unknown => Export::Unknown,
        },
        Some(_) => Export::Refused,
        None => Export::Unknown,
    }
}

#[derive(Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ordered_dialog::runtime2) struct ArchivedFileSource {
    pub generation: u64,
    pub event: Id,
    pub attachment: Id,
    pub object: Id,
    pub revision: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub(in crate::ordered_dialog::runtime2) enum ArchivedFileWork {
    Export {
        request: Id,
        destination: String,
        conflict: Option<Id>,
    },
    Status { request: Id },
    Cancel { request: Id },
    Check { request: Id, discard: bool },
    Close { request: Id, manual: bool },
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn archived_file_work(
        &mut self,
        current: db::contacts::ContextRef,
        shown: ArchivedFileSource,
        work: ArchivedFileWork,
    ) -> Result<serde_json::Value> {
        let (copy, descriptor) = self
            .repository
            .archived_direct_local_file(current, shown.generation, shown.event)?
            .context("Проверенная местная копия прежнего файла недоступна")?;
        ensure!(
            copy.object == shown.object
                && descriptor.attachment_id == shown.attachment,
            "Копия прежнего файла изменилась"
        );

        let request = match work {
            ArchivedFileWork::Export { request, destination, conflict } => {
                ensure!(
                    request != [0; 32] && !destination.is_empty() && destination.len() <= 4096,
                    "Недопустимый путь сохранения"
                );
                ensure!(self.repository.export_operation(request)?.is_none(),
                    "Это сохранение уже учтено, проверьте его состояние");
                if let Some(previous) = conflict {
                    let pending = self.repository.export_operation(previous)?
                        .context("Подтверждённое сохранение недоступно")?;
                    let Export::TrackedConflict(content) = pending.result else {
                        anyhow::bail!("Подтверждённое сохранение изменилось");
                    };
                    ensure!(pending.object == copy.object && pending.destination == destination
                        && content.revision.checked_add(1) == Some(copy.revision)
                        && (shown.revision == copy.revision || shown.revision == content.revision),
                        "Выбранное сохранение изменилось");
                } else {
                    ensure!(copy.revision == shown.revision, "Копия прежнего файла изменилась");
                    ensure!(self.repository.archived_export_review(copy.object)?.is_none(),
                        "Сначала проверьте прежнее сохранение");
                }
                // BeginTrackedExport verifies the conflict's request, same
                // object, revision, content and destination in the Vault.
                let id = self.start_file_export(request, copy.object, copy.revision,
                    descriptor, destination, conflict.is_some(), conflict)?;
                return Ok(serde_json::json!({"id": hex(&id), "state": "writing"}));
            }
            ArchivedFileWork::Status { request }
            | ArchivedFileWork::Cancel { request }
            | ArchivedFileWork::Check { request, .. }
            | ArchivedFileWork::Close { request, .. } => request,
        };

        let operation = self.repository.export_operation(request)?;
        if operation.is_none() && matches!(work, ArchivedFileWork::Status { .. }) {
            return Ok(serde_json::json!({"state": "absent", "acknowledge": false}));
        }
        // BeginTrackedExport advances the copy revision. Readback follows the
        // accepted request and the same verified archived object and original.
        // Active and sealed generations can share an ordinal, so comparing
        // only that ordinal would admit a different copy's export.
        let saved = operation.context("Запись сохранения недоступна")?;
        ensure!(saved.object == shown.object, "Выбранное сохранение изменилось");
        match work {
            ArchivedFileWork::Status { .. } => {
                if self.files.as_ref().is_some_and(|files| files.pending.iter().any(|work|
                    matches!(work, Pending::CheckExport { id, .. } if *id == request)))
                {
                    return Ok(serde_json::json!({"state": "checking-export", "acknowledge": false}));
                }
                let (state, acknowledge) = self.file_export_status(copy.context, request)?;
                Ok(serde_json::json!({"state": state, "acknowledge": acknowledge}))
            }
            ArchivedFileWork::Cancel { .. } => {
                self.cancel_file_export(copy.context, request)?;
                Ok(serde_json::json!({"state": "cancelling"}))
            }
            ArchivedFileWork::Check { discard, .. } => {
                self.check_file_export(request, discard)?;
                Ok(serde_json::json!({"state": "checking-export"}))
            }
            ArchivedFileWork::Close { manual, .. } => {
                self.acknowledge_file_export(copy.context, request, manual)?;
                Ok(serde_json::json!({"accepted": true}))
            }
            ArchivedFileWork::Export { .. } => unreachable!("handled above"),
        }
    }
}

fn export_status(result: &Export) -> &'static str {
    match result {
        Export::Pending | Export::TrackedPending(_) => "writing",
        Export::Saved => "saved",
        Export::Refused => "failed",
        Export::Conflict | Export::TrackedConflict(_) => "conflict",
        Export::Cancelled => "cancelled",
        Export::Unknown
        | Export::WithCleanup {
            primary: ExportIssue::Unknown,
            ..
        } => "unknown",
        Export::Recovery { observation, issue, cleanup, .. } => match observation {
            ExportObservation::Unchecked if *cleanup && *issue != ExportIssue::Unknown => "cleanup",
            ExportObservation::Unchecked => "unknown",
            ExportObservation::Present => "content-present",
            ExportObservation::Missing => "destination-missing",
            ExportObservation::Different => "content-different",
            ExportObservation::TemporaryOnly => "temporary-only",
            ExportObservation::BothPaths => "both-paths",
            ExportObservation::Unavailable => "check-unavailable",
        },
        Export::WithCleanup { .. } => "cleanup",
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;

    fn io(operation: &'static str) -> LocalSaveError {
        LocalSaveError::Io {
            operation,
            path: PathBuf::from("fixture.bin"),
            source: std::io::Error::other("controlled failure"),
        }
    }

    fn cleanup(source: LocalSaveError) -> LocalSaveError {
        LocalSaveError::Cleanup {
            source: Box::new(source),
            path: PathBuf::from("fixture-directory/.tmp-owned"),
            cleanup_error: std::io::Error::from_raw_os_error(5),
        }
    }

    #[test]
    fn export_dispatcher_preserves_the_primary_result_under_cleanup() {
        let classify = |error| export_result(&Err(AttachmentIoError::Save(error).into()));
        assert_eq!(export_result(&Ok(())), Export::Saved);
        assert_eq!(classify(LocalSaveError::Cancelled), Export::Cancelled);
        assert_eq!(
            classify(LocalSaveError::DestinationExists(PathBuf::from(
                "fixture.bin"
            ))),
            Export::Conflict
        );
        assert_eq!(classify(io("publish the file")), Export::Unknown);
        for (error, primary, status) in [
            (io("publish the file"), ExportIssue::Unknown, "unknown"),
            (
                io("write the temporary file"),
                ExportIssue::Refused,
                "cleanup",
            ),
            (LocalSaveError::Cancelled, ExportIssue::Cancelled, "cleanup"),
        ] {
            let result = classify(cleanup(error));
            assert_eq!(
                result,
                Export::WithCleanup {
                    primary,
                    temporary_name: Some(".tmp-owned".into()),
                    os_error: Some(5),
                }
            );
            assert_eq!(export_status(&result), status);
        }
    }
}

impl Owner2 {
    pub(super) fn finish_files(&mut self) {
        if let Some(files) = self.files.as_mut() {
            files.finish();
            while self.poll_file_io() {}
        }
    }

    pub(super) fn start_files(&mut self, profile: &Path) -> Result<()> {
        if self.files.is_none() {
            if self.repository.export_recovery_needed()? {
                self.change_file(Change::RecoverExports)?;
            }
            self.files = Some(Files::new(profile)?);
        }
        Ok(())
    }

    pub(super) fn file_io(&self) -> Result<FileIo> {
        Ok(self
            .files
            .as_ref()
            .context("Attachments are unavailable on this profile")?
            .io
            .clone())
    }

    pub(super) fn change_file(&mut self, change: Change) -> Result<()> {
        self.change_file_guarded(change, &mut || Ok(()))
    }

    fn change_file_guarded(
        &mut self,
        change: Change,
        gate: &mut dyn FnMut() -> std::result::Result<(), db::Error>,
    ) -> Result<()> {
        let generation = self.repository.generation();
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::Attachments(change),
            gate,
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        Ok(())
    }

    pub(super) fn poll_file_io(&mut self) -> bool {
        self.poll_file_io_with(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    }

    pub(super) fn poll_file_io_with(&mut self, cx: &mut std::task::Context<'_>) -> bool {
        let Some(files) = self.files.as_mut() else {
            return false;
        };
        if let Some((id, reply)) = files.pending.iter_mut().find_map(|task| {
            if let Pending::Export { id, created, .. } = task {
                // The worker needs this acknowledgement before it can finish.
                // Register it separately from the terminal result, and never
                // poll a oneshot again after it has returned Ready.
                take_created(created, cx).map(|reply| (*id, reply))
            } else {
                None
            }
        }) {
            let committed = self.change_file(Change::ExportTemporaryCreated { id }).is_ok();
            let _ = reply.send(committed);
            return true;
        }
        let Some((index, done)) = files
            .pending
            .iter_mut()
            .enumerate()
            .find_map(|(index, task)| {
                let result = match task {
                    Pending::Open {
                        context,
                        id,
                        result,
                    } => take_result(result, cx).map(|result| Completion::Open(*context, *id, result)),
                    Pending::Import {
                        context,
                        id,
                        proof,
                        permission,
                        result,
                    } => take_result(result, cx)
                        .map(|result| Completion::Import(*context, *id, *proof, *permission, result)),
                    Pending::Export { id, result, .. } => {
                        take_result(result, cx).map(|result| Completion::Export(*id, result))
                    }
                    Pending::CheckExport { id, result } => {
                        take_result(result, cx).map(|result| Completion::CheckExport(*id, result))
                    }
                    Pending::Remove {
                        object,
                        revision,
                        result,
                    } => take_result(result, cx)
                        .map(|result| Completion::Remove(*object, *revision, result)),
                    Pending::GroupOpen { id, scope, result } => take_result(result, cx)
                        .map(|result| Completion::GroupOpen(*id, *scope, result)),
                    Pending::GroupImport { id, audience, result } => take_result(result, cx)
                        .map(|result| Completion::GroupImport(*id, audience.clone(), result)),
                    Pending::GroupRemove { object, revision, result } => take_result(result, cx)
                        .map(|result| Completion::GroupRemove(*object, *revision, result)),
                    Pending::ForwardImport { revision, object, result } => take_result(result, cx)
                        .map(|result| Completion::ForwardImport(*revision, *object, result)),
                    Pending::ForwardRemove { revision, destination, draft, result } => take_result(result, cx)
                        .map(|result| Completion::ForwardRemove(*revision, *destination, *draft, result)),
                };
                result.map(|result| (index, result))
            })
        else {
            return false;
        };
        files.pending.swap_remove(index);
        let stopping = files.stop.load(Ordering::Acquire);
        let (id, result) = match done {
            Completion::Open(_, id, _) if stopping => (id, Ok("cancelled")),
            Completion::Open(context, id, result) => (
                id,
                result
                    .and_then(|source| self.reserve_import(context, id, source))
                    .map(|()| "preparing"),
            ),
            Completion::Import(context, id, proof, permission, result) => (
                id,
                result.and_then(|descriptor| {
                    if let Some(permission) = permission {
                        ensure!(!stopping, "Подготовка отменена");
                        let (snapshot, current) = self.require(context, false)?;
                        ensure!(
                            current.consent.reference() == permission.consent
                                && file_scope(&snapshot, &current, snapshot.head.role) == permission.scope,
                            "Разрешение выбранного личного чата изменилось"
                        );
                        self.current_file_feature(&snapshot, &current)?;
                    }
                    let file = db::HistoryAttachment::from_event(&FileEvent1 {
                        descriptor,
                        feature_proof: proof,
                    })?;
                    self.change_file(Change::FinishImport {
                        object: id,
                        revision: 1,
                        file,
                    })?;
                    // On manual links a transport change cancels the entire
                    // dial, including an admitted connection. An event link
                    // already able to serve files will be woken by the
                    // materialized original. Preserve the upgrade path for
                    // missing links or links without files. No transmission is authorized
                    // here: queue_file and file_link still verify the proof.
                    let index = context_index(context);
                    let ready = self.leases[index].as_ref().is_some_and(|lease| {
                        lease.valid.load(Ordering::Acquire)
                            && Instant::now() < lease.deadline
                            && lease.connection.close_reason().is_none()
                            && super::group_transfer::supports_files(&lease.connection)
                    });
                    if !ready {
                        self.transport_changes[index].send_replace(());
                    }
                    Ok("ready")
                }),
            ),
            Completion::Export(id, result) => {
                let outcome = export_result(&result);
                let status = export_status(&outcome);
                if outcome == Export::Saved
                    && hooks::file_fixture("withhold-export-result", &id, "export").unwrap_or(false)
                {
                    if let Some(files) = self.files.as_mut() {
                        files.record(id, "unknown");
                    }
                    return true;
                }
                (
                    id,
                    Ok(self
                        .change_file(Change::FinishExport {
                            id,
                            result: outcome,
                        })
                        .map_or("unknown", |()| status)),
                )
            }
            Completion::CheckExport(id, result) => (
                id,
                result.and_then(|inspection| {
                    let discard_failed = inspection.discard_error.is_some();
                    let os_error = match inspection.discard_error {
                        Some(LocalSaveError::Io { source, .. }) => source.raw_os_error(),
                        _ => None,
                    };
                    self.change_file(Change::ExportObserved {
                        id,
                        observation: inspection.observation,
                        discarded: inspection.discarded,
                        discard_failed,
                        discard_error: os_error,
                    })?;
                    Ok("checked")
                }),
            ),
            Completion::Remove(object, revision, result) => (
                object,
                if result.is_err() { Ok("remove-cleanup") } else { (|| {
                    self.change_file(Change::Removed { object, revision })?;
                    if let Some(files) = self.files.as_mut() {
                        files.copies_in_io.remove(&object);
                        files.readers.remove(&object);
                    }
                    Ok("removed")
                })() },
            ),
            Completion::GroupOpen(id, _, _) if stopping => (id, Ok("cancelled")),
            Completion::GroupOpen(id, scope, result) => (
                id,
                result.and_then(|source| self.reserve_group_import(id, scope, source)).map(|()| "preparing"),
            ),
            Completion::GroupImport(id, audience, result) => (
                id,
                result.and_then(|descriptor| {
                    let file = FileRecord::new(audience, &descriptor)?;
                    self.change_group_file(GroupChange::Ready { object: id, revision: 1, file })?;
                    Ok("ready")
                }),
            ),
            Completion::GroupRemove(object, revision, result) => (
                object,
                self.change_group_file(GroupChange::Removed { object, revision, cleanup_failed: result.is_err() })
                    .and(result)
                    .map(|()| {
                        if let Some(files) = self.files.as_mut() {
                            files.copies_in_io.remove(&object);
                            files.readers.remove(&object);
                        }
                        "removed"
                    }),
            ),
            Completion::ForwardImport(revision, object, result) =>
                (object, self.finish_forward_file(revision, object, result)),
            Completion::ForwardRemove(revision, destination, draft, result) =>
                (draft.object, self.finish_forward_remove(revision, destination, draft, result)),
        };
        if let Some(files) = self.files.as_mut() {
            files.record(id, result.unwrap_or("failed"));
        }
        true
    }

    fn reserve_group_import(&mut self, id: Id, scope: GroupFileScope, source: ImportSource) -> Result<()> {
        let head = if scope.is_channel() {
            self.repository.group_record(scope.group)?.context("Канал недоступен")?.head
        } else {
            scope.origin
        };
        let (current, audience) = self.group_file_scope(scope.group, head)?;
        ensure!(scope == current, "Состав группы изменился");
        let attachment = shared_admin::random()?;
        let binding = GroupFileBinding::new(attachment, scope, source.metadata().size())?;
        self.change_group_file(GroupChange::Reserve(GroupCopy {
            object: id, attachment, scope, size: binding.size(), revision: 1, state: GroupState::Importing,
        }))?;
        let cancelled = self.copy_cancellation(id)?;
        let result = self.file_io()?.submit(move |store, stop| {
            ensure!(!cancelled.load(Ordering::Acquire), "File import cancelled");
            store.reserve_object(id)?;
            Ok(store.import(id, binding, source, || stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire))?)
        })?;
        self.files.as_mut().context("File worker")?.pending.push(Pending::GroupImport { id, audience, result });
        Ok(())
    }

    pub(super) fn import_group_file(&mut self, group: Id, head: kilogram_protocol::groups_v1::Head, path: PathBuf) -> Result<Id> {
        let (scope, _) = self.group_file_scope(group, head)?;
        let files = self.files.as_mut().context("File worker")?;
        ensure!(files.pending.len() < 4, "Очередь файлов занята");
        let id = shared_admin::random()?;
        let result = files.io.submit(move |_, _| Ok(ImportSource::open(&path)?))?;
        files.pending.push(Pending::GroupOpen { id, scope, result });
        files.group_imports.insert(group, id);
        files.record(id, "preparing");
        Ok(id)
    }

    pub(super) fn forward_group_file(
        &mut self, from: Id, source: Id, revision: u64,
        target: Id, head: kilogram_protocol::groups_v1::Head,
    ) -> Result<Id> {
        ensure!(self.forward_reserved_object()? != Some(source), "Завершите подготовку пересылки");
        let copy = self.group_copy(from, source)?;
        ensure!(copy.revision == revision, "Исходная копия изменилась");
        let descriptor = match copy.state {
            GroupState::Sent(event) | GroupState::Verified { event, .. } => self.group_file_descriptor(from, event)?.1,
            GroupState::Ready => self.repository.group_file_draft(source)?.context("Подготовленная копия недоступна")?.descriptor()?,
            _ => anyhow::bail!("Проверенная копия недоступна"),
        };
        let (scope, audience) = self.group_file_scope(target, head)?;
        let io = self.file_io()?;
        ensure!(self.files.as_ref().is_some_and(|files| files.pending.len() < 4), "Очередь файлов занята");
        let id = shared_admin::random()?;
        let attachment = shared_admin::random()?;
        let binding = GroupFileBinding::new(attachment, scope, copy.size)?;
        self.change_group_file(GroupChange::Reserve(GroupCopy {
            object: id, attachment, scope, size: copy.size, revision: 1, state: GroupState::Importing,
        }))?;
        let origin = self.copy_cancellation(source)?;
        let target = self.copy_cancellation(id)?;
        let result = io.submit(move |store, stop| {
            ensure!(!target.load(Ordering::Acquire) && !origin.load(Ordering::Acquire), "Подготовка отменена");
            store.reserve_object(id)?;
            Ok(store.reimport(source, &descriptor, id, binding, || {
                stop.load(Ordering::Acquire) || target.load(Ordering::Acquire) || origin.load(Ordering::Acquire)
            })?)
        })?;
        let files = self.files.as_mut().context("File worker")?;
        files.pending.push(Pending::GroupImport { id, audience, result });
        files.group_imports.insert(scope.group, id);
        files.record(id, "preparing");
        Ok(id)
    }

    pub(super) fn forward_channel_file_to_contact(
        &mut self,
        from: Id,
        head: kilogram_protocol::groups_v1::Head,
        source: Id,
        revision: u64,
        context: u8,
        consent: Id,
    ) -> Result<Id> {
        let record = self.group_record_exact(from, head)?;
        ensure!(record.kind()? == kilogram_protocol::channels_v1::Kind::Channel
            && record.creator() != self.group_self_for(&record)?,
            "Выберите проверенный файл подписчика канала");
        let copy = self.group_copy(from, source)?;
        ensure!(copy.revision == revision, "Исходная копия изменилась");
        let GroupState::Verified { event, .. } = copy.state else {
            anyhow::bail!("Проверенная копия недоступна");
        };
        let (_, descriptor) = self.group_file_descriptor(from, event)?;
        let (snapshot, current) = self.require(context, false)?;
        ensure!(current.consent.reference() == consent, "Разрешение выбранного личного чата изменилось");
        let proof = self.current_file_feature(&snapshot, &current)?;
        let scope = file_scope(&snapshot, &current, snapshot.head.role);
        ensure!(self.files.as_ref().is_some_and(|files| files.pending.len() < 4), "Очередь файлов занята");
        let id = shared_admin::random()?;
        let binding = FileBinding::new(shared_admin::random()?, scope, copy.size)?;
        let origin = self.copy_cancellation(source)?;
        self.start_file_import(context, id, binding, proof, Some(ImportPermission { consent, scope }),
            move |store, stop, cancelled| {
                ensure!(!origin.load(Ordering::Acquire), "Подготовка отменена");
                Ok(store.reimport(source, &descriptor, id, binding, || {
                    stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire)
                        || origin.load(Ordering::Acquire)
                })?)
            })?;
        self.files.as_mut().context("File worker")?.record(id, "preparing");
        Ok(id)
    }

    pub(super) fn retire_group_file(&mut self, group: Id, object: Id, revision: u64) -> Result<()> {
        ensure!(self.forward_reserved_object()? != Some(object), "Завершите подготовку пересылки");
        let copy = self.group_copy(group, object)?;
        ensure!(copy.revision == revision, "Локальная копия изменилась");
        ensure!(!self.file_has_reader(object), "Файл ещё читается. Повторите удаление после передачи");
        let files = self.files.as_ref().context("File worker")?;
        ensure!(!files.pending.iter().any(|job| matches!(job, Pending::GroupRemove { object: old, .. } if *old == object)),
            "Удаление файла уже выполняется");
        if let GroupState::Sent(event) = copy.state {
            let row = self.repository.group_event(group, event)?.context("Исходное сообщение недоступно")?;
            ensure!(!row.deliveries.iter().any(|(_, status)| matches!(status,
                kilogram_protocol::groups_v1::Delivery::Queued | kilogram_protocol::groups_v1::Delivery::Unknown |
                kilogram_protocol::groups_v1::Delivery::AwaitingParent)), "Исходная отправка ещё не завершена");
        }
        let revision = if matches!(copy.state, GroupState::Retiring { .. }) { revision } else {
            self.change_group_file(GroupChange::Retire { object, revision })?;
            revision.checked_add(1).context("Ревизия локальной копии")?
        };
        self.copy_cancellation(object)?.store(true, Ordering::Release);
        let size = copy.size;
        let result = self.file_io()?.submit(move |store, _| Ok(store.remove_owned(object, size)?))?;
        self.files.as_mut().context("File worker")?.pending.push(Pending::GroupRemove { object, revision, result });
        Ok(())
    }

    pub(super) fn group_removal_in_progress(&self, object: Id) -> bool {
        self.files.as_ref().is_some_and(|files| files.pending.iter()
            .any(|job| matches!(job, Pending::GroupRemove { object: current, .. } if *current == object)))
    }

    pub(super) fn group_part_signal(&mut self, group: Id) -> Result<Arc<AtomicBool>> {
        Ok(self.files.as_mut().context("File worker")?.groups_in_io
            .entry(group).or_insert_with(|| Arc::new(AtomicBool::new(false))).clone())
    }

    pub(super) fn revoke_group_parts(&mut self, group: Id) {
        if let Some(signal) = self.files.as_mut().and_then(|files| files.groups_in_io.remove(&group)) {
            signal.store(true, Ordering::Release);
        }
    }

    pub(super) fn group_import_notice(&self, group: Id) -> Option<&'static str> {
        let id = *self.files.as_ref()?.group_imports.get(&group)?;
        self.file_outcome(id).filter(|status| matches!(*status, "failed" | "cancelled"))
    }

    pub(super) fn forget_group_io(&mut self, group: Id) {
        self.revoke_group_parts(group);
        if let Some(files) = &mut self.files {
            files.group_imports.remove(&group);
        }
    }

    fn reserve_import(&mut self, c: u8, id: Id, source: ImportSource) -> Result<()> {
        let (snapshot, current) = self.require(c, false)?;
        let proof = self.current_file_feature(&snapshot, &current)?;
        let scope = file_scope(&snapshot, &current, snapshot.head.role);
        let binding = FileBinding::new(shared_admin::random()?, scope, source.metadata().size())?;
        self.start_file_import(c, id, binding, proof, None, move |store, stop, cancelled| {
            Ok(store.import(id, binding, source, || {
                stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire)
            })?)
        })
    }

    fn start_file_import(
        &mut self,
        c: u8,
        id: Id,
        binding: FileBinding,
        proof: Id,
        permission: Option<ImportPermission>,
        import: impl FnOnce(&AttachmentStore, &AtomicBool, &AtomicBool)
            -> Result<kilogram_protocol::attachments_v1::FileDescriptor1> + Send + 'static,
    ) -> Result<()> {
        let io = self.file_io()?;
        self.change_file(Change::ReserveImport {
            context: c,
            object: id,
            attachment: binding.attachment_id,
            size: binding.size(),
        })?;
        let cancelled = self.copy_cancellation(id)?;
        let result = io.submit(move |store, stop| {
            ensure!(!cancelled.load(Ordering::Acquire), "File import cancelled");
            store.reserve_object(id)?;
            import(store, stop, &cancelled)
        })?;
        self.files
            .as_mut()
            .context("File worker")?
            .pending
            .push(Pending::Import {
                context: c,
                id,
                proof,
                permission,
                result,
            });
        Ok(())
    }

    pub(super) fn import_file(&mut self, c: u8, path: PathBuf) -> Result<Id> {
        let (snapshot, current) = self.require(c, false)?;
        self.current_file_feature(&snapshot, &current)?;
        let files = self.files.as_mut().context("File worker")?;
        ensure!(files.pending.len() < 4, "File IO queue is busy");
        let id = shared_admin::random()?;
        let result = files
            .io
            .submit(move |_, _| Ok(ImportSource::open(&path)?))?;
        files.pending.push(Pending::Open {
            context: c,
            id,
            result,
        });
        files.record(id, "preparing");
        Ok(id)
    }

    pub(super) fn queue_file(
        &mut self,
        c: u8,
        object: Id,
        revision: u64,
        request: [u8; 16],
    ) -> Result<db::HistoryRequestOutcome> {
        let (snapshot, current) = self.require(c, false)?;
        let proof = self.current_file_feature(&snapshot, &current)?;
        let copy = self.file_copy(c, object)?;
        if matches!(copy.state, State::Outgoing { request: saved } if saved == request) {
            return Ok(self
                .repository
                .request_body(c, request)?
                .context("Missing settled file request")?
                .0);
        }
        ensure!(
            copy.revision == revision,
            "Attachment draft revision changed"
        );
        let State::Ready(file) = copy.state else {
            anyhow::bail!("Attachment draft is unavailable")
        };
        let descriptor = file.event(snapshot.head.context)?.descriptor;
        let attachment = db::HistoryAttachment::from_event(&FileEvent1 {
            descriptor,
            feature_proof: proof,
        })?;
        self.commit(
            &snapshot,
            db::RuntimeOperation::QueueFile {
                context: c,
                fence: snapshot.fence(now()?),
                request,
                attachment,
            },
            Purpose2::Local,
            (0, 0),
        )?;
        Ok(self
            .repository
            .request_body(c, request)?
            .context("Missing accepted file request")?
            .0)
    }

    pub(super) fn file_copy(&self, c: u8, object: Id) -> Result<db::AttachmentCopy> {
        self.repository
            .attachment_copies()?
            .into_iter()
            .find(|copy| copy.context == c && copy.object == object)
            .context("File copy unavailable")
    }

    pub(super) fn copy_cancellation(&mut self, id: Id) -> Result<Arc<AtomicBool>> {
        let files = self.files.as_mut().context("File worker")?;
        Ok(files
            .copies_in_io
            .entry(id)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone())
    }

    pub(super) fn file_read_lease(&mut self, object: Id) -> Result<Arc<()>> {
        let files = self.files.as_mut().context("File worker")?;
        let reader = files.readers.entry(object).or_default();
        if let Some(lease) = reader.upgrade() {
            return Ok(lease);
        }
        let lease = Arc::new(());
        *reader = Arc::downgrade(&lease);
        Ok(lease)
    }

    pub(super) fn file_has_reader(&self, object: Id) -> bool {
        self.files.as_ref().and_then(|files| files.readers.get(&object))
            .is_some_and(|reader| reader.strong_count() != 0)
    }

    pub(super) fn retire_file(&mut self, c: u8, object: Id, revision: u64) -> Result<()> {
        ensure!(self.forward_reserved_object()? != Some(object), "Завершите подготовку пересылки");
        let copy = self.file_copy(c, object)?;
        ensure!(copy.revision == revision, "Local copy changed");
        ensure!(!self.file_has_reader(object), "Файл ещё читается. Повторите удаление после передачи");
        let files = self.files.as_ref().context("File worker")?;
        ensure!(
            !files
                .pending
                .iter()
                .any(|job| matches!(job, Pending::Remove { object: old, .. } if *old == object)),
            "Local copy cleanup is already running"
        );
        let retired_revision = if matches!(copy.state, State::Retiring) {
            revision
        } else {
            if let State::Outgoing { request } = copy.state {
                ensure!(
                    self.repository.request_delivery(c, request)? == Some(2),
                    "File original has not reached the recipient"
                );
            }
            self.change_file(Change::Retire { object, revision })?;
            revision.checked_add(1).context("Local copy revision")?
        };
        self.copy_cancellation(object)?
            .store(true, Ordering::Release);
        let result = self
            .file_io()?
            .submit(move |store, _| Ok(store.remove_owned(object, copy.size)?))?;
        self.files
            .as_mut()
            .context("File worker")?
            .pending
            .push(Pending::Remove {
                object,
                revision: retired_revision,
                result,
            });
        Ok(())
    }

    pub(super) fn export_file(
        &mut self,
        c: u8,
        id: Id,
        event: Id,
        path: String,
        replace: bool,
        conflict: Option<Id>,
    ) -> Result<Id> {
        let copy = self
            .copy_for_event(c, event)?
            .context("Verified local file unavailable")?;
        ensure!(
            matches!(copy.state, State::Outgoing { .. } | State::Verified { .. }),
            "Verified local file unavailable"
        );
        let row = self
            .repository
            .history_file(c, event)?
            .context("File history row unavailable")?;
        let context = self.snapshot(c)?.head.context;
        let descriptor = row.event(context)?.descriptor;
        self.start_file_export(id, copy.object, copy.revision, descriptor, path, replace, conflict)
    }

    pub(super) fn export_group_file(
        &mut self, group: Id, event: Id, object: Id, revision: u64, id: Id, path: String, conflict: Option<Id>,
    ) -> Result<Id> {
        let copy = self.group_copy(group, object)?;
        ensure!(copy.revision == revision && matches!(copy.state,
            GroupState::Sent(saved) | GroupState::Verified { event: saved, .. } if saved == event), "Проверенная копия изменилась");
        let (_, descriptor) = self.group_file_descriptor(group, event)?;
        self.start_file_export(id, object, revision, descriptor, path, conflict.is_some(), conflict)
    }

    fn start_file_export<S: kilogram_protocol::attachments_v1::BlobScope + Send + 'static>(
        &mut self, id: Id, object: Id, revision: u64,
        descriptor: kilogram_protocol::attachments_v1::BlobDescriptor<S>, path: String, replace: bool, conflict: Option<Id>,
    ) -> Result<Id> {
        self.file_io()?;
        self.change_file(Change::BeginTrackedExport {
            object, id, destination: path.clone(), replace, conflict,
            content: ExportContent {
                revision,
                size: descriptor.metadata.size(),
                digest: descriptor.plaintext_digest,
                owned_temporary: false,
            },
        })?;
        let destination = if replace {
            SaveDestination::ConfirmedReplace(path.into())
        } else {
            SaveDestination::CreateNew(path.into())
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let (created_tx, created) = oneshot::channel();
        let submission = self.file_io()?.submit(move |store, stop| {
            let cancelled = || {
                stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire)
            };
            let result = store.export_recorded(object, &descriptor, destination, id, || {
                let (reply, result) = mpsc::sync_channel(1);
                created_tx.send(reply).map_err(|_| std::io::Error::other("Export owner stopped"))?;
                let deadline = Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    if cancelled() || Instant::now() >= deadline {
                        return Err(std::io::Error::other("Export reservation unavailable"));
                    }
                    match result.recv_timeout(std::time::Duration::from_millis(20)) {
                        Ok(true) => return Ok(()),
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        _ => return Err(std::io::Error::other("Export reservation refused")),
                    }
                }
            }, || {
                hooks::hold_file_export("hold-export-before-publish", &id, &cancelled)?;
                if hooks::file_fixture("fail-export-before-publish", &id, "export")
                    .map_err(std::io::Error::other)?
                {
                    return Err(std::io::Error::other("Controlled refusal before publication"));
                }
                Ok(!hooks::file_fixture("retain-export-temp", &id, "export")
                    .map_err(std::io::Error::other)?)
            }, &cancelled);
            if result.is_ok() {
                let _ = hooks::hold_file_export("hold-export-after-publish", &id, &cancelled);
            }
            result.map_err(Into::into)
        });
        let result = match submission {
            Ok(result) => result,
            Err(error) => {
                self.change_file(Change::FinishExport {
                    id,
                    result: Export::Refused,
                })?;
                return Err(error);
            }
        };
        self.files
            .as_mut()
            .context("File worker")?
            .pending
            .push(Pending::Export { id, result, cancel, created: Some(created) });
        Ok(id)
    }

    pub(super) fn group_export_status(&self, group: Id, id: Id) -> Result<(&'static str, bool)> {
        let Some(result) = self.repository.group_export(group, id)? else {
            return Ok(("absent", false));
        };
        if result.pending() && self.file_outcome(id) == Some("unknown") {
            return Ok(("unknown", false));
        }
        Ok((export_status(&result), !result.pending() && !result.requires_review()
            && !matches!(result, Export::TrackedConflict(_))))
    }

    pub(super) fn file_export_status(&self, c: u8, id: Id) -> Result<(&'static str, bool)> {
        let Some(context) = self.repository.attachment_export_context(id)? else {
            return Ok(("absent", false));
        };
        ensure!(context == c, "Save selection changed");
        let result = self
            .repository
            .export_result(id)?
            .context("Missing export receipt")?;
        if result.pending() && self.file_outcome(id) == Some("unknown") {
            return Ok(("unknown", false));
        }
        Ok((
            export_status(&result),
            !result.pending() && !result.requires_review() && !matches!(result, Export::TrackedConflict(_)),
        ))
    }

    pub(super) fn check_file_export(&mut self, id: Id, discard: bool) -> Result<()> {
        let operation = self.repository.export_operation(id)?.context("Запись сохранения недоступна")?;
        let files = self.files.as_ref().context("File worker")?;
        ensure!(!files.pending.iter().any(|job| matches!(job, Pending::Export { id: active, .. } | Pending::CheckExport { id: active, .. } if *active == id)),
            "Операция с файлом ещё выполняется");
        let (content, last) = match operation.result {
            Export::Recovery { content, observation, .. } => (content, observation),
            Export::TrackedPending(content) if self.file_outcome(id) == Some("unknown") =>
                (content, ExportObservation::Unchecked),
            _ => anyhow::bail!("Эту запись можно проверить только вручную"),
        };
        ensure!(!discard || (content.owned_temporary
            && matches!(last, ExportObservation::TemporaryOnly | ExportObservation::BothPaths)),
            "Сначала проверьте наличие временного файла");
        let path = PathBuf::from(operation.destination);
        let result = self.file_io()?.submit(move |_, _| {
            let (discarded, discard_error) = if discard {
                match local_save::discard_export_temporary(&path, id) {
                    Ok(()) => (true, None),
                    Err(error) => (false, Some(error)),
                }
            } else {
                (false, None)
            };
            let observation = local_save::observe_export(&path, id, content.size, blake3::Hash::from_bytes(content.digest));
            Ok(ExportInspection { observation, discarded, discard_error })
        })?;
        self.files.as_mut().context("File worker")?.pending.push(Pending::CheckExport { id, result });
        Ok(())
    }

    pub(super) fn acknowledge_file_export(&mut self, c: u8, id: Id, manual: bool) -> Result<()> {
        if self.repository.attachment_export_context(id)? == Some(c) {
            self.settle_export_review(id, manual)?;
        }
        self.change_file(Change::AcknowledgeExport {
            context: c,
            id,
            manual,
        })
    }

    pub(super) fn acknowledge_group_export(&mut self, group: Id, id: Id, manual: bool) -> Result<()> {
        if self.repository.group_export(group, id)?.is_some() {
            self.settle_export_review(id, manual)?;
        }
        self.change_file(Change::AcknowledgeGroupExport { group, id, manual })
    }

    fn settle_export_review(&mut self, id: Id, manual: bool) -> Result<()> {
        if !manual {
            return Ok(());
        }
        ensure!(self.files.as_ref().is_none_or(|files| !files.pending.iter()
            .any(|job| matches!(job, Pending::CheckExport { id: active, .. } if *active == id))),
            "Проверка сохранения ещё выполняется");
        if matches!(self.repository.export_result(id)?, Some(Export::TrackedPending(_))) {
            ensure!(self.file_outcome(id) == Some("unknown"), "Сохранение ещё выполняется");
            self.change_file(Change::FinishExport { id, result: Export::Unknown })?;
        }
        Ok(())
    }

    pub(super) fn cancel_file_export(&self, c: u8, id: Id) -> Result<()> {
        ensure!(
            self.repository.attachment_export_context(id)? == Some(c),
            "Save selection changed"
        );
        self.cancel_export(id)
    }

    pub(super) fn cancel_export(&self, id: Id) -> Result<()> {
        let files = self.files.as_ref().context("File worker")?;
        if let Some(Pending::Export { cancel, .. }) = files
            .pending
            .iter()
            .find(|job| matches!(job, Pending::Export { id: old, .. } if *old == id))
        {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    }

    pub(super) fn download_file(&mut self, c: u8, event: Id, paused: bool) -> Result<()> {
        let (snapshot, current) = self.require(c, false)?;
        self.current_file_feature(&snapshot, &current)?;
        let row = self
            .repository
            .history_point(c, event)?
            .context("Attachment history row unavailable")?;
        ensure!(
            row.attachment.is_some() && row.role != snapshot.head.role,
            "Download requires an incoming attachment"
        );
        if let Some(copy) = self.copy_for_event(c, event)? {
            if matches!(
                copy.state,
                State::Downloading { .. } | State::DownloadBlocked { .. }
            ) {
                self.change_file(Change::DownloadPause {
                    object: copy.object,
                    revision: copy.revision,
                    paused,
                })?;
            }
        } else if !paused {
            self.change_file(Change::BeginDownload {
                context: c,
                object: shared_admin::random()?,
                event,
            })?;
        }
        Ok(())
    }

    pub(super) fn note_file_problem(
        &mut self,
        c: u8,
        object: Id,
        revision: u64,
        reason: DownloadProblem,
    ) -> Result<()> {
        ensure!(
            self.file_copy(c, object)?.revision == revision,
            "File download changed"
        );
        self.change_file(Change::BlockDownload {
            object,
            revision,
            reason,
        })
    }

    pub(super) fn file_view(&mut self, c: u8) -> Result<serde_json::Value> {
        use serde_json::json;
        if self.files.is_none() {
            return Ok(json!({"supported":false,"records":[]}));
        }
        let snapshot = self.snapshot(c)?;
        let current = self.current(&snapshot, now()?);
        let supported = current
            .and_then(|current| self.current_file_feature(&snapshot, &current))
            .is_ok();
        let mut records = Vec::new();
        let copies = self.repository.attachment_copies()?;
        let reserved = if copies.iter().any(|copy| copy.context == c
            && matches!(copy.state, State::Importing | State::Ready(_) | State::Retiring))
        {
            self.forward_reserved_object()?
        } else {
            None
        };
        for copy in copies.into_iter().filter(|copy| copy.context == c && Some(copy.object) != reserved) {
            let mut item = json!({"object":hex(&copy.object),"attachment":hex(&copy.attachment),"revision":copy.revision,"size":copy.size,
                "verification_reported":copy.verification_reported});
            match copy.state {
                State::Importing => {
                    item["state"] = json!(self.file_outcome(copy.object).unwrap_or("interrupted"));
                }
                State::Ready(file) => {
                    item["state"] = json!("ready");
                    item["name"] = json!(
                        file.event(snapshot.head.context)?
                            .descriptor
                            .metadata
                            .name()
                    );
                }
                State::Outgoing { request } => {
                    let (outcome, _) = self
                        .repository
                        .request_body(c, request)?
                        .context("File request unavailable")?;
                    item["request"] = json!(hex(&request));
                    item["state"] = json!(match self.repository.request_delivery(c, request)? {
                        Some(2) if copy.verified_peer.is_some() => "peer-verified",
                        Some(2) => "delivered",
                        Some(1) => "in-flight",
                        _ => "queued",
                    });
                    if let Some(event) = outcome.event {
                        item["event"] = json!(hex(&event));
                    }
                }
                State::Downloading {
                    event,
                    chunks,
                    paused,
                    ..
                } => {
                    item["state"] = json!(if paused { "paused" } else { "downloading" });
                    item["event"] = json!(hex(&event));
                    item["chunks"] =
                        json!(chunks.iter().map(|word| word.count_ones()).sum::<u32>());
                }
                State::DownloadBlocked {
                    event,
                    chunks,
                    reason,
                    ..
                } => {
                    item["state"] = json!(match reason {
                        DownloadProblem::Unavailable => "unavailable",
                        DownloadProblem::Storage => "storage-error",
                        DownloadProblem::Cleanup => "storage-cleanup",
                        DownloadProblem::Integrity => "storage-integrity",
                    });
                    item["event"] = json!(hex(&event));
                    item["chunks"] =
                        json!(chunks.iter().map(|word| word.count_ones()).sum::<u32>());
                }
                State::Verified { event } => {
                    item["state"] = json!("verified");
                    item["event"] = json!(hex(&event));
                }
                State::Retiring => {
                    item["state"] = json!("retiring");
                }
            }
            records.push(item);
        }
        let exports = self.repository.unresolved_exports(c)?.into_iter()
            .filter(|review| review.result.requires_review() || self.file_outcome(review.id) == Some("unknown"))
            .map(|review|
            self.export_review_view(review)
        ).collect::<Vec<_>>();
        Ok(json!({"supported":supported,"records":records,"exports":exports}))
    }

    pub(super) fn export_review_view(&self, review: db::ExportReview) -> serde_json::Value {
        use serde_json::json;
        let (temporary_name, os_error, cleanup, can_check, can_discard) = match &review.result {
            Export::WithCleanup { temporary_name, os_error, .. } =>
                (temporary_name.clone(), *os_error, true, false, false),
            Export::Recovery { content, observation, cleanup, os_error, .. } =>
                (Some(local_save::export_temporary_name(review.id)), *os_error, *cleanup, true,
                    content.owned_temporary && matches!(observation, ExportObservation::BothPaths | ExportObservation::TemporaryOnly)),
            Export::TrackedPending(_) if self.file_outcome(review.id) == Some("unknown") =>
                (None, None, false, true, false),
            _ => (None, None, false, false, false),
        };
        let state = if review.result.pending() && can_check { "unknown" } else { export_status(&review.result) };
        let result = match &review.result {
            Export::TrackedPending(_) if can_check => json!("Unknown"),
            Export::TrackedPending(_) => json!("Pending"),
            Export::TrackedConflict(_) => json!("Conflict"),
            Export::Recovery { .. } => json!("Unknown"),
            other => json!(other),
        };
        json!({"id":hex(&review.id),"destination":review.destination,"state":state,
            "cleanup":cleanup,"temporary_name":temporary_name,"os_error":os_error,
            "orphaned":review.orphaned,"can_check":can_check,"can_discard":can_discard,
            "result":result})
    }

    pub(super) fn copy_for_event(
        &mut self,
        c: u8,
        event: Id,
    ) -> Result<Option<db::AttachmentCopy>> {
        for copy in self.repository.attachment_copies()? {
            if copy.context != c {
                continue;
            }
            let linked = match &copy.state {
                State::Outgoing { request } => self
                    .repository
                    .request_body(c, *request)?
                    .and_then(|(outcome, _)| outcome.event),
                State::Downloading { event, .. }
                | State::DownloadBlocked { event, .. }
                | State::Verified { event } => Some(*event),
                _ => None,
            };
            if linked == Some(event) {
                return Ok(Some(copy));
            }
        }
        Ok(None)
    }

    pub(super) fn file_outcome(&self, id: Id) -> Option<&'static str> {
        let files = self.files.as_ref()?;
        files
            .outcomes
            .iter()
            .rev()
            .find(|row| row.0 == id)
            .map(|row| row.1)
    }

    pub(super) fn current_file_feature(
        &self,
        snapshot: &db::RuntimeSnapshot,
        current: &policy::Current2,
    ) -> Result<Id> {
        let id = self
            .repository
            .file_feature_id(snapshot.context_ordinal)?
            .context("Peer does not support attachments yet")?;
        let raw = self
            .repository
            .file_feature(snapshot.context_ordinal, id)?
            .context("Missing feature proof")?;
        let proof = FileFeatureProof1::decode(&raw)?;
        let claims = proof.claims();
        ensure!(
            claims == feature_claims(snapshot, current, claims.negotiation_binding)?
                && claims.valid_at(now()?)
                && proof.verify(
                    current
                        .peers
                        .each_ref()
                        .map(|peer| peer.certificate().device_id())
                )? == id,
            "File support proof expired or changed"
        );
        Ok(id)
    }

    pub(super) fn verify_file_event(
        &self,
        snapshot: &db::RuntimeSnapshot,
        event: &FileEvent1,
    ) -> Result<()> {
        let raw = self
            .repository
            .file_feature(snapshot.context_ordinal, event.feature_proof)?
            .context("Missing historical file feature proof")?;
        let proof = FileFeatureProof1::decode(&raw)?;
        let mut signers = [self.device.device_id(); 2];
        for (role, signer) in signers.iter_mut().enumerate() {
            let credential = wire::ParsedCredentialBundle::parse(&snapshot.spec.credentials[role])?
                .verify_root()?;
            *signer = credential.certificate().device_id();
        }
        let claims = proof.claims();
        ensure!(
            proof.verify(signers)? == event.feature_proof
                && claims.context == snapshot.head.context
                && Some(claims.dialog) == snapshot.head.dialog
                && Some(claims.epoch) == snapshot.head.epoch
                && Some(claims.mode) == snapshot.head.mode_ref
                && claims.certificates == snapshot.spec.certs,
            "Historical file capability scope"
        );
        Ok(())
    }

    pub(super) fn file_link(
        &mut self,
        link: &Link2,
    ) -> Result<(db::RuntimeSnapshot, policy::Current2)> {
        ensure!(
            link.valid.load(Ordering::Acquire) && Instant::now() < link.deadline,
            "File link expired"
        );
        let (snapshot, current) = self.require(link.c, true)?;
        let lease = self.leases[context_index(link.c)]
            .as_ref()
            .context("File link lease")?;
        ensure!(
            lease.generation == link.generation && lease.binding == link.binding,
            "File link changed"
        );
        Ok((snapshot, current))
    }

    pub(super) fn current_group_feature(
        &self,
        snapshot: &db::RuntimeSnapshot,
        current: &policy::Current2,
    ) -> Result<()> {
        let raw = self.repository.group_file_feature(snapshot.context_ordinal)?
            .context("Участник ещё не подтвердил поддержку файлов в группе")?;
        let proof = FileFeatureProof1::decode_for(&raw, true)?;
        let claims = proof.claims();
        ensure!(claims == group_feature_claims(snapshot, current, claims.negotiation_binding)?
            && claims.valid_at(now()?), "Разрешение на групповые файлы изменилось или истекло");
        proof.verify(current.peers.each_ref().map(|peer| peer.certificate().device_id()))?;
        Ok(())
    }

    pub(super) fn check_group_feature_link(&self, link: &Link2) -> Result<()> {
        ensure!(link.c % 2 == 0 && self.repository.group_files_ready()
            && self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_group_files(&lease.connection)
            }), "Group files require a Ready primary context and negotiated ALPN");
        Ok(())
    }

    pub(super) fn group_file_lease_claims(&self, link: &Link2) -> Result<FeatureClaims> {
        self.check_group_feature_link(link)?;
        let context = context_index(link.c);
        self.leases[context]
            .as_ref()
            .filter(|lease| lease.generation == link.generation && lease.binding == link.binding)
            .context("No current group file lease")?;
        let claims = self.group_file_claims[context]
            .filter(|claims| claims.negotiation_binding == link.binding)
            .context("No group file proof on this lease")?;
        ensure!(claims.valid_at(now()?), "Group file proof expired");
        Ok(claims)
    }

    pub(super) fn check_group_file_policy(
        &self,
        link: &Link2,
        snapshot: &db::RuntimeSnapshot,
        current: &policy::Current2,
    ) -> Result<()> {
        // The proof signatures have been verified on this lease. The claims
        // still need to agree with the live policy on each admission and commit.
        let claims = self.group_file_lease_claims(link)?;
        ensure!(claims == group_feature_claims(snapshot, current, link.binding)?, "Group file policy changed");
        Ok(())
    }

    pub(super) fn current_channel_support(
        &self, snapshot: &db::RuntimeSnapshot, current: &policy::Current2,
    ) -> Result<()> {
        let raw = self.repository.channel_feature(snapshot.context_ordinal)?
            .context("Собеседник ещё не подтвердил поддержку каналов")?;
        let proof = FileFeatureProof1::decode_kind(&raw, FeatureKind::Channel)?;
        let claims = proof.claims();
        ensure!(claims == group_feature_claims(snapshot, current, claims.negotiation_binding)?
            && claims.valid_at(now()?), "Разрешение для канала изменилось или истекло");
        proof.verify(current.peers.each_ref().map(|peer| peer.certificate().device_id()))?;
        Ok(())
    }

    pub(super) fn check_channel_link(&mut self, link: &Link2) -> Result<()> {
        let (snapshot, current) = self.file_link(link)?;
        self.check_channel_claims(link, &snapshot, &current)
    }

    pub(super) fn check_channel_claims(&self, link: &Link2, snapshot: &db::RuntimeSnapshot, current: &policy::Current2) -> Result<()> {
        let claims = self.channel_claims[context_index(link.c)].context("No channel proof on this lease")?;
        ensure!(claims == group_feature_claims(snapshot, current, link.binding)?
            && claims.valid_at(now()?), "Channel lease claims changed");
        Ok(())
    }

    // The secondary Direct lane has no channel or group-file negotiation.
    // No aggregate permissions are persisted: the four proofs keep their
    // individual domains and ordinary readers still verify them separately.
    fn secondary_claims(
        &mut self, link: &Link2,
    ) -> Result<(db::RuntimeSnapshot, policy::Current2, FeatureClaims, FeatureClaims)> {
        ensure!(link.c % 2 == 1 && self.repository.revisions_layout()?.upgrade.is_some()
            && self.repository.replies_layout()?.upgrade.is_some(), "Secondary proof layout");
        self.file_io()?;
        // Reaction ALPN includes revisions and replies. Check the actual
        // lease, current consent and active account again on the reply.
        let (snapshot, current, controls) = self.reaction_link_claims(link)?;
        let files = feature_claims(&snapshot, &current, link.binding)?;
        ensure!(files.valid_at(now()?), "Secondary file consent expired");
        Ok((snapshot, current, controls, files))
    }

    pub(super) fn offer_secondary(&mut self, link: &Link2) -> Result<Option<DirectFeatureOffer>> {
        if self.files.is_none() {
            return Ok(None);
        }
        let (snapshot, _, controls, files) = self.secondary_claims(link)?;
        Ok(Some(DirectFeatureOffer::sign(
            controls, files, usize::from(snapshot.head.role), self.context_device(link.c)?,
        )?))
    }

    pub(super) fn finish_secondary(
        &mut self, link: &Link2, raw: &[Vec<u8>; 4], sent: Option<&DirectFeatureOffer>,
    ) -> Result<Option<[Vec<u8>; 4]>> {
        if sent.is_none() && self.files.is_none() {
            // No set was accepted or written. Let a peer with a worker
            // use the ordinary independent control offers instead.
            return Ok(None);
        }
        let (snapshot, current, controls, files) = self.secondary_claims(link)?;
        let signers = current.peers.each_ref().map(|peer| peer.certificate().device_id());
        let (proofs, id) = DirectFeatureOffer::finish(
            raw, sent, controls, files, usize::from(snapshot.head.role),
            self.context_device(link.c)?, signers,
        )?;
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let mut gate = || {
            let wall = now().map_err(|_| db::Error::PolicyRejected("feature clock"))?;
            if !link.valid.load(Ordering::Acquire) || Instant::now() >= link.deadline
                || stop.load(Ordering::Acquire) || wall < clock.load(Ordering::Acquire)
                || !controls.valid_at(wall) || !files.valid_at(wall)
            {
                return Err(db::Error::PolicyRejected("secondary feature lease"));
            }
            Ok(())
        };
        gate()?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        let before = self.repository.generation();
        self.change_file_guarded(
            Change::SaveDirectFeatures { context: link.c, id, proofs: proofs.clone() },
            &mut gate,
        )?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        {
            let repository = &self.repository;
            ensure!(repository.generation() == before + 1
                && repository.revision_feature(link.c)?.as_ref() == Some(&proofs[0])
                && repository.reply_feature(link.c)?.as_ref() == Some(&proofs[1])
                && repository.reaction_feature(link.c)?.as_ref() == Some(&proofs[2])
                && repository.file_feature_id(link.c)? == Some(id)
                && repository.file_feature(link.c, id)?.as_ref() == Some(&proofs[3]));
            eprintln!("secondary_proofs c={} initiator={} count=4 generations=1 exact=true",
                link.c, sent.is_some());
        }
        Ok(Some(proofs))
    }

    pub(super) fn offer_channel(&mut self, link: &Link2) -> Result<FileFeatureProof1> {
        let (snapshot, current) = self.file_link(link)?;
        self.require_channel_protocol(link)?;
        let claims = group_feature_claims(&snapshot, &current, link.binding)?;
        let mut proof = FileFeatureProof1::offer_kind(claims, FeatureKind::Channel);
        proof.sign(usize::from(snapshot.head.role), self.context_device(snapshot.context_ordinal)?)?;
        Ok(proof)
    }

    pub(super) fn finish_channel_offer(
        &mut self, link: &Link2, mut proof: FileFeatureProof1,
    ) -> Result<FileFeatureProof1> {
        let (snapshot, current) = self.file_link(link)?;
        self.require_channel_protocol(link)?;
        let expected = group_feature_claims(&snapshot, &current, link.binding)?;
        ensure!(proof.claims() == expected && expected.valid_at(now()?), "Channel proof claims changed");
        let signers = current.peers.each_ref().map(|peer| peer.certificate().device_id());
        proof.countersign(
            usize::from(snapshot.head.role),
            self.context_device(snapshot.context_ordinal)?,
            signers,
        )?;
        let bytes = proof.encode()?;
        if self.repository.channel_feature(link.c)?.as_deref() != Some(bytes.as_slice()) {
            self.change_file(Change::SaveChannelFeature { context: link.c, proof: bytes })?;
        }
        self.channel_claims[context_index(link.c)] = Some(expected);
        Ok(proof)
    }

    fn require_channel_protocol(&self, link: &Link2) -> Result<()> {
        ensure!(link.c % 2 == 0 && self.repository.channels_layout()?.upgrade.is_some()
            && self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_channels(&lease.connection)
            }), "Channels require a Ready primary context and negotiated ALPN");
        Ok(())
    }

    pub(super) fn current_revision_support(&self, snapshot: &db::RuntimeSnapshot, current: &policy::Current2) -> Result<()> {
        let raw = self.repository.revision_feature(snapshot.context_ordinal)?
            .context("Собеседник ещё не подтвердил поддержку редакций")?;
        let proof = FileFeatureProof1::decode_kind(&raw, FeatureKind::Revision)?;
        let claims = proof.claims();
        ensure!(claims == group_feature_claims(snapshot, current, claims.negotiation_binding)?
            && claims.valid_at(now()?), "Разрешение для редакций изменилось или истекло");
        proof.verify(current.peers.each_ref().map(|peer| peer.certificate().device_id()))?;
        Ok(())
    }

    pub(super) fn current_reply_support(&self, snapshot: &db::RuntimeSnapshot, current: &policy::Current2) -> Result<u64> {
        let raw = self.repository.reply_feature(snapshot.context_ordinal)?
            .context("Собеседник ещё не подтвердил поддержку ответов")?;
        let proof = FileFeatureProof1::decode_kind(&raw, FeatureKind::Reply)?;
        let claims = proof.claims();
        ensure!(claims == group_feature_claims(snapshot, current, claims.negotiation_binding)?
            && claims.valid_at(now()?), "Разрешение для ответов изменилось или истекло");
        proof.verify(current.peers.each_ref().map(|peer| peer.certificate().device_id()))?;
        Ok(claims.expires)
    }

    fn reply_link_claims(&mut self, link: &Link2) -> Result<(db::RuntimeSnapshot, policy::Current2, FeatureClaims)> {
        ensure!(self.repository.replies_layout()?.upgrade.is_some()
            && self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_replies(&lease.connection)
            }), "Replies require Ready and the negotiated ALPN");
        let (snapshot, current) = self.file_link(link)?;
        let claims = group_feature_claims(&snapshot, &current, link.binding)?;
        ensure!(claims.valid_at(now()?), "Reply lease expired");
        Ok((snapshot, current, claims))
    }

    pub(super) fn offer_reply_support(&mut self, link: &Link2) -> Result<FileFeatureProof1> {
        let (snapshot, _, claims) = self.reply_link_claims(link)?;
        let mut proof = FileFeatureProof1::offer_kind(claims, FeatureKind::Reply);
        proof.sign(usize::from(snapshot.head.role), self.context_device(snapshot.context_ordinal)?)?;
        Ok(proof)
    }

    pub(super) fn finish_reply_support(&mut self, link: &Link2, mut proof: FileFeatureProof1) -> Result<FileFeatureProof1> {
        let (snapshot, current, expected) = self.reply_link_claims(link)?;
        ensure!(proof.claims() == expected, "Reply proof claims changed");
        let signers = current.peers.each_ref().map(|peer| peer.certificate().device_id());
        proof.countersign(
            usize::from(snapshot.head.role),
            self.context_device(snapshot.context_ordinal)?,
            signers,
        )?;
        let bytes = proof.encode()?;
        if self.repository.reply_feature(link.c)?.as_deref() != Some(bytes.as_slice()) {
            self.change_file(Change::SaveReplyFeature { context: link.c, proof: bytes })?;
        }
        Ok(proof)
    }

    pub(super) fn current_reaction_support(&self, snapshot: &db::RuntimeSnapshot, current: &policy::Current2) -> Result<u64> {
        let raw = self.repository.reaction_feature(snapshot.context_ordinal)?
            .context("Собеседник ещё не подтвердил поддержку реакций")?;
        let proof = FileFeatureProof1::decode_kind(&raw, FeatureKind::Reaction)?;
        let claims = proof.claims();
        ensure!(claims == group_feature_claims(snapshot, current, claims.negotiation_binding)?
            && claims.valid_at(now()?), "Разрешение для реакций изменилось или истекло");
        proof.verify(current.peers.each_ref().map(|peer| peer.certificate().device_id()))?;
        Ok(claims.expires)
    }

    fn reaction_link_claims(&mut self, link: &Link2) -> Result<(db::RuntimeSnapshot, policy::Current2, FeatureClaims)> {
        ensure!(self.repository.reactions_layout()?.upgrade.is_some()
            && self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_reactions(&lease.connection)
            }), "Reactions require Ready and the negotiated ALPN");
        let (snapshot, current) = self.file_link(link)?;
        let claims = group_feature_claims(&snapshot, &current, link.binding)?;
        ensure!(claims.valid_at(now()?), "Reaction lease expired");
        Ok((snapshot, current, claims))
    }

    pub(super) fn offer_reaction_support(&mut self, link: &Link2) -> Result<FileFeatureProof1> {
        let (snapshot, _, claims) = self.reaction_link_claims(link)?;
        let mut proof = FileFeatureProof1::offer_kind(claims, FeatureKind::Reaction);
        proof.sign(usize::from(snapshot.head.role), self.context_device(snapshot.context_ordinal)?)?;
        Ok(proof)
    }

    pub(super) fn finish_reaction_support(&mut self, link: &Link2, mut proof: FileFeatureProof1) -> Result<FileFeatureProof1> {
        let (snapshot, current, expected) = self.reaction_link_claims(link)?;
        ensure!(proof.claims() == expected, "Reaction proof claims changed");
        let signers = current.peers.each_ref().map(|peer| peer.certificate().device_id());
        proof.countersign(
            usize::from(snapshot.head.role),
            self.context_device(snapshot.context_ordinal)?,
            signers,
        )?;
        let bytes = proof.encode()?;
        if self.repository.reaction_feature(link.c)?.as_deref() != Some(bytes.as_slice()) {
            self.change_file(Change::SaveReactionFeature { context: link.c, proof: bytes })?;
        }
        Ok(proof)
    }

    fn revision_link_claims(&mut self, link: &Link2) -> Result<(db::RuntimeSnapshot, policy::Current2, FeatureClaims)> {
        ensure!(self.repository.revisions_layout()?.upgrade.is_some()
            && self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                super::group_transfer::supports_revisions(&lease.connection)
            }), "Message revisions require Ready and the negotiated ALPN");
        let (snapshot, current) = self.file_link(link)?;
        let claims = group_feature_claims(&snapshot, &current, link.binding)?;
        ensure!(claims.valid_at(now()?), "Message revisions lease expired");
        Ok((snapshot, current, claims))
    }

    pub(super) fn offer_revision_support(&mut self, link: &Link2) -> Result<FileFeatureProof1> {
        let (snapshot, _, claims) = self.revision_link_claims(link)?;
        let mut proof = FileFeatureProof1::offer_kind(claims, FeatureKind::Revision);
        proof.sign(usize::from(snapshot.head.role), self.context_device(snapshot.context_ordinal)?)?;
        Ok(proof)
    }

    pub(super) fn finish_revision_support(&mut self, link: &Link2, mut proof: FileFeatureProof1) -> Result<FileFeatureProof1> {
        let (snapshot, current, expected) = self.revision_link_claims(link)?;
        ensure!(proof.claims() == expected, "Message revisions proof claims changed");
        let signers = current.peers.each_ref().map(|peer| peer.certificate().device_id());
        proof.countersign(
            usize::from(snapshot.head.role),
            self.context_device(snapshot.context_ordinal)?,
            signers,
        )?;
        let bytes = proof.encode()?;
        if self.repository.revision_feature(link.c)?.as_deref() != Some(bytes.as_slice()) {
            self.change_file(Change::SaveRevisionFeature { context: link.c, proof: bytes })?;
        }
        Ok(proof)
    }

    pub(super) fn offer_files(&mut self, link: &Link2, group: bool) -> Result<FileFeatureProof1> {
        self.file_io()?;
        let (snapshot, current) = self.file_link(link)?;
        let claims = if group {
            self.check_group_feature_link(link)?;
            group_feature_claims(&snapshot, &current, link.binding)?
        } else {
            feature_claims(&snapshot, &current, link.binding)?
        };
        let mut proof = FileFeatureProof1::offer_for(claims, group);
        proof.sign(usize::from(snapshot.head.role), self.context_device(snapshot.context_ordinal)?)?;
        Ok(proof)
    }

    pub(super) fn finish_file_offer(
        &mut self,
        link: &Link2,
        mut proof: FileFeatureProof1,
        group: bool,
    ) -> Result<FileFeatureProof1> {
        self.file_io()?;
        let (snapshot, current) = self.file_link(link)?;
        let expected = if group {
            self.check_group_feature_link(link)?;
            group_feature_claims(&snapshot, &current, link.binding)?
        } else {
            feature_claims(&snapshot, &current, link.binding)?
        };
        ensure!(
            proof.claims() == expected && expected.valid_at(now()?),
            "Invalid file feature negotiation"
        );
        let signers = current
            .peers
            .each_ref()
            .map(|peer| peer.certificate().device_id());
        let id = proof.countersign(
            usize::from(snapshot.head.role),
            self.context_device(snapshot.context_ordinal)?,
            signers,
        )?;
        let proof_bytes = proof.encode()?;
        if group {
            if self.repository.group_file_feature(link.c)?.as_deref() != Some(proof_bytes.as_slice()) {
                self.change_file(Change::SaveGroupFeature { context: link.c, proof: proof_bytes })?;
            }
            self.group_file_claims[context_index(link.c)] = Some(expected);
        } else {
            self.change_file(Change::SaveFeature { context: link.c, id, proof: proof_bytes })?;
        }
        Ok(proof)
    }
}

fn group_feature_claims(
    snapshot: &db::RuntimeSnapshot, current: &policy::Current2, binding: Id,
) -> Result<FeatureClaims> {
    let mut claims = feature_claims(snapshot, current, binding)?;
    let local = &snapshot.profile.enrollment.authority;
    let peer = &snapshot.profile.peer.as_ref().context("Group authority pin")?.authority;
    let mut authority = [wire::hash(b"", local), wire::hash(b"", peer)];
    if snapshot.head.role != 0 {
        authority.swap(0, 1);
    }
    claims.consent = wire::hash(b"kg:group:file-current-policy/v1\0", &[claims.consent, authority[0], authority[1]].concat());
    Ok(claims)
}

fn file_scope(snapshot: &db::RuntimeSnapshot, current: &policy::Current2, role: u8) -> FileScope {
    let sender = usize::from(role);
    let recipient = usize::from(1 - role);
    FileScope {
        context: snapshot.head.context,
        sender_account: snapshot.spec.accounts[sender],
        sender_device: *current.peers[sender].certificate().device_id().as_bytes(),
        recipient_account: snapshot.spec.accounts[recipient],
        recipient_device: *current.peers[recipient]
            .certificate()
            .device_id()
            .as_bytes(),
    }
}

fn feature_claims(
    snapshot: &db::RuntimeSnapshot,
    current: &policy::Current2,
    negotiation_binding: Id,
) -> Result<FeatureClaims> {
    let (not_before, expires) = current.consent.interval();
    Ok(FeatureClaims {
        context: snapshot.head.context,
        dialog: snapshot.head.dialog.context("File dialog")?,
        epoch: snapshot.head.epoch.context("File epoch")?,
        mode: snapshot.head.mode_ref.context("File mode")?,
        consent: current.consent.reference(),
        certificates: current
            .peers
            .each_ref()
            .map(wire::RootVerifiedCredential::cert_ref),
        not_before,
        expires,
        negotiation_binding,
    })
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    #[test]
    fn export_handshake_and_worker_exit_signal_owner() {
        let waiter = owner_idle::Waiter::new();
        let mut cx = std::task::Context::from_waker(&waiter.waker);
        let (created_tx, created_rx) = oneshot::channel();
        let mut created = Some(created_rx);
        let (done, mut result) = oneshot::channel::<Result<()>>();
        assert!(take_created(&mut created, &mut cx).is_none());
        assert!(take_result(&mut result, &mut cx).is_none());
        assert!(!waiter.take_signal());

        let (reply, acknowledged) = mpsc::sync_channel(1);
        created_tx.send(reply).unwrap();
        assert!(waiter.take_signal());
        take_created(&mut created, &mut cx).unwrap().send(true).unwrap();
        assert!(acknowledged.try_recv().unwrap());
        assert!(take_created(&mut created, &mut cx).is_none());
        done.send(Ok(())).unwrap();
        assert!(waiter.take_signal());
        take_result(&mut result, &mut cx).unwrap().unwrap();

        let (worker, mut pending) = oneshot::channel::<Result<()>>();
        assert!(take_result(&mut pending, &mut cx).is_none());
        drop(worker);
        assert!(waiter.take_signal());
        assert!(take_result(&mut pending, &mut cx).unwrap().is_err());
    }
}
