use super::*;
use db::reactions::{RequestState, SetDesired};
use db::reading::Target;
use kilogram_protocol::{
    channels_v1::Kind,
    reactions_v1::{Choice, Effect},
    replies_v1::Version,
};

pub(super) fn initialize(repository: &mut db::RuntimeRepository, marker: u8) -> Result<()> {
    let before = repository.reactions_layout()?;
    let token = [marker; 32];
    let upgrade = db::groups::GroupsUpgrade {
        source_generation: before.generation,
        source_digest: before.digest,
        token,
    };
    let operation = db::AccountOperation::InitializeReactions(upgrade.clone());
    ensure!(
        repository
            .account_commit(before.generation, token, operation.clone(), &mut || {
                Err(db::Error::PolicyRejected(
                    "disposable reaction upgrade gate",
                ))
            })
            .is_err()
    );
    ensure!(repository.reactions_layout()? == before);
    let receipt =
        repository.account_commit(before.generation, token, operation.clone(), &mut || Ok(()))?;
    ensure!(repository.reactions_layout()?.upgrade == Some(upgrade));
    let duplicate =
        repository.account_commit(before.generation, token, operation, &mut || Ok(()))?;
    ensure!(duplicate.duplicate && duplicate.generation == receipt.generation);
    Ok(())
}

async fn supported(actor: &Handle2, context: u8) -> Result<()> {
    let result = ready("current signed reaction feature", async || {
        actor
            .call(move |owner| {
                let snapshot = owner.snapshot(context)?;
                if !snapshot.head.active {
                    return Ok(false);
                }
                let (_, authority) = owner.require(context, false)?;
                Ok(owner
                    .current_reaction_support(&snapshot, &authority)
                    .is_ok())
            })
            .await
    })
    .await;
    if let Err(error) = result {
        let (active, sources, ready_count, proof) = actor
            .call(move |owner| {
                let snapshot = owner.snapshot(context)?;
                Ok((
                    snapshot.head.active,
                    owner.repository.counts(context)?.sources,
                    snapshot.head.ready.iter().flatten().count(),
                    owner.repository.reaction_feature(context)?.is_some(),
                ))
            })
            .await?;
        return Err(error.context(format!(
            "c={context} active={active} sources={sources} ready={ready_count} proof={proof}"
        )));
    }
    Ok(())
}

async fn choose(
    actor: &Handle2,
    target: Target,
    event: Id,
    choice: Option<Choice>,
) -> Result<SetDesired> {
    actor
        .call(move |owner| {
            let binding = owner
                .repository
                .reading_summaries(&[target], Some(target))?
                .remove(0)
                .context("Reaction fixture reading binding")?
                .binding;
            let capture =
                owner.capture_reaction(target, binding, event, Version::OriginalText, choice)?;
            let receipt = owner.submit_reaction(capture)?;
            ensure!(owner.submit_reaction(capture)? == receipt);
            ensure!(owner.reaction_readback(receipt.command)? == Some(receipt));
            Ok(receipt.command)
        })
        .await
}

async fn exact_effect(sender: &Handle2, receiver: &Handle2, command: SetDesired) -> Result<Id> {
    let mut event = None;
    let confirmed = ready(
        "durable reaction original and receiver effect",
        async || {
            event = sender
                .call(move |owner| {
                    let Some(outcome) = owner.reaction_readback(command)? else {
                        return Ok(None);
                    };
                    Ok(match outcome.state {
                        RequestState::Materialized(id) | RequestState::Delivered(id) => Some(id),
                        _ => None,
                    })
                })
                .await?;
            let Some(id) = event else {
                return Ok(false);
            };
            receiver
                .call(move |owner| {
                    Ok(owner.repository.reaction_effect(id)?.is_some_and(|row| {
                        row.request == command.request
                            && row.actor == command.slot.actor
                            && row.domain == command.slot.domain
                            && row.effect == Effect::Applied
                    }))
                })
                .await
        },
    )
    .await;
    if let Err(error) = confirmed {
        let state = sender
            .call(move |owner| Ok(owner.reaction_readback(command)?.map(|row| row.state)))
            .await?;
        let observed = match event {
            Some(id) => {
                receiver
                    .call(move |owner| {
                        Ok(owner.repository.reaction_effect(id)?.map(|row| {
                            (
                                row.effect,
                                row.actor == command.slot.actor,
                                row.domain == command.slot.domain,
                                row.request == command.request,
                            )
                        }))
                    })
                    .await?
            }
            None => None,
        };
        return Err(error.context(format!(
            "request={} state={state:?} receiver_effect={observed:?}",
            hex(&command.request)
        )));
    }
    event.context("Reaction EventId")
}

#[cfg(feature = "verification-scoped-fixture")]
fn gate_state(owner: &mut Owner2, context: u8) -> Result<serde_json::Value> {
    let snapshot = owner.snapshot(context)?;
    let frontier = owner.repository.frontiers(context)?;
    Ok(serde_json::json!({
        "root": owner.repository.generation(), "native": snapshot.head.native_hash,
        "native_generation": snapshot.head.native_generation,
        "next": frontier.next, "tails": frontier.tails, "counts": owner.repository.counts(context)?,
        "sequence": snapshot.profile.next_author_sequence, "ack_next": snapshot.head.ack_next,
    }))
}

