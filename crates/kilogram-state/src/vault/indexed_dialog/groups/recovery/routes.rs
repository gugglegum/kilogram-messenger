//! Live Room route owned by the account Vault. Its durable local publisher
//! is intentionally absent from the corresponding recovery kit entry.
use super::*;
use crate::{PreparedRoom, PreparedRoomRoute, RecoveryRoom};
use kilogram_identity::DeviceIdentity;
use kilogram_protocol::recovery_route_v1::ReadKey;

const ROUTE_BYTES: usize = 8 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct LiveRoomRoute {
    pub own: Id,
    pub pair: [group::Signed<recovery::RoomRoute>; 2],
    pub confirmed: [Option<group::Signed<recovery::ReadyRoute>>; 2],
    pub directions: [ReadKey; 2],
    publisher: Id,
}

impl Drop for LiveRoomRoute {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.publisher.zeroize();
    }
}

impl LiveRoomRoute {
    pub fn from_directions(
        own: Id,
        pair: [group::Signed<recovery::RoomRoute>; 2],
        directions: [ReadKey; 2],
        publisher: Zeroizing<Id>,
        policy: &recovery::VerifiedPolicy,
    ) -> Result<Self> {
        let value = Self {
            own,
            pair,
            confirmed: [None, None],
            directions,
            publisher: *publisher,
        };
        value.check(policy)?;
        Ok(value)
    }

    pub fn role_index(&self) -> Result<usize> {
        self.pair[0]
            .data
            .leaves
            .iter()
            .position(|leaf| leaf == &self.own)
            .ok_or(Error::OwnerMismatch)
    }

    pub fn publisher(&self) -> Zeroizing<Id> {
        Zeroizing::new(self.publisher)
    }

    pub fn check(&self, policy: &recovery::VerifiedPolicy) -> Result<Id> {
        let digest = policy
            .verify_route(self.pair.each_ref())
            .map_err(|_| Error::Conflict)?;
        let own = self.role_index()?;
        if self.publisher == [0; 32]
            || self.directions[0].shares_material(&self.directions[1])
            || self.directions[own].record_key()
                != DeviceIdentity::from_secret_bytes(self.publisher)
                    .device_id()
                    .as_bytes()
            || !self
                .directions
                .iter()
                .zip(self.pair[0].data.routes)
                .all(|(value, expected)| value.commitment().ok() == Some(expected))
        {
            return Err(Error::Conflict);
        }
        for (index, ready) in self.confirmed.iter().enumerate() {
            if let Some(ready) = ready {
                policy.check_route_receipt(self.pair.each_ref(), self.pair[0].data.leaves[index], ready)
                    .map_err(|_| Error::Conflict)?;
            }
        }
        Ok(digest)
    }

    pub fn kit(&self, policy: &recovery::VerifiedPolicy) -> Result<Option<PreparedRoomRoute>> {
        let [Some(a), Some(b)] = self.confirmed.each_ref().map(Option::as_ref) else {
            return Ok(None);
        };
        let remote = 1 - self.role_index()?;
        PreparedRoomRoute::from_proofs(
            self.own,
            self.pair.clone(),
            [a.clone(), b.clone()],
            self.directions[remote].clone(),
            policy,
        )
        .map(Some)
        .map_err(|_| Error::Conflict)
    }
}

const MAX_PEERS: usize = group::MEMBERS - 1;
const ROOM_ROUTES_BYTES: usize = MAX_PEERS * ROUTE_BYTES;

#[derive(Clone, Serialize)]
pub struct SaveLiveRoomRoute {
    pub room: Id,
    pub expected_revision: u64,
    pub expected_route: Option<Id>,
    pub state: LiveRoomRoute,
    pub wall: u64,
}

impl LiveRoomRoute {
    fn peer(&self) -> Result<Id> {
        Ok(self.pair[0].data.leaves[1 - self.role_index()?])
    }

    pub fn stamp(&self) -> Result<Id> {
        let raw = Zeroizing::new(runtime2::packed(self, ROUTE_BYTES)?);
        Ok(group::digest(b"kg/vault/room-recovery-route-stamp/v1", &raw))
    }
}

type RoomRoutes = group::Limited<LiveRoomRoute, MAX_PEERS>;

