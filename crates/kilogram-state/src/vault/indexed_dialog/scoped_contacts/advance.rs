use super::*;
use crate::vault::indexed_dialog::{HistoryOperation, HistoryRepair, RootLayout, RuntimeContextSpec, RuntimeHead, RuntimeSelection};
use kilogram_identity::{ScopedAdvanceFrontier, ScopedAuthorityAdvance, ScopedAuthorityFloor, ScopedIdentityScope, VerifiedScopedGrant};
use kilogram_protocol::ordered_dialog_v2::{self as wire, ParsedConsent2, RootVerifiedCredential};

const STAGE_BYTES: usize = 128 * 1024;
const RECORD_BYTES: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct ScopedAdvanceLane {
    #[zeroize(skip)]
    pub spec: RuntimeContextSpec,
    #[zeroize(skip)]
    pub selection: RuntimeSelection,
    pub pre_native: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ScopedAdvanceStage {
    pub target: contacts::ContextRef,
    pub authorization: ScopedAuthorityAdvance,
    pub lanes: [ScopedAdvanceLane; 2],
    pub local_keys: ScopedPairKeys,
    pub wall: u64,
}

#[derive(Clone, Serialize)]
pub struct ScopedPermissionRenewal {
    pub target: contacts::ContextRef,
    pub previous_consents: [Id; 2],
    pub consents: [Vec<u8>; 2],
    pub wall: u64,
}

/// Authenticated local basis for an explicit successor approval. The known
/// revision is local policy and is not included in the peer proposal.
#[derive(Clone, Serialize, Deserialize)]
pub struct ScopedAdvanceBasis {
    pub target: contacts::ContextRef,
    pub scope: ScopedIdentityScope,
    pub local_role: u8,
    pub wire: [Id; 2],
    pub epochs: [Id; 2],
    pub grants: [Vec<u8>; 2],
    pub frontier: [[ScopedAdvanceFrontier; 2]; 2],
    pub known: [ScopedAuthorityFloor; 2],
}

impl ScopedAdvanceBasis {
    pub fn offer_kind(&self, advancing_role: u8) -> Result<wire::ScopedOfferKind> {
        let [a, b] = self.grants.each_ref().map(|grant| ScopedGrant::decode(grant));
        let previous_grants = [a, b].map(|grant| grant.map(|grant| grant.floor().digest));
        let [a, b] = previous_grants;
        let previous_grants = [a.map_err(|_| Error::Conflict)?, b.map_err(|_| Error::Conflict)?];
        if advancing_role > 1 { return Err(Error::Conflict); }
        let raw = postcard::to_allocvec(&self.frontier).map_err(|_| Error::Bound("scoped frontier"))?;
        Ok(wire::ScopedOfferKind::Advance {
            previous_epochs: self.epochs, previous_grants,
            frontier: wire::hash(b"kg:scoped-advance:local-frontier/v1\0", &raw), advancing_role,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::vault::indexed_dialog) struct EpochBoundary {
    pub authorization: ScopedAuthorityAdvance,
    pub slot: u8,
    pub role: u8,
    pub proof: Vec<u8>,
    pub session: Option<String>,
    pub base: [u64; 2],
    pub previous: [Id; 2],
    pub grants: [Vec<u8>; 2],
}

impl EpochBoundary {
    pub fn position(&self, role: u8, ordinal: u64) -> Result<u64> {
        self.base.get(usize::from(role)).and_then(|base| base.checked_add(ordinal))
            .ok_or(Error::Bound("scoped history position"))
    }
}

fn boundary_key(c: u8, epoch: Id) -> Result<Key> {
    Key::hash(c, Namespace::Runtime, blake3::derive_key("Kilogram Local Scoped Epoch History v1", &epoch))
}

fn active_key(c: u8) -> Result<Key> {
    runtime2::key(c, b"scoped-current-epoch/v1")
}

fn stage_key(slot: ScopedSlot) -> Result<Key> {
    Key::scoped(slot, Namespace::Runtime, *blake3::hash(b"kilogram:vault:scoped-next-epoch/v1\0").as_bytes())
}

fn codec<T: serde::de::DeserializeOwned>(bytes: &[u8], cap: usize) -> Result<T> {
    runtime2::unpack(bytes, cap)
}

fn credentials(spec: &RuntimeContextSpec) -> Result<[RootVerifiedCredential; 2]> {
    let [a, b] = spec.credentials.each_ref().map(|bytes| ParsedCredentialBundle::parse(bytes)
        .and_then(ParsedCredentialBundle::verify_root)
        .map_err(|_| Error::PolicyRejected("scoped successor credential")));
    let result = [a?, b?];
    if result.each_ref().map(RootVerifiedCredential::cert_ref) != spec.certs
        || result.each_ref().map(|credential| *credential.certificate().account_id().as_bytes()) != spec.accounts
        || result.iter().any(|credential| credential.scoped_grant().is_none())
    {
        return Err(Error::PolicyRejected("scoped successor role binding"));
    }
    Ok(result)
}

fn grant(set: &[RootVerifiedCredential; 2], index: usize) -> Result<&VerifiedScopedGrant> {
    set[index].scoped_grant().ok_or(Error::PolicyRejected("scoped advance grant"))
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn advance_slot(&self, target: contacts::ContextRef) -> Result<ScopedSlot> {
        if self.root.layout != RootLayout::RuntimeScoped14 {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let lane = self.root.contacts.as_ref().and_then(|root| root.scoped.as_ref())
            .and_then(|directory| directory.resolve(target)).ok_or(Error::OwnerMismatch)?;
        ScopedSlot::from_ordinal((2 * lane.logical_slot()) as u8).ok_or(Error::OwnerMismatch)
    }

    pub(in crate::vault::indexed_dialog) fn scoped_advance_pending(&mut self, c: u8) -> Result<bool> {
        let Some(slot) = ScopedSlot::from_tag(c) else { return Ok(false); };
        let first = ScopedSlot::from_ordinal((2 * slot.logical_slot()) as u8).ok_or(Error::OwnerMismatch)?;
        Ok(self.get(stage_key(first)?)?.is_some())
    }

    pub(in crate::vault::indexed_dialog) fn check_scoped_permission_renewal(
        &mut self,
        renewal: &ScopedPermissionRenewal,
    ) -> Result<Vec<(u8, RuntimeContextSpec)>> {
        let first = self.advance_slot(renewal.target)?;
        if !self.scoped_ready(first.tag())?
            || self.root.context_id(first.tag())? != renewal.target.context
            || self.scoped_advance_pending(first.tag())?
            || self.scoped_authority_changed(first.tag())?
            || renewal.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("scoped renewal currentness"));
        }
        let mut changed = Vec::with_capacity(2);
        for (index, consent) in renewal.consents.iter().enumerate() {
            let c = ScopedSlot::from_ordinal(first.ordinal() + index as u8).ok_or(Error::OwnerMismatch)?.tag();
            let mut spec: RuntimeContextSpec = self.read_advance(c, b"spec", runtime2::SPEC_BYTES)?;
            let current = ParsedConsent2::parse(&spec.consent).map_err(|_| Error::Integrity("scoped current consent"))?;
            let next = ParsedConsent2::parse(consent).map_err(|_| Error::PolicyRejected("scoped renewal consent"))?;
            if next.c() != self.root.context_id(c)? || next.origin() != &wire::Origin::Fresh
                || !(next.interval().0..next.interval().1).contains(&renewal.wall)
            {
                return Err(Error::PolicyRejected("scoped renewal consent binding"));
            }
            next.verify(&credentials(&spec)?).map_err(|_| Error::PolicyRejected("scoped renewal consent signatures"))?;
            if spec.consent == *consent {
                continue;
            }
            if current.reference() != renewal.previous_consents[index] || next.interval().1 <= current.interval().1 {
                return Err(Error::Conflict);
            }
            spec.consent = consent.clone();
            changed.push((c, spec));
        }
        Ok(changed)
    }

    pub(in crate::vault::indexed_dialog) fn apply_scoped_permission_renewal(&mut self, renewal: &ScopedPermissionRenewal) -> Result<()> {
        let changes = self.check_scoped_permission_renewal(renewal)?;
        if changes.is_empty() {
            return Ok(());
        }
        for (c, spec) in changes {
            let mut head: RuntimeHead = self.read_advance(c, b"head", runtime2::HEAD_BYTES)?;
            head.generation = head.generation.checked_add(1).ok_or(Error::Bound("context generation"))?;
            self.replace_successor_record(c, b"spec", &spec, runtime2::SPEC_BYTES)?;
            self.replace_successor_record(c, b"head", &head, runtime2::HEAD_BYTES)?;
        }
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(renewal.wall);
        self.save_account(&profile)
    }

    fn read_advance<T: serde::de::DeserializeOwned>(&mut self, c: u8, name: &[u8], cap: usize) -> Result<T> {
        let raw = self.get(runtime2::key(c, name)?)?.ok_or(Error::OwnerMismatch)?;
        codec(&raw, cap)
    }

    fn previous_frontier(&mut self, c: u8) -> Result<[ScopedAdvanceFrontier; 2]> {
        let (_, heads) = self.history_view(c)?;
        let mut frontier = [ScopedAdvanceFrontier { ordinal: 0, sequence: 0, event: [0; 32] }; 2];
        for (role, saved) in frontier.iter_mut().enumerate() {
            let ordinal = heads.frontiers[role].checked_sub(1).ok_or(Error::Conflict)?;
            let (last, _) = self.runtime_event_at_position(c, role as u8, ordinal)?;
            if heads.tails[role] != Some(last.id) {
                return Err(Error::Integrity("scoped advance frontier"));
            }
            *saved = ScopedAdvanceFrontier { ordinal, sequence: last.sequence, event: last.id };
        }
        Ok(frontier)
    }

    pub(in crate::vault::indexed_dialog) fn scoped_advance_basis(&mut self, target: contacts::ContextRef) -> Result<ScopedAdvanceBasis> {
        self.scoped_transition_basis(target, false)
    }

    pub(in crate::vault::indexed_dialog) fn scoped_permission_basis(&mut self, target: contacts::ContextRef) -> Result<ScopedAdvanceBasis> {
        self.scoped_transition_basis(target, true)
    }

    fn scoped_transition_basis(&mut self, target: contacts::ContextRef, permission_only: bool) -> Result<ScopedAdvanceBasis> {
        let first = self.advance_slot(target)?;
        let first_tag = first.tag();
        let second_tag = first_tag.checked_add(1).ok_or(Error::OwnerMismatch)?;
        let a: RuntimeHead = self.read_advance(first_tag, b"head", runtime2::HEAD_BYTES)?;
        let b: RuntimeHead = self.read_advance(second_tag, b"head", runtime2::HEAD_BYTES)?;
        let spec: RuntimeContextSpec = self.read_advance(first_tag, b"spec", runtime2::SPEC_BYTES)?;
        let established = [a.phase, b.phase] == [3, 3] && a.active && b.active;
        // A reconciled successor may need a fresh lease before either lane
        // can bootstrap. Its original selected transcript remains untouched.
        let successor = permission_only && self.scoped_active_boundary(first_tag)?.is_some()
            && self.scoped_active_boundary(second_tag)?.is_some();
        if !self.scoped_ready(first_tag)? || target.context != a.context
            || a.role > 1 || a.role != b.role || (!established && !successor)
            || a.blocked.is_some() || b.blocked.is_some()
        {
            return Err(Error::PolicyRejected("scoped advance requires both current lanes"));
        }
        let peers = credentials(&spec)?;
        let own = grant(&peers, usize::from(a.role))?.floor();
        let known = [self.known_scoped_floor(authority_key(first, 0)?, grant(&peers, 0)?.floor())?,
            self.known_scoped_floor(authority_key(first, 1)?, grant(&peers, 1)?.floor())?];
        let encode = |role: usize| grant(&peers, role)?.encode().map_err(|_| Error::Conflict);
        Ok(ScopedAdvanceBasis {
            target, scope: own.scope, local_role: a.role, wire: [a.context, b.context],
            epochs: [a.epoch.unwrap_or_default(), b.epoch.unwrap_or_default()],
            grants: [encode(0)?, encode(1)?],
            frontier: [self.previous_frontier(first_tag)?, self.previous_frontier(second_tag)?],
            known,
        })
    }

    fn verify_scoped_advance(&mut self, stage: &ScopedAdvanceStage, current: u64) -> Result<ScopedSlot> {
        let first = self.advance_slot(stage.target)?;
        let claim = stage.authorization.claim();
        let wall = stage.wall;
        if current < self.account_profile()?.wall_high_water || wall > current || !self.scoped_ready(first.tag())? {
            return Err(Error::PolicyRejected("scoped advance currentness"));
        }
        let old_spec: RuntimeContextSpec = self.read_advance(first.tag(), b"spec", runtime2::SPEC_BYTES)?;
        let before = credentials(&old_spec)?;
        let after = credentials(&stage.lanes[0].spec)?;
        let own = usize::from(old_spec.role);
        let old_keys = self.prepared_keys(first)?;
        if own > 1 || stage.local_keys.signing().device_id() != after[own].certificate().device_id()
            || stage.local_keys.encryption().public_key() != after[own].certificate().encryption_public_key()
            || stage.local_keys.authority_nonce()?.protected_bytes() != old_keys.authority_nonce()?.protected_bytes()
        {
            return Err(Error::PolicyRejected("scoped successor key binding"));
        }
        // The scopes and allowed changing role are authenticated by the
        // advancing scoped Root, the unchanged peer and the next device.
        stage.authorization.verify([grant(&before, 0)?, grant(&before, 1)?],
            [grant(&after, 0)?, grant(&after, 1)?], wall)
            .map_err(|_| Error::PolicyRejected("scoped advance authorization"))?;
        for role in [0_u8, 1] {
            let old = grant(&before, usize::from(role))?.floor();
            let known = self.known_scoped_floor(authority_key(first, role)?, old)?;
            grant(&after, usize::from(role))?.check_floor(known)
                .map_err(|_| Error::PolicyRejected("scoped successor below known authority"))?;
        }
        for (index, staged) in stage.lanes.iter().enumerate() {
            let c = ScopedSlot::from_ordinal(first.ordinal() + index as u8).ok_or(Error::OwnerMismatch)?.tag();
            let head: RuntimeHead = self.read_advance(c, b"head", runtime2::HEAD_BYTES)?;
            let prior: RuntimeContextSpec = self.read_advance(c, b"spec", runtime2::SPEC_BYTES)?;
            let new = credentials(&staged.spec)?;
            if head.phase != 3 || !head.active || head.blocked.is_some()
                || head.role != staged.spec.role || head.role != old_spec.role
                || head.context != claim.wire[index]
                || head.epoch != Some(claim.previous_epochs[index])
                || prior.certs != old_spec.certs || prior.credentials != old_spec.credentials
                || staged.spec.accounts != prior.accounts || staged.spec.credentials != stage.lanes[0].spec.credentials
                || self.previous_frontier(c)? != claim.frontier[index]
                || staged.pre_native.is_empty() || staged.pre_native.len() > STAGE_BYTES
                || staged.spec.own_locator.is_some() || staged.spec.peer_locator.is_some()
                || staged.spec.own_locator_revision != 0 || staged.spec.peer_locator_revision != 0
            {
                return Err(Error::Conflict);
            }
            for namespace in [Namespace::Queue, Namespace::Pending, Namespace::Undelivered] {
                let tree = Key::ordinal(c, namespace, 0)?.slot()?;
                if self.root.roots[tree].count != 0 {
                    return Err(Error::PolicyRejected("scoped advance old deliveries unresolved"));
                }
            }
            let consent = ParsedConsent2::parse(&staged.spec.consent).map_err(|_| Error::PolicyRejected("successor consent"))?;
            if consent.c() != head.context || consent.reference() != claim.permissions[index]
                || staged.selection.selected_consent != staged.spec.consent
                || !(consent.interval().0..consent.interval().1).contains(&wall)
            {
                return Err(Error::PolicyRejected("scoped advance consent binding"));
            }
            consent.verify(&new).map_err(|_| Error::PolicyRejected("scoped advance consent"))?;
            wire::verify_membership(head.context, &new, &staged.spec.membership)
                .map_err(|_| Error::PolicyRejected("scoped advance membership"))?;
            self.check_staged_epoch(c, staged, claim.next_epochs[index])?;
        }
        Ok(first)
    }

    pub(in crate::vault::indexed_dialog) fn check_scoped_advance(&mut self, stage: &ScopedAdvanceStage, wall: u64) -> Result<Option<(Key, Vec<u8>)>> {
        let first = self.verify_scoped_advance(stage, wall)?;
        let key = stage_key(first)?;
        let bytes = runtime2::packed(stage, STAGE_BYTES)?;
        if let Some(old) = self.get(key)? {
            if old == bytes {
                return Ok(None);
            }
            // A signed durable stage may already have furnished Ready to the
            // counterpart. Ticket expiry never permits replacing that stage.
            return Err(Error::Conflict);
        }
        Ok(Some((key, bytes)))
    }

    fn check_staged_epoch(&mut self, c: u8, lane: &ScopedAdvanceLane, expected_epoch: Id) -> Result<()> {
        let chosen = self.rt_selection_check(c, &lane.selection, &lane.spec)?;
        if chosen.e != expected_epoch {
            return Err(Error::PolicyRejected("unexpected scoped successor epoch"));
        }
        runtime2::packed(&lane.selection, STAGE_BYTES)?;
        runtime2::packed(&lane.spec, runtime2::SPEC_BYTES)?;
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_scoped_advance_stage(&mut self, stage: &ScopedAdvanceStage, wall: u64) -> Result<()> {
        if let Some((key, bytes)) = self.check_scoped_advance(stage, wall)? {
            self.put(key, &bytes, 0, true)?;
            let mut profile = self.account_profile()?;
            if profile.wall_high_water < wall {
                profile.wall_high_water = wall;
                self.save_account(&profile)?;
            }
        }
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn read_scoped_advance_stage(&mut self, target: contacts::ContextRef) -> Result<Option<ScopedAdvanceStage>> {
        let first = self.advance_slot(target)?;
        self.get(stage_key(first)?)?.map(|bytes| codec(&bytes, STAGE_BYTES)).transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_scoped_activation(
        &mut self, target: contacts::ContextRef, request: [u8; 16], wall: u64,
    ) -> Result<Option<(ScopedSlot, ScopedAdvanceStage)>> {
        let first = self.advance_slot(target)?;
        if self.scoped_active_boundary(first.tag())?.is_some_and(|active| active.authorization.claim().request == request) {
            return Ok(None);
        }
        let stage = self.read_scoped_advance_stage(target)?.ok_or(Error::OwnerMismatch)?;
        if stage.authorization.claim().request != request || stage.target != target {
            return Err(Error::Conflict);
        }
        self.verify_scoped_advance(&stage, wall)?;
        Ok(Some((first, stage)))
    }

    pub(in crate::vault::indexed_dialog) fn activate_scoped_advance(
        &mut self, target: contacts::ContextRef, request: [u8; 16], wall: u64,
    ) -> Result<()> {
        let Some((first, stage)) = self.check_scoped_activation(target, request, wall)? else { return Ok(()); };
        let claim = stage.authorization.claim();
        let after = credentials(&stage.lanes[0].spec)?;
        let grants = [grant(&after, 0)?.encode(), grant(&after, 1)?.encode()]
            .map(|encoded| encoded.map_err(|_| Error::Integrity("scoped successor grant encoding")));
        let [a, b] = grants;
        let grants = [a?, b?];
        for (index, staged) in stage.lanes.iter().enumerate() {
            let lane = ScopedSlot::from_ordinal(first.ordinal() + index as u8).ok_or(Error::OwnerMismatch)?;
            let c = lane.tag();
            let original: RuntimeHead = self.read_advance(c, b"head", runtime2::HEAD_BYTES)?;
            let chosen = self.rt_selection_check(c, &staged.selection, &staged.spec)?;
            let profile = self.scoped_profile(c)?;
            let (profile, next) = staged.successor_state(&profile, &original, wall)?;
            let role = usize::from(original.role);
            self.put_scoped_profile(lane, &profile)?;
            if let Some((id, _, _, _)) = self.root.ledger(c)?.runtime_state().grant {
                self.history_apply(c, HistoryOperation::RepairCredit(HistoryRepair::CancelGrant { id }))?;
            }
            let native = Key::hash(c, Namespace::Native, [0; 32])?;
            self.remove(native)?;
            let frontier = claim.frontier[index];
            let boundary = EpochBoundary {
                authorization: stage.authorization.clone(), slot: index as u8, role: original.role,
                proof: staged.selection.proof.clone(), session: None, grants: grants.clone(),
                base: [frontier[0].ordinal.checked_add(1).ok_or(Error::Bound("scoped history position"))?,
                    frontier[1].ordinal.checked_add(1).ok_or(Error::Bound("scoped history position"))?],
                previous: frontier.map(|entry| entry.event),
            };
            let span_key = boundary_key(c, chosen.e)?;
            if self.get(span_key)?.is_some() {
                return Err(Error::Conflict);
            }
            self.put(span_key, &runtime2::packed(&boundary, RECORD_BYTES)?, 0, false)?;
            self.put(active_key(c)?, &chosen.e, 0, false)?;
            self.replace_successor_record(c, b"head", &next, runtime2::HEAD_BYTES)?;
            self.replace_successor_record(c, b"spec", &staged.spec, runtime2::SPEC_BYTES)?;
            let mut selected = staged.selection.clone();
            if role == 0 {
                selected.grant.clear();
                selected.proof.clear();
            }
            self.replace_successor_record(c, b"selection", &selected, runtime2::SELECTION_BYTES)?;
            self.replace_successor_record(c, b"pre-native", &Some(&staged.pre_native), runtime2::PRE_NATIVE_BYTES)?;
        }
        self.put(keys_key(first)?, stage.local_keys.encode().as_slice(), 0, true)?;
        for role in [0_u8, 1] {
            let key = authority_key(first, role)?;
            if self.get(key)?.is_some() {
                self.remove(key)?;
            }
        }
        self.remove(stage_key(first)?)?;
        self.advance_scoped_metadata()?;
        let mut account = self.account_profile()?;
        if account.wall_high_water < wall {
            account.wall_high_water = wall;
            self.save_account(&account)?;
        }
        Ok(())
    }

    fn replace_successor_record<T: Serialize>(&mut self, c: u8, name: &[u8], value: &T, cap: usize) -> Result<()> {
        let bytes = runtime2::packed(value, cap)?;
        self.put(runtime2::key(c, name)?, &bytes, (cap - bytes.len()) as u64, false)
    }

    pub(in crate::vault::indexed_dialog) fn scoped_history_boundary(&mut self, c: u8, epoch: Id) -> Result<Option<EpochBoundary>> {
        let Some(slot) = ScopedSlot::from_tag(c) else { return Ok(None); };
        let Some(raw) = self.get(boundary_key(c, epoch)?)? else { return Ok(None); };
        let value: EpochBoundary = codec(&raw, RECORD_BYTES)?;
        let claim = value.authorization.claim();
        let index = usize::from(value.slot);
        if index != slot.wire_slot() || value.role > 1 || claim.next_epochs[index] != epoch
            || claim.wire[index] != self.root.context_id(c)?
            || value.session.as_ref().is_some_and(|session| session.len() != 43 || !session.is_ascii())
            || value.proof.is_empty()
            || value.previous != claim.frontier[index].map(|entry| entry.event)
            || value.base.into_iter().zip(claim.frontier[index])
                .any(|(base, entry)| Some(base) != entry.ordinal.checked_add(1))
        {
            return Err(Error::Integrity("scoped epoch history boundary"));
        }
        for (role, grant) in value.grants.iter().enumerate() {
            let grant = ScopedGrant::decode(grant).map_err(|_| Error::Integrity("scoped epoch history grant"))?;
            if grant.floor().scope != claim.scope || grant.floor().digest != claim.next_grants[role] {
                return Err(Error::Integrity("scoped epoch history grant binding"));
            }
        }
        Ok(Some(value))
    }

    pub(in crate::vault::indexed_dialog) fn scoped_active_boundary(&mut self, c: u8) -> Result<Option<EpochBoundary>> {
        if ScopedSlot::from_tag(c).is_none() {
            return Ok(None);
        }
        let Some(raw) = self.get(active_key(c)?)? else { return Ok(None); };
        let epoch: Id = raw.as_slice().try_into().map_err(|_| Error::Integrity("scoped current epoch"))?;
        self.scoped_history_boundary(c, epoch)?.map(Some).ok_or(Error::Integrity("scoped current epoch absent"))
    }

    pub(in crate::vault::indexed_dialog) fn bind_scoped_epoch_session(&mut self, c: u8, epoch: Id, proof: &[u8], session: &str) -> Result<bool> {
        let Some(mut boundary) = self.scoped_active_boundary(c)? else { return Ok(false); };
        if boundary.authorization.claim().next_epochs[usize::from(boundary.slot)] != epoch
            || boundary.proof != proof || session.len() != 43 || !session.is_ascii() {
            return Err(Error::PolicyRejected("scoped epoch session changed"));
        }
        if let Some(known) = boundary.session {
            if known != session { return Err(Error::Conflict); }
            return Ok(true);
        }
        boundary.session = Some(session.to_owned());
        self.put(boundary_key(c, epoch)?, &runtime2::packed(&boundary, RECORD_BYTES)?, 0, false)?;
        Ok(true)
    }
}

impl ScopedAdvanceLane {
    /// Common authenticated inputs for sealing the local provider and for
    /// installing exactly that provider. No current record changes here.
    pub fn successor_state(&self, before: &RuntimeProfile, original: &RuntimeHead, wall: u64)
        -> Result<(RuntimeProfile, RuntimeHead)>
    {
        let picked = super::super::history::protocol2::source::read_fresh_binding2(&self.selection.proof)?;
        let after = credentials(&self.spec)?;
        let role = usize::from(original.role);
        if role > 1 || self.spec.role != original.role || before.account != self.spec.accounts[role]
            || picked.c != original.context || picked.certs != self.spec.certs {
            return Err(Error::Conflict);
        }
        let own = &after[role];
        let peer = &after[1 - role];
        let cert = |credential: &RootVerifiedCredential| credential.certificate().encode()
            .map_err(|_| Error::Integrity("scoped successor certificate encoding"));
        let authority = |credential: &RootVerifiedCredential| credential.authority().encode()
            .map_err(|_| Error::Integrity("scoped successor authority encoding"));
        let mut profile = before.clone();
        profile.enrollment = RuntimeEnrollment {
            device: *own.certificate().device_id().as_bytes(),
            certificate: cert(own)?,
            authority: authority(own)?,
            authority_revision: own.authority().revision(),
        };
        profile.peer = Some(RuntimePeerPin {
            account: *peer.certificate().account_id().as_bytes(),
            certificate: peer.cert_ref(),
            revision: peer.authority().revision(),
            authority: authority(peer)?,
        });
        profile.wall_high_water = profile.wall_high_water.max(wall);
        profile.policy_generation = profile.policy_generation.checked_add(1)
            .ok_or(Error::Bound("scoped policy generation"))?;
        let mut next = RuntimeHead::new(original.context, original.role);
        next.generation = original.generation.checked_add(1).ok_or(Error::Bound("runtime generation"))?;
        next.phase = if role == 0 { 1 } else { 2 };
        next.offer = Some(picked.offer);
        next.native_generation = 1;
        next.native_hash = Some(*blake3::hash(&self.pre_native).as_bytes());
        if role == 1 {
            next.grant = Some(picked.grant);
            next.dialog = Some(picked.d);
            next.epoch = Some(picked.e);
            next.mode_ref = Some(picked.q);
        }
        next.check()?;
        Ok((profile, next))
    }
}