#[cfg(feature = "verification-scoped-fixture")]
async fn final_reaction_gate(actors: &Accounts, a: u8, b: u8, scoped: bool) -> Result<()> {
    actors.wait(0, a, 2).await?;
    actors.wait(1, b, 2).await?;
    let original = send_direct_original(&actors.handles[0], a, [185; 16], "Точная проверка допуска реакции").await?;
    supported(&actors.handles[0], a).await?;
    supported(&actors.handles[1], b).await?;
    let scope = actors.handles[0].call(move |owner| super::replies::direct_scope(owner, a)).await?;
    actors.handles[1].call(move |owner| {
        owner.test_reaction_authority_read_failure = Some((b, "Drain"));
        Ok(())
    }).await?;
    let (command, event) = actors.handles[0].call(move |owner| {
        let binding = owner.repository.reading_summaries(&[scope], Some(scope))?.remove(0)
            .context("reaction gate reading binding")?.binding;
        let capture = owner.capture_reaction(scope, binding, original, Version::OriginalText, Some(Choice::Heart))?;
        let desired = owner.submit_reaction(capture)?;
        ensure!(owner.queue_next_direct_reaction(a)?);
        let queued = owner.reaction_readback(desired.command)?.context("queued reaction")?;
        ensure!(queued.state == RequestState::Queued);
        let before = gate_state(owner, a)?;
        let projection = owner.repository.reaction_choice(desired.command.slot)?;
        let body = owner.repository.request_body(a, desired.command.request)?.context("queued request")?;
        ensure!(body.0.event.is_none());
        owner.test_reaction_authority_read_failure = Some((a, "Materialize"));
        let refused = owner.materialize(a);
        owner.test_reaction_authority_read_failure = None;
        let error = refused.expect_err("the staged reaction must be refused");
        ensure!(format!("{error:#}").contains("AuthorityReadFailure"));
        ensure!(gate_state(owner, a)? == before);
        ensure!(owner.reaction_readback(desired.command)? == Some(queued));
        ensure!(owner.repository.reaction_choice(desired.command.slot)? == projection);
        let after = owner.repository.request_body(a, desired.command.request)?.context("same queued request")?;
        ensure!(after.0.event.is_none() && after.1 == body.1);
        ensure!(owner.materialize(a)?);
        let state = owner.reaction_readback(desired.command)?.context("same materialized original")?.state;
        let RequestState::Materialized(event) = state else { anyhow::bail!("same reaction original was not materialized") };
        Ok((desired.command, event))
    }).await?;
    let (role, ordinal, bytes) = reaction_source(&actors.handles[0], a, event, command.request).await?;
    ready("authenticated pending reaches receiver before staged gate", async || {
        actors.handles[1].call(move |owner| {
            Ok(owner.repository.pending(b, ordinal)?.is_some_and(|row| row.event == event))
        }).await
    }).await?;
    actors.handles[1].call(move |owner| {
        let before = gate_state(owner, b)?;
        let pending = owner.repository.pending(b, ordinal)?.context("exact pending reaction")?;
        ensure!(pending.event == event && pending.body == bytes);
        ensure!(owner.repository.reaction_choice(command.slot)?.is_none());
        ensure!(owner.repository.reaction_effect(event)?.is_none());
        ensure!(owner.repository.source(b, role, ordinal)?.is_none());
        ensure!(owner.repository.receipts(b, ordinal, 1)?.is_empty());
        let refused = owner.drain(b);
        owner.test_reaction_authority_read_failure = None;
        let error = refused.expect_err("the staged reaction receive must be refused");
        ensure!(format!("{error:#}").contains("AuthorityReadFailure"));
        ensure!(gate_state(owner, b)? == before);
        ensure!(owner.repository.pending(b, ordinal)?.is_some_and(|row| row.event == event && row.body == pending.body));
        ensure!(owner.repository.reaction_choice(command.slot)?.is_none());
        ensure!(owner.repository.reaction_effect(event)?.is_none());
        ensure!(owner.repository.source(b, role, ordinal)?.is_none());
        ensure!(owner.repository.receipts(b, ordinal, 1)?.is_empty());
        ensure!(owner.drain(b)?);
        Ok(())
    }).await?;
    ensure!(exact_effect(&actors.handles[0], &actors.handles[1], command).await? == event);
    ready("native ACK after final-gate rejection and exact retry", async || {
        actors.handles[0].call(move |owner| {
            Ok(owner.repository.request_delivery(a, command.request)? == Some(2)
                && owner.repository.counts(a)?.debt == 0)
        }).await
    }).await?;
    let receipt = durable_receipt(&actors.handles[1], b, role, ordinal, event).await?;
    ensure!(durable_receipt(&actors.handles[0], a, role, ordinal, event).await? == receipt);
    println!("REACTION_FINAL_GATE scoped={scoped} request={} event={} receipt={} materialize_unchanged=true drain_unchanged=true exact_retry=true debt=0",
        hex(&command.request), hex(&event), hex(&receipt));
    Ok(())
}

