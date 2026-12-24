//! Local permission state. There is no network work in this record and none
//! of its flags furnishes a contact or room credential.
use super::*;
use crate::{
    PreparationTarget, PreparedDirect, RecoveryCardState, RecoveryContact, ScopedRecoveryDescriptor,
};
use serde::{Deserialize, Serialize};

mod archive;
mod history_boundary;
mod cutover;
mod preparation_permission;
mod preparation_progress;
mod preparation_store;
mod proposal;
mod proposal_source;
mod review;
mod native_checkpoint;
pub(in crate::vault::indexed_dialog) use native_checkpoint::OPERATION_LIMIT as NATIVE_CHECKPOINT_LIMIT;
pub use native_checkpoint::{ObservedProvisionalRefusal, SaveObservedProvisionalRefusal, NativeCheckpoint, NativeFinalReadout, SaveNativeCheckpoint};
pub use review::ReviewBasis;
pub use review::{EditReview, ReviewEdit, StoredReview, VotedDirection};
mod peer_proposal;
mod routes;
mod reprepare;
pub use preparation_permission::{EditPreparationPermission, PreparationPermission};
pub use preparation_progress::PreparationProgress;
pub use preparation_store::SaveProgress as SavePreparationProgress;
pub use proposal::{LocalProposal, StoreLocalProposal};
pub use proposal_source::ProposalSource;
pub use peer_proposal::{PeerCandidate, StorePeerCandidate};
mod stage;
mod watermark;
pub use cutover::{Cutover, Phase as CutoverPhase, Selection};
pub use routes::ActiveDirectRoute;
pub(super) use stage::{PROMOTE_OPERATION_LIMIT, STAGE_OPERATION_LIMIT};
pub use stage::{CancelProvisionalDirectFinal, NativePeerEvidence, OutcomeStorage, PromoteNative, Readout, RefusalSource, ResumeRefusedConsent, SaveDirectRecoveryRefusal};
pub use stage::{CommitLocal, PeerCommit, PeerPrepared, Save as SaveStage, Stage};
pub use watermark::{Reserve as RouteReserve, Watermark as RouteWatermark};

const PREFS_BYTES: usize = 2048;
const MAX_GRANTS: usize = 16;
const MAX_ROUTE_RESERVE: usize = 16;
pub(super) const METADATA_BYTES: u64 = 2 * 1024 * 1024;
const READY_DIRECT_BYTES: usize = 14 * 1024;
const SELECTED_DIRECT_BYTES: usize = 24 * 1024;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Scope {
    Direct { slot: u8, pair: Id, generation: u64 },
    Room { room: Id, leaf: Id, revision: u64 },
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub generation: u64,
    pub enabled: bool,
    grants: kilogram_protocol::groups_v1::Limited<Scope, MAX_GRANTS>,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
pub enum Edit {
    Network(bool),
    Scope { scope: Scope, allowed: bool },
}

#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct Update {
    pub expected: u64,
    pub edit: Edit,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadyDirect {
    pub proof: PreparedDirect,
    pub descriptor: ScopedRecoveryDescriptor,
}

#[derive(Clone, Serialize)]
pub struct ConsentUpdate {
    pub slot: u8,
    pub scope: Scope,
    pub signed:
        kilogram_protocol::groups_v1::Signed<kilogram_protocol::recovery_direct_v1::Consent>,
    pub wall: u64,
}

impl Settings {
    fn new() -> Self {
        Self {
            generation: 1,
            enabled: false,
            grants: Default::default(),
        }
    }

    pub fn allows(&self, scope: Scope) -> bool {
        self.enabled && self.permitted(scope)
    }

    pub fn permitted(&self, scope: Scope) -> bool {
        self.grants.binary_search(&scope).is_ok()
    }

    pub fn room_grants(&self) -> impl Iterator<Item = Scope> + '_ {
        self.grants.iter().copied().filter(|scope| matches!(scope, Scope::Room { .. }))
    }

    pub fn allows_network(&self) -> bool {
        self.enabled && !self.grants.is_empty()
    }

    fn validate(&self) -> Result<()> {
        if self.generation == 0
            || self.grants.windows(2).any(|pair| pair[0] >= pair[1])
            || self.grants.iter().any(|scope| !scope.valid())
        {
            return Err(Error::Integrity("recovery settings"));
        }
        Ok(())
    }

    fn edited(mut self, edit: &Update) -> Result<Option<Self>> {
        if edit.expected != self.generation {
            return Err(Error::StaleGeneration);
        }
        match edit.edit {
            Edit::Network(enabled) if self.enabled == enabled => return Ok(None),
            Edit::Network(enabled) => self.enabled = enabled,
            Edit::Scope { scope, allowed } => {
                if !scope.valid() {
                    return Err(Error::OwnerMismatch);
                }
                match (self.grants.binary_search(&scope), allowed) {
                    (Ok(_), true) | (Err(_), false) => return Ok(None),
                    (Ok(_), false) => self.grants.retain(|entry| *entry != scope),
                    (Err(index), true) => self.grants.insert(index, scope).map_err(|_| Error::Quota)?,
                }
            }
        }
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(Error::Bound("settings generation"))?;
        Ok(Some(self))
    }
}

