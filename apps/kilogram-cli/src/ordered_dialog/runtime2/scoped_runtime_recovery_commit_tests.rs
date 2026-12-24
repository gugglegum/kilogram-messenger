//! Controlled recovery approvals using established synthetic Owners. Both
//! original processes are available for this transaction test.
use super::*;
use kilogram_protocol::{
    groups_v1 as group, recovery_direct_v1 as direct, recovery_route_v1::ReadKey,
};
use kilogram_state::{
    PreparationTarget, PreparedDirect, RecoveryPairAddress, ScopedRecoveryDescriptor,
    ScopedRecoveryPeerPin,
};

const ROLES: [direct::Role; 2] = [direct::Role::Coordinator, direct::Role::Partner];

fn commit(owner: &mut Owner2, op: db::AccountOperation) -> Result<()> {
    let generation = owner.repository.generation();
    owner
        .repository
        .account_commit(generation, shared_admin::random()?, op, &mut || Ok(()))?;
    Ok(())
}

pub(in super::super) fn migrate(owner: &mut Owner2) -> Result<()> {
    let marker = |layout: db::groups::Layout| -> Result<_> {
        Ok(db::groups::GroupsUpgrade {
            source_generation: layout.generation,
            source_digest: layout.digest,
            token: shared_admin::random()?,
        })
    };
    let forward = marker(owner.repository.forwarding_layout()?)?;
    commit(owner, db::AccountOperation::InitializeForwarding(forward))?;
    let notifications = marker(owner.repository.notifications_layout()?)?;
    commit(
        owner,
        db::AccountOperation::InitializeNotifications(notifications),
    )?;
    let recovery = marker(owner.repository.recovery_continuity_layout()?)?;
    commit(
        owner,
        db::AccountOperation::InitializeRecoveryContinuity(recovery),
    )?;
    owner.recover()
}

fn routes() -> Result<([DeviceIdentity; 2], [ReadKey; 2])> {
    let keys = [DeviceIdentity::generate()?, DeviceIdentity::generate()?];
    let dirs = [
        ReadKey::new(*keys[0].device_id().as_bytes(), shared_admin::random()?)?,
        ReadKey::new(*keys[1].device_id().as_bytes(), shared_admin::random()?)?,
    ];
    Ok((keys, dirs))
}

