//! Trusted in-process provider API. One exclusive writer per profile. No
//! storage type is selected here. The application opens one concrete provider
//! at creation or resume and uses the same profile handle for all its dialogs.
use super::*;
use std::path::Path;

/// No signing secret is needed to open storage. The provider must verify the
/// local identity, key and existing binding before altering an existing dialog.
pub struct Binding<'a> {
    pub local: DeviceId,
    pub peer: DeviceId,
    pub scope: Id,
    pub key: &'a Id,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Prefix {
    pub sent: Frontier,
    pub received: Frontier,
    pub highest_proven: u64,
    pub outstanding: usize,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Card {
    pub scope: Id,
    pub peer: DeviceId,
    pub incoming: Frontier,
    pub outgoing: Frontier,
    pub outstanding: usize,
    pub read_through: u64,
    pub needs_refresh: bool,
}

impl Card {
    pub fn unread(&self) -> Option<u64> {
        if self.needs_refresh {
            return None;
        }
        self.incoming.number.checked_sub(self.read_through)
    }
}

/// A stable, newest-first cursor. Errors must not silently skip a row.
pub trait CardReader {
    fn page(&mut self, limit: usize) -> Result<Vec<Card>>;
}

/// These are verified logical records. The provider protects the session and
/// original bytes at rest. No new ratchet step can be taken on a retry.
pub struct Outbound {
    pub original: Original,
    pub envelope: Envelope,
}

impl Outbound {
    pub fn record(&self) -> Result<Record> {
        Record::new(self.original.clone(), digest(&self.envelope)?)
    }
}

impl Incoming {
    pub fn record(&self) -> Result<Record> {
        Record::new(self.original.clone(), self.wire)
    }
}

pub struct Messages<'a> {
    pub received: &'a [Incoming],
    pub sent: &'a [Outbound],
    pub session: &'a Session,
}

pub enum Change<'a> {
    Messages(Messages<'a>),
    Receipts(Vec<Receipt>),
    Range {
        proof: RangeReceipt,
        // Exact newly discharged subset in ascending order, with the original
        // and envelope commitments. Earlier overlapping receipts are unchanged.
        accepted: Vec<(u64, Id, Id)>,
    },
    Delete {
        outgoing: bool,
        number: u64,
        event: Id,
    },
}

#[derive(Debug)]
pub enum CommitError {
    /// Nothing was published. The current writer can still be used.
    Refused(anyhow::Error),
    /// The precondition or original intent no longer matches.
    Conflict,
    /// Reopen and read the exact result before attempting further work.
    Unknown(anyhow::Error),
}

impl std::fmt::Display for CommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(e) => write!(f, "write refused: {e}"),
            Self::Conflict => f.write_str("request or revision conflict"),
            Self::Unknown(e) => write!(f, "unknown outcome, reopen required: {e}"),
        }
    }
}
impl std::error::Error for CommitError {}

pub type CommitResult = std::result::Result<(), CommitError>;

/// One live dialog, bound to its generation for this writer's entire lifetime.
/// The revision is meaningful only on that handle. Check it under the writer
/// lock. Success includes durable rows, request results, delivery state,
/// session and updated or invalidated chat card. A failed projection may
/// never be exposed as an exact unread count.
pub trait DialogStore {
    type Revision: Copy + Eq;
    fn revision(&self) -> Self::Revision;
    fn check(&self) -> Result<()>;
    fn prefix(&self) -> Prefix;
    fn request(&self, request: Request) -> Result<Option<(u64, Id)>>;
    fn record(&self, sent: bool, n: u64) -> Result<Record>;
    /// Nonempty contiguous ascending suffix through n. Include identities of
    /// tombstones (empty text). Bound both count and bytes per read.
    fn ending_at(&self, sent: bool, n: u64) -> Result<Vec<Record>>;
    fn delivery(&self, n: u64, loaded: Option<&Record>) -> Result<Delivery>;
    fn pending_after(&self, after: u64, limit: usize) -> Result<Vec<u64>>;
    fn commit(&mut self, expected: Self::Revision, change: Change<'_>) -> CommitResult;
    fn publish_card(&mut self, read: Option<u64>) -> Result<()>;
    fn close(&mut self) -> Result<()>;
    #[cfg(test)]
    fn page_size(&self) -> usize {
        MAX_ITEMS
    }
}

pub struct Update<'a, D: DialogStore> {
    pub dialog: &'a mut D,
    pub expected: D::Revision,
    pub messages: Messages<'a>,
}

/// Create and resume are distinct operations. Never create on a failed open.
/// Recovery returns only the current session and a bounded handle, never the
/// entire conversation. Group commits check every binding and revision before
/// publishing any member. No fallback to independent transactions.
pub trait ProfileStore: Sized {
    type Dialog: DialogStore;
    type Cards: CardReader;
    fn create(path: &Path, local: DeviceId, key: &Id) -> Result<Self>;
    fn open(path: &Path, local: DeviceId, key: &Id) -> Result<Self>;
    fn snapshot(&self) -> Result<Self::Cards>;
    fn insert(&self, binding: Binding<'_>, session: &Session) -> Result<Self::Dialog>;
    fn load(&self, binding: Binding<'_>) -> Result<(Self::Dialog, Session)>;
    fn owns(&self, dialog: &Self::Dialog) -> bool;
    fn commit_group(&self, changes: &mut [Update<'_, Self::Dialog>]) -> CommitResult;
}
