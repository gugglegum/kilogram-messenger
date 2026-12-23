//! Draft native helpers for the ordinary carriers after room recovery. Only
//! local consent and native transport scheduling are provided by this fixture.
use super::*;

pub(super) async fn prepare_existing_room_contacts(
    actors: &Accounts,
    slots: &[Vec<u8>],
    roots: [std::path::PathBuf; 3],
) -> Result<[[db::RecoveryScope; 2]; 2]> {
    let pairs = [[(0, slots[0][0]), (1, slots[1][0])], [(0, slots[0][2]), (2, slots[2][0])]];
    let (ending, stopping) = watch::channel(false);
    let mut workers = JoinSet::new();
    for (node, root) in roots.into_iter().enumerate() {
        let owner = actors.handles[node].clone();
        let (mode, instance) = owner.call(move |owner| {
            owner.recovery_root_dir.get_or_insert(root);
            ensure!(!owner.repository.recovery_settings()?.enabled);
            Ok((owner.route.clone(), owner.endpoint.as_ref().context("Local endpoint")?.0))
        }).await?;
        workers.spawn(account_rendezvous::run(owner, mode, actors.endpoints[node].clone(), instance, stopping.clone()));
    }
    let prepared = async {
        let mut completed = Vec::new();
        for pair in pairs {
            let mut selected = Vec::new();
            for (node, primary) in pair {
                let owner = &actors.handles[node];
                ready("previous ordinary room carrier and standby", async || owner.call(move |owner| {
                    Ok(owner.snapshot(primary)?.head.active && owner.snapshot(primary + 1)?.head.active
                        && owner.require(primary, true).is_ok() && owner.require(primary + 1, false).is_ok())
                }).await).await?;
                let address = owner.call(move |owner| {
                    let target = owner.snapshot(primary)?.context_ref.context("Previous exact Direct scope")?;
                    owner.allow_recovery_preparation(target, None, shared_admin::random()?)?;
                    Ok(target)
                }).await?;
                selected.push((node, address));
            }
            let mut shown = Vec::new();
            for &(node, address) in &selected {
                let mut choice = None;
                ready("real authenticated Direct preparation preview", async || {
                    choice = actors.handles[node].call(move |owner| {
                        Ok(owner.preparation_views()?.into_iter().find(|row| matches!(
                            (parse_id(&row.target.relationship), parse_id(&row.target.context)),
                            (Ok(card), Ok(context)) if (card, context) == (address.relationship, address.context)
                        )).and_then(|row| row.displayed))
                    }).await?;
                    Ok(choice.is_some())
                }).await?;
                let displayed = parse_id(&choice.context("Missing displayed matching preparation")?)?;
                shown.push((node, address, displayed));
            }
            ensure!(shown[0].2 == shown[1].2, "Old Direct endpoints displayed different preparations");
            for (node, address, displayed) in shown {
                actors.handles[node].call(move |owner| {
                    owner.approve_recovery_preparation(address, displayed, shared_admin::random()?)
                }).await?;
            }
            let verified = wait_for_durable_preparation(actors, &selected).await?;
            let [left, right] = <[db::RecoveryScope; 2]>::try_from(verified).ok().context("Expected two exact prepared scopes")?;
            let (db::RecoveryScope::Direct { pair: lp, generation: lg, .. },
                 db::RecoveryScope::Direct { pair: rp, generation: rg, .. }) = (left, right) else {
                anyhow::bail!("Prepared ordinary room carrier has a different scope");
            };
            ensure!(lp == rp && lg == rg);
            completed.push([left, right]);
        }
        <[[db::RecoveryScope; 2]; 2]>::try_from(completed).ok().context("Expected the two previous cards")
    }.await;
    ending.send_replace(true);
    while let Some(join) = workers.join_next().await { join??; }
    prepared
}