fn retained(
    before: [&Before; 2],
    signing: &[db::ScopedPairKeys; 2],
) -> Result<[db::ReadyDirectRecovery; 2]> {
    let (publisher, directions) = routes()?;
    let raw = &before[0].snapshots[0].spec.credentials;
    let grants = [grant(&raw[0])?, grant(&raw[1])?];
    let anchor = direct::Anchor {
        request: shared_admin::random()?,
        routes: [directions[0].commitment()?, directions[1].commitment()?],
        initial: direct::Predecessor {
            pair: shared_admin::random()?,
            scope: grants[0].floor().scope,
            generation: 0,
            checkpoint: shared_admin::random()?,
            lanes: before[0].snapshots.each_ref().map(|s| s.head.context),
            epochs: [
                before[0].snapshots[0]
                    .head
                    .epoch
                    .context("first old epoch missing")?,
                before[0].snapshots[1]
                    .head
                    .epoch
                    .context("second old epoch missing")?,
            ],
            floors: grants.each_ref().map(|grant| grant.floor()),
        },
    };
    let devices = signing.each_ref().map(db::ScopedPairKeys::signing);
    let endorsements = [anchor.sign(&devices[0])?, anchor.sign(&devices[1])?];
    let digest = anchor.verify(endorsements.each_ref(), grants.each_ref())?;
    let ready = [
        anchor.ready(&devices[0], ROLES[0], digest)?,
        anchor.ready(&devices[1], ROLES[1], digest)?,
    ];
    let build = |index: usize| -> Result<_> {
        let owned = &before[index].snapshots[0];
        let card = owned
            .context_ref
            .context("old reference missing")?
            .relationship;
        let slot = (db::scoped_context_index(owned.context_ordinal).context("not a scoped lane")?
            / 2) as u8;
        let [own, peer] = [grants[index].floor(), grants[1 - index].floor()];
        Ok(db::ReadyDirectRecovery {
            proof: PreparedDirect::from_proofs(
                slot,
                PreparationTarget::Scoped(RecoveryPairAddress {
                    card,
                    wire: anchor.initial.lanes,
                }),
                anchor.clone(),
                endorsements.clone(),
                ready.clone(),
                [
                    group::Limited::new(grants[0].encode()?)?,
                    group::Limited::new(grants[1].encode()?)?,
                ],
                ROLES[index],
                directions.clone(),
                Zeroizing::new(publisher[index].secret_bytes()),
            )?,
            descriptor: ScopedRecoveryDescriptor {
                scope: own.scope,
                authority: *own.authority.as_bytes(),
                device_revision: own.revision,
                inactive: false,
                derivation_nonce: *signing[index].authority_nonce()?.protected_bytes(),
                peers: vec![ScopedRecoveryPeerPin {
                    scope: peer.scope,
                    authority: *peer.authority.as_bytes(),
                    revision: peer.revision,
                    digest: peer.digest,
                }],
                wire: Some(anchor.initial.lanes),
                transition: None,
            },
        })
    };
    Ok([build(0)?, build(1)?])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryCase {
    ExactCommit,
    Discover,
    Renew,
    MutualRefusal,
    RefusalWithCommittedPeer,
}

async fn run(actors: &mut Accounts, slots: &[Vec<u8>], case: RecoveryCase) -> Result<()> {
    let lanes = [[slots[0][0], slots[0][1]], [slots[1][0], slots[1][1]]];
    // Finish both sides before either migration invalidates the first leases.
    for (node, pair) in lanes.into_iter().enumerate() {
        let handle = &actors.handles[node];
        progress::on_commit(handle, 60, async || {
            handle
                .call(move |owner| {
                    for c in pair {
                        let count = owner.repository.counts(c)?.sources;
                        ensure!(count <= 2, "Unexpected predecessor source");
                        if count != 2 || !owner.snapshot(c)?.head.active {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                })
                .await
        })
        .await
        .context("Old pair did not become Ready")?;
    }
    let reconnect = Instant::now();
    for handle in actors.handles.iter().take(2) {
        handle.call(migrate).await?;
    }
    // recover() closed both connections. A durable active head survives it.
    // Wait for this fixture's last primary negotiation on the *new* binding
    // before starting the deadline for the original. No polling inside a job.
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut common = None;
        for (node, pair) in lanes.into_iter().enumerate() {
            let handle = &actors.handles[node];
            let mut changes = handle.stored.subscribe();
            loop {
                changes.borrow_and_update();
                if let Some(binding) = handle
                    .call(move |owner| {
                        let c = pair[0];
                        let index = context_index(c);
                        let Some(lease) = &owner.leases[index] else {
                            return Ok(None);
                        };
                        let binding = lease.binding;
                        let wall = now()?;
                        if !owner.group_file_claims[index].is_some_and(|proof| {
                            proof.negotiation_binding == binding && proof.valid_at(wall)
                        }) {
                            return Ok(None);
                        }
                        Ok(owner.require(c, true).is_ok().then_some(binding))
                    })
                    .await?
                {
                    if let Some(previous) = common {
                        ensure!(previous == binding, "Different predecessor connections");
                    }
                    common = Some(binding);
                    break;
                }
                changes
                    .changed()
                    .await
                    .context("Owner closed before reconnect")?;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("Old pair reconnect after migration")??;
    eprintln!(
        "RECOVERY_ORIGINAL migration_reconnect_us={}",
        reconnect.elapsed().as_micros()
    );
    let c = lanes[0][0];
    let original = [217; 16];
    let body = "Original kept in the old recovery generation";
    let sender = &actors.handles[0];
    let receiver = &actors.handles[1];
    let start = Instant::now();
    sender
        .call(move |owner| owner.queue(c, original, body.into()))
        .await?;
    eprintln!(
        "RECOVERY_ORIGINAL queued_us={}",
        start.elapsed().as_micros()
    );
    progress::on_commit(sender, 30, async || {
        sender
            .call(move |owner| {
                let counts = owner.repository.counts(c)?;
                Ok(counts.queued == 0
                    && counts.debt == 0
                    && owner.repository.request_delivery(c, original)? == Some(2))
            })
            .await
    })
    .await
    .context("Old original was not acknowledged")?;
    eprintln!(
        "RECOVERY_ORIGINAL acknowledged_us={}",
        start.elapsed().as_micros()
    );
    let event = sender
        .call(move |owner| {
            let request = owner
                .repository
                .request(c, original)?
                .context("missing request")?;
            request.0.event.context("missing original")
        })
        .await?;
    // The durable receipt already implies a receiver commit. Check the
    // exact predecessor event before collecting the recovery frontiers.
    let target = lanes[1][0];
    receiver
        .call(move |owner| {
            ensure!(owner.repository.counts(target)?.sources == 3);
            let row = owner
                .repository
                .history_point(target, event)?
                .context("Missing received predecessor")?;
            ensure!(row.request == original && row.text == body);
            let receipt = owner
                .repository
                .receipt(target, row.role, row.ordinal)?
                .context("Missing predecessor receipt")?;
            ensure!(wire::ParsedReceipt2::parse(&receipt)?.fields().event == event);
            Ok(())
        })
        .await?;
    eprintln!(
        "RECOVERY_ORIGINAL verified_us={} delivery=2 debt=0",
        start.elapsed().as_micros()
    );
    let first = capture(actors, 0, lanes[0]).await?;
    let second = capture(actors, 1, lanes[1]).await?;
    let node_for_role = if first.snapshots[0].head.role == 0 {
        [0, 1]
    } else {
        [1, 0]
    };
    let before = [&first, &second];
    let (offers, approvals) = approve_exchange(actors, &first, &second).await?;
    let approvals_for_pair = approvals
        .each_ref()
        .map(|approval| approval.credential.clone());
    let decoded = [
        wire::ScopedPairOffer::decode(&offers[0].offer)?,
        wire::ScopedPairOffer::decode(&offers[1].offer)?,
    ];
    let (pair_intent, _) = wire::ScopedPairIntent::capture(decoded.each_ref(), now()?)?;
    let stages = prepare(&first, &second, offers, approvals, now()?)?;
    let old_a = lanes[node_for_role[0]][0];
    let old_b = lanes[node_for_role[1]][0];
    let signing = [
        actors.handles[node_for_role[0]]
            .call(move |owner| Ok(owner.repository.scoped_pair_keys(old_a)?))
            .await?,
        actors.handles[node_for_role[1]]
            .call(move |owner| Ok(owner.repository.scoped_pair_keys(old_b)?))
            .await?,
    ];
    let ready_pairs = retained(node_for_role.map(|node| before[node]), &signing)?;
    let prior = ready_pairs[0].proof.anchor().initial.clone();
    let (publishers, next_routes) = routes()?;
    let grants = [decoded[0].verify(now()?)?, decoded[1].verify(now()?)?];
    let encoded = [grants[0].encode()?, grants[1].encode()?];
    let selected = direct::Intent {
        request: REQUEST,
        prior: prior.clone(),
        next_generation: 1,
        next_floors: grants.each_ref().map(|grant| grant.floor()),
        next_epochs: stages[0].authorization.claim().next_epochs,
        history_boundary: group::digest(b"recovery fixture archive", &event),
        next_routes: [next_routes[0].commitment()?, next_routes[1].commitment()?],
    };
    let wall = now()?;
    let checked = selected.clone().check(&prior, grants.each_ref())?;
    let choice = checked.select(&stages[node_for_role[0]].local_keys.signing())?;
    let consents = [
        checked.consent(
            &stages[node_for_role[0]].local_keys.signing(),
            ROLES[0],
            1,
            wall,
        )?,
        checked.consent(
            &stages[node_for_role[1]].local_keys.signing(),
            ROLES[1],
            1,
            wall,
        )?,
    ];
    if case == RecoveryCase::ExactCommit {
        // Drain the obsolete pair before long, serialized cutover fixture jobs
        // can strand an ordinary reconnect in the same Owner queue.
        start_recovery_only_streams(actors, node_for_role).await?;
        println!("RECOVERY_COMMIT_BOUNDARY drained_ordinary_listeners=2 new_endpoints=2 ordinary_owner_retained=true");
    }
    let mut prepared = Vec::new();
    for (index, row) in ready_pairs.into_iter().enumerate() {
        let node = node_for_role[index];
        let slot = row.proof.slot();
        let stage = stages[node].clone();
        let pair = db::ScopedPairPrepare {
            slot,
            card: stage.target.relationship,
            local_role: index as u8,
            intent: pair_intent.clone(),
            grants: encoded.clone(),
            approvals: approvals_for_pair.clone(),
            cutover: None,
        };
        let scope = db::RecoveryScope::Direct {
            slot,
            pair: prior.pair,
            generation: 0,
        };
        let selection = db::DirectRecoverySelection {
            slot,
            intent: selected.clone(),
            grants: [
                group::Limited::new(encoded[0].clone())?,
                group::Limited::new(encoded[1].clone())?,
            ],
            choice: choice.clone(),
            wall,
        };
        let consent = consents.clone();
        let next = next_routes.clone();
        let publisher = Zeroizing::new(publishers[index].secret_bytes());
        prepared.push(
            actors.handles[node]
                .call(move |owner| {
                    commit(
                        owner,
                        db::AccountOperation::SaveDirectRecoveryPreparation {
                            ready: Box::new(row),
                            wall,
                        },
                    )?;
                    for edit in [
                        db::RecoverySettingsEdit::Scope {
                            scope,
                            allowed: true,
                        },
                        db::RecoverySettingsEdit::Network(true),
                    ] {
                        let expected = owner.repository.recovery_settings()?.generation;
                        commit(
                            owner,
                            db::AccountOperation::RecoverySettings(db::RecoverySettingsUpdate {
                                expected,
                                edit,
                            }),
                        )?;
                    }
                    commit(
                        owner,
                        db::AccountOperation::SelectDirectRecovery(Box::new(selection)),
                    )?;
                    for signed in consent {
                        commit(
                            owner,
                            db::AccountOperation::ConfirmDirectRecovery(Box::new(
                                db::DirectRecoveryConsent {
                                    slot,
                                    scope,
                                    signed,
                                    wall,
                                },
                            )),
                        )?;
                    }
                    let cutover = owner
                        .repository
                        .direct_recovery_cutover(slot)?
                        .context("selection lost")?;
                    let durable = db::DirectRecoveryStage::prepare(
                        &cutover,
                        pair,
                        stage.lanes,
                        stage.local_keys,
                        next,
                        publisher,
                    )?;
                    commit(
                        owner,
                        db::AccountOperation::SaveDirectRecoveryStage(Box::new(
                            db::SaveDirectRecoveryStage {
                                scope,
                                stage: durable,
                                wall,
                            },
                        )),
                    )?;
                    owner.recover()?;
                    let cutover = owner
                        .repository
                        .direct_recovery_cutover(slot)?
                        .context("prepared cutover lost")?;
                    let proof = cutover
                        .prepared(ROLES[index])
                        .context("own prepared proof missing")?
                        .clone();
                    Ok((scope, slot, proof))
                })
                .await?,
        );
    }
    if case == RecoveryCase::MutualRefusal {
        return prove_mutual_refusal(actors, node_for_role, &prepared, lanes, event).await;
    }
    if case == RecoveryCase::RefusalWithCommittedPeer {
        return prove_refusal_with_committed_peer(actors, node_for_role, &prepared, lanes, event).await;
    }
    let digest = checked.verify_preparations([&prepared[0].2, &prepared[1].2])?;
    let receipts = [
        checked.committed(
            &stages[node_for_role[0]].local_keys.signing(),
            ROLES[0],
            digest,
        )?,
        checked.committed(
            &stages[node_for_role[1]].local_keys.signing(),
            ROLES[1],
            digest,
        )?,
    ];
    if case == RecoveryCase::Discover {
        for (node, endpoint) in actors.endpoints.iter().take(2).enumerate() {
            let address = endpoint.addr();
            actors.handles[node]
                .call(move |owner| {
                    owner.endpoint = Some(([124 + node as u8; 32], address));
                    Ok(())
                })
                .await?;
            transport::enable_account_recovery(
                endpoint, false, false, true, true, true, true, true,
            );
        }
        discovered_readback(
            actors,
            node_for_role,
            std::array::from_fn(|role| prepared[role].1),
            &receipts,
        )
        .await?;
        let mut reopened_originals = [[0; 32]; 2];
        for (role, node) in node_for_role.into_iter().enumerate() {
            let slot = prepared[role].1;
            let context = db::scoped_context_at(slot * 2).context("recovered ordinary context")?;
            let request = recovered_original_request(role);
            let expected = receipts[role].clone();
            let former = before[node].snapshots[0]
                .context_ref
                .context("old card lost")?;
            reopened_originals[role] = actors.handles[node]
                .call(move |owner| {
                    owner.recover()?;
                    let row = owner
                        .repository
                        .direct_recovery_cutover(slot)?
                        .context("automatic commit lost")?;
                    let subject = expected.data.subject;
                    ensure!(row.local_receipt(subject.request, subject.intent)? == Some(&expected));
                    ensure!(
                        owner
                            .repository
                            .archived_direct_point(former, 0, event)?
                            .is_some_and(|row| row.text == body)
                    );
                    ensure!(owner.repository.request_delivery(context, request)? == Some(2));
                    ensure!(owner.repository.counts(context)?.debt == 0);
                    owner.repository.request(context, request)?
                        .context("reopened original request missing")?.0.event
                        .context("reopened original missing")
                })
                .await?;
        }
        for (role, event) in reopened_originals.into_iter().enumerate() {
            let remote = 1 - role;
            let context = db::scoped_context_at(prepared[remote].1 * 2)
                .context("reopened recipient context")?;
            let occurrences = actors.history(node_for_role[remote], context).await?.into_iter()
                .filter(|(id, _, text)| id == &event && text == RECOVERED_ORIGINALS[role]).count();
            ensure!(occurrences == 1, "recipient reopen lost or duplicated the recovered original");
        }
        println!(
            "RECOVERY_AUTOMATIC_INSTALL peer_prepared_on_real_stream=true both_owner_installs=true exact_history_after_reopen=true durable_ack_reopened=true originals_once=true"
        );
        return Ok(());
    }
    if case == RecoveryCase::Renew {
        return prove_staged_renewal(actors, node_for_role, &prepared, wall).await;
    }
    let mut retained_receipts = Vec::new();
    for (index, node) in node_for_role.into_iter().enumerate() {
        let (scope, slot, _) = &prepared[index];
        let (scope, slot) = (*scope, *slot);
        let remote_proof = prepared[1 - index].2.clone();
        let receipt = receipts[index].clone();
        let ctx = lanes[node][0];
        let former = before[node].snapshots[0]
            .context_ref
            .context("old card lost")?;
        retained_receipts.push(
            actors.handles[node]
                .call(move |owner| {
                    commit(
                        owner,
                        db::AccountOperation::RecordDirectRecoveryPeerPrepared(
                            db::DirectRecoveryPeerPrepared {
                                scope,
                                proof: remote_proof,
                                wall,
                            },
                        ),
                    )?;
                    let commit_data = db::CommitDirectRecovery {
                        scope,
                        receipt: receipt.clone(),
                        wall,
                    };
                    let old = owner.repository.generation();
                    let action = shared_admin::random()?;
                    ensure!(matches!(
                        owner.repository.account_commit(
                            old,
                            action,
                            db::AccountOperation::CommitDirectRecovery(commit_data.clone()),
                            &mut || Err(db::Error::PolicyRejected("withheld fixture commit"))
                        ),
                        Err(db::Error::PolicyRejected("withheld fixture commit"))
                    ));
                    assert_eq!(owner.repository.generation(), old);
                    assert!(owner.repository.history_point(ctx, event)?.is_some());
                    owner.repository.account_commit(
                        old,
                        action,
                        db::AccountOperation::CommitDirectRecovery(commit_data),
                        &mut || Ok(()),
                    )?;
                    owner.reload_scoped_device(ctx)?;
                    owner.reload_scoped_device(ctx + 1)?;
                    owner.recover()?;
                    let actual = owner
                        .repository
                        .direct_recovery_cutover(slot)?
                        .context("commit lost")?;
                    assert!(actual.phase() == db::DirectRecoveryPhase::LocalCommitted);
                    let retained = actual
                        .local_receipt(receipt.data.subject.request, receipt.data.subject.intent)?
                        .context("exact commit receipt lost")?;
                    assert!(retained == &receipt, "durable recovery receipt changed");
                    assert!(
                        owner
                            .repository
                            .archived_direct_point(former, 0, event)?
                            .is_some_and(|row| row.text == body)
                    );
                    if node == 0 {
                        assert!(
                            owner
                                .repository
                                .archived_direct_request(former, 0, original)?
                                .is_some_and(|record| record.event == Some(event))
                        );
                    }
                    Ok(retained.clone())
                })
                .await?,
        );
    }
    for (node, endpoint) in actors.endpoints.iter().take(2).enumerate() {
        let address = endpoint.addr();
        actors.handles[node]
            .call(move |owner| {
                owner.endpoint = Some(([124 + node as u8; 32], address));
                Ok(())
            })
            .await?;
        transport::enable_account_recovery(endpoint, false, false, true, true, true, true, true);
    }
    for (index, node) in node_for_role.into_iter().enumerate() {
        let slot = prepared[index].1;
        let peer = retained_receipts[1 - index].clone();
        let former = before[node].snapshots[0]
            .context_ref
            .context("old card lost")?;
        if index == 0 {
            let own = retained_receipts[index].data.subject;
            let endpoint = &actors.endpoints[node];
            let remote = actors.endpoints[1 - node].addr();
            let connection = tokio::time::timeout(
                Duration::from_secs(8),
                endpoint.connect(remote, direct::ALPN),
            )
            .await??;
            crate::ordered_dialog::runtime2::recovery_readout::read(
                &actors.handles[node],
                &connection,
                *endpoint.id().as_bytes(),
                slot,
                prior.pair,
                own,
                direct::Action::ReconcileOutcome,
            )
            .await?;
            connection.close(0_u32.into(), b"fixture readback complete");
        }
        actors.handles[node]
            .call(move |owner| {
                owner.recover()?;
                let durable = owner
                    .repository
                    .direct_recovery_cutover(slot)?
                    .context("both committed lost")?;
                assert!(durable.phase() == db::DirectRecoveryPhase::BothCommitted);
                assert!(
                    durable.peer_receipt() == Some(&peer),
                    "peer receipt changed"
                );
                assert!(
                    owner
                        .repository
                        .archived_direct_point(former, 0, event)?
                        .is_some()
                );
                Ok(())
            })
            .await?;
    }
    println!(
        "RECOVERY_DIRECT_COMPOUND rollback=true retained_original=true tls_readback=true both_local_receipts=true"
    );
    Ok(())
}

async fn discovered_readback(
    actors: &Accounts,
    nodes: [usize; 2],
    slots: [u8; 2],
    receipts: &[group::Signed<direct::Committed>],
) -> Result<()> {
    use crate::ordered_dialog::runtime2::account_rendezvous;
    use kilogram_transport_iroh::recovery_discovery::Topology;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    use tokio::{sync::watch, task::JoinSet};

    let reservations = (0..4)
        .map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<std::io::Result<Vec<_>>>()?;
    let ports = reservations
        .iter()
        .map(|socket| match socket.local_addr()? {
            SocketAddr::V4(address) => Ok(address),
            _ => anyhow::bail!("DHT fixture requires IPv4"),
        })
        .collect::<Result<Vec<_>>>()?;
    drop(reservations);
    let mut bootstrap = Vec::new();
    for role in 0..2 {
        bootstrap.push(
            mainline::Dht::builder()
                .isolated_loopback(ports[role], &[ports[1 - role]], &ports)
                .server_mode()
                .build()?,
        );
    }
    // The test supplies only DHT node sockets. The production actor resolves
    // the other Iroh endpoint from the protected hint and dials it itself.
    let (stop, receiver) = watch::channel(false);
    let mut workers = JoinSet::new();
    for (role, node) in nodes.into_iter().enumerate() {
        let endpoint = actors.endpoints[node].clone();
        let endpoint_id = *endpoint.id().as_bytes();
        let instance = [124 + node as u8; 32];
        let handle = actors.handles[node].clone();
        let mode = handle
            .call(move |owner| {
                let wall = now()?;
                let active = owner.repository.active_direct_recovery_routes(wall)?;
                ensure!(
                    active.len() == 2
                        && active.iter().any(|entry| entry.generation == 0)
                        && active.iter().any(|entry| entry.generation == 1)
                );
                let stored = owner
                    .repository
                    .direct_recovery_cutover(slots[role])?
                    .context("initial stage missing")?;
                ensure!(
                    stored.phase() == db::DirectRecoveryPhase::Prepared
                        && stored.prepared(ROLES[1 - role]).is_none()
                );
                let generation = owner.repository.recovery_settings()?.generation;
                owner.set_recovery_network(generation, false, None, shared_admin::random()?)?;
                let (stamp, keys) = owner.recovery_network_roster(instance, endpoint_id)?;
                ensure!(stamp.is_none() && keys.is_empty());
                for key in &active[0].directions {
                    ensure!(
                        owner
                            .repository
                            .recovery_route_watermark(*key.record_key())?
                            .is_none()
                    );
                }
                // Both actors may reconcile receipts, but the partner
                // cannot start an ordinary-route lookup of its own and
                // suppresses the first reply after accepting the routes.
                owner.recovery_hold_ordinary_route_lookup = role == 1;
                owner.recovery_drop_ordinary_route_reply = role == 1;
                let generation = owner.repository.recovery_settings()?.generation;
                owner.set_recovery_network(generation, true, None, shared_admin::random()?)?;
                Ok(owner.route.clone())
            })
            .await?;
        workers.spawn(account_rendezvous::run_isolated(
            handle,
            mode,
            endpoint,
            instance,
            receiver.clone(),
            Topology::Isolated {
                bind: ports[role + 2],
                bootstrap: ports[..2].to_vec(),
                destinations: ports.clone(),
            },
        ));
    }
    let prior = tokio::time::timeout(Duration::from_secs(42), async {
        let mut last_seen = [None; 2];
        loop {
            let mut ready = true;
            for (role, node) in nodes.into_iter().enumerate() {
                let slot = slots[role];
                let peer = receipts[1 - role].clone();
                let (state, matched) = actors.handles[node]
                    .call(move |owner| {
                        let prefs = owner.discovery_settings_view()?;
                        ensure!(
                            !prefs.unavailable,
                            "recovery discovery reported unavailable"
                        );
                        let stored = owner
                            .repository
                            .direct_recovery_cutover(slot)?
                            .context("discovered cutover lost")?;
                        let current = owner.repository.active_direct_recovery_routes(now()?)?;
                        let local = stored.local_subject()?;
                        let state = (
                            stored.prepared(ROLES[1 - role]).is_some(),
                            stored.local_receipt(local.request, local.intent)?.is_some(),
                            stored.peer_receipt().is_some(),
                            current.len(),
                        );
                        let matched = stored.phase() == db::DirectRecoveryPhase::BothCommitted
                            && stored.peer_receipt() == Some(&peer)
                            && current.len() == 1
                            && current[0].generation == 1;
                        Ok((state, matched))
                    })
                    .await?;
                if last_seen[role] != Some(state) {
                    let (peer_prepared, local_committed, peer_committed, routes) = state;
                    println!("RECOVERY_SUCCESSOR_STATE role={role} peer_prepared={peer_prepared} local_committed={local_committed} peer_committed={peer_committed} routes={routes}");
                    last_seen[role] = Some(state);
                }
                ready &= matched;
            }
            if ready {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let verification = match prior {
        Ok(Ok(())) => async {
            successor_ordinary_messages(actors, nodes, slots, 124).await?;
            actors.handles[nodes[1]].call(|owner| {
                ensure!(owner.recovery_hold_ordinary_route_lookup && !owner.recovery_drop_ordinary_route_reply,
                        "One-way route lookup and withheld reply were not exercised");
                Ok(())
            }).await
        }.await,
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error).context("Both actual recovery receipts must converge"),
    };
    stop.send_replace(true);
    while let Some(result) = workers.join_next().await {
        result??;
    }
    drop(bootstrap);
    tokio::time::timeout(Duration::from_secs(10), async {
        for address in ports {
            while UdpSocket::bind(address).is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    })
    .await?;
    verification?;
    println!(
        "RECOVERY_OWNER_DHT exact_two_readbacks=true only_current_directions=true bind_initiator_only=true resumed_lost_bind_reply=true stop_released=true"
    );
    Ok(())
}

const RECOVERED_ORIGINALS: [&str; 2] = [
    "First recovered original from coordinator",
    "First recovered original from partner",
];

fn recovered_original_request(role: usize) -> [u8; 16] {
    [79 + role as u8; 16]
}

async fn successor_ordinary_messages(actors: &Accounts, nodes: [usize; 2], slots: [u8; 2], instance_base: u8) -> Result<()> {
    let contexts = [
        db::scoped_context_at(slots[0] * 2).context("first synthetic context slot")?,
        db::scoped_context_at(slots[1] * 2).context("second synthetic context slot")?,
    ];
    for (role, node) in nodes.into_iter().enumerate() {
        let endpoint = actors.endpoints[node].addr();
        let instance = [instance_base + node as u8; 32];
        let c = contexts[role];
        // Same local locator publication as the normal account loop. No
        // remote endpoint or signed locator is handed across by this test.
        actors.handles[node].call(move |owner| {
            for lane in [c, c + 1] {
                if owner.locator_needs_rotation(lane, instance, &endpoint)? {
                    owner.rotate_locator(lane, instance, &endpoint)?;
                }
            }
            Ok(())
        }).await?;
    }
    for (role, node) in nodes.into_iter().enumerate() {
        let c = contexts[role];
        ready("ordinary recovered lanes and signed locator lease", async || {
            actors.handles[node].call(move |owner| {
                Ok(owner.snapshot(c)?.head.active && owner.snapshot(c + 1)?.head.active
                    && owner.require(c, true).is_ok() && owner.require(c + 1, true).is_ok())
            }).await
        }).await?;
    }
    for (role, node) in nodes.into_iter().enumerate() {
        let request = recovered_original_request(role);
        let body = RECOVERED_ORIGINALS[role];
        let c = contexts[role];
        let recipient = nodes[1 - role];
        let inbound = contexts[1 - role];
        actors.handles[node].call(move |owner| owner.queue(c, request, body.into())).await?;
        progress::on_commit(&actors.handles[node], 30, async || {
            actors.handles[node].call(move |owner| {
                let counts = owner.repository.counts(c)?;
                Ok(counts.queued == 0
                    && counts.debt == 0
                    && owner.repository.request_delivery(c, request)? == Some(2))
            }).await
        }).await.context("exact recovered sender acknowledgement")?;
        let event = actors.handles[node].call(move |owner| {
            owner.repository.request(c, request)?.context("recovered request lost")?.0.event.context("recovered original lost")
        }).await?;
        let matches = actors.history(recipient, inbound).await?.into_iter()
            .filter(|(id, _, text)| id == &event && text == body).count();
        ensure!(matches == 1, "recovered original missing or duplicated");
    }
    println!("RECOVERY_ORDINARY_BIND two_authorized_lanes=true two_exact_acknowledged_originals=true debt_zero=true");
    Ok(())
}

#[test]
fn scoped_recovery_compound_commit_archives_exact_original() -> Result<()> {
    run_fixture(RecoveryCase::ExactCommit)
}

#[test]
fn scoped_recovery_owner_discovers_readback_on_isolated_dht() -> Result<()> {
    run_fixture(RecoveryCase::Discover)
}

#[test]
fn scoped_recovery_expired_stage_requires_two_current_choices() -> Result<()> {
    run_fixture(RecoveryCase::Renew)
}

#[test]
fn scoped_recovery_reconciles_two_exact_refusals_over_fresh_streams() -> Result<()> {
    run_fixture(RecoveryCase::MutualRefusal)
}

#[test]
fn scoped_recovery_reconciles_refusal_with_an_already_committed_peer() -> Result<()> {
    run_fixture(RecoveryCase::RefusalWithCommittedPeer)
}

fn run_fixture(case: RecoveryCase) -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-recovery-commit".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, false, true, true, true).await?;
                    let result = run(&mut actors, &slots, case).await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped recovery commit fixture panicked"))?
}

async fn run_preparation_fixture(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let roots = ["a/root", "b/root"].map(|path| actors._dir.path().join(path));
    run_preparation_with_roots(actors, slots, roots).await
}

async fn run_preparation_with_roots(actors: &mut Accounts, slots: &[Vec<u8>], roots: [std::path::PathBuf; 2]) -> Result<()> {
    run_preparation_at_sources(actors, slots, roots, [2, 2]).await
}

async fn run_preparation_at_sources(
    actors: &mut Accounts,
    slots: &[Vec<u8>],
    roots: [std::path::PathBuf; 2],
    sources: [u64; 2],
) -> Result<()> {
    use crate::ordered_dialog::runtime2::account_rendezvous;
    use tokio::{sync::watch, task::JoinSet};

    let mut contexts = Vec::new();
    let mut instances = Vec::new();
    for (node, lanes) in slots.iter().take(2).enumerate() {
        let c = lanes[0];
        let second = lanes[1];
        actors.wait(node, c, sources[0]).await?;
        actors.wait(node, second, sources[1]).await?;
        ready(
            "both ordinary lanes before preparation migration",
            async || {
                actors.handles[node]
                    .call(move |owner| {
                        Ok(owner.snapshot(c)?.head.active && owner.snapshot(second)?.head.active)
                    })
                    .await
            },
        )
        .await?;
        let renewing = actors.handles[node].call(|owner| Ok(owner.repository.recovery_continuity_layout()?.upgrade.is_some())).await?;
        if !renewing { actors.handles[node].call(migrate).await?; }
        ready(
            "ordinary carrier before the recovery preparation",
            async || {
                actors.handles[node]
                    .call(move |owner| {
                        Ok(owner.snapshot(c)?.head.active
                            && owner.snapshot(second)?.head.active
                            && owner.require(c, true).is_ok()
                            && owner.require(second, false).is_ok())
                    })
                    .await
            },
        )
        .await?;
        let address = actors.endpoints[node].addr();
        let root = roots[node].clone();
        let (target, instance) = actors.handles[node]
            .call(move |owner| {
                let target = owner
                    .snapshot(c)?
                    .context_ref
                    .context("ordinary primary reference missing")?;
                if !renewing { owner.endpoint = Some(([124 + node as u8; 32], address)); }
                let instance = owner.endpoint.as_ref().context("Ordinary account endpoint")?.0;
                owner.recovery_root_dir.get_or_insert(root);
                let view = owner.preparation_views()?.into_iter().find(|row| {
                    row.target.relationship == hex(&target.relationship) && row.target.context == hex(&target.context)
                }).context("Displayed exact preparation target")?;
                let previous = view.permission.as_deref().map(parse_id).transpose()?;
                let settings = owner.repository.recovery_settings()?;
                ensure!(!settings.enabled, "preparation needs no DHT consent");
                owner
                    .allow_recovery_preparation(target, previous, shared_admin::random()?)
                    .with_context(|| {
                        format!("allow recovery preparation at synthetic owner {node}")
                    })?;
                Ok((target, instance))
            })
            .await?;
        contexts.push(target);
        instances.push(instance);
        transport::enable_account_recovery(
            &actors.endpoints[node],
            false,
            false,
            true,
            true,
            true,
            true,
            true,
        );
    }

    let (stop, receiver) = watch::channel(false);
    let mut workers = JoinSet::new();
    for (node, instance) in instances.into_iter().enumerate() {
        let handle = actors.handles[node].clone();
        let route = handle.call(|owner| Ok(owner.route.clone())).await?;
        workers.spawn(account_rendezvous::run(
            handle,
            route,
            actors.endpoints[node].clone(),
            instance,
            receiver.clone(),
        ));
    }
    let run = async {
        let mut displayed = Vec::new();
        for (node, target) in contexts.iter().copied().enumerate() {
            ready(
                "expected an authenticated preparation preview",
                async || {
                    actors.handles[node]
                        .call(move |owner| {
                            Ok(owner.preparation_views()?.into_iter().any(|entry| {
                                entry.target.relationship == hex(&target.relationship)
                                    && entry.displayed.is_some()
                            }))
                        })
                        .await
                },
            )
            .await?;
            let choice = actors.handles[node]
                .call(move |owner| {
                    let entry = owner
                        .preparation_views()?
                        .into_iter()
                        .find(|entry| entry.target.relationship == hex(&target.relationship))
                        .context("displayed preparation missing")?;
                    let shown = parse_id(&entry.displayed.context("displayed digest missing")?)?;
                    let old = owner.repository.generation();
                    ensure!(
                        owner
                            .repository
                            .exportable_direct_preparations()?
                            .is_empty()
                    );
                    ensure!(
                        owner
                            .approve_recovery_preparation(target, [42; 32], shared_admin::random()?)
                            .is_err()
                    );
                    assert_eq!(owner.repository.generation(), old);
                    Ok(shown)
                })
                .await?;
            displayed.push(choice);
        }
        assert_eq!(displayed[0], displayed[1]);
        for (node, target) in contexts.into_iter().enumerate() {
            let displayed = displayed[node];
            actors.handles[node]
                .call(move |owner| {
                    owner.approve_recovery_preparation(target, displayed, shared_admin::random()?)
                })
                .await?;
        }
        tokio::time::timeout(Duration::from_secs(52), async {
            loop {
                let mut both = true;
                for node in 0..2 {
                    both &= actors.handles[node]
                        .call(|owner| {
                            Ok(owner.repository.exportable_direct_preparations()?.len() == 1)
                        })
                        .await?;
                }
                if both {
                    return Ok::<(), anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await??;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    stop.send_replace(true);
    while let Some(joined) = workers.join_next().await {
        joined??;
    }
    run?;
    let mut anchors = Vec::new();
    for node in 0..2 {
        let anchor = actors.handles[node]
            .call(|owner| {
                owner.recover()?;
                let mut rows = owner.repository.exportable_direct_preparations()?;
                ensure!(rows.len() == 1);
                let prepared = rows.pop().context("protected preparation lost")?;
                ensure!(!owner.repository.recovery_settings()?.enabled);
                Ok(prepared.proof.anchor().clone())
            })
            .await?;
        anchors.push(anchor);
    }
    assert!(anchors[0] == anchors[1], "the two retained anchors differ");
    println!(
        "RECOVERY_PREPARATION ordinary_carrier=true paired_ready=true review_digests=true stale_review_refused=true dht_disabled=true reopen=true"
    );
    Ok(())
}

#[path = "scoped_runtime_recovery_proposal_tests.rs"]
mod restored_proposal;
#[path = "scoped_runtime_recovery_room_holder_tests.rs"]
mod room_holder;

#[test]
fn scoped_recovery_prepares_live_old_carrier_with_two_owner_choices() -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-live-preparation".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, false, true, true, true).await?;
                    let result = run_preparation_fixture(&mut actors, &slots).await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("recovery preparation fixture panicked"))?
}

async fn prove_staged_renewal(
    actors: &Accounts,
    nodes: [usize; 2],
    prepared: &[(db::RecoveryScope, u8, group::Signed<direct::Prepared>)],
    wall: u64,
) -> Result<()> {
    let mut votes = Vec::new();
    for (index, node) in nodes.into_iter().enumerate() {
        let (scope, slot, own) = &prepared[index];
        let (scope, slot, own) = (*scope, *slot, own.clone());
        let peer = prepared[1 - index].2.clone();
        votes.push(actors.handles[node].call(move |owner| {
            commit(owner, db::AccountOperation::RecordDirectRecoveryPeerPrepared(db::DirectRecoveryPeerPrepared {
                scope, proof: peer, wall,
            }))?;
            let cutover = owner.repository.direct_recovery_cutover(slot)?.context("Exact retained staging")?;
            let before = owner.repository.direct_recovery_stage(slot)?.context("Retained staging provider")?;
            let expiry = cutover.local_commit_end(wall)?.context("Original consent window")?;
            let generation = owner.repository.generation();
            let settings = owner.repository.recovery_settings()?.generation;
            let role = cutover.local_role();
            let decision = cutover.next_local_consent(expiry)?.context("Renewal at expiry")?;
            let expired = db::AccountOperation::CommitDirectRecovery(db::CommitDirectRecovery {
                scope,
                receipt: before.local_install_receipt(&cutover, wall)?.context("Exact original local receipt")?,
                wall: expiry,
            });
            ensure!(owner.repository.account_commit(generation, shared_admin::random()?, expired, &mut || Ok(())).is_err());
            ensure!(owner.repository.generation() == generation);
            let signed = before.sign_continued_consent(&cutover, decision, expiry)?;
            let consent = db::DirectRecoveryConsent { slot, scope, signed: signed.clone(), wall: expiry };
            ensure!(owner.repository.account_commit(generation, shared_admin::random()?,
                db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
                    expected_settings: settings.checked_add(1).context("Fixture stale settings")?,
                    consent: consent.clone(),
                })), &mut || Ok(())).is_err());
            ensure!(owner.repository.generation() == generation);
            commit(owner, db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
                expected_settings: settings, consent,
            })))?;
            owner.recover()?;
            let after = owner.repository.direct_recovery_cutover(slot)?.context("Renewal must survive storage reopen")?;
            ensure!(after.request() == cutover.request() && after.local_subject()? == cutover.local_subject()?
                && after.prepared(role) == Some(&own) && after.local_commit_end(expiry)?.is_none()
                && after.next_local_consent(expiry)?.is_none());
            Ok((signed, expiry))
        }).await?);
    }
    let mut expected = Vec::new();
    for (index, node) in nodes.into_iter().enumerate() {
        let (scope, slot, _) = &prepared[index];
        let (scope, slot) = (*scope, *slot);
        let (peer, remote_expiry) = votes[1 - index].clone();
        let at = votes[index].1.max(remote_expiry);
        expected.push(actors.handles[node].call(move |owner| {
            let settings = owner.repository.recovery_settings()?.generation;
            commit(owner, db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
                expected_settings: settings, consent: db::DirectRecoveryConsent { slot, scope, signed: peer, wall: at },
            })))?;
            let cutover = owner.repository.direct_recovery_cutover(slot)?.context("Exact bilateral renewal")?;
            let stage = owner.repository.direct_recovery_stage(slot)?.context("Exact previous provider")?;
            ensure!(cutover.local_commit_end(at)?.is_some() && !cutover.old_route_overlap(at));
            let receipt = stage.local_install_receipt(&cutover, at)?.context("Renewed exact local receipt")?;
            commit(owner, db::AccountOperation::CommitDirectRecovery(db::CommitDirectRecovery { scope, receipt: receipt.clone(), wall: at }))?;
            owner.recover()?;
            let stored = owner.repository.direct_recovery_cutover(slot)?.context("Committed decision after reopen")?;
            let subject = receipt.data.subject;
            ensure!(stored.local_receipt(subject.request, subject.intent)? == Some(&receipt));
            Ok((receipt, at))
        }).await?);
    }
    for (index, node) in nodes.into_iter().enumerate() {
        let (scope, slot, _) = prepared[index];
        let (peer, wall) = expected[1 - index].clone();
        actors.handles[node].call(move |owner| {
            commit(owner, db::AccountOperation::RecordDirectRecoveryPeerCommit(db::DirectRecoveryPeerCommit {
                scope, receipt: peer.clone(), prepared: None, wall,
            }))?;
            let after = owner.repository.direct_recovery_cutover(slot)?.context("Exact finished decision")?;
            ensure!(after.phase() == db::DirectRecoveryPhase::BothCommitted && after.peer_receipt() == Some(&peer));
            Ok(())
        }).await?;
    }
    println!("RECOVERY_STAGED_RENEWAL controlled_wall=true old_receipt_refused=true stale_settings_refused=true one_local_vote_insufficient=true both_exact_receipts=true reopen=true");
    Ok(())
}


#[test]
fn legacy_preparation_keeps_the_other_contact_unprepared() -> Result<()> {
    std::thread::Builder::new().name("legacy-recovery-preparation".into())
        .stack_size(12 * 1024 * 1024).spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
                let mut actors = Accounts::with_applications(true, true).await?;
                let result = async {
                    let roots = ["root-a", "root-b"].map(|path| actors._dir.path().join(path));
                    let slots = [vec![0, 1], vec![0, 1]];
                    run_preparation_with_roots(&mut actors, &slots, roots).await?;
                    let mut targets = Vec::new();
                    for handle in &actors.handles[..2] {
                        let address = handle.call(|owner| {
                            let rows = owner.repository.exportable_direct_preparations()?;
                            let [prepared] = rows.as_slice() else { anyhow::bail!("One prepared Legacy slot"); };
                            let PreparationTarget::Legacy(address) = prepared.proof.target() else {
                                anyhow::bail!("Legacy carrier changed");
                            };
                            ensure!(owner.repository.context_ids()?.len() >= 2 && !owner.repository.recovery_settings()?.enabled);
                            Ok(address)
                        }).await?;
                        targets.push(address);
                    }
                    ensure!(targets[0] == targets[1]);
                    println!("RECOVERY_LEGACY_PREPARATION exact_old_pair=true separate_contact_unprepared=true recovery_network_off=true");
                    Ok::<(), anyhow::Error>(())
                }.await;
                let cleanup = actors.close().await;
                result.and(cleanup)
            })
        })?.join().map_err(|_| anyhow::anyhow!("Legacy preparation fixture panicked"))?
}

