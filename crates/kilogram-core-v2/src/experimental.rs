//! Disposable experimental format. Only linked by explicit feature selection.
use super::*;
use std::{collections::HashMap, path::Path};
use storage::{Binding, CommitResult};
pub(crate) mod archive;
#[cfg(feature = "redb-control")]
pub(crate) mod catalog;
#[cfg(not(feature = "redb-control"))]
#[path = "experimental/native_catalog.rs"]
pub(crate) mod catalog;
mod maintenance;
mod proofs;
mod replay;
pub(crate) mod store;
pub(crate) mod store_io;

pub use archive::{Collection, Reads};
pub use catalog::{Cards, Catalog};
pub use maintenance::{Maintenance, QUIET};
use proofs::Applied;
use replay::Outgoing;
pub(crate) use replay::{Batch, History, SavedProof, StoredIncoming, WIRE_WINDOW};
pub use store::{Engine, JournalCost, Opening, Stats};
pub use store_io::{WriteMeter, Writes};

pub type Owner = Dialog<Backend>;

pub struct Backend {
    registration: Option<catalog::Registration>,
    pub(crate) store: store::Store,
    pub(crate) history: History,
    // Handle-local optimistic revision. The underlying dialog lease excludes
    // other writers even across process boundaries.
    revision: u64,
}

impl Backend {
    fn open(
        path: &Path,
        engine: Engine,
        binding: &Binding<'_>,
        access: store::Access,
        shared: Option<store::ProfileDb>,
    ) -> Result<Self> {
        let mut history = History::default();
        let chain = digest(&(
            "kilogram.experimental.log.1",
            binding.local,
            binding.peer,
            binding.scope,
        ))?;
        let store = store::Store::open(
            path,
            engine,
            binding.key,
            chain,
            access,
            &mut history,
            shared,
        )?;
        Ok(Self {
            registration: None,
            store,
            history,
            revision: 0,
        })
    }

    fn start(&mut self, session: &Session) -> Result<()> {
        let mut initial = store::Store::snapshot(session)?;
        self.store
            .append(&Batch::Start(std::mem::take(&mut *initial)))
    }
}

/// A read-only view of a clean segmented conversation, without enabling
/// the network or starting a writer. Drop before acquiring a writable owner.
/// After an unclean shutdown redb may require writable recovery first.
pub struct Timeline(Owner);

impl Timeline {
    pub fn open(path: &Path, profile: Profile, scope: Id) -> Result<Self> {
        Ok(Self(Owner::restore(
            path,
            Engine::Segmented,
            profile,
            scope,
            store::Access::Browse,
            None,
        )?))
    }

    pub fn history_before(
        &self,
        outgoing: bool,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<(Row, Id)>> {
        self.0.history_before(outgoing, before, limit)
    }

    pub fn archive_reads(&self) -> Reads {
        self.0.archive_reads()
    }

    pub fn cache(&self) -> Option<(u64, usize)> {
        self.0.storage.store.preview_cache()
    }
}

impl Owner {
    pub fn create(path: &Path, engine: Engine, profile: Profile, session: Session) -> Result<Self> {
        let scope = profile.scope(&session)?;
        let mut storage = Backend::open(
            path,
            engine,
            &profile.binding(scope),
            store::Access::Create,
            None,
        )?;
        storage.start(&session)?;
        Ok(Self::new(profile, scope, storage, session))
    }

    pub fn open(path: &Path, engine: Engine, profile: Profile, scope: Id) -> Result<Self> {
        Self::restore(path, engine, profile, scope, store::Access::Resume, None)
    }

    fn restore(
        path: &Path,
        engine: Engine,
        profile: Profile,
        scope: Id,
        access: store::Access,
        shared: Option<store::ProfileDb>,
    ) -> Result<Self> {
        let storage = Backend::open(path, engine, &profile.binding(scope), access, shared)?;
        let session = storage.store.restore_session()?;
        ensure!(profile.scope(&session)? == scope, "wrong generation");
        Ok(Self::new(profile, scope, storage, session))
    }

