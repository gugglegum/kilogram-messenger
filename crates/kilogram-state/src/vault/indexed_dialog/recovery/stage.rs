//! Protected new workspace for one Direct selection. Legacy/native state from
//! an earlier device is never accepted into this record.
use super::*;
use crate::vault::indexed_dialog::{
    RuntimeContextSpec, RuntimeSelection, ScopedAdvanceLane, ScopedPairKeys, ScopedPairPrepare,
};
use kilogram_identity::DeviceIdentity;
use kilogram_protocol::{
    groups_v1::{self as wire, Signed},
    ordered_dialog_v2::{self as od, ParsedConsent2},
    recovery_direct_v1::{CheckedIntent, Committed, Intent, Prepared},
    recovery_route_v1::ReadKey,
};
use zeroize::Zeroizing;

mod early_refusal;
pub use early_refusal::CancelProvisionalDirectFinal;
mod promotion;
pub use promotion::{NativePeerEvidence, PromoteNative};

const MAX_STAGE_BYTES: usize = 320 * 1024;
pub(in crate::vault::indexed_dialog) const PROMOTE_OPERATION_LIMIT: usize = MAX_STAGE_BYTES + 32 * 1024;
pub(in crate::vault::indexed_dialog) const STAGE_OPERATION_LIMIT: usize = MAX_STAGE_BYTES + 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Stage {
    data: StageData,
    proof: Signed<Prepared>,
}

#[derive(Clone, Serialize, Deserialize)]
struct StageData {
    slot: u8,
    pair: ScopedPairPrepare,
    lanes: [ScopedAdvanceLane; 2],
    pub next_keys: ScopedPairKeys,
    pub routes: [ReadKey; 2],
    own_publisher: Id,
}

#[derive(Clone, Serialize)]
pub struct Save {
    pub scope: Scope,
    pub stage: Stage,
    pub wall: u64,
}

#[derive(Clone, Serialize)]
pub struct PeerPrepared {
    pub scope: Scope,
    pub proof: Signed<Prepared>,
    pub wall: u64,
}

impl StageData {
    fn digest(&self) -> Result<Id> {
        let body = Zeroizing::new(runtime2::packed(self, MAX_STAGE_BYTES)?);
        Ok(wire::digest(b"kg/direct-recovery/local-stage/v1", &body))
    }
}

impl Stage {
    pub(super) fn routes(&self) -> [ReadKey; 2] {
        self.data.routes.clone()
    }

    pub(super) fn publisher(&self) -> Zeroizing<Id> {
        Zeroizing::new(self.data.own_publisher)
    }

    pub fn prepare(
        cutover: &Cutover,
        pair: ScopedPairPrepare,
        lanes: [ScopedAdvanceLane; 2],
        next_keys: ScopedPairKeys,
        routes: [ReadKey; 2],
        own_publisher: Zeroizing<Id>,
    ) -> Result<Self> {
        let intent = cutover.checked(&cutover.intent().prior)?;
        let data = StageData {
            slot: cutover.slot(),
            pair,
            lanes,
            next_keys,
            routes,
            own_publisher: *own_publisher,
        };
        let proof = intent
            .prepared(
                &data.next_keys.signing(),
                cutover.local_role(),
                data.digest()?,
            )
            .map_err(|_| invalid())?;
        let stage = Self { data, proof };
        stage.check(&intent, cutover)?;
        Ok(stage)
    }

    pub fn local_install_receipt(
        &self,
        cutover: &Cutover,
        wall: u64,
    ) -> Result<Option<Signed<Committed>>> {
        use kilogram_protocol::recovery_direct_v1::Role;
        if cutover.local_commit_end(wall)?.is_none() {
            return Ok(None);
        }
        let [Some(first), Some(second)] =
            [Role::Coordinator, Role::Partner].map(|role| cutover.prepared(role))
        else {
            return Err(Error::Integrity("Direct recovery preparations disappeared"));
        };
        let checked = cutover.checked(&cutover.intent().prior)?;
        self.check(&checked, cutover)?;
        let proofs = checked
            .verify_preparations([first, second])
            .map_err(|_| invalid())?;
        Ok(Some(
            checked
                .committed(&self.data.next_keys.signing(), cutover.local_role(), proofs)
                .map_err(|_| invalid())?,
        ))
    }

    fn check(&self, intent: &CheckedIntent, cutover: &Cutover) -> Result<()> {
        let role = cutover.local_role();
        let data = &self.data;
        if data.slot != cutover.slot()
            || data.own_publisher == [0; 32]
            || self.proof.data.stage != data.digest()?
            || data.routes[0].shares_material(&data.routes[1])
            || data.routes[role.index()].record_key()
                != DeviceIdentity::from_secret_bytes(data.own_publisher)
                    .device_id()
                    .as_bytes()
        {
            return Err(Error::Conflict);
        }
        intent
            .verify_signer(role, &data.next_keys.signing())
            .map_err(|_| invalid())?;
        intent
            .verify_prepared(&self.proof, role)
            .map_err(|_| invalid())?;
        let next = cutover.intent();
        let pair = &data.pair;
        if pair.slot != cutover.slot()
            || usize::from(pair.local_role) != role.index()
            || pair.cutover.is_some()
            || pair.intent.request != next.request
            || pair.intent.scope != next.prior.scope
            || pair.intent.wire != next.prior.lanes
        {
            return Err(Error::Conflict);
        }
        let credentials = pair.binding()?;
        for (index, grant) in pair.grants.iter().enumerate() {
            let value = kilogram_identity::ScopedGrant::decode(grant).map_err(|_| invalid())?;
            if value.floor() != next.next_floors[index] {
                return Err(invalid());
            }
        }
        let own = credentials
            .credential(pair.local_role)
            .map_err(|_| invalid())?;
        if data.next_keys.encryption().public_key() != own.certificate().encryption_public_key() {
            return Err(invalid());
        }
        for (index, route) in data.routes.iter().enumerate() {
            if route.commitment().map_err(|_| invalid())? != next.next_routes[index] {
                return Err(Error::Conflict);
            }
        }
        for (index, lane) in data.lanes.iter().enumerate() {
            if usize::from(lane.spec.role) != role.index()
                || lane.pre_native.is_empty()
                || lane.spec.own_locator.is_some()
                || lane.spec.peer_locator.is_some()
                || lane.spec.own_locator_revision != 0
                || lane.spec.peer_locator_revision != 0
            {
                return Err(Error::Conflict);
            }
            // Same static OD2 membership, selection and scoped credential
            // checks as initial installation, with the exact recovery C/E.
            check_recovery_lane(&lane.spec, &lane.selection, &lane.pre_native, next, index)?;
        }
        Ok(())
    }
}

