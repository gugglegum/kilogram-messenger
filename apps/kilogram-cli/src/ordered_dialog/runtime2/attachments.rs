use super::{
    admission::Link2,
    owner::{Owner2, Purpose2},
    *,
};
use db::attachment_store::{AttachmentIoError, AttachmentStore, ImportSource};
use db::{
    AttachmentChange as Change, AttachmentState as State, DownloadProblem, ExportIssue,
    ExportResult as Export,
};
use kilogram_protocol::attachments_v1::{
    FeatureClaims, FileBinding, FileEvent1, FileFeatureProof1, FileScope,
};
use kilogram_state::local_save::{LocalSaveError, SaveDestination};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};
use tokio::sync::oneshot;

type Job = Box<dyn FnOnce(&AttachmentStore, &AtomicBool) + Send>;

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
                let _ = tx.send(job(store, stop));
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
        object: Id,
        proof: Id,
        result: oneshot::Receiver<Result<kilogram_protocol::attachments_v1::FileDescriptor1>>,
    },
    Export {
        id: Id,
        cancel: Arc<AtomicBool>,
        result: oneshot::Receiver<Result<()>>,
    },
    Remove {
        object: Id,
        revision: u64,
        result: oneshot::Receiver<Result<()>>,
    },
}

impl Files {
    fn new(profile: &Path) -> Result<Self> {
        let store = AttachmentStore::under_profile(profile)?;
        let (tx, rx) = mpsc::sync_channel::<Job>(4);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let join = thread::Builder::new()
            .name("kilogram-file-io".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                    job(&store, &stopping);
                }
            })?;
        Ok(Self {
            io: FileIo(tx),
            stop,
            join: Some(join),
            pending: Vec::new(),
            outcomes: std::collections::VecDeque::new(),
            copies_in_io: std::collections::BTreeMap::new(),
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
        Id,
        Result<kilogram_protocol::attachments_v1::FileDescriptor1>,
    ),
    Export(Id, Result<()>),
    Remove(Id, u64, Result<()>),
}