fn routes_key(room: Id) -> Result<Key> {
    retained_key(room, b"vault room lookup routes/v1")
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn read_room_routes(&mut self, room: Id) -> Result<RoomRoutes> {
        self.get(routes_key(room)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), ROOM_ROUTES_BYTES))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn changed_room_routes(&mut self, update: &SaveLiveRoomRoute) -> Result<Option<RoomRoutes>> {
        if self.root.layout != RootLayout::RuntimeRecovery20
            || update.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room route preparation no longer current"));
        }
        let record = self.group_record(update.room)?.ok_or(Error::OwnerMismatch)?;
        let proof = self.room_recovery_policy(update.room)?.ok_or(Error::OwnerMismatch)?;
        let policy = proof.validate(&record, roster_digest(&record)?)?;
        let next = &update.state;
        if record.revision != update.expected_revision
            || record.local.as_ref().is_none_or(|local| {
                local.data.id != next.own || !record.roster.contains(local)
            })
        {
            return Err(Error::Conflict);
        }
        next.check(&policy)?;
        self.check_local_direction_matches(update.room, next)?;
        let mut routes = self.read_room_routes(update.room)?.to_vec();
        let revision = proof.policy.data.revision;
        if routes.iter().any(|route| route.pair[0].data.revision > revision) {
            return Err(Error::Integrity("room route policy revision"));
        }
        routes.retain(|route| route.pair[0].data.revision == revision);
        let peer = next.peer()?;
        let index = routes.iter().position(|row| row.peer().ok() == Some(peer));
        if let Some(index) = index {
            let previous = &routes[index];
            let exact = previous.stamp()?;
            if exact == next.stamp()? {
                return Ok(None);
            }
            if update.expected_route != Some(exact)
                || previous.pair != next.pair
                || previous.directions != next.directions
                || previous.publisher != next.publisher
                || previous.confirmed.iter().zip(&next.confirmed).any(|(before, after)| {
                    before.as_ref().is_some_and(|known| after.as_ref() != Some(known))
                })
            {
                return Err(Error::Conflict);
            }
            routes[index] = next.clone();
        } else {
            if update.expected_route.is_some() {
                return Err(Error::Conflict);
            }
            for other in &routes {
                if other.directions.iter().any(|direction| {
                    next.directions.iter().any(|candidate| candidate.shares_material(direction))
                }) {
                    return Err(Error::Conflict);
                }
            }
            routes.push(next.clone());
        }
        let list = group::Limited::new(routes).map_err(|_| Error::Quota)?;
        Ok(Some(list))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_live_room_route(
        &mut self,
        update: &SaveLiveRoomRoute,
    ) -> Result<bool> {
        self.changed_room_routes(update).map(|changed| changed.is_some())
    }

    pub(in crate::vault::indexed_dialog) fn save_live_room_route(
        &mut self,
        update: &SaveLiveRoomRoute,
    ) -> Result<()> {
        let Some(routes) = self.changed_room_routes(update)? else { return Ok(()); };
        let data = Zeroizing::new(runtime2::packed(&routes, ROOM_ROUTES_BYTES)?);
        self.put(routes_key(update.room)?, &data, 0, true)?;
        self.remove_paired_local_direction(update.room, &update.state)
    }
}

impl RuntimeRepository {
    pub fn room_recovery_live_route(&self, room: Id, peer: Id) -> Result<Option<LiveRoomRoute>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            for route in &*work.read_room_routes(room)? {
                if route.peer()? == peer {
                    return Ok(Some(route.clone()));
                }
            }
            Ok(None)
        })
    }

    /// Full preparation is rechecked against the current local room and
    /// authenticated previous scope. This projection includes peer read keys
    /// only. A stale policy is ordinary unprepared state, not a new Ready.
    pub fn exportable_room_preparation(&self, room: &RecoveryRoom) -> Result<Option<PreparedRoom>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20
            || room.state != crate::RecoveryCardState::Active
            || room.scoped.is_none()
        {
            return Ok(None);
        }
        self.read_groups(|work| {
            let Some(record) = work.group_record(room.room)? else { return Ok(None); };
            let Some(proof) = work.room_recovery_policy(room.room)? else { return Ok(None); };
            let value = &proof.policy.data;
            if record.phase != Phase::Active
                || record.head != value.head
                || record.head != room.head
                || roster_digest(&record)? != value.roster
            {
                return Ok(None);
            }
            let own = record.local.as_ref().filter(|leaf| record.roster.contains(leaf))
                .ok_or(Error::OwnerMismatch)?.data.id;
            let policy = proof.validate(&record, value.roster)?;
            let mut ready = Vec::new();
            for route in &*work.read_room_routes(room.room)? {
                if route.own != own || route.pair[0].data.revision != value.revision {
                    continue;
                }
                if let Some(material) = route.kit(&policy)? { ready.push(material); }
            }
            if ready.is_empty() { return Ok(None); }
            PreparedRoom::from_proofs(room, proof.policy, proof.receipts, ready)
                .map(Some)
                .map_err(|_| Error::Conflict)
        })
    }
}