impl Drop for StageData {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.own_publisher.zeroize();
    }
}

fn check_recovery_lane(
    spec: &RuntimeContextSpec,
    selection: &RuntimeSelection,
    native: &[u8],
    intent: &Intent,
    index: usize,
) -> Result<()> {
    if native.len() > runtime2::PRE_NATIVE_BYTES || selection.selected_consent != spec.consent {
        return Err(Error::Bound("Direct recovery provider stage"));
    }
    let [a, b] = spec.credentials.each_ref().map(|bytes| {
        od::ParsedCredentialBundle::parse(bytes)
            .and_then(od::ParsedCredentialBundle::verify_root)
            .map_err(|_| invalid())
    });
    let ids = [a?, b?];
    if ids.each_ref().map(od::RootVerifiedCredential::cert_ref) != spec.certs
        || ids
            .each_ref()
            .map(|credential| *credential.certificate().account_id().as_bytes())
            != spec.accounts
        || ids.iter().enumerate().any(|(index, id)| {
            id.scoped_grant()
                .is_none_or(|grant| grant.floor() != intent.next_floors[index])
        })
    {
        return Err(invalid());
    }
    let context = intent.prior.lanes[index];
    let consent = ParsedConsent2::parse(&spec.consent).map_err(|_| invalid())?;
    if consent.c() != context || consent.origin() != &od::Origin::Fresh {
        return Err(invalid());
    }
    consent.verify(&ids).map_err(|_| invalid())?;
    od::verify_membership(context, &ids, &spec.membership).map_err(|_| invalid())?;
    let mode = od::ParsedModeProof2::parse(&selection.proof).map_err(|_| invalid())?;
    if mode.origin() != &od::Origin::Fresh {
        return Err(invalid());
    }
    mode.verify(&od::SelectionEvidence2 {
        peers: ids,
        membership: spec.membership.clone(),
        initial_pair: Some(selection.initial_pair.clone()),
        previous: None,
    })
    .map_err(|_| invalid())?;
    let fields = history::protocol2::source::read_fresh_binding2(&selection.proof)?;
    if fields.c != context
        || fields.e != intent.next_epochs[index]
        || fields.certs != spec.certs
        || fields.offer != history_types::hash_parts(b"kg:od2:control-id\0", &[&selection.offer])
        || fields.grant != history_types::hash_parts(b"kg:od2:control-id\0", &[&selection.grant])
    {
        return Err(invalid());
    }
    runtime2::packed(spec, runtime2::SPEC_BYTES)?;
    runtime2::packed(selection, runtime2::SELECTION_BYTES)?;
    Ok(())
}

fn invalid() -> Error {
    Error::PolicyRejected("Direct recovery prepared workspace")
}

pub(super) fn key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery direct workspace/v1", &[slot]),
    )
}

