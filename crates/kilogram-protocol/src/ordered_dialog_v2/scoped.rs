use super::{
    Error, Id, Origin, ParsedConsent2, ParsedEvent2, Result, RootVerifiedCredential,
    StaticSelection2, VerifiedEvent2, a, b, encode, require, u,
};
use kilogram_identity::{DeviceIdentity, VerifiedScopedGrant};
pub use kilogram_identity::{ScopedGrant, ScopedIdentityScope, ScopedPurpose};

pub const SCOPED_DIRECT_ALPN: &[u8] = b"kilogram/m1/ordered-dialog/scoped/1";
const SCOPED_AUTHOR_INDEX_DOMAIN: &str = "Kilogram Local Scoped Direct author index v1";
const LEGACY_SEAL: &[u8] = b"scoped-cutover/v1/legacy-seal";
const SCOPED_SEAL: &[u8] = b"scoped-cutover/v1/scoped-seal";
const LEGACY_REFUSAL: &[u8] = b"scoped-cutover/v1/legacy-refusal";
const PAIR_CONSENT: &[u8] = b"scoped-pair/v1/consent";
const PAIR_OFFER: &[u8] = b"scoped-pair/v1/offer";
const CUTOVER_CAP: usize = 4096;

/// The application supplies grants from a confirmed pair agreement. Signature
/// verification on a grant alone does not establish that agreement.
pub struct ScopedPairBinding {
    scope: ScopedIdentityScope,
    wire: [Id; 2],
    roles: [VerifiedScopedGrant; 2],
    // This immutable binding fixes both grants. Reuse only a successful
    // conversion of the exact grant, never a membership or consent decision.
    credentials: [std::sync::OnceLock<RootVerifiedCredential>; 2],
}

impl ScopedPairBinding {
    pub fn from_confirmed_grants(wire: [Id; 2], roles: [VerifiedScopedGrant; 2]) -> Result<Self> {
        require(
            !wire.contains(&[0; 32]) && wire[0] != wire[1],
            "scoped pair wire contexts",
        )?;
        let [first, second] = roles.each_ref().map(VerifiedScopedGrant::floor);
        require(
            first.scope.purpose == ScopedPurpose::Direct
                && first.scope == second.scope
                && first.authority.as_bytes() < second.authority.as_bytes(),
            "scoped pair authority/roles",
        )?;
        let [first, second] = roles.each_ref().map(VerifiedScopedGrant::active_credential);
        let first = first?.0;
        let second = second?.0;
        require(
            first.device_id() != second.device_id()
                && first.encryption_public_key() != second.encryption_public_key(),
            "duplicate scoped pair device",
        )?;
        let scope = roles[0].floor().scope;
        Ok(Self { scope, wire, roles, credentials: Default::default() })
    }

    pub fn scope(&self) -> ScopedIdentityScope {
        self.scope
    }

    pub fn wire_contexts(&self) -> [Id; 2] {
        self.wire
    }

    fn consent_value(&self, wire_slot: u8, not_before: u64, expires: u64) -> Result<super::Value> {
        require(not_before < expires, "scoped consent interval")?;
        let context = self
            .wire
            .get(usize::from(wire_slot))
            .ok_or(Error::Invalid("scoped consent wire slot"))?;
        Ok(a([
            u(2),
            b(context),
            b(self.credential(0)?.cert_ref()),
            b(self.credential(1)?.cert_ref()),
            u(1),
            u(2),
            Origin::Fresh.value(),
            u(1),
            u(not_before),
            u(expires),
        ]))
    }

    pub fn consent_bytes(&self, wire_slot: u8, not_before: u64, expires: u64) -> Result<Vec<u8>> {
        Ok(encode(
            &self.consent_value(wire_slot, not_before, expires)?,
            4096,
        )?)
    }

    pub fn assemble_consent(
        &self,
        wire_slot: u8,
        not_before: u64,
        expires: u64,
        signatures: [[u8; 64]; 2],
    ) -> Result<ParsedConsent2> {
        let body = self.consent_value(wire_slot, not_before, expires)?;
        let raw = encode(&a([body, b(signatures[0]), b(signatures[1])]), 4096)?;
        let consent = ParsedConsent2::parse(&raw)?;
        consent.verify(&[self.credential(0)?, self.credential(1)?])?;
        Ok(consent)
    }

