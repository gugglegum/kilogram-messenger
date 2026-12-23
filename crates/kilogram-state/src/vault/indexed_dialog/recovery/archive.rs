//! A frozen index for one lane. No values are copied at the cutover. The
//! active lane obtains a different value and node address domain before it
//! can write an ordinal or runtime key present in the archive.
use super::*;
use serde::{Deserialize, Serialize};

const ARCHIVES: usize = 3;
const ARCHIVE_BYTES: usize = 32 * 1024;
const LEGACY_ARCHIVE_BYTES: usize = 512;

// The legacy address remains in the permanently frozen original slot.
// Keep only its exact local binding; no state, history, file or key is copied.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
struct LegacyArchive {
    sequence: u64,
    card: Id,
    wire: [Id; 2],
    epochs: [Id; 2],
}

fn legacy_archive_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS { return Err(Error::OwnerMismatch); }
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery legacy archive/v1", &[slot]))
}
const NAMESPACES: &[Namespace] = &[
    Namespace::Event,
    Namespace::LaneA,
    Namespace::LaneB,
    Namespace::Projection,
    Namespace::Request,
    Namespace::Queue,
    Namespace::Undelivered,
    Namespace::ReceiptA,
    Namespace::ReceiptB,
    Namespace::Pending,
    Namespace::SeenA,
    Namespace::SeenB,
    Namespace::Auth,
    Namespace::Control,
    Namespace::Current,
    Namespace::Native,
    Namespace::Credit,
    Namespace::Admission,
    Namespace::Runtime,
    Namespace::ScopedAuthor,
];

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
struct ArchivedSummary {
    digest: Id,
    count: u64,
    used: u64,
    reserved: u64,
}

impl ArchivedSummary {
    fn capture(summary: &Summary, owner: usize) -> Result<Self> {
        if (0..types::OWNERS).any(|other| {
            other != owner && (summary.used[other] != 0 || summary.reserved[other] != 0)
        }) {
            return Err(Error::Integrity("archived recovery root has foreign owner"));
        }
        Ok(Self {
            digest: summary.digest,
            count: summary.count,
            used: summary.used[owner],
            reserved: summary.reserved[owner],
        })
    }