impl RuntimeRepository {
    pub fn direct_recovery_stage(&self, slot: u8) -> Result<Option<Stage>> {
        self.read_groups(|work| {
            let Some(cutover) = work.read_cutover(slot)? else {
                return Ok(None);
            };
            work.read_direct_recovery_stage(&cutover)
        })
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn current_prepared_cutover(&mut self, scope: Scope, wall: u64) -> Result<Cutover> {
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = scope
        else {
            return Err(Error::OwnerMismatch);
        };
        if !self.read_recovery_settings()?.allows(scope)
            || wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected(
                "Direct recovery consent or clock changed",
            ));
        }
        let cutover = self.read_cutover(slot)?.ok_or(Error::OwnerMismatch)?;
        let preparation = self
            .exact_direct_preparation(slot, pair, generation)?
            .ok_or(Error::OwnerMismatch)?;
        cutover.checked(&preparation.anchor().initial)?;
        Ok(cutover)
    }

    pub(super) fn read_direct_recovery_stage(
        &mut self,
        cutover: &Cutover,
    ) -> Result<Option<Stage>> {
        let Some(raw) = self.get(key(cutover.slot())?)?.map(Zeroizing::new) else {
            return Ok(None);
        };
        let stage: Stage = runtime2::unpack(&raw, MAX_STAGE_BYTES)?;
        if cutover.prepared(cutover.local_role()) != Some(&stage.proof) {
            return Err(Error::Integrity("Direct recovery workspace proof"));
        }

        // Re-read and authenticate the leaf on every call. Only Stage::check
        // is deterministic on these two full inputs. Never memoize admission,
        // a peer proof, the clock, the installed lanes or a transaction guard.
        let selection = Zeroizing::new(runtime2::packed(cutover, SELECTED_DIRECT_BYTES)?);
        let stamp = (
            self.crypto.hash(63, b"recovery-stage-check/selection/v1", &selection)?,
            self.crypto.hash(63, b"recovery-stage-check/workspace/v1", &raw)?,
        );
        let last = &self.crypto.checked_direct_stage;
        if !last.lock().is_ok_and(|entry| *entry == Some(stamp)) {
            stage.check(&cutover.checked(&cutover.intent().prior)?, cutover)?;
            if let Ok(mut entry) = last.lock() {
                *entry = Some(stamp);
            }
        }
        Ok(Some(stage))
    }

    pub(in crate::vault::indexed_dialog) fn check_direct_recovery_stage(
        &mut self,
        save: &Save,
    ) -> Result<Option<Cutover>> {
        let mut cutover = self.current_prepared_cutover(save.scope, save.wall)?;
        save.stage
            .check(&cutover.checked(&cutover.intent().prior)?, &cutover)?;
        let prior = &cutover.intent().prior;
        if self.read_live_direct_preparation(cutover.slot())?.is_some() {
            self.check_direct_archive_capacity(cutover.slot())?;
        }
        let preparation = self
            .exact_direct_preparation(cutover.slot(), prior.pair, prior.generation)?
            .ok_or(Error::OwnerMismatch)?;
        if save.stage.data.routes.iter().any(|direction| {
            preparation
                .routes()
                .iter()
                .any(|old| direction.shares_material(old))
        }) {
            return Err(Error::PolicyRejected(
                "Direct recovery route key was reused",
            ));
        }
        if let Some(retained) = self.read_direct_recovery_stage(&cutover)? {
            return if retained.proof == save.stage.proof {
                Ok(None)
            } else {
                Err(Error::Conflict)
            };
        }
        if !cutover.record_prepared(save.stage.proof.clone(), save.wall)? {
            return Err(Error::Integrity("missing Direct recovery workspace"));
        }
        for lane in &save.stage.data.lanes {
            let current = ParsedConsent2::parse(&lane.spec.consent).map_err(|_| invalid())?;
            if !(current.interval().0..current.interval().1).contains(&save.wall) {
                return Err(invalid());
            }
        }
        Ok(Some(cutover))
    }

    pub(in crate::vault::indexed_dialog) fn apply_direct_recovery_stage(
        &mut self,
        save: &Save,
    ) -> Result<()> {
        if let Some(cutover) = self.check_direct_recovery_stage(save)? {
            self.write_prepared_stage(&cutover, &save.stage, save.wall)?;
        }
        Ok(())
    }

    fn write_prepared_stage(&mut self, cutover: &Cutover, stage: &Stage, wall: u64) -> Result<()> {
        let prepared = self
            .exact_direct_preparation(
                cutover.slot(),
                cutover.intent().prior.pair,
                cutover.intent().prior.generation,
            )?
            .ok_or(Error::OwnerMismatch)?;
        let raw = Zeroizing::new(runtime2::packed(stage, MAX_STAGE_BYTES)?);
        self.put(
            key(cutover.slot())?,
            &raw,
            (MAX_STAGE_BYTES - raw.len()) as u64,
            true,
        )?;
        self.write_cutover(cutover, wall)?;
        let root = self
            .root
            .contacts
            .as_mut()
            .and_then(|entry| entry.recovery.as_mut())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let family = match prepared.target() {
            PreparationTarget::Legacy(_) => 0,
            PreparationTarget::Scoped(_) => contacts::MAX_RELATIONSHIPS as u8,
        };
        root.staged |= 1 << (family + cutover.slot());
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn check_direct_recovery_peer_prepared(
        &mut self,
        peer: &PeerPrepared,
    ) -> Result<Option<Cutover>> {
        let mut cutover = self.current_prepared_cutover(peer.scope, peer.wall)?;
        if peer.proof.data.subject.role == cutover.local_role()
            || self.read_direct_recovery_stage(&cutover)?.is_none()
        {
            return Err(Error::Conflict);
        }
        cutover
            .record_prepared(peer.proof.clone(), peer.wall)
            .map(|changed| changed.then_some(cutover))
    }

    pub(in crate::vault::indexed_dialog) fn apply_direct_recovery_peer_prepared(
        &mut self,
        peer: &PeerPrepared,
    ) -> Result<()> {
        if let Some(cutover) = self.check_direct_recovery_peer_prepared(peer)? {
            self.write_cutover(&cutover, peer.wall)?;
        }
        Ok(())
    }
}

// Compound recovery operation for recovery/stage.rs. Network proof is
// produced and checked on the current recovery transport by the Owner.
#[derive(Clone, Serialize)]
pub struct CommitLocal {
    pub scope: Scope,
    pub receipt: Signed<Committed>,
    pub wall: u64,
}

#[derive(Clone, Serialize)]
pub struct PeerCommit {
    pub scope: Scope,
    pub receipt: Signed<Committed>,
    pub prepared: Option<Signed<Prepared>>,
    pub wall: u64,
}

struct CheckedCommit {
    cutover: Cutover,
    stage: Stage,
    old_scoped: Option<(u64, [Id; 2])>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn cutover_exact_scope(&mut self, scope: Scope) -> Result<Cutover> {
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = scope
        else {
            return Err(Error::OwnerMismatch);
        };
        let value = self.read_cutover(slot)?.ok_or(Error::OwnerMismatch)?;
        if value.intent().prior.pair != pair || value.intent().prior.generation != generation {
            return Err(Error::Conflict);
        }
        Ok(value)
    }

    fn checked_recovery_local_commit(&mut self, op: &CommitLocal) -> Result<Option<CheckedCommit>> {
        let retained = self.cutover_exact_scope(op.scope)?;
        let subject = op.receipt.data.subject;
        if let Some(prior) = retained.local_receipt(subject.request, subject.intent)? {
            return if prior == &op.receipt {
                Ok(None)
            } else {
                Err(Error::Conflict)
            };
        }
        let mut cutover = self.current_prepared_cutover(op.scope, op.wall)?;
        let stage = self
            .read_direct_recovery_stage(&cutover)?
            .ok_or(Error::OwnerMismatch)?;
        let Scope::Direct {
            slot,
            pair,
            generation,
        } = op.scope
        else {
            return Err(Error::OwnerMismatch);
        };
        let preparation = self
            .exact_direct_preparation(slot, pair, generation)?
            .ok_or(Error::OwnerMismatch)?;
        let previous = match preparation.target() {
            PreparationTarget::Legacy(address) | PreparationTarget::Scoped(address) => address,
        };
        if stage.data.pair.card != previous.card {
            return Err(Error::OwnerMismatch);
        }
        let first =
            scoped_contacts::ScopedSlot::from_ordinal(slot * 2).ok_or(Error::OwnerMismatch)?;
        let old_scoped = self.root.contacts.as_ref().and_then(|root| root.scoped.as_ref())
            .and_then(|directory| directory.pair(first).ok())
            .map(|pair| {
                if matches!(preparation.target(), PreparationTarget::Scoped(address) if pair.card == address.card && pair.wire == address.wire) {
                    Ok((generation, preparation.anchor().initial.epochs))
                } else {
                    Err(Error::Conflict)
                }
            })
            .transpose()?;
        if !cutover.commit_local(op.receipt.clone(), &preparation.anchor().initial, op.wall)? {
            return Err(Error::Conflict);
        }
        Ok(Some(CheckedCommit {
            cutover,
            stage,
            old_scoped,
        }))
    }