impl Scope {
    fn valid(self) -> bool {
        match self {
            Self::Direct { slot, pair, .. } => {
                usize::from(slot) < contacts::MAX_RELATIONSHIPS && pair != [0; 32]
            }
            Self::Room {
                room,
                leaf,
                revision,
            } => room != [0; 32] && leaf != [0; 32] && revision > 0,
        }
    }
}

fn settings_key() -> Result<Key> {
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery settings/v1", &[]),
    )
}

fn prepared_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery direct preparation/v1", &[slot]),
    )
}

fn selection_key(slot: u8) -> Result<Key> {
    if usize::from(slot) >= contacts::MAX_RELATIONSHIPS {
        return Err(Error::OwnerMismatch);
    }
    Key::hash(
        contacts::MAX_CONTEXTS as u8,
        Namespace::Recovery,
        blake3::derive_key("kilogram indexed recovery direct selection/v1", &[slot]),
    )
}

impl RuntimeRepository {
    pub fn recovery_continuity_ready(&self) -> bool {
        !self.store.poisoned && self.store.root.layout == RootLayout::RuntimeRecovery20
    }

    pub fn recovery_wall_floor(&self) -> Result<u64> {
        self.read_groups(|work| Ok(work.account_profile()?.wall_high_water))
    }