// Fixture fragment for scoped_runtime_recovery_commit_tests.rs. The existing
// prepared-transaction scenario supplies the synthetic accounts and exact
// prepared subjects. TLS routing here is controlled separately from discovery.
async fn prove_mutual_refusal(
    actors: &mut Accounts,
    nodes: [usize; 2],
    prepared: &[(db::RecoveryScope, u8, group::Signed<direct::Prepared>)],
    lanes: [[u8; 2]; 2],
    original: Id,
) -> Result<()> {
    let (first_scope, first_slot, _) = &prepared[0];
    let (first_scope, first_slot) = (*first_scope, *first_slot);
    let (second_scope, second_slot, _) = &prepared[1];
    let (second_scope, second_slot) = (*second_scope, *second_slot);
    let contexts = [lanes[nodes[0]][0], lanes[nodes[1]][0]];
    start_recovery_only_streams(actors, nodes).await?;
    println!("RECOVERY_REFUSAL_BOUNDARY drained_ordinary_listeners=2 new_endpoints=2 ordinary_owner_retained=true");

    let first_refusal = actors.handles[nodes[0]].call(move |owner| {
        let settings = owner.repository.recovery_settings()?.generation;
        let before = owner.repository.generation();
        let (displayed, status) = owner.displayed_direct_refusal(first_scope, settings)?;
        assert!(status.is_none());
        let displayed = displayed.context("Exact local refusal was not displayed")?;
        let mut unrelated = displayed;
        unrelated[0] ^= 1;
        assert!(owner.refuse_staged_direct(first_scope, settings, unrelated, shared_admin::random()?).is_err());
        assert_eq!(owner.repository.generation(), before);
        owner.refuse_staged_direct(first_scope, settings, displayed, shared_admin::random()?)?;
        owner.recover()?;
        let cutover = owner.repository.direct_recovery_cutover(first_slot)?.context("Local refusal disappeared")?;
        assert!(cutover.phase() == db::DirectRecoveryPhase::Aborting);
        assert!(cutover.abort_proof(ROLES[1]).is_none());
        assert!(cutover.peer_receipt().is_none());
        assert!(owner.repository.direct_recovery_stage(first_slot)?.is_some());
        let routes = owner.repository.active_direct_recovery_routes(now()?)?;
        let mut matching = routes.iter().filter(|route| route.scope == first_scope);
        assert!(matching.next().is_some_and(|route| {
            route.purpose == kilogram_protocol::recovery_route_v1::Use::ReadOutcome
                && route.generation == cutover.generation()
        }) && matching.next().is_none());
        assert!(owner.repository.history_point(contexts[0], original)?.is_some());
        Ok(cutover.abort_proof(ROLES[0]).context("Local proof missing")?.clone())
    }).await?;

    let first_subject = prepared[0].2.data.subject;
    let second_subject = prepared[1].2.data.subject;
    exchange_refusal_readback(actors, nodes[1], nodes[0], second_slot, second_scope, second_subject).await?;
    let recorded_first = first_refusal.clone();
    let second_refusal = actors.handles[nodes[1]].call(move |owner| {
        owner.recover()?;
        let pending = owner.repository.direct_recovery_cutover(second_slot)?.context("Peer refusal was lost")?;
        assert!(pending.phase() == db::DirectRecoveryPhase::Aborting);
        assert!(pending.abort_proof(ROLES[0]) == Some(&recorded_first));
        assert!(pending.abort_proof(ROLES[1]).is_none());
        assert!(pending.local_receipt(second_subject.request, second_subject.intent)?.is_none());
        assert!(owner.repository.direct_recovery_stage(second_slot)?.is_some());
        let settings = owner.repository.recovery_settings()?.generation;
        let (displayed, status) = owner.displayed_direct_refusal(second_scope, settings)?;
        assert_eq!(status, Some("peer-refused"));
        owner.refuse_staged_direct(second_scope, settings, displayed.context("Peer refusal was not displayed")?,
            shared_admin::random()?)?;
        owner.recover()?;
        let terminal = owner.repository.direct_recovery_cutover(second_slot)?.context("Terminal refusal was lost")?;
        assert!(terminal.phase() == db::DirectRecoveryPhase::Aborted);
        assert!(owner.repository.direct_recovery_stage(second_slot)?.is_none());
        assert!(owner.repository.history_point(contexts[1], original)?.is_some());
        Ok(terminal.abort_proof(ROLES[1]).context("Second refusal missing")?.clone())
    }).await?;
    exchange_refusal_readback(actors, nodes[0], nodes[1], first_slot, first_scope, first_subject).await?;

    for (role, (scope, slot)) in [(first_scope, first_slot), (second_scope, second_slot)].into_iter().enumerate() {
        let exact = [first_refusal.clone(), second_refusal.clone()];
        actors.handles[nodes[role]].call(move |owner| {
            owner.recover()?;
            let terminal = owner.repository.direct_recovery_cutover(slot)?.context("Terminal refusal was lost")?;
            assert!(terminal.phase() == db::DirectRecoveryPhase::Aborted);
            assert!(terminal.abort_proof(ROLES[0]) == Some(&exact[0]));
            assert!(terminal.abort_proof(ROLES[1]) == Some(&exact[1]));
            assert!(terminal.peer_receipt().is_none());
            assert!(owner.repository.direct_recovery_stage(slot)?.is_none());
            assert!(owner.repository.history_point(contexts[role], original)?.is_some());
            let active = owner.repository.active_direct_recovery_routes(now()?)?;
            let mut matching = active.iter().filter(|route| route.scope == scope);
            assert!(matching.next().is_some_and(|route| {
                route.purpose == kilogram_protocol::recovery_route_v1::Use::ReadOutcome
                    && route.generation == terminal.generation()
            }) && matching.next().is_none());
            Ok(())
        }).await?;
    }
    // Both sides now serve the small terminal record, with a different TLS
    // exporter/challenge from the stream on which either proof was first seen.
    exchange_refusal_readback(actors, nodes[1], nodes[0], second_slot, second_scope, second_subject).await?;
    println!("RECOVERY_MUTUAL_REFUSAL same_subject=true tls_reconciliation=true repository_reopen=both old_original_preserved=true detached_stage_released=true");
    Ok(())
}

