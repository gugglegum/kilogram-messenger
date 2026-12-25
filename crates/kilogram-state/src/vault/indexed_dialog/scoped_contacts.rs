use super::{
    Error, Id, Key, Namespace, Result, RuntimeEnrollment, RuntimeOperation, RuntimePeerPin,
    RuntimeProfile, Work, contacts, credits::Ledger, history, runtime2, types::Reader,
};
use kilogram_identity::{DeviceEncryptionIdentity, DeviceIdentity, ScopedAuthorityFloor};
use kilogram_protocol::ordered_dialog_v2::{
    LegacySeal, LegacyTail, ParsedCredentialBundle, ParsedEvent2, ScopedCutoverIntent,
    ScopedCutoverRefusal, ScopedCutoverSeal, ScopedDirectAuthor, ScopedGrant, ScopedIdentityScope,
    ScopedPairBinding, ScopedPairConsent, ScopedPairIntent, ScopedPurpose,
};
use redb::ReadableTable;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

mod disclosure;
mod advance;
mod recovery;
pub(in crate::vault::indexed_dialog) use advance::EpochBoundary;
pub use disclosure::{DisclosureDirection, DisclosureOperation, ScopedDisclosure, ScopedDisclosureChange};
pub use advance::{ScopedAdvanceBasis, ScopedAdvanceLane, ScopedAdvanceStage, ScopedPermissionRenewal};

const SCOPED_TAG: u8 = 0x80;
const PAIR_METADATA_CAP: usize = 4096;
const PROFILE_CAP: usize = 4096;
pub(super) const PAIR_REQUEST_KIND: u8 = 0x70;

/// This slot selects the new tree range without changing the existing
/// context and account-owner encodings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScopedSlot(u8);

impl ScopedSlot {
    pub fn from_tag(tag: u8) -> Option<Self> {
        Self::from_ordinal(tag.checked_sub(SCOPED_TAG)?)
    }

    pub fn from_ordinal(ordinal: u8) -> Option<Self> {
        (usize::from(ordinal) < contacts::MAX_CONTEXTS).then_some(Self(ordinal))
    }

    pub fn ordinal(self) -> u8 {
        self.0
    }

    pub fn tag(self) -> u8 {
        SCOPED_TAG + self.0
    }

    pub fn logical_slot(self) -> usize {
        usize::from(self.0 / 2)
    }

