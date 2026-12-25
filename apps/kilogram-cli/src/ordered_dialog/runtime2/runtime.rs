//! Bounded two-process transport and authenticated IPC adapter for Owner2.
use super::diagnostics::{Counters, DialStage, Event};
use super::*;
use admission::Link2;
use discovery::AdmissionPermit2;
use iroh::{
    Endpoint,
    endpoint::{Connection, IncomingAddr},
};
use kilogram_runtime_ipc::lab_diagnostics::{Kind as DiagnosticKind, Sink as DiagnosticSink};
use kilogram_runtime_ipc::ordered2::{
    DiscoveryStatus2, DiscoveryView2, HISTORY_ANCHOR_OPCODE, HISTORY_FOLLOW_OPCODE,
    HISTORY_POSITION_REPLY_CAP, LanDiscovery2,
};
use kilogram_runtime_ipc::{RuntimeIpcCommand, RuntimeIpcResponse, RuntimeIpcServer};
use kilogram_transport_iroh::ordered2 as transport;
use kilogram_protocol::attachments_v1 as file_wire;
use network::{AckProgress2, Dispatch2, PrefixPlan2};
use owner::{Owner2, ScopedTextTurn};
use std::{
    net::IpAddr,
    path::Path,
    sync::{
        Arc,
        atomic::Ordering,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc, oneshot};

#[path = "link_events.rs"]
mod link_events;

pub(super) type Job2 = Box<dyn FnOnce(&mut Owner2) + Send>;
#[derive(Clone)]
pub(super) struct Handle2 {
    sender: mpsc::Sender<Job2>,
    file_sender: mpsc::Sender<Job2>,
    pub(super) stop: owner_idle::Stop,
    finished: tokio::sync::watch::Receiver<()>,
    #[cfg(test)]
    idle_probe: tokio::sync::broadcast::Sender<Option<Instant>>,
    #[cfg(test)]
    committed: tokio::sync::watch::Sender<()>,
    pub(super) resources: Arc<resources::Resources2>,
    // A local hint only. Never forward a vault-wide change to a peer.
    pub(super) stored: tokio::sync::watch::Sender<()>,
    pub(super) catalogue_changes: tokio::sync::watch::Sender<()>,
    transport_changes: [tokio::sync::watch::Sender<()>; MAX_CONTEXTS],
    direct_text_ready: [tokio::sync::watch::Sender<u64>; MAX_CONTEXTS],
    pub(super) diagnostics: Arc<Counters>,
    pub(super) file_pull: Arc<Semaphore>,
    pub(super) file_serve: Arc<Semaphore>,
    pub(super) group_turn: Arc<Semaphore>,
    pub(super) recovery_streams: Arc<Semaphore>,
}
impl Handle2 {
    pub(super) async fn finished(&self) {
        let mut finished = self.finished.clone();
        let _ = finished.changed().await;
    }

    pub async fn call<T: Send + 'static, F: FnOnce(&mut Owner2) -> Result<T> + Send + 'static>(
        &self,
        f: F,
    ) -> Result<T> {
        self.call_on(&self.sender, f).await
    }

    pub(super) async fn call_file<T: Send + 'static, F: FnOnce(&mut Owner2) -> Result<T> + Send + 'static>(
        &self,
        f: F,
    ) -> Result<T> {
        self.call_on(&self.file_sender, f).await
    }

    async fn call_on<T: Send + 'static, F: FnOnce(&mut Owner2) -> Result<T> + Send + 'static>(
        &self,
        sender: &mpsc::Sender<Job2>,
        f: F,
    ) -> Result<T> {
        let submit = timing::span(timing::Metric::MailboxSubmit);
        let permit = sender.reserve().await.context("owner stopped")?;
        drop(submit);
        let queued = timing::instant();
        let (tx, rx) = oneshot::channel();
        self.resources.observed_mailbox(
            self.sender.max_capacity() - self.sender.capacity()
                + self.file_sender.max_capacity() - self.file_sender.capacity(),
        );
        permit.send(Box::new(move |owner| {
            timing::record(timing::Metric::MailboxQueue, queued);
            let _timing = timing::span(timing::Metric::OwnerJob);
            let generation = owner.repository.generation();
            let result = f(owner);
            if tx.send(result).is_ok()
                && matches!(owner.scoped_text_turn, Some(ScopedTextTurn::Send(_)))
                && owner.repository.generation() != generation
            {
                // A durable enqueue wakes the caller. Give it a scheduling
                // opportunity before this thread starts the native send turn.
                std::thread::yield_now();
            }
        }));
        rx.await.context("owner response cancelled")?
    }
}
pub(super) fn owner_thread(mut owner: Owner2) -> Result<(Handle2, std::thread::JoinHandle<()>)> {
    const FILE_INBOX: usize = 2;
    const OWNER_INBOX: usize = 16;
    const INTERACTIVE_TURNS: u8 = 3;
    let (sender, mut receiver) = mpsc::channel::<Job2>(OWNER_INBOX - FILE_INBOX);
    let (file_sender, mut file_receiver) = mpsc::channel::<Job2>(FILE_INBOX);
    let stop = owner.stop.clone();
    let waiter = owner_idle::Waiter::new();
    owner.window.bind_owner(waiter.waker.clone());
    let (stored, _) = tokio::sync::watch::channel(());
    #[cfg(test)]
    let (committed, _) = tokio::sync::watch::channel(());
    let (lifetime, finished) = tokio::sync::watch::channel(());
    #[cfg(test)]
    let (idle_probe, _) = tokio::sync::broadcast::channel(16);
    owner.resources.bind_mailbox([&sender, &file_sender]);
    let handle = Handle2 {
        sender,
        file_sender,
        stop: owner_idle::Stop::new(stop.clone(), waiter.waker.clone()),
        finished,
        #[cfg(test)]
        idle_probe: idle_probe.clone(),
        #[cfg(test)]
        committed: committed.clone(),
        resources: owner.resources.clone(),
        transport_changes: owner.transport_changes.clone(),
        direct_text_ready: owner.direct_text_ready.clone(),
        stored: stored.clone(),
        catalogue_changes: owner.catalogue_changes.clone(),
        diagnostics: owner.diagnostics.clone(),
        file_pull: Arc::new(Semaphore::new(1)),
        file_serve: Arc::new(Semaphore::new(1)),
        group_turn: Arc::new(Semaphore::new(1)),
        recovery_streams: Arc::new(Semaphore::new(2)),
    };
    let join = std::thread::Builder::new()
        .name("kilogram-od2-owner".into())
        .spawn(move || {
            // Drop on return or unwind releases both account and legacy IPC waiters.
            let _lifetime = lifetime;
            let mut cx = std::task::Context::from_waker(&waiter.waker);
            let mut sweep = owner_idle::Sweep::default();
            let mut next = 0;
            let mut used_text_turn = false;
            let mut scan = true;
            let mut last_contexts = 0;
            let mut last_leases = [None; MAX_CONTEXTS];
            let mut interactive_turns = 0u8;
            let mut receive_turn = [false; MAX_CONTEXTS];
            let mut retry_at = [None; MAX_CONTEXTS];
            let mut last_error: [Option<String>; MAX_CONTEXTS] = std::array::from_fn(|_| None);
            while !stop.load(Ordering::Acquire) {
                owner.expire_public_import();
                let before = owner.repository.generation();
                owner.direct_only_change = None;
                let turn_start = Instant::now();
                owner.expire_lan_candidates(turn_start);
                owner.search.expire(Instant::now());
                owner.conversation_files.expire(Instant::now());
                let mut job_taken = false;
                // Text and control need room even when both file directions are
                // busy. An available file still gets a turn after at most three
                // interactive jobs, through the same Owner and commit gate.
                match owner_idle::poll_job(
                    &mut receiver,
                    &mut file_receiver,
                    interactive_turns >= INTERACTIVE_TURNS,
                    &mut cx,
                ) {
                    std::task::Poll::Ready(Some((job, interactive))) => {
                        interactive_turns = if interactive {
                            interactive_turns.saturating_add(1).min(INTERACTIVE_TURNS)
                        } else {
                            0
                        };
                        job(&mut owner);
                        job_taken = true;
                    }
                    std::task::Poll::Ready(None) => break,
                    std::task::Poll::Pending => {}
                }
                if owner.repository.requires_reopen() {
                    owner.needs_reopen = true;
                }
                scan |= owner.needs_reopen;
                if owner.needs_reopen
                    && let Err(e) = owner.recover()
                {
                    eprintln!("od2_recovery_failed {e:#}");
                    stop.store(true, Ordering::Release);
                    break;
                }
                let mut worked = owner.poll_file_io_with(&mut cx);
                let active = !owner.enabled.is_empty()
                    && (!owner.repository.is_contacts() || owner.account_network_requested);
                let contexts = if active { owner.enabled.len() } else { 0 };
                let mut priority = false;
                // A read-only job can arrive while a quiet sweep is in flight.
                // Drain both inboxes, but do not restart every lane on reads.
                let leases = std::array::from_fn(|i| owner.leases[i].as_ref().map(|l| l.generation));
                scan |= owner.window.take_release() || worked || last_contexts != contexts
                    || last_leases != leases || owner.repository.generation() != before
                    || owner.scoped_text_turn.is_some()
                    || owner.enabled.iter().take(contexts).any(|&c| {
                        retry_at[context_index(c)].is_some_and(|at| at <= turn_start)
                    });
                last_leases = leases;
                last_contexts = contexts;
                if active && scan {
                    // A just-admitted scoped text can use one send or receive turn
                    // before the next ordinary turn. Every lane still has its turn.
                    let immediate = if used_text_turn {
                        None
                    } else {
                        owner.scoped_text_turn.take().filter(|turn| {
                            let context = turn.context();
                            owner.enabled.contains(&context)
                                && retry_at[context_index(context)].is_none_or(|at| Instant::now() >= at)
                        })
                    };
                    let c = immediate.map(ScopedTextTurn::context).unwrap_or_else(|| {
                        let c = owner.enabled[next % owner.enabled.len()];
                        next = (next + 1) % owner.enabled.len();
                        c
                    });
                    used_text_turn = immediate.is_some();
                    priority = used_text_turn;
                    let retry = &mut retry_at[context_index(c)];
                    if retry.is_none_or(|at| Instant::now() >= at) {
                        // A deferred lane must get both directions after its
                        // retry, even if its other turn was previously skipped.
                        worked |= retry.take().is_some();
                        let generation = owner.repository.generation();
                        // Empty turns use poison-checked authenticated root/ledger counters.
                        // Nonempty work still loads its installed snapshot and checks phase,
                        // current policy/time/provider/lease before the closed commit gate.
                        let receive = match immediate {
                            Some(ScopedTextTurn::Receive(_)) => true,
                            Some(ScopedTextTurn::Send(_)) => false,
                            None => receive_turn[context_index(c)],
                        };
                        let result = if receive {
                            owner.drain(c)
                        } else {
                            owner.materialize(c)
                        };
                        if !used_text_turn {
                            receive_turn[context_index(c)] = !receive_turn[context_index(c)];
                        }
                        match result {
                            Ok(v) => {
                                worked |= v;
                                last_error[context_index(c)] = None;
                            }
                            Err(error) => {
                                let message = format!("{error:#}").chars().take(512).collect::<String>();
                                if last_error[context_index(c)].as_ref() != Some(&message) {
                                    eprintln!("od2_context_wait context={c} {message}");
                                    last_error[context_index(c)] = Some(message);
                                }
                                *retry = Some(Instant::now() + Duration::from_millis(100));
                            }
                        }
                        if owner.needs_reopen
                            && let Err(e) = owner.recover()
                        {
                            eprintln!("od2_recovery_failed {e:#}");
                            stop.store(true, Ordering::Release);
                            break;
                        }
                        // Retiring a superseded request can advance the durable
                        // queue even when no packet was produced.
                        worked |= generation != owner.repository.generation();
                    }
                }
                let after = owner.repository.generation();
                if after != before {
                    worked = true;
                    #[cfg(test)]
                    committed.send_replace(());
                    // Skip the file/room wake only for an unbroken run of Direct writes.
                    if owner.direct_only_change != Some((before, after)) {
                        stored.send_replace(());
                    }
                }
                if scan {
                    scan = !sweep.idle(contexts, worked, priority);
                }
                if !scan && !job_taken {
                    let retry = owner.enabled.iter().take(contexts)
                        .filter_map(|&c| retry_at[context_index(c)]).min();
                    let deadline = [
                        retry,
                        owner.public_import.as_ref().map(|p| p.deadline),
                        owner.search.deadline(),
                        owner.conversation_files.deadline(),
                        owner.lan_candidate_deadline(turn_start),
                    ].into_iter().flatten().min();
                    let _idle = timing::span(timing::Metric::OwnerIdle);
                    #[cfg(test)]
                    let _ = idle_probe.send(deadline);
                    waiter.wait(deadline);
                } else if worked || job_taken {
                    std::thread::yield_now();
                }
            }
            owner.withdraw_lan_discovery();
            owner.invalidate();
            owner.finish_files();
        })
        .context("spawn OD2 owner")?;
    Ok((handle, join))
}
async fn read_round(
    connection: &Connection,
) -> Result<(iroh::endpoint::SendStream, wire::ParsedFrame2)> {
    let _timing = timing::span(timing::Metric::ReadRound);
    let (send, mut receive) = connection.accept_bi().await?;
    let frame = read_data(connection, &mut receive).await?;
    // Retain only the response half; EOF of the input is required by the decoder.
    send.set_priority(0)?;
    Ok((send, frame))
}
async fn read_data(connection: &Connection, receive: &mut iroh::endpoint::RecvStream) -> Result<wire::ParsedFrame2> {
    if group_transfer::supports_files(connection) {
        let mut lane = [0];
        receive.read_exact(&mut lane).await?;
        ensure!(lane == [0], "Expected Ordered Dialog lane");
    }
    transport::read(receive).await
}

async fn write_data_prefix(connection: &Connection, send: &mut iroh::endpoint::SendStream) -> Result<()> {
    if group_transfer::supports_files(connection) { send.write_all(&[0]).await?; }
    Ok(())
}
#[cfg(all(test, feature = "verification-scoped-fixture"))]
fn mark_response(frame: &wire::ParsedFrame2, stage: usize) {
    let labels = match frame.body().kind() {
        wire::FrameKind::Complete => ["complete_out", "complete_in", "complete_verified"],
        wire::FrameKind::AckBatch => {
            if frame.body().value().fields(8).is_ok_and(|f| f[6].list().is_ok_and(|v| !v.is_empty())) {
                ["receipt_out", "receipt_in", "receipt_verified"]
            } else {
                ["empty_out", "empty_in", "empty_verified"]
            }
        }
        _ => return,
    };
    db::direct_probe::mark(labels[stage]);
}
async fn rpc(connection: &Connection, dispatch: Dispatch2) -> Result<wire::ParsedFrame2> {
    let _timing = timing::span(timing::Metric::Rpc);
    tokio::time::timeout(Duration::from_secs(15), async {
        let evidence = ack_evidence(&dispatch.frame)?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if !evidence.is_empty() || dispatch.frame.body().kind() == wire::FrameKind::AckQuery {
            eprintln!("ack_trace_send c={} kind={:?} ids={:?}", dispatch.c, dispatch.frame.body().kind(), evidence.iter().map(|id| hex(id)).collect::<Vec<_>>());
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        hooks::scoped_receipts::before_write(&dispatch.frame, &evidence).await?;
        hooks::transport_barrier(dispatch.c, dispatch.frame.body().kind(), &evidence).await?;
        dispatch.check(connection)?;
        let request = dispatch.frame.request();
        let (mut send, mut receive) = connection.open_bi().await?;
        dispatch.check(connection)?;
        write_data_prefix(connection, &mut send).await?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if dispatch.frame.body().kind() == wire::FrameKind::Deliver {
            db::direct_probe::mark("write");
        } else {
            mark_response(&dispatch.frame, 0);
        }
        transport::write(&mut send, &dispatch.frame).await?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if !evidence.is_empty() {
            eprintln!("ack_trace_written c={} ids={:?}", dispatch.c, evidence.iter().map(|id| hex(id)).collect::<Vec<_>>());
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if dispatch.frame.body().kind() == wire::FrameKind::Ready {
            eprintln!("ack_trace_ready_written c={}", dispatch.c);
        }
        let reply = read_data(connection, &mut receive).await?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if !ack_evidence(&reply)?.is_empty() || dispatch.frame.body().kind() == wire::FrameKind::AckQuery {
            eprintln!("ack_trace_reply c={} kind={:?} ids={:?}", dispatch.c, reply.body().kind(), ack_evidence(&reply)?.iter().map(|id| hex(id)).collect::<Vec<_>>());
        }
        ensure!(reply.request() == request, "round correlation");
        Ok(reply)
    })
    .await
    .context("OD2 round deadline")?
}
fn ack_evidence(frame: &wire::ParsedFrame2) -> Result<Vec<Id>> {
    if frame.body().kind() != wire::FrameKind::AckBatch {
        return Ok(vec![]);
    }
    Ok(
        wire::tagged_items(&frame.body().value().fields(8)?[6], wire::MAX_RECEIPT)?
            .into_iter()
            .map(|item| wire::ParsedReceipt2::parse(&item.raw).map(|r| r.id()))
            .collect::<wire::Result<Vec<_>>>()?,
    )
}
async fn admission_rpc(
    connection: &Connection,
    frame: &wire::ParsedFrame2,
    deadline: Instant,
    permit: Option<&AdmissionPermit2>,
) -> Result<wire::ParsedFrame2> {
    tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
        let (mut send, mut receive) =
            admission_stream(permit, async { Ok(connection.open_bi().await?) }).await?;
        write_admission(connection, &mut send, frame, permit).await?;
        let reply = read_data(connection, &mut receive).await?;
        ensure!(reply.request() == frame.request(), "admission correlation");
        Ok(reply)
    })
    .await
    .context("whole admission deadline")?
}

async fn admission_stream<T>(
    permit: Option<&AdmissionPermit2>,
    open: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    if let Some(permit) = permit {
        permit.check()?;
    }
    let stream = open.await?;
    if let Some(permit) = permit {
        permit.check()?;
    }
    Ok(stream)
}

async fn write_admission(
    connection: &Connection,
    send: &mut iroh::endpoint::SendStream,
    frame: &wire::ParsedFrame2,
    permit: Option<&AdmissionPermit2>,
) -> Result<()> {
    if let Some(permit) = permit { permit.check()?; }
    write_data_prefix(connection, send).await?;
    let Some(permit) = permit else {
        return transport::write(send, frame).await;
    };
    let result = transport::write_checked(send, frame, || permit.check()).await;
    if result.is_err() {
        let _ = send.reset(0u32.into());
    }
    result
}
type DialTarget2 = (
    iroh::EndpointAddr,
    kilogram_transport_iroh::RoutePolicy,
    Option<Arc<discovery::LocatorPair2>>,
    Option<Instant>,
);
fn dial_peer(owner: &mut Owner2, c: u8) -> Result<DialTarget2> {
    owner.require_mixed_turn(c)?;
    let (s, current) = owner.require(c, false)?;
    let pair = owner.pair_for(&s, now()?)?.cloned();
    let hint_deadline = pair
        .as_ref()
        .map(|pair| owner.hint_attempt_deadline(c, pair, Instant::now()))
        .transpose()?;
    let locator = wire::ParsedRuntimeLocator2::parse(
        s.spec
            .peer_locator
            .as_deref()
            .context("peer locator missing")?,
    )?;
    if owner.route.lan().is_some() {
        locator.verify(
            s.head.context,
            &current.peers[usize::from(1 - s.head.role)],
            &current.peers[usize::from(s.head.role)],
        )?;
        let wall = now()?;
        if !owner.auto_discovery() {
            ensure!(
                locator.fields().not_before <= wall && wall < locator.fields().expires,
                "LAN peer locator interval"
            );
        }
        if !owner.auto_discovery() {
            owner.route.advertisement(
                owner
                    .lan_endpoint
                    .as_ref()
                    .context("LAN interface not currently verified")?,
            )?;
        }
    }
    Ok((
        owner.route.remote(&locator)?,
        owner.route.connection_policy(&locator)?,
        pair,
        hint_deadline,
    ))
}
async fn connect_version(
    endpoint: &Endpoint,
    remote: iroh::EndpointAddr,
    protocol: &[u8],
) -> Result<Connection, iroh::endpoint::ConnectError> {
    // Capability negotiation must never downgrade to a polling peer.
    endpoint.connect(remote, &transport::event_alpn(protocol)).await
}

async fn admit_a(
    handle: &Handle2,
    endpoint: &Endpoint,
    c: u8,
    deadline: Instant,
) -> Result<(Connection, Link2)> {
    handle.diagnostics.stage(c, DialStage::PeerSelection);
    let (remote, route, pair, hint_deadline) =
        handle.call(move |owner| dial_peer(owner, c)).await?;
    let deadline = hint_deadline.map_or(deadline, |end| deadline.min(end));
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    timing::phase("Connect", c);
    handle.diagnostics.stage(c, DialStage::Connect);
    let (enable_files, fenced, enable_groups, enable_group_files, enable_channels, enable_revisions, revision_required, enable_replies, enable_reactions) = handle.call(move |owner| {
        let groups = owner.repository.groups_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let files = owner.files.is_some();
        let group_files = files && groups && c % 2 == 0
            && owner.repository.group_files_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let channels = c % 2 == 0 && owner.repository.channels_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let revisions = owner.repository.revisions_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let revision_required = owner.repository.revisions_required(db::revisions::Location::Contact(c), [0; 32])?;
        ensure!(!revision_required || revisions, "Message revisions profile is not Ready");
        let replies = owner.repository.replies_layout()?.upgrade.is_some();
        let reactions = owner.repository.reactions_layout()?.upgrade.is_some();
        Ok((files, owner.repository.file_feature_id(c)?.is_some(), groups && c % 2 == 0, group_files, channels, revisions, revision_required, replies, reactions))
    }).await?;
    let connection = tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline.min(Instant::now() + Duration::from_secs(15))),
        async {
            let scoped = db::scoped_context_index(c).is_some();
            if enable_reactions {
                let protocol = if scoped {
                    kilogram_protocol::reactions_v1::SCOPED_ALPN
                } else {
                    kilogram_protocol::reactions_v1::ALPN
                };
                match connect_version(endpoint, remote.clone(), protocol).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if enable_replies {
                let protocol = if scoped { kilogram_protocol::replies_v1::SCOPED_ALPN } else { kilogram_protocol::replies_v1::ALPN };
                match connect_version(endpoint, remote.clone(), protocol).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if scoped {
                return connect_version(endpoint, remote, wire::SCOPED_DIRECT_ALPN).await;
            }
            if enable_revisions {
                match connect_version(endpoint, remote.clone(), kilogram_protocol::revisions_v1::ALPN).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if !revision_required && unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if enable_channels {
                match connect_version(endpoint, remote.clone(), kilogram_protocol::channels_v1::ALPN).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if enable_group_files {
                match connect_version(endpoint, remote.clone(), kilogram_protocol::group_files_v1::ALPN).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if enable_groups {
                match connect_version(endpoint, remote.clone(), kilogram_protocol::groups_v1::ALPN).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if enable_files {
                match connect_version(endpoint, remote.clone(), file_wire::ALPN).await {
                    Ok(connection) => return Ok(connection),
                    Err(error) if !fenced && unsupported_files_alpn(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            connect_version(endpoint, remote, wire::ALPN).await
        },
    )
    .await
    .context("TLS/connect deadline")??;
    let mut closing = CloseOnFailure(connection.clone(), true);
    handle.diagnostics.stage(c, DialStage::RoutePolicy);
    kilogram_transport_iroh::await_route_policy(
        &connection,
        route,
        deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(15)),
    )
    .await?;
    let binding = transport::binding(&connection, *endpoint.id().as_bytes(), true)?;
    let conn = connection.clone();
    handle.diagnostics.stage(c, DialStage::BeginAdmission);
    let (g, hello, permit) = handle
        .call(move |owner| owner.begin_admission(c, conn, binding, deadline, None, pair.as_ref()))
        .await?;
    handle.diagnostics.stage(c, DialStage::Hello);
    let reply = admission_rpc(&connection, &hello, deadline, permit.as_ref()).await?;
    handle
        .call(move |owner| owner.accept_hello(c, g, reply))
        .await?;
    handle.diagnostics.stage(c, DialStage::Proof);
    let proof = handle
        .call(move |owner| owner.admission_proof(c, g))
        .await?;
    let reply = admission_rpc(&connection, &proof, deadline, permit.as_ref()).await?;
    handle
        .call(move |owner| owner.accept_proof(c, g, reply))
        .await?;
    handle.diagnostics.stage(c, DialStage::Admitted);
    let admitted = handle
        .call(move |owner| owner.admitted_frame(c, g, None))
        .await?;
    let reply = admission_rpc(&connection, &admitted, deadline, permit.as_ref()).await?;
    let link = handle
        .call(move |owner| owner.accept_admitted(c, g, reply))
        .await?;
    closing.1 = false;
    handle.diagnostics.stage(c, DialStage::AuthenticatedLease);
    handle.diagnostics.lease(c);
    handle.catalogue_changes.send_replace(());
    Ok((connection, link))
}

fn unsupported_files_alpn(error: &iroh::endpoint::ConnectError) -> bool {
    use iroh::endpoint::{ConnectError, ConnectingError, ConnectionError};
    let underlying = match error {
        ConnectError::Connection { source, .. }
        | ConnectError::Connecting { source: ConnectingError::ConnectionError { source, .. }, .. } => source,
        _ => return false,
    };
    const TLS_NO_APPLICATION_PROTOCOL: u64 = 0x100 + 120;
    match underlying {
        ConnectionError::TransportError(error) => u64::from(error.code) == TLS_NO_APPLICATION_PROTOCOL,
        ConnectionError::ConnectionClosed(error) => u64::from(error.error_code) == TLS_NO_APPLICATION_PROTOCOL,
        _ => false,
    }
}
pub(super) struct CloseOnFailure(pub(super) Connection, pub(super) bool);
impl Drop for CloseOnFailure {
    fn drop(&mut self) {
        if self.1 {
            self.0.close(0u32.into(), b"admission failed/cancelled");
        }
    }
}
async fn admit_b(
    handle: &Handle2,
    endpoint: &Endpoint,
    connection: &Connection,
    deadline: Instant,
    pair: Option<Arc<discovery::LocatorPair2>>,
) -> Result<Link2> {
    timing::event(timing::Event::InboundStage, 255, 3);
    let remote = *connection.remote_id().as_bytes();
    let expected = pair.clone();
    let route = handle
        .call(move |owner| owner.route_for_remote(remote, expected.as_ref()))
        .await?;
    kilogram_transport_iroh::await_route_policy(
        connection,
        route,
        deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(15)),
    )
    .await?;
    timing::event(timing::Event::InboundStage, 255, 4);
    let binding = transport::binding(connection, *endpoint.id().as_bytes(), false)?;
    let (mut send, hello) = read_round(connection).await?;
    timing::event(timing::Event::InboundStage, 255, 5);
    ensure!(hello.body().kind() == wire::FrameKind::Hello, "Hello first");
    let id = hello.body().value().fields(12)?[0].fixed::<32>()?;
    let request = hello.request();
    let conn = connection.clone();
    let (c, g, own, permit) = handle
        .call(move |owner| {
            let c = owner.slot(id)?;
            ensure!(
                group_transfer::scoped_protocol(&conn) == db::scoped_context_index(c).is_some(),
                "Negotiated identity mode does not match the wire context"
            );
            ensure!(group_transfer::supports_files(&conn) || owner.repository.file_feature_id(c)?.is_none(), "File-enabled context requires its negotiated ALPN");
            if group_transfer::supports_replies(&conn) {
                ensure!(owner.repository.replies_layout()?.upgrade.is_some(), "Replies profile is not Ready");
            }
            if group_transfer::supports_reactions(&conn) {
                ensure!(owner.repository.reactions_layout()?.upgrade.is_some(), "Reactions profile is not Ready");
            }
            let revisions = group_transfer::supports_revisions(&conn);
            if revisions {
                ensure!(owner.repository.revisions_layout()?.upgrade.is_some(), "Message revisions profile is not Ready");
            }
            if group_transfer::supports_channels(&conn) {
                ensure!(owner.repository.channels_layout()?.upgrade.is_some(), "Channel profile is not Ready");
            } else if group_transfer::supports_group_files(&conn) {
                ensure!(owner.files.is_some() && owner.repository.group_files_layout()?.upgrade.is_some(), "Group files profile is not Ready");
            }
            if group_transfer::supports_groups(&conn) && (!revisions || c % 2 == 0) {
                ensure!(owner.repository.groups_layout()?.upgrade.is_some() && c % 2 == 0, "Group ALPN has no active primary context");
            }
            ensure!(owner.snapshot(c)?.head.role == 1, "B listener role");
            owner.observe_hello_authority(c, &conn, binding, &hello, pair.as_ref(), deadline)?;
            let (g, own, permit) =
                owner.begin_admission(c, conn, binding, deadline, Some(request), pair.as_ref())?;
            owner.accept_hello(c, g, hello)?;
            Ok((c, g, own, permit))
        })
        .await?;
    write_admission(connection, &mut send, &own, permit.as_ref()).await?;
    let (mut send, proof) = read_round(connection).await?;
    handle
        .call(move |owner| owner.accept_proof(c, g, proof))
        .await?;
    let own = handle
        .call(move |owner| owner.admission_proof(c, g))
        .await?;
    write_admission(connection, &mut send, &own, permit.as_ref()).await?;
    let (mut send, admitted) = read_round(connection).await?;
    let request = admitted.request();
    let own = handle
        .call(move |owner| owner.admitted_frame(c, g, Some(request)))
        .await?;
    let link = handle
        .call(move |owner| owner.accept_admitted(c, g, admitted))
        .await?;
    write_admission(connection, &mut send, &own, permit.as_ref()).await?;
    handle.diagnostics.event(Event::InboundLease);
    handle.diagnostics.lease(c);
    handle.catalogue_changes.send_replace(());
    Ok(link)
}
async fn verify(handle: &Handle2, link: &Link2, frame: &wire::ParsedFrame2) -> Result<()> {
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    if frame.body().kind() == wire::FrameKind::Deliver {
        db::direct_probe::mark("frame_read");
    } else {
        mark_response(frame, 1);
    }
    let link = link.clone();
    let owned = frame.clone();
    handle
        .call(move |owner| owner.verify_frame(&link, &owned))
        .await?;
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    mark_response(frame, 2);
    Ok(())
}
async fn sign(
    handle: &Handle2,
    link: &Link2,
    kind: wire::FrameKind,
    body: Value,
    request: [u8; 16],
) -> Result<Dispatch2> {
    let link = link.clone();
    handle
        .call(move |owner| owner.frame(&link, kind, body, request, None))
        .await
}
async fn sign_prepared(
    handle: &Handle2,
    link: &Link2,
    kind: wire::FrameKind,
    prepared: network::PreparedBody2,
    request: [u8; 16],
) -> Result<Dispatch2> {
    let link = link.clone();
    handle
        .call(move |owner| {
            owner.frame(
                &link,
                kind,
                prepared.body,
                request,
                Some(prepared.references),
            )
        })
        .await
}
async fn fresh_a(handle: &Handle2, connection: &Connection, link: &Link2) -> Result<bool> {
    let c = link.c;
    if db::scoped_context_index(c).is_some()
        && handle.call(move |owner| {
            let (s, _) = owner.require(c, true)?;
            Ok(s.head.active && s.head.blocked.is_none() && !s.scoped_advance_pending)
        }).await?
    {
        // Active means the current epoch already has both Genesis and both
        // signed Ready records. The peer necessarily produced its own Ready;
        // this exchange also recovers the case where our Ready reply was lost.
        // Confirm that same epoch on the newly authenticated transport before
        // entering the data and receipt path.
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        {
            timing::phase("resume_ready", c);
            eprintln!("ack_trace_resume_ready c={c}");
        }
        exchange_ready_a(handle, connection, link).await?;
        return Ok(true);
    }
    eprintln!("od2_fresh_begin context={c}");
    let body = handle
        .call(move |owner| {
            let (offer, pair) = owner.offer(c)?;
            Ok(a([b(owner.snapshot(c)?.head.context), b(offer), b(pair)]))
        })
        .await?;
    eprintln!("od2_fresh_offer_ready context={c}");
    let reply = rpc(
        connection,
        sign(
            handle,
            link,
            wire::FrameKind::Offer,
            body,
            shared_admin::random()?,
        )
        .await?,
    )
    .await?;
    verify(handle, link, &reply).await?;
    ensure!(reply.body().kind() == wire::FrameKind::Grant, "Grant reply");
    let grant = reply.body().value().fields(3)?[2].bytes()?.to_vec();
    let body = handle
        .call(move |owner| {
            let init = owner.init(c, grant)?;
            let s = owner.snapshot(c)?;
            Ok(a([
                b(s.head.context),
                b(s.head.dialog.context("D")?),
                b(s.head.epoch.context("E")?),
                u(2),
                b(init),
            ]))
        })
        .await?;
    let reply = rpc(
        connection,
        sign(
            handle,
            link,
            wire::FrameKind::EpochCipher,
            body,
            shared_admin::random()?,
        )
        .await?,
    )
    .await?;
    verify(handle, link, &reply).await?;
    ensure!(
        reply.body().kind() == wire::FrameKind::EpochCipher,
        "Confirm reply"
    );
    let raw = reply.body().value().fields(5)?[4].bytes()?.to_vec();
    handle
        .call(move |owner| owner.receive_genesis(c, raw))
        .await?;
    exchange_ready_a(handle, connection, link).await?;
    Ok(false)
}

async fn exchange_ready_a(handle: &Handle2, connection: &Connection, link: &Link2) -> Result<()> {
    let c = link.c;
    let body = handle
        .call(move |owner| {
            let ready = owner.ready(c)?;
            let s = owner.snapshot(c)?;
            Ok(a([
                b(s.head.context),
                b(s.head.dialog.context("D")?),
                b(s.head.epoch.context("E")?),
                b(ready),
            ]))
        })
        .await?;
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    eprintln!("ack_trace_ready_prepared c={c}");
    let reply = rpc(
        connection,
        sign(
            handle,
            link,
            wire::FrameKind::Ready,
            body,
            shared_admin::random()?,
        )
        .await?,
    )
    .await?;
    verify(handle, link, &reply).await?;
    ensure!(reply.body().kind() == wire::FrameKind::Ready, "Ready reply");
    let raw = reply.body().value().fields(4)?[3].bytes()?.to_vec();
    handle.call(move |owner| owner.accept_ready(c, raw)).await?;
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    {
        timing::phase("ready_accepted", c);
        eprintln!("ack_trace_ready_accepted c={c}");
    }
    Ok(())
}
async fn take_prefix(
    handle: &Handle2,
    link: &Link2,
    body: Value,
    plan: PrefixPlan2,
) -> Result<Vec<Id>> {
    let _timing = timing::span(timing::Metric::TakePrefix);
    let c = link.c;
    let head = plan.head;
    let grant = plan.grant;
    let start = plan.start;
    let (items, records) = handle
        .call(move |owner| owner.prefix_items(c, &body, &plan))
        .await?;
    let records = Arc::new(records);
    let mut ids = Vec::with_capacity(items.len());
    for raw in items {
        let records = records.clone();
        ids.push(
            handle
                .call(move |owner| owner.ingest(c, raw, &records, head, grant))
                .await?,
        );
    }
    if !ids.is_empty() {
        let count = ids.len();
        handle
            .call(move |owner| {
                if head {
                    owner.stats.prefix_head_pages[context_index(c)] += 1;
                } else {
                    owner.stats.prefix_pages[context_index(c)] += 1;
                }
                eprintln!("od2_prefix_saved context={c} head={head} start={start} count={count}");
                if !head {
                    hooks::prefix_saved(
                        c,
                        owner.stats.prefix_pages[context_index(c)],
                        serde_json::json!({"start":start,"count":count}),
                    )?;
                }
                Ok(())
            })
            .await?;
    }
    Ok(ids)
}
async fn take_ack(handle: &Handle2, c: u8, body: Value) -> Result<bool> {
    let _timing = timing::span(timing::Metric::TakeAck);
    let (items, records) = handle.call(move |owner| owner.ack_items(c, &body)).await?;
    let active = !items.is_empty();
    let records = Arc::new(records);
    for raw in items {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        let (ordinal, receipt_id) = {
            let receipt = wire::ParsedReceipt2::parse(&raw)?;
            (receipt.fields().n, receipt.id())
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        eprintln!("ack_trace_apply c={c} n={ordinal} receipt={}", hex(&receipt_id));
        let records = records.clone();
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        let submitted = Instant::now();
        handle
            .call(move |owner| {
                #[cfg(all(test, feature = "verification-scoped-fixture"))]
                let entered = Instant::now();
                let result = owner.acknowledge(c, raw, &records);
                #[cfg(all(test, feature = "verification-scoped-fixture"))]
                eprintln!(
                    "ack_trace_owner c={c} n={ordinal} queued_us={} apply_us={} ok={}",
                    entered.duration_since(submitted).as_micros(),
                    entered.elapsed().as_micros(),
                    result.is_ok()
                );
                result
            })
            .await?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        eprintln!("ack_trace_committed c={c} n={ordinal} receipt={}", hex(&receipt_id));
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("ack_done");
    }
    Ok(active)
}
async fn take_delivery(
    handle: &Handle2,
    c: u8,
    body: Value,
    push: bool,
) -> Result<(Vec<Id>, Option<(Value, AckProgress2)>)> {
    #[cfg(all(test, feature = "verification-scoped-fixture"))]
    db::direct_probe::mark("frame_verified");
    let _timing = timing::span(timing::Metric::TakeDelivery);
    if body.fields(7)?[6].list()?.len() == 1 {
        return handle.call(move |owner| {
            let (mut items, records) = owner.delivery_items(c, &body)?;
            let raw = items.pop().context("missing live item")?;
            ensure!(items.is_empty(), "expected one live item");
            if push {
                let (id, reply) = owner.ingest_push(c, raw, &records)?;
                return Ok((vec![id], reply));
            }
            Ok((vec![owner.ingest_live_text(c, raw, &records)?], None))
        }).await;
    }
    let (items, records) = handle
        .call(move |owner| owner.delivery_items(c, &body))
        .await?;
    let records = Arc::new(records);
    let mut ids = Vec::with_capacity(items.len());
    for raw in items {
        let records = records.clone();
        ids.push(handle.call(move |owner| {
            owner.ingest(c, raw, &records, false, None)
        }).await?);
    }
    Ok((ids, None))
}

async fn delivery_response(
    handle: &Handle2,
    c: u8,
    request: [u8; 16],
    body: Value,
) -> Result<(wire::FrameKind, Value, Option<AckProgress2>)> {
    let (ids, reply) = take_delivery(handle, c, body, true).await?;
    if let Some((ack, progress)) = reply {
        return Ok((wire::FrameKind::AckBatch, ack, Some(progress)));
    }
    let complete = handle.call(move |owner| owner.complete_body(c, request, &ids)).await?;
    Ok((wire::FrameKind::Complete, complete, None))
}

// Validate the entire correlated response before applying even one receipt.
// Scope, lane, author, receipt signature and current policy are still checked
// by the ordinary ACK path. Complete alone is never evidence of readability.
pub(super) fn check_push_ack(body: &Value, expected: &[Id], next: u64) -> Result<()> {
    let [id] = expected else { anyhow::bail!("single delivery required") };
    let f = body.fields(8)?;
    ensure!(f[7].list()?.is_empty(), "unexpected missing ACK entries");
    let items = wire::tagged_items(&f[6], wire::MAX_RECEIPT)?;
    let [item] = items.as_slice() else { anyhow::bail!("single receipt required") };
    ensure!(item.format == 2, "receipt format");
    let receipt = wire::ParsedReceipt2::parse(&item.raw)?;
    let r = receipt.fields();
    ensure!(r.event == *id && r.n.checked_add(1) == Some(next), "Deliver receipt mismatch");
    Ok(())
}

// Only query receipts for the prefix visible to the live selection. Empty
// is different from a retained suffix (e.g. lost ACK or held delivery).
enum LiveRound {
    Empty,
    Retained(u64),
    Sent(u64),
    Receipted,
}

async fn push_live(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    cursor: &mut u64,
) -> Result<LiveRound> {
    let _timing = timing::span(timing::Metric::PushLive);
    let c = link.c;
    let first = *cursor;
    let (window, retained) = handle
        .call(move |owner| {
            if owner.repository.counts(c)?.debt == 0 {
                return Ok((None, LiveRound::Empty));
            }
            if let Some(window) = owner.live_window(c, first)? {
                return Ok((Some(window), LiveRound::Empty));
            }
            let role = owner.snapshot(c)?.head.role;
            let end = owner.repository.frontiers(c)?.next[usize::from(role)];
            Ok((None, LiveRound::Retained(end)))
        })
        .await?;
    let Some(window) = window else {
        *cursor = 1;
        return Ok(retained);
    };
    let next = window.page_next;
    let outcome = tokio::time::timeout(Duration::from_secs(15), async {
        hooks::transport_barrier(c, wire::FrameKind::Deliver, &window.ids).await?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if timing::instant().is_some() {
            eprintln!("od2_direct_push c={c} first={first} next={next}");
        }
        {
            let expected = &window.page_ids;
            let request = shared_admin::random()?;
            let reply = rpc(
                connection,
                sign(
                    handle,
                    link,
                    wire::FrameKind::Deliver,
                    window.body,
                    request,
                )
                .await?,
            )
            .await?;
            verify(handle, link, &reply).await?;
            if reply.body().kind() == wire::FrameKind::AckBatch {
                ensure!(window.direct_ack, "unexpected Deliver ACK");
                check_push_ack(reply.body().value(), expected, next)?;
                take_ack(handle, c, reply.body().value().clone()).await?;
                return Ok(LiveRound::Receipted);
            }
            ensure!(reply.body().kind() == wire::FrameKind::Complete, "Deliver Complete");
            let f = reply.body().value().fields(6)?;
            ensure!(
                f[4].fixed::<16>()? == request && f[5] == a(expected.iter().map(b)),
                "Deliver Complete exact all IDs"
            );
        }
        Ok::<_, anyhow::Error>(LiveRound::Sent(next))
    })
    .await
    .context("live window deadline")??;
    *cursor = next;
    Ok(outcome)
}
async fn exchange_heads(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
) -> Result<bool> {
    let c = link.c;
    let mut active = false;
    let request = shared_admin::random()?;
    let owned = link.clone();
    let dispatch = handle
        .call(move |owner| {
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if timing::instant().is_some() {
                eprintln!("od2_direct_head c={c}");
            }
            let body = owner.head_body(c)?;
            owner.frame(&owned, wire::FrameKind::Head, body, request, None)
        })
        .await?;
    let reply = rpc(connection, dispatch).await?;
    verify(handle, link, &reply).await?;
    match reply.body().kind() {
        wire::FrameKind::PrefixReq => {
            active = true;
            let request = reply.request();
            let remote = reply.body().value().clone();
            let body = handle
                .call(move |owner| owner.prefix_response(c, &remote))
                .await?;
            let expected = wire::tagged_items(&body.body.fields(11)?[9], wire::MAX_EVENT)?
                .into_iter()
                .map(|i| wire::ParsedEvent2::parse(&i.raw).map(|e| e.id()))
                .collect::<wire::Result<Vec<_>>>()?;
            let reply = rpc(
                connection,
                sign_prepared(handle, link, wire::FrameKind::PrefixResp, body, request).await?,
            )
            .await?;
            verify(handle, link, &reply).await?;
            ensure!(
                reply.body().kind() == wire::FrameKind::Complete,
                "prefix Complete"
            );
            let f = reply.body().value().fields(6)?;
            ensure!(
                f[4].fixed::<16>()? == request && f[5] == a(expected.iter().map(b)),
                "Complete exact entire batch"
            );
        }
        wire::FrameKind::Head => {
            let body = reply.body().value().clone();
            let request = shared_admin::random()?;
            if let Some((body, plan)) = handle
                .call(move |owner| {
                    if !owner.accept_head(c, &body)? {
                        return Ok(None);
                    }
                    owner.grant_repair(c)?;
                    owner.prefix_request(c, request)
                })
                .await?
            {
                active = true;
                let reply = rpc(
                    connection,
                    sign(handle, link, wire::FrameKind::PrefixReq, body, request).await?,
                )
                .await?;
                verify(handle, link, &reply).await?;
                ensure!(
                    reply.body().kind() == wire::FrameKind::PrefixResp,
                    "PrefixResp reply"
                );
                take_prefix(handle, link, reply.body().value().clone(), plan).await?;
            }
        }
        wire::FrameKind::Deliver => {
            active = true;
            let request = reply.request();
            let (ids, _) = take_delivery(handle, c, reply.body().value().clone(), false).await?;
            let body = handle
                .call(move |owner| owner.complete_body(c, request, &ids))
                .await?;
            let response = rpc(
                connection,
                sign(
                    handle,
                    link,
                    wire::FrameKind::Complete,
                    body.clone(),
                    request,
                )
                .await?,
            )
            .await?;
            verify(handle, link, &response).await?;
            ensure!(
                response.body().kind() == wire::FrameKind::Complete
                    && response.body().value() == &body,
                "Complete confirmation"
            );
        }
        wire::FrameKind::ReactionStatusQuery => {
            let request = reply.request();
            let owned = link.clone();
            let query = reply.body().value().clone();
            let response = handle.call(move |owner| owner.direct_reaction_status(&owned, &query)).await?;
            let frame = sign(handle, link, wire::FrameKind::ReactionStatusReply, response.clone(), request).await?;
            let echoed = rpc(connection, frame).await?;
            verify(handle, link, &echoed).await?;
            ensure!(echoed.request() == request && echoed.body().kind() == wire::FrameKind::ReactionStatusReply
                && echoed.body().value() == &response, "Reaction status reply confirmation");
            active = true;
        }
        _ => anyhow::bail!("Head response kind"),
    }
    Ok(active)
}

async fn data_round_a(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    live_cursor: &mut u64,
    full_round: bool,
    ready: &tokio::sync::watch::Receiver<u64>,
) -> Result<bool> {
    let _timing = timing::span(timing::Metric::DataRound);
    let mut live = push_live(handle, connection, link, live_cursor).await?;
    if !full_round && matches!(live, LiveRound::Receipted) {
        // The pushed item is already acknowledged. Keep the mandatory full
        // reconciliation turn for crossed traffic, repair and other debts.
        return Ok(true);
    }
    let mut active = matches!(live, LiveRound::Sent(_) | LiveRound::Receipted);
    let c = link.c;
    // A parked link has already reconciled its cursors. A new hint first
    // gets one opportunity to push and exchange signed receipts. Always
    // drain a full round next, even on an empty or coalesced wake.
    if full_round {
        active |= exchange_heads(handle, connection, link).await?;
    } else {
        active = true;
    }
    // A materialization can finish during Head. Offer one page before
    // AckBatch, never a second page, without consuming a concurrent wake.
    if matches!(live, LiveRound::Empty) && ready.has_changed().context("Owner stopped")? {
        live = push_live(handle, connection, link, live_cursor).await?;
        active |= matches!(live, LiveRound::Sent(_) | LiveRound::Receipted);
    }
    let request = shared_admin::random()?;
    let owned = link.clone();
    let (dispatch, progress) = handle
        .call(move |owner| {
            let (body, progress) = owner.ack_body(c, None)?;
            let dispatch = owner.frame(&owned, wire::FrameKind::AckBatch, body, request, None)?;
            Ok((dispatch, progress))
        })
        .await?;
    let reply = rpc(connection, dispatch).await?;
    verify(handle, link, &reply).await?;
    ensure!(
        reply.body().kind() == wire::FrameKind::AckBatch,
        "AckBatch reply"
    );
    active |= take_ack(handle, c, reply.body().value().clone()).await?;
    if let Some(progress) = progress {
        active = true;
        handle
            .call(move |owner| owner.ack_progress(c, progress))
            .await?;
    }
    // If the first debt appeared even later, next_turn observes the
    // unconsumed wake. Do not query for a message not yet offered.
    if let LiveRound::Sent(end) | LiveRound::Retained(end) = live
        && let Some(body) = handle.call(move |owner| owner.ack_query(c, end)).await?
    {
        active = true;
        let reply = rpc(
            connection,
            sign_prepared(
                handle,
                link,
                wire::FrameKind::AckQuery,
                body,
                shared_admin::random()?,
            )
            .await?,
        )
        .await?;
        verify(handle, link, &reply).await?;
        ensure!(
            reply.body().kind() == wire::FrameKind::AckBatch,
            "AckQuery response"
        );
        take_ack(handle, c, reply.body().value().clone()).await?;
    }
    let owned = link.clone();
    if let Some(query) = handle.call(move |owner| owner.direct_reaction_status_query(&owned)).await? {
        let request = shared_admin::random()?;
        let dispatch = sign(handle, link, wire::FrameKind::ReactionStatusQuery, query.clone(), request).await?;
        let reply = rpc(connection, dispatch).await?;
        verify(handle, link, &reply).await?;
        ensure!(reply.request() == request && reply.body().kind() == wire::FrameKind::ReactionStatusReply,
            "Reaction status reply kind");
        let received = reply.body().value().clone();
        let owned = link.clone();
        handle.call(move |owner| owner.accept_direct_reaction_status(&owned, &query, &received)).await?;
        active = true;
    }
    Ok(active)
}
type PendingDelivery2 = ([u8; 16], Vec<Id>, Vec<Id>, window::RefPermit2, Instant);
async fn next_data(
    connection: &Connection,
    data: &mut Option<mpsc::Receiver<file_transfer::Stream>>,
) -> Result<file_transfer::Stream> {
    match data {
        Some(rx) => rx.recv().await.context("Data stream router closed"),
        None => Ok(connection.accept_bi().await?),
    }
}

// One outstanding reverse RPC. Only Deliver is permitted on this side.
// Complete only confirms acceptance. A direct ACK proves the single readable row.
async fn serve_reverse(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    mut data: Option<mpsc::Receiver<file_transfer::Stream>>,
) -> Result<()> {
    let c = link.c;
    loop {
        let (mut send, mut receive) =
            tokio::time::timeout_at(link.deadline.into(), next_data(connection, &mut data))
                .await??;
        let end = link.deadline.min(Instant::now() + Duration::from_secs(15));
        tokio::time::timeout_at(end.into(), async {
            send.set_priority(0)?;
            let frame = transport::read(&mut receive).await?;
            ensure!(
                frame.body().kind() == wire::FrameKind::Deliver,
                "Reverse Deliver only"
            );
            verify(handle, link, &frame).await?;
            let request = frame.request();
            let (kind, body, progress) =
                delivery_response(handle, c, request, frame.body().value().clone()).await?;
            let reply = sign(handle, link, kind, body, request).await?;
            let evidence = ack_evidence(&reply.frame)?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            hooks::scoped_receipts::before_write(&reply.frame, &evidence).await?;
            hooks::transport_barrier(c, kind, &evidence).await?;
            reply.check(connection)?;
            write_data_prefix(connection, &mut send).await?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            mark_response(&reply.frame, 0);
            transport::write(&mut send, &reply.frame).await?;
            if let Some(progress) = progress {
                handle.call(move |owner| owner.ack_progress(c, progress)).await?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("reverse delivery deadline")??;
    }
}

struct ReverseWake {
    ready: tokio::sync::watch::Receiver<u64>,
    sent: u64,
    wake: tokio::sync::watch::Sender<()>,
}

async fn serve_b(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    mut data: Option<mpsc::Receiver<file_transfer::Stream>>,
    mut reverse: ReverseWake,
) -> Result<()> {
    let _timing = timing::span(timing::Metric::ServerSession);
    let c = link.c;
    let mut pending: Option<PrefixPlan2> = None;
    let mut live_cursor = 1;
    let mut send_live = true;
    let mut pending_delivery: Option<PendingDelivery2> = None;
    let mut pending_reaction_status = None;
    loop {
        // Waiting for a first stream is idle. Once a stream or a multi-frame
        // transaction exists, retain the original whole-round time limit.
        let limit = Instant::now() + Duration::from_secs(15);
        let parked =
            pending.is_none() && pending_delivery.is_none() && pending_reaction_status.is_none();
        let accept_until = if parked {
            link.deadline
        } else {
            limit.min(link.deadline)
        };
        let routed = data.is_some();
        // Serialize both live selectors on one cursor. Never preempt an
        // outstanding prefix/Complete/status exchange. The separate notifier
        // can wait for credit without blocking incoming RPCs here.
        let (mut send, mut receive) = tokio::select! {
            biased;
            res = tokio::time::timeout_at(accept_until.into(), next_data(connection, &mut data)) => {
                res.context("data stream deadline")??
            }
            changed = reverse.ready.changed(), if parked => {
                changed.context("Owner stopped")?;
                let version = *reverse.ready.borrow_and_update();
                if version != reverse.sent {
                    reverse.sent = version;
                    let end = link.deadline.min(Instant::now() + Duration::from_secs(15));
                    tokio::time::timeout_at(end.into(),
                        push_live(handle, connection, link, &mut live_cursor))
                        .await.context("reverse push deadline")??;
                }
                // Also wake the ordinary round for repair, retained suffixes
                // and receipts. Coalescing never advances a durable cursor.
                reverse.wake.send_replace(());
                continue;
            }
        };
        let end = if parked { Instant::now() + Duration::from_secs(15) } else { limit };
        tokio::time::timeout_at(end.min(link.deadline).into(), async {
            send.set_priority(0)?;
            let frame = if routed {
                transport::read(&mut receive).await?
            } else {
                read_data(connection, &mut receive).await?
            };
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if frame.body().kind() == wire::FrameKind::Ready {
                eprintln!("ack_trace_ready_received c={c}");
            }
            verify(handle, link, &frame).await?;
            let request = frame.request();
            let body = frame.body().value().clone();
            ensure!(
                pending_delivery
                    .as_ref()
                    .is_none_or(|d| Instant::now() < d.4),
                "Complete deadline"
            );
            let mut ack_progress: Option<AckProgress2> = None;
            let mut references = None;
            let (kind, response) = match frame.body().kind() {
                wire::FrameKind::Offer => {
                    let f = body.fields(3)?;
                    let offer = f[1].bytes()?.to_vec();
                    let pair = f[2].bytes()?.to_vec();
                    let id = wire::ParsedControl2::parse(&offer)?.id();
                    let response = handle
                        .call(move |owner| {
                            let grant = owner.grant(c, offer, pair)?;
                            Ok(a([b(owner.snapshot(c)?.head.context), b(id), b(grant)]))
                        })
                        .await?;
                    (wire::FrameKind::Grant, response)
                }
                wire::FrameKind::EpochCipher => {
                    let f = body.fields(5)?;
                    ensure!(f[3].uint()? == 2, "UpgradeRequired");
                    let raw = f[4].bytes()?.to_vec();
                    let response = handle
                        .call(move |owner| {
                            let confirm = owner.receive_genesis(c, raw)?;
                            let s = owner.snapshot(c)?;
                            Ok(a([
                                b(s.head.context),
                                b(s.head.dialog.context("D")?),
                                b(s.head.epoch.context("E")?),
                                u(2),
                                b(confirm),
                            ]))
                        })
                        .await?;
                    (wire::FrameKind::EpochCipher, response)
                }
                wire::FrameKind::Ready => {
                    let raw = body.fields(4)?[3].bytes()?.to_vec();
                    handle.call(move |owner| owner.accept_ready(c, raw)).await?;
                    let response = handle
                        .call(move |owner| {
                            let ready = owner.ready(c)?;
                            let s = owner.snapshot(c)?;
                            Ok(a([
                                b(s.head.context),
                                b(s.head.dialog.context("D")?),
                                b(s.head.epoch.context("E")?),
                                b(ready),
                            ]))
                        })
                        .await?;
                    (wire::FrameKind::Ready, response)
                }
                wire::FrameKind::Head => {
                    let live_slot_free = pending_delivery.is_none();
                    let prefer_live = send_live && live_slot_free;
                    let first = live_cursor;
                    let (live, prefix, tried_live) = handle
                        .call(move |owner| {
                            let gap = owner.accept_head(c, &body)?;
                            if gap {
                                owner.grant_repair(c)?;
                            }
                            if prefer_live && let Some(live) = owner.live_window(c, first)? {
                                return Ok((Some(live), None, true));
                            }
                            let prefix = if gap {
                                owner.prefix_request(c, request)?
                            } else {
                                None
                            };
                            // Keep the alternating repair turn when it has
                            // work. A sender can use an empty turn to
                            // return the same bounded live page immediately.
                            if live_slot_free && !prefer_live && prefix.is_none() {
                                return Ok((owner.live_window(c, first)?, None, true));
                            }
                            Ok((None, prefix, prefer_live))
                        })
                        .await?;
                    send_live = !send_live;
                    if let Some(live) = live {
                        live_cursor = live.next;
                        let body = live.body;
                        let expected = live.page_ids;
                        hooks::transport_barrier(c, wire::FrameKind::Deliver, &live.ids).await?;
                        pending_delivery = Some((
                            request,
                            expected,
                            live.ids,
                            live._references,
                            Instant::now() + Duration::from_secs(15),
                        ));
                        (wire::FrameKind::Deliver, body)
                    } else {
                        if tried_live {
                            live_cursor = 1;
                        }
                        if let Some((body, plan)) = prefix {
                            pending = Some(plan);
                            (wire::FrameKind::PrefixReq, body)
                        } else {
                            let owned = link.clone();
                            if let Some(query) = handle.call(move |owner| owner.direct_reaction_status_query(&owned)).await? {
                                pending_reaction_status = Some((request, query.clone()));
                                (wire::FrameKind::ReactionStatusQuery, query)
                            } else {
                                (wire::FrameKind::Head, handle.call(move |owner| owner.head_body(c)).await?)
                            }
                        }
                    }
                }
                wire::FrameKind::PrefixReq => {
                    let prepared = handle
                        .call(move |owner| owner.prefix_response(c, &body))
                        .await?;
                    references = Some(prepared.references);
                    (wire::FrameKind::PrefixResp, prepared.body)
                }
                wire::FrameKind::PrefixResp => {
                    let plan = pending.take().context("unsolicited prefix response")?;
                    ensure!(plan.request == request, "prefix correlation");
                    let ids = take_prefix(handle, link, body, plan).await?;
                    (
                        wire::FrameKind::Complete,
                        handle
                            .call(move |owner| owner.complete_body(c, request, &ids))
                            .await?,
                    )
                }
                wire::FrameKind::Deliver => {
                    let (kind, response, progress) = delivery_response(handle, c, request, body).await?;
                    ack_progress = progress;
                    (kind, response)
                }
                wire::FrameKind::Complete => {
                    let f = body.fields(6)?;
                    let fields = f.to_vec();
                    handle
                        .call(move |owner| owner.check_scope(c, &fields))
                        .await?;
                    let pending = pending_delivery.take().context("unsolicited Complete")?;
                    ensure!(
                        pending.0 == request
                            && f[4].fixed::<16>()? == request
                            && f[5] == a(pending.1.iter().map(b)),
                        "Complete entire requested batch"
                    );
                    (wire::FrameKind::Complete, body)
                }
                wire::FrameKind::AckBatch => {
                    take_ack(handle, c, body).await?;
                    let (response, progress) =
                        handle.call(move |owner| owner.ack_body(c, None)).await?;
                    ack_progress = progress;
                    (wire::FrameKind::AckBatch, response)
                }
                wire::FrameKind::AckQuery => {
                    let (response, _) = handle
                        .call(move |owner| owner.ack_body(c, Some(&body)))
                        .await?;
                    (wire::FrameKind::AckBatch, response)
                }
                wire::FrameKind::ReactionStatusQuery => {
                    let owned = link.clone();
                    let response = handle.call(move |owner| owner.direct_reaction_status(&owned, &body)).await?;
                    (wire::FrameKind::ReactionStatusReply, response)
                }
                wire::FrameKind::ReactionStatusReply => {
                    let (expected, query) = pending_reaction_status.take().context("Reaction status was not requested")?;
                    ensure!(expected == request, "Reaction status turn differs");
                    let received = body.clone();
                    let owned = link.clone();
                    handle.call(move |owner| owner.accept_direct_reaction_status(&owned, &query, &received)).await?;
                    (wire::FrameKind::ReactionStatusReply, body)
                }
                _ => anyhow::bail!("UnsupportedOperation"),
            };
            let link_owned = link.clone();
            let dispatch = handle
                .call(move |owner| owner.frame(&link_owned, kind, response, request, references))
                .await?;
            let evidence = ack_evidence(&dispatch.frame)?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if !evidence.is_empty() || frame.body().kind() == wire::FrameKind::AckQuery {
                eprintln!("ack_trace_serve c={c} incoming={:?} kind={kind:?} ids={:?}", frame.body().kind(), evidence.iter().map(|id| hex(id)).collect::<Vec<_>>());
            }
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            hooks::scoped_receipts::before_write(&dispatch.frame, &evidence).await?;
            hooks::transport_barrier(c, kind, &evidence).await?;
            dispatch.check(connection)?;
            write_data_prefix(connection, &mut send).await?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if kind == wire::FrameKind::Deliver {
                db::direct_probe::mark("reply_write");
            } else {
                mark_response(&dispatch.frame, 0);
            }
            transport::write(&mut send, &dispatch.frame).await?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            if !evidence.is_empty() {
                eprintln!("ack_trace_written c={c} ids={:?}", evidence.iter().map(|id| hex(id)).collect::<Vec<_>>());
            }
            if let Some(progress) = ack_progress {
                handle
                    .call(move |owner| owner.ack_progress(c, progress))
                    .await?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("whole server round deadline")??;
    }
}
fn replace_public(path: &Path, raw: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("artifact parent")?)?;
    temp.write_all(raw)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
fn unpublish_previous_instance(owner: &mut Owner2, directory: &Path) -> Result<()> {
    let profile = owner.repository.profile()?;
    for c in 0..2 {
        let path = directory.join(format!(
            "{}.locator",
            hex(&profile.contexts[usize::from(c)])
        ));
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let raw = shared_admin::read_public(&path, 8192)?;
        let locator = wire::ParsedRuntimeLocator2::parse(&raw)?;
        let s = owner.repository.snapshot(c)?;
        let credentials = s
            .spec
            .credentials
            .iter()
            .map(|raw| wire::ParsedCredentialBundle::parse(raw)?.verify_root())
            .collect::<wire::Result<Vec<_>>>()?;
        locator.verify(
            s.head.context,
            &credentials[usize::from(s.head.role)],
            &credentials[usize::from(1 - s.head.role)],
        )?;
        // Only a verified publication by this exact saved Device/context is ours.
        // The former endpoint is never exported as the newly starting instance.
        std::fs::remove_file(path)?;
    }
    Ok(())
}
#[derive(Clone)]
pub(super) struct DialBudget {
    permits: Arc<Semaphore>,
    handshakes: Arc<Semaphore>,
    manual_admission: Option<Arc<Semaphore>>,
}

impl DialBudget {
    pub(super) fn reserve_incoming_handshake(mut self) -> Self {
        // A recovery-capable account must still accept a new inbound turn
        // while the prior device is unreachable on both ordinary lanes.
        self.manual_admission = Some(Arc::new(Semaphore::new(1)));
        self
    }
}
pub(super) fn start_transport(
    tasks: &mut tokio::task::JoinSet<()>,
    handle: &Handle2,
    endpoint: &Endpoint,
    lan: Option<wire::DirectLan2>,
    enabled: &[u8],
    target: Option<discovery::ContextTargets2>,
    stop: tokio::sync::watch::Receiver<bool>,
) -> DialBudget {
    let resources = handle.resources.clone();
    let permits = Arc::new(Semaphore::new(resources.connection_limit()));
    let handshakes = Arc::new(Semaphore::new(2));
    let listener_endpoint = endpoint.clone();
    let listener_handle = handle.clone();
    let listener_permits = permits.clone();
    let listener_handshakes = handshakes.clone();
    let listener_resources = resources.clone();

    let mut listener_stop = stop.clone();
    tasks.spawn(async move{
        let mut connections=tokio::task::JoinSet::new();
        loop{while connections.try_join_next().is_some(){} tokio::select!{
            _ = listener_stop.wait_for(|stop| *stop) => break,
            incoming=listener_endpoint.accept()=>{let Some(incoming)=incoming else{break};
                listener_handle.diagnostics.event(Event::ListenerIncoming);
                timing::event(timing::Event::IncomingAddressValidated,255,u64::from(incoming.remote_addr_validated()));
                if let Some(lan)=lan
                    && !matches!(incoming.remote_addr(), IncomingAddr::Ip(socket) if socket.ip() == IpAddr::V4(lan.peer()))
                { listener_handle.diagnostics.event(Event::ListenerPeerRejected);incoming.ignore(); continue; }
                // A late Initial from a cancelled connection cannot answer a
                // stateless QUIC Retry. Do not let it reserve either of our two
                // bounded TLS/admission slots. Address validation is not peer
                // authentication: all existing TLS/Hello/policy gates follow.
                let Some(incoming)=kilogram_transport_iroh::retry_unvalidated_incoming(incoming) else {
                    listener_handle.diagnostics.event(Event::ListenerAddressRetry);
                    continue;
                };
                let Ok(permit)=listener_permits.clone().try_acquire_owned()else{listener_resources.refused();incoming.refuse();continue};
                let Ok(handshake)=listener_handshakes.clone().try_acquire_owned()else{listener_resources.refused();incoming.refuse();continue};
                let handshake_count=listener_resources.handshake_started();
                let accounting=listener_resources.acquired();
                let endpoint=listener_endpoint.clone();let handle=listener_handle.clone();let deadline=Instant::now()+Duration::from_secs(30);
                connections.spawn(async move{let _permit=permit;let _accounting=accounting;
                    timing::event(timing::Event::InboundStage,255,1);
                    let result=async{
                        let connected = tokio::time::timeout(Duration::from_secs(15), async {
                            let pair = if lan.is_some() {
                                let source = incoming.remote_addr();
                                handle.call(move |owner| {
                                    if !owner.auto_discovery() { return Ok(None); }
                                    let IncomingAddr::Ip(socket) = source else {
                                        anyhow::bail!("LAN discovery requires an IP source");
                                    };
                                    let pair = owner.listener_pair(socket)?;
                                    pair.map(|pair| { let deadline = pair.candidate_deadline(Instant::now())?; Ok((pair, deadline)) }).transpose()
                                }).await.inspect_err(|_| handle.diagnostics.event(Event::ListenerPrerequisiteRejected))?
                            } else { None };
                            let source_deadline = pair.as_ref().map(|(_, deadline)| *deadline);
                            let tls_deadline = source_deadline.unwrap_or(deadline).min(Instant::now() + Duration::from_secs(15));
                            let connection = tokio::time::timeout_at(tokio::time::Instant::from_std(tls_deadline), incoming).await.context("hint source TLS deadline")?
                                .inspect_err(|_| handle.diagnostics.event(Event::ListenerActualTlsError))?;
                            Ok::<_, anyhow::Error>((connection, pair.map(|(pair, _)| pair), source_deadline))
                        }).await.context("TLS admission deadline");
                        if connected.is_err() { handle.diagnostics.event(Event::ListenerDeadline); }
                        if !matches!(&connected,Ok(Ok(_))) { handle.diagnostics.event(Event::ListenerTlsError); }
                        let (connection, pair, source_deadline) = connected??;
                        let _close=CloseOnFailure(connection.clone(),true);
                        if connection.alpn() == kilogram_protocol::recovery_direct_v1::ALPN {
                            ensure!(lan.is_none(), "Recovery listener is unavailable in LAN mode");
                            drop(handshake);
                            drop(handshake_count);
                            let _recovery = handle.recovery_streams.clone().try_acquire_owned()?;
                            return super::recovery_readout::serve(&handle, &connection, *endpoint.id().as_bytes())
                                .await.map_err(|_| anyhow::anyhow!("Recovery exchange refused or unavailable"));
                        }
                        ensure!(transport::event_link(&connection), "Event transport required");
                        timing::event(timing::Event::InboundStage,255,2);
                        let deadline = source_deadline.map_or(deadline, |end| deadline.min(end));
                        let admitted=tokio::time::timeout_at(tokio::time::Instant::from_std(deadline),admit_b(&handle,&endpoint,&connection,deadline,pair)).await;
                        if !matches!(&admitted,Ok(Ok(_))) { handle.diagnostics.event(Event::InboundAdmissionError); }
                        let result=match admitted{Ok(Ok(link))=>{
                            let c=link.c;
                            let peer=handle.call(move|owner|peer_budget_identity(owner,c)).await?;
                            let _peer=handle.resources.peer(peer)?;
                            drop(handshake);drop(handshake_count);
                            let ready = handle.direct_text_ready[context_index(c)].subscribe();
                            let sent = *ready.borrow();
                            let (wake, events) = tokio::sync::watch::channel(());
                            let reverse = ReverseWake { ready, sent, wake };
                            let signal = link_events::listen(&connection, &link, events).await?;
                            let notify = link_events::notify(&handle, &connection, &link, signal);
                            let session = async {
                            if group_transfer::supports_files(&connection) {
                                let (tx, rx) = mpsc::channel(2);
                                let route = async {
                                    file_transfer::route(&handle, &connection, &link, Some(tx)).await
                                        .inspect_err(|error| timing::link_branch_error(&link, 1, error))
                                };
                                let pull = async {
                                    file_transfer::pull(&handle, &connection, &link).await
                                        .inspect_err(|error| timing::link_branch_error(&link, 2, error))
                                };
                                let data = async {
                                    serve_b(&handle,&connection,&link,Some(rx),reverse).await
                                        .inspect_err(|error| timing::link_branch_error(&link, 3, error))
                                };
                                let rooms = group_transfer::run(&handle, &connection, &link, true);
                                tokio::try_join!(route, pull, data, rooms).map(|_| ())
                            } else {
                                serve_b(&handle,&connection,&link,None,reverse).await
                            }
                            };
                            tokio::try_join!(notify, session).map(|_| ())
                        },Ok(Err(e))=>Err(e),Err(e)=>Err(e.into())};
                        connection.close(0u32.into(),b"bounded connection ended");result}.await;
                    timing::event(timing::Event::InboundStage,255,if result.is_ok(){6}else{7});
                    if let Err(e)=result{eprintln!("od2_inbound_end {e:#}");}
                });
            },_ =connections.join_next(),if !connections.is_empty()=>{},
        }}
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    });
    for &c in enabled {
        if let Some(target) = &target {
            let mut stop = stop.clone();
            let dial = auto_dial(
                c,
                endpoint.clone(),
                handle.clone(),
                permits.clone(),
                handshakes.clone(),
                target[usize::from(c)].clone(),
            );
            tasks.spawn(async move {
                tokio::select! {
                    _ = stop.wait_for(|stop| *stop) => {}
                    _ = dial => {}
                }
            });
            continue;
        }
        spawn_manual(
            tasks,
            handle,
            endpoint,
            c,
            &DialBudget {
                permits: permits.clone(),
                handshakes: handshakes.clone(),
                manual_admission: None,
            },
            stop.clone(),
        );
    }
    DialBudget {
        permits,
        handshakes,
        manual_admission: None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ManualDial {
    Connect,
    WaitForChange,
    Retry,
}

fn manual_dial(owner: &mut Owner2, c: u8) -> Result<ManualDial> {
    if !owner.repository.installed(c)? || !owner.repository.relationship_ready(c)? {
        return Ok(ManualDial::Retry);
    }
    let snapshot = owner.snapshot(c)?;
    // Imports and role replacement invalidate either kind of context.
    // The passive peer is served by accept_bi, never by a dial permit.
    if snapshot.head.role == 1 || snapshot.spec.peer_locator.is_none() {
        return Ok(ManualDial::WaitForChange);
    }
    Ok(ManualDial::Connect)
}

pub(super) fn spawn_manual(
    tasks: &mut tokio::task::JoinSet<()>,
    handle: &Handle2,
    endpoint: &Endpoint,
    c: u8,
    budget: &DialBudget,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let endpoint = endpoint.clone();
    let handle = handle.clone();
    let budget = budget.clone();
    let mut changed = handle.transport_changes[context_index(c)].subscribe();
    tasks.spawn(async move{tokio::select!{
        _=stop.wait_for(|stop|*stop)=>{},
        _=async{
            'manual:loop{
                if handle.stop.load(Ordering::Acquire){break;}
                // Subscribe before checking the snapshot. A locator arriving
                // during the Owner call must still wake this task.
                drop(changed.borrow_and_update());
                let role = handle.call(move |owner| manual_dial(owner, c)).await;
                if matches!(role, Ok(ManualDial::WaitForChange)) {
                    if changed.changed().await.is_err() { break 'manual; }
                    continue 'manual;
                }
                if matches!(role, Ok(ManualDial::Connect)) {
                    let dial = async {
                        // Wait in order without holding a connection or one
                        // of the shared inbound/outbound handshake permits.
                        let manual_admission = match &budget.manual_admission {
                            Some(turns) => match turns.clone().acquire_owned().await {
                                Ok(turn) => Some(turn),
                                Err(_) => return,
                            },
                            None => None,
                        };
                        let Ok(_permit) = budget.permits.clone().try_acquire_owned() else { return; };
                        let Ok(handshake) = budget.handshakes.clone().try_acquire_owned() else { return; };
                        outbound_with_handshake(c, &handle, &endpoint, handshake, manual_admission).await;
                    };
                    tokio::select! { biased;
                        change = changed.changed() => { if change.is_err() { break 'manual; } continue 'manual; },
                        _ = dial => {}
                    }
                }
                tokio::select!{change=changed.changed()=>{if change.is_err(){break 'manual;}},_=tokio::time::sleep(Duration::from_millis(500))=>{}}
            }
        }=>{}
    }});
}

async fn outbound_with_handshake(
    c: u8,
    handle: &Handle2,
    endpoint: &Endpoint,
    handshake: tokio::sync::OwnedSemaphorePermit,
    manual_admission: Option<tokio::sync::OwnedSemaphorePermit>,
) {
    handle.diagnostics.attempt(c);
    let _accounting = handle.resources.acquired();
    let handshake_count = handle.resources.handshake_started();
    let deadline = Instant::now() + Duration::from_secs(30);
    let outcome = tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline),
        admit_a(handle, endpoint, c, deadline),
    )
    .await;
    if let Ok(Ok((connection, link))) = outcome {
        let _close = CloseOnFailure(connection.clone(), true);
        let outcome: Result<()> = async {
            let peer = handle.call(move |owner| peer_budget_identity(owner, c)).await?;
            let _peer = handle.resources.peer(peer)?;
            drop(handshake);
            drop(handshake_count);
            drop(manual_admission);
            handle.diagnostics.stage(c, DialStage::FreshProtocol);
            let mut signal = link_events::connect(&connection, &link).await?;
            let fresh = fresh_a(handle, &connection, &link).await
                .inspect_err(|error| timing::link_branch_error(&link, 4, error));
            handle.diagnostics.fresh(c, fresh.is_ok());
            let resumed = fresh?;
            #[cfg(all(test, feature = "verification-scoped-fixture"))]
            timing::phase("Serving", c);
            handle.diagnostics.stage(c, DialStage::Serving);
            let data = async {
                let mut cursor = 1;
                let mut text_ready = handle.direct_text_ready[context_index(c)].subscribe();
                let mut full_round = true;
                loop {
                    // A turn checks current authority and retained debt. This
                    // hint only skips the next sleep after a local commit.
                    text_ready.borrow_and_update();
                    let active = data_round_a(
                        handle, &connection, &link, &mut cursor, full_round, &text_ready,
                    ).await?;
                    // Initial admission and every unfinished exchange owe Head.
                    // Only a new wake from a fully parked session may defer it.
                    full_round = active;
                    link_events::next_turn(&mut signal, &mut text_ready, &link, active).await?;
                }
                #[allow(unreachable_code)]
                Ok::<_, anyhow::Error>(())
            };
            if group_transfer::supports_files(&connection) {
                let negotiate = || async {
                    #[cfg(all(test, feature = "verification-scoped-fixture"))]
                    {
                        timing::phase("negotiate_begin", c);
                        eprintln!("ack_trace_negotiate_begin c={c}");
                    }
                    file_transfer::negotiate(handle, &connection, &link).await
                        .inspect_err(|error| timing::link_branch_error(&link, 7, error))?;
                    #[cfg(all(test, feature = "verification-scoped-fixture"))]
                    {
                        timing::phase("negotiate_end", c);
                        eprintln!("ack_trace_negotiate_end c={c}");
                    }
                    Ok::<_, anyhow::Error>(())
                };
                let parallel_negotiation = resumed || group_transfer::supports_replies(&connection);
                if !parallel_negotiation {
                    negotiate().await?;
                }
                let pull = async {
                    file_transfer::pull(handle, &connection, &link).await
                        .inspect_err(|error| timing::link_branch_error(&link, 5, error))
                };
                let rooms = async {
                    group_transfer::run(handle, &connection, &link, false).await
                        .inspect_err(|error| timing::link_branch_error(&link, 6, error))
                };
                // Ready Direct sessions can exchange ordinary text and
                // receipts while Reply and file features negotiate. The
                // auxiliary workers still start only after their proofs.
                let auxiliary = async {
                    if parallel_negotiation {
                        negotiate().await?;
                    }
                    tokio::try_join!(pull, rooms)?;
                    Ok::<_, anyhow::Error>(())
                };
                let (tx, rx) = mpsc::channel(2);
                let reverse = serve_reverse(handle, &connection, &link, Some(rx));
                let route = async {
                    file_transfer::route(handle, &connection, &link, Some(tx)).await
                        .inspect_err(|error| timing::link_branch_error(&link, 8, error))
                };
                let data_status = async {
                    data.await.inspect_err(|error| timing::link_branch_error(&link, 9, error))
                };
                tokio::try_join!(route, auxiliary, data_status, reverse)?;
            } else {
                tokio::try_join!(data, serve_reverse(handle, &connection, &link, None))?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = outcome {
            timing::event(timing::Event::OutboundEnded, c, link.generation);
            eprintln!("od2_outbound_end context={c} {error:#}");
        }
        handle.diagnostics.stage(c, DialStage::Ended);
    } else {
        timing::event(
            timing::Event::AdmissionFailed,
            c,
            u64::from(outcome.is_err()),
        );
        handle.diagnostics.admission_error(c, outcome.is_err());
        match outcome {
            Ok(Err(error)) => {
                #[cfg(test)]
                if db::scoped_context_index(c).is_some() && handle.diagnostics.enabled() {
                    eprintln!("scoped_direct_admission context={c} {error:#}");
                }
                handle.diagnostics.error(Event::OutboundAdmissionError, &error);
            }
            Err(_) => handle.diagnostics.event(Event::OutboundAdmissionTimeout),
            _ => {}
        }
    }
}

fn peer_budget_identity(owner: &mut Owner2, c: u8) -> Result<Id> {
    let s = owner.snapshot(c)?;
    Ok(s.context_ref.map_or(s.spec.accounts[usize::from(1 - s.head.role)],
        |reference| reference.relationship))
}

fn retry_delay(failures: u32, jitter: u16) -> Duration {
    let upper = 1000u64
        .checked_shl(failures.min(4))
        .unwrap_or(16_000)
        .min(15_000);
    let lower = upper / 2;
    Duration::from_millis(lower + u64::from(jitter) % (upper - lower + 1))
}

async fn auto_dial(
    slot: u8,
    endpoint: Endpoint,
    handle: Handle2,
    permits: Arc<Semaphore>,
    handshakes: Arc<Semaphore>,
    mut target: discovery::TargetChanges2,
) {
    handle.diagnostics.stage(slot, DialStage::RoleCheck);
    let role = handle
        .call(move |owner| Ok(owner.snapshot(slot)?.head.role))
        .await;
    if !matches!(role, Ok(0)) {
        handle.diagnostics.stage(slot, DialStage::NotDialer);
        return;
    }
    handle.diagnostics.stage(slot, DialStage::WaitingTarget);
    'target: loop {
        let Ok(observed) = target.wait_for(Option::is_some).await else {
            return;
        };
        drop(observed);
        let mut failures = 0u32;
        loop {
            tokio::select! {
                biased;
                next = target.changed() => {
                    if next.is_err() { return; }
                    continue 'target;
                }
                permit = permits.clone().acquire_owned() => {
                    let Ok(_permit) = permit else { return };
                    let handshake=tokio::select! {
                        biased;
                        next=target.changed()=>{if next.is_err(){return;}continue 'target;}
                        permit=handshakes.clone().acquire_owned()=>{let Ok(permit)=permit else{return};permit}
                    };
                    tokio::select! {
                        biased;
                        next = target.changed() => {
                            if next.is_err() { return; }
                            continue 'target;
                        }
                    _ = outbound_with_handshake(slot, &handle, &endpoint, handshake, None) => {}
                    }
                }
            }
            let jitter = shared_admin::random::<2>()
                .map(u16::from_ne_bytes)
                .unwrap_or(0);
            let delay = retry_delay(failures, jitter);
            failures = failures.saturating_add(1);
            tokio::select! {
                biased;
                next = target.changed() => {
                    if next.is_err() { return; }
                    continue 'target;
                }
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}

pub async fn run(profile: config::Profile2) -> Result<()> {
    let _diagnostic_report = timing::Report;
    profile.validate()?;
    let lan = profile.route.lan();
    let auto = !profile.lan_discovery.is_manual();
    let mut interface = if !auto && let Some(lan) = lan {
        let subscription = lan::InterfaceUpdates::subscribe()?;
        lan::verify_interface(lan)?;
        Some(subscription)
    } else {
        None
    };
    let mut repository = db::RuntimeRepository::open(
        kilogram_state::StateDirectoryLock::acquire(&profile.state_dir)?,
        profile.owner()?,
        profile.db_config(),
    )?;
    ensure!(
        !repository.is_contacts(),
        "Account layout requires its account runtime configuration; legacy profile preserved"
    );
    let saved = repository.profile()?;
    ensure!(
        saved.enrollment.device == parse_id(&profile.device)?
            && saved.contexts
                == [
                    parse_id(&profile.contexts[0])?,
                    parse_id(&profile.contexts[1])?
                ],
        "profile Device/context pins"
    );
    let mut owner = Owner2::new(repository, profile.route.clone(), profile.enabled.clone())?;
    let diagnostic_sink = profile
        .ipc_file
        .parent()
        .and_then(Path::parent)
        .and_then(DiagnosticSink::open);
    owner.diagnostics = Arc::new(Counters::new(diagnostic_sink.is_some()));
    std::fs::create_dir_all(&profile.locator_directory)?;
    unpublish_previous_instance(&mut owner, &profile.locator_directory)?;
    let instance = shared_admin::random()?;
    let endpoint = if auto {
        owner.select_auto_discovery();
        None
    } else {
        let endpoint = transport::bind_fresh(&profile.route).await?;
        if lan.is_some() {
            owner.observe_lan_interface(Some(endpoint.clone()));
        }
        for c in &profile.enabled {
            // Local readable history remains available when current messaging permission is blocked.
            if let Err(error) = owner.require(*c, false) {
                eprintln!("od2_publication_pending context={c} {error:#}");
                continue;
            }
            owner.rotate_locator(*c, instance, &endpoint.addr())?;
            let raw = owner.export_locator(*c, instance, &endpoint.addr())?;
            let id = owner.snapshot(*c)?.head.context;
            match replace_public(
                &profile
                    .locator_directory
                    .join(format!("{}.locator", hex(&id))),
                &raw,
            ) {
                Ok(()) => owner.mark_exported(*c, &raw)?,
                Err(e) => eprintln!("od2_export_pending context={c} {e:#}"),
            }
        }
        Some(endpoint)
    };
    let account = owner.account()?;
    let (ipc, mut work) =
        RuntimeIpcServer::start_ordered2(profile.ipc_file.clone(), account, owner.device()).await?;
    let (handle, join) = owner_thread(owner)?;
    let mut tasks = tokio::task::JoinSet::new();
    let (stop_auto, auto_stop) = tokio::sync::watch::channel(false);
    #[cfg(windows)]
    let auto_task = auto.then(|| {
        tokio::spawn(super::lan_runtime::run(
            profile.clone(),
            instance,
            handle.clone(),
            auto_stop,
        ))
    });
    #[cfg(not(windows))]
    let _ = auto_stop;
    if let Some(endpoint) = &endpoint {
        let publication_endpoint = endpoint.clone();
        let publication_route = profile.route.clone();
        let publication_handle = handle.clone();
        let directory = profile.locator_directory.clone();
        let enabled = profile.enabled.clone();
        tasks.spawn(async move {
            use iroh::Watcher;
            let mut addresses = publication_endpoint.watch_addr();
            let mut catalogue = publication_handle.catalogue_changes.subscribe();
            let mut deadline = Some(Instant::now());
            loop {
                tokio::select! {
                    _ = owner_idle::wait_until(deadline) => {},
                    observed = lan::InterfaceUpdates::changed(&mut interface) => if !observed {
                        let _ = publication_handle.call(|owner| {
                            owner.observe_lan_interface(None);
                            Ok(())
                        }).await;
                        break;
                    },
                    event = addresses.updated() => if event.is_err() { break; },
                    event = catalogue.changed() => if event.is_err() { break; },
                }
                let address = addresses.get();
                // Windows can change the adapter or prefix without changing the
                // Iroh address set. Both notifications require the same check.
                deadline = None;
                if let Some(lan) = lan {
                    let current = lan::verify_interface(lan).is_ok()
                        && publication_route
                            .advertisement(&publication_endpoint)
                            .is_ok();
                    let verified = current.then(|| publication_endpoint.clone());
                    if publication_handle
                        .call(move |owner| {
                            owner.observe_lan_interface(verified);
                            Ok(())
                        })
                        .await
                        .is_err()
                        || !current
                    {
                        continue;
                    }
                }
                for c in &enabled {
                    let c = *c;
                    let addr = address.clone();
                    let publication = publication_handle
                        .call(move |owner| {
                            if owner.locator_needs_rotation(c, instance, &addr)? {
                                owner.rotate_locator(c, instance, &addr)?;
                            }
                            let raw = owner.export_locator(c, instance, &addr)?;
                            let id = owner.snapshot(c)?.head.context;
                            if owner.exported[context_index(c)]
                                == Some(wire::hash(wire::DESCRIPTOR, &raw))
                            {
                                return Ok((None, owner.publication_deadline(c)?));
                            }
                            Ok((Some((id, raw)), owner.publication_deadline(c)?))
                        })
                        .await;
                    let Ok((to_write, expires)) = publication else {
                        // Only failures use a retry. A policy or expiry change
                        // is still checked by the Owner at the write boundary.
                        let retry = Instant::now() + Duration::from_secs(2);
                        deadline = Some(deadline.map_or(retry, |d| d.min(retry)));
                        continue;
                    };
                    if let Ok(wall) = now()
                        && let Some(at) = owner_idle::wall_deadline(expires, wall)
                    {
                        deadline = Some(deadline.map_or(at, |d| d.min(at)));
                    }
                    if let Some((id, raw)) = to_write
                        && (replace_public(&directory.join(format!("{}.locator", hex(&id))), &raw).is_err()
                            || publication_handle.call(move |owner| owner.mark_exported(c, &raw)).await.is_err())
                    {
                        let retry = Instant::now() + Duration::from_secs(2);
                        deadline = Some(deadline.map_or(retry, |d| d.min(retry)));
                    }
                }
            }
        });
        start_transport(
            &mut tasks,
            &handle,
            endpoint,
            lan,
            &profile.enabled,
            None,
            stop_auto.subscribe(),
        );
        eprintln!(
            "od2_runtime_ready pid={} endpoint={}",
            std::process::id(),
            endpoint.id()
        );
    } else {
        eprintln!(
            "od2_runtime_ready pid={} endpoint=waiting-network",
            std::process::id()
        );
    }
    loop {
        let work = tokio::select! {
            work = work.recv() => work,
            _ = handle.finished() => break,
        };
        let Some(work) = work else { break };
        let (command, response) = work.into_parts();
        let shutdown = matches!(command, RuntimeIpcCommand::Shutdown);
        let result = match command {
            RuntimeIpcCommand::Shutdown => RuntimeIpcResponse::ShutdownAccepted,
            RuntimeIpcCommand::OrderedDialog { request } => {
                let manual = endpoint.as_ref().map(Endpoint::addr);
                let setting = profile.lan_discovery.clone();
                let outcome = handle
                    .call(move |owner| {
                        let addr = manual
                            .or_else(|| owner.endpoint.as_ref().map(|(_, addr)| addr.clone()));
                        ipc2(owner, &request, instance, addr.as_ref(), &setting)
                    })
                    .await;
                match outcome {
                    Ok(response) => RuntimeIpcResponse::OrderedDialog { response },
                    Err(e) => RuntimeIpcResponse::Error {
                        message: format!("{e:#}"),
                    },
                }
            }
            _ => RuntimeIpcResponse::Error {
                message: "UnsupportedProfile: ordinary IPC forbidden in runtime2".into(),
            },
        };
        let _ = response.send(result);
        if shutdown {
            break;
        }
    }
    if let Some(sink) = &diagnostic_sink {
        let _ = sink.record(
            DiagnosticKind::RuntimeStopping,
            Some(std::process::id()),
            Some(&hex(&instance)),
            &handle.diagnostics.snapshot(),
        );
    }
    stop_auto.send_replace(true);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    if let Some(endpoint) = endpoint {
        endpoint.close().await;
    }
    #[cfg(windows)]
    let mut network_join_ok = true;
    #[cfg(windows)]
    let network_shutdown = match auto_task {
        Some(task) => {
            let result = task.await;
            network_join_ok = result.is_ok();
            result
                .context("LAN Auto supervisor failed")
                .and_then(|result| result)
        }
        None => Ok(()),
    };
    #[cfg(windows)]
    if let Some(sink) = &diagnostic_sink {
        let _ = sink.record(DiagnosticKind::RuntimeNetworkStopped, Some(std::process::id()), Some(&hex(&instance)),
            &serde_json::json!({"network_ok":network_shutdown.is_ok(),"network_join_ok":network_join_ok,"counters":handle.diagnostics.snapshot()}));
    }
    handle.stop.store(true, Ordering::Release);
    let ipc_shutdown = ipc.shutdown().await;
    let owner_join = join.join().map_err(|_| anyhow::anyhow!("owner panicked"));
    if let Some(sink) = &diagnostic_sink {
        #[cfg(windows)]
        let network_ok = network_shutdown.is_ok();
        #[cfg(not(windows))]
        let network_ok = true;
        #[cfg(not(windows))]
        let network_join_ok = true;
        let _ = sink.record(DiagnosticKind::RuntimeFinal, Some(std::process::id()), Some(&hex(&instance)),
            &serde_json::json!({"network_ok":network_ok,"network_join_ok":network_join_ok,"ipc_ok":ipc_shutdown.is_ok(),"owner_join_ok":owner_join.is_ok(),"counters":handle.diagnostics.snapshot()}));
    }
    owner_join?;
    ipc_shutdown?;
    #[cfg(windows)]
    network_shutdown?;
    Ok(())
}
fn ipc2(
    owner: &mut Owner2,
    raw: &[u8],
    instance: Id,
    addr: Option<&iroh::EndpointAddr>,
    setting: &LanDiscovery2,
) -> Result<Vec<u8>> {
    let value = wire::decode(raw, 32 * 1024)?;
    let f = value.list()?;
    ensure!(
        f.len() >= 2 && f[0].uint()? == 2,
        "UnsupportedProfile: nested IPC version"
    );
    let opcode = f[1].uint()?;
    let c = |value: &Value| -> Result<u8> {
        let c = value.uint()?;
        ensure!(c < 2, "context slot");
        Ok(c as u8)
    };
    let result = match opcode {
        1 => {
            let _timing = timing::span(timing::Metric::Status);
            value.fields(2)?;
            let auto = owner.auto_discovery();
            let mut lan_current =
                addr.is_some_and(|addr| owner.check_lan_advertisement(addr).is_ok());
            if !auto && !lan_current {
                owner.observe_lan_interface(None);
            }
            let mut contexts = Vec::new();
            for c in owner.enabled.clone() {
                if !owner.repository.installed(c)? {
                    contexts.push(serde_json::json!({"slot":c,"installed":false,"active":false,"publication_ready":false,"counts":owner.repository.counts(c)?}));
                    continue;
                }
                let s = owner.snapshot(c)?;
                let counts = owner.repository.counts(c)?;
                let lease = owner
                    .require(c, false)
                    .ok()
                    .and_then(|(verified, _)| owner.live_lease(c, &verified).ok());
                let live_admitted = lease.is_some();
                let lease_expires = lease.map(|(deadline, _)| deadline);
                let publication_ready =
                    addr.is_some_and(|addr| owner.export_locator(c, instance, addr).is_ok());
                let policy_error = now()
                    .and_then(|wall| owner.current(&s, wall))
                    .err()
                    .map(|e| format!("{e:#}"));
                let native = if s.head.phase == 3 {
                    let n = owner.native(c, &s)?;
                    let g = n.guard()?;
                    serde_json::json!({"own_next":g.own().next,"peer_next":g.peer().next,"own_g":g.own().g,"peer_g":g.peer().g,"own_index":g.own().index,"peer_index":g.peer().index,"own_first":g.own().first.map(|id|hex(&id)),"rotate_due":g.rotate_due()})
                } else {
                    serde_json::Value::Null
                };
                let details = serde_json::json!({"native":native,"native_hash":s.head.native_hash.map(|id|hex(&id)),"offer":s.head.offer.map(|id|hex(&id)),"grant":s.head.grant.map(|id|hex(&id)),"readies":s.head.ready.iter().map(|r|r.as_ref().map(|r|hex(&wire::hash(b"",r)))).collect::<Vec<_>>(),"current_consent":wire::ParsedConsent2::parse(&s.spec.consent).ok().map(|v|hex(&v.reference())),"selected_hash":hex(&wire::hash(b"",&s.selection.proof)),"policy_generation":s.profile.policy_generation,"wall_high_water":s.profile.wall_high_water});
                let mut row = serde_json::json!({"slot":c,"live_admitted":live_admitted,"lease_expires":lease_expires,"context":hex(&s.head.context),"role":s.head.role,"phase":s.head.phase,"active":s.head.active,"native_generation":s.head.native_generation,"d":s.head.dialog.map(|x|hex(&x)),"e":s.head.epoch.map(|x|hex(&x)),"sid":s.head.sid,"q":s.head.mode_ref.map(|x|hex(&x)),"blocked":s.head.blocked,"own_locator_revision":s.spec.own_locator_revision,"peer_locator_revision":s.spec.peer_locator_revision,"publication_ready":publication_ready,"file_exported":owner.exported[context_index(c)].is_some(),"policy_error":policy_error,"counts":counts,"details":details});
                if let Some((_, Some(socket))) = lease {
                    row["selected_lan_peer"] = serde_json::json!(socket);
                }
                // is_internet denotes Auto, not the existing strict RelayOnly mode.
                // Report the actual selected path for both, under the same lease gates.
                if live_admitted
                    && s.head.active
                    && s.head.phase == 3
                    && (owner.route.is_internet()
                        || owner.route.base().policy
                            == kilogram_transport_iroh::RoutePolicy::RelayOnly)
                    && let Some(lease) = owner.leases[context_index(c)].as_ref()
                    && let Some(path) = lease.connection.paths().iter().find(|p| p.is_selected())
                {
                    match path.remote_addr() {
                        iroh::TransportAddr::Ip(_) => row["selected_route"] = "direct".into(),
                        iroh::TransportAddr::Relay(_) => row["selected_route"] = "relay".into(),
                        _ => {}
                    }
                }
                contexts.push(row);
            }
            owner.stats.aborted_packet_calls = owner.stats.packet_attempts.saturating_sub(
                owner.stats.committed_encrypt
                    + owner.stats.committed_decrypt
                    + owner.stats.ambiguous_packet_calls,
            );
            let mut discovery = None;
            if auto {
                lan_current &= owner
                    .network_freshness()
                    .is_some_and(|token| token.is_current());
                if !lan_current {
                    for row in &mut contexts {
                        if let Some(fields) = row.as_object_mut()
                            && fields.contains_key("live_admitted")
                        {
                            fields.insert("live_admitted".into(), false.into());
                            fields.insert("lease_expires".into(), serde_json::Value::Null);
                            fields.remove("selected_lan_peer");
                            fields.remove("selected_route");
                            fields.insert("publication_ready".into(), false.into());
                        }
                    }
                }
                let state = if !lan_current {
                    DiscoveryStatus2::WaitingNetwork
                } else if contexts
                    .iter()
                    .all(|row| row["active"] == true && row["live_admitted"] == true)
                {
                    DiscoveryStatus2::Connected
                } else if contexts
                    .iter()
                    .any(|row| !row["policy_error"].is_null() || row["publication_ready"] != true)
                {
                    DiscoveryStatus2::WaitingPolicy
                } else if owner
                    .snapshot(0)
                    .and_then(|s| owner.pair_for(&s, now()?).map(|pair| pair.is_some()))
                    .unwrap_or(false)
                {
                    DiscoveryStatus2::Retrying
                } else {
                    DiscoveryStatus2::Discovering
                };
                discovery = Some(DiscoveryView2 {
                    selection: setting.clone(),
                    state,
                });
            }
            let observed_endpoint = if owner.route.lan().is_some() {
                addr.filter(|_| lan_current)
            } else {
                owner.endpoint.as_ref().map(|(_, addr)| addr)
            };
            let mut report = serde_json::json!({"version":2,"runtime_pid":std::process::id(),"runtime_instance":hex(&instance),"contexts":contexts,"stats":owner.stats,"window":owner.window.snapshot(),"resources":owner.resources.snapshot(),"endpoint":observed_endpoint.map(|addr|serde_json::json!({"id":hex(addr.id.as_bytes()),"ips":addr.ip_addrs().collect::<Vec<_>>(),"relays":addr.relay_urls().map(|u|u.as_str()).collect::<Vec<_>>()})),"route":config::profile_route(&owner.route),"root_generation":owner.repository.generation(),"backend":owner.repository.backend_stats()?});
            if owner.diagnostics.enabled() {
                report["stats"]["lab_diagnostics_v1"] = owner.diagnostics.snapshot();
            }
            if let Some(discovery) = discovery {
                report["lan_discovery"] = serde_json::to_value(discovery)?;
            }
            b(serde_json::to_vec(&report)?)
        }
        2 => {
            let f = value.fields(5)?;
            let outcome = owner.queue(c(&f[2])?, f[3].fixed()?, f[4].text()?.to_owned())?;
            a([u(outcome.queue_sequence), opt(outcome.event.map(b))])
        }
        3 => {
            let f = value.fields(4)?;
            let c = c(&f[2])?;
            let request = f[3].fixed()?;
            let outcome = owner.repository.request(c, request)?;
            let delivery = owner.repository.request_delivery(c, request)?;
            opt(match outcome {
                Some((o, _)) => Some(a([
                    u(o.queue_sequence),
                    opt(o.event.map(b)),
                    u(u64::from(delivery.context("request delivery missing")?)),
                ])),
                None => None,
            })
        }
        4 => {
            let f = value.fields(5)?;
            let cursor = f[3]
                .option()?
                .map(|v| -> Result<db::HistoryCursor> {
                    Ok(db::HistoryCursor::from_bytes(v.bytes()?)?)
                })
                .transpose()?;
            b(owner
                .repository
                .history(c(&f[2])?, cursor.as_ref(), usize::try_from(f[4].uint()?)?)?
                .encode_json()?)
        }
        5 => {
            let f = value.fields(4)?;
            owner.import_locator(c(&f[2])?, f[3].bytes()?.to_vec())?;
            a([])
        }
        6 => {
            let f = value.fields(3)?;
            b(owner.export_locator(c(&f[2])?, instance, addr.context("LocatorUnavailable")?)?)
        }
        7 => {
            let f = value.fields(3)?;
            owner.snapshot(c(&f[2])?)?;
            a([])
        }
        8 => {
            let f = value.fields(3)?;
            owner.import_authority(f[2].bytes()?.to_vec())?;
            a([])
        }
        9 => {
            let f = value.fields(6)?;
            ensure!(f[5].uint()? <= 1, "consent import kind");
            owner.import_consent(
                c(&f[2])?,
                f[4].bytes()?.to_vec(),
                f[3].fixed()?,
                f[5].uint()? == 1,
            )?;
            a([])
        }
        10 => {
            let f = value.fields(3)?;
            let before = owner.repository.generation();
            admin::install(&mut owner.repository, f[2].bytes()?)?;
            if owner.repository.generation() != before {
                owner.invalidate();
            }
            a([])
        }
        12 => {
            let f = value.fields(4)?;
            b(owner.public_import_begin(usize::try_from(f[2].uint()?)?, f[3].fixed()?)?)
        }
        13 => {
            let f = value.fields(5)?;
            owner.public_import_part(
                f[2].fixed()?,
                usize::try_from(f[3].uint()?)?,
                f[4].bytes()?,
            )?;
            a([])
        }
        14 => {
            let f = value.fields(3)?;
            owner.public_import_finish(f[2].fixed()?)?;
            a([])
        }
        15 => {
            let f = value.fields(5)?;
            let c = c(&f[2])?;
            let raw = owner.export_locator(c, instance, addr.context("LocatorUnavailable")?)?;
            ensure!(
                wire::hash(b"", &raw) == f[4].fixed::<32>()?,
                "locator changed before export"
            );
            let path = Path::new(f[3].text()?);
            shared_admin::write_public(
                path,
                &raw,
                &owner.repository.state_directory().canonicalize()?,
            )?;
            a([])
        }
        HISTORY_ANCHOR_OPCODE | HISTORY_FOLLOW_OPCODE => {
            let (slot, completed) = if opcode == HISTORY_ANCHOR_OPCODE {
                (c(&value.fields(3)?[2])?, None)
            } else {
                let fields = value.fields(4)?;
                (
                    c(&fields[2])?,
                    Some(db::HistoryCursor::from_bytes(fields[3].bytes()?)?),
                )
            };
            let position = owner
                .repository
                .history_position(slot, completed.as_ref())?;
            a([
                b(position.context),
                b(position.view),
                a(position.frontiers.map(u)),
                a(position.next.map(u)),
                b(position.cursor.as_bytes()),
            ])
        }
        _ => anyhow::bail!("UnsupportedOperation"),
    };
    let cap = if matches!(opcode, HISTORY_ANCHOR_OPCODE | HISTORY_FOLLOW_OPCODE) {
        HISTORY_POSITION_REPLY_CAP
    } else {
        48 * 1024
    };
    Ok(wire::encode(&a([u(2), u(opcode), result]), cap)?)
}
#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
