//! One recovery discovery actor per open account. No account writer, socket
//! or automatic traffic is created by viewing the offline catalogue.
use super::*;
use super::{recovery_topology::topology, runtime::Handle2};
use iroh::{Endpoint, EndpointAddr};
use kilogram_protocol::recovery_direct_v1::{self as direct, Subject};
use kilogram_protocol::recovery_route_v1::{Address, Hint};
use kilogram_transport_iroh::recovery_discovery::{Discovery, Outcome, ResultTicket, Topology};
use std::{
    collections::BTreeMap,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_ACTIVE: usize = db::contacts::MAX_RELATIONSHIPS * 4;
const LOOKUP_DELAY: Duration = Duration::from_secs(15);
const ANNOUNCE_DELAY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct RouteKey {
    pub scope: db::RecoveryScope,
    pub generation: u64,
    pub record: Id,
    pub publishes: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct AuthorityStamp {
    pub settings_generation: u64,
    pub account_instance: Id,
    pub endpoint: Id,
}

#[derive(Clone, Copy)]
pub(in crate::ordered_dialog::runtime2) struct ReadyInstall {
    pub scope: db::RecoveryScope,
    pub stamp: AuthorityStamp,
    pub subject: Subject,
}

pub(in crate::ordered_dialog::runtime2) struct QuiescedInstall(ReadyInstall);

impl QuiescedInstall {
    pub(super) fn ready(self) -> ReadyInstall {
        self.0
    }
}

pub(super) struct RecoveryTarget {
    pub addr: EndpointAddr,
    pub exchange: RecoveryExchange,
}

pub(super) struct QuiescedRoomInstall(db::groups::ReadyHolderCommit);

impl QuiescedRoomInstall {
    pub(super) fn into_ready(self) -> db::groups::ReadyHolderCommit { self.0 }
}

pub(super) enum RecoveryExchange {
    RoomOrdinaryIssuer { scope: db::RecoveryScope, settings: u64 },
    RoomOrdinaryHolder { scope: db::RecoveryScope, settings: u64 },
    RoomMemberIssuerLookup { scope: db::RecoveryScope, settings: u64 },
    RoomMemberResult { scope: db::RecoveryScope, settings: u64 },
    RoomReader { scope: db::RecoveryScope, settings: u64 },
    RoomResume { scope: db::RecoveryScope, settings: u64, for_creator: bool },
    RoomCut { scope: db::RecoveryScope, settings: u64, for_creator: bool },
    Room { scope: db::RecoveryScope, peer: Id, settings: u64, readback: bool },
    ReadOutcome {
        slot: u8,
        pair: Id,
        subject: Subject,
    },
    ReadPrepared { slot: u8, pair: Id, subject: Subject },
    BindOrdinaryRoute { slot: u8, pair: Id, subject: Subject },
    Rehearse { scope: db::RecoveryScope, settings: u64 },
    Propose {
        scope: db::RecoveryScope,
        settings: u64,
    },
}

struct Job {
    due: Instant,
    failures: u8,
    observed: Option<i64>,
    active: Option<(AuthorityStamp, ResultTicket)>,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum PreparationKey {
    Direct(u8),
    Room(Id, Id, Id),
    RoomIntroduction(Id, Id),
}

enum PreparationDial {
    Direct(super::owner_recovery_preparation::PreparationDial),
    Room(super::groups::recovery_policy::RoomCoordinationDial),
    RoomIntroduction(super::groups::recovery_policy::RoomIntroductionDial),
}

#[derive(Default)]
struct AccountDiscovery {
    dht: Discovery,
    topology: Option<Topology>,
    jobs: BTreeMap<RouteKey, Job>,
    current: Option<AuthorityStamp>,
    stopped_after_failure: Option<AuthorityStamp>,
    started: bool,
    readouts: tokio::task::JoinSet<()>,
    active_readouts: BTreeMap<db::RecoveryScope, tokio::task::AbortHandle>,
    preparation: tokio::task::JoinSet<PreparationKey>,
    preparing: BTreeMap<PreparationKey, Instant>,
    prepare_due: Option<Instant>,
}

impl AccountDiscovery {
    async fn dispatch_preparation(&mut self, handle: &Handle2, endpoint: &Endpoint) -> Result<()> {
        let at = Instant::now();
        while let Some(joined) = self.preparation.try_join_next() {
            match joined {
                Ok(slot) => {
                    self.preparing.insert(slot, at + LOOKUP_DELAY);
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.prepare_due = None;
        if !self.preparation.is_empty() { return Ok(()); }
        if handle.recovery_streams.available_permits() == 0 {
            self.prepare_due = Some(at + RETRY_DELAY);
            return Ok(());
        }
        let (direct, rooms, introductions) = handle.call(|owner| {
            let wall = now()?;
            Ok((owner.schedule_recovery_preparations(wall)?, owner.schedule_room_policy_coordination(wall)?,
                owner.schedule_room_introductions(wall)?))
        }).await?;
        let available = direct.into_iter().map(|dial| (PreparationKey::Direct(dial.slot), PreparationDial::Direct(dial)))
            .chain(rooms.into_iter().map(|dial| (
                PreparationKey::Room(
                    dial.hello.proposal.data.room, dial.hello.recipient, dial.hello.action.counterpart(dial.hello.recipient),
                ),
                PreparationDial::Room(dial),
            )))
            .chain(introductions.into_iter().map(|dial| (
                PreparationKey::RoomIntroduction(dial.hello.introductions[0].data.room,
                    dial.hello.introductions[1].data.member),
                PreparationDial::RoomIntroduction(dial),
            )))
            .collect::<BTreeMap<_, _>>();
        self.preparing.retain(|key, due| *due > at || available.contains_key(key));
        self.prepare_due = available.keys().filter_map(|key| self.preparing.get(key).copied()).min();
        let Some((key, dial)) = available.into_iter().filter(|(key, _)| {
            self.preparing.get(key).is_none_or(|due| *due <= at)
        }).min_by_key(|(key, _)| self.preparing.get(key).copied()) else {
            return Ok(());
        };
        self.prepare_due = None;
        let permit = handle.recovery_streams.clone().try_acquire_owned()?;
        let handle = handle.clone();
        let endpoint = endpoint.clone();
        self.preparation.spawn(async move {
            let _permit = permit;
            let address = match &dial {
                PreparationDial::Direct(candidate) => candidate.remote.clone(),
                PreparationDial::Room(candidate) => candidate.address.clone(),
                PreparationDial::RoomIntroduction(candidate) => candidate.address.clone(),
            };
            if let Ok(Ok(connection)) = tokio::time::timeout(
                Duration::from_secs(8),
                endpoint.connect(address, direct::ALPN),
            ).await {
                let _connection = super::runtime::CloseOnFailure(connection.clone(), true);
                let turn = super::recovery_readout::StreamTurn::bounded();
                let local = *endpoint.id().as_bytes();
                match dial {
                    PreparationDial::Direct(candidate) => {
                        let _ = tokio::time::timeout_at(
                            turn.0.deadline(), super::recovery_preparation::prepare_on_connection(
                                &handle, &connection, candidate.authorization, local, &turn.0,
                            )
                        ).await;
                    }
                    PreparationDial::Room(candidate) => {
                        let _ = tokio::time::timeout_at(
                            turn.0.deadline(), super::room_policy_coordination_stream::start(
                                &handle, &connection, candidate, local, &turn.0,
                            )
                        ).await;
                    }
                    PreparationDial::RoomIntroduction(candidate) => {
                        if now().is_ok_and(|wall| wall < candidate.expires) {
                            let _ = tokio::time::timeout_at(
                                turn.0.deadline(), super::room_preparation_stream::start(
                                    &handle, &connection, candidate.hello, local, &turn.0,
                                )
                            ).await;
                        }
                    }
                }
            }
            key
        });
        Ok(())
    }

    fn next_deadline(&self) -> Option<Instant> {
        let capacity = self.jobs.values().filter(|job| job.active.is_some()).count() < 2;
        self.jobs.values().filter_map(|job| match &job.active {
            Some((_, ticket)) => Some(ticket.deadline().into_std()),
            None => capacity.then_some(job.due),
        }).chain(self.prepare_due).min()
    }

    fn stop(&mut self) {
        self.jobs.clear();
        self.current = None;
        self.dht.stop();
        self.started = false;
        self.readouts.abort_all();
        self.active_readouts.clear();
    }

    fn collect(&mut self, now: Instant) -> Vec<(RouteKey, AuthorityStamp, Hint)> {
        let mut hints = Vec::new();
        for (&key, job) in &mut self.jobs {
            let Some((stamp, ticket)) = job.active.as_mut() else {
                continue;
            };
            match self.dht.poll(ticket) {
                Ok(None) => continue,
                Ok(Some(outcome)) => {
                    #[cfg(test)]
                    {
                        let label = match &outcome {
                            Outcome::Found { .. } => "found",
                            Outcome::NoVerifiedHint => "no_hint",
                            Outcome::ObservedSequence(_) => "sequence_observed",
                            Outcome::Published { .. } => "published",
                        };
                        println!(
                            "RECOVERY_SUCCESSOR_DISCOVERY generation={} result={label}",
                            key.generation
                        );
                    }
                    job.failures = 0;
                    job.due = now
                        + if key.publishes {
                            ANNOUNCE_DELAY
                        } else {
                            LOOKUP_DELAY
                        };
                    if let Outcome::ObservedSequence(sequence) = outcome {
                        job.observed = Some(sequence);
                        job.due = now + Duration::from_secs(60);
                    } else if let Outcome::Found { hint, .. } = outcome {
                        hints.push((key, *stamp, hint));
                    }
                }
                Err(_) => {
                    #[cfg(test)]
                    {
                        println!(
                            "RECOVERY_SUCCESSOR_DISCOVERY generation={} operation={} failed=true",
                            key.generation,
                            if key.publishes { "publish" } else { "lookup" }
                        );
                    }
                    let backoff = 15 * (1 << job.failures.min(4));
                    job.due = now + Duration::from_secs(backoff);
                    job.failures = job.failures.saturating_add(1);
                }
            }
            job.active = None;
        }
        hints
    }

    async fn dispatch(
        &mut self,
        handle: &Handle2,
        now: Instant,
        mode: &kilogram_transport_iroh::ordered2::FreshRoute2,
        endpoint: &Endpoint,
        instance: Id,
        stop: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let endpoint_id = *endpoint.id().as_bytes();
        while self.readouts.try_join_next().is_some() {}
        self.active_readouts.retain(|_, task| !task.is_finished());
        let (stamp, jobs) = handle
            .call(move |owner| owner.recovery_network_roster(instance, endpoint_id))
            .await?;
        ensure!(
            jobs.len() <= MAX_ACTIVE,
            "Слишком много направлений восстановления"
        );
        let Some(stamp) = stamp.filter(|_| !jobs.is_empty()) else {
            self.stop();
            return Ok(());
        };
        if self.stopped_after_failure == Some(stamp) {
            return Ok(());
        }
        if self.current != Some(stamp) {
            self.jobs.clear();
            self.readouts.abort_all();
            self.active_readouts.clear();
            self.current = Some(stamp);
        }
        if let Some(ready) = handle
            .call(move |owner| owner.pending_direct_install(stamp))
            .await?
        {
            #[cfg(test)]
            println!("RECOVERY_SUCCESSOR_INSTALL phase=ready");
            // Both retained Prepared proofs already retired the old publisher
            // in the roster. Stop the one SDK instance and prove its socket
            // released before asking the serial Owner to change lanes.
            self.stop();
            self.current = Some(stamp);
            tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return Ok(()),
                result = self.dht.wait_stopped() => result?,
            }
            handle
                .call(move |owner| owner.install_direct_after_quiescence(QuiescedInstall(ready)))
                .await?;
            #[cfg(test)]
            println!("RECOVERY_SUCCESSOR_INSTALL phase=returned");
            return Ok(());
        }
        if let Some(ready) = handle.call(move |owner| owner.pending_room_install(stamp)).await? {
            self.stop();
            self.current = Some(stamp);
            tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return Ok(()),
                result = self.dht.wait_stopped() => result?,
            }
            handle.call(move |owner| owner.install_room_after_quiescence(stamp, QuiescedRoomInstall(ready))).await?;
            return Ok(());
        }
        if self.topology.is_none() {
            self.topology = tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return Ok(()),
                result = topology(mode) => result?,
            };
        }
        let topology = self
            .topology
            .as_ref()
            .context("Сетевой поиск недоступен в этом режиме")?;
        if !self.dht.running() {
            if self.started {
                anyhow::bail!("Сетевой поиск остановился");
            }
            // Recheck the same permission after address resolution before
            // opening sockets. A failed drain prevents replacement by start.
            tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return Ok(()),
                result = self.dht.wait_stopped() => result?,
            }
            if !handle
                .call(move |owner| owner.recovery_network_stamp_current(stamp))
                .await?
            {
                self.stop();
                return Ok(());
            }
            self.dht.start(topology, mode)?;
            self.started = true;
        }
        self.jobs.retain(|key, _| jobs.contains(key));
        for key in jobs {
            self.jobs.entry(key).or_insert(Job {
                due: now,
                failures: 0,
                observed: None,
                active: None,
            });
        }
        for (key, stamp, hint) in self.collect(now) {
            if self.active_readouts.contains_key(&key.scope) {
                continue;
            }
            let Ok(permit) = handle.recovery_streams.clone().try_acquire_owned() else {
                break;
            };
            let bind_hint = (matches!(key.scope, db::RecoveryScope::Direct { .. })
                && hint.purpose == kilogram_protocol::recovery_route_v1::Use::ReadOutcome)
                .then(|| hint.clone());
            if let Some(target) = handle
                .call(move |owner| owner.observe_recovery_route(stamp, key, hint))
                .await?
            {
                let handle = handle.clone();
                let endpoint = endpoint.clone();
                let task = self.readouts.spawn(async move {
                    let _permit = permit;
                    let result = tokio::time::timeout(
                        Duration::from_secs(8),
                        endpoint.connect(target.addr, direct::ALPN),
                    ).await;
                    #[cfg(test)]
                    if matches!(&target.exchange, RecoveryExchange::Propose { .. }) {
                        let state = match &result {
                            Ok(Ok(_)) => "connected",
                            Ok(Err(error)) => recovery_connect_error(error),
                            Err(_) => "deadline",
                        };
                        println!("RECOVERY_INITIAL_PROPOSAL dial={state}");
                    }
                    #[cfg(test)]
                    {
                        let phase = match &target.exchange {
                            RecoveryExchange::RoomOrdinaryHolder { .. } => Some("candidate_dial_holder"),
                            RecoveryExchange::RoomMemberIssuerLookup { .. } => Some("holder_dial_issuer"),
                            RecoveryExchange::RoomOrdinaryIssuer { .. } => Some("candidate_dial_issuer"),
                            RecoveryExchange::RoomMemberResult { .. } => Some("candidate_dial_readback"),
                            _ => None,
                        };
                        if let Some(phase) = phase {
                            println!("RETURNED_ROOM_MEMBER phase={phase} accepted={}", matches!(&result, Ok(Ok(_))));
                        }
                    }
                    if let Ok(Ok(connection)) = result {
                        let connection_guard = super::runtime::CloseOnFailure(connection.clone(), true);
                        let dial_endpoint = endpoint.clone();
                        let endpoint = *endpoint.id().as_bytes();
                        match target.exchange {
                            RecoveryExchange::RoomOrdinaryHolder { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let result = tokio::time::timeout_at(turn.0.deadline(), super::room_member_issuer_probe_stream::read_introduction(
                                    &handle, &connection, scope, settings, endpoint, &turn.0,
                                )).await;
                                connection.close(0u32.into(), b"room introduction completed");
                                drop(turn);
                                if let Ok(Ok(Some(address))) = result
                                    && handle.call(move |owner| owner.recovery_network_stamp_current(stamp)).await.is_ok_and(|ready| ready)
                                    && let Ok(Ok(issuer)) = tokio::time::timeout(Duration::from_secs(8),
                                        dial_endpoint.connect(address, direct::ALPN)).await
                                {
                                    let _issuer = super::runtime::CloseOnFailure(issuer.clone(), true);
                                    let turn = super::recovery_readout::StreamTurn::bounded();
                                    let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_member_issuer_probe_stream::propose_on_issuer(
                                        &handle, &issuer, scope, settings, endpoint, &turn.0,
                                    )).await;
                                }
                            }
                            RecoveryExchange::RoomMemberResult { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_member_result_stream::start(
                                    &handle, &connection, scope, settings, endpoint, &turn.0,
                                )).await;
                            }
                            RecoveryExchange::RoomMemberIssuerLookup { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_member_issuer_address_stream::start(
                                    &handle, &connection, scope, settings, endpoint, &turn.0,
                                )).await;
                            }
                            RecoveryExchange::RoomOrdinaryIssuer { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_member_issuer_probe_stream::propose_on_issuer(
                                    &handle, &connection, scope, settings, endpoint, &turn.0,
                                )).await;
                            }
                            RecoveryExchange::RoomResume { scope, settings, for_creator } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_resume_stream::start(
                                    &handle, &connection, scope, settings, for_creator, endpoint, &turn.0,
                                )).await;
                            }
                            RecoveryExchange::RoomCut { scope, settings, for_creator } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_cut_stream::start(
                                    &handle, &connection, scope, settings, for_creator, endpoint, &turn.0,
                                )).await;
                            }
                            RecoveryExchange::RoomReader { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_reader_stream::start(
                                    &handle, &connection, scope, settings, endpoint, &turn.0,
                                )).await;
                            }
                            RecoveryExchange::Room { scope, peer, settings, readback } => {
                                let exact = handle.call(move |owner| owner.may_start_room_recovery(scope, peer, super::now()?)).await;
                                if exact.is_ok_and(|ready| ready) {
                                    let turn = super::recovery_readout::StreamTurn::bounded();
                                    if readback {
                                        let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_creator_readback_stream::start(
                                            &handle, &connection, scope, settings, endpoint, &turn.0,
                                        )).await;
                                    } else {
                                        let _ = tokio::time::timeout_at(turn.0.deadline(), super::room_candidate_proposal_stream::start(
                                            &handle, &connection, scope, settings, endpoint, &turn.0,
                                        )).await;
                                    }
                                }
                            }
                            RecoveryExchange::ReadOutcome {
                                slot,
                                pair,
                                subject,
                            } => {
                                let result = super::recovery_readout::read(
                                    &handle,
                                    &connection,
                                    endpoint,
                                    slot,
                                    pair,
                                    subject,
                                    direct::Action::ReconcileOutcome,
                                )
                                .await;
                                #[cfg(test)]
                                println!(
                                    "RECOVERY_SUCCESSOR_READBACK role={} ok={}",
                                    subject.role.index(),
                                    result.is_ok()
                                );
                                let _ = result;
                            }
                            RecoveryExchange::ReadPrepared { slot, pair, subject } => {
                                let _ = super::recovery_readout::read(&handle, &connection, endpoint, slot, pair, subject, direct::Action::ReadOutcome).await;
                            }
                            RecoveryExchange::BindOrdinaryRoute { slot, pair, subject } => {
                                let retry_handle = handle.clone();
                                let recheck = async move || {
                                    let Some(hint) = bind_hint else { return Ok(None); };
                                    let current = retry_handle.call(move |owner| {
                                        owner.observe_recovery_route(stamp, key, hint)
                                    }).await?;
                                    Ok(current.and_then(|target| match target.exchange {
                                        RecoveryExchange::BindOrdinaryRoute {
                                            slot: current_slot, pair: current_pair, subject: current_subject,
                                        } if (current_slot, current_pair, current_subject) == (slot, pair, subject) => Some(target.addr),
                                        _ => None,
                                    }))
                                };
                                let _ = super::recovery_bind::read_with_retry(
                                    &handle, &dial_endpoint, connection_guard, slot, pair, subject, recheck,
                                ).await;
                            }
                            RecoveryExchange::Rehearse { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _result = tokio::time::timeout_at(turn.0.deadline(),
                                    super::recovery_rehearsal::start(&handle, &connection, scope, settings, endpoint, &turn.0)).await;
                                #[cfg(test)]
                                {
                                    let phase = match &_result { Ok(Ok(_)) => "finished", Ok(Err(_)) => "refused", Err(_) => "deadline" };
                                    if let db::RecoveryScope::Direct { slot, .. } = scope {
                                        println!("RECOVERY_NATIVE_REHEARSAL_TURN slot={slot} outcome={phase}");
                                    }
                                }
                            }
                            RecoveryExchange::Propose { scope, settings } => {
                                let turn = super::recovery_readout::StreamTurn::bounded();
                                let _result = tokio::time::timeout_at(
                                    turn.0.deadline(),
                                    super::recovery_proposal::send_proposal(
                                        &handle,
                                        &connection,
                                        scope,
                                        settings,
                                        endpoint,
                                        &turn.0,
                                    ),
                                )
                                .await;
                                #[cfg(test)]
                                {
                                    let state = match &_result { Ok(Ok(_)) => "accepted", Ok(Err(_)) => "refused", Err(_) => "timeout" };
                                    println!("RECOVERY_INITIAL_PROPOSAL exchange={state}");
                                }
                            }
                        }
                    }
                });
                self.active_readouts.insert(key.scope, task);
            }
        }
        if !self.dht.running() {
            anyhow::bail!("Сетевой поиск остановился");
        }
        let in_flight = self
            .jobs
            .values()
            .filter(|job| job.active.is_some())
            .count();
        if in_flight >= 2 {
            return Ok(());
        }
        let Some((key, job)) = self
            .jobs
            .iter_mut()
            .filter(|(_, job)| job.active.is_none() && job.due <= now)
            .min_by_key(|(_, job)| job.due)
        else {
            return Ok(());
        };
        let key = *key;
        if !self.dht.can_submit(key.publishes) {
            job.due = now + RETRY_DELAY;
            return Ok(());
        }
        let observed = job.observed;
        let address = if !key.publishes {
            None
        } else if mode.is_internet() {
            Some(Address::Relay(kilogram_protocol::groups_v1::Limited::new(
                mode.base()
                    .relay
                    .as_ref()
                    .context("Адрес ретранслятора недоступен")?
                    .as_bytes()
                    .to_vec(),
            )?))
        } else {
            let advertised = mode.advertisement(endpoint)?;
            let sockets: Vec<_> = advertised
                .ip_addrs()
                .filter(|addr| addr.ip().is_loopback())
                .take(2)
                .copied()
                .collect();
            if sockets.is_empty() {
                job.due = now + RETRY_DELAY;
                return Ok(());
            }
            Some(Address::Ip(kilogram_protocol::groups_v1::Limited::new(
                sockets,
            )?))
        };
        let work = handle
            .call(move |owner| owner.authorize_recovery_network_work(stamp, key, address, observed))
            .await?;
        job.due = now + LOOKUP_DELAY;
        if let Some((work, permit)) = work {
            job.active = Some((stamp, self.dht.submit_guarded(work, permit)?));
        }
        Ok(())
    }
}