const INITIAL_DIRECTIONS_BYTES: usize = 6 * 1024;
const INITIAL_DIRECTIONS: &[u8] = b"vault room route local directions/v1";

#[derive(Clone, Serialize, Deserialize)]
pub struct RoomLocalDirection {
    room: Id,
    policy: Id,
    revision: u64,
    local: Id,
    peer: Id,
    request: group::RequestId,
    read: ReadKey,
    publisher: Id,
}

impl Drop for RoomLocalDirection {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.publisher.zeroize();
    }
}

impl RoomLocalDirection {
    pub fn from_durable_policy(
        room: Id,
        policy: Id,
        revision: u64,
        local: Id,
        peer: Id,
        request: group::RequestId,
        read: ReadKey,
        publisher: Zeroizing<Id>,
    ) -> Result<Self> {
        if [room, policy, local, peer, *publisher].contains(&[0; 32])
            || request == [0; 16]
            || revision == 0
            || local == peer
            || read.record_key() != DeviceIdentity::from_secret_bytes(*publisher).device_id().as_bytes()
        {
            return Err(Error::Conflict);
        }
        Ok(Self { room, policy, revision, local, peer, request, read, publisher: *publisher })
    }

    pub fn same_session(&self, policy: Id, local: Id, peer: Id, request: group::RequestId) -> bool {
        self.policy == policy && self.local == local && self.peer == peer && self.request == request
    }

    pub fn read_key(&self) -> &ReadKey { &self.read }

    pub fn publisher(&self) -> Zeroizing<Id> { Zeroizing::new(self.publisher) }
}

#[derive(Clone, Serialize)]
pub struct SaveRoomLocalDirection {
    pub expected_revision: u64,
    pub wall: u64,
    pub direction: RoomLocalDirection,
}