// Isolate the exact recovery exchange from ordinary fixture traffic. These
// remain production listeners and both Accounts retain their original Owner
// and Vault. The scope of this test is authenticated readback, not discovery.
async fn start_recovery_only_streams(actors: &mut Accounts, nodes: [usize; 2]) -> Result<()> {
    for node in nodes {
        actors.stops[node].send_replace(true);
    }
    for node in nodes {
        tokio::time::timeout(Duration::from_secs(8), async {
            while let Some(task) = actors.tasks[node].join_next().await {
                task.context("Ordinary fixture connection did not join")?;
            }
            actors.endpoints[node].close().await;
            Ok::<_, anyhow::Error>(())
        }).await.context("Ordinary fixture endpoint did not close")??;
        let snapshot = actors.resources[node].snapshot();
        ensure!(snapshot["connections"] == 0 && snapshot["handshakes"] == 0,
            "Ordinary fixture endpoint still owns connection permits");
    }
    let route = transport::RouteConfig2 {
        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
        bind: Some("127.0.0.1:0".parse()?),
        relay: None,
    };
    for node in nodes {
        super::super::room_preparation::move_to_fresh_endpoint(actors, node, &route).await?;
    }
    Ok(())
}

async fn open_refusal_streams(actors: &Accounts) -> Result<()> {
    for (node, endpoint) in actors.endpoints.iter().take(2).enumerate() {
        let address = endpoint.addr();
        actors.handles[node].call(move |owner| {
            owner.endpoint = Some(([124 + node as u8; 32], address));
            Ok(())
        }).await?;
        transport::enable_account_recovery(endpoint, false, false, true, true, true, true, true);
    }
    Ok(())
}