#[cfg(feature = "verification-scoped-fixture")]
#[test]
fn message_reaction_final_gate_rejects_staged_legacy_and_scoped_rows() -> Result<()> {
    std::thread::Builder::new().name("kilogram-reaction-final-gate".into()).stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let mut legacy = Accounts::with_applications(true, true).await?;
            let result = final_reaction_gate(&legacy, 0, 0, false).await;
            result.and(legacy.close().await)?;
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_features(false, false, true, true, true).await?;
            let result = final_reaction_gate(&actors, slots[0][0], slots[1][0], true).await;
            let cleanup = actors.close().await;
            if cleanup.is_ok() { println!("REACTION_CLEAN actors=3"); }
            result.and(cleanup)
        }))?.join().map_err(|_| anyhow::anyhow!("Reaction final-gate fixture panicked"))?
}

#[cfg(feature = "verification-scoped-fixture")]
async fn current_lease(actor: &Handle2, context: u8, old: Option<Id>) -> Result<Id> {
    let mut binding = None;
    ready("current admitted reaction carrier", async || {
        binding = actor.call(move |owner| {
            let Ok((snapshot, _)) = owner.require(context, true) else { return Ok(None) };
            if !snapshot.head.active {
                return Ok(None);
            }
            Ok(owner.leases[context_index(context)].as_ref().map(|lease| lease.binding)
                .filter(|binding| old != Some(*binding)))
        }).await?;
        Ok(binding.is_some())
    }).await?;
    binding.context("exact current carrier binding")
}

#[cfg(feature = "verification-scoped-fixture")]
async fn reaction_source(
    actor: &Handle2, context: u8, event: Id, request: [u8; 16],
) -> Result<(u8, u64, Vec<u8>)> {
    actor.call(move |owner| {
        let row = owner.repository.history_point(context, event)?.context("exact native reaction row")?;
        ensure!(row.request == request && row.role <= 1);
        let source = owner.repository.source(context, row.role, row.ordinal)?.context("reaction source")?;
        ensure!(source.id == event && wire::ParsedEvent2::parse(&source.raw)?.core().kind
            == kilogram_protocol::reactions_v1::DIRECT_KIND);
        Ok((row.role, row.ordinal, source.raw))
    }).await
}

#[cfg(feature = "verification-scoped-fixture")]
async fn durable_receipt(actor: &Handle2, context: u8, role: u8, ordinal: u64, event: Id) -> Result<Id> {
    actor.call(move |owner| {
        let raw = owner.repository.receipt(context, role, ordinal)?.context("exact durable receipt")?;
        let receipt = wire::ParsedReceipt2::parse(&raw)?;
        ensure!(receipt.fields().n == ordinal && receipt.fields().event == event);
        Ok(receipt.id())
    }).await
}

