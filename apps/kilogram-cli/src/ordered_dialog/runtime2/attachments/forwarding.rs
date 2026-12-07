use super::*;
use db::forwarding::{
    Change as ForwardChange, Content, Destination, FileChange, FileDraft, Phase, PreparationError,
    Prepared, Source,
};
use kilogram_protocol::attachments_v1::{BlobBinding, BlobDescriptor, BlobScope, FileDescriptor1};

pub(in crate::ordered_dialog::runtime2) enum ForwardSourceFile {
    Direct(Id, FileDescriptor1),
    Room(Id, GroupFileDescriptor),
}

impl ForwardSourceFile {
    pub(in crate::ordered_dialog::runtime2) fn image_identity(&self) -> (Id, u64, Id) {
        let attachment = match self {
            Self::Direct(_, file) => file.attachment_id,
            Self::Room(_, file) => file.attachment_id,
        };
        (attachment, self.metadata().size(), self.digest())
    }

    pub(in crate::ordered_dialog::runtime2) fn read_image_source(
        &self,
        store: &AttachmentStore,
        limit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        Ok(match self {
            Self::Direct(object, file) => store.read_verified_bounded(*object, file, limit, cancelled)?,
            Self::Room(object, file) => store.read_verified_bounded(*object, file, limit, cancelled)?,
        })
    }

    fn object(&self) -> Id {
        match self {
            Self::Direct(object, _) | Self::Room(object, _) => *object,
        }
    }