    pub fn verify_consent_signature(
        &self, wire_slot: u8, not_before: u64, expires: u64, role: u8, signature: &[u8; 64],
    ) -> Result<()> {
        let body = self.consent_value(wire_slot, not_before, expires)?;
        let credential = self.credential(role)?;
        let message = super::signing_bytes(super::CONSENT, &body, 4096)?;
        let root = ed25519_dalek::VerifyingKey::from_bytes(credential.certificate().account_id().as_bytes())
            .map_err(|_| Error::Invalid("scoped consent root"))?;
        root.verify_strict(&message, &ed25519_dalek::Signature::from_bytes(signature))
            .map_err(|_| Error::Invalid("scoped consent root signature"))
    }

    fn grant_references(&self) -> [Id; 2] {
        self.roles.each_ref().map(|grant| grant.floor().digest)
    }

    pub fn credential(&self, role: u8) -> Result<RootVerifiedCredential> {
        let grant = self
            .roles
            .get(usize::from(role))
            .ok_or(Error::Invalid("scoped pair role"))?;
        let slot = &self.credentials[usize::from(role)];
        if let Some(credential) = slot.get() {
            return Ok(credential.clone());
        }
        let checked = RootVerifiedCredential::from_scoped(grant)?;
        Ok(slot.get_or_init(|| checked).clone())
    }

    pub fn author_index(&self, wire_slot: u8, role: u8, sequence: u64) -> Result<Id> {
        let wire = self
            .wire
            .get(usize::from(wire_slot))
            .ok_or(Error::Invalid("scoped author wire slot"))?;
        let grant = self
            .roles
            .get(usize::from(role))
            .ok_or(Error::Invalid("scoped author role"))?;
        author_index(
            self.scope,
            *wire,
            role,
            *grant.floor().authority.as_bytes(),
            sequence,
        )
    }

    pub fn verify_author(&self, wire_slot: u8, raw: &ParsedEvent2) -> Result<ScopedDirectAuthor> {
        self.verify_author_using(wire_slot, raw, None)
    }

    pub fn verify_author_using(
        &self,
        wire_slot: u8,
        raw: &ParsedEvent2,
        signatures: Option<&super::EventSignatures2>,
    ) -> Result<ScopedDirectAuthor> {
        let core = raw.core();
        let role = core.role;
        let position = usize::from(wire_slot);
        require(
            self.wire.get(position) == Some(&core.c),
            "scoped event wire context",
        )?;
        let credential = self.credential(role)?;
        require(
            credential.reference() == core.author_auth,
            "scoped event grant binding",
        )?;
        raw.check_signature(credential.certificate().device_id(), signatures)?;
        let epoch = core.e;
        let sequence = core.sequence;
        let event_id = raw.id();
        let grant = self.roles[usize::from(role)].floor();
        Ok(ScopedDirectAuthor {
            scope: self.scope,
            wire: self.wire[position],
            role,
            authority: *grant.authority.as_bytes(),
            generation: grant.revision,
            grant: grant.digest,
            certificate: credential.cert_ref(),
            epoch,
            sequence,
            event: event_id,
        })
    }

    pub fn verify_event(
        &self,
        wire_slot: u8,
        selection: &StaticSelection2,
        raw: ParsedEvent2,
    ) -> Result<ScopedDirectEvent> {
        let author = self.verify_author(wire_slot, &raw)?;
        let credential = self.credential(author.role)?;
        let event = raw.verify(selection, &credential)?;
        Ok(ScopedDirectEvent { event, author })
    }
}