    pub fn stats(&self) -> Stats {
        self.storage.store.stats()
    }
    /// In a shared profile the first counter includes the catalog and all
    /// conversation metadata, once. Sidecar counters are per conversation.
    pub fn write_meter(&self) -> Result<WriteMeter> {
        Ok(WriteMeter {
            db: self.storage.store.counts.clone(),
            archive: self
                .storage
                .store
                .archive
                .as_ref()
                .context("requires segmented profile")?
                .counts(),
            journal: self.storage.store.journal_counts.clone(),
            spool: self
                .storage
                .store
                .archive
                .as_ref()
                .context("missing archive")?
                .outbox_counts(),
            catalog: self
                .storage
                .registration
                .as_ref()
                .map(catalog::Registration::counts)
                .filter(|counts| !std::sync::Arc::ptr_eq(counts, &self.storage.store.counts)),
        })
    }

    /// Optional explicit fold for accounting and maintenance. Confirmation
    /// does not wait for this step: journal commits are already durable.
    pub fn consolidate_profile(&self) -> Result<()> {
        self.ready()?;
        self.storage.store.consolidate()
    }

    pub fn opening(&self) -> Opening {
        self.storage.store.opening
    }
    pub fn generation(&self) -> u64 {
        self.storage.store.generation()
    }
    pub fn tail(&self) -> Stats {
        self.storage.store.tail()
    }
    pub fn archive_reads(&self) -> Reads {
        self.storage
            .store
            .archive
            .as_ref()
            .map(archive::Archive::reads)
            .unwrap_or_default()
    }

    /// Compact only the durable prefix. Does not publish volatile incoming data.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.storage.store.checkpoint(&mut self.storage.history)
    }

    /// Start a single preparation. A false result means empty or already busy.
    pub fn begin_checkpoint(&mut self) -> Result<bool> {
        self.storage.store.begin(&self.storage.history)
    }

    pub fn checkpoint_pending(&self) -> bool {
        self.storage.store.running()
    }

    /// Join and atomically install only the frozen prefix, leaving newer changes hot.
    pub fn finish_checkpoint(&mut self) -> Result<bool> {
        self.storage.store.finish(&mut self.storage.history)
    }

    pub fn journal_cost(&self) -> JournalCost {
        self.storage.store.journal_cost
    }

    pub fn last_collection(&self) -> Collection {
        self.storage.store.collection
    }

    /// Explicit idle-only reclamation of database file space. Returns bytes
    /// written by the database backend, excluding filesystem metadata.
    pub fn compact_metadata(&mut self) -> Result<u64> {
        ensure!(self.pending.is_empty(), "flush pending messages first");
        #[cfg(feature = "redb-control")]
        {
            self.storage.store.compact()
        }
        #[cfg(not(feature = "redb-control"))]
        {
            self.storage.store.compact_native(&mut self.storage.history)
        }
    }
}