#[cfg(test)]
fn recovery_connect_error(error: &iroh::endpoint::ConnectError) -> &'static str {
    use iroh::endpoint::{ConnectError, ConnectWithOptsError, ConnectingError, ConnectionError};
    match error {
        ConnectError::Connect { source, .. } => match source {
            ConnectWithOptsError::NoAddress { .. } => "no-address",
            ConnectWithOptsError::EndpointClosed { .. } => "endpoint-closed",
            ConnectWithOptsError::SelfConnect { .. } => "self-connect",
            ConnectWithOptsError::Noq { .. } => "quic-connect-refused",
            _ => "connect-refused",
        },
        ConnectError::Connecting { source: ConnectingError::HandshakeFailure { .. }, .. } => "handshake-authentication",
        ConnectError::Connection { source, .. } | ConnectError::Connecting {
            source: ConnectingError::ConnectionError { source, .. }, ..
        } => match source {
            ConnectionError::TransportError(_) => "quic-transport",
            ConnectionError::ConnectionClosed(_) => "peer-transport-close",
            ConnectionError::ApplicationClosed(_) => "peer-application-close",
            ConnectionError::LocallyClosed => "local-close",
            ConnectionError::TimedOut => "quic-timeout",
            ConnectionError::Reset => "quic-reset",
            _ => "quic-other",
        },
        _ => "handshake-other",
    }
}

