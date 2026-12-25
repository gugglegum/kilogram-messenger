//! A3-S1 library boundary. No wire, enrollment, native engine or live migration entrypoint.
macro_rules! profiled {
    ($phase:ident, $operation:expr) => {{
        #[cfg(test)]
        {
            crate::vault::indexed_dialog::profile::measure(
                crate::vault::indexed_dialog::profile::Phase::$phase,
                || $operation,
            )
        }
        #[cfg(not(test))]
        {
            $operation
        }
    }};
}
#[path = "indexed_dialog/backend.rs"]
mod backend;
#[path = "indexed_dialog/attachment_store.rs"]
pub mod attachment_store;
#[path = "indexed_dialog/attachments.rs"]
mod attachments;
pub use attachments::{AttachmentChange, AttachmentCopy, AttachmentState, DownloadProblem, ExportContent, ExportIssue, ExportOperation, ExportResult, ExportReview};
#[path = "indexed_dialog/contacts.rs"]
pub mod contacts;
#[path = "indexed_dialog/contacts_root.rs"]
mod contacts_root;
#[path = "indexed_dialog/contacts_runtime.rs"]
mod contacts_runtime;
mod recovery;
mod recovery_root;
pub use recovery::{PreparationPermission as DirectRecoveryPreparationPermission, EditPreparationPermission as EditDirectRecoveryPreparationPermission, PreparationProgress as DirectRecoveryPreparationProgress, SavePreparationProgress as SaveDirectRecoveryPreparationProgress};
pub use recovery::Readout as DirectRecoveryReadout;
pub use recovery::{NativeFinalReadout as DirectNativeFinalReadout, NativePeerEvidence as DirectNativePeerEvidence, PromoteNative as PromoteDirectNative};
pub use recovery::{ObservedProvisionalRefusal, SaveObservedProvisionalRefusal, NativeCheckpoint as DirectNativeCheckpoint, SaveNativeCheckpoint as SaveDirectNativeCheckpoint,
    ReviewBasis as DirectRecoveryReviewBasis};
pub use recovery::{EditReview as EditDirectRecoveryReview, ReviewEdit as DirectRecoveryReviewEdit,
    StoredReview as StoredDirectRecoveryReview, VotedDirection as VotedRecoveryDirection};
pub use recovery::{LocalProposal as LocalRecoveryProposal, StoreLocalProposal as StoreLocalRecoveryProposal, ProposalSource as DirectRecoveryProposalSource, PeerCandidate as RecoveryPeerCandidate, StorePeerCandidate as StoreRecoveryPeerCandidate};
pub use recovery::{Edit as RecoverySettingsEdit, ReadyDirect as ReadyDirectRecovery, Scope as RecoveryScope, Settings as RecoverySettings, Update as RecoverySettingsUpdate};
pub use recovery::{ConsentUpdate as DirectRecoveryConsent, Cutover as DirectRecoveryCutover, CutoverPhase as DirectRecoveryPhase, RenewStagedConsent as RenewStagedDirectConsent, Selection as DirectRecoverySelection};
pub use recovery::{RouteReserve as RecoveryRouteReserve, RouteWatermark as RecoveryRouteWatermark};
pub use recovery::{ActiveDirectRoute, CancelProvisionalDirectFinal, OutcomeStorage as DirectRecoveryOutcomeStorage, RefusalSource as DirectRecoveryRefusalSource, ResumeRefusedConsent as ResumeRefusedDirectConsent, SaveDirectRecoveryRefusal};
pub use recovery::{CommitLocal as CommitDirectRecovery, PeerCommit as DirectRecoveryPeerCommit, PeerPrepared as DirectRecoveryPeerPrepared, SaveStage as SaveDirectRecoveryStage, Stage as DirectRecoveryStage};
mod scoped_contacts;
pub mod groups;
pub mod reading;
pub mod reactions;
pub mod replies;
pub mod revisions;
pub mod forwarding;
pub mod notifications;
pub mod group_attachments;
pub use contacts_runtime::*;
pub use scoped_contacts::{ScopedCutoverDecision, ScopedCutoverRead, ScopedPairInstall, ScopedPairKeys, ScopedPairPrepare, ScopedPairSummary, ScopedRetiredCutover, scoped_context_at, scoped_context_index};
pub use scoped_contacts::{DisclosureDirection, DisclosureOperation, ScopedDisclosure, ScopedDisclosureChange};
pub use scoped_contacts::{ScopedAdvanceBasis, ScopedAdvanceLane, ScopedAdvanceStage, ScopedPermissionRenewal};
#[path = "indexed_dialog/credits.rs"]
mod credits;
#[path = "indexed_dialog/history.rs"]
mod history;
#[path = "indexed_dialog/history_segments.rs"]
mod history_segments;
#[path = "indexed_dialog/history_codec.rs"]
mod history_codec;
#[path = "indexed_dialog/history_cursor.rs"]
mod history_cursor;
#[path = "indexed_dialog/history_types.rs"]
mod history_types;
#[path = "indexed_dialog/migration7.rs"]
pub mod migration7;
#[cfg(test)]
#[path = "indexed_dialog/profile.rs"]
mod profile;
#[cfg(feature = "verification-scoped-fixture")]
#[path = "indexed_dialog/direct_probe.rs"]
pub mod direct_probe;
#[path = "indexed_dialog/runtime2.rs"]
mod runtime2;
#[path = "indexed_dialog/checked_envelopes.rs"]
mod checked_envelopes;
#[path = "authenticated_index.rs"]
mod tree;
#[path = "indexed_dialog/types.rs"]
mod types;
#[path = "indexed_dialog/verified_values.rs"]
mod verified_values;
use super::{
    EncryptedStateVault, MANIFEST_KEY, META_TABLE, ORDERED_ACCOUNT_FENCE, STATE_VAULT_FILE,
    STATE_VAULT_KEY_FILE, VaultManifest,
};
use crate::{
    StateDirectoryLock,
    key_provider::{load_master_key, load_or_create_master_key},
};
pub use backend::BackendStats;
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadInPlace, Payload},
};
pub use credits::{CreditAction, CreditReport, PendingView};
pub use history::protocol2::{
    HistoryCheckpointRead, HistoryNativeRecord, HistoryProtocol2Binding, HistoryProtocol2Operation,
    HistoryReadable2, HistorySeenRecord,
};
pub use history::{HistoryPage, HistoryPosition};
pub use history_cursor::HistoryCursor;
pub use history_types::{HistoryReaction, HistoryReply, HistoryRevision};
pub use history_types::{
    HistoryAttachment, HistoryAttachmentView, HistoryAuth, HistoryBody, HistoryCapture, HistoryExtras, HistoryInit, HistoryNativeTransition,
    HistoryOperation, HistoryParent, HistoryPending, HistoryReadStats, HistoryRepair,
    HistoryRequestOutcome, HistoryRow, HistoryScope, HistorySeen, PreparedReadable,
};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
pub use runtime2::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
pub use types::*;
use types::{NODE_CAP, ROOTS, Reader, Summary, db};
use zeroize::Zeroizing;

const NODES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("od2-nodes-v5");
const VALUES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("od2-values-v5");
pub(super) const ANCHOR: &str = "od2-root-v5";

// Conservative recovery fence: never run an old filesystem journal over schema5.
pub(crate) fn has_indexed_anchor(
    root: &std::path::Path,
) -> std::result::Result<bool, crate::StateError> {
    if !super::ordered::has_ordered_fence(root)? {
        return Ok(false);
    }
    let path = root.join(STATE_VAULT_FILE);
    if !crate::path_exists(&path)? {
        return Ok(false);
    }
    crate::reject_symlink(&path)?;
    let mut builder = Database::builder();
    builder.set_cache_size(64 * 1024 * 1024);
    let database = builder.open(&path).map_err(super::vault_database_error)?;
    let tx = database.begin_read().map_err(super::vault_database_error)?;
    let table = match tx.open_table(META_TABLE) {
        Ok(t) => t,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(false),
        Err(e) => return Err(super::vault_database_error(e)),
    };
    if table
        .get(ANCHOR)
        .map_err(super::vault_database_error)?
        .is_some()
    {
        return Ok(true);
    }
    if let Some(raw) = table
        .get(MANIFEST_KEY)
        .map_err(super::vault_database_error)?
    {
        let manifest: VaultManifest = postcard::from_bytes(raw.value())
            .map_err(|_| crate::StateError::VaultManifestMismatch)?;
        return Ok(manifest.schema_version == 5);
    }
    Ok(false)
}

struct CryptoKeys {
    node: Zeroizing<Id>,
    value: Zeroizing<Id>,
    integrity: Zeroizing<Id>,
    lookup: Zeroizing<Id>,
    cursor: Zeroizing<Id>,
    // Shared only by Work snapshots of this open Vault. Contains no stage bytes.
    checked_direct_stage: std::sync::Mutex<Option<(Id, Id)>>,
    checked_history_auth: history::protocol2::CheckedHistoryAuth,
    history_sources: history::protocol2::SourceDecodings,
    checked_nodes: checked_envelopes::Nodes,
    checked_pages: tree::pages::Cache,
    checked_metadata: checked_envelopes::Metadata,
    checked_shapes: checked_envelopes::Shapes,
    // Only lookup coordinates. Never cache node contents or proof of presence here.
    addresses: std::sync::Mutex<std::collections::HashMap<Vec<u8>, Id>>,
    event_signatures: kilogram_protocol::ordered_dialog_v2::EventSignatures2,
}
#[derive(Clone)]
struct Crypto {
    queue_pack: queue_pack::Pack,
    // Pure public credential verification, independent of the database
    // snapshot. Reusable across reopen under the same retained owner lease.
    checked_pairs: std::sync::Arc<scoped_contacts::CheckedPairs>,
    keys: std::sync::Arc<CryptoKeys>,
    incarnation: Id,
    contexts: [Id; 2],
    account: Id,
    contacts: Option<(contacts::Directory, bool)>,
    scoped: Option<std::sync::Arc<[Option<scoped_contacts::ScopedPairAddress>; contacts::MAX_RELATIONSHIPS]>>,
    recovery: Option<std::sync::Arc<recovery_root::RecoveryRoot>>,
}
impl std::ops::Deref for Crypto {
    type Target = CryptoKeys;
    fn deref(&self) -> &Self::Target {
        &self.keys
    }
}
impl Crypto {
    fn new(master: &Id, incarnation: Id, contexts: [Id; 2], account: Id) -> Self {
        Self {
            queue_pack: None,
            checked_pairs: Default::default(),
            keys: std::sync::Arc::new(CryptoKeys {
                node: Zeroizing::new(blake3::derive_key("kilogram a3 v5 node encryption", master)),
                value: Zeroizing::new(blake3::derive_key(
                    "kilogram a3 v5 value encryption",
                    master,
                )),
                integrity: Zeroizing::new(blake3::derive_key("kilogram a3 v5 integrity", master)),
                lookup: Zeroizing::new(blake3::derive_key("kilogram a3 v5 lookup", master)),
                cursor: Zeroizing::new(blake3::derive_key("kilogram a3 v5 cursor", master)),
                checked_direct_stage: std::sync::Mutex::new(None),
                checked_history_auth: Default::default(),
                history_sources: Default::default(),
                checked_nodes: Default::default(),
                checked_pages: Default::default(),
                checked_metadata: Default::default(),
                checked_shapes: Default::default(),
                addresses: Default::default(),
                event_signatures: Default::default(),
            }),
            incarnation,
            contexts,
            account,
            contacts: None,
            scoped: None,
            recovery: None,
        }
    }
    fn with_contacts(
        mut self,
        directory: contacts::Directory,
        legacy_origin: bool,
    ) -> Result<Self> {
        directory.validate()?;
        if legacy_origin
            && directory
                .relationships
                .first()
                .is_none_or(|r| r.contexts != self.contexts)
        {
            return Err(Error::Integrity("legacy crypto directory binding"));
        }
        self.contacts = Some((directory, legacy_origin));
        Ok(self)
    }
    fn scope(&self, scope: u16) -> Result<contacts::Scope> {
        if usize::from(scope) >= types::CONTACT_ROOTS {
            let (slot, namespace) = scoped_contacts::tree_position(usize::from(scope))?;
            let pair = self.scoped.as_ref().ok_or(Error::UnsupportedRuntimeProfile)?
                .get(slot.logical_slot()).and_then(Option::as_ref).ok_or(Error::OwnerMismatch)?;
            return Ok(contacts::Scope::ScopedContact {
                pair: pair.scope.id,
                pair_incarnation: pair.scope.incarnation,
                wire: pair.wire[slot.wire_slot()],
                namespace,
                recovered_epoch: self.recovery.as_ref().and_then(|root| root.active_scope(slot)),
            });
        }
        // Existing prefix encodings use their original one-byte slot.
        let scope = u8::try_from(scope).map_err(|_| Error::Bound("legacy tree scope"))?;
        let Some((directory, legacy)) = &self.contacts else {
            return if scope < 64 {
                Ok(contacts::Scope::Legacy(scope))
            } else {
                Err(Error::Bound("legacy crypto scope"))
            };
        };
        if (48..64).contains(&scope) {
            return Ok(if *legacy && (scope < 56 || scope == 63) {
                contacts::Scope::Legacy(scope)
            } else {
                contacts::Scope::Account(scope)
            });
        }
        let (ordinal, namespace) = if scope < 48 {
            (scope / 24, scope % 24)
        } else {
            (2 + (scope - 64) / 24, (scope - 64) % 24)
        };
        let context = directory.context(ordinal)?;
        Ok(if *legacy && ordinal < 2 {
            contacts::Scope::Legacy(scope)
        } else {
            contacts::Scope::Contact {
                reference: context.reference(),
                namespace,
            }
        })
    }
    fn aad(&self, scope: u16, kind: &[u8], address: Id) -> Result<Vec<u8>> {
        let mut aad = self
            .scope(scope)?
            .prefix(self.incarnation, self.account, self.contexts)?;
        aad.extend_from_slice(&(kind.len() as u16).to_be_bytes());
        aad.extend_from_slice(kind);
        aad.extend_from_slice(&address);
        Ok(aad)
    }
    fn address(&self, scope: u16, kind: &[u8], key: &[u8]) -> Result<Id> {
        // The lookup key belongs to this open Vault. Include the complete
        // domain, context and incarnation, even when a physical slot is reused.
        let mut input = self.aad(scope, kind, [0; 32])?;
        input.extend_from_slice(key);
        Ok(self.lookup_address(&input))
    }
    fn lookup_address(&self, input: &[u8]) -> Id {
        let mut memo = if input.len() <= 320 {
            self.addresses.try_lock().ok()
        } else {
            None
        };
        if let Some(address) = memo.as_ref().and_then(|m| m.get(input)) {
            return *address;
        }
        let address = *blake3::keyed_hash(&self.lookup, input).as_bytes();
        if let Some(ref mut entries) = memo {
            if entries.len() >= 512 {
                entries.clear();
            }
            entries.insert(input.to_vec(), address);
        }
        address
    }
    // Build the exact domain once per read/write. Only the lookup includes
    // the key. Sealing binds the physical address, hashing uses a zero slot.
    fn value_binding(&self, scope: u16, key: &Id) -> Result<(Id, Vec<u8>)> {
        let mut aad = self.aad(scope, b"value", [0; 32])?;
        let prefix = aad.len() - 32;
        aad.extend_from_slice(key);
        let address = self.lookup_address(&aad);
        aad.truncate(prefix);
        aad.extend_from_slice(&address);
        Ok((address, aad))
    }
    fn value_hash(&self, aad: &[u8], bytes: &[u8]) -> Id {
        let mut h = blake3::Hasher::new_keyed(&self.integrity);
        h.update(&aad[..aad.len() - 32]);
        h.update(&[0; 32]);
        h.update(bytes);
        *h.finalize().as_bytes()
    }
    fn hash(&self, scope: u16, kind: &[u8], bytes: &[u8]) -> Result<Id> {
        let mut h = blake3::Hasher::new_keyed(&self.integrity);
        h.update(&self.aad(scope, kind, [0; 32])?);
        h.update(bytes);
        Ok(*h.finalize().as_bytes())
    }
    fn remember_shape(
        &self, namespace: Namespace, address: &Id, aad: &[u8], raw: &[u8], plain: &[u8], hash: Id,
    ) {
        use checked_envelopes::Shape;
        if raw.len() > checked_envelopes::SHAPE_CAP {
            return;
        }
        let shape = match namespace {
            Namespace::Native => Some(Shape::Native(plain.len(), *blake3::hash(plain).as_bytes())),
            Namespace::Queue => Some(Shape::Queue),
            Namespace::Projection => history::text_link(plain).map(Shape::Text),
            _ => None,
        };
        if let Some(shape) = shape {
            self.checked_shapes.remember(address, aad, raw, || (shape, hash, plain.len() as u64));
        }
    }