impl Backend {
    fn archive(&self) -> Result<archive::View<'_>> {
        self.store.view()
    }

    fn available(&self) -> Result<()> {
        ensure!(
            !self.store.uncertain && !self.registration.as_ref().is_some_and(|r| r.uncertain),
            "unknown outcome, reopen required"
        );
        Ok(())
    }

    fn redact(&mut self, outgoing: bool, number: u64, event: Id) -> Result<()> {
        ensure!(self.store.archive.is_some(), "segmented layout required");
        self.store.finish(&mut self.history)?;
        // A linked hot block becomes an ordinary cold block before its
        // first rewrite. A failed edit cannot unpublish the old message.
        #[cfg(not(feature = "redb-control"))]
        if self.history.covered(outgoing) >= number && !self.history.blocks.is_empty() {
            self.store.checkpoint(&mut self.history)?;
        }
        let edit = archive::Deletion {
            sent: outgoing,
            number,
            event,
        };
        ensure!(
            self.store.begin_edit(&self.history, Some(edit))?,
            "archive busy"
        );
        ensure!(
            self.store.finish(&mut self.history)?,
            "deletion not installed"
        );
        Ok(())
    }
    // Encode only inside this adapter. Each provider sees the full envelope.
    fn change_batch(&self, messages: &Messages<'_>) -> Result<Batch> {
        let mut window = self.history.wire_window.as_slice();
        let mut outgoing = Vec::with_capacity(messages.sent.len());
        for item in messages.sent {
            let bytes = item.envelope.bytes.as_slice();
            let copied = window.iter().zip(bytes).take_while(|(a, b)| a == b).count();
            window = &bytes[..bytes.len().min(WIRE_WINDOW)];
            outgoing.push(Outgoing {
                copied: u8::try_from(copied)?,
                request: item.original.row.request,
                text: item.original.row.text.clone(),
                signature: item.original.signature.clone(),
                kind: item.envelope.kind,
                bytes: bytes[copied..].to_vec(),
            });
        }
        Ok(Batch::Change {
            incoming: messages.received.iter().map(StoredIncoming::from).collect(),
            outgoing,
            session: self
                .store
                .snapshot_edit(&store::Store::snapshot(messages.session)?)?,
        })
    }

    fn apply(&mut self, batch: Batch, received: &[Incoming]) -> Result<()> {
        match batch {
            Batch::Change { outgoing, .. } => {
                for data in received {
                    self.history.insert_received(data.clone())?;
                }
                for data in outgoing {
                    self.history.insert_sent(data)?;
                }
            }
            Batch::Acks(proofs) => {
                for ack in proofs {
                    ack.apply(&mut self.history)?;
                }
            }
            Batch::Range(saved) => saved.apply(&mut self.history)?,
            _ => anyhow::bail!("unexpected live change"),
        }
        Ok(())
    }

    fn write(&mut self, change: Change<'_>) -> Result<()> {
        if let Change::Delete {
            outgoing,
            number,
            event,
        } = change
        {
            return self.redact(outgoing, number, event);
        }
        let count = if let Change::Messages(ref m) = change {
            m.sent.len()
        } else {
            0
        };
        self.store.rotate(&mut self.history, count)?;
        if let Some(reg) = &mut self.registration {
            reg.invalidate()?;
        }
        let (batch, received): (Batch, &[Incoming]) = match change {
            Change::Messages(m) => (self.change_batch(&m)?, m.received),
            Change::Receipts(proofs) => (
                self.store.proofs(proofs, self.history.base.sent.number),
                &[],
            ),
            Change::Range { proof, accepted } => {
                let frozen = self.store.frozen(self.history.base.sent.number);
                (Batch::Range(Applied::encode(proof, accepted, frozen)?), &[])
            }
            Change::Delete { .. } => unreachable!(),
        };
        #[cfg(not(feature = "redb-control"))]
        if matches!(batch, Batch::Change { .. }) {
            self.store.append_change(&mut self.history, &batch)?;
        } else {
            self.store.append(&batch)?;
        }
        #[cfg(feature = "redb-control")]
        self.store.append(&batch)?;
        self.store.uncertain = true;
        self.apply(batch, received)?;
        self.store.uncertain = false;
        Ok(())
    }

    fn preflight(&self, expected: u64) -> CommitResult {
        self.available().map_err(CommitError::Unknown)?;
        if self.revision != expected {
            return Err(CommitError::Conflict);
        }
        if expected == u64::MAX {
            return Err(CommitError::Refused(anyhow::anyhow!("revision exhausted")));
        }
        Ok(())
    }
}