pub(super) async fn run(
    handle: Handle2,
    mode: kilogram_transport_iroh::ordered2::FreshRoute2,
    endpoint: Endpoint,
    instance: Id,
    stop: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    AccountDiscovery::default()
        .run(handle, mode, endpoint, instance, stop)
        .await
}

#[cfg(test)]
pub(super) async fn run_isolated(
    handle: Handle2,
    mode: kilogram_transport_iroh::ordered2::FreshRoute2,
    endpoint: Endpoint,
    instance: Id,
    stop: tokio::sync::watch::Receiver<bool>,
    topology: Topology,
) -> Result<()> {
    ensure!(
        matches!(topology, Topology::Isolated { .. }),
        "fixture requires local DHT"
    );
    AccountDiscovery {
        topology: Some(topology),
        ..Default::default()
    }
    .run(handle, mode, endpoint, instance, stop)
    .await
}

impl AccountDiscovery {
    async fn run(
        mut self,
        handle: Handle2,
        mode: kilogram_transport_iroh::ordered2::FreshRoute2,
        endpoint: Endpoint,
        instance: Id,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let mut changes = handle.catalogue_changes.subscribe();
        let mut deadline = Some(Instant::now());
        loop {
            tokio::select! {
                biased;
                _ = stop.wait_for(|value| *value) => break,
                change = changes.changed() => if change.is_err() { break; },
                _ = self.dht.completed() => {},
                _ = self.readouts.join_next(), if !self.readouts.is_empty() => {},
                finished = self.preparation.join_next(), if !self.preparation.is_empty() => {
                    if let Some(Ok(slot)) = finished {
                        self.preparing.insert(slot, Instant::now() + LOOKUP_DELAY);
                    }
                }
                _ = owner_idle::wait_until(deadline) => {},
            }
            if handle.stop.load(Ordering::Acquire) {
                break;
            }
            if self.dispatch_preparation(&handle, &endpoint).await.is_err() {
                self.prepare_due = Some(Instant::now() + RETRY_DELAY);
            }
            if self
                .dispatch(
                    &handle,
                    Instant::now(),
                    &mode,
                    &endpoint,
                    instance,
                    &mut stop,
                )
                .await
                .is_err()
            {
                let failed = self.current;
                self.stop();
                self.stopped_after_failure = failed;
                // The Owner receives only stable failure status. No locator or
                // discovery record is carried in this event.
                let _ = handle
                    .call(|owner| {
                        owner.note_recovery_network_unavailable();
                        Ok(())
                    })
                    .await;
            }
            deadline = self.next_deadline();
        }
        self.stop();
        self.preparation.abort_all();
        while self.preparation.join_next().await.is_some() {}
        while self.readouts.join_next().await.is_some() {}
        self.dht.wait_stopped().await
    }
}

#[cfg(test)]
#[test]
fn discovery_parks_without_work_and_keeps_real_deadlines() {
    let mut discovery = AccountDiscovery::default();
    assert_eq!(discovery.next_deadline(), None);
    let at = Instant::now();
    discovery.prepare_due = Some(at + LOOKUP_DELAY);
    let key = RouteKey {
        scope: db::RecoveryScope::Direct { slot: 0, pair: [1; 32], generation: 1 },
        generation: 1,
        record: [2; 32],
        publishes: false,
    };
    discovery.jobs.insert(key, Job {
        due: at + ANNOUNCE_DELAY, failures: 0, observed: None, active: None,
    });
    assert_eq!(discovery.next_deadline(), Some(at + LOOKUP_DELAY));
    discovery.prepare_due = None;
    assert_eq!(discovery.next_deadline(), Some(at + ANNOUNCE_DELAY));
    discovery.stop();
    assert_eq!(discovery.next_deadline(), None);
}