type PendingDirections = group::Limited<RoomLocalDirection, MAX_PEERS>;

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_local_directions(&mut self, room: Id) -> Result<PendingDirections> {
        self.get(retained_key(room, INITIAL_DIRECTIONS)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), INITIAL_DIRECTIONS_BYTES))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn check_local_direction_matches(&mut self, room: Id, state: &LiveRoomRoute) -> Result<()> {
        let pair = &state.pair[0].data;
        let own = state.role_index()?;
        let peer = state.peer()?;
        if let Some(retained) = self.room_local_directions(room)?.iter().find(|row| row.peer == peer) {
            if !retained.same_session(pair.policy, state.own, peer, pair.request)
                || retained.read != state.directions[own]
                || retained.publisher != state.publisher
            {
                return Err(Error::Conflict);
            }
            return Ok(());
        }
        // After the first paired Work, the same exact direction can continue
        // from the active proof without needing a second copy of the seed.
        let routes = self.read_room_routes(room)?;
        for prior in &*routes {
            if prior.peer()? == peer && prior.pair == state.pair && prior.directions == state.directions
                && prior.publisher == state.publisher
            {
                return Ok(());
            }
        }
        Err(Error::PolicyRejected("room publication direction not durably prepared"))
    }

    fn changed_local_room_directions(&mut self, save: &SaveRoomLocalDirection) -> Result<Option<PendingDirections>> {
        if self.root.layout != RootLayout::RuntimeRecovery20
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room preparation permission changed"));
        }
        let new = &save.direction;
        let current = self.group_record(new.room)?.ok_or(Error::OwnerMismatch)?;
        let policy = self.room_recovery_policy(new.room)?.ok_or(Error::OwnerMismatch)?;
        let checked = policy.validate(&current, roster_digest(&current)?)?;
        let pin = &policy.policy.data;
        let live = self.room_policy_choice(new.room)?.ok_or(Error::OwnerMismatch)?;
        if current.revision != save.expected_revision
            || current.local.as_ref().is_none_or(|own| own.data.id != new.local || !current.roster.contains(own))
            || new.revision != pin.revision
            || new.policy != checked.digest()
            || new.peer == new.local
            || ![new.local, new.peer].contains(&pin.holder)
            || !pin.members.iter().any(|reader| reader.leaf == new.peer)
            || live.policy != policy.policy
            || !policy.receipts.contains(&live.own)
        {
            return Err(Error::Conflict);
        }
        let mut pending = self.room_local_directions(new.room)?.to_vec();
        if pending.iter().any(|entry| entry.revision > pin.revision) {
            return Err(Error::Integrity("room direction policy revision"));
        }
        pending.retain(|entry| entry.revision == pin.revision);
        if let Some(known) = pending.iter().find(|entry| entry.peer == new.peer) {
            if known.same_session(new.policy, new.local, new.peer, new.request)
                && known.read == new.read && known.publisher == new.publisher
            {
                return Ok(None);
            }
            return Err(Error::PolicyRejected("room preparation request needs reconciliation"));
        }
        for route in &*self.read_room_routes(new.room)? {
            if route.pair[0].data.revision == pin.revision && route.peer()? == new.peer {
                return Err(Error::PolicyRejected("room direction already paired"));
            }
        }
        pending.push(new.clone());
        Ok(Some(group::Limited::new(pending).map_err(|_| Error::Quota)?))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_local_direction(
        &mut self,
        save: &SaveRoomLocalDirection,
    ) -> Result<()> {
        self.changed_local_room_directions(save).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn apply_save_room_local_direction(
        &mut self,
        save: &SaveRoomLocalDirection,
    ) -> Result<()> {
        let Some(pending) = self.changed_local_room_directions(save)? else { return Ok(()); };
        let raw = Zeroizing::new(runtime2::packed(&pending, INITIAL_DIRECTIONS_BYTES)?);
        self.put(retained_key(save.direction.room, INITIAL_DIRECTIONS)?, &raw, 0, true)
    }

    fn remove_paired_local_direction(&mut self, room: Id, route: &LiveRoomRoute) -> Result<()> {
        let key = retained_key(room, INITIAL_DIRECTIONS)?;
        let mut pending = self.room_local_directions(room)?;
        let peer = route.peer()?;
        let subject = &route.pair[0].data;
        let size = pending.len();
        pending.retain(|row| !row.same_session(subject.policy, route.own, peer, subject.request));
        if pending.len() == size { return Ok(()); }
        if pending.is_empty() { return self.remove(key); }
        let raw = Zeroizing::new(runtime2::packed(&pending, INITIAL_DIRECTIONS_BYTES)?);
        self.put(key, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn room_recovery_local_direction(
        &self,
        room: Id,
        local: Id,
        peer: Id,
        policy: Id,
        revision: u64,
        request: group::RequestId,
    ) -> Result<Option<RoomLocalDirection>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            if let Some(value) = work.room_local_directions(room)?.iter()
                .find(|row| row.peer == peer && row.revision == revision)
            {
                if !value.same_session(policy, local, peer, request) { return Err(Error::Conflict); }
                return Ok(Some(value.clone()));
            }
            for route in &*work.read_room_routes(room)? {
                let pair = &route.pair[0].data;
                if route.peer()? != peer || pair.revision != revision { continue; }
                if route.own != local || pair.policy != policy || pair.request != request {
                    return Err(Error::Conflict);
                }
                return Ok(Some(RoomLocalDirection::from_durable_policy(
                    room, policy, revision, local, peer, request,
                    route.directions[route.role_index()?].clone(), route.publisher(),
                )?));
            }
            Ok(None)
        })
    }
}