async fn exchange_refusal_readback(
    actors: &Accounts,
    caller: usize,
    callee: usize,
    slot: u8,
    scope: db::RecoveryScope,
    subject: direct::Subject,
) -> Result<()> {
    let db::RecoveryScope::Direct { pair, .. } = scope else {
        anyhow::bail!("Expected a Direct fixture scope");
    };
    let endpoint = &actors.endpoints[caller];
    let connection = tokio::time::timeout(
        Duration::from_secs(8),
        endpoint.connect(actors.endpoints[callee].addr(), direct::ALPN),
    ).await
        .with_context(|| format!("Refusal TLS deadline {caller} to {callee}"))?
        .with_context(|| format!("Refusal TLS connection {caller} to {callee}; listener limits {}",
            actors.resources[callee].snapshot()))?;
    let result = crate::ordered_dialog::runtime2::recovery_readout::read(
        &actors.handles[caller], &connection, *endpoint.id().as_bytes(),
        slot, pair, subject, direct::Action::ReconcileOutcome,
    ).await;
    connection.close(0_u32.into(), b"fixture refusal readback closed");
    result.with_context(|| format!("Exact refusal result {caller} to {callee}"))
}

// The ordinary commit at the partner is made before either Owner reads the
// opposing result. Fresh TLS then reconciles the already durable outcomes.
async fn prove_refusal_with_committed_peer(
    actors: &Accounts,
    nodes: [usize; 2],
    prepared: &[(db::RecoveryScope, u8, group::Signed<direct::Prepared>)],
    lanes: [[u8; 2]; 2],
    event: Id,
) -> Result<()> {
    let first = &prepared[0];
    let second = &prepared[1];
    let (a_scope, a_slot, a_subject) = (first.0, first.1, first.2.data.subject);
    let (b_scope, b_slot, b_subject) = (second.0, second.1, second.2.data.subject);
    let a_context = lanes[nodes[0]][0];
    let b_context = lanes[nodes[1]][0];
    open_refusal_streams(actors).await?;

    let a_prepared = first.2.clone();
    let refused = actors.handles[nodes[0]].call(move |owner| {
        let settings = owner.repository.recovery_settings()?.generation;
        let shown = owner.displayed_direct_refusal(a_scope, settings)?.0.context("Refusal is not displayed")?;
        owner.refuse_staged_direct(a_scope, settings, shown, shared_admin::random()?)?;
        let row = owner.repository.direct_recovery_cutover(a_slot)?.context("Local refusal missing")?;
        Ok(row.abort_proof(ROLES[0]).context("Exact local refusal missing")?.clone())
    }).await?;
    let committed = actors.handles[nodes[1]].call(move |owner| {
        let wall = now()?;
        commit(owner, db::AccountOperation::RecordDirectRecoveryPeerPrepared(db::DirectRecoveryPeerPrepared {
            scope: b_scope, proof: a_prepared, wall,
        }))?;
        let cutover = owner.repository.direct_recovery_cutover(b_slot)?.context("Partner stage")?;
        let stage = owner.repository.direct_recovery_stage(b_slot)?.context("Partner native provider")?;
        let receipt = stage.local_install_receipt(&cutover, wall)?.context("Partner is not permitted to install")?;
        commit(owner, db::AccountOperation::CommitDirectRecovery(db::CommitDirectRecovery {
            scope: b_scope, receipt: receipt.clone(), wall,
        }))?;
        owner.reload_scoped_device(b_context)?;
        owner.reload_scoped_device(b_context + 1)?;
        owner.recover()?;
        let after = owner.repository.direct_recovery_cutover(b_slot)?.context("Partner result after reopen")?;
        assert!(after.phase() == db::DirectRecoveryPhase::LocalCommitted);
        assert!(after.local_receipt(b_subject.request, b_subject.intent)? == Some(&receipt));
        Ok(receipt)
    }).await?;
    exchange_refusal_readback(actors, nodes[0], nodes[1], a_slot, a_scope, a_subject).await?;

    let exact_peer = committed.clone();
    let (mine, controlled_wall) = actors.handles[nodes[0]].call(move |owner| {
        owner.recover()?;
        let paused = owner.repository.direct_recovery_cutover(a_slot)?.context("Paused result missing")?;
        assert!(paused.phase() == db::DirectRecoveryPhase::Aborting);
        assert!(paused.abort_proof(ROLES[0]) == Some(&refused) && paused.peer_receipt() == Some(&exact_peer));
        assert!(paused.local_receipt(a_subject.request, a_subject.intent)?.is_none());
        assert!(paused.local_commit_end(now()?)?.is_none());
        assert!(owner.repository.history_point(a_context, event)?.is_some());
        let stage = owner.repository.direct_recovery_stage(a_slot)?.context("Same provider must remain available")?;

        // Validate the same protected Work at the original deadline. Neither
        // Windows time nor the live TLS timeout is modified.
        let wall = paused.consent_for(ROLES[0]).context("Initial exact consent")?.data.expires
            .min(paused.consent_for(ROLES[1]).context("Initial peer consent")?.data.expires);
        let (refusal, peer_commit, decision) = paused.next_refusal_continuation(wall)?
            .context("Explicit continuation of the known commit is unavailable")?;
        let signed = stage.sign_refused_continuation(&paused, decision, wall)?;
        let expected_settings = owner.repository.recovery_settings()?.generation;
        let operation = db::ResumeRefusedDirectConsent { expected_settings,
            consent: db::DirectRecoveryConsent { slot: a_slot, scope: a_scope, signed: signed.clone(), wall },
            refusal, peer_commit,
        };
        let generation = owner.repository.generation();
        let mut wrong = operation.clone();
        wrong.peer_commit[0] ^= 1;
        assert!(owner.repository.account_commit(generation, shared_admin::random()?,
            db::AccountOperation::ResumeRefusedDirectConsent(wrong), &mut || Ok(())).is_err());
        assert_eq!(owner.repository.generation(), generation);
        commit(owner, db::AccountOperation::ResumeRefusedDirectConsent(operation))?;
        owner.recover()?;
        let resumed = owner.repository.direct_recovery_cutover(a_slot)?.context("Continuation missing")?;
        assert!(resumed.local_subject()? == a_subject && resumed.peer_receipt() == Some(&exact_peer));
        assert!(resumed.local_commit_end(wall)?.is_none());
        assert!(!resumed.old_route_overlap(wall));
        Ok((signed, wall))
    }).await?;

    let b_consent = actors.handles[nodes[1]].call(move |owner| {
        let row = owner.repository.direct_recovery_cutover(b_slot)?.context("Partner still committed")?;
        assert!(row.local_receipt(b_subject.request, b_subject.intent)? == Some(&committed));
        let stage = owner.repository.direct_recovery_stage(b_slot)?.context("Same partner proof")?;
        let decision = row.next_local_consent(controlled_wall)?.context("New precise partner consent")?;
        let signed = stage.sign_continued_consent(&row, decision, controlled_wall)?;
        let settings = owner.repository.recovery_settings()?.generation;
        for value in [signed.clone(), mine] {
            commit(owner, db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
                expected_settings: settings,
                consent: db::DirectRecoveryConsent { scope: b_scope, slot: b_slot, signed: value, wall: controlled_wall },
            })))?;
        }
        Ok(signed)
    }).await?;
    let local_receipt = actors.handles[nodes[0]].call(move |owner| {
        let settings = owner.repository.recovery_settings()?.generation;
        commit(owner, db::AccountOperation::RenewStagedDirectRecovery(Box::new(db::RenewStagedDirectConsent {
            expected_settings: settings,
            consent: db::DirectRecoveryConsent { scope: a_scope, slot: a_slot, signed: b_consent, wall: controlled_wall },
        })))?;
        let row = owner.repository.direct_recovery_cutover(a_slot)?.context("Same staged decision")?;
        let stage = owner.repository.direct_recovery_stage(a_slot)?.context("Same detached Direct provider")?;
        let receipt = stage.local_install_receipt(&row, controlled_wall)?.context("Both exact current consents required")?;
        assert!(receipt.data.subject == a_subject && !row.old_route_overlap(controlled_wall));
        commit(owner, db::AccountOperation::CommitDirectRecovery(db::CommitDirectRecovery {
            scope: a_scope, receipt: receipt.clone(), wall: controlled_wall,
        }))?;
        owner.reload_scoped_device(a_context)?;
        owner.reload_scoped_device(a_context + 1)?;
        owner.recover()?;
        let installed = owner.repository.direct_recovery_cutover(a_slot)?.context("Exact continued commit missing")?;
        assert!(installed.phase() == db::DirectRecoveryPhase::BothCommitted);
        assert!(installed.local_receipt(a_subject.request, a_subject.intent)? == Some(&receipt));
        Ok(receipt)
    }).await?;
    actors.handles[nodes[1]].call(move |owner| {
        commit(owner, db::AccountOperation::RecordDirectRecoveryPeerCommit(db::DirectRecoveryPeerCommit {
            scope: b_scope, receipt: local_receipt.clone(), prepared: None, wall: controlled_wall,
        }))?;
        owner.recover()?;
        let row = owner.repository.direct_recovery_cutover(b_slot)?.context("Both commits retained")?;
        assert!(row.phase() == db::DirectRecoveryPhase::BothCommitted);
        assert!(row.peer_receipt() == Some(&local_receipt));
        Ok(())
    }).await?;
    println!("RECOVERY_REFUSAL_WITH_PEER_COMMIT fresh_tls_readback=true exact_prior_commit=true stale_resume_refused=true controlled_expiry=true both_current_consents=true same_intent=true");
    Ok(())
}