#[cfg(feature = "verification-scoped-fixture")]
async fn direct(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    use super::advance::reopen_receiver_with_applications;
    use crate::ordered_dialog::runtime2::hooks::scoped_receipts::Hold;
    let a: [u8; 2] = slots[0].as_slice().try_into()?;
    let b: [u8; 2] = slots[1].as_slice().try_into()?;
    let (sender, receiver) = (a[0], b[0]);
    supported(&actors.handles[0], sender).await?;
    supported(&actors.handles[1], receiver).await?;
    let root = [151; 16];
    let original =
        send_direct_original(&actors.handles[0], sender, root, "Точный оригинал").await?;
    let scope = actors.handles[0]
        .call(move |owner| super::replies::direct_scope(owner, sender))
        .await?;
    let mut ids = std::collections::BTreeSet::new();
    for (index, choice) in Choice::PALETTE
        .into_iter()
        .cycle()
        .take(10)
        .map(Some)
        .chain(std::iter::once(None))
        .enumerate()
    {
        let cut = if index == 8 {
            let epoch = actors.handles[0].call(move |owner| {
                owner.snapshot(sender)?.head.epoch.context("reaction replay epoch")
            }).await?;
            Some((current_lease(&actors.handles[0], sender, None).await?,
                current_lease(&actors.handles[1], receiver, None).await?, Hold::new(epoch)))
        } else {
            None
        };
        let command = choose(&actors.handles[0], scope, original, choice)
            .await
            .with_context(|| format!("Direct reaction change {index}"))?;
        let event = exact_effect(&actors.handles[0], &actors.handles[1], command).await?;
        ensure!(ids.insert(event) && event != original);
        let (role, ordinal, bytes) = reaction_source(&actors.handles[0], sender, event, command.request).await?;
        let receipt = durable_receipt(&actors.handles[1], receiver, role, ordinal, event).await?;
        if let Some((old_a, old_b, hold)) = cut {
            ensure!(ordinal == 10);
            ready("n10 receipt reaches the exact before-write boundary", async || Ok(hold.contains(receipt))).await?;
            let (generation, sequence) = actors.handles[0].call(move |owner| {
                let debts = owner.repository.debt_page(sender, 1, 16)?;
                ensure!(debts.iter().map(|row| row.id).eq([event]));
                ensure!(owner.repository.request_delivery(sender, command.request)? == Some(1));
                let snapshot = owner.snapshot(sender)?;
                Ok((snapshot.head.native_generation, snapshot.profile.next_author_sequence))
            }).await?;
            println!("REACTION_ACK_HELD n={ordinal} request={} event={} raw={} receipt={} lease={}",
                hex(&command.request), hex(&event), hex(&wire::hash(b"", &bytes)), hex(&receipt), hex(&old_a));
            reopen_receiver_with_applications(actors, a, b, true, true).await?;
            ensure!(reaction_source(&actors.handles[1], receiver, event, command.request).await?
                == (role, ordinal, bytes.clone()));
            ensure!(durable_receipt(&actors.handles[1], receiver, role, ordinal, event).await? == receipt);
            ensure!(actors.handles[0].call(move |owner| {
                Ok(owner.repository.request_delivery(sender, command.request)?)
            }).await? == Some(1));
            drop(hold);
            let new_a = current_lease(&actors.handles[0], sender, Some(old_a)).await?;
            let new_b = current_lease(&actors.handles[1], receiver, Some(old_b)).await?;
            println!("REACTION_ACK_READMITTED n={ordinal} event={} receipt={} sender_lease={} receiver_lease={}",
                hex(&event), hex(&receipt), hex(&new_a), hex(&new_b));
            ready("n10 Acknowledge on the replacement carrier", async || {
                actors.handles[0].call(move |owner| {
                    Ok(owner.repository.request_delivery(sender, command.request)? == Some(2))
                }).await
            }).await?;
            actors.handles[0].call(move |owner| {
                let snapshot = owner.snapshot(sender)?;
                ensure!((snapshot.head.native_generation, snapshot.profile.next_author_sequence) == (generation, sequence));
                ensure!(owner.repository.counts(sender)?.debt == 0);
                Ok(())
            }).await?;
            ensure!(reaction_source(&actors.handles[0], sender, event, command.request).await?
                == (role, ordinal, bytes));
            println!("REACTION_ACK_REPLAY n={ordinal} request={} event={} receipt={} debt=0 no_new_native_or_author_generation=true",
                hex(&command.request), hex(&event), hex(&receipt));
        }
        ready("reaction sender released its native debt", async || {
            actors.handles[0]
                .call(move |owner| {
                    Ok(owner.repository.request_delivery(sender, command.request)? == Some(2))
                })
                .await
        })
        .await?;
        ensure!(durable_receipt(&actors.handles[0], sender, role, ordinal, event).await? == receipt);
        ready("signed Direct reaction effect readback", async || {
            actors.handles[0]
                .call(move |owner| {
                    Ok(owner.reaction_readback(command)?.is_some_and(|outcome| {
                        outcome.state == RequestState::Delivered(event)
                            && outcome
                                .effects
                                .iter()
                                .flatten()
                                .any(|receipt| receipt.effect == Effect::Applied)
                    }))
                })
                .await
        })
        .await?;
        actors.handles[1]
            .call(move |owner| {
                ensure!(owner.repository.reaction_choice(command.slot)? == choice);
                Ok(())
            })
            .await?;
    }
    let next = send_direct_original(
        &actors.handles[0],
        sender,
        [152; 16],
        "Обычное сообщение после реакций",
    )
    .await?;
    ensure!(!ids.contains(&next));
    println!(
        "REACTION_DIRECT original={} reactions={} final_clear=true native_ack=true next={}",
        hex(&original),
        ids.len(),
        hex(&next)
    );
    Ok(())
}