/// A room hint can be presented only to the recovery admission for this
/// prepared pair. Only a live Vault direction supplies a publication seed.
#[derive(Clone)]
pub struct ActiveRoomRoute {
    pub scope: RecoveryScope,
    pub binding: kilogram_protocol::recovery_route_v1::Binding,
    pub purpose: kilogram_protocol::recovery_route_v1::Use,
    pub key: ReadKey,
    pub publisher: Option<Zeroizing<Id>>,
    pub peer: Id,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn room_recovery_route_reserve(
        &mut self,
        scope: RecoveryScope,
    ) -> Result<usize> {
        let RecoveryScope::Room { room, leaf, revision } = scope else {
            return Err(Error::OwnerMismatch);
        };
        // The creator's atomic install persists this record under the old scope.
        // That exact scope can now serve at most the single successor route.
        if self.active_creator_continuation(room)?.is_some_and(|active| active.scope == scope) {
            return Ok(1);
        }
        // A pinned roster bounds peers even if additional members join. Before
        // replacement, at most one control direction is additional. After
        // replacement the old creator pair is retired, leaving room for the
        // successor directions and the remaining control slot.
        let pinned = |policy: &recovery::Policy| {
            (policy.room == room && policy.revision == revision
                && policy.members.iter().any(|member| member.leaf == leaf))
                .then(|| (policy.members.len() - 1) * 2 + 1)
        };
        if let Some(proof) = self.room_recovery_policy(room)?
            && let Some(reserve) = pinned(&proof.policy.data)
        {
            return Ok(reserve);
        }
        // A returning ordinary member installs a room without copying live
        // policy storage to the new device. Its exact old pin still comes from
        // the verified catalogue, before and after the install.
        if let Some(recovered) = self.recovered_metadata()?
            && let Some(catalogue) = recovered.catalogue()
            && catalogue.rooms().iter().any(|entry| entry.room == room && entry.leaf == Some(leaf))
            && let Some(reserve) = catalogue.prepared_rooms().iter()
                .find_map(|prepared| pinned(&prepared.policy().data))
        {
            return Ok(reserve);
        }
        Ok(MAX_PEERS * 2 + 1)
    }