    pub(in crate::vault::indexed_dialog) fn check_recovery_local_commit(
        &mut self,
        op: &CommitLocal,
    ) -> Result<()> {
        self.checked_recovery_local_commit(op).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_recovery_local_commit(
        &mut self,
        op: &CommitLocal,
    ) -> Result<()> {
        let Some(CheckedCommit {
            cutover,
            stage,
            old_scoped,
        }) = self.checked_recovery_local_commit(op)?
        else {
            return Ok(());
        };
        let authority = cutover.checked(&cutover.intent().prior)?;
        stage.check(&authority, &cutover)?;
        if let Some(previous) = self.read_live_direct_preparation(cutover.slot())?
            && let PreparationTarget::Legacy(address) = previous.proof.target()
        {
            self.seal_legacy_recovery_archive(cutover.slot(), address, cutover.intent().prior.generation)?;
        }
        self.install_recovery_successor(
            &stage.data.pair,
            &stage.data.next_keys,
            &stage.data.lanes,
            old_scoped,
            cutover.intent().next_epochs,
            op.wall,
        )?;
        // The active scoped lanes remain unavailable for ordinary application
        // mutations until both exact receipts are present.
        let root = self
            .root
            .contacts
            .as_mut()
            .and_then(|entry| entry.recovery.as_mut())
            .ok_or(Error::UnsupportedRuntimeProfile)?;
        let scoped = 1 << (contacts::MAX_RELATIONSHIPS + usize::from(cutover.slot()));
        if cutover.phase() == CutoverPhase::BothCommitted {
            root.staged &= !scoped;
        } else {
            root.staged |= scoped;
        }
        self.write_cutover(&cutover, op.wall)
    }

    pub(in crate::vault::indexed_dialog) fn check_recovery_peer_commit(
        &mut self,
        op: &PeerCommit,
    ) -> Result<Option<Cutover>> {
        if op.wall < self.account_profile()?.wall_high_water
            || !self.read_recovery_settings()?.allows(op.scope)
        {
            return Err(Error::PolicyRejected(
                "Direct recovery readback no longer current",
            ));
        }
        let mut cutover = self.cutover_exact_scope(op.scope)?;
        let mut changed = false;
        if let Some(proof) = &op.prepared {
            if proof.data.subject != op.receipt.data.subject
                || proof.data.subject.role == cutover.local_role()
            {
                return Err(Error::Conflict);
            }
            if self.read_direct_recovery_stage(&cutover)?.is_none() {
                return Err(Error::OwnerMismatch);
            }
            changed = cutover.record_prepared(proof.clone(), op.wall)?;
        }
        changed |= cutover.record_peer_commit(op.receipt.clone())?;
        Ok(changed.then_some(cutover))
    }

    pub(in crate::vault::indexed_dialog) fn apply_recovery_peer_commit(
        &mut self,
        op: &PeerCommit,
    ) -> Result<()> {
        if let Some(cutover) = self.check_recovery_peer_commit(op)? {
            if cutover.phase() == CutoverPhase::BothCommitted {
                let root = self
                    .root
                    .contacts
                    .as_mut()
                    .and_then(|entry| entry.recovery.as_mut())
                    .ok_or(Error::UnsupportedRuntimeProfile)?;
                root.staged &= !(1 << (contacts::MAX_RELATIONSHIPS + usize::from(cutover.slot())));
            }
            self.write_cutover(&cutover, op.wall)?;
        }
        Ok(())
    }
}

// These private helpers are used only by Readout, which cannot be
// constructed from a caller-supplied Stage or paired with another Cutover.
impl Stage {
    fn outcome_subject(
        &self,
        cutover: &Cutover,
        hello: &kilogram_protocol::recovery_direct_v1::ReadOutcomeHello,
    ) -> Result<kilogram_protocol::recovery_direct_v1::Subject> {
        let intent = cutover.checked(&cutover.intent().prior)?;
        intent
            .check_readout_hello(hello, cutover.local_role())
            .map_err(|_| invalid())?;
        Ok(intent.subject(cutover.local_role()))
    }

    fn sign_outcome_session(
        &self,
        cutover: &Cutover,
        expected: kilogram_protocol::recovery_direct_v1::Session,
        peer: kilogram_protocol::recovery_direct_v1::Subject,
    ) -> Result<Signed<kilogram_protocol::recovery_direct_v1::Session>> {
        use kilogram_protocol::recovery_direct_v1::Role;
        let local = cutover.local_role();
        let remote = if local == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        let intent = cutover.checked(&cutover.intent().prior)?;
        if expected.subject != intent.subject(local)
            || peer != intent.subject(remote)
            || !expected.action.carries_outcome()
        {
            return Err(Error::Conflict);
        }
        intent
            .session(&self.data.next_keys.signing(), expected)
            .map_err(|_| invalid())
    }