async fn group_offline(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let c = 2;
    for (node, context) in [(0, slots[0][0]), (0, slots[0][2]), (1, slots[1][2])] {
        supported(&actors.handles[node], context).await?;
    }
    let path = actors._dir.path().join("a/root");
    let room = actors.handles[0]
        .call(move |owner| {
            owner.create_scoped_room(
                &path,
                [170; 16],
                "Группа с отключенным участником".into(),
                Kind::Group,
            )
        })
        .await?;
    add_scoped_member(actors, room, slots[0][0], 1, 1).await?;
    let record = add_scoped_member(actors, room, slots[0][2], c, 2).await?;
    let head = record.head;
    room_record(&actors.handles[1], room, db::groups::Phase::Active, 3).await?;
    let original = actors.handles[0]
        .call(move |owner| owner.send_group(room, head, [171; 16], "Оригинал до отключения".into()))
        .await?;
    wait_room_message(&actors.handles[1], room, original).await?;
    wait_room_message(&actors.handles[c], room, original).await?;
    actors.stops[c].send_replace(true);
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(join) = actors.tasks[c].join_next().await {
            join?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    let mut retained = Vec::new();
    for (number, choice) in [
        Some(Choice::Like),
        Some(Choice::Heart),
        Some(Choice::Laugh),
        Some(Choice::Surprise),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let command = choose(&actors.handles[0], Target::Room(room), original, choice).await?;
        let event = exact_effect(&actors.handles[0], &actors.handles[1], command)
            .await
            .with_context(|| format!("Offline B before C returns, operation {number}"))?;
        let continued = actors.handles[c]
            .call(move |owner| Ok(owner.repository.reaction_effect(event)?.is_none()))
            .await?;
        ensure!(continued, "Offline owner materialized an original");
        actors.handles[0]
            .call(move |owner| {
                let result = owner.reaction_readback(command)?.context("saved desired")?;
                ensure!(result.state == RequestState::Materialized(event));
                let record = owner
                    .repository
                    .group_record(room)?
                    .context("offline group")?;
                ensure!(record.debts.iter().any(|debt| debt.event == Some(event)));
                Ok(())
            })
            .await?;
        retained.push((command, event));
    }
    let clear = retained.last().context("Reserved clear")?.0;
    actors.handles[0]
        .call(move |owner| {
            owner.recover()?;
            let row = owner
                .reaction_readback(clear)?
                .context("exact clear after reopen")?;
            ensure!(matches!(row.state, RequestState::Materialized(_)));
            ensure!(
                owner
                    .repository
                    .reaction_desired(clear.slot)?
                    .is_some_and(|latest| latest == row)
            );
            Ok(())
        })
        .await?;
    let (stop, stopping) = tokio::sync::watch::channel(false);
    start_transport(
        &mut actors.tasks[c],
        &actors.handles[c],
        &actors.endpoints[c],
        None,
        &slots[c],
        None,
        stopping,
    );
    actors.stops[c] = stop;
    for (number, (command, event)) in retained.into_iter().enumerate() {
        ensure!(
            exact_effect(&actors.handles[0], &actors.handles[c], command)
                .await
                .with_context(|| format!("C after return, retained operation {number}"))?
                == event
        );
    }
    actors.handles[c]
        .call(move |owner| {
            ensure!(owner.repository.reaction_choice(clear.slot)?.is_none());
            Ok(())
        })
        .await?;
    println!(
        "REACTION_OFFLINE original={} set_capacity=4 reserved_clear=true retained_reopen=true caught_up=true",
        hex(&original)
    );
    Ok(())
}

async fn send_direct_original(
    actor: &Handle2,
    context: u8,
    request: [u8; 16],
    body: &'static str,
) -> Result<Id> {
    actor
        .call(move |owner| {
            owner.queue(context, request, body.into())?;
            Ok(())
        })
        .await?;
    let mut event = None;
    ready("ordinary original acknowledged", async || {
        event = actor
            .call(move |owner| {
                if owner.repository.request_delivery(context, request)? != Some(2) {
                    return Ok(None);
                }
                Ok(owner
                    .repository
                    .request(context, request)?
                    .and_then(|(receipt, _)| receipt.event))
            })
            .await?;
        Ok(event.is_some())
    })
    .await?;
    event.context("Ordinary original")
}

async fn rooms(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    for (index, kind) in [Kind::Group, Kind::Channel].into_iter().enumerate() {
        let path = actors._dir.path().join("a/root");
        let room = actors.handles[0]
            .call(move |owner| {
                owner.create_scoped_room(
                    &path,
                    [155 + index as u8; 16],
                    format!("Реакции {kind:?}"),
                    kind,
                )
            })
            .await?;
        let record = add_scoped_member(actors, room, slots[0][0], 1, 1).await?;
        let head = record.head;
        ready("signed room admission finalized", async || {
            actors.handles[0]
                .call(move |owner| {
                    let record = owner.group_record_exact(room, head)?;
                    Ok(owner
                        .scoped_room_for(&record)?
                        .context("Scoped room")?
                        .pending()
                        .is_none())
                })
                .await
        })
        .await?;
        let original = actors.handles[0]
            .call(move |owner| {
                if kind == Kind::Channel {
                    let audience = owner
                        .repository
                        .revision_roster(room, head)?
                        .context("Channel audience")?
                        .audience;
                    owner.publish_channel_text(
                        room,
                        audience,
                        [160; 16],
                        [162; 32],
                        "Публикация".into(),
                    )
                } else {
                    owner.send_group(room, head, [161; 16], "Сообщение группы".into())
                }
            })
            .await?;
        wait_room_message(&actors.handles[1], room, original)
            .await
            .with_context(|| format!("{kind:?} ordinary original {}", hex(&original)))?;
        for choice in [Some(Choice::Heart), Some(Choice::Sad), None] {
            let command = choose(&actors.handles[1], Target::Room(room), original, choice).await?;
            let event = exact_effect(&actors.handles[1], &actors.handles[0], command).await?;
            actors.handles[0]
                .call(move |owner| {
                    ensure!(owner.repository.reaction_choice(command.slot)? == choice);
                    let history = owner.repository.group_event(room, event)?;
                    ensure!(
                        history.as_ref().is_some_and(|row| row.event.is_hidden())
                            == (kind == Kind::Group)
                    );
                    Ok(())
                })
                .await?;
            let delivered = ready("exact room receipt delivered", async || {
                actors.handles[1]
                    .call(move |owner| {
                        Ok(owner.reaction_readback(command)?.is_some_and(|row| {
                            row.state == RequestState::Delivered(event)
                                && row
                                    .effects
                                    .iter()
                                    .flatten()
                                    .any(|receipt| receipt.effect == Effect::Applied)
                        }))
                    })
                    .await
            })
            .await;
            if let Err(error) = delivered {
                let (state, effects, native) = actors.handles[1]
                    .call(move |owner| {
                        let outcome = owner.reaction_readback(command)?;
                        let state = outcome.map(|row| row.state);
                        let effects = outcome.map_or(0, |row| row.effects.iter().flatten().count());
                        let native = owner.repository.group_event(room, event)?.map(|row| {
                            row.deliveries
                                .iter()
                                .map(|(_, delivery)| *delivery)
                                .collect::<Vec<_>>()
                        });
                        Ok((state, effects, native))
                    })
                    .await?;
                return Err(error.context(format!(
                    "kind={kind:?} state={state:?} effects={effects} native={native:?}"
                )));
            }
        }
        println!(
            "REACTION_ROOM kind={kind:?} original={} set_change_clear=true exact_receipts=true",
            hex(&original)
        );
    }
    Ok(())
}

#[test]
fn message_reactions_live_rooms() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-reaction-room-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, false, true, true, true).await?;
                    let result = async {
                        for (node, context) in [(0, slots[0][0]), (1, slots[1][0])] {
                            actors.wait(node, context, 2).await?;
                            supported(&actors.handles[node], context).await?;
                        }
                        rooms(&actors, &slots).await
                    }
                    .await;
                    let cleanup = actors.close().await;
                    if cleanup.is_ok() {
                        println!("REACTION_CLEAN actors=3");
                    }
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Room reaction fixture panicked"))?
}