    pub(in crate::vault::indexed_dialog) fn room_routes_for(
        &mut self,
        scope: RecoveryScope,
        wall: u64,
    ) -> Result<Vec<ActiveRoomRoute>> {
        use kilogram_protocol::recovery_route_v1::{Binding, Use};
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Ok(Vec::new()); };
        if self.root.layout != RootLayout::RuntimeRecovery20 { return Ok(Vec::new()); }
        let Some(record) = self.group_record(room)? else {
            if self.get(retired_key(room)?)?.is_some() { return Ok(Vec::new()); }
            if self.active_creator_continuation(room)?.is_some() {
                return Err(Error::Integrity("room continuation missing room"));
            }
            let Some(recovered) = self.recovered_metadata()? else { return Ok(Vec::new()); };
            let catalogue = recovered.catalogue().ok_or(Error::Integrity("restored catalogue missing"))?;
            let Some(known) = catalogue.rooms().iter().find(|row| row.room == room) else { return Ok(Vec::new()); };
            let Some(prepared) = catalogue.prepared_rooms().iter().find(|row| row.room() == room) else { return Ok(Vec::new()); };
            let policy = &prepared.policy().data;
            if known.leaf != Some(leaf) || policy.revision != revision { return Ok(Vec::new()); }
            let mut output = Vec::new();
            for route in prepared.routes() {
                let pair = route.binding();
                let peer = route.peer().map_err(|_| Error::Conflict)?;
                let Some(destination) = pair.leaves.iter().position(|id| id == &peer) else {
                    return Err(Error::Integrity("restored room lookup direction"));
                };
                let purpose = if pair.leaves.contains(&policy.creator) { Use::Prepare } else { Use::Continue };
                output.push(ActiveRoomRoute {
                    scope,
                    binding: Binding { slot: route.route_digest()?, generation: revision, destination: destination as u8 },
                    purpose,
                    key: route.peer_read_key().clone(),
                    publisher: None,
                    peer,
                });
            }
            output.extend(self.creator_readback_route(scope)?);
            output.extend(self.lost_member_candidate_readback_route(scope)?);
            return Ok(output);
        };
        if record.phase != Phase::Active { return Ok(Vec::new()); }
        if let Some(route) = self.active_lost_member_result_route(scope, &record)? { return Ok(vec![route]); }
        if let Some(route) = self.pending_lost_member_result_route(scope, &record)? { return Ok(vec![route]); }
        if let Some(active) = self.active_creator_continuation(room)? {
            if active.scope != scope || record.kind()? != kilogram_protocol::channels_v1::Kind::Channel {
                return Ok(Vec::new());
            }
            match active.announcement(&record) {
                Ok(route) => return Ok(vec![route]),
                Err(Error::PolicyRejected(_)) => return Ok(Vec::new()),
                Err(error) => return Err(error),
            }
        }
        if record.local.as_ref().is_none_or(|own| own.data.id != leaf || !record.roster.contains(own)) {
            return Ok(Vec::new());
        }
        let Some(proof) = self.room_recovery_policy(room)? else { return Ok(Vec::new()); };
        let body = &proof.policy.data;
        if body.revision != revision { return Ok(Vec::new()); }
        let parent = record.head == body.head && roster_digest(&record)? == body.roster;
        let continuing_reader = !parent && leaf != body.holder && leaf != body.creator
            && record.kind()? == kilogram_protocol::channels_v1::Kind::Channel;
        let policy = if parent {
            proof.validate(&record, body.roster)?
        } else {
            let confirmation = if continuing_reader {
                let Some(boundary) = self.room_reader_boundary(room)? else { return Ok(Vec::new()); };
                let Some(value) = self.room_observed_reader_decision(room)? else { return Ok(Vec::new()); };
                if boundary.request != value.proof.intent.data.request
                    || boundary.child != value.proof.holder_stage.data.head
                { return Err(Error::Conflict); }
                value.proof
            } else {
                let Some(retained) = self.room_recovery_decision(room)? else { return Ok(Vec::new()); };
                retained.certificate()
            };
            let Some(change) = record.creator_history.transition_to(confirmation.decision.data.stage.head)
                else { return Ok(Vec::new()); };
            if record.creator() != change.after || change.parent != body.head || !continuing_reader && leaf != body.holder {
                return Ok(Vec::new());
            }
            let policy = recovery::Policy::verify(
                &proof.policy, &proof.receipts, &body.members, body.creator, body.roster,
            ).map_err(|_| Error::Conflict)?;
            confirmation.check(&policy, change.parent, body.roster, change.child, change.decision)
                .map_err(|_| Error::Conflict)?;
            policy
        };
        let mut output: Vec<_> = self.creator_readback_route(scope)?.into_iter().collect();
        if let Some(staged) = self.lost_member_issuer_stage(room)? && staged.staged.checkpoint.data.issuer.leaf == leaf {
            output.push(staged.direction.staged_announcement(scope, &staged.staged)?);
        }
        if !parent && leaf == body.holder && record.kind()? == kilogram_protocol::channels_v1::Kind::Channel
            && let Some(previous) = self.read_room_creator_offer(room)? {
            let successor = previous.candidate.leaf().data.id;
            if record.roster.contains(previous.candidate.leaf()) {
                let generation = revision.checked_add(1).ok_or(Error::Bound("room route generation"))?;
                let retained = self.room_recovery_decision(room)?.ok_or(Error::OwnerMismatch)?;
                if retained.intent != previous.offer.intent { return Err(Error::Conflict); }
                output.push(ActiveRoomRoute { scope, binding: Binding { slot: retained.holder_stage.data.intent, generation, destination: 1 },
                    purpose: Use::ContinueCreator, key: previous.offer.direction, publisher: None, peer: successor });
            }
        }
        let retire_old = self.ready_room_holder_commit(room)?.is_some()
            || self.read_room_holder_stage(room)?.is_some_and(|stage| wall >= stage.expires);
        for route in &*self.read_room_routes(room)? {
            if route.own != leaf || route.pair[0].data.revision != revision
                || route.confirmed.iter().any(Option::is_none)
            {
                continue;
            }
            let leaves = route.pair[0].data.leaves;
            let creator_route = leaves.contains(&body.creator);
            let peer = route.peer()?;
            if continuing_reader && (peer != body.holder || creator_route) { continue; }
            let terminal_confirmed = if !parent && leaf == body.holder && !creator_route {
                self.resume_holder_receipt(room, peer)?.is_some_and(|known| {
                    known.scope == scope && (known.installed..known.receipt_until).contains(&wall)
                        && known.envelope.offer.request.data.old_reader == peer
                        && known.envelope.offer.request.data.room == room
                        && record.roster.contains(known.envelope.offer.successor.leaf())
                })
            } else { false };
            if ((!parent || retire_old) && creator_route) || (!terminal_confirmed && leaves.iter().any(|id| {
                !body.members.iter().find(|pin| pin.leaf == *id).is_some_and(|pin| {
                    record.roster.iter().any(|current| {
                        current.data.id == *id
                            && current.data.peer.device == pin.device
                            && current.data.peer.certificate == pin.floor.digest
                            && &current.data.peer.account == pin.floor.authority.as_bytes()
                    })
                })
            })) {
                continue;
            }
            let slot = route.check(&policy)?;
            let own = route.role_index()?;
            for destination in [own, 1 - own] {
                if terminal_confirmed && destination != own { continue; }
                if continuing_reader && destination == own { continue; }
                output.push(ActiveRoomRoute {
                    scope,
                    binding: Binding { slot, generation: revision, destination: destination as u8 },
                    // The independent continuing reader key addresses the same
                    // control service on either side of the creator change.
                    purpose: if creator_route { Use::Prepare } else { Use::Continue },
                    key: route.directions[destination].clone(),
                    publisher: (destination == own).then(|| route.publisher()),
                    peer,
                });
            }
        }
        Ok(output)
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn creator_readback_route(&mut self, scope: RecoveryScope) -> Result<Option<ActiveRoomRoute>> {
        use kilogram_protocol::recovery_route_v1::{Binding, Use};
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Ok(None); };
        let generation = revision.checked_add(1).ok_or(Error::Bound("room route generation"))?;
        if self.group_record(room)?.is_none() {
            let Some(selected) = self.read_room_candidate_intent(room)? else { return Ok(None); };
            let Some((saved, prepared, _)) = self.restored_creator_room(scope)? else { return Ok(None); };
            let value = self.check_room_candidate(scope, selected)?;
            let signed = prepared.policy();
            let old = &signed.data;
            let policy = recovery::Policy::verify(signed, prepared.receipts(), &old.members, old.creator, old.roster)
                .map_err(|_| Error::Conflict)?;
            let checked = value.checked(&policy, &saved)?;
            return Ok(Some(ActiveRoomRoute { scope, binding: Binding { slot: checked.digest(), generation, destination: 0 },
                purpose: Use::ReadOutcome, key: value.selected.holder_direction, publisher: None, peer: old.holder }));
        }
        let record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let Some(old) = self.room_recovery_policy(room)? else { return Ok(None); };
        let subject = &old.policy.data;
        if leaf != subject.holder || revision != subject.revision || record.phase != Phase::Active
            || !record.local.as_ref().is_some_and(|own| own.data.id == leaf && record.roster.contains(own))
        {
            return Ok(None);
        }
        let policy = recovery::Policy::verify(&old.policy, &old.receipts, &subject.members, subject.creator, subject.roster)
            .map_err(|_| Error::Conflict)?;
        let Some(observed) = self.read_room_creator_offer(room)? else { return Ok(None); };
        let direction = self.read_selected_holder_direction(room)?.ok_or(Error::OwnerMismatch)?;
        let checked = observed.checked(&policy, &direction)?;
        if let Some(result) = self.room_recovery_decision(room)? {
            let certificate = result.certificate();
            let Some(change) = record.creator_history.transition_to(certificate.decision.data.stage.head) else { return Ok(None); };
            let holder = policy.exact_member(leaf).map_err(|_| Error::Conflict)?;
            if record.creator() != change.after || record.local.as_ref().is_none_or(|own| {
                own.data.peer.device != holder.device || own.data.peer.certificate != holder.floor.digest
                    || &own.data.peer.account != holder.floor.authority.as_bytes()
            }) || certificate.intent != observed.offer.intent {
                return Ok(None);
            }
            certificate.check(&policy, change.parent, subject.roster, change.child, change.decision)
                .map_err(|_| Error::Conflict)?;
        } else {
            let Some(staged) = self.read_room_holder_stage(room)? else { return Ok(None); };
            old.validate(&record, roster_digest(&record)?)?;
            if staged.intent != observed.offer.intent { return Err(Error::Conflict); }
        }
        Ok(Some(ActiveRoomRoute { scope, binding: Binding { slot: checked.digest(), generation, destination: 0 },
            purpose: Use::ReadOutcome, key: direction.key.clone(), publisher: Some(direction.publisher()),
            peer: observed.candidate.leaf().data.id }))
    }
}