    fn accept_outcome_reply(
        &self,
        cutover: &Cutover,
        expected: &kilogram_protocol::recovery_direct_v1::Session,
        reply: &kilogram_protocol::recovery_direct_v1::ReadOutcomeReply,
    ) -> Result<()> {
        use kilogram_protocol::recovery_direct_v1::Role;
        let intent = cutover.checked(&cutover.intent().prior)?;
        let local = cutover.local_role();
        let remote = if local == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        if expected.subject != intent.subject(remote) {
            return Err(Error::Conflict);
        }
        // A peer may present its exact prepared proof with the committed
        // receipt if that proof was lost on the previous connection.
        // The signed session is verified as part of check_readout_reply.
        let retained = [Role::Coordinator, Role::Partner].map(|role| {
            cutover.prepared(role).or_else(|| {
                (role == remote)
                    .then_some(reply.prepared.as_ref())
                    .flatten()
            })
        });
        let prepared = match retained {
            [Some(a), Some(b)] => Some([a, b]),
            _ => None,
        };
        intent
            .check_readout_reply(reply, expected, prepared)
            .map_err(|_| invalid())?;
        if let (Some(prior), Some(actual)) = (cutover.prepared(remote), &reply.prepared)
            && prior != actual
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn read_outcome(
        &self,
        cutover: &Cutover,
        local: kilogram_protocol::recovery_direct_v1::Session,
        peer_proof: &Signed<kilogram_protocol::recovery_direct_v1::Session>,
    ) -> Result<kilogram_protocol::recovery_direct_v1::ReadOutcomeReply> {
        use kilogram_protocol::recovery_direct_v1::{ReadOutcomeReply, Role};
        let intent = cutover.checked(&cutover.intent().prior)?;
        let role = cutover.local_role();
        let remote = if role == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        let peer_subject = intent.subject(remote);
        let peer_session = kilogram_protocol::recovery_direct_v1::Session {
            subject: peer_subject,
            ..local.clone()
        };
        intent
            .verify_session(peer_proof, &peer_session)
            .map_err(|_| invalid())?;
        let signed = self.sign_outcome_session(cutover, local, peer_subject)?;
        if let Some(refused) = cutover.abort_proof(role) && !cutover.has_explicit_refusal_continuation() {
            return Ok(ReadOutcomeReply { session: signed, receipt: None, prepared: None, consent: None, refused: Some(refused.clone()) });
        }
        Ok(ReadOutcomeReply {
            refused: None,
            receipt: cutover
                .local_receipt(signed.data.subject.request, signed.data.subject.intent)?
                .cloned(),
            prepared: cutover.prepared(role).cloned(),
            consent: cutover.consent_for(role).cloned(),
            session: signed,
        })
    }

    pub fn sign_continued_consent(&self, cutover: &Cutover, decision: u64, wall: u64)
        -> Result<Signed<kilogram_protocol::recovery_direct_v1::Consent>>
    {
        let checked = cutover.checked(&cutover.intent().prior)?;
        self.check(&checked, cutover)?;
        if cutover.next_local_consent(wall)? != Some(decision) { return Err(Error::Conflict); }
        checked.consent(&self.data.next_keys.signing(), cutover.local_role(), decision, wall).map_err(|_| invalid())
    }
}

// Add inside recovery/stage.rs. Readback keeps its separate expiry semantics
// while still checking the current context's authority and local block.
impl RuntimeRepository {
    pub fn check_direct_recovery_readback(&self, scope: Scope, wall: u64) -> Result<()> {
        self.read_groups(|work| work.check_direct_recovery_readback(scope, wall))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn check_direct_recovery_readback(&mut self, scope: Scope, wall: u64) -> Result<()> {
        let value = self.cutover_exact_scope(scope)?;
        let outcome = self.read_outcome_storage(&value)?.ok_or(Error::OwnerMismatch)?;
        self.readback_authority(scope, &value, &outcome, wall).map(|_| ())
    }

    fn readback_authority(
        &mut self,
        scope: Scope,
        value: &Cutover,
        outcome: &OutcomeStorage,
        wall: u64,
    ) -> Result<u64> {
        let settings = self.read_recovery_settings()?;
        if !settings.allows(scope)
            || wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected(
                "Direct recovery readback no longer current",
            ));
        }
        let prior = &value.intent().prior;
        match value.phase() {
            CutoverPhase::Prepared | CutoverPhase::Aborting | CutoverPhase::Aborted => {
                let ready = self
                    .exact_direct_preparation(value.slot(), prior.pair, prior.generation)?
                    .ok_or(Error::OwnerMismatch)?;
                value.checked(&ready.anchor().initial)?;
            }
            CutoverPhase::LocalCommitted | CutoverPhase::BothCommitted => {
                let stage = outcome.stage().ok_or(Error::OwnerMismatch)?;
                let first = scoped_contacts::ScopedSlot::from_ordinal(value.slot() * 2)
                    .ok_or(Error::OwnerMismatch)?;
                let extension = self
                    .root
                    .contacts
                    .as_ref()
                    .and_then(|row| row.scoped.as_ref())
                    .ok_or(Error::OwnerMismatch)?;
                let pair = extension.pair(first)?;
                if pair.card != stage.data.pair.card
                    || pair.wire != prior.lanes
                    || pair.scope != prior.scope
                {
                    return Err(Error::Conflict);
                }
                for lane in [first.tag(), first.tag() + 1] {
                    if self.rt_head(lane)?.blocked.is_some()
                        || self.scoped_authority_changed(lane)?
                    {
                        return Err(Error::PolicyRejected("Direct recovery authority changed"));
                    }
                }
            }
            _ => return Err(Error::Conflict),
        }
        Ok(settings.generation)
    }
}

// Add to recovery/stage.rs. Binding only reads the exact installed epoch.
use kilogram_protocol::recovery_direct_v1::{Aborted, Action, BindLocator, ReadOutcomeHello, ReadOutcomeReply, Role, Session, Subject};

impl Stage {
    pub fn initial_offer_matches(&self, lane: u8, offer: &[u8]) -> Result<bool> {
        Ok(self
            .data
            .lanes
            .get(usize::from(lane))
            .ok_or(Error::OwnerMismatch)?
            .selection
            .offer
            == offer)
    }

    fn bind_intent(&self, cutover: &Cutover, session: &Session) -> Result<CheckedIntent> {
        if cutover.phase() != CutoverPhase::BothCommitted
            || session.action != Action::BindOrdinaryRoute
        {
            return Err(Error::Conflict);
        }
        let intent = cutover.checked(&cutover.intent().prior)?;
        self.check(&intent, cutover)?;
        if session.subject != intent.subject(session.subject.role) {
            return Err(Error::Conflict);
        }
        Ok(intent)
    }