#[cfg(feature = "verification-scoped-fixture")]
#[test]
fn message_reactions_scoped_direct_sequence() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-reaction-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, false, true, true, true).await?;
                    let result = async {
                        actors.wait(0, slots[0][0], 2).await?;
                        actors.wait(1, slots[1][0], 2).await?;
                        direct(&mut actors, &slots).await
                    }
                    .await;
                    let cleanup = actors.close().await;
                    if cleanup.is_ok() {
                        println!("REACTION_CLEAN actors=3");
                    }
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Reaction fixture panicked"))?
}

#[test]
fn message_reactions_lost_local_answer() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-reaction-local-answer".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_features(false, false, true, true, true).await?;
            let result = async {
                let context = slots[0][0];
                actors.wait(0, context, 2).await?;
                supported(&actors.handles[0], context).await?;
                let original = send_direct_original(&actors.handles[0], context, [174; 16], "Оригинал для восстановления результата").await?;
                let (scope, reading, stale, capture) = actors.handles[0].call(move |owner| {
                    let scope = super::replies::direct_scope(owner, context)?;
                    let reading = owner.repository.reading_summaries(&[scope], Some(scope))?.remove(0)
                        .context("Reaction fixture reading binding")?;
                    let binding = reading.binding;
                    let stale = owner.reaction_summary(scope, binding, original, Version::OriginalText)?;
                    let capture = owner.capture_reaction(scope, binding, original, Version::OriginalText, Some(Choice::Heart))?;
                    // This call commits normally. Its result is withheld from the caller.
                    let _committed = owner.submit_reaction(capture)?;
                    Ok((scope, reading, stale, capture))
                }).await?;
                let binding = reading.binding;
                let current = actors.handles[0].call(move |owner| {
                    owner.recover()?;
                    let generation = owner.repository.generation();
                    let saved = owner.reaction_readback(capture.command)?.context("Exact reaction after repository reopen")?;
                    assert_eq!(owner.submit_reaction(capture)?, saved);
                    assert_eq!(owner.repository.generation(), generation);
                    let mut other = capture.command;
                    other.intent.choice = Some(Choice::Sad);
                    assert!(owner.reaction_readback(other).is_err());
                    assert_eq!(owner.repository.generation(), generation);
                    println!("REACTION_LOCAL_ANSWER request={} event={} withhold_after_commit=true repository_reopen=true exact=true",
                        hex(&capture.command.request), hex(&original));
                    owner.reaction_summary(scope, binding, original, Version::OriginalText)
                }).await?;
                crate::peer_chat::desktop::assert_delayed_reaction_summary(scope, reading, original, stale, current)?;
                let wanted = capture.command;
                let reaction = exact_effect(&actors.handles[0], &actors.handles[1], wanted).await?;
                ready("old reaction debt and effect complete before same-body edit", async || {
                    actors.handles[0].call(move |owner|
                        Ok(owner.reaction_readback(wanted)?.is_some_and(|row| row.state == RequestState::Delivered(reaction)))
                    ).await
                }).await?;
                let edit_request = [176; 16];
                actors.handles[0].call(move |owner| {
                    use kilogram_protocol::revisions_v1 as rev;
                    let original = owner.repository.direct_revision_original(context, original)?
                        .context("Actual revision target")?;
                    owner.queue_direct_revision(context, rev::Revision {
                        predecessor: original.event, original, request: edit_request, version: 1,
                        audience: None, edit_stamp: [176; 32],
                        operation: rev::Operation::Edit("Оригинал для восстановления результата".into()),
                    })?;
                    Ok(())
                }).await?;
                let mut version = None;
                ready("same body revision independently acknowledged", async || {
                    version = actors.handles[0].call(move |owner| {
                        if owner.repository.request_delivery(context, edit_request)? != Some(2) {
                            return Ok(None);
                        }
                        let (receipt, body) = owner.repository.request_body(context, edit_request)?
                            .context("Acknowledged revision missing its original request")?;
                        ensure!(matches!(body, db::HistoryBody::Revision(_)));
                        Ok(receipt.event)
                    }).await?;
                    Ok(version.is_some())
                }).await?;
                let version = version.context("Exact new version")?;
                ready("ordinary reaction retirement after edit", async || {
                    actors.handles[0].call(move |owner| {
                        let _view = owner.group_view()?;
                        Ok(owner.repository.reaction_choice(wanted.slot)?.is_none())
                    }).await
                }).await?;
                actors.handles[0].call(move |owner| {
                    ensure!(owner.capture_reaction(scope, binding, original, Version::OriginalText, Some(Choice::Like)).is_err());
                    let new = owner.capture_reaction(scope, binding, original, Version::Edit(version), Some(Choice::Like))?;
                    ensure!(owner.submit_reaction(new)?.state == RequestState::Desired);
                    ensure!(owner.reaction_readback(wanted)?.is_some());
                    println!("REACTION_RETENTION original={} version={} prior_readback_retained=true", hex(&original), hex(&version));
                    Ok(())
                }).await
            }.await;
            let cleanup = actors.close().await;
            if cleanup.is_ok() { println!("REACTION_CLEAN actors=3"); }
            result.and(cleanup)
        }))?.join().map_err(|_| anyhow::anyhow!("Lost local reaction answer fixture panicked"))?
}