use crate::groups_v1::{self as signed, Signed};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ScopedOfferKind {
    Fresh,
    Upgrade {
        legacy_wire: [Id; 2],
        legacy_certs: [Id; 2],
    },
    Advance {
        previous_epochs: [Id; 2],
        previous_grants: [Id; 2],
        frontier: Id,
        advancing_role: u8,
    },
    RenewPermission {
        previous_consents: [Id; 2],
    },
    /// Proof preparation after an exact scoped recovery review. Ordinary
    /// invitation, permission renewal and device advance do not admit it.
    RecoveryNative {
        review: Id,
        previous_epochs: [Id; 2],
        previous_grants: [Id; 2],
        next_grants: [Id; 2],
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedOfferTerms {
    pub request: [u8; 16],
    pub scope: ScopedIdentityScope,
    pub wire: [Id; 2],
    pub kind: ScopedOfferKind,
    pub displayed_name: Option<String>,
    pub expires: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedPairOffer {
    proposal: Signed<(ScopedOfferTerms, Id)>,
    grant: Vec<u8>,
}

impl ScopedPairOffer {
    pub fn sign(
        terms: ScopedOfferTerms,
        grant: &VerifiedScopedGrant,
        device: &DeviceIdentity,
        wall: u64,
    ) -> Result<Self> {
        let floor = grant.floor();
        let proposal = Signed::new(device, PAIR_OFFER, (terms, floor.digest), CUTOVER_CAP)
            .map_err(|_| Error::Invalid("scoped offer signature"))?;
        let offer = Self {
            proposal,
            grant: grant.encode()?,
        };
        offer.verify(wall)?;
        offer.encode()?;
        Ok(offer)
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        signed::decode(raw, CUTOVER_CAP).map_err(|_| Error::Invalid("scoped offer encoding"))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        signed::encode(self, CUTOVER_CAP).map_err(|_| Error::Invalid("scoped offer encoding"))
    }

    pub fn digest(&self) -> Result<Id> {
        Ok(signed::digest(PAIR_OFFER, &self.encode()?))
    }

    pub fn verify(&self, wall: u64) -> Result<VerifiedScopedGrant> {
        let (terms, expected_grant) = &self.proposal.data;
        let grant = ScopedGrant::decode(&self.grant)?;
        let floor = grant.floor();
        require(
            terms.scope == floor.scope
                && terms.scope.purpose == ScopedPurpose::Direct
                && expected_grant == &floor.digest
                && terms.request != [0; 16]
                && wall < terms.expires
                && terms.expires.saturating_sub(wall) <= 30 * 86400
                && !terms.wire.contains(&[0; 32])
                && terms.wire[0] != terms.wire[1]
                && terms.displayed_name.as_ref().is_none_or(|name| {
                    !name.trim().is_empty()
                        && name.len() <= 120
                        && name.chars().count() <= 64
                        && !name.chars().any(char::is_control)
                }),
            "scoped offer intent",
        )?;
        if let ScopedOfferKind::Upgrade {
            legacy_wire,
            legacy_certs,
        } = &terms.kind
        {
            require(
                !legacy_wire.contains(&[0; 32])
                    && legacy_wire[0] != legacy_wire[1]
                    && !legacy_certs.contains(&[0; 32])
                    && legacy_certs[0] != legacy_certs[1]
                    && legacy_wire.iter().all(|c| !terms.wire.contains(c)),
                "scoped predecessor offer",
            )?;
        }
        if let ScopedOfferKind::Advance { previous_epochs, previous_grants, frontier, advancing_role } = &terms.kind {
            require(*advancing_role <= 1 && *frontier != [0; 32]
                && !previous_epochs.contains(&[0; 32]) && previous_epochs[0] != previous_epochs[1]
                && !previous_grants.contains(&[0; 32]) && previous_grants[0] != previous_grants[1]
                && terms.expires.saturating_sub(wall) <= 24 * 3600 && terms.displayed_name.is_none(),
                "scoped authority advance offer")?;
        }
        if let ScopedOfferKind::RenewPermission { previous_consents } = &terms.kind {
            require(!previous_consents.contains(&[0; 32]) && previous_consents[0] != previous_consents[1]
                && terms.expires.saturating_sub(wall) <= 24 * 3600 && terms.displayed_name.is_none(),
                "scoped permission renewal offer")?;
        }
        if let ScopedOfferKind::RecoveryNative { review, previous_epochs, previous_grants, next_grants } = &terms.kind {
            let pair = |ids: &[Id; 2]| !ids.contains(&[0; 32]) && ids[0] != ids[1];
            require(*review != [0; 32] && pair(previous_epochs) && pair(previous_grants)
                && pair(next_grants) && previous_grants != next_grants && next_grants.contains(&floor.digest)
                && terms.expires.saturating_sub(wall) <= 600 && terms.displayed_name.is_none(),
                "scoped recovery preparation offer")?;
        }
        let (device, _) = grant.active_credential()?;
        self.proposal
            .verify(*device.device_id().as_bytes(), PAIR_OFFER, CUTOVER_CAP)
            .map_err(|_| Error::Invalid("scoped offer signature"))?;
        Ok(grant)
    }

    pub fn terms(&self) -> &ScopedOfferTerms {
        &self.proposal.data.0
    }
}

/// During invitation or an explicit cutover, both displayed participants
/// confirm the same scoped addresses and pinned credentials.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedPairIntent {
    pub request: [u8; 16],
    pub scope: ScopedIdentityScope,
    pub wire: [Id; 2],
    pub grants: [Id; 2],
    /// Ordered by the same authority roles as `grants`. Both devices consent
    /// to the exact signed offer text and prior-relationship mode.
    pub offers: [Id; 2],
    pub expires: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedPairConsent(Signed<ScopedPairIntent>);

impl ScopedPairConsent {
    pub fn prepare(
        intent: ScopedPairIntent,
        role: u8,
        pair: &ScopedPairBinding,
        signer: &DeviceIdentity,
        wall: u64,
    ) -> Result<Self> {
        intent.check(pair)?;
        require(wall < intent.expires, "scoped consent expired")?;
        require(
            pair.credential(role)?.certificate().device_id() == signer.device_id(),
            "scoped consent device",
        )?;
        Ok(Self(
            Signed::new(signer, PAIR_CONSENT, intent, CUTOVER_CAP)
                .map_err(|_| Error::Invalid("scoped consent signature"))?,
        ))
    }

    pub fn verify_pair(
        approvals: [&Self; 2],
        intent: &ScopedPairIntent,
        pair: &ScopedPairBinding,
    ) -> Result<()> {
        for (role, proof) in approvals.into_iter().enumerate() {
            proof.verify(intent, role as u8, pair)?;
        }
        Ok(())
    }

    pub fn verify(&self, intent: &ScopedPairIntent, role: u8, pair: &ScopedPairBinding) -> Result<()> {
        intent.check(pair)?;
        require(&self.0.data == intent, "scoped consent intent")?;
        self.0.verify(
            *pair.credential(role)?.certificate().device_id().as_bytes(),
            PAIR_CONSENT,
            CUTOVER_CAP,
        ).map_err(|_| Error::Invalid("scoped consent signature"))
    }
}

impl ScopedPairIntent {
    pub fn capture(offers: [&ScopedPairOffer; 2], wall: u64) -> Result<(Self, ScopedPairBinding)> {
        let [first, second] = offers.map(|offer| offer.verify(wall));
        let [first, second] = [first?, second?];
        let [offered, answered] = offers.map(ScopedPairOffer::terms);
        require(
            offered.request == answered.request && offered.scope == answered.scope
                && offered.wire == answered.wire && offered.kind == answered.kind
                && offered.expires == answered.expires,
            "scoped offer and answer differ",
        )?;
        let [offer, answer] = offers.map(ScopedPairOffer::digest);
        let (grants, offers) = if first.floor().authority.as_bytes() < second.floor().authority.as_bytes() {
            ([first, second], [offer?, answer?])
        } else {
            ([second, first], [answer?, offer?])
        };
        let binding = ScopedPairBinding::from_confirmed_grants(offered.wire, grants)?;
        if let ScopedOfferKind::Advance { previous_grants, advancing_role, .. } = &offered.kind {
            let role = usize::from(*advancing_role);
            let current = binding.grant_references();
            require(current[role] != previous_grants[role]
                && current[1 - role] == previous_grants[1 - role], "scoped authority advance roles")?;
        }
        if let ScopedOfferKind::RecoveryNative { next_grants, .. } = &offered.kind {
            require(binding.grant_references() == *next_grants, "scoped recovery preparation roles")?;
        }
        let intent = Self {
            request: offered.request,
            scope: offered.scope,
            wire: offered.wire,
            grants: binding.grant_references(),
            offers,
            expires: offered.expires,
        };
        intent.check(&binding)?;
        Ok((intent, binding))
    }

    fn check(&self, pair: &ScopedPairBinding) -> Result<()> {
        require(
            self.request != [0; 16]
                && self.scope == pair.scope()
                && self.wire == pair.wire_contexts()
                && self.grants == pair.grant_references()
                && !self.offers.contains(&[0; 32]) && self.offers[0] != self.offers[1]
                && self.expires > 0,
            "scoped pair intent",
        )
    }

    pub fn digest(&self) -> Result<Id> {
        let encoded = signed::encode(self, CUTOVER_CAP)
            .map_err(|_| Error::Invalid("scoped pair intent encoding"))?;
        Ok(signed::digest(b"scoped-pair/v1/intent", &encoded))
    }
}

/// All addresses here are jointly disclosed only in the existing authenticated
/// legacy pair. There is no global account reference in the new application lane.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedCutoverIntent {
    pub request: [u8; 16],
    pub legacy_wire: [Id; 2],
    pub legacy_certs: [Id; 2],
    pub scope: ScopedIdentityScope,
    pub scoped_wire: [Id; 2],
    pub scoped_grants: [Id; 2],
    /// Maps each legacy role to the confirmed new role after authority sorting.
    pub scoped_roles: [u8; 2],
    pub expires: u64,
}

impl ScopedCutoverIntent {
    pub fn check_pair(&self, scoped: &ScopedPairBinding) -> Result<()> {
        let wires = [self.legacy_wire, self.scoped_wire].concat();
        require(
            self.request != [0; 16]
                && self.expires > 0
                && self.scope == scoped.scope()
                && self.scoped_wire == scoped.wire_contexts()
                && self.scoped_grants == scoped.grant_references()
                && matches!(self.scoped_roles, [0, 1] | [1, 0])
                && self.legacy_certs[0] != self.legacy_certs[1]
                && !self.legacy_certs.contains(&[0; 32])
                && !wires.contains(&[0; 32])
                && wires
                    .iter()
                    .enumerate()
                    .all(|(i, wire)| !wires[..i].contains(wire)),
            "scoped cutover intent",
        )
    }

    pub fn digest(&self) -> Result<Id> {
        let encoded = signed::encode(self, CUTOVER_CAP)
            .map_err(|_| Error::Invalid("scoped cutover intent encoding"))?;
        Ok(signed::digest(b"scoped-cutover/v1/intent", &encoded))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LegacyTail {
    pub wire: Id,
    pub epoch: Option<Id>,
    pub last: Option<(u64, Id)>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LegacySeal {
    pub intent: Id,
    pub role: u8,
    pub frontier: [LegacyTail; 2],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedCutoverSeal {
    old: Signed<LegacySeal>,
    new: Signed<Id>,
}

impl ScopedCutoverSeal {
    pub fn role(&self) -> u8 {
        self.old.data.role
    }

    pub fn frontier(&self) -> &[LegacyTail; 2] {
        &self.old.data.frontier
    }

    /// Prepared inside the Owner operation. Only the durable outbox may
    /// dispatch this decision.
    pub fn prepare(
        intent: &ScopedCutoverIntent,
        role: u8,
        frontier: [LegacyTail; 2],
        old_signer: &DeviceIdentity,
        new_signer: &DeviceIdentity,
    ) -> Result<Self> {
        let seal = LegacySeal {
            intent: intent.digest()?,
            role,
            frontier,
        };
        check_seal_frontier(intent, &seal)?;
        let old = Signed::new(old_signer, LEGACY_SEAL, seal, CUTOVER_CAP)
            .map_err(|_| Error::Invalid("legacy cutover seal signature"))?;
        let new = Signed::new(new_signer, SCOPED_SEAL, seal_digest(&old)?, CUTOVER_CAP)
            .map_err(|_| Error::Invalid("scoped cutover seal signature"))?;
        Ok(Self { old, new })
    }

    pub fn verify(
        &self,
        intent: &ScopedCutoverIntent,
        legacy: &RootVerifiedCredential,
        scoped: &ScopedPairBinding,
    ) -> Result<LegacySeal> {
        intent.check_pair(scoped)?;
        check_seal_frontier(intent, &self.old.data)?;
        let role = usize::from(self.old.data.role);
        require(
            intent.legacy_certs[role] == legacy.cert_ref(),
            "legacy cutover signer",
        )?;
        self.old
            .verify(
                *legacy.certificate().device_id().as_bytes(),
                LEGACY_SEAL,
                CUTOVER_CAP,
            )
            .map_err(|_| Error::Invalid("legacy cutover seal"))?;
        let successor = scoped.credential(intent.scoped_roles[role])?;
        require(
            self.new.data == seal_digest(&self.old)?,
            "scoped seal digest",
        )?;
        self.new
            .verify(
                *successor.certificate().device_id().as_bytes(),
                SCOPED_SEAL,
                CUTOVER_CAP,
            )
            .map_err(|_| Error::Invalid("scoped cutover seal"))?;
        Ok(self.old.data.clone())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopeRefusal {
    pub intent: Id,
    pub role: u8,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopedCutoverRefusal(Signed<ScopeRefusal>);

impl ScopedCutoverRefusal {
    pub fn role(&self) -> u8 {
        self.0.data.role
    }

    pub fn prepare(
        intent: &ScopedCutoverIntent,
        role: u8,
        legacy_signer: &DeviceIdentity,
    ) -> Result<Self> {
        require(role <= 1, "cutover refusal role")?;
        Ok(Self(
            Signed::new(
                legacy_signer,
                LEGACY_REFUSAL,
                ScopeRefusal {
                    intent: intent.digest()?,
                    role,
                },
                CUTOVER_CAP,
            )
            .map_err(|_| Error::Invalid("cutover refusal signature"))?,
        ))
    }

    pub fn verify(
        &self,
        intent: &ScopedCutoverIntent,
        legacy: &RootVerifiedCredential,
    ) -> Result<u8> {
        let refusal = &self.0.data;
        require(
            refusal.intent == intent.digest()?
                && intent.legacy_certs.get(usize::from(refusal.role)) == Some(&legacy.cert_ref()),
            "cutover refusal binding",
        )?;
        self.0
            .verify(
                *legacy.certificate().device_id().as_bytes(),
                LEGACY_REFUSAL,
                CUTOVER_CAP,
            )
            .map_err(|_| Error::Invalid("cutover refusal"))?;
        Ok(refusal.role)
    }
}

fn check_seal_frontier(intent: &ScopedCutoverIntent, seal: &LegacySeal) -> Result<()> {
    require(
        seal.intent == intent.digest()?
            && seal.role <= 1
            && seal.frontier.each_ref().map(|tail| tail.wire) == intent.legacy_wire
            && seal.frontier.iter().all(|tail| {
                tail.epoch != Some([0; 32])
                    && tail
                        .last
                        .is_none_or(|(_, event)| tail.epoch.is_some() && event != [0; 32])
            }),
        "legacy cutover frontier",
    )
}

fn seal_digest(seal: &Signed<LegacySeal>) -> Result<Id> {
    let bytes = signed::encode(seal, CUTOVER_CAP)
        .map_err(|_| Error::Invalid("legacy cutover frontier encoding"))?;
    Ok(signed::digest(b"scoped-cutover/v1/frontier", &bytes))
}

pub struct ScopedDirectEvent {
    event: VerifiedEvent2,
    author: ScopedDirectAuthor,
}

impl ScopedDirectEvent {
    pub fn event(&self) -> &VerifiedEvent2 {
        &self.event
    }

    pub fn author(&self) -> ScopedDirectAuthor {
        self.author
    }
}

/// Evidence for the durable author index. The index hash excludes generation
/// and epoch so that renewal cannot claim a used sequence a second time.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScopedDirectAuthor {
    pub scope: ScopedIdentityScope,
    pub wire: Id,
    pub role: u8,
    pub authority: Id,
    pub generation: u64,
    pub grant: Id,
    pub certificate: Id,
    pub epoch: Id,
    pub sequence: u64,
    pub event: Id,
}

impl ScopedDirectAuthor {
    pub fn index_key(&self) -> Result<Id> {
        author_index(
            self.scope,
            self.wire,
            self.role,
            self.authority,
            self.sequence,
        )
    }
}

fn author_index(
    scope: ScopedIdentityScope,
    wire: Id,
    role: u8,
    authority: Id,
    sequence: u64,
) -> Result<Id> {
    require(
        scope.purpose == ScopedPurpose::Direct
            && role <= 1
            && ![scope.id, scope.incarnation, wire, authority].contains(&[0; 32]),
        "scoped author index binding",
    )?;
    let tuple = a([
        u(1),
        b(scope.id),
        b(scope.incarnation),
        b(wire),
        u(u64::from(role)),
        b(authority),
        u(sequence),
    ]);
    Ok(blake3::derive_key(
        SCOPED_AUTHOR_INDEX_DOMAIN,
        &encode(&tuple, 256)?,
    ))
}