fn take_result<T>(rx: &mut oneshot::Receiver<Result<T>>) -> Option<Result<T>> {
    match rx.try_recv() {
        Ok(value) => Some(value),
        Err(oneshot::error::TryRecvError::Empty) => None,
        Err(oneshot::error::TryRecvError::Closed) => {
            Some(Err(anyhow::anyhow!("File worker stopped")))
        }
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
        } => ExportIssue::Unknown,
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

fn export_status(result: &Export) -> &'static str {
    match result {
        Export::Pending => "writing",
        Export::Saved => "saved",
        Export::Refused => "failed",
        Export::Conflict => "conflict",
        Export::Cancelled => "cancelled",
        Export::Unknown
        | Export::WithCleanup {
            primary: ExportIssue::Unknown,
            ..
        } => "unknown",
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
        let generation = self.repository.generation();
        let result = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::Attachments(change),
            &mut || Ok(()),
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
        }
        result?;
        Ok(())
    }

    pub(super) fn poll_file_io(&mut self) -> bool {
        let Some(files) = self.files.as_mut() else {
            return false;
        };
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
                    } => take_result(result).map(|result| Completion::Open(*context, *id, result)),
                    Pending::Import {
                        context,
                        id,
                        object,
                        proof,
                        result,
                    } => take_result(result)
                        .map(|result| Completion::Import(*context, *id, *object, *proof, result)),
                    Pending::Export { id, result, .. } => {
                        take_result(result).map(|result| Completion::Export(*id, result))
                    }
                    Pending::Remove {
                        object,
                        revision,
                        result,
                    } => take_result(result)
                        .map(|result| Completion::Remove(*object, *revision, result)),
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
            Completion::Import(context, id, object, proof, result) => (
                id,
                result.and_then(|descriptor| {
                    let file = db::HistoryAttachment::from_event(&FileEvent1 {
                        descriptor,
                        feature_proof: proof,
                    })?;
                    self.change_file(Change::FinishImport {
                        object,
                        revision: 1,
                        file,
                    })?;
                    self.transport_changes[usize::from(context)].send_replace(());
                    Ok("ready")
                }),
            ),
            Completion::Export(id, result) => {
                let outcome = export_result(&result);
                let status = export_status(&outcome);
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
            Completion::Remove(object, revision, result) => (
                object,
                result.and_then(|()| {
                    self.change_file(Change::Removed { object, revision })?;
                    if let Some(files) = self.files.as_mut() {
                        files.copies_in_io.remove(&object);
                    }
                    Ok("removed")
                }),
            ),
        };
        if let Some(files) = self.files.as_mut() {
            files.record(id, result.unwrap_or("failed"));
        }
        true
    }

    fn reserve_import(&mut self, c: u8, id: Id, source: ImportSource) -> Result<()> {
        let (snapshot, current) = self.require(c, false)?;
        let proof = self.current_file_feature(&snapshot, &current)?;
        let scope = file_scope(&snapshot, &current, snapshot.head.role);
        let attachment = shared_admin::random()?;
        let binding = FileBinding::new(attachment, scope, source.metadata().size())?;
        self.change_file(Change::ReserveImport {
            context: c,
            object: id,
            attachment,
            size: binding.size(),
        })?;
        let cancelled = self.copy_cancellation(id)?;
        let result = self.file_io()?.submit(move |store, stop| {
            ensure!(!cancelled.load(Ordering::Acquire), "File import cancelled");
            store.reserve_object(id)?;
            Ok(store.import(id, binding, source, || {
                stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire)
            })?)
        })?;
        self.files
            .as_mut()
            .context("File worker")?
            .pending
            .push(Pending::Import {
                context: c,
                id,
                object: id,
                proof,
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

    pub(super) fn retire_file(&mut self, c: u8, object: Id, revision: u64) -> Result<()> {
        let copy = self.file_copy(c, object)?;
        ensure!(copy.revision == revision, "Local copy changed");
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
        let object = copy.object;
        self.change_file(Change::BeginExport {
            object,
            revision: copy.revision,
            id,
            destination: path.clone(),
            replace,
        })?;
        let destination = if replace {
            SaveDestination::ConfirmedReplace(path.into())
        } else {
            SaveDestination::CreateNew(path.into())
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let submission = self.file_io()?.submit(move |store, stop| {
            Ok(store.export(object, &descriptor, destination, || {
                stop.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire)
            })?)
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
            .push(Pending::Export { id, result, cancel });
        Ok(id)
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
        if result == Export::Pending && self.file_outcome(id) == Some("unknown") {
            return Ok(("unknown", false));
        }
        Ok((
            export_status(&result),
            result != Export::Pending && !result.requires_review(),
        ))
    }

    pub(super) fn acknowledge_file_export(&mut self, c: u8, id: Id, manual: bool) -> Result<()> {
        self.change_file(Change::AcknowledgeExport {
            context: c,
            id,
            manual,
        })
    }

    pub(super) fn cancel_file_export(&self, c: u8, id: Id) -> Result<()> {
        ensure!(
            self.repository.attachment_export_context(id)? == Some(c),
            "Save selection changed"
        );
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
        for copy in self
            .repository
            .attachment_copies()?
            .into_iter()
            .filter(|copy| copy.context == c)
        {
            let mut item = json!({"object":hex(&copy.object),"attachment":hex(&copy.attachment),"revision":copy.revision,"size":copy.size});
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
        let exports = self.repository.unresolved_exports(c)?.into_iter().map(|review| {
            let (temporary_name, os_error, cleanup) = match &review.result {
                Export::WithCleanup { temporary_name, os_error, .. } => (temporary_name.as_deref(), *os_error, true),
                _ => (None, None, false),
            };
            json!({"id":hex(&review.id),"destination":review.destination,"state":export_status(&review.result),"cleanup":cleanup,"temporary_name":temporary_name,"os_error":os_error,"orphaned":review.orphaned})
        }).collect::<Vec<_>>();
        Ok(json!({"supported":supported,"records":records,"exports":exports}))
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
        let lease = self.leases[usize::from(link.c)]
            .as_ref()
            .context("File link lease")?;
        ensure!(
            lease.generation == link.generation && lease.binding == link.binding,
            "File link changed"
        );
        Ok((snapshot, current))
    }

    pub(super) fn offer_files(&mut self, link: &Link2) -> Result<FileFeatureProof1> {
        self.file_io()?;
        let (snapshot, current) = self.file_link(link)?;
        let mut proof =
            FileFeatureProof1::offer(feature_claims(&snapshot, &current, link.binding)?);
        proof.sign(usize::from(snapshot.head.role), &self.device)?;
        Ok(proof)
    }

    pub(super) fn finish_file_offer(
        &mut self,
        link: &Link2,
        mut proof: FileFeatureProof1,
    ) -> Result<FileFeatureProof1> {
        self.file_io()?;
        let (snapshot, current) = self.file_link(link)?;
        let expected = feature_claims(&snapshot, &current, link.binding)?;
        ensure!(
            proof.claims() == expected && expected.valid_at(now()?),
            "Invalid file feature negotiation"
        );
        let signers = current
            .peers
            .each_ref()
            .map(|peer| peer.certificate().device_id());
        proof.verify_signer(
            usize::from(1 - snapshot.head.role),
            signers[usize::from(1 - snapshot.head.role)],
        )?;
        proof.sign(usize::from(snapshot.head.role), &self.device)?;
        let id = proof.verify(signers)?;
        self.change_file(Change::SaveFeature {
            context: link.c,
            id,
            proof: proof.encode()?,
        })?;
        Ok(proof)
    }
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