#[cfg(feature = "verification-scoped-fixture")]
#[test]
fn message_reactions_local_clear_at_intent_capacity() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-reaction-pressure".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped { mut actors, slots, .. } =
                        online_scoped_accounts_features(false, false, true, true, true).await?;
                    let result = async {
                        let context = slots[0][0];
                        let other_context = slots[0][1];
                        let other_receiver = slots[1][1];
                        let other_request = [181; 16];
                        let other_text = "Обычное сообщение в независимом контексте";
                        actors.wait(0, other_context, 2).await?;
                        actors.wait(1, other_receiver, 2).await?;
                        actors.wait(0, context, 2).await?;
                        actors.wait(1, slots[1][0], 2).await?;
                        let original = send_direct_original(&actors.handles[0], context, [175; 16],
                            "Реакция, для снятия которой место уже зарезервировано").await?;
                        supported(&actors.handles[0], context).await?;
                        supported(&actors.handles[1], slots[1][0]).await?;
                        let scope = actors.handles[0].call(move |owner| super::replies::direct_scope(owner, context)).await?;
                        let first = choose(&actors.handles[0], scope, original, Some(Choice::Like)).await?;
                        let first_event = exact_effect(&actors.handles[0], &actors.handles[1], first).await?;
                        // Prepare eligible historical targets without leaving a native
                        // text backlog in the lane being tested for reaction pressure.
                        for start in (1u8..=33).step_by(4) {
                            let end = (start + 3).min(33);
                            actors.handles[0].call(move |owner| {
                                for index in start..=end {
                                    owner.queue(context, [index; 16], "Обычная цель реакции для проверки очереди".into())?;
                                }
                                Ok(())
                            }).await?;
                            ready("next batch of acknowledged production originals", async || {
                                actors.handles[0].call(move |owner| {
                                    for index in start..=end {
                                        if owner.repository.request_delivery(context, [index; 16])? != Some(2) {
                                            return Ok(false);
                                        }
                                    }
                                    Ok(owner.repository.counts(context)?.debt == 0)
                                }).await
                            }).await.with_context(|| format!("Pressure source batch ends at {end}"))?;
                        }
                        let targets = actors.handles[0].call(move |owner| {
                            (1..=33).map(|index| {
                                owner.repository.request(context, [index; 16])?
                                    .and_then(|(receipt, _)| receipt.event)
                                    .context("Exact pressure target original")
                            }).collect::<Result<Vec<_>>>()
                        }).await?;
                        current_lease(&actors.handles[0], context, None).await?;
                        current_lease(&actors.handles[0], other_context, None).await?;
                        let clear = actors.handles[0].call(move |owner| {
                            let binding = owner.repository.reading_summaries(&[scope], Some(scope))?.remove(0)
                                .context("Reaction pressure reading binding")?.binding;
                            // Hold the single Owner turn so that every slot still contains a
                            // saved intent. The last eight are authenticated Clear no-ops used
                            // deliberately to fill the separate ordinary backlog reservation.
                            for (index, &target) in targets[..32].iter().enumerate() {
                                let choice = (index < 24).then_some(Choice::Heart);
                                let capture = owner.capture_reaction(scope, binding, target, Version::OriginalText, choice)?;
                                ensure!(owner.submit_reaction(capture)?.state == RequestState::Desired);
                            }
                            let extra = owner.capture_reaction(scope, binding, targets[32], Version::OriginalText, Some(Choice::Heart))?;
                            ensure!(owner.submit_reaction(extra).is_err());
                            ensure!(owner.reaction_readback(extra.command)?.is_none());
                            let clear = owner.capture_reaction(scope, binding, original, Version::OriginalText, None)?;
                            let saved = owner.submit_reaction(clear)?;
                            ensure!(saved.state == RequestState::Desired);
                            ensure!(owner.repository.next_reaction_for_wire(saved.command.slot.domain)? == Some(saved));
                            ensure!(owner.reaction_readback(saved.command)? == Some(saved));
                            owner.queue(other_context, other_request, other_text.into())?;
                            println!("REACTION_CLEAR_ADMITTED request={} ordinary_intents=32 exact_readback=true",
                                hex(&saved.command.request));
                            Ok(saved.command)
                        }).await?;
                        let (cleared, independent) = tokio::try_join!(
                            exact_effect(&actors.handles[0], &actors.handles[1], clear),
                            async {
                                let mut event = None;
                                ready("independent ordinary ACK after admission at reaction pressure", async || {
                                    event = actors.handles[0].call(move |owner| {
                                        if owner.repository.request_delivery(other_context, other_request)? != Some(2) {
                                            return Ok(None);
                                        }
                                        let (receipt, text) = owner.repository.request(other_context, other_request)?
                                            .context("Independent original readback")?;
                                        ensure!(text == other_text);
                                        Ok(receipt.event)
                                    }).await?;
                                    Ok(event.is_some())
                                }).await?;
                                event.context("Independent acknowledged original")
                            }
                        )?;
                        let (role, ordinal, bytes) = reaction_source(&actors.handles[0], context, cleared, clear.request).await?;
                        let receipt = durable_receipt(&actors.handles[1], slots[1][0], role, ordinal, cleared).await?;
                        actors.handles[1].call(move |owner| {
                            let row = owner.repository.history_point(other_receiver, independent)?
                                .context("Independent original at receiver")?;
                            ensure!(row.text == other_text && row.request == other_request);
                            Ok(())
                        }).await?;
                        ensure!(cleared != first_event);
                        actors.handles[1].call(move |owner| {
                            ensure!(owner.repository.reaction_choice(clear.slot)?.is_none());
                            Ok(())
                        }).await?;
                        ready("native ACK for the reserved Clear", async || {
                            actors.handles[0].call(move |owner| {
                                Ok(owner.repository.request_delivery(context, clear.request)? == Some(2)
                                    && owner.reaction_readback(clear)?.is_some_and(|outcome| {
                                        outcome.state == RequestState::Delivered(cleared)
                                    }))
                            }).await
                        }).await?;
                        actors.handles[0].call(move |owner| {
                            // Preserve both carrier observations before deliberately resetting
                            // the Owner's live admissions during repository recovery.
                            let before = owner.reaction_readback(clear)?.context("Delivered Clear readback")?;
                            owner.recover()?;
                            ensure!(owner.reaction_readback(clear)? == Some(before));
                            ensure!(owner.repository.request_delivery(other_context, other_request)? == Some(2));
                            Ok(())
                        }).await?;
                        ensure!(durable_receipt(&actors.handles[0], context, role, ordinal, cleared).await? == receipt);
                        ensure!(reaction_source(&actors.handles[0], context, cleared, clear.request).await?
                            == (role, ordinal, bytes));
                        println!("REACTION_CLEAR_PRESSURE original={} clear={} independent={} receipt={} ordinary_intents=32 durable_reopen=true receiver_applied=true",
                            hex(&original), hex(&cleared), hex(&independent), hex(&receipt));
                        Ok(())
                    }.await;
                    let cleanup = actors.close().await;
                    if cleanup.is_ok() { println!("REACTION_CLEAN actors=3"); }
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Reaction pressure fixture panicked"))?
}

#[test]
fn message_reactions_offline_group_preserves_originals() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-reaction-offline-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(true, true, true, true, true).await?;
                    let result = async {
                        for (node, context) in
                            [(0, slots[0][0]), (0, slots[0][2]), (1, slots[1][2])]
                        {
                            actors.wait(node, context, 2).await?;
                        }
                        group_offline(&mut actors, &slots).await
                    }
                    .await;
                    let cleanup = actors.close().await;
                    if cleanup.is_ok() {
                        println!("REACTION_OFFLINE_CLEAN actors=3");
                    }
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Offline reaction fixture panicked"))?
}