async fn wait_for_durable_preparation(
    actors: &Accounts,
    selected: &[(usize, db::contacts::ContextRef)],
) -> Result<Vec<db::RecoveryScope>> {
    // The coordinator schedules a follow-up up to every 15 seconds (plus
    // its dispatch tick). A round can first exchange votes and only then
    // allow the following round to confirm mutual completion. Use the same
    // 52-second budget as the existing two-Owner preparation fixture.
    let deadline = Instant::now() + Duration::from_secs(52);
    let mut previous = Vec::new();
    loop {
        let mut observed = Vec::new();
        let mut verified = Vec::new();
        for &(node, address) in selected {
            let (phase, scope) = actors.handles[node].call(move |owner| {
                let lane = owner.repository.resolve_context(address)?.ordinal();
                let slot = db::scoped_context_index(lane).context("Expected exact scoped predecessor")?;
                ensure!(slot % 2 == 0);
                let slot = u8::try_from(slot / 2)?;
                let progress = owner.repository.direct_recovery_preparation_progress(slot)?;
                let phase = if let Some(progress) = progress {
                    let report = progress.report()?;
                    (
                        true,
                        progress.local_approved(),
                        report.ready.is_some(),
                        report.complete,
                        progress.peer_completed(),
                        progress.peer_observed_ours(),
                    )
                } else {
                    (false, false, false, false, false, false)
                };
                let rows = owner.repository.exportable_direct_preparations()?;
                let scope = rows.into_iter().find(|row| row.proof.slot() == slot && matches!(
                    row.proof.target(),
                    kilogram_state::PreparationTarget::Scoped(prior)
                        if prior.card == address.relationship && prior.wire[0] == address.context
                )).map(|row| {
                    let anchor = row.proof.anchor();
                    db::RecoveryScope::Direct {
                        slot,
                        pair: anchor.initial.pair,
                        generation: anchor.initial.generation,
                    }
                });
                Ok((phase, scope))
            }).await?;
            observed.push((node, phase, scope.is_some()));
            verified.extend(scope);
        }
        if observed != previous {
            for (node, (progress, approved, ready, complete, peer, peer_saw_ours), exported) in &observed {
                println!("ROOM_DIRECT_PREPARATION node={node} progress={progress} approved={approved} local_ready={ready} complete={complete} peer_complete={peer} peer_saw_ours={peer_saw_ours} exact_export={exported}");
            }
            previous = observed;
        }
        if verified.len() == selected.len() {
            return Ok(verified);
        }
        ensure!(Instant::now() < deadline, "Both prior Direct cards must have exact durable preparations; last states: {previous:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(super) async fn continue_existing_direct(
    actors: &mut Accounts,
    nodes: [usize; 2],
    scopes: [db::RecoveryScope; 2],
    local_dials: [&DialBudget; 2],
) -> Result<()> {
    for (node, scope) in nodes.into_iter().zip(scopes) {
        actors.handles[node].call(move |owner| {
            let settings = owner.repository.recovery_settings()?;
            ensure!(settings.enabled);
            owner.set_recovery_network(settings.generation, true, Some(scope), shared_admin::random()?)?;
            Ok(())
        }).await?;
    }
    let [first, _] = nodes;
    let scope = scopes[0];
    actors.handles[first].call(move |owner| {
        let settings = owner.repository.recovery_settings()?;
        owner.begin_recovery_proposal(scope, settings.generation, shared_admin::random()?)
    }).await?;
    for (node, scope) in nodes.into_iter().zip(scopes) {
        ready("existing matching contact awaiting local decision", async || actors.handles[node].call(move |owner| {
            let view = owner.discovery_settings_view()?;
            let Some(selected) = view.contacts.into_iter().find(|row| row.scope == scope)
                .and_then(|row| row.propose_review) else { return Ok(false); };
            owner.approve_recovery_review(scope, view.generation, parse_id(&selected)?, shared_admin::random()?)?;
            Ok(true)
        }).await).await?;
    }
    let displayed = wait_for_room_carrier_reviews(actors, nodes, scopes).await?;
    for ((node, scope), selected) in nodes.into_iter().zip(scopes).zip(displayed) {
        actors.handles[node].call(move |owner| {
            let settings = owner.repository.recovery_settings()?;
            owner.approve_native_final(scope, settings.generation, selected, shared_admin::random()?)
        }).await?;
    }
    wait_for_room_carrier_install(actors, nodes, scopes).await?;
    for (side, (node, scope)) in nodes.into_iter().zip(scopes).enumerate() {
        let db::RecoveryScope::Direct { slot, .. } = scope else { anyhow::bail!("Expected a Direct scope"); };
        let context = db::scoped_context_at(slot * 2).context("Previous Direct's physical slot")?;
        for lane in [context, context + 1] {
            spawn_manual(&mut actors.tasks[node], &actors.handles[node], &actors.endpoints[node], lane,
                local_dials[side], actors.stops[node].subscribe());
        }
        let endpoint = actors.endpoints[node].addr();
        actors.handles[node].call(move |owner| {
            let instance = owner.endpoint.as_ref().context("Own recovery endpoint")?.0;
            for lane in [context, context + 1] {
                if owner.locator_needs_rotation(lane, instance, &endpoint)? {
                    owner.rotate_locator(lane, instance, &endpoint)?;
                }
            }
            Ok(())
        }).await?;
    }
    Ok(())
}

async fn wait_for_room_carrier_install(
    actors: &Accounts, nodes: [usize; 2], scopes: [db::RecoveryScope; 2],
) -> Result<()> {
    use db::DirectRecoveryPhase as Phase;
    // Observe both owners in the same post-choice window. The independent
    // two-Owner cutover fixture uses the same explicit 42-second bound.
    let deadline = Instant::now() + Duration::from_secs(42);
    let mut previous = Vec::new();
    loop {
        let mut observed = Vec::new();
        for (node, scope) in nodes.into_iter().zip(scopes) {
            let db::RecoveryScope::Direct { slot, pair, generation } = scope else {
                anyhow::bail!("Expected exact Direct scope");
            };
            let state = actors.handles[node].call(move |owner| {
                let cutover = owner.repository.direct_recovery_cutover(slot)?;
                if let Some(selected) = &cutover {
                    ensure!(selected.intent().prior.pair == pair && selected.intent().prior.generation == generation);
                }
                let phase = match cutover.as_ref().map(|row| row.phase()) {
                    None => "awaiting-prepared",
                    Some(Phase::Proposed) => "proposed",
                    Some(Phase::Prepared) => "prepared",
                    Some(Phase::LocalCommitted) => "local-committed",
                    Some(Phase::BothCommitted) => "both-committed",
                    Some(Phase::Aborting) => "aborting",
                    Some(Phase::Aborted) => "aborted",
                };
                let prepared = cutover.as_ref().map_or(0, |row| {
                    [kilogram_protocol::recovery_direct_v1::Role::Coordinator, kilogram_protocol::recovery_direct_v1::Role::Partner]
                        .into_iter().filter(|role| row.prepared(*role).is_some()).count()
                });
                let provisional = owner.repository.direct_native_checkpoint(slot)?
                    .is_some_and(|row| row.final_readout.is_some());
                let unavailable = owner.discovery_settings_view()?.unavailable;
                Ok((phase, prepared, provisional, unavailable))
            }).await?;
            observed.push((node, slot, state));
        }
        if observed != previous {
            for (node, slot, (phase, prepared, provisional, unavailable)) in &observed {
                println!("ROOM_CARRIER_INSTALL node={node} slot={slot} phase={phase} prepared={prepared} provisional={provisional} discovery_unavailable={unavailable}");
            }
            previous = observed;
        }
        if previous.iter().all(|(_, _, (phase, _, _, _))| *phase == "both-committed") { return Ok(()); }
        ensure!(Instant::now() < deadline,
            "Bilateral Direct installation did not reach the exact readback; last observed state: {previous:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_room_carrier_reviews(
    actors: &Accounts, nodes: [usize; 2], scopes: [db::RecoveryScope; 2],
) -> Result<[Id; 2]> {
    // Same independent bounds as the existing two-Owner native scenario.
    // Local approval is not evidence that the peer's direction reached disk.
    let mut previous = Vec::new();
    let review_deadline = Instant::now() + Duration::from_secs(42);
    let mut native_deadline = None;
    loop {
        let mut observed = Vec::new();
        let mut ready = Vec::new();
        let mut reviews = Vec::new();
        for (node, scope) in nodes.into_iter().zip(scopes) {
            let db::RecoveryScope::Direct { slot, .. } = scope else { anyhow::bail!("Expected exact Direct scope"); };
            let (phase, review, displayed) = actors.handles[node].call(move |owner| {
                let wall = now()?;
                let saved = owner.repository.direct_recovery_review(slot)?;
                let paired = saved.as_ref().is_some_and(|row| row.paired_current(wall));
                let compared = if paired { saved.as_ref().map(|row| row.review.digest()).transpose()? } else { None };
                let rounds = owner.repository.direct_native_checkpoint(slot)?;
                let phase = (
                    saved.is_some(), paired, rounds.is_some(),
                    rounds.as_ref().map_or(0, |row| row.approved.iter().flatten().count()),
                    rounds.as_ref().is_some_and(|row| row.agreed_epochs.is_some()),
                );
                Ok((phase, compared, owner.native_final_display(scope, wall)?))
            }).await?;
            observed.push((node, slot, phase, displayed.is_some()));
            reviews.extend(review);
            ready.extend(displayed);
        }
        if observed != previous {
            for (node, slot, (local, both, opened, votes, epochs), displayed) in &observed {
                println!("ROOM_CARRIER_REHEARSAL node={node} slot={slot} local_review={local} paired_durable={both} opening={opened} open_votes={votes} native_epochs={epochs} final_displayed={displayed}");
            }
            previous = observed;
        }
        if reviews.len() == 2 {
            ensure!(reviews[0] == reviews[1], "Different protected Direct review scopes");
            native_deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(42));
        }
        if ready.len() == 2 {
            return ready.try_into().ok().context("Exactly two final Direct choices needed");
        }
        let deadline = native_deadline.unwrap_or(review_deadline);
        ensure!(Instant::now() < deadline,
            "Exact Direct preparation stopped with last states {previous:?}; mutual directions observed {}", native_deadline.is_some());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(super) async fn verify_resumed_room_original(
    actors: &Accounts,
    room: Id,
    head: group::Head,
    kind: Kind,
    author: usize,
    recipients: [usize; 2],
) -> Result<()> {
    let request = [145 + author as u8; 16];
    let stamp = [156 + author as u8; 32];
    let body = ["New original from the restored creator", "New original from the continuing holder", "New original from the continuing member"][author];
    // Both intended recipients are exact current leaves. Sender proof below
    // includes their durable Stored outcomes and the absence of both debts.
    let mut peers = Vec::new();
    for node in recipients {
        peers.push(actors.handles[node].call(move |owner| {
            let record = owner.repository.group_record(room)?.context("Same room")?;
            ensure!(record.head == head);
            Ok(record.local.context("Continuing local participation")?.data.peer)
        }).await?);
    }
    let peers = <[group::Peer; 2]>::try_from(peers).ok().context("Two exact current recipient leaves")?;
    let event = actors.handles[author].call(move |owner| {
        send_room_fixture_original(owner, kind, room, head, request, stamp, body)
    }).await?;
    for node in recipients {
        wait_room_message(&actors.handles[node], room, event).await?;
        actors.handles[node].call(move |owner| {
            owner.recover()?;
            let row = owner.repository.group_event(room, event)?.context("Resumed ordinary original after reopen")?;
            ensure!(matches!(row.event, db::groups::Application::Text(value)
                if value.data.text == body && value.data.head == head && value.data.request == request && value.data.group == room));
            Ok(())
        }).await?;
    }
    ready("durable Stored to both exact recipient leaves and no original debt", async || actors.handles[author].call(move |owner| {
        let record = owner.repository.group_record(room)?.context("Same room for sender readback")?;
        let row = owner.repository.group_event(room, event)?.context("Resumed sender original")?;
        Ok(record.head == head && record.debts.iter().all(|debt| debt.event != Some(event))
            && peers.iter().all(|peer| row.deliveries.contains(&(*peer, group::Delivery::Stored))))
    }).await).await?;
    actors.handles[author].call(move |owner| {
        owner.recover()?;
        ensure!(owner.repository.group_request(room, request)?.is_some_and(|receipt| receipt.event == event));
        ensure!(send_room_fixture_original(owner, kind, room, head, request, stamp, body)? == event);
        let record = owner.repository.group_record(room)?.context("Same room after exact retry")?;
        ensure!(record.events.iter().filter(|row| row.event == event).count() == 1);
        ensure!(record.debts.iter().all(|row| row.event != Some(event)));
        Ok(())
    }).await?;
    println!("ROOM_RECOVERY_ORDINARY kind={kind:?} current_leaves=2 stored=2 debt0=true exact_retry=true reopen=true");
    Ok(())
}

pub(super) async fn bind_resumed_room_carrier(
    actors: &Accounts,
    room: Id,
    head: group::Head,
    nodes: [usize; 2],
    scopes: [db::RecoveryScope; 2],
) -> Result<()> {
    let mut contexts = Vec::new();
    for (node, scope) in nodes.into_iter().zip(scopes) {
        let db::RecoveryScope::Direct { slot, .. } = scope else { anyhow::bail!("Expected a Direct scope"); };
        let context = db::scoped_context_at(slot * 2).context("Reused context slot")?;
        let mut reference = None;
        ready("ordinary recovered Direct lease before room binding", async || {
            reference = actors.handles[node].call(move |owner| {
                Ok(match owner.require(context, false) {
                    Ok((snapshot, _)) => snapshot.context_ref,
                    Err(_) => None,
                })
            }).await?;
            Ok(reference.is_some())
        }).await?;
        contexts.push((context, reference.context("Recovered Direct scope is not active")?));
    }
    let [author, target] = nodes;
    let receiver_leaf = actors.handles[target].call(move |owner| {
        let row = owner.repository.group_record(room)?.context("Same retained room at member")?;
        ensure!(row.head == head);
        Ok(row.local.context("Continuing receiver leaf")?.data.id)
    }).await?;
    let (a, a_ref) = contexts[0];
    let (_, b_ref) = contexts[1];
    actors.handles[author].call(move |owner| owner.propose_scoped_bind(room, head, receiver_leaf, a)).await?;
    let mut request = None;
    ready("inbound current-head carrier preview", async || {
        request = actors.handles[target].call(move |owner| {
            let record = owner.repository.group_record(room)?.context("Retained room for binding")?;
            let state = owner.scoped_room_for(&record)?.context("Scoped room for binding")?;
            Ok(state.pending_bind().filter(|row| row.contact == b_ref && row.target == receiver_leaf
                && row.offer.data.head == head && matches!(row.phase, crate::ordered_dialog::runtime2::scoped_rooms::BindPhase::Received))
                .map(|row| row.offer.data.request))
        }).await?;
        Ok(request.is_some())
    }).await?;
    let request = request.context("Missing displayed carrier request")?;
    actors.handles[target].call(move |owner| owner.confirm_scoped_bind(room, head, request)).await?;
    for (node, contact) in [(author, a_ref), (target, b_ref)] {
        ready("bilateral durable exact carrier with the pending exchange released", async || actors.handles[node].call(move |owner| {
            let record = owner.repository.group_record(room)?.context("Retained room after binding")?;
            let state = owner.scoped_room_for(&record)?.context("Scoped room after binding")?;
            Ok(record.head == head && state.has_binding(contact, request, head, now()?) && state.pending_bind().is_none())
        }).await).await?;
    }
    Ok(())
}
