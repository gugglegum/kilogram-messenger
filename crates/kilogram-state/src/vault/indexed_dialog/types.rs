use serde::Serialize;

pub type Id = [u8; 32];
/// Readable storage text and adapter-owned Core/parent binding, not a replacement
/// for the engine's MAC, inner and signature validation.
pub struct ProjectionValue {
    pub text: String,
    pub binding: Vec<u8>,
    pub attachment: Option<super::HistoryAttachment>,
}
impl ProjectionValue {
    pub(super) fn body_bytes(&self) -> &[u8] {
        match &self.attachment {
            Some(file) => file.as_bytes(),
            None => self.text.as_bytes(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.text.len() > 4096 || self.binding.len() > 2304 {
            return Err(Error::Bound("projection fields"));
        }
        let (tag, body) = match &self.attachment {
            Some(attachment) if self.text.is_empty() => (6, attachment.as_bytes()),
            Some(_) => return Err(Error::Integrity("projection contains two bodies")),
            None => (5, self.text.as_bytes()),
        };
        let mut out = vec![tag];
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
        out.extend((self.binding.len() as u16).to_be_bytes());
        out.extend(&self.binding);
        Ok(out)
    }
    pub fn decode(raw: &[u8]) -> Result<Self> {
        profiled!(ProjectionDecode, Self::decode_fields(raw).map(|(projection, _, _, _)| projection))
    }

    pub(super) fn encode_revision(binding: &[u8], revision: &super::HistoryRevision) -> Result<Vec<u8>> {
        Self::encode_typed(7, binding, revision.as_bytes())
    }

    pub(super) fn encode_reply(binding: &[u8], reply: &super::HistoryReply) -> Result<Vec<u8>> {
        Self::encode_typed(8, binding, reply.as_bytes())
    }

    pub(super) fn encode_reply_revision(binding: &[u8], revision: &super::HistoryRevision) -> Result<Vec<u8>> {
        Self::encode_typed(9, binding, revision.as_bytes())
    }

    pub(super) fn encode_reaction(binding: &[u8], reaction: &super::HistoryReaction) -> Result<Vec<u8>> {
        Self::encode_typed(10, binding, reaction.as_bytes())
    }

    fn encode_typed(version: u8, binding: &[u8], body: &[u8]) -> Result<Vec<u8>> {
        if binding.len() > 2304 {
            return Err(Error::Bound("typed projection binding"));
        }
        let mut out = vec![version];
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
        out.extend((binding.len() as u16).to_be_bytes());
        out.extend(binding);
        Ok(out)
    }

    pub(super) fn decode_fields(raw: &[u8]) -> Result<(Self, Option<super::HistoryRevision>, Option<super::HistoryReply>, Option<super::HistoryReaction>)> {
        let mut r = Reader::new(raw);
        let version = r.byte()?;
        let len = usize::from(r.u16()?);
        if len > if matches!(version, 7 | 9) { kilogram_protocol::revisions_v1::MAX_BODY } else { 4096 } {
            return Err(Error::Integrity("projection text bound"));
        }
        let body = r.take(len)?;
        let (text, attachment, revision, reply, reaction) = match version {
            5 => (std::str::from_utf8(body).map_err(|_| Error::Integrity("projection UTF8"))?.to_owned(), None, None, None, None),
            6 => (String::new(), Some(super::HistoryAttachment::from_bytes(body.to_vec())?), None, None, None),
            7 | 9 => (String::new(), None, Some(super::HistoryRevision::from_bytes(body.to_vec())?), None, None),
            8 => (String::new(), None, None, Some(super::HistoryReply::from_bytes(body.to_vec())?), None),
            10 => (String::new(), None, None, None, Some(super::HistoryReaction::from_bytes(body.to_vec())?)),
            _ => return Err(Error::Integrity("projection version")),
        };
        let len = usize::from(r.u16()?);
        if len > 2304 {
            return Err(Error::Integrity("projection binding bound"));
        }
        let binding = r.take(len)?.to_vec();
        r.end()?;
        if matches!(version, 7 | 9) {
            let bound = super::history_types::Binding::decode(&binding)?;
            if (version == 9) != (bound.kind == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND) {
                return Err(Error::Integrity("reply revision projection kind"));
            }
        }
        Ok((Self { text, binding, attachment }, revision, reply, reaction))
    }
}
pub const MAX_VALUE: usize = 512 * 1024;
pub const MAX_PLAN: usize = 16 * 1024 * 1024;
pub const FRAME_CREDIT: u64 = 128 * 1024;
pub const TEMP_CREDIT: u64 = 64 * 1024;
pub const REPAIR_POOL: u64 = 64 * 1024 * 1024;
pub const HEADROOM: u64 = 256 * 1024 * 1024;
pub(crate) const LEGACY_ROOTS: usize = 64;
pub(crate) const REACTION_ROOT: usize = 52;
pub(crate) const RECOVERY_ROOT: usize = 53;
pub(crate) const CONTACT_ROOTS: usize = LEGACY_ROOTS + 6 * 24;
pub(crate) const SCOPED_AUTHOR_BASE: usize = CONTACT_ROOTS + super::contacts::MAX_CONTEXTS * 24;
pub(crate) const ROOTS: usize = SCOPED_AUTHOR_BASE + super::contacts::MAX_CONTEXTS;
pub(crate) const NODE_CAP: usize = 256;
/// Contacts use explicitly tagged nodes; format5 nodes retain their old codec/cost.
pub(crate) const CONTACT_NODE_CAP: usize = 512;
pub(crate) const OWNERS: usize = super::contacts::MAX_CONTEXTS + 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    State(#[from] crate::StateError),
    #[error("indexed database: {0}")]
    Database(String),
    #[error("indexed I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("integrity blocked: {0}")]
    Integrity(&'static str),
    #[error("indexed bound: {0}")]
    Bound(&'static str),
    #[error("CreationConflict")]
    CreationConflict,
    #[error("owner claim mismatch")]
    OwnerMismatch,
    #[error("stale generation")]
    StaleGeneration,
    #[error("immutable/key conflict")]
    Conflict,
    #[error("quota or funded credit exhausted")]
    Quota,
    #[error("ConfiguredCapacity requested={requested} quota={quota}")]
    ConfiguredCapacity { requested: u64, quota: u64 },
    #[error("reopen required before resolving commit outcome")]
    ReopenRequired,
    #[error("HistoryUnavailable")]
    HistoryUnavailable,
    #[error("ExistingStateRequiresMigration")]
    ExistingStateRequiresMigration,
    #[error("InvalidCursor")]
    InvalidCursor,
    #[error("SnapshotUnavailable")]
    SnapshotUnavailable,
    #[error("RuntimeWriterRequired")]
    RuntimeWriterRequired,
    #[error("UnsupportedRuntimeProfile")]
    UnsupportedRuntimeProfile,
    #[error("policy rejected before commit: {0}")]
    PolicyRejected(&'static str),
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn db(error: impl std::fmt::Display) -> Error {
    Error::Database(error.to_string())
}

/// Fixed namespace discriminants are part of storage format5; ordinals are BE.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[repr(u8)]
pub enum Namespace {
    Event = 0,
    LaneA = 1,
    LaneB = 2,
    Projection = 3,
    Request = 4,
    Queue = 5,
    Undelivered = 6,
    ReceiptA = 7,
    ReceiptB = 8,
    Pending = 9,
    SeenA = 10,
    SeenB = 11,
    Auth = 12,
    Control = 13,
    Current = 14,
    Native = 15,
    Credit = 16,
    Author0 = 17,
    Author1 = 18,
    Author2 = 19,
    Admission = 20,
    Runtime = 21,
    RuntimeProfile = 22,
    Migration = 23,
    LegacyBudget = 24,
    Author3 = 25,
    Author4 = 26,
    Account = 27,
    GlobalRequest = 28,
    GroupCatalogue = 29,
    GroupSecrets = 30,
    GroupHistory = 31,
    GroupDelivery = 32,
    ScopedAuthor = 33,
    Reaction = 34,
    Recovery = 35,
}
impl Namespace {
    // Only via typed history reads in the contacts layout. Event stores
    // the signed wire ciphertext. The plaintext lives in Projection.
    pub(super) fn history_metadata(self) -> bool {
        matches!(self, Self::Control | Self::Current | Self::Auth | Self::Admission
            | Self::Event | Self::LaneA | Self::LaneB | Self::ReceiptA | Self::ReceiptB
            | Self::SeenA | Self::SeenB | Self::Request | Self::GlobalRequest
            // Stage 3 contains the event id and serialized retention keys only.
            | Self::Undelivered)
    }

    pub(crate) fn mutable(self) -> bool {
        matches!(
            self,
            Self::Request
                | Self::Current
                | Self::Native
                | Self::Runtime
                | Self::RuntimeProfile
                | Self::Migration
                | Self::LegacyBudget
                | Self::Account
        )
    }
    pub(crate) fn numeric(self) -> bool {
        matches!(
            self,
            Self::LaneA
                | Self::LaneB
                | Self::Queue
                | Self::Undelivered
                | Self::ReceiptA
                | Self::ReceiptB
                | Self::Pending
                | Self::Author0
                | Self::Author1
                | Self::Author2
                | Self::Author3
                | Self::Author4
        )
    }
    pub(crate) fn global(self) -> bool {
        self.author() || self.group_slot().is_some()
            || matches!(self, Self::Migration | Self::Account | Self::GlobalRequest | Self::Reaction | Self::Recovery)
    }

    pub(crate) fn group_slot(self) -> Option<usize> {
        match self {
            Self::GroupCatalogue => Some(60),
            Self::GroupSecrets => Some(61),
            Self::GroupHistory => Some(62),
            Self::GroupDelivery => Some(63),
            _ => None,
        }
    }
    pub(crate) fn author(self) -> bool {
        matches!(
            self,
            Self::Author0 | Self::Author1 | Self::Author2 | Self::Author3 | Self::Author4
        )
    }

    fn scoped_tree(self) -> Option<usize> {
        let value = self as usize;
        if value <= Self::Credit as usize || matches!(self, Self::Admission | Self::Runtime) {
            Some(value)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct Key {
    pub context: u8,
    pub namespace: Namespace,
    pub bytes: Id,
}
impl Key {
    pub fn request(context: u8, id: [u8; 16]) -> Result<Self> {
        let mut bytes = [0; 32];
        bytes[..16].copy_from_slice(&id);
        Self::hash(context, Namespace::Request, bytes)
    }
    pub fn hash(context: u8, namespace: Namespace, bytes: Id) -> Result<Self> {
        if let Some(slot) = super::scoped_contacts::ScopedSlot::from_tag(context) {
            if namespace.numeric() || namespace == Namespace::ScopedAuthor {
                return Err(Error::Bound("scoped hash key"));
            }
            return Self::scoped(slot, namespace, bytes);
        }
        if namespace == Namespace::ScopedAuthor
            || usize::from(context) > super::contacts::MAX_CONTEXTS
            || namespace.numeric()
        {
            return Err(Error::Bound("hash key"));
        }
        Ok(Self {
            context,
            namespace,
            bytes,
        })
    }

    pub(super) fn scoped(
        slot: super::scoped_contacts::ScopedSlot,
        namespace: Namespace,
        bytes: Id,
    ) -> Result<Self> {
        let key = Self {
            context: slot.tag(),
            namespace,
            bytes,
        };
        key.slot()?;
        Ok(key)
    }

    pub(super) fn scoped_slot(self) -> Option<super::scoped_contacts::ScopedSlot> {
        super::scoped_contacts::ScopedSlot::from_tag(self.context)
    }

    pub(super) fn quota_owner(self) -> u8 {
        self.scoped_slot().map_or(self.context, |slot| slot.ordinal())
    }
    pub fn ordinal(context: u8, namespace: Namespace, ordinal: u64) -> Result<Self> {
        if !namespace.numeric() {
            return Err(Error::Bound("ordinal key"));
        }
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&ordinal.to_be_bytes());
        if let Some(slot) = super::scoped_contacts::ScopedSlot::from_tag(context) {
            return Self::scoped(slot, namespace, bytes);
        }
        if usize::from(context) >= super::contacts::MAX_CONTEXTS {
            return Err(Error::Bound("ordinal context"));
        }
        Ok(Self {
            context,
            namespace,
            bytes,
        })
    }
    pub fn ordinal_value(self) -> Result<u64> {
        if !self.namespace.numeric() || self.bytes[8..] != [0; 24] {
            return Err(Error::Bound("noncanonical ordinal"));
        }
        Ok(u64::from_be_bytes(
            self.bytes[..8]
                .try_into()
                .map_err(|_| Error::Bound("ordinal"))?,
        ))
    }
    pub(crate) fn slot(self) -> Result<usize> {
        if let Some(slot) = self.scoped_slot() {
            if self.namespace.numeric() {
                self.ordinal_value()?;
            }
            if self.namespace == Namespace::Native && self.bytes != [0; 32] {
                return Err(Error::Bound("single scoped native slot"));
            }
            if matches!(self.namespace, Namespace::Request | Namespace::GlobalRequest)
                && self.bytes[16..] != [0; 16]
            {
                return Err(Error::Bound("scoped request128"));
            }
            if self.namespace == Namespace::GlobalRequest {
                return Ok(59);
            }
            if self.namespace == Namespace::ScopedAuthor {
                return Ok(SCOPED_AUTHOR_BASE + usize::from(slot.ordinal()));
            }
            let namespace = self
                .namespace
                .scoped_tree()
                .ok_or(Error::Bound("scoped context namespace"))?;
            return Ok(CONTACT_ROOTS + usize::from(slot.ordinal()) * 24 + namespace);
        }
        if self.namespace == Namespace::ScopedAuthor {
            return Err(Error::Bound("scoped author owner"));
        }
        if usize::from(self.context) > super::contacts::MAX_CONTEXTS {
            return Err(Error::Bound("context"));
        }
        if let Some(slot) = self.namespace.group_slot() {
            if usize::from(self.context) != super::contacts::MAX_CONTEXTS {
                return Err(Error::Bound("group account owner"));
            }
            return Ok(slot);
        }
        if matches!(self.namespace, Namespace::Account | Namespace::Reaction | Namespace::Recovery) {
            if usize::from(self.context) != super::contacts::MAX_CONTEXTS {
                return Err(Error::Bound("account metadata owner"));
            }
            return Ok(match self.namespace {
                Namespace::Reaction => REACTION_ROOT,
                Namespace::Recovery => RECOVERY_ROOT,
                _ => 58,
            });
        }
        if usize::from(self.context) == super::contacts::MAX_CONTEXTS {
            return Err(Error::Bound("account owner used as context"));
        }
        if self.namespace == Namespace::GlobalRequest {
            if self.bytes[16..] != [0; 16] {
                return Err(Error::Bound("global request128"));
            }
            return Ok(59);
        }
        if matches!(self.namespace, Namespace::Author3 | Namespace::Author4) {
            self.ordinal_value()?;
            return Ok(56 + self.namespace as usize - Namespace::Author3 as usize);
        }
        if self.namespace == Namespace::Migration {
            if self.context != 0 {
                return Err(Error::Bound("global migration owner"));
            }
            return Ok(51);
        }
        if self.namespace == Namespace::LegacyBudget {
            if self.bytes != [0; 32] {
                return Err(Error::Bound("legacy budget singleton"));
            }
            return Ok(usize::from(self.context) * 24 + 23);
        }
        if self.namespace == Namespace::RuntimeProfile && self.context != 0 {
            return Err(Error::Bound("runtime profile slot"));
        }
        if self.namespace.numeric() {
            self.ordinal_value()?;
        }
        if self.namespace == Namespace::Native && self.bytes != [0; 32] {
            return Err(Error::Bound("single native slot"));
        }
        if self.namespace == Namespace::Request && self.bytes[16..] != [0; 16] {
            return Err(Error::Bound("request128"));
        }
        Ok(if self.namespace.global() {
            48 + self.namespace as usize - 17
        } else {
            (if self.context < 2 {
                usize::from(self.context) * 24
            } else {
                LEGACY_ROOTS + (usize::from(self.context) - 2) * 24
            }) + self.namespace as usize
        })
    }
}

/// No implicit identity generation or adoption: caller pins both account and claim.
pub struct CreationClaim {
    pub account: Id,
    pub claim: Id,
    pub signing_secret: zeroize::Zeroizing<Id>,
    pub encryption_secret: zeroize::Zeroizing<Id>,
    pub contexts: [Id; 2],
}
#[derive(Clone, Copy, Debug)]
pub struct ExpectedOwner {
    pub account: Id,
    pub claim: Id,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub logical_quota: [u64; 2],
    pub physical_quota: u64,
    /// Additional managed files outside DB; library key/fence/lock are counted once on open.
    pub retained_external_bytes: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            logical_quota: [16 * 1024 * 1024 * 1024; 2],
            physical_quota: 48 * 1024 * 1024 * 1024,
            retained_external_bytes: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Summary {
    pub digest: Id,
    pub count: u64,
    pub used: [u64; OWNERS],
    pub reserved: [u64; OWNERS],
}
impl Summary {
    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.digest);
        out.extend_from_slice(&self.count.to_be_bytes());
        for v in self.used[..2].iter().chain(&self.reserved[..2]) {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
    pub fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let mut summary = Self {
            digest: r.id()?,
            count: r.u64()?,
            ..Self::default()
        };
        summary.used[..2].copy_from_slice(&[r.u64()?, r.u64()?]);
        summary.reserved[..2].copy_from_slice(&[r.u64()?, r.u64()?]);
        Ok(summary)
    }
    pub fn extended(&self) -> bool {
        self.used[2..]
            .iter()
            .chain(&self.reserved[2..])
            .any(|n| *n != 0)
    }
    pub fn encode_contacts(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.digest);
        out.extend_from_slice(&self.count.to_be_bytes());
        let mask = (0..OWNERS).fold(0u16, |mask, c| {
            mask | if self.used[c] != 0 || self.reserved[c] != 0 {
                1 << c
            } else {
                0
            }
        });
        out.extend_from_slice(&mask.to_be_bytes());
        for c in 0..OWNERS {
            if mask & (1 << c) != 0 {
                out.extend_from_slice(&self.used[c].to_be_bytes());
                out.extend_from_slice(&self.reserved[c].to_be_bytes());
            }
        }
    }
    pub fn decode_contacts(r: &mut Reader<'_>) -> Result<Self> {
        let mut summary = Self {
            digest: r.id()?,
            count: r.u64()?,
            ..Self::default()
        };
        let mask = r.u16()?;
        if mask >> OWNERS != 0 {
            return Err(Error::Integrity("contact summary owner mask"));
        }
        for c in 0..OWNERS {
            if mask & (1 << c) != 0 {
                summary.used[c] = r.u64()?;
                summary.reserved[c] = r.u64()?;
                if summary.used[c] == 0 && summary.reserved[c] == 0 {
                    return Err(Error::Integrity("noncanonical contact summary"));
                }
            }
        }
        Ok(summary)
    }
}

pub(crate) struct Reader<'a> {
    raw: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    pub fn new(raw: &'a [u8]) -> Self {
        Self { raw, pos: 0 }
    }
    pub fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(count)
            .ok_or(Error::Integrity("length"))?;
        let result = self
            .raw
            .get(self.pos..end)
            .ok_or(Error::Integrity("truncated"))?;
        self.pos = end;
        Ok(result)
    }
    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn id(&mut self) -> Result<Id> {
        self.take(32)?
            .try_into()
            .map_err(|_| Error::Integrity("id"))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(
            self.take(8)?
                .try_into()
                .map_err(|_| Error::Integrity("u64"))?,
        ))
    }
    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(
            self.take(2)?
                .try_into()
                .map_err(|_| Error::Integrity("u16"))?,
        ))
    }
    pub fn end(&self) -> Result<()> {
        if self.pos != self.raw.len() {
            return Err(Error::Integrity("trailing bytes"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub enum Mutation {
    Put {
        key: Key,
        value: Vec<u8>,
    },
    /// Raw retirement is rejected; use the typed CreditAction transitions.
    Retire {
        key: Key,
        replacement: Key,
    },
}
impl Mutation {
    pub fn put(key: Key, value: Vec<u8>) -> Self {
        Self::Put { key, value }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct CommitReport {
    pub generation: u64,
    pub commit_id: Id,
    pub encoded_plan_bytes: u64,
    pub nodes_read: u64,
    pub values_read: u64,
    pub changed_nodes: u64,
    /// Conservative app-owned live-buffer bound, from live overlay sizes plus input/plan budgets.
    pub app_buffer_bound_bytes: u64,
    pub duplicate: bool,
    /// Exact entry created by this commit. Empty on retries and failed writes.
    #[serde(skip)]
    pub(crate) enqueued: Option<(u8, [u8; 16], u64)>,
    #[serde(skip)]
    pub incoming: super::notifications::Effects,
}
impl CommitReport {
    pub fn queued_sequence(&self, context: u8, request: [u8; 16]) -> Option<u64> {
        let (c, id, sequence) = self.enqueued?;
        (c == context && id == request).then_some(sequence)
    }
}