    fn seal_node(&self, aad: &[u8], plain: &[u8], out: &mut [u8]) -> Result<()> {
        profiled!(NodeSeal, seal_into(&self.node, aad, plain, out))
    }
    fn open_node(&self, aad: &[u8], raw: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        #[cfg(feature = "verification-scoped-fixture")]
        direct_probe::opened(None, raw);
        profiled!(
            NodeOpen,
            open(
                &self.node,
                aad,
                raw,
                if self.contacts.is_some() {
                    types::CONTACT_NODE_CAP
                } else {
                    NODE_CAP
                },
            )
        )
    }
}
fn seal(key: &Id, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![0; plain.len() + 41];
    seal_into(key, aad, plain, &mut out)?;
    Ok(out)
}

fn seal_into(key: &Id, aad: &[u8], plain: &[u8], out: &mut [u8]) -> Result<()> {
    if out.len().checked_sub(41) != Some(plain.len()) {
        return Err(Error::Integrity("envelope buffer"));
    }
    let (header, bytes) = out.split_at_mut(25);
    header[0] = 5;
    getrandom::fill(&mut header[1..]).map_err(|_| Error::Bound("secure random"))?;
    let (body, tag) = bytes.split_at_mut(plain.len());
    body.copy_from_slice(plain);
    let cipher = XChaCha20Poly1305::new(key.into());
    let mac = cipher
        .encrypt_in_place_detached(XNonce::from_slice(&header[1..]), aad, body)
        .map_err(|_| {
            body.fill(0);
            Error::Integrity("encrypt")
        })?;
    tag.copy_from_slice(&mac);
    Ok(())
}
fn open(key: &Id, aad: &[u8], raw: &[u8], cap: usize) -> Result<Zeroizing<Vec<u8>>> {
    if raw.len() < 41 || raw.len() > cap || raw[0] != 5 {
        return Err(Error::Integrity("envelope bound/version"));
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(
            XNonce::from_slice(&raw[1..25]),
            Payload {
                msg: &raw[25..],
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| Error::Integrity("AEAD"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RootLayout {
    Component5,
    Runtime6,
    Migrated7,
    RuntimeContacts8,
    RuntimeAttachments9,
    RuntimeGroups10,
    RuntimeGroupFiles11,
    RuntimeChannels12,
    RuntimeRevisions13,
    RuntimeScoped14,
    RuntimeReading15,
    RuntimeReplies16,
    RuntimeReactions17,
    RuntimeForwarding18,
    RuntimeNotifications19,
    RuntimeRecovery20,
}
impl RootLayout {
    fn is_contacts(self) -> bool {
        matches!(self, Self::RuntimeContacts8) || self.supports_attachments()
    }

    fn supports_attachments(self) -> bool {
        matches!(self, Self::RuntimeAttachments9) || self.supports_groups()
    }

    fn supports_groups(self) -> bool {
        matches!(self, Self::RuntimeGroups10) || self.supports_group_files()
    }

    fn supports_group_files(self) -> bool {
        matches!(self, Self::RuntimeGroupFiles11) || self.supports_channels()
    }

    fn supports_channels(self) -> bool {
        matches!(self, Self::RuntimeChannels12) || self.supports_revisions()
    }

    fn supports_revisions(self) -> bool {
        matches!(self, Self::RuntimeRevisions13) || self.scoped()
    }

    fn scoped(self) -> bool {
        matches!(self, Self::RuntimeScoped14) || self.reading()
    }

    fn reading(self) -> bool {
        self == Self::RuntimeReading15 || self.replies()
    }

    fn replies(self) -> bool {
        self == Self::RuntimeReplies16 || self.reactions()
    }

    fn reactions(self) -> bool {
        self == Self::RuntimeReactions17 || self.forwarding()
    }

    fn forwarding(self) -> bool {
        self == Self::RuntimeForwarding18 || self.notifications()
    }

    fn notifications(self) -> bool {
        matches!(self, Self::RuntimeNotifications19 | Self::RuntimeRecovery20)
    }
}

#[derive(Clone, Eq, PartialEq)]
struct Root {
    layout: RootLayout,
    incarnation: Id,
    account: Id,
    claim: Id,
    signing: Zeroizing<Id>,
    encryption: Zeroizing<Id>,
    contexts: [Id; 2],
    generation: u64,
    commit_id: Id,
    request_digest: Id,
    roots: Box<[Summary; ROOTS]>,
    ledger: [credits::Ledger; 2],
    contacts: Option<Box<contacts_root::ContactsRoot>>,
}
impl Root {
    fn encode(&self) -> Zeroizing<Vec<u8>> {
        if self.layout.is_contacts() {
            return self.encode_contacts();
        }
        let mut out = Zeroizing::new(Vec::with_capacity(8192));
        match self.layout {
            RootLayout::Component5 => out.push(5),
            RootLayout::Runtime6 => out.extend_from_slice(b"\x06KGOD2RT\0\x00\x01"),
            RootLayout::Migrated7 => out.extend_from_slice(b"\x07KGOD2MG\0\x00\x01"),
            _ => return self.encode_contacts(),
        }
        for id in [
            self.incarnation,
            self.account,
            self.claim,
            *self.signing,
            *self.encryption,
            self.contexts[0],
            self.contexts[1],
        ] {
            out.extend(id);
        }
        out.extend(self.generation.to_be_bytes());
        out.extend(self.commit_id);
        out.extend(self.request_digest);
        for summary in &self.roots[..types::LEGACY_ROOTS] {
            summary.encode(&mut out);
        }
        for ledger in &self.ledger {
            ledger.encode(&mut out);
        }
        out
    }
    fn decode(raw: &[u8]) -> Result<Self> {
        if raw.len() > 32 * 1024 {
            return Err(Error::Integrity("anchor cap"));
        }
        if matches!(raw.first(), Some(8..=20)) {
            return Self::decode_contacts(raw);
        }
        let mut r = Reader::new(raw);
        let layout = match r.byte()? {
            5 => RootLayout::Component5,
            6 if r.take(10)? == b"KGOD2RT\0\x00\x01" => RootLayout::Runtime6,
            7 if r.take(10)? == b"KGOD2MG\0\x00\x01" => RootLayout::Migrated7,
            _ => return Err(Error::Integrity("anchor version/layout")),
        };
        let incarnation = r.id()?;
        let account = r.id()?;
        let claim = r.id()?;
        let signing = Zeroizing::new(r.id()?);
        let encryption = Zeroizing::new(r.id()?);
        let contexts = [r.id()?, r.id()?];
        let generation = r.u64()?;
        let commit_id = r.id()?;
        let request_digest = r.id()?;
        let mut roots = empty_roots()?;
        for s in &mut roots[..types::LEGACY_ROOTS] {
            *s = Summary::decode(&mut r)?;
            if s.count == 0 && *s != Summary::default() {
                return Err(Error::Integrity("empty root"));
            }
        }
        let ledger = [
            credits::Ledger::decode(&mut r)?,
            credits::Ledger::decode(&mut r)?,
        ];
        r.end()?;
        let result = Self {
            layout,
            incarnation,
            account,
            claim,
            signing,
            encryption,
            contexts,
            generation,
            commit_id,
            request_digest,
            roots,
            ledger,
            contacts: None,
        };
        result.check()?;
        Ok(result)
    }
    fn totals(&self) -> Result<([u64; 2], [u64; 2])> {
        let mut used = [0u64; 2];
        let mut reserved = [0u64; 2];
        for summary in self.roots.iter() {
            for c in 0..2 {
                used[c] = used[c]
                    .checked_add(summary.used[c])
                    .ok_or(Error::Bound("used total"))?;
                reserved[c] = reserved[c]
                    .checked_add(summary.reserved[c])
                    .ok_or(Error::Bound("reserved total"))?;
            }
        }
        Ok((used, reserved))
    }
    fn check(&self) -> Result<()> {
        if self.layout.is_contacts() {
            return self.check_contacts();
        }
        // Legacy codecs/owners must never silently discard extended accounting.
        if self.contacts.is_some() || self.roots.iter().any(Summary::extended) {
            return Err(Error::Integrity("contacts accounting in legacy layout"));
        }
        if self.roots[types::LEGACY_ROOTS..]
            .iter()
            .any(|s| *s != Summary::default())
        {
            return Err(Error::Integrity("contact roots in legacy layout"));
        }
        if self.contexts[0] == self.contexts[1]
            || self.account == [0; 32]
            || self.claim == [0; 32]
            || self.generation == 0
        {
            return Err(Error::Integrity("anchor identity/generation"));
        }
        match self.layout {
            RootLayout::Component5 => {
                if [21, 22, 23, 45, 46, 47, 51]
                    .into_iter()
                    .any(|s| self.roots[s] != Summary::default())
                {
                    return Err(Error::Integrity("component runtime slots"));
                }
            }
            RootLayout::Runtime6 => {
                if self.roots[22].count != 1
                    || self.roots[22].used[1] != 0
                    || self.roots[22].reserved[1] != 0
                    || [17, 18, 19, 23, 41, 42, 43, 46, 47]
                        .into_iter()
                        .chain(50..ROOTS)
                        .any(|s| self.roots[s] != Summary::default())
                {
                    return Err(Error::Integrity("runtime profile root"));
                }
            }
            RootLayout::Migrated7 => {
                if self.roots[22].count != 1
                    || self.roots[22].used[1] != 0
                    || self.roots[22].reserved[1] != 0
                    || self.roots[51].count < 5
                    || self.roots[51].used[1] != 0
                    || self.roots[51].reserved[1] != 0
                    || [17, 18, 19, 41, 42, 43, 46]
                        .into_iter()
                        .chain(52..ROOTS)
                        .any(|s| self.roots[s] != Summary::default())
                {
                    return Err(Error::Integrity("migrated root layout"));
                }
            }
            _ => return Err(Error::UnsupportedRuntimeProfile),
        }
        let (used, reserved) = self.totals()?;
        for c in 0..2 {
            self.ledger[c].check(used[c], reserved[c])?;
            let mut control = self.roots[c * 24 + Namespace::Control as usize].used[c]
                .checked_add(self.roots[c * 24 + Namespace::Current as usize].used[c])
                .and_then(|v| {
                    v.checked_add(self.roots[c * 24 + Namespace::Native as usize].used[c])
                })
                .ok_or(Error::Bound("control budget"))?;
            if matches!(self.layout, RootLayout::Runtime6 | RootLayout::Migrated7) {
                control = control
                    .checked_add(self.roots[c * 24 + 21].used[c])
                    .and_then(|v| v.checked_add(self.roots[c * 24 + 21].reserved[c]))
                    .and_then(|v| v.checked_add(self.roots[22].used[c]))
                    .and_then(|v| v.checked_add(self.roots[22].reserved[c]))
                    .ok_or(Error::Bound("runtime control budget"))?;
            }
            if self.layout == RootLayout::Migrated7 {
                control = control
                    .checked_add(self.roots[c * 24 + 15].reserved[c])
                    .and_then(|n| {
                        n.checked_add(if self.roots[c * 24 + 23].count == 1 {
                            4096 + 585
                        } else {
                            0
                        })
                    })
                    .ok_or(Error::Bound("migration control budget"))?;
            }
            if control > 4 * 1024 * 1024 {
                return Err(Error::Quota);
            }
        }
        Ok(())
    }
}

#[path = "indexed_dialog/queue_pack.rs"]
mod queue_pack;

fn read_root<M: ReadableTable<&'static str, &'static [u8]>>(
    tx: &redb::ReadTransaction,
    meta: &M,
    master: &Id,
    expected: RootLayout,
) -> Result<Root> {
    let (root, pack) = read_state(tx, meta, master, expected)?;
    if pack.is_some() {
        return Err(Error::UnsupportedRuntimeProfile);
    }
    Ok(root)
}

fn read_state<M: ReadableTable<&'static str, &'static [u8]>>(
    tx: &redb::ReadTransaction,
    meta: &M,
    master: &Id,
    expected: RootLayout,
) -> Result<(Root, queue_pack::Pack)> {
    let manifest = meta
        .get(MANIFEST_KEY)
        .map_err(db)?
        .ok_or(Error::Integrity("manifest missing"))?;
    if manifest.value().len() > 256 {
        return Err(Error::Integrity("sentinel cap"));
    }
    let manifest: VaultManifest =
        postcard::from_bytes(manifest.value()).map_err(|_| Error::Integrity("schema sentinel"))?;
    if manifest.schema_version == 4 && expected == RootLayout::Runtime6 {
        return Err(Error::ExistingStateRequiresMigration);
    }
    if manifest.schema_version != 5 || manifest.record_count != 0 || manifest.plaintext_bytes != 0 {
        return Err(Error::OwnerMismatch);
    }
    let anchor = meta
        .get(ANCHOR)
        .map_err(db)?
        .ok_or(Error::Integrity("anchor missing"))?;
    let raw = anchor.value();
    if raw.len() < 73 || raw.len() > 32 * 1024 {
        return Err(Error::Integrity("anchor envelope"));
    }
    if *blake3::hash(raw).as_bytes() != manifest.snapshot_id {
        return Err(Error::Integrity("sentinel digest"));
    }
    let incarnation: Id = raw[..32]
        .try_into()
        .map_err(|_| Error::Integrity("incarnation"))?;
    let derived = Zeroizing::new(blake3::derive_key(
        "kilogram a3 v5 value encryption",
        master,
    ));
    let plain = open(&derived, &root_aad(incarnation), &raw[32..], 32 * 1024)?;
    let fixed = root_parts::load(tx)?;
    let (payload, pack) = queue_pack::unwrap(&plain, queue_pack::load(tx, meta)?.as_deref())?;
    let (root, _) = root_parts::decode(&derived, incarnation, payload, fixed.as_deref())?;
    if pack.is_some() && !root.layout.scoped() {
        return Err(Error::Integrity("queue pack layout"));
    }
    if root.incarnation != incarnation {
        return Err(Error::Integrity("incarnation binding"));
    }
    Ok((root, pack))
}

#[derive(Clone, Copy)]
enum ReadReuse<'a> {
    QueueCandidate(&'a [u8]),
    Transaction,
    Metadata,
    EmptyPreNative,
    Structure,
}

enum VerifiedRead {
    Bytes(Vec<u8>),
    Structure(checked_envelopes::Shape),
}

#[path = "indexed_dialog/root_parts.rs"]
mod root_parts;

struct PublishedAnchor {
    directory: root_parts::Directory,
    // Owned by this exact committed generation. A write, reopen or change
    // of account cannot carry a decoded runtime view across the boundary.
    snapshot: Option<Box<runtime2::ProvedSnapshot>>,
    raw: Vec<u8>,
    sentinel: Vec<u8>,
    // Retain a typed copy of the exact root for this generation. Equality
    // includes all mutable policy, quota, ledger and tree fields.
    committed: Box<Root>,
}

pub struct IndexedDialogVault {
    // Only the last successfully committed root in this open Vault. On a
    // reopen, quota change or byte mismatch the full decode remains mandatory.
    published_anchor: Option<PublishedAnchor>,
    vault: EncryptedStateVault,
    _lease: StateDirectoryLock,
    crypto: Crypto,
    root: Root,
    backend: backend::BackendControl,
    poisoned: bool,
    projection_generation: u64,
}
struct LoadedCore {
    vault: EncryptedStateVault,
    crypto: Crypto,
    root: Root,
    backend: backend::BackendControl,
}
enum CommitInput {
    Contacts(Box<contacts_runtime::AccountOperation>),
    Forward(Box<forwarding::Commit>),
    Existing7(Box<migration7::live1::ExistingOperation7>),
    Legacy1(Box<migration7::live1::L1Operation>),
    Runtime2(Box<RuntimeOperation>),
    Migration7(Box<migration7::Operation>),
    Protocol2 {
        context: u8,
        operation: Box<HistoryProtocol2Operation>,
    },
    Generic {
        mutations: Vec<Mutation>,
        credits: Vec<CreditAction>,
    },
    History {
        context: u8,
        operation: Box<HistoryOperation>,
    },
    #[cfg(test)]
    HistoryFixture {
        context: u8,
        rows: Vec<PreparedReadable>,
    },
    #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
    RevisionEpochFixture { context: u8, expected: Id, replacement: Id },
    #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
    RevisionQuotaFixture(bool),
    #[cfg(test)]
    RevisionWaitingFixture(Vec<(revisions::Location, Id, revisions::Outcome)>),
}
impl IndexedDialogVault {
    pub fn create(lease: StateDirectoryLock, claim: CreationClaim, config: Config) -> Result<Self> {
        Self::create_inner(lease, claim, config, None, None, false)
    }
    fn create_inner(
        lease: StateDirectoryLock,
        claim: CreationClaim,
        config: Config,
        enrollment: Option<RuntimeEnrollment>,
        mut bootstrap_hook: Option<&mut dyn FnMut(RuntimeBootstrapPoint) -> Result<()>>,
        contacts_account: bool,
    ) -> Result<Self> {
        for entry in fs::read_dir(lease.root())? {
            if entry?.file_name() != crate::LOCK_FILE {
                return Err(Error::CreationConflict);
            }
        }
        if claim.account == [0; 32]
            || claim.claim == [0; 32]
            || (!contacts_account && claim.contexts[0] == claim.contexts[1])
            || (contacts_account && (claim.contexts != [[0; 32]; 2] || enrollment.is_none()))
        {
            return Err(Error::Bound("explicit owner/context claim"));
        }
        fs::create_dir_all(lease.root().join("ratchet/sessions"))?;
        crate::write_staged_file(
            &lease.root().join("ratchet/account.pickle"),
            ORDERED_ACCOUNT_FENCE,
        )?;
        if let Some(hook) = bootstrap_hook.as_mut() {
            hook(RuntimeBootstrapPoint::Fenced)?;
        }
        let key = load_or_create_master_key(&lease.root().join(STATE_VAULT_KEY_FILE))?;
        let config = account_external(lease.root(), config)?;
        let (backend, control) =
            backend::Backend::open(&lease.root().join(STATE_VAULT_FILE), true, config)?;
        let mut builder = Database::builder();
        builder.set_cache_size(64 * 1024 * 1024);
        let database = builder.create_with_backend(backend).map_err(db)?;
        let mut incarnation = [0; 32];
        getrandom::fill(&mut incarnation).map_err(|_| Error::Bound("random"))?;
        let root = Root {
            layout: if contacts_account {
                RootLayout::RuntimeContacts8
            } else if enrollment.is_some() {
                RootLayout::Runtime6
            } else {
                RootLayout::Component5
            },
            incarnation,
            account: claim.account,
            claim: claim.claim,
            signing: claim.signing_secret,
            encryption: claim.encryption_secret,
            contexts: claim.contexts,
            generation: 1,
            commit_id: [0; 32],
            request_digest: [0; 32],
            roots: empty_roots()?,
            ledger: if contacts_account {
                [
                    credits::Ledger::migration_unfunded(0),
                    credits::Ledger::migration_unfunded(0),
                ]
            } else {
                [
                    credits::Ledger::new(config.logical_quota[0])?,
                    credits::Ledger::new(config.logical_quota[1])?,
                ]
            },
            contacts: contacts_account
                .then(|| Box::new(contacts_root::ContactsRoot::empty(config.logical_quota))),
        };
        if root.layout == RootLayout::Component5 {
            root.check()?;
        }
        let crypto = root.crypto(&key.master_key.0)?;
        let vault = EncryptedStateVault {
            root: lease.root().to_path_buf(),
            database,
            master_key: key.master_key,
            key_protection: key.protection,
            key_load_outcome: key.load_outcome,
        };
        let mut result = Self {
            vault,
            _lease: lease,
            crypto,
            root,
            backend: control,
            published_anchor: None,
            poisoned: false,
            projection_generation: 0,
        };
        let mut tx = result.vault.database.begin_write().map_err(db)?;
        tx.set_durability(Durability::Immediate).map_err(db)?;
        {
            tx.open_table(NODES).map_err(db)?;
            tx.open_table(VALUES).map_err(db)?;
        }
        if let Some(enrollment) = enrollment {
            result.root = if contacts_account {
                result.bootstrap_account(&tx, enrollment)?
            } else {
                result.bootstrap_runtime(&tx, enrollment)?
            };
        }
        result.backend.contacts_reserve(result.root.contacts_physical_reserve()?)?;
        result.write_anchor(&tx, &result.root)?;
        if let Some(hook) = bootstrap_hook.as_mut() {
            hook(RuntimeBootstrapPoint::Staged)?;
        }
        tx.commit().map_err(db)?;
        Ok(result)
    }
    pub fn open(lease: StateDirectoryLock, owner: ExpectedOwner, config: Config) -> Result<Self> {
        Self::open_inner(lease, owner, config, RootLayout::Component5)
    }
    fn open_inner(
        lease: StateDirectoryLock,
        owner: ExpectedOwner,
        config: Config,
        expected_layout: RootLayout,
    ) -> Result<Self> {
        let loaded = Self::load_borrowed(&lease, owner, config, expected_layout)?;
        Ok(Self::from_loaded(lease, loaded))
    }
    fn from_loaded(lease: StateDirectoryLock, loaded: LoadedCore) -> Self {
        Self {
            vault: loaded.vault,
            _lease: lease,
            crypto: loaded.crypto,
            root: loaded.root,
            backend: loaded.backend,
            published_anchor: None,
            poisoned: false,
            projection_generation: 0,
        }
    }
    fn into_owner_lease(self) -> (StateDirectoryLock, ExpectedOwner) {
        let Self {
            vault,
            _lease,
            crypto,
            root,
            backend,
            ..
        } = self;
        let owner = ExpectedOwner {
            account: root.account,
            claim: root.claim,
        };
        drop(vault);
        drop(crypto);
        drop(root);
        drop(backend);
        (_lease, owner)
    }
    fn load_borrowed(
        lease: &StateDirectoryLock,
        owner: ExpectedOwner,
        config: Config,
        expected_layout: RootLayout,
    ) -> Result<LoadedCore> {
        if !super::ordered::has_ordered_fence(lease.root())? {
            return Err(Error::OwnerMismatch);
        }
        crate::reject_symlink(&lease.root().join(STATE_VAULT_FILE))?;
        let key = load_master_key(&lease.root().join(STATE_VAULT_KEY_FILE))?;
        let config = account_external(lease.root(), config)?;
        let (backend, control) =
            backend::Backend::open(&lease.root().join(STATE_VAULT_FILE), false, config)?;
        let mut builder = Database::builder();
        builder.set_cache_size(64 * 1024 * 1024);
        let database = builder.create_with_backend(backend).map_err(db)?;
        let (root, queue_pack) = {
            let tx = database.begin_read().map_err(db)?;
            let meta = tx.open_table(META_TABLE).map_err(db)?;
            read_state(&tx, &meta, &key.master_key.0, expected_layout)?
        };
        if root.account != owner.account || root.claim != owner.claim {
            return Err(Error::OwnerMismatch);
        }
        if root.layout != expected_layout
            && !(expected_layout == RootLayout::Runtime6
                && root.layout.is_contacts())
        {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        if root
            .contacts
            .as_ref()
            .is_some_and(|r| r.context_quotas != config.logical_quota)
        {
            return Err(Error::PolicyRejected(
                "contacts quota configuration differs from committed allocation",
            ));
        }
        // Configuration cannot confiscate previously committed obligations.
        let mut checked = root.clone();
        if root.layout != RootLayout::Migrated7 {
            for c in 0..root.context_count() {
                checked.ledger_mut(c as u8)?.quota = config.logical_quota[c % 2];
            }
        }
        checked.check()?;
        control.contacts_reserve(checked.contacts_physical_reserve()?)?;
        let root = checked;
        let mut crypto = root.crypto(&key.master_key.0)?;
        crypto.queue_pack = queue_pack;
        let vault = EncryptedStateVault {
            root: lease.root().to_path_buf(),
            database,
            master_key: key.master_key,
            key_protection: key.protection,
            key_load_outcome: key.load_outcome,
        };
        Ok(LoadedCore {
            vault,
            crypto,
            root,
            backend: control,
        })
    }
    fn write_anchor(&self, tx: &redb::WriteTransaction, root: &Root) -> Result<usize> {
        let (raw, sentinel) = self.anchor_bytes(root, &root.encode())?;
        let length = raw.len() + sentinel.len();
        let mut table = tx.open_table(META_TABLE).map_err(db)?;
        table.insert(ANCHOR, raw.as_slice()).map_err(db)?;
        table
            .insert(MANIFEST_KEY, sentinel.as_slice())
            .map_err(db)?;
        Ok(length)
    }
    fn anchor_bytes(&self, root: &Root, encoded: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut raw = root.incarnation.to_vec();
        raw.extend(seal(
            &self.crypto.value,
            &root_aad(root.incarnation),
            encoded,
        )?);
        if raw.len() > 32 * 1024 {
            return Err(Error::Bound("root envelope"));
        }
        let manifest = VaultManifest {
            schema_version: 5,
            record_count: 0,
            plaintext_bytes: 0,
            snapshot_id: *blake3::hash(&raw).as_bytes(),
        };
        let sentinel = postcard::to_allocvec(&manifest).map_err(|_| Error::Bound("sentinel"))?;
        Ok((raw, sentinel))
    }
    pub fn generation(&self) -> u64 {
        self.root.generation
    }
    pub fn last_commit(&self) -> Result<Id> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        Ok(self.root.commit_id)
    }
    pub fn backend_stats(&self) -> Result<BackendStats> {
        self.backend.stats()
    }
    /// Typed records and physical rows are deliberately separate counters.
    pub fn record_counts(&self) -> Result<(u64, u64, u64)> {
        use redb::ReadableTableMetadata;
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        let count = self.root.roots.iter().try_fold(0u64, |a, s| {
            a.checked_add(s.count).ok_or(Error::Bound("record count"))
        })?;
        let tx = self.vault.database.begin_read().map_err(db)?;
        Ok((
            count,
            tx.open_table(NODES).map_err(db)?.len().map_err(db)?,
            tx.open_table(VALUES).map_err(db)?.len().map_err(db)?,
        ))
    }
    pub fn credits(&self) -> Result<CreditReport> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        credits::report(&self.root)
    }
    pub fn get(&mut self, key: Key) -> Result<Option<Vec<u8>>> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        w.get(key)
    }
    pub fn pending(&mut self, context: u8, ordinal: u64) -> Result<Option<PendingView>> {
        self.get(Key::ordinal(context, Namespace::Pending, ordinal)?)?
            .map(|raw| credits::pending_view(&raw))
            .transpose()
    }
    pub fn range(&mut self, first: Key, limit: usize) -> Result<Vec<(Key, Vec<u8>)>> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        if !(1..=128).contains(&limit) {
            return Err(Error::Bound("range count"));
        }
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        w.range_entries(first, limit)
    }
    pub fn commit(
        &mut self,
        expected: u64,
        id: Id,
        mutations: Vec<Mutation>,
        credits: Vec<CreditAction>,
    ) -> Result<CommitReport> {
        self.component_writer()?;
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        if id == [0; 32] || mutations.len() > 4096 || credits.len() > 256 {
            return Err(Error::Bound("commit arguments"));
        }
        let mut input_bytes = 0usize;
        for m in &mutations {
            let n = match m {
                Mutation::Put { value, .. } => value.len(),
                Mutation::Retire { .. } => 0,
            };
            if n > MAX_VALUE {
                return Err(Error::Bound("input value"));
            }
            input_bytes = input_bytes
                .checked_add(n + 128)
                .ok_or(Error::Bound("input"))?;
        }
        for c in &credits {
            input_bytes = input_bytes
                .checked_add(c.input_bound()?)
                .ok_or(Error::Bound("input"))?;
        }
        if input_bytes > MAX_PLAN {
            return Err(Error::Bound("input plan"));
        }
        let request = Zeroizing::new(
            postcard::to_allocvec(&(expected, &mutations, &credits))
                .map_err(|_| Error::Bound("request codec"))?,
        );
        let digest = self.crypto.hash(0, b"commit-request", &request)?;
        self.commit_with(
            expected,
            id,
            digest,
            CommitInput::Generic { mutations, credits },
            3 * input_bytes + 16384,
        )
    }
    fn commit_with(
        &mut self,
        expected: u64,
        id: Id,
        digest: Id,
        input: CommitInput,
        input_buffer_bound: usize,
    ) -> Result<CommitReport> {
        self.commit_with_gate(expected, id, digest, input, input_buffer_bound, None)
    }
    fn component_writer(&self) -> Result<()> {
        if self.root.layout != RootLayout::Component5 {
            return Err(Error::RuntimeWriterRequired);
        }
        Ok(())
    }
    fn commit_with_gate(
        &mut self,
        expected: u64,
        id: Id,
        digest: Id,
        input: CommitInput,
        input_buffer_bound: usize,
        mut gate: Option<&mut dyn FnMut() -> Result<()>>,
    ) -> Result<CommitReport> {
        if self.poisoned {
            return Err(Error::ReopenRequired);
        }
        #[cfg(feature = "verification-scoped-fixture")]
        let mut timing = direct_probe::CommitTiming::start();
        #[cfg(feature = "verification-scoped-fixture")]
        direct_probe::phase("enter");
        if id == [0; 32] {
            return Err(Error::Bound("commit ID"));
        }
        let purpose_matches = match self.root.layout {
            RootLayout::Component5 => !matches!(
                &input,
                CommitInput::Runtime2(_)
                    | CommitInput::Contacts(_)
                    | CommitInput::Forward(_)
                    | CommitInput::Migration7(_)
                    | CommitInput::Legacy1(_)
                    | CommitInput::Existing7(_)
            ),
            RootLayout::Runtime6 => {
                matches!(&input, CommitInput::Runtime2(_) | CommitInput::Contacts(_))
            }
            RootLayout::RuntimeContacts8 | RootLayout::RuntimeAttachments9 | RootLayout::RuntimeGroups10 | RootLayout::RuntimeGroupFiles11 | RootLayout::RuntimeChannels12 | RootLayout::RuntimeRevisions13 | RootLayout::RuntimeScoped14 | RootLayout::RuntimeReading15 | RootLayout::RuntimeReplies16 | RootLayout::RuntimeReactions17 | RootLayout::RuntimeForwarding18 | RootLayout::RuntimeNotifications19 | RootLayout::RuntimeRecovery20 => {
                matches!(&input, CommitInput::Runtime2(_) | CommitInput::Contacts(_))
                    || (self.root.layout.forwarding() && matches!(&input, CommitInput::Forward(_)))
            }
            RootLayout::Migrated7 => {
                matches!(
                    &input,
                    CommitInput::Migration7(_)
                        | CommitInput::Legacy1(_)
                        | CommitInput::Existing7(_)
                )
            }
        };
        #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
        let purpose_matches = purpose_matches
            || (self.root.layout.supports_revisions()
                && matches!(&input, CommitInput::RevisionEpochFixture { .. } | CommitInput::RevisionQuotaFixture(_)));
        #[cfg(test)]
        let purpose_matches = purpose_matches
            || (self.root.layout.supports_revisions() && matches!(&input, CommitInput::RevisionWaitingFixture(_)));
        if !purpose_matches {
            return Err(Error::RuntimeWriterRequired);
        }
        if matches!(&input, CommitInput::Runtime2(_))
            && id == self.root.commit_id
            && digest != self.root.request_digest
        {
            return Err(Error::Conflict);
        }
        let pack_text = self.root.layout.scoped()
            && self.crypto.queue_pack.is_none()
            && matches!(&input, CommitInput::Runtime2(op)
                if matches!(op.as_ref(), RuntimeOperation::Queue { context, .. }
                    if scoped_context_index(*context).is_some()));
        let managed_history = !matches!(&input, CommitInput::Generic { .. });
        let tx = self.vault.database.begin_read().map_err(db)?;
        let nodes = tx.open_table(NODES).map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let mut w = Work::new(&nodes, &values, &self.crypto, self.root.clone());
        w.tree.pack_nodes = self.root.layout.scoped()
            && matches!(&input, CommitInput::Runtime2(op)
                if matches!(op.as_ref(), RuntimeOperation::SendText { context, .. }
                    | RuntimeOperation::ReceiveText { context, .. }
                    if scoped_context_index(*context).is_some()));
        let mut checked_context = None;
        match &input {
            CommitInput::Contacts(op) => {
                w.ordinary_account_file(op)?;
                w.account_check(op, id == self.root.commit_id)?;
            }
            CommitInput::Existing7(op) => w.existing_check7(op, id == self.root.commit_id)?,
            CommitInput::Legacy1(op) => w.l1_check(op, id == self.root.commit_id)?,
            CommitInput::Runtime2(op) => {
                w.ordinary_direct_send(op)?;
                checked_context = w.runtime_check(op, id == self.root.commit_id)?;
            }
            CommitInput::Forward(_) => {}
            CommitInput::Migration7(op) => {
                w.migration_check_input(op, id == self.root.commit_id)?
            }
            CommitInput::Protocol2 { .. } => {}
            CommitInput::Generic { mutations, credits } => {
                if mutations.iter().any(|m| match m {
                    Mutation::Put { key, .. } => matches!(
                        key.namespace,
                        Namespace::Migration | Namespace::LegacyBudget
                    ),
                    Mutation::Retire { key, replacement } => {
                        matches!(
                            key.namespace,
                            Namespace::Migration | Namespace::LegacyBudget
                        ) || matches!(
                            replacement.namespace,
                            Namespace::Migration | Namespace::LegacyBudget
                        )
                    }
                }) {
                    return Err(Error::RuntimeWriterRequired);
                }
                w.history_guard_generic(mutations, credits)?
            }
            CommitInput::History { context, operation } => {
                w.history_check_retry(*context, operation)?
            }
            #[cfg(test)]
            CommitInput::HistoryFixture { context, .. } => w.history_fixture_check(*context)?,
            #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
            CommitInput::RevisionEpochFixture { .. } => {}
            #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
            CommitInput::RevisionQuotaFixture(_) => {}
            #[cfg(test)]
            CommitInput::RevisionWaitingFixture(_) => {}
        }
        if id == self.root.commit_id {
            if digest != self.root.request_digest {
                return Err(Error::Conflict);
            }
            if let CommitInput::Protocol2 { context, operation } = &input {
                w.history2_check_retry(*context, operation)?;
            }
            return Ok(CommitReport {
                generation: self.root.generation,
                commit_id: id,
                encoded_plan_bytes: 0,
                nodes_read: w.tree.reads,
                values_read: w.values_read,
                changed_nodes: 0,
                app_buffer_bound_bytes: (w.buffer_bound_bytes().max(w.history_buffer_peak)
                    + input_buffer_bound) as u64,
                duplicate: true,
                enqueued: None,
                incoming: Default::default(),
            });
        }
        if expected != self.root.generation {
            return Err(Error::StaleGeneration);
        }
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("pre");
        match input {
            CommitInput::Contacts(op) => w.account_apply(*op)?,
            CommitInput::Existing7(op) => w.existing_apply7(*op)?,
            CommitInput::Legacy1(op) => w.l1_apply(*op)?,
            CommitInput::Runtime2(op) => w.runtime_apply_checked(*op, checked_context)?,
            CommitInput::Forward(op) => w.forward_apply(*op)?,
            CommitInput::Migration7(op) => w.migration_apply(*op)?,
            CommitInput::Protocol2 { context, operation } => {
                w.history2_apply(context, *operation)?
            }
            CommitInput::Generic { mutations, credits } => {
                for mutation in mutations {
                    match mutation {
                        Mutation::Put { key, value } => {
                            if matches!(
                                key.namespace,
                                Namespace::Credit
                                    | Namespace::Queue
                                    | Namespace::Pending
                                    | Namespace::Undelivered
                            ) {
                                return Err(Error::Bound("credit-managed namespace"));
                            }
                            w.put(key, &value, 0, false)?;
                        }
                        Mutation::Retire { .. } => {
                            return Err(Error::Bound(
                                "retirement requires typed credit transition",
                            ));
                        }
                    }
                }
                for credit in credits {
                    credits::apply(&mut w, credit)?;
                }
            }
            CommitInput::History { context, operation } => {
                profiled!(HistoryApply, w.history_apply(context, *operation))?
            }
            #[cfg(test)]
            CommitInput::HistoryFixture { context, rows } => {
                w.history_fixture_apply(context, rows)?
            }
            #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
            CommitInput::RevisionEpochFixture { context, expected, replacement } => {
                w.verification_revision_epoch(context, expected, replacement)?;
            }
            #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
            CommitInput::RevisionQuotaFixture(fill) => w.verification_revision_quota(fill)?,
            #[cfg(test)]
            CommitInput::RevisionWaitingFixture(outcomes) => {
                for (location, event, outcome) in outcomes {
                    w.remember_revision_outcome(location, event, outcome)?;
                }
            }
        }
        for (key, charge) in &w.new_charge {
            if *charge > 0
                && w.settled[usize::from(key.quota_owner())]
                && !w.spent.contains(key)
                && !matches!(
                    key.namespace,
                    Namespace::Queue
                        | Namespace::Pending
                        | Namespace::Undelivered
                        | Namespace::Credit
                )
            {
                return Err(Error::Bound("unfunded retention mutation"));
            }
        }
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("apply");
        if !w.transient.is_empty() {
            return Err(Error::Integrity("unconsumed inline text staging"));
        }
        let checked = root_parts::CheckedRoot::check(&w.root)?;
        self.backend.contacts_reserve(w.root.contacts_physical_reserve()?)?;
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("check_root");
        w.tree.seal_changes()?;
        #[cfg(feature = "verification-scoped-fixture")]
        {
            timing.mark("tree");
            timing.index = w.tree.index_stats;
            timing.puts = w.puts;
            timing.index[0] = w.tree.reads;
            timing.index[1] = w.values_read;
            timing.seals = [w.seals[0], w.seals[1], w.tree.logical_nodes(),
                w.tree.changed.values().flatten().count(),
                w.tree.changed.values().flatten().filter(|v| tree::pages::packed(v)).count()];
        }
        // Runtime's bounded IPC/QUIC queues, two prefetch windows and crypto caches
        // retain a separate 32 MiB arena while this single writer is in flight.
        let runtime_buffers = if matches!(
            self.root.layout,
            RootLayout::Runtime6 | RootLayout::Migrated7 | RootLayout::RuntimeContacts8 | RootLayout::RuntimeAttachments9 | RootLayout::RuntimeGroups10 | RootLayout::RuntimeGroupFiles11 | RootLayout::RuntimeChannels12 | RootLayout::RuntimeRevisions13 | RootLayout::RuntimeScoped14 | RootLayout::RuntimeReading15 | RootLayout::RuntimeReplies16 | RootLayout::RuntimeReactions17 | RootLayout::RuntimeForwarding18 | RootLayout::RuntimeNotifications19 | RootLayout::RuntimeRecovery20
        ) {
            32 * 1024 * 1024
        } else {
            0
        };
        if managed_history
            && w.buffer_bound_bytes().max(w.history_buffer_peak)
                + input_buffer_bound
                + MAX_PLAN
                + runtime_buffers
                > 192 * 1024 * 1024
        {
            return Err(Error::Bound("history app-owned buffers"));
        }
        let duplicate = w.tree.changed.is_empty()
            && w.changed.is_empty()
            && w.root.encode() == self.root.encode();
        let mut report = CommitReport {
            generation: self.root.generation,
            commit_id: self.root.commit_id,
            encoded_plan_bytes: 0,
            nodes_read: w.tree.reads,
            values_read: w.values_read,
            changed_nodes: w.tree.changed.len() as u64,
            app_buffer_bound_bytes: (w.buffer_bound_bytes().max(w.history_buffer_peak)
                + input_buffer_bound
                + MAX_PLAN
                + runtime_buffers) as u64,
            duplicate,
            enqueued: None,
            incoming: Default::default(),
        };
        if duplicate {
            return Ok(report);
        }
        let enqueued = w.enqueued;
        w.root.generation = w
            .root
            .generation
            .checked_add(1)
            .ok_or(Error::Bound("generation"))?;
        w.root.commit_id = id;
        w.root.request_digest = digest;
        // Admission uses only the encoded size. Count the exact tag,
        // generations and id, then every old/new entry, without making
        // another copy of the entire transaction.
        let mut plan = 1usize + 8 + 8 + id.len();
        let meta = tx.open_table(META_TABLE).map_err(db)?;
        let stored_pack = queue_pack::load(&tx, &meta)?;
        if stored_pack.as_deref() != queue_pack::raw(&self.crypto.queue_pack) {
            return Err(Error::Integrity("queue pack changed"));
        }
        let old_anchor = {
            let guard = meta
                .get(ANCHOR)
                .map_err(db)?
                .ok_or(Error::Integrity("anchor missing before commit"))?;
            if guard.value().len() > 32 * 1024 {
                return Err(Error::Integrity("anchor bound"));
            }
            guard.value().to_vec()
        };
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("plan_start");
        let old_sentinel = meta
            .get(MANIFEST_KEY)
            .map_err(db)?
            .ok_or(Error::Integrity("sentinel missing"))?;
        let stored_directory = root_parts::load(&tx)?;
        // A hit requires ALL persisted bytes from the same read transaction,
        // plus the typed state actually published after the previous commit.
        let prior_directory = if let Some(prior) = self.published_anchor.as_ref()
            && prior.raw == old_anchor
            && prior.sentinel == old_sentinel.value()
            && root_parts::raw(&prior.directory) == stored_directory.as_deref()
            && *prior.committed == self.root
        {
            prior.directory.clone()
        } else {
            let current = self.root.encode();
            let plain = open(
                &self.crypto.value,
                &root_aad(self.root.incarnation),
                old_anchor
                    .get(32..)
                    .ok_or(Error::Integrity("anchor length"))?,
                32 * 1024,
            )?;
            let (payload, _) = queue_pack::unwrap(&plain, stored_pack.as_deref())?;
            let (mut old, prior) = root_parts::decode(
                &self.crypto.value, self.root.incarnation, payload, stored_directory.as_deref(),
            )?;
            if old.encode() != current {
                // A configured quota change is applied below, not a second writer's state.
                for c in 0..self.root.context_count() {
                    old.ledger_mut(c as u8)?.quota = self.root.ledger(c as u8)?.quota;
                }
                if old.encode() != current {
                    return Err(Error::StaleGeneration);
                }
            }
            let sentinel: VaultManifest = postcard::from_bytes(old_sentinel.value())
                .map_err(|_| Error::Integrity("sentinel codec"))?;
            if sentinel.schema_version != 5
                || sentinel.record_count != 0
                || sentinel.plaintext_bytes != 0
                || sentinel.snapshot_id != *blake3::hash(&old_anchor).as_bytes()
                || old_anchor[..32] != self.root.incarnation
            {
                return Err(Error::Integrity("sentinel/root binding before commit"));
            }
            prior
        };
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("old_check");
        let packed =
            root_parts::PackedRoot::new(&w.root, &self.crypto.value, &prior_directory, checked)?;
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("pack");
        let next_pack = if pack_text {
            queue_pack::create(&w.tree.changed, &w.changed)
        } else {
            None
        };
        let wrapped = next_pack.as_ref().map(|p| queue_pack::wrap(p, packed.payload()));
        let payload = wrapped.as_ref().map_or_else(|| packed.payload(), |v| v.as_slice());
        let (new_anchor, new_sentinel) = self.anchor_bytes(&w.root, payload)?;
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("anchor");
        let directory_written = packed.plan(stored_directory.as_deref(), &mut plan)?;
        #[cfg(not(feature = "verification-scoped-fixture"))]
        let _ = directory_written;
        plan_entry(
            &mut plan,
            2,
            ANCHOR.as_bytes(),
            Some(&old_anchor),
            Some(&new_anchor),
        )?;
        plan_entry(
            &mut plan,
            2,
            MANIFEST_KEY.as_bytes(),
            Some(old_sentinel.value()),
            Some(&new_sentinel),
        )?;
        // The overlays already captured all old sizes from nodes/values in
        // this snapshot. Sealing each pending node checks its reserved length.
        // Preserve the logical bound even for a packed commit. Its physical
        // plan then replaces these entries with just one metadata change.
        let mut logical = plan;
        w.tree.logical_plan.add_to(&mut logical)?;
        w.plan_bytes.add_to(&mut logical)?;
        let mut physical = plan;
        w.tree.plan_bytes.add_to(&mut physical)?;
        w.plan_bytes.add_to(&mut physical)?;
        if next_pack.is_none() {
            plan = physical;
        }
        let prior = &self.crypto.queue_pack;
        if prior.is_some() || next_pack.is_some() {
            plan_entry(&mut plan, 2, queue_pack::KEY.as_bytes(),
                queue_pack::raw(prior), queue_pack::raw(&next_pack))?;
        }
        #[cfg(feature = "verification-scoped-fixture")]
        let write_sizes = [
            w.changed.values().flatten().map(Vec::len).sum::<usize>(),
            w.tree.changed.values().flatten().map(Vec::len).sum(),
            new_anchor.len() + directory_written,
            new_sentinel.len(),
            directory_written,
        ];
        // Fold the immediately preceding generation only. Newer writes win,
        // including deletion of a just-materialized queue entry.
        if let Some(p) = prior {
            queue_pack::fold(&mut plan, &nodes, &p.nodes, &mut w.tree.changed)?;
            queue_pack::fold(&mut plan, &values, &p.values, &mut w.changed)?;
        }
        #[cfg(feature = "verification-scoped-fixture")]
        let planned = (w.tree.changed.len(), w.changed.len());
        // Accounting above includes every logical edit. Only omit physical
        // removals for addresses actually absent in this same snapshot.
        // Leave folding of a prior queue pack entirely on its ordinary path.
        if w.tree.pack_nodes && prior.is_none() && next_pack.is_none() {
            w.tree.changed.retain(|key, row| row.is_some() || !w.tree.original_nodes.absent(key));
            w.changed.retain(|key, row| row.is_some() || !w.original_values.absent(key));
        }
        #[cfg(feature = "verification-scoped-fixture")]
        {
            timing.reads_by_tree = w.tree.row_reads;
            timing.rows = [
                w.tree.original_nodes.reused, w.tree.original_nodes.fetched,
                w.original_values.reused, w.original_values.fetched,
                (planned.0 - w.tree.changed.len()) as u64, (planned.1 - w.changed.len()) as u64,
                w.tail_reads[0], w.tail_reads[1],
            ];
        }
        let projection_changed = w.projection_changed;
        let incoming = w.incoming;
        let new_root = w.root;
        let changed = w.changed;
        let verified_values = w.verified_values;
        let changed_nodes = w.tree.changed;
        drop(nodes);
        drop(values);
        drop(old_sentinel);
        drop(meta);
        drop(tx);
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("plan_end");
        self.backend.begin()?;
        let write_result = profiled!(
            CommitWrite,
            (|| -> Result<()> {
                let mut tx = self.vault.database.begin_write().map_err(db)?;
                tx.set_durability(Durability::Immediate).map_err(db)?;
                {
                    #[cfg(feature = "verification-scoped-fixture")]
                    timing.mark("begin");
                    // Hold this same table handle from the stale check through
                    // publication. All guards are dropped before the final gate.
                    let mut meta = tx.open_table(META_TABLE).map_err(db)?;
                    if meta
                        .get(ANCHOR)
                        .map_err(db)?
                        .is_none_or(|v| v.value() != old_anchor)
                    {
                        return Err(Error::StaleGeneration);
                    }
                    #[cfg(feature = "verification-scoped-fixture")]
                    timing.mark("stale");
                    packed.install(&tx, stored_directory.as_deref())?;
                    queue_pack::install(&tx, &mut meta, prior, &next_pack)?;
                    if next_pack.is_none() {
                        let mut table = tx.open_table(NODES).map_err(db)?;
                        for (key, value) in changed_nodes {
                            match value {
                                Some(value) => {
                                    table.insert(key.as_slice(), value.as_slice()).map_err(db)?;
                                }
                                None => {
                                    table.remove(key.as_slice()).map_err(db)?;
                                }
                            }
                        }
                        drop(table);
                        #[cfg(feature = "verification-scoped-fixture")]
                        timing.mark("nodes");
                        let mut table = tx.open_table(VALUES).map_err(db)?;
                        for (key, value) in &changed {
                            match value {
                                Some(value) => {
                                    table.insert(key.as_slice(), value.as_slice()).map_err(db)?;
                                }
                                None => {
                                    table.remove(key.as_slice()).map_err(db)?;
                                }
                            }
                        }
                        drop(table);
                        #[cfg(feature = "verification-scoped-fixture")]
                        timing.mark("values");
                    }
                    meta.insert(ANCHOR, new_anchor.as_slice()).map_err(db)?;
                    meta.insert(MANIFEST_KEY, new_sentinel.as_slice())
                        .map_err(db)?;
                }
                #[cfg(feature = "verification-scoped-fixture")]
                timing.mark("meta");
                checkpoint("before_commit");
                if let Some(check) = gate.as_mut()
                    && let Err(error) = check()
                {
                    tx.abort().map_err(db)?;
                    return Err(error);
                }
                #[cfg(feature = "verification-scoped-fixture")]
                timing.mark("gate");
                tx.commit().map_err(db)?;
                #[cfg(feature = "verification-scoped-fixture")]
                timing.mark("commit");
                checkpoint("after_commit");
                Ok(())
            })()
        );
        if let Err(e) = write_result {
            if matches!(e, Error::PolicyRejected(_)) {
                return Err(e);
            }
            self.poisoned = true;
            let stats = self.backend.stats()?;
            if stats.last_failure.as_deref() == Some("ConfiguredCapacity") {
                return Err(Error::ConfiguredCapacity {
                    requested: stats.last_requested_length,
                    quota: stats.physical_quota,
                });
            }
            return Err(e);
        }
        #[cfg(feature = "verification-scoped-fixture")]
        timing.mark("close");
        verified_values.publish(&self.crypto, &changed);
        self.published_anchor = Some(PublishedAnchor {
            raw: new_anchor,
            sentinel: new_sentinel,
            committed: Box::new(new_root.clone()),
            directory: packed.directory,
            snapshot: None,
        });
        self.root = new_root;
        self.crypto = self.crypto.rebind(&self.root)?;
        self.crypto.queue_pack = next_pack;
        if projection_changed {
            self.projection_generation = self.root.generation;
        }
        report.generation = self.root.generation;
        report.commit_id = id;
        report.encoded_plan_bytes = plan as u64;
        report.incoming = incoming;
        #[cfg(feature = "verification-scoped-fixture")]
        {
            timing.mark("publish");
            timing.io = self.backend.io_timing();
            direct_probe::committed(write_sizes, timing);
        }
        #[cfg(feature = "verification-scoped-fixture")]
        direct_probe::phase("db");
        report.enqueued = enqueued;
        Ok(report)
    }
}
fn root_aad(incarnation: Id) -> Vec<u8> {
    let mut aad = b"kilogram:a3:v5:anchor\0".to_vec();
    aad.extend(incarnation);
    aad
}
fn account_external(root: &std::path::Path, mut config: Config) -> Result<Config> {
    for file in [
        STATE_VAULT_KEY_FILE,
        "ratchet/account.pickle",
        crate::LOCK_FILE,
    ] {
        config.retained_external_bytes = config
            .retained_external_bytes
            .checked_add(fs::metadata(root.join(file))?.len())
            .ok_or(Error::Bound("external bytes"))?;
    }
    Ok(config)
}
// Exact physical lengths in one immutable redb read transaction. Only
// direct table reads populate this map. A row inside a packed page does
// not establish the presence or absence of its standalone address.
#[derive(Default)]
struct OriginalRows {
    lengths: BTreeMap<Id, Option<usize>>,
    #[cfg(feature = "verification-scoped-fixture")]
    reused: u64,
    #[cfg(feature = "verification-scoped-fixture")]
    fetched: u64,
}

impl OriginalRows {
    fn remember(&mut self, address: Id, size: Option<usize>) {
        if self.lengths.len() < 256 {
            self.lengths.insert(address, size);
        }
    }

    fn length(
        &mut self,
        address: Id,
        inline: bool,
        fetch: impl FnOnce() -> Result<Option<usize>>,
    ) -> Result<Option<usize>> {
        if !inline {
            return fetch();
        }
        if let Some(size) = self.lengths.get(&address) {
            #[cfg(feature = "verification-scoped-fixture")]
            { self.reused += 1; }
            return Ok(*size);
        }
        let size = fetch()?;
        #[cfg(feature = "verification-scoped-fixture")]
        { self.fetched += 1; }
        if size.is_none() {
            self.remember(address, None);
        }
        Ok(size)
    }

    fn absent(&self, address: &Id) -> bool {
        self.lengths.get(address) == Some(&None)
    }

    fn bound(&self) -> usize {
        if self.lengths.is_empty() {
            return 0;
        }
        (self.lengths.len() + 11) * 3 * (std::mem::size_of::<(Id, Option<usize>)>() + 64)
    }
}

// One old entry per distinct key, even if a transaction rewrites or removes
// the same row several times. Both the provisional payload limit and the final
// framed limit are unchanged. Only the original read transaction supplies old.
#[derive(Clone, Copy, Default)]
struct OverlaySize {
    payload: usize,
    framing: usize,
}

impl OverlaySize {
    fn replace(
        &mut self,
        previous: Option<&Option<Vec<u8>>>,
        next: Option<&[u8]>,
        read_old: impl FnOnce() -> Result<Option<usize>>,
    ) -> Result<()> {
        if let Some(overlay) = previous {
            if let Some(bytes) = overlay {
                self.payload = self.payload.checked_sub(bytes.len()).ok_or(Error::Integrity("overlay size"))?;
                self.framing = self.framing.checked_sub(8).ok_or(Error::Integrity("overlay framing"))?;
            }
        } else {
            let old = read_old()?;
            self.payload = self.payload.checked_add(32)
                .and_then(|n| n.checked_add(old.unwrap_or(0)))
                .ok_or(Error::Bound("plan"))?;
            // Table, key length, presence flags and optional old length.
            self.framing += 5 + if old.is_some() { 8 } else { 0 };
        }
        if let Some(bytes) = next {
            self.payload = self.payload.checked_add(bytes.len()).ok_or(Error::Bound("plan"))?;
            self.framing += 8;
        }
        Ok(())
    }

    // The logical overlay retained a full node reservation. Replace that
    // reserve in the physical plan with the measured old size. No edit
    // means the provisional new payload has already been removed as well.
    fn resolve_member(&mut self, cap: usize, edit: Option<Option<usize>>) -> Result<()> {
        self.payload = self.payload.checked_sub(cap)
            .ok_or(Error::Integrity("member payload"))?;
        match edit {
            Some(Some(len)) => {
                self.payload = self.payload.checked_add(len).ok_or(Error::Bound("member size"))?;
            }
            Some(None) => {
                self.framing = self.framing.checked_sub(8).ok_or(Error::Integrity("member length"))?;
            }
            None => {
                self.payload = self.payload.checked_sub(32).ok_or(Error::Integrity("member address"))?;
                self.framing = self.framing.checked_sub(5 + 8).ok_or(Error::Integrity("member framing"))?;
            }
        }
        Ok(())
    }

    fn add_to(&self, out: &mut usize) -> Result<()> {
        *out = out.checked_add(self.payload)
            .and_then(|n| n.checked_add(self.framing))
            .filter(|n| *n <= MAX_PLAN)
            .ok_or(Error::Bound("encoded old/new plan"))?;
        Ok(())
    }
}

fn plan_entry(
    out: &mut usize,
    _table: u8,
    key: &[u8],
    old: Option<&[u8]>,
    new: Option<&[u8]>,
) -> Result<()> {
    let length = 3usize
        .checked_add(key.len())
        .and_then(|v| v.checked_add(2))
        .and_then(|v| v.checked_add(old.map_or(0, |b| 8 + b.len())))
        .and_then(|v| v.checked_add(new.map_or(0, |b| 8 + b.len())))
        .ok_or(Error::Bound("plan length"))?;
    *out = out.checked_add(length)
        .filter(|n| *n <= MAX_PLAN)
        .ok_or(Error::Bound("encoded old/new plan"))?;
    Ok(())
}
fn checkpoint(_point: &str) {
    #[cfg(test)]
    tests::checkpoint(_point);
}

struct Work<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> {
    tree: tree::Tree<'a, N>,
    values: &'a V,
    crypto: Crypto,
    root: Root,
    changed: BTreeMap<Id, Option<Vec<u8>>>,
    // First mutation captures the committed charge, never an intermediate overlay.
    baseline_charge: BTreeMap<Key, u64>,
    new_charge: BTreeMap<Key, u64>,
    spent: BTreeSet<Key>,
    plan_bytes: OverlaySize,
    original_values: OriginalRows,
    // Inline text has two transient sender records or one pending
    // receiver record. A live entry here forbids publication.
    transient: Vec<(Id, Zeroizing<Vec<u8>>)>,
    #[cfg(feature = "verification-scoped-fixture")]
    seals: [usize; 2],
    #[cfg(feature = "verification-scoped-fixture")]
    puts: [u64; 6],
    #[cfg(feature = "verification-scoped-fixture")]
    tail_reads: [u64; 2],
    values_read: u64,
    history_gets: u64,
    history_buffer_peak: usize,
    verified_values: verified_values::VerifiedValues,
    parsed_binding: Option<Box<history::protocol2::ParsedBinding>>,
    parsed_events: history::protocol2::ParsedEvents,
    checked_links: Option<Vec<(u8, Id, history_types::Binding)>>,
    enqueued: Option<(u8, [u8; 16], u64)>,
    #[cfg(test)]
    profile_work: u64,
    settled: [bool; types::OWNERS],
    runtime_scope: Option<u8>,
    projection_changed: bool,
    incoming: notifications::Effects,
}
impl<
    'a,
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
> Work<'a, N, V>
{
    fn new(nodes: &'a N, values: &'a V, crypto: &Crypto, root: Root) -> Self {
        Self {
            tree: tree::Tree::new(nodes, crypto),
            values,
            crypto: crypto.clone(),
            root,
            changed: BTreeMap::new(),
            baseline_charge: BTreeMap::new(),
            new_charge: BTreeMap::new(),
            spent: BTreeSet::new(),
            plan_bytes: OverlaySize::default(),
            original_values: OriginalRows::default(),
            transient: Vec::new(),
            #[cfg(feature = "verification-scoped-fixture")]
            seals: [0; 2],
            #[cfg(feature = "verification-scoped-fixture")]
            puts: [0; 6],
            #[cfg(feature = "verification-scoped-fixture")]
            tail_reads: [0; 2],
            values_read: 0,
            history_gets: 0,
            history_buffer_peak: 0,
            verified_values: verified_values::VerifiedValues::default(),
            parsed_binding: None,
            parsed_events: Default::default(),
            checked_links: None,
            enqueued: None,
            #[cfg(test)]
            profile_work: profile::new_work(),
            settled: [false; types::OWNERS],
            runtime_scope: None,
            projection_changed: false,
            incoming: Default::default(),
        }
    }
    fn range_entries(&mut self, first: Key, limit: usize) -> Result<Vec<(Key, Vec<u8>)>> {
        if !(1..=128).contains(&limit) {
            return Err(Error::Bound("range count"));
        }
        let slot = first.slot()?;
        let leaves = self
            .tree
            .range(slot as u16, self.root.roots[slot], first.bytes, limit)?;
        let mut result = Vec::with_capacity(leaves.len());
        let mut bytes = 0usize;
        for leaf in leaves {
            let tree::Body::Leaf { length, .. } = leaf.body else {
                return Err(Error::Integrity("range body"));
            };
            if bytes + length as usize > 1024 * 1024 {
                break;
            }
            let key = Key {
                bytes: leaf.prefix,
                ..first
            };
            let value = self.get(key)?.ok_or(Error::Integrity("range leaf missing"))?;
            bytes += value.len();
            if bytes > 1024 * 1024 {
                return Err(Error::Bound("range bytes"));
            }
            result.push((key, value));
        }
        Ok(result)
    }
    fn get(&mut self, key: Key) -> Result<Option<Vec<u8>>> {
        #[cfg(test)]
        profile::get(self.profile_work, key.slot()? as u16, key.bytes);
        profiled!(ValueGet, self.get_verified(key, ReadReuse::Transaction))
    }
    // Explicit runtime metadata and typed history indexes only. Never cache
    // decrypted message bodies, queue items, drafts, native state or file keys.
    fn get_metadata(&mut self, key: Key) -> Result<Option<Vec<u8>>> {
        #[cfg(test)]
        profile::get(self.profile_work, key.slot()? as u16, key.bytes);
        profiled!(ValueGet, self.get_verified(key, ReadReuse::Metadata))
    }
    fn check_key(&self, key: Key) -> Result<()> {
        if key.namespace == Namespace::Reaction {
            if !self.root.layout.reactions() || usize::from(key.context) != contacts::MAX_CONTEXTS {
                return Err(Error::Bound("reaction metadata layout"));
            }
        } else if key.namespace.group_slot().is_some() {
            if !self.root.layout.supports_groups()
                || usize::from(key.context) != contacts::MAX_CONTEXTS
            {
                return Err(Error::Bound("group metadata layout"));
            }
        } else if key.namespace == Namespace::Recovery {
            if self.root.layout != RootLayout::RuntimeRecovery20
                || usize::from(key.context) != contacts::MAX_CONTEXTS
            {
                return Err(Error::Bound("recovery metadata layout"));
            }
        } else if key.namespace == Namespace::Account {
            if !self.root.layout.is_contacts()
                || usize::from(key.context) != contacts::MAX_CONTEXTS
            {
                return Err(Error::Bound("account metadata layout"));
            }
        } else {
            if key.namespace != Namespace::GlobalRequest || !self.root.layout.is_contacts() {
                self.root.context_id(key.context)?;
            }
            if !self.root.layout.is_contacts()
                && (key.slot()? >= types::LEGACY_ROOTS
                    || matches!(
                        key.namespace,
                        Namespace::Author3 | Namespace::Author4 | Namespace::GlobalRequest
                    ))
            {
                return Err(Error::Bound("contacts key in legacy layout"));
            }
        }
        self.crypto.scope(key.slot()? as u16)?;
        Ok(())
    }
    fn value_charge(&self, length: usize) -> u64 {
        length as u64 + 41 + 32 + 2 * self.tree.node_cap() as u64
    }
    fn get_verified(&mut self, key: Key, reuse: ReadReuse<'_>) -> Result<Option<Vec<u8>>> {
        match self.read_verified(key, reuse)? {
            Some(VerifiedRead::Bytes(bytes)) => Ok(Some(bytes)),
            Some(VerifiedRead::Structure(_)) => Err(Error::Integrity("expected full value")),
            None => Ok(None),
        }
    }

    fn read_verified(&mut self, key: Key, reuse: ReadReuse<'_>) -> Result<Option<VerifiedRead>> {
        let slot = key.slot()?;
        self.check_key(key)?;
        if self.root.incarnation != self.crypto.incarnation
            || self.root.contexts != self.crypto.contexts
            || self.root.account != self.crypto.account
        {
            return Err(Error::Integrity("value cache scope"));
        }
        let scope = slot as u16;
        let root = self.root.roots[slot];
        let stamp = self.verified_values.stamp(scope, key.bytes);
        if let Some((proved_root, version)) = stamp
            && proved_root == root
        {
            return Ok(self.copy_verified_value(key, root, version)?.map(VerifiedRead::Bytes));
        }
        let leaf = self.tree.find(scope, root, key.bytes)?;
        let version = leaf
            .as_ref()
            .map(verified_values::Version::of)
            .transpose()?;
        if let Some((_, old_version)) = stamp
            && old_version == version
        {
            return Ok(self.copy_verified_value(key, root, version)?.map(VerifiedRead::Bytes));
        }
        self.verified_values.remove(scope, key.bytes);
        let Some(leaf) = leaf else {
            self.verified_values
                .insert(scope, key.bytes, root, None, None);
            return Ok(None);
        };
        let tree::Body::Leaf {
            hash,
            length,
            owner,
            segment,
            ..
        } = leaf.body
        else {
            return Err(Error::Integrity("value leaf"));
        };
        let (address, aad) = self.crypto.value_binding(scope, &key.bytes)?;
        // A segmented value keeps the exact logical value binding and proof.
        // Cache and open only the requested envelope, even on a cold lookup.
        let physical = segment.map_or(address, |pos| pos.address);
        let take = |raw: &[u8]| -> Result<Vec<u8>> {
            Ok(match segment {
                Some(pos) => pos.read(key.namespace, raw, length)?,
                None => raw,
            }.to_vec())
        };
        let raw = if let Some(value) = self.changed.get(&physical) {
            take(value.as_deref().ok_or(Error::Integrity("removed value"))?)?
        } else {
            self.values_read += 1;
            let stored;
            let raw = if let Some(row) = self.crypto.queue_pack.as_ref()
                .and_then(|p| p.values.get(&physical))
            {
                row.as_slice()
            } else {
                stored = self.values.get(physical.as_slice()).map_err(db)?
                    .ok_or(Error::Integrity("missing expected value"))?;
                if self.tree.pack_nodes {
                    self.original_values.remember(physical, Some(stored.value().len()));
                }
                stored.value()
            };
            if raw.len() > MAX_VALUE + 41 {
                return Err(Error::Integrity("value cap"));
            }
            if let Some(reads) = &mut self.tree.snapshot_reads {
                reads.value(physical, raw);
            }
            take(raw)?
        };
        let stored = !self.changed.contains_key(&physical);
        let structural = stored && matches!(key.namespace, Namespace::Projection | Namespace::Native | Namespace::Queue);
        // The sender just read the FIFO to build this text. Compare its
        // canonical ticket with the proven current leaf and the exact envelope
        // authenticated on that read. A miss takes the ordinary decrypt path.
        if stored && key.namespace == Namespace::Queue
            && let ReadReuse::QueueCandidate(candidate) = reuse
            && candidate.len() as u64 == length
            && let Some((checked_envelopes::Shape::Queue, digest, size)) =
                self.crypto.checked_shapes.lookup(&address, &aad, &raw)
            && hash == digest && size == length
            && self.crypto.value_hash(&aad, candidate) == hash
        {
            self.verified_values.insert(scope, key.bytes, root, version,
                Some(Zeroizing::new(candidate.to_vec())));
            return Ok(Some(VerifiedRead::Bytes(candidate.to_vec())));
        }
        if structural && matches!(reuse, ReadReuse::Structure)
            && let Some((shape, digest, size)) = self.crypto.checked_shapes.lookup(&address, &aad, &raw)
        {
            if hash != digest || length != size {
                return Err(Error::Integrity("structure digest/length"));
            }
            return Ok(Some(VerifiedRead::Structure(shape)));
        }
        let reusable = stored && match reuse {
            ReadReuse::Transaction | ReadReuse::Structure | ReadReuse::QueueCandidate(_) => false,
            ReadReuse::Metadata => matches!(key.namespace, Namespace::Runtime | Namespace::Account)
                || (key.namespace == Namespace::GroupCatalogue && key == groups::index_key()?)
                || (self.root.layout.is_contacts() && key.namespace.history_metadata()),
            ReadReuse::EmptyPreNative => key.namespace == Namespace::Runtime && length == 9,
        };
        // Untyped reads may consume a previously authorized metadata entry
        // but must never promote arbitrary Account or Runtime values into it.
        let lookup = reusable || (stored && self.root.layout.is_contacts()
            && key.namespace.history_metadata());
        if lookup
            && let Some((plain, digest)) = self.crypto.checked_metadata.lookup(&address, &aad, &raw)
        {
            if digest != hash || plain.len() as u64 != length {
                return Err(Error::Integrity("metadata digest/length"));
            }
            if key.namespace == Namespace::GlobalRequest
                && !self.valid_global_scope(key.namespace, owner, &plain)?
            {
                return Err(Error::Integrity("cached request scope"));
            }
            let result = plain.to_vec();
            self.verified_values.insert(scope, key.bytes, root, version, Some(plain));
            return Ok(Some(VerifiedRead::Bytes(result)));
        }
        if !stored && let Some((_, plain)) = self.transient.iter().find(|(k, _)| *k == address) {
            // Eviction from VerifiedValues cannot turn a provisional row into a miss.
            if plain.len() as u64 != length || self.crypto.value_hash(&aad, plain) != hash {
                return Err(Error::Integrity("inline value correspondence"));
            }
            return Ok(Some(VerifiedRead::Bytes(plain.to_vec())));
        }
        #[cfg(test)]
        profile::value_open(key.namespace as usize, raw.len());
        #[cfg(feature = "verification-scoped-fixture")]
        direct_probe::opened(Some(key.namespace), &raw);
        let plain = profiled!(
            ValueOpen,
            open(
                &self.crypto.value,
                &aad,
                &raw,
                MAX_VALUE + 41,
            )
        )?;
        if plain.len() as u64 != length
            || profiled!(ValueCheck, self.crypto.value_hash(&aad, &plain)) != hash
        {
            return Err(Error::Integrity("value digest/length"));
        }
        if (key.namespace.author() || key.namespace == Namespace::GlobalRequest)
            && !self.valid_global_scope(key.namespace, owner, &plain)?
        {
            return Err(Error::Integrity("author scope"));
        }
        // A pre-session key blob is never retained. Only the canonical
        // RTM2 encoding of Option::<Vec<u8>>::None may survive a transaction.
        if reusable && (!matches!(reuse, ReadReuse::EmptyPreNative)
            || plain.as_slice() == b"RTM2\0\0\0\x01\0")
        {
            self.crypto.checked_metadata.remember(&address, &aad, &raw, || (plain.clone(), hash));
        }
        if structural {
            self.crypto.remember_shape(key.namespace, &address, &aad, &raw, &plain, hash);
        }
        let result = plain.to_vec();
        self.verified_values
            .insert(scope, key.bytes, root, version, Some(plain));
        Ok(Some(VerifiedRead::Bytes(result)))
    }
    fn valid_global_scope(&self, namespace: Namespace, owner: u8, value: &[u8]) -> Result<bool> {
        if namespace == Namespace::GlobalRequest && self.root.layout.supports_attachments() {
            let binding = history::decode_global_request(value)?;
            let context = if binding.incarnation.is_some() {
                scoped_contacts::ScopedSlot::from_tag(owner)
                    .or_else(|| scoped_contacts::ScopedSlot::from_ordinal(owner))
                    .ok_or(Error::Integrity("scoped global request owner"))?.tag()
            } else {
                if scoped_contacts::ScopedSlot::from_tag(owner).is_some() {
                    return Ok(false);
                }
                owner
            };
            return Ok(binding.context == self.root.context_id(context)?
                && binding.incarnation == self.root.scoped_incarnation(context)?);
        }
        let context = self.root.context_id(owner)?;
        Ok(value.len() == 64 && value[..32] == context)
    }

    fn copy_verified_value(
        &mut self,
        key: Key,
        root: Summary,
        version: Option<verified_values::Version>,
    ) -> Result<Option<Vec<u8>>> {
        let value = self
            .verified_values
            .copy(key.slot()? as u16, key.bytes, root)?;
        if let (Some(version), Some(value)) = (version, value.as_ref())
            && (key.namespace.author() || key.namespace == Namespace::GlobalRequest)
            && !self.valid_global_scope(key.namespace, version.owner, value)?
        {
            return Err(Error::Integrity("cached Author scope"));
        }
        #[cfg(test)]
        profile::cache_hit(value.is_none());
        Ok(value)
    }
    fn buffer_bound_bytes(&self) -> usize {
        let maps = self.changed.len()
            + self.baseline_charge.len()
            + self.new_charge.len()
            + self.spent.len()
            + 44;
        self.tree.buffer_bound_bytes()
            + self.verified_values.buffer_bound_bytes()
            + self.original_values.bound()
            + self.checked_links.as_ref().map_or(0, |links| {
                links.capacity() * std::mem::size_of::<(u8, Id, history_types::Binding)>()
                    + links.iter().map(|(_, _, link)| {
                        link.parents.capacity() * std::mem::size_of::<history_types::HistoryParent>()
                    }).sum::<usize>()
            })
            + self.parsed_binding.as_ref().map_or(0, |entry| entry.buffer_bound_bytes())
            + self.parsed_events.buffer_bound_bytes()
            + self.transient.capacity() * 128
            + self.transient.iter().map(|(_, v)| v.capacity()).sum::<usize>()
            + maps * 3 * 256
            + self
                .changed
                .values()
                .flatten()
                .map(Vec::capacity)
                .sum::<usize>()
            // Work and the previous committed state retained by this writer.
            + 2 * (std::mem::size_of::<Root>() + std::mem::size_of::<Summary>() * ROOTS)
            + std::mem::size_of::<contacts_root::ContactsRoot>() + 16 * 1024
            + 3 * (MAX_VALUE + 41)
    }
    fn change_value(&mut self, address: Id, value: Option<Vec<u8>>) -> Result<()> {
        self.checked_links = None;
        self.transient.retain(|(old, _)| old != &address);
        self.plan_bytes.replace(self.changed.get(&address), value.as_deref(), || {
            self.original_values.length(address, self.tree.pack_nodes, || {
                Ok(self.values.get(address.as_slice()).map_err(db)?.map(|v| v.value().len()))
            })
        })?;
        if self.plan_bytes.payload.checked_add(self.tree.plan_bytes.payload).is_none_or(|n| n > MAX_PLAN) {
            return Err(Error::Bound("affected plan"));
        }
        self.changed.insert(address, value);
        Ok(())
    }
    // A verified value already includes the exact authenticated leaf charge,
    // including the historical overhead of a pre-upgrade leaf. An intervening
    // write to this tree invalidates the shortcut, even for an unrelated key.
    fn leaf_version(&mut self, slot: u16, bytes: Id) -> Result<Option<verified_values::Version>> {
        let root = self.root.roots[usize::from(slot)];
        if let Some((proved, version)) = self.verified_values.stamp(slot, bytes)
            && proved == root
        {
            return Ok(version);
        }
        self.tree.find(slot, root, bytes)?
            .as_ref()
            .map(verified_values::Version::of)
            .transpose()
    }

    // Only the specifically named records already read as metadata. Runtime
    // and Account also contain secrets; never admit either namespace wholesale.
    fn reusable_write(&self, key: Key, size: usize) -> bool {
        if matches!(key.namespace, Namespace::Projection | Namespace::Native) {
            return size <= checked_envelopes::SHAPE_CAP;
        }
        if !self.root.layout.is_contacts() || size > checked_envelopes::METADATA_CAP {
            return false;
        }
        match key.namespace {
            Namespace::Runtime => {
                runtime2::key(key.context, b"head").ok() == Some(key)
                    || key.scoped_slot().is_some_and(|s| scoped_contacts::profile_key(s).ok() == Some(key))
            }
            Namespace::Account => contacts_runtime::account_key().ok() == Some(key),
            _ => key.namespace.history_metadata(),
        }
    }

    // Distinguish an insert from a replacement or byte-exact no-op.
    // In a live text transaction, a different size or transition hash
    // proves inequality without opening the old session snapshot again.
    // Equality still requires reading and comparing the actual bytes.
    fn prior_value_matches(&mut self, key: Key, value: &[u8]) -> Result<Option<bool>> {
        if self.tree.pack_nodes && key.namespace == Namespace::Native {
            match self.read_verified(key, ReadReuse::Structure)? {
                None => return Ok(None),
                Some(VerifiedRead::Bytes(old)) => return Ok(Some(old == value)),
                Some(VerifiedRead::Structure(checked_envelopes::Shape::Native(size, hash))) => {
                    if size != value.len() || blake3::hash(value).as_bytes() != &hash {
                        return Ok(Some(false));
                    }
                }
                Some(VerifiedRead::Structure(_)) => return Err(Error::Integrity("Native shape")),
            }
        }
        Ok(self.get(key)?.map(|old| old == value))
    }

    fn put(&mut self, key: Key, value: &[u8], reserved: u64, internal: bool) -> Result<()> {
        self.put_inner(key, value, reserved, internal, None)
    }
    fn put_inner(
        &mut self,
        key: Key,
        value: &[u8],
        reserved: u64,
        internal: bool,
        mut append: Option<&mut history_segments::Append>,
    ) -> Result<()> {
        #[cfg(feature = "verification-scoped-fixture")]
        direct_probe::put(key.namespace, value.len());
        #[cfg(feature = "verification-scoped-fixture")]
        let start = std::time::Instant::now();
        if key.namespace == Namespace::Recovery && !internal {
            return Err(Error::RuntimeWriterRequired);
        }
        if key.namespace == Namespace::Reaction && (!internal || !self.root.layout.reactions()) {
            return Err(Error::RuntimeWriterRequired);
        }
        if key.namespace.group_slot().is_some()
            && (!internal || !self.root.layout.supports_groups())
        {
            return Err(Error::RuntimeWriterRequired);
        }
        if matches!(
            key.namespace,
            Namespace::Migration | Namespace::LegacyBudget
        ) && self.root.layout != RootLayout::Migrated7
        {
            return Err(Error::RuntimeWriterRequired);
        }
        let cap = match key.namespace {
            Namespace::Event | Namespace::Auth => 16 * 1024,
            Namespace::Projection | Namespace::Queue => 8 * 1024,
            Namespace::Native => 128 * 1024,
            Namespace::Request => 128,
            Namespace::ReceiptA | Namespace::ReceiptB => 1024,
            _ => MAX_VALUE,
        };
        if value.len() > cap {
            return Err(Error::Bound("typed value cap"));
        }
        if key.namespace == Namespace::Admission && (value.len() != 65 || value[0] != 5) {
            return Err(Error::Bound("admission value"));
        }
        if key.namespace == Namespace::Projection {
            ProjectionValue::decode(value)?;
        }
        if matches!(key.namespace, Namespace::LaneA | Namespace::LaneB) && value.len() != 32
            || matches!(key.namespace, Namespace::SeenA | Namespace::SeenB) && value.len() != 40
        {
            return Err(Error::Bound("typed fixed value"));
        }
        let slot = key.slot()?;
        let old_charge = if let Some(same) = self.prior_value_matches(key, value)? {
            let verified_values::Version { charge, reserved: old_reserved, owner, segment, .. } = self
                .leaf_version(slot as u16, key.bytes)?
                .ok_or(Error::Integrity("existing leaf"))?;
            if append.is_some() || key.namespace.global() && owner != key.quota_owner() {
                return Err(Error::Conflict);
            }
            if same && old_reserved == reserved {
                return Ok(());
            }
            if segment.is_some() || !internal && !key.namespace.mutable() {
                return Err(Error::Conflict);
            }
            charge
        } else {
            0
        };
        if (key.namespace.author() || key.namespace == Namespace::GlobalRequest)
            && !self.valid_global_scope(key.namespace, key.context, value)?
        {
            return Err(Error::Bound("author context/EventId value"));
        }
        #[cfg(feature = "verification-scoped-fixture")]
        let checked = std::time::Instant::now();
        let charge = self.value_charge(value.len());
        let (address, aad) = self.crypto.value_binding(slot as u16, &key.bytes)?;
        let mut leaf = tree::leaf(
            key.bytes,
            self.crypto.value_hash(&aad, value),
            value.len() as u64,
            key.quota_owner(),
            reserved,
        );
        if let tree::Body::Leaf {
            charge: ref mut paid,
            ..
        } = leaf.body
        {
            *paid = charge;
        }
        let baseline = *self.baseline_charge.entry(key).or_insert(old_charge);
        self.new_charge.insert(key, charge.saturating_sub(baseline));
        // Preserve the exact intermediate leaf, charge and plan reservation.
        // The text batch must replace Request and consume Queue or Pending.
        // Standalone queueing (including offline work) always seals the row.
        let interim = self.tree.pack_nodes && old_charge == 0
            && matches!(key.namespace, Namespace::Queue | Namespace::Request | Namespace::Pending)
            && !self.changed.contains_key(&address);
        #[cfg(feature = "verification-scoped-fixture")]
        { self.seals[usize::from(interim)] += 1; }
        #[cfg(feature = "verification-scoped-fixture")]
        let before = std::time::Instant::now();
        #[cfg(feature = "verification-scoped-fixture")]
        let mut seal_time = 0;
        if interim {
            if self.transient.len() >= 2 {
                return Err(Error::Bound("inline text staging"));
            }
            self.change_value(address, Some(vec![0; value.len() + 41]))?;
            self.transient.push((address, Zeroizing::new(value.to_vec())));
        } else {
            let encrypted = profiled!(ValueSeal, seal(&self.crypto.value, &aad, value))?;
            #[cfg(feature = "verification-scoped-fixture")]
            { seal_time = before.elapsed().as_nanos() as u64; }
            if let Some(ref mut builder) = append {
                let tree::Body::Leaf { segment, .. } = &mut leaf.body else {
                    return Err(Error::Integrity("history value leaf"));
                };
                *segment = Some(builder.push(key.namespace, &encrypted)?);
            } else {
                self.change_value(address, Some(encrypted))?;
            }
        }
        #[cfg(feature = "verification-scoped-fixture")]
        let staged = std::time::Instant::now();
        let version = verified_values::Version::of(&leaf)?;
        self.root.roots[slot] = self.tree.put(slot as u16, self.root.roots[slot], leaf)?;
        #[cfg(feature = "verification-scoped-fixture")]
        {
            self.puts[0] += 1;
            self.puts[1] += (checked - start).as_nanos() as u64;
            self.puts[2] += (before - checked).as_nanos() as u64;
            self.puts[3] += seal_time;
            self.puts[4] += (staged - before).as_nanos() as u64 - seal_time;
            self.puts[5] += staged.elapsed().as_nanos() as u64;
        }
        self.verified_values.insert(
            slot as u16,
            key.bytes,
            self.root.roots[slot],
            Some(version),
            Some(Zeroizing::new(value.to_vec())),
        );
        if !interim && self.reusable_write(key, value.len() + 41) {
            let raw = match (append, version.segment) {
                (Some(builder), Some(pos)) => pos.read(key.namespace, &builder.bytes, version.length)?,
                _ => self.changed.get(&address).and_then(Option::as_deref)
                    .ok_or(Error::Integrity("staged envelope"))?,
            };
            self.verified_values.issued(slot as u16, key, address, aad, raw);
        }
        Ok(())
    }
    fn remove(&mut self, key: Key) -> Result<()> {
        if self.get(key)?.is_none() {
            return Err(Error::Conflict);
        }
        let slot = key.slot()?;
        let version = self.leaf_version(slot as u16, key.bytes)?
            .ok_or(Error::Integrity("removed leaf"))?;
        if version.segment.is_some() {
            return Err(Error::Conflict);
        }
        let charge = version.charge;
        self.baseline_charge.entry(key).or_insert(charge);
        self.new_charge.insert(key, 0);
        self.root.roots[slot] = self
            .tree
            .remove(slot as u16, self.root.roots[slot], key.bytes)?;
        self.change_value(self.crypto.address(slot as u16, b"value", &key.bytes)?, None)?;
        self.verified_values
            .insert(slot as u16, key.bytes, self.root.roots[slot], None, None);
        Ok(())
    }
}
fn empty_roots() -> Result<Box<[Summary; ROOTS]>> {
    // Allocate the fixed bounded array directly on the heap. Putting the
    // enlarged value inside every Root/Work/async move exhausts Windows' small
    // default stacks before the single-owner operation can run.
    vec![Summary::default(); ROOTS]
        .into_boxed_slice()
        .try_into()
        .map_err(|_| Error::Bound("fixed root storage"))
}

#[cfg(test)]
#[path = "indexed_dialog/tests.rs"]
mod tests;