    pub fn wire_slot(self) -> usize {
        usize::from(self.0 % 2)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedPairAddress {
    pub card: Id,
    pub scope: ScopedIdentityScope,
    pub wire: [Id; 2],
}

pub struct ScopedPairSummary {
    pub address: ScopedPairAddress,
    pub ready: bool,
    pub local_authority: Id,
    pub peer_authority: Id,
    pub peer_device: Id,
    pub peer_certificate: Id,
    pub authority_changed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScopedPairPrepare {
    pub slot: u8,
    pub card: Id,
    pub local_role: u8,
    pub intent: ScopedPairIntent,
    pub grants: [Vec<u8>; 2],
    pub approvals: [ScopedPairConsent; 2],
    pub cutover: Option<ScopedCutoverIntent>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ScopedCutoverDecision {
    Seal(ScopedCutoverSeal),
    Refuse(ScopedCutoverRefusal),
}

pub struct ScopedCutoverRead {
    pub slot: u8,
    pub local_role: u8,
    pub intent: ScopedCutoverIntent,
    pub local: Option<ScopedCutoverDecision>,
    pub peer: Option<ScopedCutoverDecision>,
    pub ready: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScopedRetiredCutover {
    pub intent: ScopedCutoverIntent,
    pub local: ScopedCutoverDecision,
    pub peer: ScopedCutoverDecision,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScopedPairInstall {
    pub slot: u8,
    pub card: Id,
    pub request: [u8; 16],
    pub specs: [runtime2::RuntimeContextSpec; 2],
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct ScopedPairKeys {
    signing: Id,
    encryption: Id,
    derivation_nonce: Id,
}

impl ScopedPairKeys {
    pub fn from_devices(
        signing: &DeviceIdentity,
        encryption: &DeviceEncryptionIdentity,
        derivation_nonce: Id,
    ) -> Self {
        Self {
            signing: signing.secret_bytes(),
            encryption: encryption.secret_bytes(),
            derivation_nonce,
        }
    }

    pub fn signing(&self) -> DeviceIdentity {
        DeviceIdentity::from_secret_bytes(self.signing)
    }

    pub fn encryption(&self) -> DeviceEncryptionIdentity {
        DeviceEncryptionIdentity::from_secret_bytes(self.encryption)
    }

    pub fn authority_nonce(&self) -> Result<kilogram_identity::ScopedAuthorityNonce> {
        kilogram_identity::ScopedAuthorityNonce::from_protected_bytes(zeroize::Zeroizing::new(self.derivation_nonce))
            .map_err(|_| Error::Integrity("scoped authority nonce"))
    }

    fn encode(&self) -> zeroize::Zeroizing<[u8; 96]> {
        let mut bytes = zeroize::Zeroizing::new([0; 96]);
        bytes[..32].copy_from_slice(&self.signing);
        bytes[32..64].copy_from_slice(&self.encryption);
        bytes[64..].copy_from_slice(&self.derivation_nonce);
        bytes
    }
}

impl ScopedCutoverDecision {
    pub fn role(&self) -> u8 {
        match self {
            Self::Seal(seal) => seal.role(),
            Self::Refuse(refusal) => refusal.role(),
        }
    }
}

// ScopedPairPrepare::binding is a pure check of these exact public grants,
// intent and signed approvals. One positive entry per logical pair in this
// open Vault. Never a source of policy, current authority or event validity.
struct CheckedPair {
    bytes: zeroize::Zeroizing<Vec<u8>>,
    binding: std::sync::Arc<ScopedPairBinding>,
}

#[derive(Default)]
pub(super) struct CheckedPairs(
    std::sync::Mutex<[Option<CheckedPair>; contacts::MAX_RELATIONSHIPS]>,
);

impl CheckedPairs {
    fn original(&self, first: ScopedSlot, raw: &[u8]) -> Result<std::sync::Arc<ScopedPairBinding>> {
        let slot = first.logical_slot();
        if let Ok(entries) = self.0.lock()
            && let Some(entry) = &entries[slot]
            && entry.bytes.as_slice() == raw
        {
            return Ok(entry.binding.clone());
        }
        let pair: ScopedPairPrepare = runtime2::unpack(raw, PAIR_METADATA_CAP)?;
        let binding = std::sync::Arc::new(pair.binding()?);
        if let Ok(mut entries) = self.0.lock() {
            entries[slot] = Some(CheckedPair {
                bytes: zeroize::Zeroizing::new(raw.to_vec()),
                binding: binding.clone(),
            });
        }
        Ok(binding)
    }
}

impl ScopedPairPrepare {
    pub fn binding(&self) -> Result<ScopedPairBinding> {
        if self.local_role > 1 {
            return Err(Error::Integrity("scoped local role"));
        }
        let [first, second] = &self.grants;
        let checked = [first, second].map(|raw| {
            ScopedGrant::decode(raw).map_err(|_| Error::PolicyRejected("scoped credential"))
        });
        let [first, second] = checked;
        let binding = ScopedPairBinding::from_confirmed_grants(self.intent.wire, [first?, second?])
            .map_err(|_| Error::PolicyRejected("scoped pair credentials"))?;
        ScopedPairConsent::verify_pair(self.approvals.each_ref(), &self.intent, &binding)
            .map_err(|_| Error::PolicyRejected("scoped pair consent"))?;
        if let Some(cutover) = &self.cutover {
            cutover
                .check_pair(&binding)
                .map_err(|_| Error::PolicyRejected("scoped successor"))?;
            if cutover.request != self.intent.request || cutover.expires != self.intent.expires {
                return Err(Error::Conflict);
            }
        }
        Ok(binding)
    }

    /// The local provider uses the same profile and fresh lane basis at
    /// preparation and at installation. No predecessor provider is loaded.
    pub fn recovery_native_basis(
        &self,
        incarnation: Id,
        claim: Id,
        wire: usize,
    ) -> Result<(RuntimeProfile, runtime2::RuntimeHead)> {
        let context = *self.intent.wire.get(wire).ok_or(Error::OwnerMismatch)?;
        let profile = self.successor_profile(incarnation, claim)?;
        Ok((profile, runtime2::RuntimeHead::new(context, self.local_role)))
    }

    fn successor_profile(&self, incarnation: Id, claim: Id) -> Result<RuntimeProfile> {
        let verified = self.binding()?;
        let own = verified
            .credential(self.local_role)
            .map_err(|_| Error::PolicyRejected("scoped owner grant"))?;
        let peer = verified
            .credential(1 - self.local_role)
            .map_err(|_| Error::PolicyRejected("scoped peer grant"))?;
        Ok(RuntimeProfile {
            version: 1,
            incarnation: incarnation,
            claim: claim,
            account: *own.certificate().account_id().as_bytes(),
            contexts: self.intent.wire,
            enrollment: RuntimeEnrollment {
                device: *own.certificate().device_id().as_bytes(),
                certificate: own.certificate().encode().map_err(|_| Error::Conflict)?,
                authority: own.authority().encode().map_err(|_| Error::Conflict)?,
                authority_revision: own.authority().revision(),
            },
            peer: Some(RuntimePeerPin {
                account: *peer.certificate().account_id().as_bytes(),
                certificate: peer.cert_ref(),
                authority: peer.authority().encode().map_err(|_| Error::Conflict)?,
                revision: peer.authority().revision(),
            }),
            policy_generation: 1,
            next_author_sequence: 0,
            wall_high_water: 0,
        })
    }

    fn address(&self) -> ScopedPairAddress {
        ScopedPairAddress {
            card: self.card,
            scope: self.intent.scope,
            wire: self.intent.wire,
        }
    }

    fn first_slot(&self) -> Result<ScopedSlot> {
        ScopedSlot::from_ordinal(self.slot.checked_mul(2).ok_or(Error::OwnerMismatch)?)
            .ok_or(Error::OwnerMismatch)
    }
}

impl ScopedPairAddress {
    fn validate(&self) -> Result<()> {
        if self.scope.purpose != ScopedPurpose::Direct
            || [
                self.card,
                self.scope.id,
                self.scope.incarnation,
                self.wire[0],
                self.wire[1],
            ]
            .contains(&[0; 32])
            || self.wire[0] == self.wire[1]
        {
            return Err(Error::Integrity("scoped pair address"));
        }
        Ok(())
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct ScopedDirectory {
    revision: u64,
    pairs: [Option<ScopedPairAddress>; contacts::MAX_RELATIONSHIPS],
    ledgers: [Option<Ledger>; contacts::MAX_CONTEXTS],
}

impl Default for ScopedDirectory {
    fn default() -> Self {
        Self {
            revision: 1,
            pairs: Default::default(),
            ledgers: Default::default(),
        }
    }
}

impl ScopedDirectory {
    pub(super) fn empty_at_revision(revision: u64) -> Self {
        Self { revision, ..Self::default() }
    }

    pub fn crypto_addresses(
        &self,
    ) -> std::sync::Arc<[Option<ScopedPairAddress>; contacts::MAX_RELATIONSHIPS]> {
        std::sync::Arc::new(self.pairs.clone())
    }

    pub fn advance(&mut self) -> Result<()> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::Bound("scoped metadata revision"))?;
        Ok(())
    }

    pub fn slots(&self) -> impl Iterator<Item = ScopedSlot> + '_ {
        self.pairs.iter().enumerate().flat_map(|(i, entry)| {
            entry
                .iter()
                .flat_map(move |_| [ScopedSlot((2 * i) as u8), ScopedSlot((2 * i + 1) as u8)])
        })
    }

    pub fn occupied_lanes(&self) -> u64 {
        self.pairs.iter().flatten().count() as u64 * 2
    }

    pub fn pair(&self, slot: ScopedSlot) -> Result<&ScopedPairAddress> {
        self.pairs[slot.logical_slot()]
            .as_ref()
            .ok_or(Error::OwnerMismatch)
    }

    pub fn ledger(&self, slot: ScopedSlot) -> Option<&Ledger> {
        self.ledgers[usize::from(slot.ordinal())].as_ref()
    }

    pub fn ledger_mut(&mut self, slot: ScopedSlot) -> Option<&mut Ledger> {
        self.ledgers[usize::from(slot.ordinal())].as_mut()
    }

    pub fn first_slot_for_card(&self, card: Id) -> Option<ScopedSlot> {
        let index = self.pairs.iter().position(|pair| {
            pair.as_ref().is_some_and(|pair| pair.card == card)
        })?;
        ScopedSlot::from_ordinal((2 * index) as u8)
    }

    pub fn resolve(&self, reference: contacts::ContextRef) -> Option<ScopedSlot> {
        self.pairs.iter().enumerate().find_map(|(index, pair)| {
            let pair = pair
                .as_ref()
                .filter(|pair| pair.card == reference.relationship)?;
            let wire = pair
                .wire
                .iter()
                .position(|wire| *wire == reference.context)?;
            ScopedSlot::from_ordinal((2 * index + wire) as u8)
        })
    }

    pub fn register(
        &mut self,
        logical_slot: usize,
        pair: ScopedPairAddress,
        legacy: &contacts::Directory,
        quotas: [u64; 2],
    ) -> Result<()> {
        let mut next = self.clone();
        let entry = next
            .pairs
            .get_mut(logical_slot)
            .ok_or(Error::OwnerMismatch)?;
        if entry.is_some() {
            return Err(Error::Conflict);
        }
        *entry = Some(pair);
        for (wire, quota) in quotas.into_iter().enumerate() {
            next.ledgers[logical_slot * 2 + wire] = Some(Ledger::new(quota)?);
        }
        next.advance()?;
        next.validate(legacy)?;
        *self = next;
        Ok(())
    }

    pub fn validate(&self, legacy: &contacts::Directory) -> Result<()> {
        if self.revision == 0 {
            return Err(Error::Integrity("scoped metadata revision"));
        }
        let mut wires = std::collections::BTreeSet::new();
        let mut cards = std::collections::BTreeSet::new();
        let mut scopes = std::collections::BTreeSet::new();
        for relation in &legacy.relationships {
            wires.extend(relation.contexts);
            cards.insert(relation.id);
        }
        for (index, pair) in self.pairs.iter().enumerate() {
            if self.ledgers[index * 2..index * 2 + 2]
                .iter()
                .any(|ledger| ledger.is_some() != pair.is_some())
            {
                return Err(Error::Integrity("scoped ledger occupancy"));
            }
            let Some(pair) = pair else {
                continue;
            };
            pair.validate()?;
            if !pair.wire.iter().all(|wire| wires.insert(*wire)) || !scopes.insert(pair.scope.id) {
                return Err(Error::Integrity("duplicate scoped pair address"));
            }
            if let Some(old) = legacy.relationships.get(index) {
                if pair.card != old.id || !old.irreversible || old.retired {
                    return Err(Error::Integrity("scoped predecessor card"));
                }
            } else if !cards.insert(pair.card) {
                return Err(Error::Integrity("duplicate logical card"));
            }
        }
        Ok(())
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.revision.to_be_bytes());
        for (index, pair) in self.pairs.iter().enumerate() {
            out.push(u8::from(pair.is_some()));
            if let Some(pair) = pair {
                for id in [
                    pair.card,
                    pair.scope.id,
                    pair.scope.incarnation,
                    pair.wire[0],
                    pair.wire[1],
                ] {
                    out.extend_from_slice(&id);
                }
                for ledger in self.ledgers[index * 2..index * 2 + 2].iter().flatten() {
                    ledger.encode(out);
                }
            }
        }
    }

    pub fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let mut directory = Self::default();
        directory.revision = reader.u64()?;
        for (index, pair) in directory.pairs.iter_mut().enumerate() {
            *pair = match reader.byte()? {
                0 => None,
                1 => Some(ScopedPairAddress {
                    card: reader.id()?,
                    scope: ScopedIdentityScope {
                        purpose: ScopedPurpose::Direct,
                        id: reader.id()?,
                        incarnation: reader.id()?,
                    },
                    wire: [reader.id()?, reader.id()?],
                }),
                _ => return Err(Error::Integrity("scoped pair presence")),
            };
            if pair.is_some() {
                for wire in 0..2 {
                    directory.ledgers[index * 2 + wire] = Some(Ledger::decode(reader)?);
                }
            }
        }
        Ok(directory)
    }

    fn remove_preparation(&mut self, slot: ScopedSlot) -> Result<()> {
        let pair = self.pairs.get_mut(slot.logical_slot()).ok_or(Error::OwnerMismatch)?;
        pair.take().ok_or(Error::OwnerMismatch)?;
        for lane in &mut self.ledgers[slot.logical_slot() * 2..slot.logical_slot() * 2 + 2] {
            *lane = None;
        }
        self.advance()
    }
}

pub fn scoped_context_index(context: u8) -> Option<usize> {
    ScopedSlot::from_tag(context).map(|slot| usize::from(slot.ordinal()))
}

pub fn scoped_context_at(index: u8) -> Option<u8> {
    ScopedSlot::from_ordinal(index).map(ScopedSlot::tag)
}

fn pending_key(slot: ScopedSlot) -> Result<Key> {
    Key::scoped(
        slot,
        Namespace::Runtime,
        *blake3::hash(b"kilogram:vault:scoped-prepare/v1\0").as_bytes(),
    )
}

pub(super) fn profile_key(slot: ScopedSlot) -> Result<Key> {
    Key::scoped(
        slot,
        Namespace::Runtime,
        *blake3::hash(b"kilogram:vault:scoped-profile/v1\0").as_bytes(),
    )
}

fn ready_key(slot: ScopedSlot) -> Result<Key> {
    Key::scoped(
        slot,
        Namespace::Runtime,
        *blake3::hash(b"kilogram:vault:scoped-ready/v1\0").as_bytes(),
    )
}
fn decision_key(slot: ScopedSlot, role: u8) -> Result<Key> {
    if role > 1 {
        return Err(Error::Conflict);
    }
    Key::scoped(
        slot,
        Namespace::Runtime,
        blake3::derive_key("Kilogram Local Scoped Pair decision slot v1", &[role]),
    )
}

fn keys_key(slot: ScopedSlot) -> Result<Key> {
    Key::scoped(
        slot,
        Namespace::Runtime,
        *blake3::hash(b"kilogram:vault:scoped-device/v1\0").as_bytes(),
    )
}

fn authority_key(slot: ScopedSlot, role: u8) -> Result<Key> {
    Key::scoped(
        slot,
        Namespace::Runtime,
        blake3::derive_key("Kilogram Local Scoped Pair authority slot v1", &[role]),
    )
}

fn retired_cutover_key(c: u8) -> Result<Key> {
    runtime2::key(c & !1, b"scoped-cutover-terminal/v1")
}

fn prepare_request(candidate: &ScopedPairPrepare) -> Result<(Key, history::GlobalRequestBinding)> {
    let mut global = Key::request(candidate.first_slot()?.tag(), candidate.intent.request)?;
    global.namespace = Namespace::GlobalRequest;
    let intent = candidate.intent.digest().map_err(|_| Error::Conflict)?;
    let cutover = candidate
        .cutover
        .as_ref()
        .map(ScopedCutoverIntent::digest)
        .transpose()
        .map_err(|_| Error::Conflict)?;
    let digest = blake3::derive_key(
        "Kilogram Local Scoped Pair original request v1",
        &[
            &intent[..],
            &candidate.card,
            &[candidate.local_role],
            &cutover.unwrap_or([0; 32]),
        ]
        .concat(),
    );
    Ok((
        global,
        history::GlobalRequestBinding {
            context: candidate.intent.wire[0],
            incarnation: Some(candidate.intent.scope.incarnation),
            device_revision: None,
            recovery_epoch: None,
            kind: PAIR_REQUEST_KIND,
            digest,
        },
    ))
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn scoped_ready(&mut self, c: u8) -> Result<bool> {
        let slot = ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        let first = ScopedSlot::from_ordinal(slot.ordinal() / 2 * 2).ok_or(Error::OwnerMismatch)?;
        Ok(self.get_metadata(ready_key(first)?)?.is_some())
    }

    pub(super) fn scoped_pairs(&mut self) -> Result<Vec<ScopedPairSummary>> {
        let directory = self
            .root
            .contacts
            .as_ref()
            .and_then(|root| root.scoped.clone())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let mut result = Vec::new();
        for slot in directory.slots().filter(|slot| slot.wire_slot() == 0) {
            let profile = self.scoped_profile(slot.tag())?;
            let peer = profile
                .peer
                .ok_or(Error::Integrity("scoped catalogue peer pin"))?;
            let prepared = self.scoped_preparation(slot)?;
            let grants = self.current_scoped_grants(slot, &prepared)?;
            let grant = ScopedGrant::decode(&grants[usize::from(1 - prepared.local_role)])
                .map_err(|_| Error::Integrity("scoped catalogue grant"))?;
            let (certificate, _) = grant.active_credential().map_err(|_| Error::Integrity("scoped catalogue device"))?;
            result.push(ScopedPairSummary {
                address: directory.pair(slot)?.clone(),
                ready: self.scoped_ready(slot.tag())?,
                local_authority: profile.account,
                peer_authority: peer.account,
                peer_device: *certificate.device_id().as_bytes(),
                peer_certificate: peer.certificate,
                authority_changed: self.scoped_authority_changed(slot.tag())?,
            });
        }
        Ok(result)
    }

    fn current_scoped_grants(&mut self, slot: ScopedSlot, initial: &ScopedPairPrepare) -> Result<[Vec<u8>; 2]> {
        Ok(self.scoped_active_boundary(slot.tag())?
            .map_or_else(|| initial.grants.clone(), |boundary| boundary.grants))
    }

    pub(super) fn scoped_authority_changed(&mut self, c: u8) -> Result<bool> {
        let Some(slot) = ScopedSlot::from_tag(c) else {
            return Ok(false);
        };
        let first = ScopedSlot::from_ordinal(slot.ordinal() / 2 * 2).ok_or(Error::OwnerMismatch)?;
        // The Ready spec still references its original grants. A strictly
        // newer durable authority closes it until a matching device advance.
        Ok(self.get(authority_key(first, 0)?)?.is_some()
            || self.get(authority_key(first, 1)?)?.is_some())
    }

    pub(super) fn check_scoped_authority(
        &mut self,
        target: contacts::ContextRef,
        raw: &[u8],
    ) -> Result<(Key, Option<[u8; 40]>)> {
        let slot = self
            .root
            .contacts
            .as_ref()
            .and_then(|r| r.scoped.as_ref())
            .and_then(|directory| directory.resolve(target))
            .ok_or(Error::OwnerMismatch)?;
        if !self.scoped_ready(slot.tag())? {
            return Err(Error::PolicyRejected("scoped pair not Ready"));
        }
        let first = ScopedSlot::from_ordinal(slot.ordinal() / 2 * 2).ok_or(Error::OwnerMismatch)?;
        let next = ScopedGrant::decode(raw)
            .map_err(|_| Error::PolicyRejected("scoped authority proof"))?;
        let preparation = self.scoped_preparation(first)?;
        let grants = self.current_scoped_grants(first, &preparation)?;
        let [a, b] = grants.each_ref().map(|old| {
            ScopedGrant::decode(old).map_err(|_| Error::Integrity("saved scoped authority"))
        });
        let [a, b] = [a?, b?];
        let (role, initial) = [a, b]
            .into_iter()
            .enumerate()
            .find(|(_, grant)| {
                next.check_pin(grant.floor().scope, grant.floor().authority)
                    .is_ok()
            })
            .ok_or(Error::OwnerMismatch)?;
        let key = authority_key(first, role as u8)?;
        let previous = self.known_scoped_floor(key, initial.floor())?;
        next.check_floor(previous)
            .map_err(|_| Error::PolicyRejected("scoped authority rollback/conflict"))?;
        let floor = next.floor();
        let encoded = (floor != previous).then(|| {
            let mut value = [0; 40];
            value[..8].copy_from_slice(&floor.revision.to_be_bytes());
            value[8..].copy_from_slice(&floor.digest);
            value
        });
        Ok((key, encoded))
    }

    pub(super) fn apply_scoped_authority(
        &mut self,
        target: contacts::ContextRef,
        raw: &[u8],
    ) -> Result<()> {
        let (key, encoded) = self.check_scoped_authority(target, raw)?;
        if let Some(encoded) = encoded {
            self.put(key, &encoded, 0, false)?;
            self.advance_scoped_metadata()?;
        }
        Ok(())
    }

    fn known_scoped_floor(
        &mut self,
        key: Key,
        initial: ScopedAuthorityFloor,
    ) -> Result<ScopedAuthorityFloor> {
        let Some(raw) = self.get(key)? else {
            return Ok(initial);
        };
        let mut reader = Reader::new(&raw);
        let revision = reader.u64()?;
        let digest = reader.id()?;
        reader.end()?;
        if revision <= initial.revision || digest == [0; 32] {
            return Err(Error::Integrity("saved scoped authority floor"));
        }
        Ok(ScopedAuthorityFloor {
            revision,
            digest,
            ..initial
        })
    }

    pub(super) fn scoped_recovery_companion(&mut self) -> Result<crate::ScopedRecoveryCompanion> {
        let directory = self
            .root
            .contacts
            .as_ref()
            .and_then(|r| r.scoped.clone())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let mut descriptors = Vec::new();
        for slot in directory.slots().filter(|slot| slot.wire_slot() == 0) {
            let prepared = self.scoped_preparation(slot)?;
            let keys = self.prepared_keys(slot)?;
            let grants = self.current_scoped_grants(slot, &prepared)?;
            let own = ScopedGrant::decode(&grants[usize::from(prepared.local_role)])
                .map_err(|_| Error::Integrity("recovery scoped authority"))?
                .floor();
            let peer = ScopedGrant::decode(&grants[usize::from(1 - prepared.local_role)])
                .map_err(|_| Error::Integrity("recovery scoped peer"))?
                .floor();
            let own = self.known_scoped_floor(authority_key(slot, prepared.local_role)?, own)?;
            let peer =
                self.known_scoped_floor(authority_key(slot, 1 - prepared.local_role)?, peer)?;
            let transition = prepared
                .cutover
                .as_ref()
                .map(|intent| {
                    Ok::<_, Error>(crate::ScopedRecoveryTransition {
                        legacy_wire: intent.legacy_wire,
                        intent: intent
                            .digest()
                            .map_err(|_| Error::Integrity("recovery scoped cutover"))?,
                    })
                })
                .transpose()?;
            descriptors.push(crate::ScopedRecoveryDescriptor {
                scope: own.scope,
                authority: *own.authority.as_bytes(),
                device_revision: own.revision,
                inactive: !self.scoped_ready(slot.tag())?
                    || self.scoped_authority_changed(slot.tag())?,
                derivation_nonce: keys.derivation_nonce,
                peers: vec![crate::ScopedRecoveryPeerPin {
                    scope: peer.scope,
                    authority: *peer.authority.as_bytes(),
                    revision: peer.revision,
                    digest: peer.digest,
                }],
                wire: Some(prepared.intent.wire),
                transition,
            });
        }
        Ok(crate::ScopedRecoveryCompanion::new(
            directory.revision,
            descriptors,
        )?)
    }

    pub(super) fn scoped_recovery_revision(&self) -> Result<u64> {
        Ok(self.root.contacts.as_ref().and_then(|root| root.scoped.as_ref())
            .ok_or(Error::UnsupportedRuntimeProfile)?.revision)
    }

    pub(super) fn advance_scoped_metadata(&mut self) -> Result<()> {
        self.root
            .contacts
            .as_mut()
            .and_then(|r| r.scoped.as_mut())
            .ok_or(Error::UnsupportedRuntimeProfile)?
            .advance()
    }

    pub(super) fn scoped_pair_keys(&mut self, c: u8) -> Result<ScopedPairKeys> {
        let slot = ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        let first = ScopedSlot::from_ordinal(slot.ordinal() / 2 * 2).ok_or(Error::OwnerMismatch)?;
        if !self.scoped_ready(c)? {
            return Err(Error::PolicyRejected("scoped pair not Ready"));
        }
        self.prepared_keys(first)
    }

    fn prepared_keys(&mut self, first: ScopedSlot) -> Result<ScopedPairKeys> {
        let raw = zeroize::Zeroizing::new(
            self.get(keys_key(first)?)?
                .ok_or(Error::Integrity("scoped device material"))?,
        );
        if raw.len() != 96 {
            return Err(Error::Integrity("scoped device encoding"));
        }
        let mut value = ScopedPairKeys {
            signing: [0; 32],
            encryption: [0; 32],
            derivation_nonce: [0; 32],
        };
        value.signing.copy_from_slice(&raw[..32]);
        value.encryption.copy_from_slice(&raw[32..64]);
        value.derivation_nonce.copy_from_slice(&raw[64..]);
        Ok(value)
    }

    pub(super) fn scoped_install_candidate(
        &mut self,
        install: &ScopedPairInstall,
    ) -> Result<(ScopedSlot, ScopedPairPrepare)> {
        let slot =
            ScopedSlot::from_ordinal(install.slot.checked_mul(2).ok_or(Error::OwnerMismatch)?)
                .ok_or(Error::OwnerMismatch)?;
        let candidate = self.scoped_preparation(slot)?;
        if candidate.card != install.card || candidate.intent.request != install.request {
            return Err(Error::Conflict);
        }
        Ok((slot, candidate))
    }

    fn scoped_install_digest(install: &ScopedPairInstall) -> Result<Id> {
        let raw = zeroize::Zeroizing::new(
            postcard::to_allocvec(install).map_err(|_| Error::Bound("scoped installation"))?,
        );
        if raw.len() > 96 * 1024 {
            return Err(Error::Bound("scoped installation"));
        }
        Ok(blake3::derive_key(
            "Kilogram Local Scoped Pair installation v1",
            &raw,
        ))
    }

    pub(super) fn check_scoped_install(&mut self, install: &ScopedPairInstall) -> Result<()> {
        let (slot, candidate) = self.scoped_install_candidate(install)?;
        let digest = Self::scoped_install_digest(install)?;
        if let Some(known) = self.get(ready_key(slot)?)? {
            return if known == digest {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if candidate.cutover.is_some() {
            for role in [0, 1] {
                if !matches!(
                    self.scoped_cutover_decision(slot, role)?,
                    Some(ScopedCutoverDecision::Seal(_))
                ) {
                    return Err(Error::PolicyRejected("bilateral scoped cutover not sealed"));
                }
            }
        }
        let pair = candidate.binding()?;
        let first = pair.credential(0).map_err(|_| Error::Conflict)?;
        let second = pair.credential(1).map_err(|_| Error::Conflict)?;
        let credentials = [first, second];
        self.prepared_keys(slot)?;
        let accounts = credentials
            .each_ref()
            .map(|value| *value.certificate().account_id().as_bytes());
        let certs = credentials.each_ref().map(|value| value.cert_ref());
        for (index, spec) in install.specs.iter().enumerate() {
            let slot = ScopedSlot::from_ordinal(slot.ordinal() + index as u8)
                .ok_or(Error::OwnerMismatch)?;
            if spec.role != candidate.local_role
                || spec.accounts != accounts
                || spec.certs != certs
                || !spec
                    .credentials
                    .iter()
                    .zip(&credentials)
                    .all(|(raw, credential)| raw == credential.raw())
                || spec.own_locator.is_some()
                || spec.peer_locator.is_some()
                || spec.own_locator_revision != 0
                || spec.peer_locator_revision != 0
                || self.get(runtime2::key(slot.tag(), b"spec")?)?.is_some()
            {
                return Err(Error::Conflict);
            }
            spec.check(&self.scoped_profile(slot.tag())?)?;
            let context = self.root.context_id(slot.tag())?;
            let consent =
                kilogram_protocol::ordered_dialog_v2::ParsedConsent2::parse(&spec.consent)
                    .map_err(|_| Error::PolicyRejected("scoped lane consent"))?;
            if consent.c() != context
                || consent.origin() != &kilogram_protocol::ordered_dialog_v2::Origin::Fresh
            {
                return Err(Error::Conflict);
            }
            consent
                .verify(&credentials)
                .map_err(|_| Error::PolicyRejected("scoped lane consent"))?;
            kilogram_protocol::ordered_dialog_v2::verify_membership(
                context,
                &credentials,
                &spec.membership,
            )
            .map_err(|_| Error::PolicyRejected("scoped lane membership"))?;
            runtime2::packed(spec, runtime2::SPEC_BYTES)?;
        }
        Ok(())
    }

    pub(super) fn apply_scoped_install(&mut self, install: ScopedPairInstall) -> Result<()> {
        let (slot, candidate) = self.scoped_install_candidate(&install)?;
        let digest = Self::scoped_install_digest(&install)?;
        if let Some(known) = self.get(ready_key(slot)?)? {
            return if known == digest {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let binding = candidate.binding()?;
        let peer = binding
            .credential(1 - candidate.local_role)
            .map_err(|_| Error::Conflict)?;
        for (index, spec) in install.specs.into_iter().enumerate() {
            let lane = ScopedSlot::from_ordinal(slot.ordinal() + index as u8)
                .ok_or(Error::OwnerMismatch)?;
            self.runtime_apply(RuntimeOperation::InstallContext {
                context: lane.tag(),
                spec,
                peer_revision: peer.authority().revision(),
            })?;
        }
        self.put(ready_key(slot)?, &digest, 0, false)?;
        self.advance_scoped_metadata()
    }

    pub(super) fn scoped_profile(&mut self, c: u8) -> Result<RuntimeProfile> {
        Ok(self.scoped_profile_and_policy(c)?.0)
    }

    pub(super) fn scoped_profile_and_policy(&mut self, c: u8) -> Result<(RuntimeProfile, u64)> {
        // The account floor is durable in the same commit, across lanes
        // and reopen. Never discard a higher legacy per-lane floor.
        let mut profile = self.stored_scoped_profile(c)?;
        let account = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(account.wall_high_water);
        Ok((profile, account.policy_generation))
    }

    fn stored_scoped_profile(&mut self, c: u8) -> Result<RuntimeProfile> {
        let slot = ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        let raw = self.get_metadata(profile_key(slot)?)?.ok_or(Error::OwnerMismatch)?;
        let profile: RuntimeProfile = runtime2::unpack(&raw, PROFILE_CAP)?;
        let ctx = self.root.context_id(c)?;
        if profile.version != 1
            || profile.incarnation != self.root.incarnation
            || profile.claim != self.root.claim
            || profile.account == self.root.account
            || profile.contexts[slot.wire_slot()] != ctx
        {
            return Err(Error::Integrity("scoped profile binding"));
        }
        Ok(profile)
    }

    pub(super) fn scoped_author(
        &mut self,
        c: u8,
        raw: &[u8],
    ) -> Result<Option<(Key, ScopedDirectAuthor)>> {
        let Some(slot) = ScopedSlot::from_tag(c) else {
            return Ok(None);
        };
        let first = ScopedSlot::from_ordinal(slot.ordinal() / 2 * 2).ok_or(Error::OwnerMismatch)?;
        let prepared = self.get_metadata(pending_key(first)?)?.ok_or(Error::OwnerMismatch)?;
        let event = ParsedEvent2::parse(raw)
            .map_err(|_| Error::PolicyRejected("scoped author event"))?;
        let binding = if let Some(epoch) = self.scoped_history_boundary(c, event.core().e)? {
            let initial: ScopedPairPrepare = runtime2::unpack(&prepared, PAIR_METADATA_CAP)?;
            let [a, b] = epoch.grants.each_ref().map(|grant| ScopedGrant::decode(grant)
                .map_err(|_| Error::Integrity("saved scoped event authority")));
            let checked = ScopedPairBinding::from_confirmed_grants(initial.intent.wire, [a?, b?])
                .map_err(|_| Error::Integrity("saved scoped event roles"))?;
            std::sync::Arc::new(checked)
        } else {
            self.crypto.checked_pairs.original(first, &prepared)?
        };
        let author = binding
            .verify_author_using(slot.wire_slot() as u8, &event, Some(&self.crypto.event_signatures))
            .map_err(|_| Error::PolicyRejected("scoped author proof"))?;
        let bytes = author
            .index_key()
            .map_err(|_| Error::Integrity("scoped author key"))?;
        Ok(Some((
            Key::scoped(slot, Namespace::ScopedAuthor, bytes)?,
            author,
        )))
    }

    pub(super) fn read_scoped_author(
        &mut self,
        c: u8,
        role: u8,
        sequence: u64,
    ) -> Result<Option<ScopedDirectAuthor>> {
        let slot = ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        let first = ScopedSlot::from_ordinal(slot.ordinal() / 2 * 2).ok_or(Error::OwnerMismatch)?;
        let binding = self.scoped_preparation(first)?.binding()?;
        let address = binding
            .author_index(slot.wire_slot() as u8, role, sequence)
            .map_err(|_| Error::Bound("scoped author lookup"))?;
        let key = Key::scoped(slot, Namespace::ScopedAuthor, address)?;
        let Some(raw) = self.get(key)? else {
            return Ok(None);
        };
        let evidence: ScopedDirectAuthor =
            postcard::from_bytes(&raw).map_err(|_| Error::Integrity("scoped author encoding"))?;
        let event_key = Key::hash(c, Namespace::Event, evidence.event)?;
        let source = self
            .get(event_key)?
            .ok_or(Error::Integrity("scoped author original"))?;
        if self.scoped_author(c, &source)? != Some((key, evidence)) {
            return Err(Error::Integrity("scoped author original binding"));
        }
        Ok(Some(evidence))
    }

    /// Only for QueueAccept after the scoped profile and clock fence have
    /// been checked in this Work. The local profile stays byte-for-byte
    /// unchanged. Validate its prepaid leaf against the current tree just
    /// as runtime_put_key would, without packing the same enrollment again.
    pub(super) fn finish_scoped_queue_clock(&mut self, slot: ScopedSlot, wall: u64) -> Result<()> {
        if self.runtime_scope != Some(slot.tag()) {
            return Err(Error::OwnerMismatch);
        }
        let key = profile_key(slot)?;
        let version = self.leaf_version(key.slot()? as u16, key.bytes)?
            .ok_or(Error::Integrity("missing prepaid scoped profile"))?;
        if version.length > PROFILE_CAP as u64
            || version.charge != self.value_charge(version.length as usize)
            || version.reserved != PROFILE_CAP as u64 - version.length
        {
            return Err(Error::Integrity("runtime metadata prepaid capacity"));
        }
        let mut account = self.account_profile()?;
        if wall < account.wall_high_water {
            return Err(Error::PolicyRejected("clock rollback"));
        }
        if wall > account.wall_high_water {
            account.wall_high_water = wall;
            self.save_account(&account)?;
        }
        Ok(())
    }

    pub(super) fn save_scoped_profile(&mut self, c: u8, profile: &RuntimeProfile) -> Result<()> {
        let slot = ScopedSlot::from_tag(c).ok_or(Error::OwnerMismatch)?;
        let previous = self.stored_scoped_profile(c)?;
        let mut account = self.account_profile()?;
        if (
            previous.incarnation,
            previous.claim,
            previous.account,
            previous.contexts,
        ) != (
            profile.incarnation,
            profile.claim,
            profile.account,
            profile.contexts,
        ) || previous.enrollment.device != profile.enrollment.device
            || previous.enrollment.certificate != profile.enrollment.certificate
            || previous.enrollment.authority != profile.enrollment.authority
            || previous.enrollment.authority_revision != profile.enrollment.authority_revision
            || profile.policy_generation < previous.policy_generation
            || profile.next_author_sequence < previous.next_author_sequence
            || profile.wall_high_water < previous.wall_high_water.max(account.wall_high_water)
        {
            return Err(Error::Conflict);
        }
        // Keep the prepaid leaf validation, but avoid rewriting this path
        // just to duplicate the account clock in each conversation.
        let mut local = profile.clone();
        local.wall_high_water = previous.wall_high_water;
        self.put_scoped_profile(slot, &local)?;
        if profile.wall_high_water > account.wall_high_water {
            account.wall_high_water = profile.wall_high_water;
            self.save_account(&account)?;
        }
        Ok(())
    }

    fn put_scoped_profile(&mut self, slot: ScopedSlot, profile: &RuntimeProfile) -> Result<()> {
        self.runtime_put_key(profile_key(slot)?, profile, PROFILE_CAP)
    }

    fn initialize_scoped_profiles(
        &mut self,
        slot: ScopedSlot,
        candidate: &ScopedPairPrepare,
    ) -> Result<()> {
        let profile = candidate.successor_profile(self.root.incarnation, self.root.claim)?;
        for i in [slot.ordinal(), slot.ordinal() + 1] {
            self.put_scoped_profile(
                ScopedSlot::from_ordinal(i).ok_or(Error::OwnerMismatch)?,
                &profile,
            )?;
        }
        Ok(())
    }
    fn scoped_preparation(&mut self, slot: ScopedSlot) -> Result<ScopedPairPrepare> {
        let raw = self.get(pending_key(slot)?)?.ok_or(Error::OwnerMismatch)?;
        runtime2::unpack(&raw, PAIR_METADATA_CAP)
    }

    fn scoped_cutover_decision(
        &mut self,
        slot: ScopedSlot,
        role: u8,
    ) -> Result<Option<ScopedCutoverDecision>> {
        self.get(decision_key(slot, role)?)?
            .as_deref()
            .map(|raw| runtime2::unpack(raw, PAIR_METADATA_CAP))
            .transpose()
    }

    pub(super) fn scoped_cutover_read(
        &mut self,
        target: contacts::ContextRef,
    ) -> Result<Option<ScopedCutoverRead>> {
        let contacts = self.root.contacts.as_ref().ok_or(Error::OwnerMismatch)?;
        let old = contacts.directory.resolve(target)?;
        let slot = ScopedSlot::from_ordinal(old.ordinal() & !1).ok_or(Error::OwnerMismatch)?;
        if contacts
            .scoped
            .as_ref()
            .is_none_or(|directory| directory.pair(slot).is_err())
        {
            return Ok(None);
        }
        let prepared = self.scoped_preparation(slot)?;
        let intent = prepared
            .cutover
            .ok_or(Error::Integrity("scoped cutover predecessor"))?;
        let local_role = intent
            .scoped_roles
            .iter()
            .position(|&role| role == prepared.local_role)
            .ok_or(Error::Integrity("scoped cutover role"))? as u8;
        Ok(Some(ScopedCutoverRead {
            slot: slot.logical_slot() as u8,
            local_role,
            intent,
            local: self.scoped_cutover_decision(slot, local_role)?,
            peer: self.scoped_cutover_decision(slot, 1 - local_role)?,
            ready: self.scoped_ready(slot.tag())?,
        }))
    }

    pub(super) fn cutover_signing_key(
        &mut self,
        target: contacts::ContextRef,
        intent: Id,
    ) -> Result<DeviceIdentity> {
        let record = self
            .scoped_cutover_read(target)?
            .ok_or(Error::OwnerMismatch)?;
        if record.local.is_some() || record.intent.digest().map_err(|_| Error::Conflict)? != intent
        {
            return Err(Error::Conflict);
        }
        let slot = ScopedSlot::from_ordinal(record.slot * 2).ok_or(Error::OwnerMismatch)?;
        Ok(self.prepared_keys(slot)?.signing())
    }

    pub(super) fn retired_cutover(&mut self, target: contacts::ContextRef) -> Result<Option<ScopedRetiredCutover>> {
        let legacy = self.root.contacts.as_ref().ok_or(Error::OwnerMismatch)?.directory.resolve(target)?;
        self.get(retired_cutover_key(legacy.ordinal())?)?.as_deref()
            .map(|raw| runtime2::unpack(raw, PAIR_METADATA_CAP)).transpose()
    }

    pub(super) fn check_retire_cutover(
        &mut self, target: contacts::ContextRef, expected: Id,
    ) -> Result<Option<(ScopedSlot, ScopedRetiredCutover)>> {
        if self.retired_cutover(target)?.is_some_and(|receipt| receipt.intent.digest().ok() == Some(expected)) {
            return Ok(None);
        }
        let prepared = self.scoped_cutover_read(target)?.ok_or(Error::OwnerMismatch)?;
        if prepared.ready || prepared.intent.digest().map_err(|_| Error::Conflict)? != expected {
            return Err(Error::Conflict);
        }
        let [Some(local), Some(peer)] = [prepared.local, prepared.peer] else {
            return Err(Error::PolicyRejected("bilateral scoped cutover outcome unknown"));
        };
        if !matches!(local, ScopedCutoverDecision::Refuse(_)) && !matches!(peer, ScopedCutoverDecision::Refuse(_)) {
            return Err(Error::PolicyRejected("sealed scoped cutover cannot be retired"));
        }
        let slot = ScopedSlot::from_ordinal(prepared.slot * 2).ok_or(Error::OwnerMismatch)?;
        let receipt = ScopedRetiredCutover { intent: prepared.intent, local, peer };
        runtime2::packed(&receipt, PAIR_METADATA_CAP)?;
        Ok(Some((slot, receipt)))
    }

    pub(super) fn apply_retire_cutover(&mut self, target: contacts::ContextRef, expected: Id) -> Result<()> {
        let Some((slot, receipt)) = self.check_retire_cutover(target, expected)? else { return Ok(()); };
        let terminal = runtime2::packed(&receipt, PAIR_METADATA_CAP)?;
        self.put(retired_cutover_key(slot.ordinal())?, &terminal, 0, false)?;
        let other = ScopedSlot::from_ordinal(slot.ordinal() + 1).ok_or(Error::OwnerMismatch)?;
        for key in [pending_key(slot)?, keys_key(slot)?, profile_key(slot)?, profile_key(other)?,
            decision_key(slot, 0)?, decision_key(slot, 1)?] {
            self.remove(key)?;
        }
        self.root.contacts.as_mut().and_then(|root| root.scoped.as_mut())
            .ok_or(Error::OwnerMismatch)?.remove_preparation(slot)?;
        self.refresh_crypto()
    }

    fn legacy_heads(
        &mut self,
        c: u8,
    ) -> Result<(runtime2::RuntimeContextSpec, runtime2::RuntimeHead)> {
        let spec = self
            .get(runtime2::key(c, b"spec")?)?
            .ok_or(Error::Integrity("scoped cutover predecessor spec"))?;
        let head = self
            .get(runtime2::key(c, b"head")?)?
            .ok_or(Error::Integrity("scoped cutover predecessor head"))?;
        Ok((
            runtime2::unpack(&spec, runtime2::SPEC_BYTES)?,
            runtime2::unpack(&head, runtime2::HEAD_BYTES)?,
        ))
    }

    fn verify_cutover_seal_frontier(
        &mut self,
        c: u8,
        seal: &LegacySeal,
        local: bool,
        predecessor_reopened: bool,
    ) -> Result<()> {
        for (c, tail) in [c, c + 1].into_iter().zip(&seal.frontier) {
            let (_, head) = self.legacy_heads(c)?;
            let (_, heads) = self.history_view(c)?;
            let role = usize::from(seal.role);
            let accepted = heads.tails[role].map(|event| (heads.frontiers[role] - 1, event));
            let exact = LegacyTail {
                wire: head.context,
                epoch: head.epoch,
                last: accepted,
            };
            if local {
                let queue_slot = Key::ordinal(c, Namespace::Queue, 0)?.slot()?;
                if *tail != exact || self.root.roots[queue_slot].count != 0 {
                    return Err(Error::PolicyRejected("legacy original still pending"));
                }
                continue;
            }
            if tail.wire != exact.wire || tail.epoch != exact.epoch {
                return Err(Error::Conflict);
            }
            if let Some((ordinal, event)) = accepted {
                let (last, id) = tail.last.ok_or(Error::Conflict)?;
                if last == ordinal && event != id {
                    return Err(Error::Conflict);
                }
                if last < ordinal && (!predecessor_reopened
                    || self.get(history::lane(c, seal.role, last)?)?.as_deref() != Some(id.as_slice()))
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_scoped_decision(
        &mut self,
        card: Id,
        slot: u8,
        decision: &ScopedCutoverDecision,
        wall: u64,
    ) -> Result<()> {
        let slot = ScopedSlot::from_ordinal(slot.checked_mul(2).ok_or(Error::OwnerMismatch)?)
            .ok_or(Error::OwnerMismatch)?;
        let prepared = self.scoped_preparation(slot)?;
        let cutover = prepared.cutover.as_ref().ok_or(Error::OwnerMismatch)?;
        if prepared.card != card {
            return Err(Error::OwnerMismatch);
        }
        let role = decision.role();
        if role > 1 {
            return Err(Error::Conflict);
        }
        if let Some(known) = self.scoped_cutover_decision(slot, role)? {
            return if &known == decision {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let peer = self.scoped_cutover_decision(slot, 1 - role)?;
        let (old, _) = self.legacy_heads(slot.ordinal())?;
        if old.role == role && matches!(decision, ScopedCutoverDecision::Seal(_))
            && matches!(peer, Some(ScopedCutoverDecision::Refuse(_)))
        {
            return Err(Error::Conflict);
        }
        let old_credential = ParsedCredentialBundle::parse(&old.credentials[usize::from(role)])
            .and_then(ParsedCredentialBundle::verify_root)
            .map_err(|_| Error::PolicyRejected("legacy cutover credential"))?;
        match decision {
            ScopedCutoverDecision::Seal(seal) => {
                let local = old.role == role;
                if local && wall >= cutover.expires {
                    return Err(Error::PolicyRejected("scoped cutover expired"));
                }
                let seal = seal
                    .verify(cutover, &old_credential, &prepared.binding()?)
                    .map_err(|_| Error::PolicyRejected("scoped cutover seal"))?;
                let predecessor_reopened = matches!(peer, Some(ScopedCutoverDecision::Refuse(_)));
                self.verify_cutover_seal_frontier(slot.ordinal(), &seal, local, predecessor_reopened)?;
            }
            ScopedCutoverDecision::Refuse(refusal) => {
                refusal
                    .verify(cutover, &old_credential)
                    .map_err(|_| Error::PolicyRejected("scoped cutover refusal"))?;
            }
        }
        let total = runtime2::packed(&prepared, PAIR_METADATA_CAP)?.len()
            + runtime2::packed(decision, PAIR_METADATA_CAP)?.len()
            + peer
                .as_ref()
                .map(|value| runtime2::packed(value, PAIR_METADATA_CAP))
                .transpose()?
                .map_or(0, |value| value.len());
        if total > PAIR_METADATA_CAP {
            return Err(Error::Bound("scoped cutover metadata"));
        }
        Ok(())
    }

    pub(super) fn apply_scoped_decision(
        &mut self,
        slot: u8,
        decision: &ScopedCutoverDecision,
    ) -> Result<()> {
        let slot = ScopedSlot::from_ordinal(slot.checked_mul(2).ok_or(Error::OwnerMismatch)?)
            .ok_or(Error::OwnerMismatch)?;
        let encoded = runtime2::packed(decision, PAIR_METADATA_CAP)?;
        let key = decision_key(slot, decision.role())?;
        if self.get(key)?.as_deref() == Some(encoded.as_slice()) {
            return Ok(());
        }
        self.put(key, &encoded, 0, false)?;
        self.advance_scoped_metadata()
    }

    pub(super) fn legacy_originals_closed_for_scoped(
        &mut self,
        c: u8,
        local_role: u8,
    ) -> Result<bool> {
        let Some(slot) = ScopedSlot::from_ordinal(c / 2 * 2) else {
            return Ok(false);
        };
        if self
            .root
            .contacts
            .as_ref()
            .and_then(|r| r.scoped.as_ref())
            .is_none_or(|directory| directory.pair(slot).is_err())
        {
            return Ok(false);
        }
        Ok(matches!(
            self.scoped_cutover_decision(slot, local_role)?,
            Some(ScopedCutoverDecision::Seal(_))
        ) && !matches!(
            self.scoped_cutover_decision(slot, 1 - local_role)?,
            Some(ScopedCutoverDecision::Refuse(_))
        ))
    }

    pub(super) fn check_retained_legacy_event(
        &mut self,
        c: u8,
        local_role: u8,
        row: &super::history::protocol2::source::EventFields,
    ) -> Result<()> {
        let Some(slot) = ScopedSlot::from_ordinal(c / 2 * 2) else {
            return Ok(());
        };
        if self
            .root
            .contacts
            .as_ref()
            .and_then(|r| r.scoped.as_ref())
            .is_none_or(|directory| directory.pair(slot).is_err())
            || matches!(
                self.scoped_cutover_decision(slot, local_role)?,
                Some(ScopedCutoverDecision::Refuse(_))
            )
        {
            return Ok(());
        }
        let Some(ScopedCutoverDecision::Seal(seal)) =
            self.scoped_cutover_decision(slot, 1 - local_role)?
        else {
            return Ok(());
        };
        let tail = seal.frontier()[usize::from(c % 2)];
        if row.role != seal.role()
            || tail.wire != row.scope.context
            || tail.epoch != Some(row.scope.epoch)
            || tail
                .last
                .is_none_or(|(last, id)| row.n > last || (row.n == last && row.id != id))
        {
            return Err(Error::PolicyRejected(
                "legacy event beyond scoped cutover frontier",
            ));
        }
        Ok(())
    }

    pub(super) fn check_scoped_prepare(
        &mut self,
        candidate: &ScopedPairPrepare,
        keys: &ScopedPairKeys,
    ) -> Result<()> {
        let binding = candidate.binding()?;
        let own = binding
            .credential(candidate.local_role)
            .map_err(|_| Error::PolicyRejected("scoped local credential"))?;
        if keys.signing().device_id() != own.certificate().device_id()
            || keys.encryption().public_key() != own.certificate().encryption_public_key()
            || keys.derivation_nonce == [0; 32]
        {
            return Err(Error::Conflict);
        }
        let slot = candidate.first_slot()?;
        let encoded = runtime2::packed(candidate, PAIR_METADATA_CAP)?;
        let (key, request) = prepare_request(candidate)?;
        if let Some(raw) = self.get(key)? {
            if history::decode_global_request(&raw)? == request
                && self.get(pending_key(slot)?)?.as_deref() == Some(encoded.as_slice())
                && self.prepared_keys(slot)?.encode()[..] == keys.encode()[..]
            {
                return Ok(());
            }
            return Err(Error::Conflict);
        }
        for old in 0..self.root.context_count() as u8 {
            if self
                .get(Key::request(old, candidate.intent.request)?)?
                .is_some()
            {
                return Err(Error::Conflict);
            }
        }
        let extension = self
            .root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let mut next = extension
            .scoped
            .clone()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let legacy = extension
            .directory
            .relationships
            .get(slot.logical_slot())
            .cloned();
        match (legacy, &candidate.cutover) {
            (None, None) => self.check_recovered_contact_slot(slot.logical_slot())?,
            (Some(old), Some(intent)) if old.active && old.contexts == intent.legacy_wire => {
                for pending in next.slots().filter(|slot| slot.wire_slot() == 0) {
                    if !self.scoped_ready(pending.tag())?
                        && self.scoped_preparation(pending)?.cutover.is_some()
                    {
                        return Err(Error::PolicyRejected("another scoped cutover is pending"));
                    }
                }
                let old_slot = slot.ordinal();
                for wire in [old_slot, old_slot + 1] {
                    let raw = self
                        .get(runtime2::key(wire, b"spec")?)?
                        .ok_or(Error::Integrity("scoped cutover predecessor spec"))?;
                    let spec: runtime2::RuntimeContextSpec =
                        runtime2::unpack(&raw, runtime2::SPEC_BYTES)?;
                    if spec.certs != intent.legacy_certs
                        || intent.scoped_roles[usize::from(spec.role)] != candidate.local_role
                        || spec.accounts.contains(
                            binding
                                .credential(candidate.local_role)
                                .map_err(|_| Error::PolicyRejected("scoped local credential"))?
                                .certificate()
                                .account_id()
                                .as_bytes(),
                        )
                    {
                        return Err(Error::Conflict);
                    }
                }
            }
            _ => return Err(Error::Conflict),
        }
        let extension = self
            .root
            .contacts
            .as_ref()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        next.register(
            slot.logical_slot(),
            candidate.address(),
            &extension.directory,
            extension.context_quotas,
        )
    }

    pub(super) fn apply_scoped_prepare(
        &mut self,
        candidate: &ScopedPairPrepare,
        keys: &ScopedPairKeys,
    ) -> Result<()> {
        let slot = candidate.first_slot()?;
        let encoded = runtime2::packed(candidate, PAIR_METADATA_CAP)?;
        let (key, request) = prepare_request(candidate)?;
        if let Some(raw) = self.get(key)? {
            return if history::decode_global_request(&raw)? == request
                && self.get(pending_key(slot)?)?.as_deref() == Some(encoded.as_slice())
                && self.prepared_keys(slot)?.encode()[..] == keys.encode()[..]
            {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let extension = self
            .root
            .contacts
            .as_mut()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let directory = extension
            .scoped
            .as_mut()
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        directory.register(
            slot.logical_slot(),
            candidate.address(),
            &extension.directory,
            extension.context_quotas,
        )?;
        self.refresh_crypto()?;
        let reserved = (PAIR_METADATA_CAP - encoded.len()) as u64;
        self.put(pending_key(slot)?, &encoded, reserved, false)?;
        let secrets = keys.encode();
        self.put(keys_key(slot)?, &secrets[..], 0, false)?;
        self.initialize_scoped_profiles(slot, candidate)?;
        self.put(key, &request.encode(), 0, false)
    }
}

pub(super) fn tree_position(slot: usize) -> Result<(ScopedSlot, u8)> {
    use super::types::{CONTACT_ROOTS, ROOTS, SCOPED_AUTHOR_BASE};
    let (ordinal, namespace) = match slot {
        CONTACT_ROOTS..SCOPED_AUTHOR_BASE => {
            ((slot - CONTACT_ROOTS) / 24, (slot - CONTACT_ROOTS) % 24)
        }
        SCOPED_AUTHOR_BASE..ROOTS => (slot - SCOPED_AUTHOR_BASE, Namespace::ScopedAuthor as usize),
        _ => return Err(Error::Bound("scoped tree position")),
    };
    Ok((
        ScopedSlot::from_ordinal(ordinal as u8).ok_or(Error::Bound("scoped tree owner"))?,
        namespace as u8,
    ))
}

#[cfg(test)]
#[path = "scoped_contacts/prepare_tests.rs"]
mod prepare_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::indexed_dialog::types::Key;

    #[test]
    fn scoped_tree_slots_do_not_alias_legacy_or_the_account_sentinel() -> Result<()> {
        let legacy = Key::ordinal(0, Namespace::Author0, 0)?;
        let first = ScopedSlot::from_ordinal(0).expect("first lane");
        let next = ScopedSlot::from_ordinal(1).expect("second lane");
        let last = ScopedSlot::from_ordinal(7).expect("last lane");
        let entries = [first, next, last]
            .map(|slot| Key::scoped(slot, Namespace::ScopedAuthor, [1; 32]).and_then(Key::slot));
        assert_eq!(
            [
                entries[0].as_ref().ok(),
                entries[1].as_ref().ok(),
                entries[2].as_ref().ok()
            ],
            [Some(&400), Some(&401), Some(&407),]
        );
        assert_eq!(legacy.slot()?, 48);
        assert_eq!(
            Key::scoped(last, Namespace::Native, [0; 32])?.quota_owner(),
            7
        );
        assert!(Key::scoped(first, Namespace::Author0, [0; 32]).is_err());
        assert!(Key::scoped(first, Namespace::Account, [0; 32]).is_err());
        Ok(())
    }
}