    pub fn sign_bind(
        &self,
        cutover: &Cutover,
        local: Session,
        peer: Subject,
    ) -> Result<Signed<Session>> {
        let intent = self.bind_intent(cutover, &local)?;
        let remote_role = if cutover.local_role() == Role::Coordinator {
            Role::Partner
        } else {
            Role::Coordinator
        };
        if local.subject.role != cutover.local_role() || peer != intent.subject(remote_role) {
            return Err(Error::Conflict);
        }
        intent
            .session(&self.data.next_keys.signing(), local)
            .map_err(|_| invalid())
    }

    pub fn verify_bind_peer(
        &self,
        cutover: &Cutover,
        peer: &Session,
        signed: &Signed<Session>,
    ) -> Result<()> {
        let intent = self.bind_intent(cutover, peer)?;
        if peer.subject.role == cutover.local_role() {
            return Err(Error::Conflict);
        }
        intent.verify_session(signed, peer).map_err(|_| invalid())
    }

    pub fn verify_bind_locators(
        &self,
        cutover: &Cutover,
        peer: &Session,
        locators: &[BindLocator; 2],
    ) -> Result<()> {
        let intent = self.bind_intent(cutover, peer)?;
        if peer.subject.role == cutover.local_role() {
            return Err(Error::Conflict);
        }
        for (index, locator) in locators.iter().enumerate() {
            intent
                .check_bind_locator(locator, peer.subject.role, index as u8)
                .map_err(|_| invalid())?;
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TerminalRefusal {
    session_key: Id,
    publisher: Id,
    directions: [ReadKey; 2],
    local: Signed<Aborted>,
    peer: Option<Signed<Aborted>>,
    cancelled_checkpoint: Option<Id>,
}

impl Drop for TerminalRefusal {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.session_key.zeroize();
        self.publisher.zeroize();
    }
}

impl TerminalRefusal {
    fn from_exact_stage(stage: &Stage, cutover: &Cutover) -> Result<Self> {
        let intent = cutover.checked(&cutover.intent().prior)?;
        stage.check(&intent, cutover)?;
        let role = cutover.local_role();
        let remote = if role == Role::Coordinator { Role::Partner } else { Role::Coordinator };
        let row = Self {
            session_key: stage.data.next_keys.signing().secret_bytes(),
            publisher: *stage.publisher(),
            directions: stage.routes(),
            local: cutover.abort_proof(role).ok_or(Error::Conflict)?.clone(),
            peer: Some(cutover.abort_proof(remote).ok_or(Error::Conflict)?.clone()),
            cancelled_checkpoint: None,
        };
        row.check(cutover)?;
        Ok(row)
    }

    fn check(&self, cutover: &Cutover) -> Result<()> {
        let local = cutover.local_role();
        let valid_phase = match (self.cancelled_checkpoint, self.peer.as_ref()) {
            (None, Some(_)) => cutover.phase() == CutoverPhase::Aborted && cutover.prepared(local).is_some(),
            (Some(stamp), peer) => stamp != [0; 32] && cutover.prepared(local).is_none()
                && cutover.peer_receipt().is_none()
                && cutover.phase() == if peer.is_some() { CutoverPhase::Aborted } else { CutoverPhase::Aborting },
            (None, None) => false,
        };
        if !valid_phase || self.session_key == [0; 32]
            || self.publisher == [0; 32] || self.directions[0].shares_material(&self.directions[1])
        {
            return Err(Error::Conflict);
        }
        let intent = cutover.checked(&cutover.intent().prior)?;
        let role = cutover.local_role();
        let remote = if role == Role::Coordinator { Role::Partner } else { Role::Coordinator };
        intent.verify_signer(role, &DeviceIdentity::from_secret_bytes(self.session_key)).map_err(|_| invalid())?;
        intent.verify_abort(&self.local, role).map_err(|_| invalid())?;
        if let Some(peer) = &self.peer { intent.verify_abort(peer, remote).map_err(|_| invalid())?; }
        if cutover.abort_proof(role) != Some(&self.local) || cutover.abort_proof(remote) != self.peer.as_ref() {
            return Err(Error::Conflict);
        }
        for (index, direction) in self.directions.iter().enumerate() {
            if direction.commitment().ok() != Some(cutover.intent().next_routes[index]) {
                return Err(Error::Conflict);
            }
        }
        if self.directions[role.index()].record_key() != DeviceIdentity::from_secret_bytes(self.publisher).device_id().as_bytes() {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn routes(&self) -> [ReadKey; 2] { self.directions.clone() }

    pub(super) fn publisher(&self) -> Zeroizing<Id> { Zeroizing::new(self.publisher) }
}

pub enum OutcomeStorage {
    Staged(Stage),
    Terminal(TerminalRefusal),
}

/// One synchronous read of the selected decision, its authenticated
/// workspace (or refusal), and the current policy. Never kept across I/O.
pub struct Readout {
    cutover: Cutover,
    storage: OutcomeStorage,
    scope: Scope,
    generation: u64,
}

impl RuntimeRepository {
    pub fn direct_recovery_readout(
        &self,
        slot: u8,
        pair: Option<Id>,
        wall: u64,
    ) -> Result<Option<Readout>> {
        self.read_groups(|work| {
            let Some(cutover) = work.read_cutover(slot)? else {
                return Ok(None);
            };
            let prior = &cutover.intent().prior;
            if pair.is_some_and(|expected| expected != prior.pair) {
                return Ok(None);
            }
            let scope = Scope::Direct {
                slot,
                pair: prior.pair,
                generation: prior.generation,
            };
            let storage = work
                .read_outcome_storage(&cutover)?
                .ok_or(Error::OwnerMismatch)?;
            let generation = work.readback_authority(scope, &cutover, &storage, wall)?;
            Ok(Some(Readout {
                cutover,
                storage,
                scope,
                generation,
            }))
        })
    }
}

impl Readout {
    pub fn cutover(&self) -> &Cutover {
        &self.cutover
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn has_stage(&self) -> bool {
        self.storage.stage().is_some()
    }

    pub fn outcome_subject(&self, hello: &ReadOutcomeHello) -> Result<Subject> {
        let cutover = &self.cutover;
        match &self.storage {
            OutcomeStorage::Staged(stage) => stage.outcome_subject(cutover, hello),
            OutcomeStorage::Terminal(saved) => {
                saved.check(cutover)?;
                let intent = cutover.checked(&cutover.intent().prior)?;
                intent
                    .check_readout_hello(hello, cutover.local_role())
                    .map_err(|_| invalid())?;
                Ok(saved.local.data.subject)
            }
        }
    }

    pub fn sign_outcome_session(&self, session: Session, peer: Subject) -> Result<Signed<Session>> {
        let cutover = &self.cutover;
        match &self.storage {
            OutcomeStorage::Staged(stage) => stage.sign_outcome_session(cutover, session, peer),
            OutcomeStorage::Terminal(saved) => {
                saved.check(cutover)?;
                let intent = cutover.checked(&cutover.intent().prior)?;
                let role = if cutover.local_role() == Role::Coordinator {
                    Role::Partner
                } else {
                    Role::Coordinator
                };
                if session.subject != saved.local.data.subject
                    || peer != intent.subject(role)
                    || !session.action.carries_outcome()
                {
                    return Err(Error::Conflict);
                }
                intent
                    .session(
                        &DeviceIdentity::from_secret_bytes(saved.session_key),
                        session,
                    )
                    .map_err(|_| invalid())
            }
        }
    }

    pub fn read_outcome(
        &self,
        local: Session,
        remote: &Signed<Session>,
    ) -> Result<ReadOutcomeReply> {
        let cutover = &self.cutover;
        match &self.storage {
            OutcomeStorage::Staged(stage) => stage.read_outcome(cutover, local, remote),
            OutcomeStorage::Terminal(saved) => {
                let intent = cutover.checked(&cutover.intent().prior)?;
                let role = if cutover.local_role() == Role::Coordinator {
                    Role::Partner
                } else {
                    Role::Coordinator
                };
                let peer = intent.subject(role);
                intent
                    .verify_session(
                        remote,
                        &Session {
                            subject: peer,
                            ..local.clone()
                        },
                    )
                    .map_err(|_| invalid())?;
                let session = self.sign_outcome_session(local, peer)?;
                Ok(ReadOutcomeReply {
                    session,
                    receipt: None,
                    prepared: None,
                    consent: None,
                    refused: Some(saved.local.clone()),
                })
            }
        }
    }

    pub fn accept_outcome_reply(&self, expected: &Session, reply: &ReadOutcomeReply) -> Result<()> {
        let cutover = &self.cutover;
        match &self.storage {
            OutcomeStorage::Staged(stage) => stage.accept_outcome_reply(cutover, expected, reply),
            OutcomeStorage::Terminal(saved) => {
                saved.check(cutover)?;
                let intent = cutover.checked(&cutover.intent().prior)?;
                let role = if cutover.local_role() == Role::Coordinator {
                    Role::Partner
                } else {
                    Role::Coordinator
                };
                if expected.subject != intent.subject(role)
                    || saved
                        .peer
                        .as_ref()
                        .is_some_and(|known| reply.refused.as_ref() != Some(known))
                {
                    return Err(Error::Conflict);
                }
                // Before local Prepared, a genuinely committed proof cannot
                // exist for this intent. An observed Prepared only informs
                // the other side that it can read our retained refusal.
                intent
                    .check_readout_reply(reply, expected, None)
                    .map_err(|_| invalid())
            }
        }
    }
}

impl OutcomeStorage {
    pub fn stage(&self) -> Option<&Stage> {
        match self { Self::Staged(stage) => Some(stage), Self::Terminal(_) => None }
    }
}

const REFUSAL_CAP: usize = 8192;

fn terminal_refusal_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS { return Err(Error::OwnerMismatch); }
    Key::hash(contacts::MAX_CONTEXTS as u8, Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery terminal refusal/v1", &[slot]))
}

#[derive(Clone, Copy, Serialize)]
pub enum RefusalSource { LocalChoice, VerifiedPeer }

#[derive(Clone, Serialize)]
pub struct SaveDirectRecoveryRefusal {
    pub scope: Scope,
    pub settings_generation: u64,
    pub signed: Signed<Aborted>,
    pub source: RefusalSource,
    pub wall: u64,
}

struct RefusalUpdate {
    selected: Cutover,
    terminal: Option<Zeroizing<Vec<u8>>>,
    release_stage: bool,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_terminal_refusal(&mut self, selected: &Cutover) -> Result<Option<TerminalRefusal>> {
        let Some(raw) = self.get(terminal_refusal_key(selected.slot())?)?.map(Zeroizing::new) else {
            return Ok(None);
        };
        let value: TerminalRefusal = runtime2::unpack(&raw, REFUSAL_CAP)?;
        value.check(selected)?;
        Ok(Some(value))
    }

    fn checked_refusal(&mut self, work: &SaveDirectRecoveryRefusal) -> Result<Option<RefusalUpdate>> {
        let settings = self.read_recovery_settings()?;
        let allowed = match work.source {
            RefusalSource::LocalChoice => settings.permitted(work.scope),
            RefusalSource::VerifiedPeer => settings.allows(work.scope),
        };
        if settings.generation != work.settings_generation || !allowed
            || work.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("Direct recovery refusal no longer current"));
        }
        let mut selected = self.cutover_exact_scope(work.scope)?;
        let local = selected.local_role();
        let remote = if local == Role::Coordinator { Role::Partner } else { Role::Coordinator };
        let expected = match work.source { RefusalSource::LocalChoice => local, RefusalSource::VerifiedPeer => remote };
        if work.signed.data.subject.role != expected {
            return Err(Error::OwnerMismatch);
        }
        let phase = selected.phase();
        if phase == CutoverPhase::Aborted {
            self.read_terminal_refusal(&selected)?.ok_or(Error::Integrity("missing completed Direct refusal"))?;
            return if selected.abort_proof(expected) == Some(&work.signed) { Ok(None) } else { Err(Error::Conflict) };
        }
        if !matches!(phase, CutoverPhase::Prepared | CutoverPhase::Aborting) {
            return Err(Error::PolicyRejected("Direct recovery already committed or not staged"));
        }
        let _ = self.exact_direct_preparation(selected.slot(), selected.intent().prior.pair,
            selected.intent().prior.generation)?.ok_or(Error::OwnerMismatch)?;
        if let Some(mut compact) = self.read_terminal_refusal(&selected)? {
            if matches!(work.source, RefusalSource::LocalChoice) {
                return if selected.abort_proof(expected) == Some(&work.signed) { Ok(None) } else { Err(Error::Conflict) };
            }
            if !selected.record_abort(work.signed.clone())? { return Ok(None); }
            compact.peer = Some(work.signed.clone());
            compact.check(&selected)?;
            let terminal = Some(Zeroizing::new(runtime2::packed(&compact, REFUSAL_CAP)?));
            return Ok(Some(RefusalUpdate { selected, terminal, release_stage: false }));
        }
        let stage = self.read_direct_recovery_stage(&selected)?.ok_or(Error::OwnerMismatch)?;
        if !selected.record_abort(work.signed.clone())? { return Ok(None); }
        let terminal = if selected.phase() == CutoverPhase::Aborted {
            if self.read_native_checkpoint(selected.slot())?.is_some()
                || self.read_provisional_route(selected.slot())?.is_some()
            {
                return Err(Error::Integrity("unretired Direct recovery rehearsal"));
            }
            let value = TerminalRefusal::from_exact_stage(&stage, &selected)?;
            Some(Zeroizing::new(runtime2::packed(&value, REFUSAL_CAP)?))
        } else {
            None
        };
        let release_stage = terminal.is_some();
        Ok(Some(RefusalUpdate { selected, terminal, release_stage }))
    }

    pub(in crate::vault::indexed_dialog) fn check_direct_recovery_refusal(&mut self, work: &SaveDirectRecoveryRefusal) -> Result<()> {
        self.checked_refusal(work).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_direct_recovery_refusal(&mut self, work: &SaveDirectRecoveryRefusal) -> Result<()> {
        let Some(RefusalUpdate { selected, terminal, release_stage }) = self.checked_refusal(work)? else { return Ok(()); };
        self.write_cutover(&selected, work.wall)?;
        if let Some(raw) = terminal {
            let slot = selected.slot();
            // Atomically exchange the existing provider allocation for the
            // smaller result. A refused write returns the whole old Work.
            if release_stage { self.remove(key(slot)?)?; }
            self.put(terminal_refusal_key(slot)?, &raw, (REFUSAL_CAP - raw.len()) as u64, true)?;
            // The matching ordinary predecessor remains fenced until a new
            // authorized decision. No prior recovery publication is restored.
        }
        Ok(())
    }
}


impl RuntimeRepository {
    pub fn direct_recovery_outcome(&self, slot: u8) -> Result<Option<OutcomeStorage>> {
        self.read_groups(|work| {
            let Some(selected) = work.read_cutover(slot)? else { return Ok(None); };
            work.read_outcome_storage(&selected)
        })
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_outcome_storage(&mut self, selected: &Cutover) -> Result<Option<OutcomeStorage>> {
        if matches!(selected.phase(), CutoverPhase::Aborting | CutoverPhase::Aborted)
            && let Some(terminal) = self.read_terminal_refusal(selected)?
        {
            return Ok(Some(OutcomeStorage::Terminal(terminal)));
        }
        if selected.phase() == CutoverPhase::Aborted { return Err(Error::Integrity("missing completed Direct refusal")); }
        self.read_direct_recovery_stage(selected).map(|stage| stage.map(OutcomeStorage::Staged))
    }
}

impl Stage {
    pub fn sign_refusal(&self, cutover: &Cutover) -> Result<Signed<Aborted>> {
        if !matches!(cutover.phase(), CutoverPhase::Prepared | CutoverPhase::Aborting) {
            return Err(Error::Conflict);
        }
        let intent = cutover.checked(&cutover.intent().prior)?;
        self.check(&intent, cutover)?;
        intent.aborted(&self.data.next_keys.signing(), cutover.local_role()).map_err(|_| invalid())
    }
}

#[derive(Clone, Serialize)]
pub struct ResumeRefusedConsent {
    pub expected_settings: u64,
    pub consent: ConsentUpdate,
    pub refusal: Id,
    pub peer_commit: Id,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn checked_resume_refused_consent(&mut self, work: &ResumeRefusedConsent) -> Result<Option<Cutover>> {
        let consent = &work.consent;
        if self.read_recovery_settings()?.generation != work.expected_settings {
            return Err(Error::PolicyRejected("Direct continuation permission changed"));
        }
        self.check_direct_recovery_readback(consent.scope, consent.wall)?;
        let mut selected = self.cutover_exact_scope(consent.scope)?;
        if selected.slot() != consent.slot || self.read_direct_recovery_stage(&selected)?.is_none() {
            return Err(Error::OwnerMismatch);
        }
        let accepted = selected.acknowledge_committed_peer(consent.signed.clone(), consent.wall,
            work.refusal, work.peer_commit)?;
        Ok(accepted.then_some(selected))
    }

    pub(in crate::vault::indexed_dialog) fn check_resume_refused_consent(&mut self, work: &ResumeRefusedConsent) -> Result<()> {
        self.checked_resume_refused_consent(work).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_resume_refused_consent(&mut self, work: &ResumeRefusedConsent) -> Result<()> {
        if let Some(selected) = self.checked_resume_refused_consent(work)? {
            self.write_cutover(&selected, work.consent.wall)?;
        }
        Ok(())
    }
}

impl Stage {
    pub fn sign_refused_continuation(&self, cutover: &Cutover, decision: u64, wall: u64)
        -> Result<Signed<kilogram_protocol::recovery_direct_v1::Consent>>
    {
        let intent = cutover.checked(&cutover.intent().prior)?;
        self.check(&intent, cutover)?;
        if cutover.next_refusal_continuation(wall)?.map(|(_, _, floor)| floor) != Some(decision) {
            return Err(Error::Conflict);
        }
        intent.consent(&self.data.next_keys.signing(), cutover.local_role(), decision, wall)
            .map_err(|_| invalid())
    }
}