    pub fn recovery_settings(&self) -> Result<Settings> {
        if self.requires_reopen() {
            return Err(Error::ReopenRequired);
        }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(Settings::new());
        }
        self.read_groups(|work| work.read_recovery_settings())
    }

    pub fn recovery_continuity_layout(&self) -> Result<groups::Layout> {
        let mut layout = self.notifications_layout()?;
        layout.upgrade = self
            .store
            .root
            .contacts
            .as_ref()
            .and_then(|contacts| contacts.recovery.as_ref())
            .map(|recovery| recovery.upgrade.clone());
        Ok(layout)
    }

    pub fn exportable_direct_preparations(&self) -> Result<Vec<ReadyDirect>> {
        self.read_groups(|work| {
            let mut rows = Vec::new();
            for slot in 0..contacts::MAX_RELATIONSHIPS as u8 {
                if let Some(row) = work.read_live_direct_preparation(slot)? {
                    // Export only a current preparation whose peer has
                    // confirmed the same complete, durable state.
                    match work.check_direct_predecessor(&row) {
                        Ok(()) => {
                            let Some(progress) = work.read_progress(slot)? else {
                                continue;
                            };
                            if !progress.peer_completed() {
                                continue;
                            }
                            progress.check_complete(&row)?;
                            rows.push(row);
                        }
                        Err(Error::OwnerMismatch | Error::PolicyRejected(_) | Error::Conflict) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(rows)
        })
    }

    pub fn direct_recovery_cutover(&self, slot: u8) -> Result<Option<Cutover>> {
        self.read_groups(|work| work.read_cutover(slot))
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn read_recovery_settings(&mut self) -> Result<Settings> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(Settings::new());
        }
        let value: Settings = self.get(settings_key()?)?.map_or_else(
            || Ok(Settings::new()),
            |raw| runtime2::unpack(&raw, PREFS_BYTES),
        )?;
        value.validate()?;
        Ok(value)
    }

    pub(super) fn check_recovery_settings(&mut self, update: &Update) -> Result<()> {
        self.changed_recovery_settings(update).map(|_| ())
    }

    fn changed_recovery_settings(&mut self, update: &Update) -> Result<Option<Settings>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Err(Error::UnsupportedRuntimeProfile);
        }
        let next = self.read_recovery_settings()?.edited(update)?;
        if let Edit::Scope {
            scope,
            allowed: true,
        } = update.edit
        {
            // A user grant binds a complete, current preparation, never a
            // raw address or a card merely observed in the recovery pack.
            self.check_recovery_prepared_scope(scope)?;
            if let Some(ref next) = next {
                let mut allocated = 0;
                for grant in next.grants.iter().copied() {
                    allocated += match grant {
                        Scope::Direct { .. } => 4,
                        Scope::Room { .. } => self.room_recovery_route_reserve(grant)?,
                    };
                }
                if allocated > MAX_ROUTE_RESERVE {
                    return Err(Error::Quota);
                }
            }
        }
        Ok(next)
    }

    fn check_recovery_prepared_scope(&mut self, scope: Scope) -> Result<()> {
        if let Scope::Direct {
            slot,
            pair,
            generation,
        } = scope
        {
            if self
                .exact_direct_preparation(slot, pair, generation)?
                .is_some()
            {
                return Ok(());
            }
        }
        let wall = self.account_profile()?.wall_high_water;
        if let Scope::Room {
            room,
            leaf,
            revision,
        } = scope
            && (self.has_exact_room_recovery_permission(room, leaf, revision)?
                || !self.room_routes_for(scope, wall)?.is_empty())
        {
            return Ok(());
        }
        Err(Error::PolicyRejected(
            "exact recovery preparation is not available",
        ))
    }

    fn exact_direct_preparation(
        &mut self,
        slot: u8,
        pair: Id,
        generation: u64,
    ) -> Result<Option<PreparedDirect>> {
        if generation < self.direct_recovery_generation_floor(slot)? {
            return Ok(None);
        }
        let exact = |entry: &PreparedDirect| {
            entry.slot() == slot
                && entry.anchor().initial.pair == pair
                && entry.anchor().initial.generation == generation
        };
        if let Some(row) = self.read_live_direct_preparation(slot)? {
            if !exact(&row.proof) {
                return Err(Error::Conflict);
            }
            self.check_direct_predecessor(&row)?;
            return Ok(Some(row.proof));
        }
        let retained = self.recovered_metadata()?;
        Ok(retained
            .as_ref()
            .and_then(crate::ScopedRecoveryCompanion::catalogue)
            .and_then(|catalogue| {
                catalogue
                    .prepared_direct()
                    .iter()
                    .find(|entry| exact(entry))
            })
            .cloned())
    }

    fn read_cutover(&mut self, slot: u8) -> Result<Option<Cutover>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        let result: Option<Cutover> = self
            .get(selection_key(slot)?)?
            .map(|raw| runtime2::unpack(&raw, SELECTED_DIRECT_BYTES))
            .transpose()?;
        if let Some(value) = &result {
            if value.slot() != slot {
                return Err(Error::Integrity("recovery choice slot"));
            }
            value.verify()?;
        }
        Ok(result)
    }

    pub(super) fn select_recovery_cutover(
        &mut self,
        selection: &Selection,
    ) -> Result<Option<Cutover>> {
        let prior = &selection.intent.prior;
        let slot = selection.slot;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || selection.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("recovery selection clock or layout"));
        }
        let scope = Scope::Direct {
            slot,
            pair: prior.pair,
            generation: prior.generation,
        };
        if !self.read_recovery_settings()?.permitted(scope) {
            return Err(Error::PolicyRejected(
                "recovery not permitted for this scope",
            ));
        }
        let prepared = self
            .exact_direct_preparation(slot, prior.pair, prior.generation)?
            .ok_or(Error::OwnerMismatch)?;
        if selection
            .intent
            .next_routes
            .iter()
            .any(|next| prepared.anchor().routes.contains(next))
        {
            return Err(Error::PolicyRejected(
                "Direct recovery requires new route directions",
            ));
        }
        let proposed = Cutover::select(prepared.role(), &prepared.anchor().initial, selection)?;
        if let Some(retained) = self.read_cutover(slot)? {
            if !retained.matches_selection(selection) {
                return Err(Error::Conflict);
            }
            return Ok(None);
        }
        Ok(Some(proposed))
    }

    pub(super) fn apply_select_recovery_cutover(&mut self, selection: &Selection) -> Result<()> {
        if let Some(cutover) = self.select_recovery_cutover(selection)? {
            self.write_cutover(&cutover, selection.wall)?;
        }
        Ok(())
    }

    pub(super) fn edit_recovery_consent(
        &mut self,
        edit: &ConsentUpdate,
    ) -> Result<Option<Cutover>> {
        if edit.wall < self.account_profile()?.wall_high_water
            || !self.read_recovery_settings()?.permitted(edit.scope)
        {
            return Err(Error::PolicyRejected("recovery consent not current"));
        }
        let mut cutover = self.read_cutover(edit.slot)?.ok_or(Error::OwnerMismatch)?;
        let prior = &cutover.intent().prior;
        if edit.scope
            != (Scope::Direct {
                slot: edit.slot,
                pair: prior.pair,
                generation: prior.generation,
            })
        {
            return Err(Error::Conflict);
        }
        cutover
            .refresh_consent(edit.signed.clone(), edit.wall)
            .map(|changed| changed.then_some(cutover))
    }

    pub(super) fn apply_recovery_consent(&mut self, edit: &ConsentUpdate) -> Result<()> {
        if let Some(cutover) = self.edit_recovery_consent(edit)? {
            self.write_cutover(&cutover, edit.wall)?;
        }
        Ok(())
    }

    fn write_cutover(&mut self, cutover: &Cutover, wall: u64) -> Result<()> {
        cutover.verify()?;
        let raw = Zeroizing::new(runtime2::packed(cutover, SELECTED_DIRECT_BYTES)?);
        self.put(
            selection_key(cutover.slot())?,
            &raw,
            (SELECTED_DIRECT_BYTES - raw.len()) as u64,
            true,
        )?;
        let mut profile = self.account_profile()?;
        if profile.wall_high_water < wall {
            profile.wall_high_water = wall;
            self.save_account(&profile)?;
        }
        Ok(())
    }

    fn read_live_direct_preparation(&mut self, slot: u8) -> Result<Option<ReadyDirect>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 {
            return Ok(None);
        }
        let value: Option<ReadyDirect> = self
            .get(prepared_key(slot)?)?
            .map(|raw| runtime2::unpack(&raw, READY_DIRECT_BYTES))
            .transpose()?;
        if let Some(row) = &value {
            if row.proof.slot() != slot {
                return Err(Error::Integrity("recovery preparation slot"));
            }
            row.proof.validate_descriptor(&row.descriptor)?;
        }
        Ok(value)
    }

    fn check_direct_predecessor(&mut self, ready: &ReadyDirect) -> Result<()> {
        let anchor = &ready.proof.anchor().initial;
        let slot = ready.proof.slot();
        let contact = match ready.proof.target() {
            PreparationTarget::Scoped(address) => {
                let first = scoped_contacts::ScopedSlot::from_ordinal(
                    slot.checked_mul(2).ok_or(Error::OwnerMismatch)?,
                )
                .ok_or(Error::OwnerMismatch)?
                .tag();
                let target = contacts::ContextRef {
                    relationship: address.card,
                    context: address.wire[0],
                };
                if self.root.context_id(first)? != address.wire[0] {
                    return Err(Error::OwnerMismatch);
                }
                let basis = self.scoped_advance_basis(target)?;
                if basis.scope != anchor.scope
                    || basis.wire != anchor.lanes
                    || basis.epochs != anchor.epochs
                    || basis.known != anchor.floors
                    || usize::from(basis.local_role) != ready.proof.role().index()
                {
                    return Err(Error::Conflict);
                }
                RecoveryContact {
                    slot,
                    label: String::new(),
                    state: RecoveryCardState::Active,
                    legacy: None,
                    scoped: Some(address),
                    pending_scoped_card: None,
                }
            }
            PreparationTarget::Legacy(address) => {
                let profile = self.account_profile()?;
                let relationship = profile
                    .directory
                    .relationships
                    .get(usize::from(slot))
                    .ok_or(Error::OwnerMismatch)?;
                if relationship.id != address.card
                    || relationship.contexts != address.wire
                    || !relationship.active
                    || relationship.retired
                    || relationship.renewing
                    || !relationship.irreversible
                {
                    return Err(Error::PolicyRejected(
                        "legacy recovery preparation is not current",
                    ));
                }
                for lane in 0..2 {
                    let context = slot * 2 + lane;
                    let head = self.rt_head(context)?;
                    if head.context != address.wire[usize::from(lane)]
                        || !head.active
                        || head.blocked.is_some()
                    {
                        return Err(Error::PolicyRejected("legacy recovery lane is not current"));
                    }
                }
                RecoveryContact {
                    slot,
                    label: String::new(),
                    state: RecoveryCardState::Active,
                    legacy: Some(address),
                    scoped: None,
                    pending_scoped_card: None,
                }
            }
        };
        ready.proof.validate_card(&contact)?;
        ready.proof.validate_descriptor(&ready.descriptor)?;
        Ok(())
    }

    pub(super) fn check_save_direct_preparation(
        &mut self,
        ready: &ReadyDirect,
        wall: u64,
    ) -> Result<()> {
        if self.root.layout != RootLayout::RuntimeRecovery20
            || wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected(
                "recovery preparation clock or layout",
            ));
        }
        self.check_direct_predecessor(ready)?;
        if self
            .read_live_direct_preparation(ready.proof.slot())?
            .as_ref()
            .is_some_and(|prior| prior != ready)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn save_direct_preparation(&mut self, ready: &ReadyDirect, wall: u64) -> Result<()> {
        if self
            .read_live_direct_preparation(ready.proof.slot())?
            .as_ref()
            == Some(ready)
        {
            return Ok(());
        }
        let raw = Zeroizing::new(runtime2::packed(ready, READY_DIRECT_BYTES)?);
        self.put(
            prepared_key(ready.proof.slot())?,
            &raw,
            (READY_DIRECT_BYTES - raw.len()) as u64,
            true,
        )?;
        let mut profile = self.account_profile()?;
        if profile.wall_high_water < wall {
            profile.wall_high_water = wall;
            self.save_account(&profile)?;
        }
        self.advance_scoped_metadata()
    }

    pub(super) fn apply_recovery_settings(&mut self, update: &Update) -> Result<()> {
        if let Some(after) = self.changed_recovery_settings(update)? {
            let raw = runtime2::packed(&after, PREFS_BYTES)?;
            self.put(
                settings_key()?,
                &raw,
                (PREFS_BYTES - raw.len()) as u64,
                true,
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub struct RenewStagedConsent {
    pub expected_settings: u64,
    pub consent: ConsentUpdate,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn check_renew_staged_consent(
        &mut self,
        request: &RenewStagedConsent,
    ) -> Result<()> {
        let consent = &request.consent;
        if self.read_recovery_settings()?.generation != request.expected_settings {
            return Err(Error::PolicyRejected("Direct recovery renewal permission changed"));
        }
        self.check_direct_recovery_readback(consent.scope, consent.wall)?;
        let cutover = self.read_cutover(consent.slot)?.ok_or(Error::OwnerMismatch)?;
        if !matches!(cutover.phase(), CutoverPhase::Prepared | CutoverPhase::LocalCommitted) {
            return Err(Error::Conflict);
        }
        self.edit_recovery_consent(consent)?;
        Ok(())
    }

    pub(in crate::vault::indexed_dialog) fn apply_renew_staged_consent(
        &mut self,
        request: &RenewStagedConsent,
    ) -> Result<()> {
        self.check_renew_staged_consent(request)?;
        self.apply_recovery_consent(&request.consent)
    }
}


impl RuntimeRepository {
    pub fn active_room_recovery_routes(&self, wall: u64) -> Result<Vec<groups::ActiveRoomRoute>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(Vec::new()); }
        self.read_groups(|work| {
            let current = work.read_recovery_settings()?;
            if !current.enabled || wall < work.account_profile()?.wall_high_water {
                return Ok(Vec::new());
            }
            let mut active = Vec::new();
            for scope in current.grants.iter().copied() {
                if matches!(scope, Scope::Room { .. }) {
                    active.extend(work.room_routes_for(scope, wall)?);
                }
            }
            Ok(active)
        })
    }
}