impl DialogStore for Backend {
    type Revision = u64;
    fn revision(&self) -> u64 {
        self.revision
    }
    fn check(&self) -> Result<()> {
        self.available()
    }
    fn prefix(&self) -> Prefix {
        self.history.prefix()
    }
    fn commit(&mut self, expected: u64, change: Change<'_>) -> CommitResult {
        self.preflight(expected)?;
        self.write(change).map_err(|error| {
            if self.available().is_err() {
                CommitError::Unknown(error)
            } else {
                CommitError::Refused(error)
            }
        })?;
        self.revision += 1;
        Ok(())
    }

    fn publish_card(&mut self, read: Option<u64>) -> Result<()> {
        if let Some(reg) = &mut self.registration {
            reg.publish(self.history.prefix(), read)?;
        } else {
            ensure!(read.is_none(), "missing catalog");
        }
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        self.store.finish(&mut self.history)?;
        Ok(())
    }
    #[cfg(test)]
    fn page_size(&self) -> usize {
        self.store.outbox_limit()
    }

    fn request(&self, request: Request) -> Result<Option<(u64, Id)>> {
        self.available()?;
        if let Some(&i) = self.history.requests.get(&request) {
            let record = &self.history.sent[i].record;
            return Ok(Some((record.original.row.number, record.event)));
        }
        if self.history.base.sent.number != 0
            && let Some(n) = self.archive()?.request(request)?
        {
            let row = self.record(true, n)?;
            ensure!(row.original.row.request == request, "wrong request binding");
            return Ok(Some((n, row.event)));
        }
        Ok(None)
    }

    fn record(&self, sent: bool, number: u64) -> Result<Record> {
        self.available()?;
        ensure!(number != 0, "zero ordinal");
        let base = self.history.base;
        if number
            <= if sent {
                base.sent.number
            } else {
                base.received.number
            }
        {
            return self.archive()?.record(sent, number);
        }
        if sent {
            Ok(self.history.hot_sent(number)?.record.clone())
        } else {
            self.history
                .received
                .get(index(number - base.received.number)?)
                .cloned()
                .context("not durable")
        }
    }

    fn ending_at(&self, sent: bool, n: u64) -> Result<Vec<Record>> {
        let base = self.history.base;
        if n > if sent {
            base.sent.number
        } else {
            base.received.number
        } {
            return Ok(vec![self.record(sent, n)?]);
        }
        let mut rows = self.archive()?.block(sent, n)?;
        rows.truncate(rows.partition_point(|r| r.number() <= n));
        let first = rows.len().saturating_sub(MAX_ITEMS);
        rows.into_iter().skip(first).map(|r| r.record()).collect()
    }
    fn delivery(&self, n: u64, loaded: Option<&Record>) -> Result<Delivery> {
        self.available()?;
        ensure!(n != 0, "zero ordinal");
        if let Some(ack) = self.history.late.get(&n) {
            return Ok(Delivery::Done(ack.clone()));
        }
        if n <= self.history.base.sent.number {
            return self.archive()?.delivery(n, loaded);
        }
        Ok(self.history.hot_sent(n)?.delivery.clone())
    }
    fn pending_after(&self, after: u64, limit: usize) -> Result<Vec<u64>> {
        let mut page = Vec::new();
        let mut cursor = after;
        while cursor < self.history.base.sent.number
            && self.history.base.outstanding > self.history.late.len()
        {
            let Some(n) = self.archive()?.next_pending(cursor + 1)? else {
                break;
            };
            ensure!(
                n > cursor && n <= self.history.base.sent.number,
                "invalid outbox cursor"
            );
            cursor = n;
            if !self.history.late.contains_key(&n) {
                page.push(n);
                if page.len() == limit {
                    return Ok(page);
                }
            }
        }
        use std::ops::Bound::{Excluded, Unbounded};
        for &n in self
            .history
            .outstanding
            .range((Excluded(after), Unbounded))
            .take(limit - page.len())
        {
            page.push(n);
        }
        Ok(page)
    }
}
