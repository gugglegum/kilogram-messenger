//! Account-owned catalogue and exact IO transitions. Ciphertext only enters the
//! readable store after the joined worker and repository agree on the lease.

use super::*;
use crate::local_save::ExportObservation;
use kilogram_protocol::attachments_v1::{CHUNK_SIZE, MAX_CHUNKS, MAX_SIZE, SEALED_OVERHEAD};
use serde::{Deserialize, Serialize};

pub(super) const CAPACITY: usize = 256 * 1024;
const QUOTA: u64 = 1024 * 1024 * 1024;
const UNIT: u64 = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub enum AttachmentState {
    Importing,
    Ready(HistoryAttachment),
    Outgoing {
        request: [u8; 16],
    },
    Downloading {
        event: Id,
        manifest: bool,
        chunks: [u64; 8],
        paused: bool,
    },
    Verified {
        event: Id,
    },
    Retiring,
    DownloadBlocked {
        event: Id,
        manifest: bool,
        chunks: [u64; 8],
        reason: DownloadProblem,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum DownloadProblem {
    Unavailable,
    Storage,
    Cleanup,
    Integrity,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AttachmentCopy {
    pub object: Id,
    pub context: u8,
    pub attachment: Id,
    pub size: u64,
    pub revision: u64,
    pub state: AttachmentState,
    pub verified_peer: Option<Vec<u8>>,
    pub verification_reported: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ExportResult {
    Pending,
    Saved,
    Refused,
    Unknown,
    Conflict,
    Cancelled,
    WithCleanup {
        primary: ExportIssue,
        temporary_name: Option<String>,
        os_error: Option<i32>,
    },
    // Keep the earlier postcard discriminants and record layout readable.
    TrackedPending(ExportContent),
    TrackedConflict(ExportContent),
    Recovery {
        content: ExportContent,
        issue: ExportIssue,
        observation: ExportObservation,
        cleanup: bool,
        os_error: Option<i32>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExportContent {
    pub revision: u64,
    pub size: u64,
    pub digest: Id,
    pub owned_temporary: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ExportIssue {
    Unknown,
    Refused,
    Conflict,
    Cancelled,
}

impl ExportResult {
    pub fn pending(&self) -> bool {
        matches!(self, Self::Pending | Self::TrackedPending(_))
    }

    pub fn requires_review(&self) -> bool {
        matches!(self, Self::Unknown | Self::WithCleanup { .. } | Self::Recovery { .. })
    }

    fn settled(&self) -> bool {
        !self.pending() && !self.requires_review()
    }
}

fn unconfirmed(content: ExportContent, issue: ExportIssue, cleanup: bool, os_error: Option<i32>) -> ExportResult {
    ExportResult::Recovery {
        content,
        issue,
        observation: ExportObservation::Unchecked,
        cleanup,
        os_error,
    }
}

pub struct ExportReview {
    pub id: Id,
    pub destination: String,
    pub result: ExportResult,
    pub orphaned: bool,
}

pub struct ExportOperation {
    pub object: Id,
    pub destination: String,
    pub result: ExportResult,
}

#[derive(Clone, Serialize, Deserialize)]
struct Export {
    id: Id,
    object: Id,
    destination: String,
    replace: bool,
    result: ExportResult,
}

#[derive(Clone, Serialize)]
pub enum AttachmentChange {
    SaveFeature {
        context: u8,
        id: Id,
        proof: Vec<u8>,
    },
    ReserveImport {
        context: u8,
        object: Id,
        attachment: Id,
        size: u64,
    },
    FinishImport {
        object: Id,
        revision: u64,
        file: HistoryAttachment,
    },
    BeginDownload {
        context: u8,
        object: Id,
        event: Id,
    },
    DownloadPause {
        object: Id,
        revision: u64,
        paused: bool,
    },
    ManifestStored {
        object: Id,
        revision: u64,
    },
    ChunkStored {
        object: Id,
        revision: u64,
        index: usize,
    },
    Verified {
        object: Id,
        revision: u64,
    },
    PeerVerified {
        object: Id,
        revision: u64,
        proof: Vec<u8>,
    },
    VerificationReported {
        object: Id,
        revision: u64,
    },
    BeginExport {
        object: Id,
        revision: u64,
        id: Id,
        destination: String,
        replace: bool,
    },
    FinishExport {
        id: Id,
        result: ExportResult,
    },
    Retire {
        object: Id,
        revision: u64,
    },
    Removed {
        object: Id,
        revision: u64,
    },
    AcknowledgeExport {
        context: u8,
        id: Id,
        manual: bool,
    },
    RecoverExports,
    BlockDownload {
        object: Id,
        revision: u64,
        reason: DownloadProblem,
    },
    #[cfg(test)]
    SeedVerifiedCopy {
        context: u8,
        object: Id,
    },
    #[cfg(test)]
    DetachLegacyCopy {
        object: Id,
    },
    SaveGroupFeature {
        context: u8,
        proof: Vec<u8>,
    },
    AcknowledgeGroupExport {
        group: Id,
        id: Id,
        manual: bool,
    },
    BeginGroupReplace {
        object: Id,
        revision: u64,
        id: Id,
        conflict: Id,
        destination: String,
    },
    SaveChannelFeature { context: u8, proof: Vec<u8> },
    SaveRevisionFeature { context: u8, proof: Vec<u8> },
    BeginTrackedExport {
        object: Id,
        id: Id,
        destination: String,
        replace: bool,
        conflict: Option<Id>,
        content: ExportContent,
    },
    ExportTemporaryCreated { id: Id },
    ExportObserved {
        id: Id,
        observation: ExportObservation,
        discarded: bool,
        discard_failed: bool,
        discard_error: Option<i32>,
    },
    SaveReplyFeature { context: u8, proof: Vec<u8> },
    SaveReactionFeature { context: u8, proof: Vec<u8> },
    SaveDirectFeatures { context: u8, id: Id, proofs: [Vec<u8>; 4] },
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Catalogue {
    pub(super) copies: Vec<AttachmentCopy>,
    exports: Vec<Export>,
}

fn catalogue_key() -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Account,
        *blake3::hash(b"kg:attachment-catalogue/v1\0").as_bytes(),
    )
}

fn proof_key(c: u8, proof: Id) -> Result<Key> {
    key(c, &[b"attachment-proof/v1/", proof.as_slice()].concat())
}

fn count(size: u64) -> usize {
    size.div_ceil(CHUNK_SIZE as u64) as usize
}

fn charge(size: u64) -> u64 {
    let tail = size % CHUNK_SIZE as u64;
    let full = size / CHUNK_SIZE as u64;
    full * (CHUNK_SIZE as u64 + SEALED_OVERHEAD as u64).next_multiple_of(UNIT)
        + if tail == 0 {
            0
        } else {
            (tail + SEALED_OVERHEAD as u64).next_multiple_of(UNIT)
        }
        + 2 * UNIT
}

impl Catalogue {
    pub(super) fn has_exports(&self, object: Id) -> bool {
        self.exports.iter().any(|export| export.object == object)
    }

    pub(super) fn check_group_copies(&self, copies: &[group_attachments::Copy]) -> Result<()> {
        use group_attachments::State;
        if self.copies.len() + copies.len() > 64 {
            return Err(Error::Quota);
        }
        let mut objects: std::collections::BTreeSet<_> = self.copies.iter().map(|copy| copy.object).collect();
        let mut attachments: std::collections::BTreeSet<_> = self.copies.iter().map(|copy| copy.attachment).collect();
        let mut count_by_group = std::collections::BTreeMap::<Id, (usize, usize)>::new();
        let mut charged: u64 = self.copies.iter().map(|copy| charge(copy.size)).sum();
        for copy in copies {
            if copy.size > MAX_SIZE || copy.revision == 0
                || !objects.insert(copy.object) || !attachments.insert(copy.attachment)
            {
                return Err(Error::Conflict);
            }
            charged += charge(copy.size);
            let (imports, downloads) = count_by_group.entry(copy.scope.group).or_default();
            *imports += usize::from(matches!(copy.state, State::Importing | State::Ready));
            *downloads += usize::from(matches!(copy.state, State::Download(_)));
            if charged > QUOTA || *imports > 2 || *downloads > 2 {
                return Err(Error::Quota);
            }
        }
        Ok(())
    }

    fn check(&self, root: &Root) -> Result<()> {
        if self.copies.len() > 64 || self.exports.len() > 64 {
            return Err(Error::Quota);
        }
        let mut objects = BTreeSet::new();
        let mut attachments = BTreeSet::new();
        let mut charged = 0;
        for copy in &self.copies {
            root.context_id(copy.context)?;
            if copy.size > MAX_SIZE
                || copy.revision == 0
                || !objects.insert(copy.object)
                || !attachments.insert(copy.attachment)
            {
                return Err(Error::Conflict);
            }
            charged += charge(copy.size);
        }
        if charged > QUOTA {
            return Err(Error::Quota);
        }
        for importing in [true, false] {
            let mut active = [0; contacts::MAX_RELATIONSHIPS];
            for copy in &self.copies {
                let tracked = if importing {
                    matches!(
                        copy.state,
                        AttachmentState::Importing | AttachmentState::Ready(_)
                    )
                } else {
                    matches!(
                        copy.state,
                        AttachmentState::Downloading { .. }
                            | AttachmentState::DownloadBlocked { .. }
                    )
                };
                if tracked {
                    let lane = super::scoped_context_index(copy.context)
                        .unwrap_or_else(|| usize::from(copy.context));
                    *active.get_mut(lane / 2).ok_or(Error::OwnerMismatch)? += 1;
                }
            }
            if active.iter().any(|total| *total > 2) {
                return Err(Error::Quota);
            }
        }
        Ok(())
    }

    fn exact(&mut self, object: Id, revision: u64) -> Result<&mut AttachmentCopy> {
        let copy = self
            .copies
            .iter_mut()
            .find(|copy| copy.object == object)
            .ok_or(Error::Conflict)?;
        if copy.revision != revision {
            return Err(Error::StaleGeneration);
        }
        copy.revision = revision
            .checked_add(1)
            .ok_or(Error::Bound("attachment revision"))?;
        Ok(copy)
    }
}

impl<N: ReadableTable<&'static [u8], &'static [u8]>, V: ReadableTable<&'static [u8], &'static [u8]>>
    Work<'_, N, V>
{
    pub(super) fn archived_export_review(&mut self, object: Id) -> Result<Option<(Id, String)>> {
        Ok(self.attachment_catalogue()?.exports.into_iter().find(|export| export.object == object)
            .map(|export| (export.id, export.destination)))
    }

    pub(super) fn attachment_catalogue(&mut self) -> Result<Catalogue> {
        if !self.root.layout.supports_attachments() {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let value = self
            .get(catalogue_key()?)?
            .ok_or(Error::Integrity("attachment catalogue missing"))?;
        let catalogue: Catalogue = runtime2::unpack(&value, CAPACITY)?;
        catalogue.check(&self.root)?;
        Ok(catalogue)
    }

    fn save_attachment_catalogue(&mut self, catalogue: &Catalogue) -> Result<()> {
        catalogue.check(&self.root)?;
        self.group_file_quota(catalogue)?;
        let raw = runtime2::packed(catalogue, CAPACITY)?;
        self.put(catalogue_key()?, &raw, (CAPACITY - raw.len()) as u64, false)
    }

    pub(super) fn initialize_attachment_catalogue(&mut self) -> Result<()> {
        if self.get(catalogue_key()?)?.is_some() {
            return Err(Error::Integrity("existing attachment catalogue"));
        }
        self.save_attachment_catalogue(&Catalogue::default())
    }

    fn save_file_feature(&mut self, context: u8, id: Id, proof: Vec<u8>) -> Result<()> {
        if proof.len() > 1024 || id == [0; 32] {
            return Err(Error::Bound("attachment feature proof"));
        }
        let record = proof_key(context, id)?;
        if let Some(old) = self.get(record)? {
            if old != proof {
                return Err(Error::Conflict);
            }
        } else {
            self.put(record, &proof, 0, false)?;
        }
        self.put(key(context, b"attachment-current-proof/v1")?, &id, 0, false)
    }

    pub(super) fn apply_attachment_change(&mut self, change: AttachmentChange) -> Result<()> {
        let mut catalogue = self.attachment_catalogue()?;
        let mut tracked = None;
        let change = match change {
            AttachmentChange::BeginTrackedExport { object, id, destination, replace, conflict, content } => {
                if content.owned_temporary || content.size > MAX_SIZE || replace != conflict.is_some() {
                    return Err(Error::Conflict);
                }
                if let Some(conflict) = conflict {
                    let position = catalogue.exports.iter().position(|row| row.id == conflict
                        && row.object == object && row.destination == destination && !row.replace
                        && matches!(&row.result, ExportResult::TrackedConflict(previous)
                            if previous.revision.checked_add(1) == Some(content.revision)
                                && previous.size == content.size && previous.digest == content.digest))
                        .ok_or(Error::Conflict)?;
                    catalogue.exports.remove(position);
                } else {
                    // A fresh picker selection supersedes the older choice for this copy.
                    catalogue.exports.retain(|row| row.object != object
                        || !matches!(row.result, ExportResult::TrackedConflict(_)));
                }
                let revision = content.revision;
                tracked = Some(content);
                AttachmentChange::BeginExport { object, revision, id, destination, replace }
            }
            AttachmentChange::BeginGroupReplace { object, revision, id, conflict, destination } => {
                let position = catalogue.exports.iter().position(|row| row.id == conflict
                    && row.object == object && row.destination == destination && !row.replace
                    && row.result == ExportResult::Conflict).ok_or(Error::Conflict)?;
                if self.group_export_owner(object)?.is_none() {
                    return Err(Error::Conflict);
                }
                catalogue.exports.remove(position);
                AttachmentChange::BeginExport { object, revision, id, destination, replace: true }
            }
            other => other,
        };
        match change {
            AttachmentChange::BeginGroupReplace { .. } | AttachmentChange::BeginTrackedExport { .. } => unreachable!(),
            AttachmentChange::SaveGroupFeature { context, proof } => {
                if !self.root.layout.supports_group_files() || context % 2 != 0 || proof.len() > 1024 {
                    return Err(Error::Conflict);
                }
                return self.put(key(context, b"group-attachment-proof/v1")?, &proof, 0, false);
            }
            AttachmentChange::SaveChannelFeature { context, proof } => {
                if !self.root.layout.supports_channels() || context % 2 != 0
                    || proof.is_empty() || proof.len() > 1024
                {
                    return Err(Error::Conflict);
                }
                return self.put(key(context, b"channel-proof/v1")?, &proof, 0, false);
            }
            AttachmentChange::SaveRevisionFeature { context, proof } => {
                if !self.root.layout.supports_revisions() || proof.is_empty() || proof.len() > 1024 {
                    return Err(Error::Conflict);
                }
                return self.put(key(context, b"revision-proof/v1")?, &proof, 0, false);
            }
            AttachmentChange::SaveReplyFeature { context, proof } => {
                if !self.root.layout.replies() || proof.is_empty() || proof.len() > 1024 {
                    return Err(Error::Conflict);
                }
                return self.put(key(context, b"reply-proof/v1")?, &proof, 0, false);
            }
            AttachmentChange::SaveReactionFeature { context, proof } => {
                if !self.root.layout.reactions() || proof.is_empty() || proof.len() > 1024 {
                    return Err(Error::Conflict);
                }
                return self.put(key(context, b"reaction-proof/v1")?, &proof, 0, false);
            }
            AttachmentChange::SaveFeature { context, id, proof } => {
                return self.save_file_feature(context, id, proof);
            }
            AttachmentChange::SaveDirectFeatures { context, id, proofs } => {
                if context % 2 == 0 || !self.root.layout.supports_revisions()
                    || !self.root.layout.replies() || !self.root.layout.reactions()
                    || proofs.iter().any(|proof| proof.is_empty() || proof.len() > 1024)
                {
                    return Err(Error::Conflict);
                }
                // One account transaction. The original, separately readable
                // proof records and the immutable Direct proof ID stay intact.
                let [revision, reply, reaction, file] = proofs;
                self.put(key(context, b"revision-proof/v1")?, &revision, 0, false)?;
                self.put(key(context, b"reply-proof/v1")?, &reply, 0, false)?;
                self.put(key(context, b"reaction-proof/v1")?, &reaction, 0, false)?;
                return self.save_file_feature(context, id, file);
            }
            AttachmentChange::ReserveImport {
                context,
                object,
                attachment,
                size,
            } => {
                if self
                    .get(key(context, b"attachment-current-proof/v1")?)?
                    .is_none()
                {
                    return Err(Error::PolicyRejected("file support not enabled"));
                }
                catalogue.copies.push(AttachmentCopy {
                    object,
                    context,
                    attachment,
                    size,
                    revision: 1,
                    state: AttachmentState::Importing,
                    verified_peer: None,
                    verification_reported: false,
                });
            }
            AttachmentChange::FinishImport {
                object,
                revision,
                file,
            } => {
                let copy = catalogue.exact(object, revision)?;
                let descriptor = file.event(self.root.context_id(copy.context)?)?.descriptor;
                if !matches!(copy.state, AttachmentState::Importing)
                    || descriptor.attachment_id != copy.attachment
                    || descriptor.metadata.size() != copy.size
                {
                    return Err(Error::Conflict);
                }
                copy.state = AttachmentState::Ready(file);
            }
            AttachmentChange::BeginDownload {
                context,
                object,
                event,
            } => {
                let context_id = self.root.context_id(context)?;
                let file = self
                    .history_file(context, event)?
                    .ok_or(Error::Conflict)?
                    .event(context_id)?;
                catalogue.copies.push(AttachmentCopy {
                    object,
                    context,
                    attachment: file.descriptor.attachment_id,
                    size: file.descriptor.metadata.size(),
                    revision: 1,
                    state: AttachmentState::Downloading {
                        event,
                        manifest: false,
                        chunks: [0; 8],
                        paused: false,
                    },
                    verified_peer: None,
                    verification_reported: false,
                });
            }
            AttachmentChange::DownloadPause {
                object,
                revision,
                paused,
            } => {
                let copy = catalogue.exact(object, revision)?;
                match &mut copy.state {
                    AttachmentState::Downloading { paused: state, .. } => *state = paused,
                    AttachmentState::DownloadBlocked {
                        event,
                        manifest,
                        chunks,
                        ..
                    } if !paused => {
                        copy.state = AttachmentState::Downloading {
                            event: *event,
                            manifest: *manifest,
                            chunks: *chunks,
                            paused,
                        };
                    }
                    _ => return Err(Error::Conflict),
                }
            }
            AttachmentChange::BlockDownload {
                object,
                revision,
                reason,
            } => {
                let copy = catalogue.exact(object, revision)?;
                let AttachmentState::Downloading {
                    event,
                    manifest,
                    chunks,
                    paused: false,
                } = copy.state
                else {
                    return Err(Error::Conflict);
                };
                copy.state = AttachmentState::DownloadBlocked {
                    event,
                    manifest,
                    chunks,
                    reason,
                };
            }
            AttachmentChange::ManifestStored { object, revision } => {
                let copy = catalogue.exact(object, revision)?;
                let AttachmentState::Downloading {
                    manifest,
                    paused: false,
                    ..
                } = &mut copy.state
                else {
                    return Err(Error::Conflict);
                };
                *manifest = true;
            }
            AttachmentChange::ChunkStored {
                object,
                revision,
                index,
            } => {
                let copy = catalogue.exact(object, revision)?;
                let AttachmentState::Downloading {
                    manifest: true,
                    chunks,
                    paused: false,
                    ..
                } = &mut copy.state
                else {
                    return Err(Error::Conflict);
                };
                if index >= count(copy.size) {
                    return Err(Error::Bound("attachment chunk index"));
                }
                chunks[index / 64] |= 1 << (index % 64);
            }
            AttachmentChange::Verified { object, revision } => {
                let copy = catalogue.exact(object, revision)?;
                let AttachmentState::Downloading {
                    event,
                    manifest: true,
                    chunks,
                    paused: false,
                } = &copy.state
                else {
                    return Err(Error::Conflict);
                };
                if (0..count(copy.size).min(MAX_CHUNKS))
                    .any(|index| chunks[index / 64] & (1 << (index % 64)) == 0)
                {
                    return Err(Error::Conflict);
                }
                copy.state = AttachmentState::Verified { event: *event };
            }
            AttachmentChange::PeerVerified {
                object,
                revision,
                proof,
            } => {
                let copy = catalogue.exact(object, revision)?;
                if !matches!(copy.state, AttachmentState::Outgoing { .. }) || proof.len() > 1024 {
                    return Err(Error::Conflict);
                }
                if copy.verified_peer.is_none() {
                    copy.verified_peer = Some(proof);
                }
            }
            AttachmentChange::VerificationReported { object, revision } => {
                let copy = catalogue.exact(object, revision)?;
                if !matches!(copy.state, AttachmentState::Verified { .. }) {
                    return Err(Error::Conflict);
                }
                copy.verification_reported = true;
            }
            AttachmentChange::BeginExport {
                object,
                revision,
                id,
                destination,
                replace,
            } => {
                if destination.is_empty()
                    || destination.len() > 4096
                    || catalogue.exports.iter().any(|record| record.id == id)
                {
                    return Err(Error::Conflict);
                }
                if catalogue.exports.iter().any(|export| {
                    !export.result.settled()
                        && (export.object == object || export.destination == destination)
                }) {
                    return Err(Error::PolicyRejected("Resolve the previous export first"));
                }
                let size = if catalogue.copies.iter().any(|copy| copy.object == object) {
                    let copy = catalogue.exact(object, revision)?;
                    if !matches!(
                        copy.state,
                        AttachmentState::Verified { .. } | AttachmentState::Outgoing { .. }
                    ) {
                        return Err(Error::Conflict);
                    }
                    copy.size
                } else {
                    self.prepare_group_export(object, revision)?
                };
                if tracked.as_ref().is_some_and(|content| content.size != size) {
                    return Err(Error::Conflict);
                }
                catalogue.exports.push(Export {
                    id,
                    object,
                    destination,
                    replace,
                    result: tracked.map_or(ExportResult::Pending, ExportResult::TrackedPending),
                });
            }
            AttachmentChange::ExportTemporaryCreated { id } => {
                let export = catalogue.exports.iter_mut().find(|row| row.id == id).ok_or(Error::Conflict)?;
                let ExportResult::TrackedPending(content) = &mut export.result else {
                    return Err(Error::Conflict);
                };
                content.owned_temporary = true;
            }
            AttachmentChange::FinishExport { id, result } => {
                let export = catalogue
                    .exports
                    .iter_mut()
                    .find(|record| record.id == id)
                    .ok_or(Error::Conflict)?;
                if !export.result.pending() || result.pending()
                    || matches!(result, ExportResult::TrackedConflict(_) | ExportResult::Recovery { .. }) {
                    return Err(Error::Conflict);
                }
                if let ExportResult::WithCleanup {
                    temporary_name: Some(name),
                    ..
                } = &result
                    && (name.is_empty()
                        || name.len() > 255
                        || name.contains(['/', '\\', ':', '\0'])
                        || matches!(name.as_str(), "." | ".."))
                {
                    return Err(Error::Bound("export temporary name"));
                }
                export.result = match (&export.result, result) {
                    (ExportResult::TrackedPending(content), ExportResult::Unknown) =>
                        unconfirmed(content.clone(), ExportIssue::Unknown, false, None),
                    (ExportResult::TrackedPending(content), ExportResult::WithCleanup {
                        primary, temporary_name, os_error,
                    }) => {
                        let mut content = content.clone();
                        content.owned_temporary |= temporary_name.as_deref() == Some(
                            crate::local_save::export_temporary_name(id).as_str());
                        unconfirmed(content, primary, true, os_error)
                    }
                    (ExportResult::TrackedPending(content), ExportResult::Conflict) =>
                        ExportResult::TrackedConflict(content.clone()),
                    (_, result) => result,
                };
            }
            AttachmentChange::ExportObserved { id, observation, discarded, discard_failed, discard_error } => {
                let export = catalogue.exports.iter_mut().find(|row| row.id == id).ok_or(Error::Conflict)?;
                if let ExportResult::TrackedPending(content) = &export.result {
                    export.result = unconfirmed(content.clone(), ExportIssue::Unknown, false, None);
                }
                let ExportResult::Recovery { content, observation: last, cleanup, os_error, .. } =
                    &mut export.result else { return Err(Error::Conflict) };
                *last = observation;
                if discarded {
                    if !content.owned_temporary { return Err(Error::Conflict); }
                    content.owned_temporary = false;
                    *cleanup = false;
                    *os_error = None;
                } else if discard_failed {
                    *cleanup = true;
                    *os_error = discard_error;
                }
            }
            AttachmentChange::AcknowledgeExport {
                context,
                id,
                manual,
            } => {
                let Some(index) = catalogue.exports.iter().position(|export| export.id == id)
                else {
                    return Ok(());
                };
                let export = &catalogue.exports[index];
                if self.group_export_owner(export.object)?.is_some() {
                    return Err(Error::Conflict);
                }
                let owner = catalogue
                    .copies
                    .iter()
                    .find(|copy| copy.object == export.object);
                self.root.context_id(context)?;
                if !owner.map_or(manual, |copy| copy.context == context)
                    || !(if manual {
                        export.result.requires_review()
                    } else {
                        export.result.settled()
                    })
                {
                    return Err(Error::Conflict);
                }
                catalogue.exports.remove(index);
            }
            AttachmentChange::AcknowledgeGroupExport { group, id, manual } => {
                let Some(index) = catalogue.exports.iter().position(|export| export.id == id) else {
                    return Ok(());
                };
                let export = &catalogue.exports[index];
                if self.group_export_owner(export.object)? != Some(group)
                    || !(if manual { export.result.requires_review() } else { export.result.settled() })
                {
                    return Err(Error::Conflict);
                }
                catalogue.exports.remove(index);
            }
            AttachmentChange::RecoverExports => {
                catalogue.exports.retain(|export| !export.result.settled());
                for export in &mut catalogue.exports {
                    match &export.result {
                        ExportResult::Pending => export.result = ExportResult::Unknown,
                        ExportResult::TrackedPending(content) =>
                            export.result = unconfirmed(content.clone(), ExportIssue::Unknown, false, None),
                        _ => (),
                    }
                }
            }
            #[cfg(test)]
            AttachmentChange::SeedVerifiedCopy { context, object } => {
                catalogue.copies.push(AttachmentCopy {
                    object,
                    context,
                    attachment: object,
                    size: 0,
                    revision: 1,
                    state: AttachmentState::Verified { event: object },
                    verified_peer: None,
                    verification_reported: false,
                });
            }
            #[cfg(test)]
            AttachmentChange::DetachLegacyCopy { object } => {
                catalogue.copies.retain(|copy| copy.object != object);
            }
            AttachmentChange::Retire { object, revision } => {
                catalogue.exports.retain(|export| export.object != object
                    || !matches!(export.result, ExportResult::TrackedConflict(_)));
                if catalogue
                    .exports
                    .iter()
                    .any(|export| export.object == object)
                {
                    return Err(Error::Conflict);
                }
                let copy = catalogue.exact(object, revision)?;
                copy.state = AttachmentState::Retiring;
            }
            AttachmentChange::Removed { object, revision } => {
                let copy = catalogue.exact(object, revision)?;
                if !matches!(copy.state, AttachmentState::Retiring) {
                    return Err(Error::Conflict);
                }
                catalogue.copies.retain(|copy| copy.object != object);
            }
        }
        self.save_attachment_catalogue(&catalogue)
    }

    pub(super) fn check_forward_direct_file(
        &mut self,
        c: u8,
        draft: super::forwarding::FileDraft,
        file: &HistoryAttachment,
    ) -> Result<Id> {
        let mut catalogue = self.attachment_catalogue()?;
        let copy = catalogue.exact(draft.object, draft.revision)?;
        let AttachmentState::Ready(ready) = &copy.state else { return Err(Error::Conflict) };
        let context = self.root.context_id(c)?;
        let descriptor = file.event(context)?.descriptor;
        if copy.context != c || copy.attachment != draft.attachment || descriptor.attachment_id != draft.attachment
            || descriptor.digest().ok() != ready.event(context)?.descriptor.digest().ok()
        {
            return Err(Error::Conflict);
        }
        descriptor.digest().map_err(|_| Error::Conflict)
    }

    pub(super) fn ordinary_file_object(&mut self, c: u8, file: &HistoryAttachment) -> Result<Option<Id>> {
        let attachment = file.event(self.root.context_id(c)?)?.descriptor.attachment_id;
        Ok(self.attachment_catalogue()?.copies.into_iter()
            .find(|copy| copy.context == c && copy.attachment == attachment)
            .map(|copy| copy.object))
    }

    pub(super) fn consume_file_draft(
        &mut self,
        c: u8,
        request: [u8; 16],
        file: &HistoryAttachment,
    ) -> Result<()> {
        let event = file.event(self.root.context_id(c)?)?;
        let mut catalogue = self.attachment_catalogue()?;
        let copy = catalogue
            .copies
            .iter_mut()
            .find(|copy| copy.context == c && copy.attachment == event.descriptor.attachment_id)
            .ok_or(Error::Conflict)?;
        match &copy.state {
            AttachmentState::Outgoing { request: old } if *old == request => return Ok(()),
            AttachmentState::Ready(ready) => {
                let original = ready.event(self.root.context_id(c)?)?;
                if original.descriptor.digest().map_err(|_| Error::Conflict)?
                    != event.descriptor.digest().map_err(|_| Error::Conflict)?
                {
                    return Err(Error::Conflict);
                }
            }
            _ => return Err(Error::Conflict),
        }
        copy.revision = copy
            .revision
            .checked_add(1)
            .ok_or(Error::Bound("attachment revision"))?;
        copy.state = AttachmentState::Outgoing { request };
        self.save_attachment_catalogue(&catalogue)
    }
}

impl RuntimeRepository {
    fn read_attachment<T>(
        &self,
        read: impl FnOnce(
            &mut Work<
                '_,
                redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
                redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
            >,
        ) -> Result<T>,
    ) -> Result<T> {
        if self.store.poisoned {
            return Err(Error::ReopenRequired);
        }
        let tx = self.store.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        read(&mut Work::new(
            &nodes,
            &values,
            &self.store.crypto,
            self.store.root.clone(),
        ))
    }

    pub fn attachment_copies(&self) -> Result<Vec<AttachmentCopy>> {
        self.read_attachment(|work| Ok(work.attachment_catalogue()?.copies))
    }

    pub fn archived_export_review(&self, object: Id) -> Result<Option<(Id, String)>> {
        self.read_attachment(|work| work.archived_export_review(object))
    }

    pub fn export_result(&self, id: Id) -> Result<Option<ExportResult>> {
        Ok(self.export_operation(id)?.map(|export| export.result))
    }

    pub fn export_operation(&self, id: Id) -> Result<Option<ExportOperation>> {
        self.read_attachment(|work| {
            Ok(work
                .attachment_catalogue()?
                .exports
                .into_iter()
                .find(|export| export.id == id)
                .map(|export| ExportOperation { object: export.object, destination: export.destination, result: export.result }))
        })
    }

    pub fn attachment_export_context(&self, id: Id) -> Result<Option<u8>> {
        self.read_attachment(|work| {
            let catalogue = work.attachment_catalogue()?;
            let Some(export) = catalogue.exports.iter().find(|export| export.id == id) else {
                return Ok(None);
            };
            Ok(catalogue
                .copies
                .iter()
                .find(|copy| copy.object == export.object)
                .map(|copy| copy.context))
        })
    }

    pub fn export_recovery_needed(&self) -> Result<bool> {
        self.read_attachment(|work| {
            Ok(work
                .attachment_catalogue()?
                .exports
                .iter()
                .any(|export| !export.result.requires_review()))
        })
    }

    pub fn unresolved_exports(&self, context: u8) -> Result<Vec<ExportReview>> {
        self.read_attachment(|work| {
            let catalogue = work.attachment_catalogue()?;
            let mut rows = Vec::new();
            for export in catalogue.exports.into_iter().filter(|export| export.result.requires_review()
                || matches!(export.result, ExportResult::TrackedPending(_))) {
                    // Early profiles allowed deleting a copy with an Unknown export.
                    // Its notice is local to this account and still needs manual review.
                    let owner = catalogue
                        .copies
                        .iter()
                        .find(|copy| copy.object == export.object);
                    if owner.is_none_or(|copy| copy.context == context)
                        && work.group_export_owner(export.object)?.is_none()
                    {
                        rows.push(ExportReview {
                            id: export.id,
                            destination: export.destination,
                            result: export.result,
                            orphaned: owner.is_none(),
                        });
                    }
            }
            Ok(rows)
        })
    }

    pub fn group_export(&self, group: Id, id: Id) -> Result<Option<ExportResult>> {
        self.read_attachment(|work| {
            let catalogue = work.attachment_catalogue()?;
            let Some(export) = catalogue.exports.into_iter().find(|row| row.id == id) else {
                return Ok(None);
            };
            if work.group_export_owner(export.object)? != Some(group) {
                return Err(Error::Conflict);
            }
            Ok(Some(export.result))
        })
    }

    pub fn group_exports(&self, group: Id) -> Result<Vec<ExportReview>> {
        self.read_attachment(|work| {
            let mut rows = Vec::new();
            for export in work.attachment_catalogue()?.exports {
                if work.group_export_owner(export.object)? == Some(group) {
                    rows.push(ExportReview { id: export.id, destination: export.destination, result: export.result, orphaned: false });
                }
            }
            Ok(rows)
        })
    }

    pub fn file_feature_id(&self, context: u8) -> Result<Option<Id>> {
        if !self.store.root.layout.supports_attachments() {
            return Ok(None);
        }
        self.read_attachment(|work| {
            work.get(key(context, b"attachment-current-proof/v1")?)?
                .map(|raw| {
                    raw.as_slice()
                        .try_into()
                        .map_err(|_| Error::Integrity("file proof reference"))
                })
                .transpose()
        })
    }

    pub fn file_feature(&self, context: u8, id: Id) -> Result<Option<Vec<u8>>> {
        if !self.store.root.layout.supports_attachments() {
            return Ok(None);
        }
        self.read_attachment(|work| work.get(proof_key(context, id)?))
    }

    pub fn group_file_feature(&self, context: u8) -> Result<Option<Vec<u8>>> {
        if !self.store.root.layout.supports_group_files() {
            return Ok(None);
        }
        self.read_attachment(|work| work.get(key(context, b"group-attachment-proof/v1")?))
    }

    pub fn channel_feature(&self, context: u8) -> Result<Option<Vec<u8>>> {
        if !self.store.root.layout.supports_channels() {
            return Ok(None);
        }
        self.read_attachment(|work| work.get(key(context, b"channel-proof/v1")?))
    }

    pub fn revision_feature(&self, context: u8) -> Result<Option<Vec<u8>>> {
        if !self.store.root.layout.supports_revisions() {
            return Ok(None);
        }
        self.read_attachment(|work| work.get(key(context, b"revision-proof/v1")?))
    }

    pub fn reply_feature(&self, context: u8) -> Result<Option<Vec<u8>>> {
        if !self.store.root.layout.replies() { return Ok(None); }
        self.read_attachment(|work| work.get(key(context, b"reply-proof/v1")?))
    }

    pub fn reaction_feature(&self, context: u8) -> Result<Option<Vec<u8>>> {
        if !self.store.root.layout.reactions() { return Ok(None); }
        self.read_attachment(|work| work.get(key(context, b"reaction-proof/v1")?))
    }
}
