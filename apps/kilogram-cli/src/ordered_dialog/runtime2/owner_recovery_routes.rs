use super::super::{
    account_rendezvous::{AuthorityStamp, RecoveryExchange, RecoveryTarget, RouteKey},
    *,
};
use super::Owner2;
use kilogram_protocol::recovery_route_v1::{Address, Binding, Hint, Use};
use kilogram_transport_iroh::recovery_discovery::{Lookup, Publish, RoutePermit, Work};
use std::sync::atomic::Ordering;

const HINT_LIFETIME_SECONDS: u64 = 20 * 60;
const MAX_SEQUENCE: i64 = 1 << 40;

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn revoke_recovery_dispatches(&mut self) {
        self.lost_member_introductions.clear();
        for permit in self.recovery_proposal_permits.values() {
            permit.store(false, Ordering::Release);
        }
        self.recovery_proposal_permits.clear();
        self.recovery_native_turns.clear();
        for permit in self.recovery_route_permits.values() {
            permit.revoke();
        }
        self.recovery_route_permits.clear();
    }

    fn recovery_network_wall(&mut self) -> Result<u64> {
        let wall = now()?;
        ensure!(
            wall >= self.clock_high_water.load(Ordering::Acquire)
                && wall >= self.repository.account_profile()?.wall_high_water,
            "Время поиска восстановления изменилось"
        );
        Ok(wall)
    }

    pub(in crate::ordered_dialog::runtime2) fn recovery_network_stamp_current(
        &mut self,
        stamp: AuthorityStamp,
    ) -> Result<bool> {
        Ok(self.account_network_requested
            && !self.needs_reopen
            && !self.stop.load(Ordering::Acquire)
            && self.route.lan().is_none()
            && self.route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly
            && self.endpoint.as_ref().is_some_and(|(instance, endpoint)| {
                instance == &stamp.account_instance && endpoint.id.as_bytes() == &stamp.endpoint
            })
            && self.repository.recovery_settings().is_ok_and(|settings| {
                settings.generation == stamp.settings_generation && settings.allows_network()
            })
            && self.recovery_network_wall().is_ok())
    }

    pub(in crate::ordered_dialog::runtime2) fn recovery_network_roster(
        &mut self,
        account_instance: Id,
        endpoint: Id,
    ) -> Result<(Option<AuthorityStamp>, Vec<RouteKey>)> {
        let stamp = AuthorityStamp {
            settings_generation: self.repository.recovery_settings()?.generation,
            account_instance,
            endpoint,
        };
        if !self.recovery_network_stamp_current(stamp)? {
            self.revoke_recovery_dispatches();
            return Ok((None, Vec::new()));
        }
        let wall = self.recovery_network_wall()?;
        let mut keys = Vec::new();
        for route in self.repository.active_direct_recovery_routes(wall)? {
            for publishes in [false, true] {
                if publishes && route.provisional.is_some() { continue; }
                let index = direction(&route, publishes);
                keys.push(RouteKey {
                    scope: route.scope,
                    generation: route.generation,
                    record: *route.directions[index].record_key(),
                    publishes,
                });
            }
        }
        let room_routes = if self.local_scope_authorized && !hooks::load()?.authority_read_failure {
            self.repository.active_room_recovery_routes(wall)?
        } else { Vec::new() };
        for room in room_routes {
            keys.push(RouteKey {
                scope: room.scope,
                generation: room.binding.generation,
                record: *room.key.record_key(),
                publishes: room.publisher.is_some(),
            });
        }
        self.recovery_route_permits.retain(|route, permit| {
            let current = keys.contains(route);
            if !current {
                permit.revoke();
            }
            current
        });
        Ok((Some(stamp), keys))
    }

    fn find_recovery_route(
        &mut self,
        key: RouteKey,
        wall: u64,
    ) -> Result<Option<db::ActiveDirectRoute>> {
        Ok(self
            .repository
            .active_direct_recovery_routes(wall)?
            .into_iter()
            .find(|route| {
                route.scope == key.scope
                    && route.generation == key.generation
                    && route.directions[direction(route, key.publishes)].record_key() == &key.record
            }))
    }

    fn find_room_recovery_route(&self, key: RouteKey, wall: u64) -> Result<Option<db::groups::ActiveRoomRoute>> {
        if !self.local_scope_authorized || hooks::load()?.authority_read_failure { return Ok(None); }
        Ok(self.repository.active_room_recovery_routes(wall)?.into_iter().find(|room| {
            room.scope == key.scope
                && room.binding.generation == key.generation
                && room.key.record_key() == &key.record
                && room.publisher.is_some() == key.publishes
        }))
    }

    pub(in crate::ordered_dialog::runtime2) fn authorize_recovery_network_work(
        &mut self,
        stamp: AuthorityStamp,
        key: RouteKey,
        address: Option<Address>,
        observed: Option<i64>,
    ) -> Result<Option<(Work, RoutePermit)>> {
        if !self.recovery_network_stamp_current(stamp)? {
            return Ok(None);
        }
        let wall = self.recovery_network_wall()?;
        let (record, binding, purpose, publisher) = match key.scope {
            db::RecoveryScope::Direct { .. } => {
                let Some(route) = self.find_recovery_route(key, wall)? else { return Ok(None); };
                if key.publishes && route.provisional.is_some() { return Ok(None); }
                let index = direction(&route, key.publishes);
                let binding = Binding { slot: route.record_scope, generation: route.generation, destination: index as u8 };
                (route.directions[index].clone(), binding, route.purpose, key.publishes.then_some(route.publisher))
            }
            db::RecoveryScope::Room { .. } => {
                let Some(route) = self.find_room_recovery_route(key, wall)? else { return Ok(None); };
                (route.key, route.binding, route.purpose, route.publisher)
            }
        };
        let work = if let Some(signing_seed) = publisher {
            let hint = Hint {
                binding,
                purpose,
                endpoint: stamp.endpoint,
                address: address.context("Адрес устройства для поиска ещё недоступен")?,
                issued: wall,
                expires: wall
                    .checked_add(HINT_LIFETIME_SECONDS)
                    .context("Время публикации")?,
            };
            kilogram_transport_iroh::recovery_stream::remote(
                &self.route,
                &hint,
                purpose,
                wall,
            )?;
            let expected = self.repository.recovery_route_watermark(key.record)?;
            let floor = expected.map_or(0, |row| row.reserved);
            if expected.is_some_and(|row| wall.saturating_sub(row.attempt_wall) < 60) {
                return Ok(None);
            }
            let reserved = floor
                .max(observed.unwrap_or(0))
                .checked_add(1)
                .filter(|next| *next <= MAX_SEQUENCE)
                .context("Номер публикации исчерпан")?;
            let reservation = db::RecoveryRouteReserve {
                expected,
                next: db::RecoveryRouteWatermark {
                    scope: key.scope,
                    record: key.record,
                    reserved,
                    attempt_wall: wall,
                },
                observed,
                settings_generation: stamp.settings_generation,
            };
            let generation = self.repository.generation();
            let stop = self.stop.clone();
            let clock = self.clock_high_water.clone();
            let result = self.repository.account_commit(
                generation,
                shared_admin::random()?,
                db::AccountOperation::ReserveRecoveryRoute(reservation),
                &mut || {
                    if stop.load(Ordering::Acquire) || clock.load(Ordering::Acquire) > wall {
                        return Err(db::Error::PolicyRejected(
                            "recovery publication no longer current",
                        ));
                    }
                    Ok(())
                },
            );
            if self.repository.requires_reopen() {
                self.needs_reopen = true;
                self.revoke_recovery_dispatches();
            }
            result?;
            Work::Publish(Box::new(Publish {
                prior: Lookup {
                    key: record,
                    binding,
                    floor,
                    ceiling: MAX_SEQUENCE,
                    wall,
                },
                reserved_sequence: reserved,
                signing_seed,
                hint,
            }))
        } else {
            Work::Lookup(Lookup {
                key: record,
                binding,
                floor: 0,
                ceiling: MAX_SEQUENCE,
                wall,
            })
        };
        let stopping = self.stop.clone();
        let permit = self
            .recovery_route_permits
            .entry(key)
            .or_insert_with(|| RoutePermit::new(stopping));
        Ok(Some((work, permit.clone())))
    }

    pub(in crate::ordered_dialog::runtime2) fn observe_recovery_route(
        &mut self,
        stamp: AuthorityStamp,
        key: RouteKey,
        hint: Hint,
    ) -> Result<Option<RecoveryTarget>> {
        if key.publishes || !self.recovery_network_stamp_current(stamp)? {
            return Ok(None);
        }
        let wall = self.recovery_network_wall()?;
        if matches!(key.scope, db::RecoveryScope::Room { .. }) {
            let Some(route) = self.find_room_recovery_route(key, wall)? else { return Ok(None); };
            if route.binding != hint.binding || route.purpose != hint.purpose { return Ok(None); }
            let ordinary = self.repository.restored_room_member(key.scope)?;
            let exchange = if route.purpose == Use::ReadReturnedMember {
                if self.repository.room_lost_member_confirmation(key.scope)?.is_none()
                    && self.repository.room_lost_member_active_result(key.scope)?.is_none_or(|row| row.acknowledged)
                {
                    return Ok(None);
                }
                RecoveryExchange::RoomMemberResult { scope: key.scope, settings: stamp.settings_generation }
            } else if let Some((room, ready, _)) = ordinary {
                if self.repository.room_lost_member_confirmation(key.scope)?.is_some_and(|known| wall < known.stage.issuer_stage.data.expires) {
                    return Ok(None);
                }
                let policy = &ready.policy().data;
                if self.repository.lost_member_keys(key.scope)?.is_none() {
                    return Ok(None);
                }
                match (route.purpose, room.leaf == Some(policy.holder)) {
                    (Use::Prepare, true) if route.peer == policy.creator =>
                        RecoveryExchange::RoomOrdinaryIssuer { scope: key.scope, settings: stamp.settings_generation },
                    (Use::Continue, false) if route.peer == policy.holder =>
                        RecoveryExchange::RoomOrdinaryHolder { scope: key.scope, settings: stamp.settings_generation },
                    _ => return Ok(None),
                }
            } else if route.purpose == Use::Prepare
                && self.lost_member_introductions.lookup(key.scope, stamp.settings_generation, wall)
                    .is_some_and(|entry| entry.issuer == route.peer)
            {
                RecoveryExchange::RoomMemberIssuerLookup { scope: key.scope, settings: stamp.settings_generation }
            } else if route.purpose == Use::ContinueCreator {
                if self.outgoing_room_cut(key.scope, stamp.settings_generation, true).ok().flatten().is_some() {
                    RecoveryExchange::RoomCut { scope: key.scope, settings: stamp.settings_generation, for_creator: true }
                } else if self.outgoing_room_resume(key.scope, stamp.settings_generation, true).ok().flatten().is_some() {
                    RecoveryExchange::RoomResume { scope: key.scope, settings: stamp.settings_generation, for_creator: true }
                } else {
                    return Ok(None);
                }
            } else if route.purpose == Use::Continue {
                let db::RecoveryScope::Room { room, leaf, .. } = key.scope else { return Ok(None); };
                let Some(policy) = self.repository.room_recovery_pinned_policy(room)? else { return Ok(None); };
                let old = &policy.policy.data;
                if leaf == old.holder || leaf == old.creator || route.peer != old.holder { return Ok(None); }
                if self.outgoing_room_cut(key.scope, stamp.settings_generation, false).ok().flatten().is_some() {
                    RecoveryExchange::RoomCut { scope: key.scope, settings: stamp.settings_generation, for_creator: false }
                } else if self.room_resume_lookup_needed(key.scope, stamp.settings_generation, wall)? {
                    RecoveryExchange::RoomResume { scope: key.scope, settings: stamp.settings_generation, for_creator: false }
                } else {
                    RecoveryExchange::RoomReader { scope: key.scope, settings: stamp.settings_generation }
                }
            } else {
                if !self.may_start_room_recovery(key.scope, route.peer, wall)? { return Ok(None); }
                RecoveryExchange::Room { scope: key.scope, peer: route.peer, settings: stamp.settings_generation, readback: route.purpose == Use::ReadOutcome }
            };
            let addr = kilogram_transport_iroh::recovery_stream::remote(&self.route, &hint, route.purpose, wall)?;
            return Ok(Some(RecoveryTarget { addr, exchange }));
        }
        let Some(route) = self.find_recovery_route(key, wall)? else {
            return Ok(None);
        };
        if route.purpose != hint.purpose
            || hint.binding.slot != route.record_scope
            || hint.binding.generation != key.generation
            || usize::from(hint.binding.destination) != direction(&route, false)
        {
            return Ok(None);
        }
        let addr = kilogram_transport_iroh::recovery_stream::remote(
            &self.route,
            &hint,
            route.purpose,
            wall,
        )?;
        let db::RecoveryScope::Direct { slot, .. } = key.scope else {
            return Ok(None);
        };
        let exchange = match route.purpose {
            Use::ReadOutcome if route.provisional.is_some() => {
                #[cfg(test)]
                if self.recovery_hold_provisional_readout { return Ok(None); }
                let subject = route.provisional.context("Предварительное решение устарело")?;
                RecoveryExchange::ReadPrepared { slot, pair: route.record_scope, subject }
            }
            Use::ReadOutcome => {
                let cutover = self
                    .repository
                    .direct_recovery_cutover(slot)?
                    .context("Решение о восстановлении изменилось")?;
                let subject = cutover.local_subject()?;
                if cutover.phase() == db::DirectRecoveryPhase::BothCommitted {
                    let first = db::scoped_context_at(slot * 2).context("Линии восстановления недоступны")?;
                    let mut current = true;
                    for c in [first, first + 1] {
                        current &= self.snapshot(c)?.spec.peer_locator.as_deref()
                            .map(wire::ParsedRuntimeLocator2::parse).transpose()?
                            .is_some_and(|locator| {
                                let fields = locator.fields();
                                let route_matches = addr.ip_addrs().any(|ip| fields.ips.contains(ip))
                                    || addr.relay_urls().any(|url| fields.relay.as_deref() == Some(url.as_str()));
                                fields.endpoint == *addr.id.as_bytes()
                                    && (fields.not_before..fields.expires).contains(&wall)
                                    && route_matches
                                    && self.route.remote(&locator).is_ok()
                            });
                    }
                    if current { return Ok(None); }
                    #[cfg(test)]
                    if self.recovery_hold_ordinary_route_lookup { return Ok(None); }
                    RecoveryExchange::BindOrdinaryRoute { slot, pair: route.record_scope, subject }
                } else {
                    RecoveryExchange::ReadOutcome { slot, pair: route.record_scope, subject }
                }
            }
            Use::Prepare => {
                // A route result is only an address candidate. The selected
                // local proposal still proves both scoped holders over TLS.
                let Some(source) = self.repository.direct_recovery_proposal_source(key.scope, wall)? else {
                    return Ok(None);
                };
                if source.outgoing.is_none() { return Ok(None); }
                let paired = source.review_basis()?.zip(self.repository.direct_recovery_review(slot)?)
                    .is_some_and(|(basis, stored)| stored.review == basis.review && stored.paired_current(wall)
                        && source.outgoing.as_ref().is_some_and(|row| row.request() == basis.review.request));
                if paired {
                    RecoveryExchange::Rehearse { scope: key.scope, settings: stamp.settings_generation }
                } else {
                    RecoveryExchange::Propose { scope: key.scope, settings: stamp.settings_generation }
                }
            }
            Use::Continue | Use::ContinueCreator | Use::ReadReturnedMember => return Ok(None),
        };
        Ok(Some(RecoveryTarget { addr, exchange }))
    }
}

fn direction(route: &db::ActiveDirectRoute, publishes: bool) -> usize {
    let local = route.role.index();
    if publishes { local } else { 1 - local }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn note_recovery_network_unavailable(&mut self) {
        if !self.recovery_network_unavailable {
            self.recovery_network_unavailable = true;
            self.catalogue_changes.send_replace(());
        }
    }
}

impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn revoke_room_recovery_dispatches(&mut self, changed: Id) {
        self.lost_member_introductions.revoke(changed);
        let matches = |scope: db::RecoveryScope| {
            matches!(scope, db::RecoveryScope::Room { room, .. } if room == changed)
        };
        self.recovery_route_permits.retain(|key, permit| {
            if matches(key.scope) {
                permit.revoke();
                false
            } else {
                true
            }
        });
        self.recovery_proposal_permits.retain(|scope, permit| {
            if matches(*scope) {
                permit.store(false, Ordering::Release);
                false
            } else {
                true
            }
        });
        self.catalogue_changes.send_replace(());
    }
}