    fn metadata(&self) -> &kilogram_protocol::attachments_v1::FileMetadata {
        match self {
            Self::Direct(_, file) => &file.metadata,
            Self::Room(_, file) => &file.metadata,
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn digest(&self) -> Id {
        match self {
            Self::Direct(_, file) => file.plaintext_digest,
            Self::Room(_, file) => file.plaintext_digest,
        }
    }

    fn reimport<S: BlobScope>(
        &self,
        store: &AttachmentStore,
        draft: Id,
        binding: BlobBinding<S>,
        cancelled: impl Fn() -> bool,
    ) -> Result<BlobDescriptor<S>> {
        Ok(match self {
            Self::Direct(object, descriptor) => {
                store.reimport(*object, descriptor, draft, binding, cancelled)?
            }
            Self::Room(object, descriptor) => {
                store.reimport(*object, descriptor, draft, binding, cancelled)?
            }
        })
    }
}

enum ImportTarget {
    Direct(FileBinding, Id),
    Room(GroupFileBinding, Audience),
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn prepare_forward_file(
        &mut self,
        revision: u64,
        capture: Id,
        request: [u8; 16],
        source: Source,
        destination: Destination,
        file: ForwardSourceFile,
    ) -> Result<()> {
        let io = self.file_io()?;
        ensure!(
            self.files
                .as_ref()
                .is_some_and(|files| files.pending.len() < 4),
            "Очередь файлов занята"
        );
        let draft = FileDraft {
            object: shared_admin::random()?,
            attachment: shared_admin::random()?,
            size: file.metadata().size(),
            revision: 1,
        };
        let (target, reserve) = if let Destination::Direct { ordinal, .. } = destination {
            let (snapshot, current) = self.require(ordinal, false)?;
            let proof = self.current_file_feature(&snapshot, &current)?;
            let scope = file_scope(&snapshot, &current, snapshot.head.role);
            (
                ImportTarget::Direct(
                    FileBinding::new(draft.attachment, scope, draft.size)?,
                    proof,
                ),
                FileChange::Direct(Change::ReserveImport {
                    context: ordinal,
                    object: draft.object,
                    attachment: draft.attachment,
                    size: draft.size,
                }),
            )
        } else {
            let id = destination.room().context("Назначение файла недоступно")?;
            let head = self
                .repository
                .group_record(id)?
                .context("Переписка недоступна")?
                .head;
            let (scope, audience) = self.group_file_scope(id, head)?;
            (
                ImportTarget::Room(
                    GroupFileBinding::new(draft.attachment, scope, draft.size)?,
                    audience,
                ),
                FileChange::Room(GroupChange::Reserve(GroupCopy {
                    object: draft.object,
                    attachment: draft.attachment,
                    scope,
                    size: draft.size,
                    revision: draft.revision,
                    state: GroupState::Importing,
                })),
            )
        };
        let source_object = file.object();
        let source_lease = self.file_read_lease(source_object)?;
        let source_stop = self.copy_cancellation(source_object)?;
        let destination_lease = self.file_read_lease(draft.object)?;
        let destination_stop = self.copy_cancellation(draft.object)?;
        let prepared = Prepared {
            capture,
            request,
            source,
            destination,
            expires: None,
            preview_version: None,
            reply: false,
            content: Content::File {
                name: file.metadata().name().into(),
                digest: file.digest(),
                draft,
            },
        };
        self.change_forward(
            revision,
            ForwardChange::Prepare {
                prepared,
                reserve: Some(reserve),
            },
        )?;
        let owned_revision = revision.checked_add(1).context("Ревизия подготовки")?;
        let job = io.submit(move |store, stop| {
            let _readers = (source_lease, destination_lease);
            let cancelled = || {
                stop.load(Ordering::Acquire)
                    || source_stop.load(Ordering::Acquire)
                    || destination_stop.load(Ordering::Acquire)
            };
            ensure!(!cancelled(), "Подготовка отменена");
            store.reserve_object(draft.object)?;
            Ok(match target {
                ImportTarget::Direct(binding, proof) => {
                    let descriptor = file.reimport(store, draft.object, binding, cancelled)?;
                    let file = db::HistoryAttachment::from_event(&FileEvent1 {
                        descriptor,
                        feature_proof: proof,
                    })?;
                    FileChange::Direct(Change::FinishImport {
                        object: draft.object,
                        revision: draft.revision,
                        file,
                    })
                }
                ImportTarget::Room(binding, audience) => {
                    let descriptor = file.reimport(store, draft.object, binding, cancelled)?;
                    let file = FileRecord::new(audience, &descriptor)?;
                    FileChange::Room(GroupChange::Ready {
                        object: draft.object,
                        revision: draft.revision,
                        file,
                    })
                }
            })
        });
        match job {
            Ok(result) => {
                self.files
                    .as_mut()
                    .context("File worker")?
                    .pending
                    .push(Pending::ForwardImport {
                        revision: owned_revision,
                        object: draft.object,
                        result,
                    })
            }
            Err(error) => {
                self.cancel_forward_file(
                    owned_revision,
                    destination,
                    draft,
                    Some(PreparationError::WorkerBusy),
                )?;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn finish_forward_file(
        &mut self,
        revision: u64,
        object: Id,
        outcome: Result<FileChange>,
    ) -> Result<&'static str> {
        let slot = self.repository.forwarding_slot()?;
        if let Phase::Retiring {
            destination, draft, ..
        } = slot.phase
            && draft.object == object
        {
            self.remove_forward_file(slot.revision, destination, draft)?;
            return Ok("cancelled");
        }
        let Phase::Prepared(prepared) = slot.phase else {
            return Ok("cancelled");
        };
        let Content::File { draft, .. } = prepared.content else {
            return Ok("cancelled");
        };
        if slot.revision != revision || draft.object != object {
            return Ok("cancelled");
        }
        let ready = outcome.and_then(|file| {
            self.change_forward(
                revision,
                ForwardChange::Finish {
                    file,
                    expires: super::super::forwarding::forward_deadline()?,
                },
            )
        });
        if ready.is_err() {
            if !self.repository.requires_reopen() {
                self.cancel_forward_file(
                    revision,
                    prepared.destination,
                    draft,
                    Some(PreparationError::FileUnavailable),
                )?;
            }
            ready?;
        }
        Ok("ready")
    }

    pub(in crate::ordered_dialog::runtime2) fn cancel_forward_file(
        &mut self,
        revision: u64,
        destination: Destination,
        draft: FileDraft,
        error: Option<PreparationError>,
    ) -> Result<()> {
        let (object, old) = (draft.object, draft.revision);
        let file = if destination.room().is_some() {
            FileChange::Room(GroupChange::Retire {
                object,
                revision: old,
            })
        } else {
            FileChange::Direct(Change::Retire {
                object,
                revision: old,
            })
        };
        self.change_forward(
            revision,
            ForwardChange::Cancel {
                file: Some(file),
                error,
            },
        )?;
        self.copy_cancellation(object)?
            .store(true, Ordering::Release);
        let mut retired = draft;
        retired.revision = old.checked_add(1).context("Ревизия файла")?;
        self.remove_forward_file(
            revision.checked_add(1).context("Ревизия пересылки")?,
            destination,
            retired,
        )
    }

    pub(in crate::ordered_dialog::runtime2) fn remove_forward_file(
        &mut self,
        revision: u64,
        destination: Destination,
        draft: FileDraft,
    ) -> Result<()> {
        let files = self.files.as_ref().context("File worker")?;
        if self.file_has_reader(draft.object)
            || files.pending.iter().any(|job| match job {
                Pending::ForwardImport { object, .. } => *object == draft.object,
                Pending::ForwardRemove { draft: old, .. } => old.object == draft.object,
                _ => false,
            })
        {
            return Ok(());
        }
        let outcome = if files.pending.len() >= 4 {
            Err(anyhow::anyhow!("Очередь файлов занята"))
        } else {
            let io = self.file_io()?;
            io.submit(move |store, _| Ok(store.remove_owned(draft.object, draft.size)?))
        };
        match outcome {
            Ok(result) => {
                self.files
                    .as_mut()
                    .context("File worker")?
                    .pending
                    .push(Pending::ForwardRemove {
                        revision,
                        destination,
                        draft,
                        result,
                    })
            }
            Err(error) => {
                self.finish_forward_remove(revision, destination, draft, Err(error))?;
            }
        }
        Ok(())
    }

    pub(super) fn finish_forward_remove(
        &mut self,
        revision: u64,
        destination: Destination,
        draft: FileDraft,
        result: Result<()>,
    ) -> Result<&'static str> {
        let (object, file_revision) = (draft.object, draft.revision);
        let failed = result.is_err();
        let file = if destination.room().is_some() {
            FileChange::Room(GroupChange::Removed {
                object,
                revision: file_revision,
                cleanup_failed: failed,
            })
        } else {
            FileChange::Direct(Change::Removed {
                object,
                revision: file_revision,
            })
        };
        self.change_forward(revision, ForwardChange::Removed { file, failed })?;
        if !failed && let Some(files) = self.files.as_mut() {
            files.copies_in_io.remove(&object);
            files.readers.remove(&object);
        }
        Ok(if failed { "remove-cleanup" } else { "removed" })
    }

    pub(in crate::ordered_dialog::runtime2) fn recover_forward_import(
        &mut self,
        slot: &db::forwarding::Slot,
    ) -> Result<bool> {
        let Phase::Prepared(prepared) = &slot.phase else {
            return Ok(false);
        };
        let Content::File { draft, .. } = prepared.content else {
            return Ok(false);
        };
        if prepared.expires.is_none() && self.files.as_ref().is_some_and(|files| {
            !files.pending.iter().any(|job| matches!(job, Pending::ForwardImport { object, .. } if *object == draft.object))
        }) {
            self.cancel_forward_file(slot.revision, prepared.destination, draft, Some(PreparationError::Interrupted))?;
            return Ok(true);
        }
        Ok(false)
    }
}