    fn restore(self, owner: usize) -> Result<Summary> {
        if (self.count == 0) != (self.digest == [0; 32])
            || (self.count == 0 && (self.used != 0 || self.reserved != 0))
        {
            return Err(Error::Integrity("archived recovery root shape"));
        }
        let mut summary = Summary {
            digest: self.digest,
            count: self.count,
            ..Default::default()
        };
        summary.used[owner] = self.used;
        summary.reserved[owner] = self.reserved;
        Ok(summary)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Lane {
    context: u8,
    wire: Id,
    end_epoch: Id,
    /// None selects the byte-identical pre-recovery prefix.
    domain: Option<Id>,
    index: [ArchivedSummary; NAMESPACES.len()],
    ledger: kilogram_protocol::groups_v1::Limited<u8, 128>,
    anchor: Option<reading::SealedDirectAnchor>,
}

impl Lane {
    fn address(context: u8, namespace: Namespace) -> Result<usize> {
        let slot = scoped_contacts::ScopedSlot::from_tag(context).ok_or(Error::OwnerMismatch)?;
        Key::scoped(slot, namespace, [0; 32])?.slot()
    }

    fn capture(root: &Root, context: u8, end_epoch: Id, anchor: Option<reading::SealedDirectAnchor>) -> Result<Self> {
        let slot = scoped_contacts::ScopedSlot::from_tag(context).ok_or(Error::OwnerMismatch)?;
        let owner = usize::from(slot.ordinal());
        let mut index = Vec::with_capacity(NAMESPACES.len());
        for namespace in NAMESPACES.iter().copied() {
            index.push(ArchivedSummary::capture(
                &root.roots[Self::address(context, namespace)?],
                owner,
            )?);
        }
        let mut ledger = Vec::new();
        root.ledger(context)?.encode(&mut ledger);
        let result = Self {
            context,
            wire: root.context_id(context)?,
            end_epoch,
            anchor,
            domain: root
                .contacts
                .as_ref()
                .and_then(|root| root.recovery.as_ref())
                .and_then(|recovery| recovery.active_scope(slot)),
            index: index
                .try_into()
                .map_err(|_| Error::Integrity("archived recovery root count"))?,
            ledger: kilogram_protocol::groups_v1::Limited::new(ledger)
                .map_err(|_| Error::Bound("archived recovery ledger"))?,
        };
        result.validate(root)?;
        Ok(result)
    }

    fn ledger(&self) -> Result<credits::Ledger> {
        let mut reader = Reader::new(&self.ledger);
        let ledger = credits::Ledger::decode(&mut reader)?;
        reader.end()?;
        Ok(ledger)
    }

    fn validate(&self, root: &Root) -> Result<()> {
        if self.end_epoch == [0; 32]
            || self.domain == Some([0; 32])
            || root.context_id(self.context)? != self.wire
        {
            return Err(Error::Integrity("archived recovery lane binding"));
        }
        for (namespace, summary) in NAMESPACES.iter().copied().zip(self.index) {
            Self::address(self.context, namespace)?;
            summary.restore(usize::from(
                Key::hash(self.context, Namespace::Event, [0; 32])?.quota_owner(),
            ))?;
        }
        if self.ledger()?.quota != root.ledger(self.context)?.quota {
            return Err(Error::Integrity("archived recovery quota binding"));
        }
        Ok(())
    }

    fn bytes_charged(&self) -> Result<u64> {
        self.index.iter().try_fold(0_u64, |total, entry| {
            total
                .checked_add(entry.used)
                .and_then(|total| total.checked_add(entry.reserved))
                .ok_or(Error::Bound("archived recovery usage"))
        })
    }

    fn read_overlay(&self, root: &Root) -> Result<Root> {
        self.validate(root)?;
        let mut read = root.clone();
        let slot =
            scoped_contacts::ScopedSlot::from_tag(self.context).ok_or(Error::OwnerMismatch)?;
        let owner = usize::from(slot.ordinal());
        let recovery = read
            .contacts
            .as_mut()
            .and_then(|root| root.recovery.as_mut())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        recovery.domain[owner] = self.domain;
        recovery.archived[owner] = 0;
        for (namespace, summary) in NAMESPACES.iter().copied().zip(self.index) {
            read.roots[Self::address(self.context, namespace)?] = summary.restore(owner)?;
        }
        *read.ledger_mut(self.context)? = self.ledger()?;
        Ok(read)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Generation {
    sequence: u64,
    lanes: [Lane; 2],
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Archive {
    closed: kilogram_protocol::groups_v1::Limited<Generation, ARCHIVES>,
}

impl Archive {
    fn read(raw: &[u8], root: &Root, slot: u8) -> Result<Self> {
        let archive: Self = runtime2::unpack(raw, ARCHIVE_BYTES)?;
        if archive
            .closed
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
        {
            return Err(Error::Integrity("archived recovery generation order"));
        }
        let first = scoped_contacts::ScopedSlot::from_ordinal(
            slot.checked_mul(2).ok_or(Error::OwnerMismatch)?,
        )
        .ok_or(Error::OwnerMismatch)?
        .tag();
        for old in archive.closed.iter() {
            if old.lanes.each_ref().map(|lane| lane.context) != [first, first + 1] {
                return Err(Error::OwnerMismatch);
            }
            for lane in &old.lanes {
                lane.validate(root)?;
            }
        }
        Ok(archive)
    }

    fn add(&mut self, generation: Generation) -> Result<()> {
        if self
            .closed
            .last()
            .is_some_and(|earlier| earlier.sequence >= generation.sequence)
        {
            return Err(Error::Conflict);
        }
        self.closed.push(generation).map_err(|_| Error::Quota)
    }

    fn charged(&self) -> Result<[u64; 2]> {
        let mut result = [0_u64; 2];
        for generation in self.closed.iter() {
            for (lane, charged) in generation.lanes.iter().zip(&mut result) {
                *charged = charged
                    .checked_add(lane.bytes_charged()?)
                    .ok_or(Error::Quota)?;
            }
        }
        Ok(result)
    }
}

fn archive_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery direct archive/v1", &[slot]),
    )
}

#[derive(Clone, Debug, Serialize)]
pub struct ArchivedDirectPage {
    pub continuation: Option<String>,
    pub saved_position: Option<String>,
    pub originals: Vec<ArchivedDirectOriginal>,
    pub legacy_draft: Option<ArchivedLegacyDraft>,
}

/// Local composer address of the sealed Legacy lane. No draft text or key
/// leaves the protected local composer service here.
#[derive(Clone, Debug, Serialize)]
pub struct ArchivedLegacyDraft {
    pub account: Id,
    pub incarnation: Id,
    pub relationship: Id,
    pub context: Id,
    pub peer_account: Id,
    pub peer_device: Id,
    pub peer_certificate: Id,
}

#[derive(Clone, Debug, Serialize)]
pub struct ArchivedDirectOriginal {
    pub id: Id,
    pub incoming: bool,
    pub text: String,
    pub file: Option<history_types::HistoryAttachmentView>,
    pub local_copy: Option<ArchivedLocalCopy>,
    pub version: Option<Id>,
    pub retracted: bool,
    pub conflict: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ArchivedLocalCopy {
    pub object: Id,
    pub revision: u64,
    pub review: Option<(Id, String)>,
}

impl RuntimeRepository {
    pub(in crate::vault::indexed_dialog) fn sealed_legacy_predecessor(&self, slot: u8) -> Result<bool> {
        self.read_groups(|work| Ok(work.legacy_recovery_archive(slot)?.is_some()))
    }

    /// A recovery preserves the wire context but installs a different active
    /// history. Each sealed scoped predecessor occupies one bounded segment.
    pub fn direct_history_segment(&self, context: u8) -> Result<u64> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        let Some(slot) = scoped_contacts::ScopedSlot::from_tag(context) else { return Ok(0); };
        let Some(recovery) = self.store.root.contacts.as_ref().and_then(|contacts| contacts.recovery.as_ref()) else {
            return Ok(0);
        };
        if recovery.active_scope(slot).is_none() {
            return Ok(0);
        }
        // A newly restored profile has an active address domain of its own,
        // but no local predecessor. Its first visible segment is still zero.
        self.read_groups(|work| Ok(work.recovery_archive(slot.logical_slot() as u8)?.closed.len() as u64))
    }

    /// Only a still-selected local card can enumerate its sealed generations.
    pub fn archived_direct_generations(&self, context: contacts::ContextRef) -> Result<Vec<u64>> {
        let c = self.resolve_context(context)?.ordinal();
        let slot = scoped_contacts::ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        self.read_groups(|work| {
            let logical = slot.logical_slot() as u8;
            let archive = work.recovery_archive(logical)?;
            let mut closed = archive.closed.iter().rev().map(|row| {
                let lane = &row.lanes[slot.wire_slot()];
                if lane.context != c || lane.wire != context.context { return Err(Error::OwnerMismatch); }
                Ok(row.sequence)
            }).collect::<Result<Vec<_>>>()?;
            if let Some(legacy) = work.legacy_recovery_archive(logical)? {
                if legacy.card != context.relationship || closed.last().is_some_and(|sequence| *sequence <= legacy.sequence)
                    || closed.len() >= ARCHIVES
                { return Err(Error::Integrity("legacy and scoped archive order")); }
                closed.push(legacy.sequence);
            }
            Ok(closed)
        })
    }

    /// Uses the old authenticated view, crypto address domain and causal
    /// cursor. Active view cursors and other generations cannot be replayed.
    pub fn archived_direct_page(&self, context: contacts::ContextRef, generation: u64,
        cursor: Option<&HistoryCursor>, limit: usize) -> Result<ArchivedDirectPage> {
        if !(1..=4).contains(&limit) { return Err(Error::Bound("archived history page limit")); }
        self.read_archived_direct(context, generation, |work, c, anchor| {
            use history_types::HistoryBody;
            use kilogram_protocol::revisions_v1::Operation;
            let (identity, heads) = work.history_view(c)?;
            let page = work.checked_history_page(c, cursor, limit, Some(40 * 1024), false)?;
            let mut originals = Vec::new();
            for row in page.items.into_iter().filter(|row| !row.revision) {
                let mut original = ArchivedDirectOriginal {
                    id: row.id, incoming: row.role != identity.init.own_role,
                    text: row.text, file: row.attachment, local_copy: None,
                    version: None, retracted: false, conflict: false,
                };
                if original.file.is_none()
                    && let Some(chain) = work.revision_chain(revisions::Location::Contact(c), row.id)?
                {
                    // A previous generation can span several ordinary epochs.
                    // The authenticated source records the original's exact one.
                    if work.direct_revision_original(c, row.id)?.as_ref() != Some(&chain.original) {
                        return Err(Error::Integrity("archived version scope"));
                    }
                    original.conflict = chain.conflict.is_some();
                    original.version = Some(chain.current());
                    if original.conflict { original.text.clear(); }
                    if let Some(tip) = chain.tip() {
                        let Some((_, HistoryBody::Revision(payload) | HistoryBody::ReplyRevision(payload))) =
                            work.history_projection(c, tip.event, &heads.view)? else {
                            return Err(Error::Integrity("archived version payload"));
                        };
                        let revision = payload.revision()?;
                        if revision.original != chain.original { return Err(Error::Integrity("archived version original")); }
                        match revision.operation {
                            Operation::Edit(text) if !original.conflict => original.text = text,
                            Operation::Edit(_) => {},
                            Operation::Retract => { original.text.clear(); original.retracted = true; }
                        }
                    }
                }
                if original.file.is_some() {
                    // Copy availability does not hide an authenticated original.
                    original.local_copy = work.sealed_file_copy(c, row.id).ok().flatten()
                        .and_then(|(copy, _)| work.archived_export_review(copy.object).ok()
                            .map(|review| ArchivedLocalCopy { object: copy.object, revision: copy.revision, review }));
                }
                originals.push(original);
            }
            let legacy_draft = if scoped_contacts::ScopedSlot::from_tag(c).is_none() {
                // read_archived_direct reached this ordinal only through a
                // validated sealed Legacy predecessor with the same card.
                let account = work.account_profile()?;
                let relation = account.directory.relationships.get(usize::from(c / 2))
                    .ok_or(Error::OwnerMismatch)?;
                if relation.id != context.relationship {
                    return Err(Error::OwnerMismatch);
                }
                relation.peer.as_ref().map(|peer| ArchivedLegacyDraft {
                    account: account.account,
                    incarnation: account.incarnation,
                    relationship: relation.id,
                    context: relation.contexts[usize::from(c % 2)],
                    peer_account: peer.account,
                    peer_device: peer.device,
                    peer_certificate: peer.certificate,
                })
            } else {
                None
            };
            Ok(ArchivedDirectPage {
                originals,
                continuation: (!page.finished).then(|| page.cursor.to_base64()),
                saved_position: anchor.map(|known| work.sealed_direct_anchor_cursor(c, known)
                    .map(|cursor| cursor.to_base64())).transpose()?,
                legacy_draft,
            })
        })
    }
}

impl RuntimeRepository {
    pub fn archived_direct_local_file(
        &self,
        context: contacts::ContextRef,
        generation: u64,
        event: Id,
    ) -> Result<
        Option<(attachments::AttachmentCopy, kilogram_protocol::attachments_v1::FileDescriptor1)>,
    > {
        self.read_archived_direct(context, generation, |work, c, _| work.sealed_file_copy(c, event))
    }
}

impl RuntimeRepository {
    /// Reads the exact original from a selected sealed local generation.
    /// Active and archived reads intentionally use different caller bindings.
    pub fn archived_direct_point(
        &self,
        context: contacts::ContextRef,
        generation: u64,
        event: Id,
    ) -> Result<Option<history_types::HistoryRow>> {
        self.read_archived_direct(context, generation, |work, c, _| {
            work.exact_history_point(c, event)
        })
    }

    pub fn archived_direct_request(
        &self,
        context: contacts::ContextRef,
        generation: u64,
        request: [u8; 16],
    ) -> Result<Option<history_types::HistoryRequestOutcome>> {
        self.read_archived_direct(context, generation, |work, c, _| {
            work.exact_history_request(c, request)
        })
    }

    fn read_archived_direct<T>(
        &self,
        context: contacts::ContextRef,
        generation: u64,
        read: impl FnOnce(
            &mut Work<
                '_,
                redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
                redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
            >,
            u8,
            Option<reading::SealedDirectAnchor>,
        ) -> Result<T>,
    ) -> Result<T> {
        let c = self.resolve_context(context)?.ordinal();
        let slot = scoped_contacts::ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        self.read_groups(|work| {
            let logical = slot.logical_slot() as u8;
            if let Some(legacy) = work.legacy_recovery_archive(logical)?.filter(|known| known.sequence == generation) {
                if legacy.card != context.relationship { return Err(Error::OwnerMismatch); }
                let previous = logical * 2 + slot.wire_slot() as u8;
                let anchor = work.capture_sealed_direct_anchor(previous)?;
                return read(work, previous, anchor);
            }
            let archive = work.recovery_archive(logical)?;
            let entry = archive
                .closed
                .iter()
                .find(|row| row.sequence == generation)
                .ok_or(Error::OwnerMismatch)?;
            let lane = &entry.lanes[slot.wire_slot()];
            if lane.context != c || lane.wire != context.context {
                return Err(Error::OwnerMismatch);
            }
            // This Work is backed only by read tables. A fresh overlay never
            // enters the writer or reuses a warmed cache from an active lane.
            work.root = lane.read_overlay(&work.root)?;
            work.refresh_crypto()?;
            read(work, c, lane.anchor)
        })
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn sealed_file_copy(&mut self, c: u8, event: Id) -> Result<
        Option<(attachments::AttachmentCopy, kilogram_protocol::attachments_v1::FileDescriptor1)>,
    > {
        let Some(file) = self.history_file(c, event)? else { return Ok(None); };
        let descriptor = file.event(self.root.context_id(c)?)?.descriptor;
        let mut known = None;
        for copy in self.attachment_catalogue()?.copies {
            if copy.context != c || copy.attachment != descriptor.attachment_id
                || copy.size != descriptor.metadata.size()
            {
                continue;
            }
            let linked = match &copy.state {
                attachments::AttachmentState::Verified { event } => Some(*event),
                attachments::AttachmentState::Outgoing { request } => self.exact_history_request(c, *request)?
                    .and_then(|outcome| outcome.event),
                _ => None,
            };
            if linked == Some(event) && known.replace(copy).is_some() {
                return Err(Error::Integrity("duplicate archived attachment copy"));
            }
        }
        Ok(known.map(|copy| (copy, descriptor)))
    }

    fn recovery_archive(&mut self, slot: u8) -> Result<Archive> {
        self.get(archive_key(slot)?)?.map_or_else(
            || Ok(Archive::default()),
            |raw| Archive::read(&raw, &self.root, slot),
        )
    }

    fn legacy_recovery_archive(&mut self, slot: u8) -> Result<Option<LegacyArchive>> {
        let Some(raw) = self.get(legacy_archive_key(slot)?)? else { return Ok(None); };
        let archived: LegacyArchive = runtime2::unpack(&raw, LEGACY_ARCHIVE_BYTES)?;
        self.check_legacy_archive(slot, &archived)?;
        Ok(Some(archived))
    }

    fn check_legacy_archive(&mut self, slot: u8, archived: &LegacyArchive) -> Result<()> {
        let first = slot.checked_mul(2).ok_or(Error::OwnerMismatch)?;
        let directory = &self.root.contacts.as_ref().ok_or(Error::OwnerMismatch)?.directory;
        let previous = directory.relationships.get(usize::from(slot)).ok_or(Error::OwnerMismatch)?;
        if archived.card != previous.id || archived.wire != previous.contexts || archived.epochs.contains(&[0; 32])
            || !self.root.direct_recovery_frozen(first)
        { return Err(Error::Integrity("legacy archive is not the frozen predecessor")); }
        for (index, (wire, epoch)) in archived.wire.into_iter().zip(archived.epochs).enumerate() {
            let head = self.rt_head(first + index as u8)?;
            if head.context != wire || head.epoch != Some(epoch) { return Err(Error::Conflict); }
        }
        Ok(())
    }

    pub(super) fn check_direct_archive_capacity(&mut self, slot: u8) -> Result<()> {
        let scoped = self.recovery_archive(slot)?.closed.len();
        let legacy = usize::from(self.legacy_recovery_archive(slot)?.is_some());
        if scoped + legacy >= ARCHIVES { return Err(Error::Quota); }
        Ok(())
    }

    pub(super) fn seal_legacy_recovery_archive(&mut self, slot: u8, address: crate::RecoveryPairAddress, sequence: u64) -> Result<()> {
        let first = slot.checked_mul(2).ok_or(Error::OwnerMismatch)?;
        let epochs = [self.rt_head(first)?.epoch.ok_or(Error::Conflict)?, self.rt_head(first + 1)?.epoch.ok_or(Error::Conflict)?];
        let archive = LegacyArchive { sequence, card: address.card, wire: address.wire, epochs };
        self.check_legacy_archive(slot, &archive)?;
        if let Some(known) = self.legacy_recovery_archive(slot)? {
            return if known == archive { Ok(()) } else { Err(Error::Conflict) };
        }
        self.check_direct_archive_capacity(slot)?;
        let raw = runtime2::packed(&archive, LEGACY_ARCHIVE_BYTES)?;
        self.put(legacy_archive_key(slot)?, &raw, (LEGACY_ARCHIVE_BYTES - raw.len()) as u64, true)
    }

    /// Changes only the two served lanes and the protected archive metadata
    /// inside the same transaction. The caller must install the successor in
    /// this Work, never commit this transition alone.
    pub(in crate::vault::indexed_dialog) fn detach_recovery_lanes(
        &mut self,
        first: scoped_contacts::ScopedSlot,
        previous_generation: u64,
        old_epochs: [Id; 2],
        new_domains: [Id; 2],
    ) -> Result<()> {
        if first.wire_slot() != 0
            || new_domains.contains(&[0; 32])
            || new_domains[0] == new_domains[1]
        {
            return Err(Error::Conflict);
        }
        let slot = first.logical_slot() as u8;
        self.check_direct_archive_capacity(slot)?;
        let mut archive = self.recovery_archive(slot)?;
        let anchors = [self.capture_sealed_direct_anchor(first.tag())?,
            self.capture_sealed_direct_anchor(first.tag() + 1)?];
        let original = [
            Lane::capture(&self.root, first.tag(), old_epochs[0], anchors[0])?,
            Lane::capture(&self.root, first.tag() + 1, old_epochs[1], anchors[1])?,
        ];
        let recovery = self
            .root
            .contacts
            .as_ref()
            .and_then(|root| root.recovery.as_ref())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        if new_domains.iter().any(|current| {
            recovery.domain.contains(&Some(*current))
                || archive
                    .closed
                    .iter()
                    .flat_map(|row| &row.lanes)
                    .any(|lane| lane.domain == Some(*current))
        }) {
            return Err(Error::Conflict);
        }
        let old_charge = archive.charged()?;
        let owner = usize::from(first.ordinal());
        if old_charge != [recovery.archived[owner], recovery.archived[owner + 1]] {
            return Err(Error::Integrity("scoped archive charge binding"));
        }
        archive.add(Generation {
            sequence: previous_generation,
            lanes: original,
        })?;
        let charged = archive.charged()?;
        let raw = Zeroizing::new(runtime2::packed(&archive, ARCHIVE_BYTES)?);
        self.put(
            archive_key(slot)?,
            &raw,
            (ARCHIVE_BYTES - raw.len()) as u64,
            true,
        )?;
        for (index, domain) in new_domains.into_iter().enumerate() {
            let c = first.tag() + index as u8;
            let quota = self.root.ledger(c)?.quota;
            for namespace in NAMESPACES.iter().copied() {
                self.root.roots[Lane::address(c, namespace)?] = Summary::default();
            }
            *self.root.ledger_mut(c)? = credits::Ledger::new(quota)?;
            let recovery = self
                .root
                .contacts
                .as_mut()
                .and_then(|root| root.recovery.as_mut())
                .ok_or(Error::UnsupportedRuntimeProfile)?;
            recovery.domain[owner + index] = Some(domain);
            recovery.archived[owner + index] = charged[index];
            // The first authenticated history event binds a fresh slot for
            // the new local view. Its old durable anchor is sealed above.
            self.reading_release_direct(c)?;
        }
        self.refresh_crypto()
    }
}
