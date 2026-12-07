use super::*;
use crate::ordered_dialog::runtime2::{admission::Link2, scoped_rooms::Control};
use db::groups::{HistoryOrigin, Phase};
use kilogram_protocol::{
    channels_v1::Kind,
    groups_v1::{self as group, Delivery, Payload},
};

#[test]
fn scoped_reinvitation_retries_same_offer_after_reopen() -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-reinvitation".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_config(false, true, true).await?;
                    let result = exercise(&mut actors, &slots).await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped re-invitation fixture panicked"))?
}

fn live_link(owner: &Owner2, lane: u8) -> Result<Link2> {
    let lease = owner.leases[context_index(lane)]
        .as_ref()
        .context("Scoped room carrier absent")?;
    ensure!(
        lease.valid.load(Ordering::Acquire) && Instant::now() < lease.deadline,
        "Scoped room carrier expired"
    );
    Ok(Link2 {
        c: lane,
        binding: lease.binding,
        generation: lease.generation,
        valid: lease.valid.clone(),
        deadline: lease.deadline,
    })
}

async fn wait_carrier(actor: &Handle2, lane: u8) -> Result<()> {
    ready(
        "Exact carrier not ready after receiver reopen",
        async || {
            actor
                .call(move |owner| {
                    let info = owner.snapshot(lane)?;
                    Ok(info.head.active
                        && info.context_ref.is_some_and(|reference| {
                            owner
                                .repository
                                .resolve_context(reference)
                                .is_ok_and(|value| value.ordinal() == lane)
                        })
                        && live_link(owner, lane).is_ok())
                })
                .await
        },
    )
    .await
}

async fn wait_group_carrier(actor: &Handle2, lane: u8) -> Result<()> {
    ready(
        "Negotiated group carrier did not become ready after receiver reopen",
        async || {
            actor
                .call(move |owner| {
                    let Ok(link) = live_link(owner, lane) else {
                        return Ok(false);
                    };
                    Ok(owner.check_channel_link(&link).is_ok())
                })
                .await
        },
    )
    .await
}

async fn acknowledged(actor: &Handle2, room: Id, event: Id) -> Result<()> {
    ready(
        "Exact sender room receipt did not release its debt",
        async || {
            actor
                .call(move |owner| {
                    let row = owner
                        .repository
                        .group_event(room, event)?
                        .context("Exact sender original")?;
                    let room = owner
                        .repository
                        .group_record(room)?
                        .context("Exact sender room")?;
                    Ok(!row.deliveries.is_empty()
                        && row
                            .deliveries
                            .iter()
                            .all(|(_, state)| *state == Delivery::Stored)
                        && !room.debts.iter().any(|debt| debt.event == Some(event)))
                })
                .await
        },
    )
    .await
}

async fn exercise(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let a = slots[0][0];
    let b = slots[1][0];
    wait_carrier(&actors.handles[0], a).await?;
    wait_carrier(&actors.handles[1], b).await?;
    let root = actors._dir.path().join("a/root");
    let room = actors.handles[0]
        .call(move |owner| {
            owner.create_scoped_room(&root, [210; 16], "Scoped re-invitation".into(), Kind::Group)
        })
        .await?;
    let original = add_scoped_member(actors, room, a, 1, 1).await?;
    let old = original.local.context("Old scoped member")?;
    let head = original.head;
    let incoming = actors.handles[0]
        .call(move |owner| {
            owner.send_group(room, head, [211; 16], "Retained from the creator".into())
        })
        .await?;
    let outgoing = actors.handles[1]
        .call(move |owner| {
            owner.send_group(room, head, [212; 16], "Retained from the reader".into())
        })
        .await?;
    wait_room_message(&actors.handles[0], room, outgoing).await?;
    wait_room_message(&actors.handles[1], room, incoming).await?;
    acknowledged(&actors.handles[0], room, incoming).await?;
    acknowledged(&actors.handles[1], room, outgoing).await?;

    ready("First invitation finalized before removal", async || {
        actors.handles[0]
            .call(move |owner| {
                let record = owner.group_record_exact(room, head)?;
                Ok(owner
                    .scoped_room_for(&record)?
                    .context("First membership")?
                    .pending()
                    .is_none())
            })
            .await
    })
    .await?;
    let old_id = old.data.id;
    let removal = actors.handles[0]
        .call(move |owner| {
            owner.exclude_group_member(room, head, old_id)?;
            let record = owner
                .repository
                .group_record(room)?
                .context("Room after removal")?;
            let wire = record
                .debts
                .iter()
                .find(|debt| debt.target == old.data.peer && debt.membership)
                .context("Exact removal debt")?
                .wire_id;
            Ok(owner.repository.group_packet(room, wire)?)
        })
        .await?;
    let removed = room_record(&actors.handles[1], room, Phase::Removed, 2).await?;
    ensure!(
        removed
            .local
            .as_ref()
            .is_some_and(|leaf| leaf.data.id == old_id)
    );
    let removed_head = removed.head;
    let old_device = removed
        .local
        .context("Removed local leaf")?
        .data
        .peer
        .device;
    advance::reopen_receiver(actors, [a, slots[0][1]], [b, slots[1][1]]).await?;
    let archived = room_record(&actors.handles[1], room, Phase::Removed, 2).await?;
    ensure!(archived.head == removed_head && archived.events == removed.events);
    wait_carrier(&actors.handles[0], a).await?;
    wait_carrier(&actors.handles[1], b).await?;

    // Capture one actual selected, signed offer before writing it. Let the
    // normal transport retry after observing the unchanged durable pending ID.
    let send = tokio::time::timeout(
        Duration::from_secs(10),
        actors.handles[0].group_turn.clone().acquire_owned(),
    )
    .await??;
    let receive = tokio::time::timeout(
        Duration::from_secs(10),
        actors.handles[1].group_turn.clone().acquire_owned(),
    )
    .await??;
    actors.handles[0]
        .call(move |owner| {
            owner
                .invite_group(room, removed_head, a)
                .context("Prepare exact re-invitation")
        })
        .await?;
    let invitation = parse_id(&room_view_id(&actors.handles[0], room, "invitation").await?)?;
    wait_group_carrier(&actors.handles[0], a).await?;
    wait_group_carrier(&actors.handles[1], b).await?;
    actors.handles[1].call(move |owner| {
        let archived = owner.group_record_exact(room, removed_head)?;
        ensure!(archived.phase == Phase::Removed && archived.debts.is_empty());
        ensure!(owner.repository.group_records()?.len() == 1);
        let link = live_link(owner, b)?;
        let (snapshot, authority) = owner.require(b, true)?;
        let reference = snapshot.context_ref.context("Retained Direct carrier")?;
        let terminal = owner.scoped_room_for(&archived)?.context("Retained terminal identity")?;
        let old_guard = terminal.carry(&archived, reference, authority.peers.each_ref(), now()?)
            .expect_err("The removed member has no signed transition to the new Head");
        ensure!(old_guard.to_string().contains("Room carrier head proof is unavailable"), "{old_guard:#}");
        // This is the real selection used before opening a group stream.
        // The removed member must be able to open an empty exchange.
        let original_generation = owner.repository.generation();
        for _ in 0..8 {
            ensure!(owner.group_outgoing(&link)?.is_none());
        }
        ensure!(owner.repository.generation() == original_generation);
        println!("SCOPED_REINVITATION_REMOVED_SELECTION room={} archived_head={} before_route_guard=unavailable empty_turns=8 unchanged=true",
            hex(&room), removed_head.epoch);
        Ok(())
    }).await.context("An archived room must permit a real empty group turn")?;
    let held = actors.handles[0]
        .call(move |owner| {
            let link = live_link(owner, a)?;
            for _ in 0..8 {
                let Some(packet) = owner
                    .group_outgoing(&link)
                    .context("Select re-invitation on exact carrier")?
                else {
                    continue;
                };
                let Payload::ScopedControl { control } = &packet.data.payload else {
                    continue;
                };
                if let Control::Offer(offer) = group::decode(control, group::MAX_CONTROL)? {
                    ensure!(
                        offer.data.head == removed_head
                            && offer.data.roster.len() == 1
                            && offer.data.genesis.data.group == room
                            && offer.data.id == invitation
                    );
                    ensure!(owner.invite_group(room, removed_head, a).is_err());
                    return Ok(packet);
                }
            }
            anyhow::bail!("Prepared offer absent after eight group turns")
        })
        .await?;
    ensure!(parse_id(&room_view_id(&actors.handles[0], room, "invitation").await?)? == invitation);
    println!(
        "SCOPED_REINVITATION_PREPARED_SELECTED_WITHHELD room={} invite={} old_leaf={} removal_epoch={}",
        hex(&room),
        hex(&invitation),
        hex(&old_id),
        removed_head.epoch
    );
    let unrelated = slots[0][2];
    let c = slots[2][0];
    let request = [214; 16];
    actors.handles[0]
        .call(move |owner| {
            owner.queue(
                unrelated,
                request,
                "Independent Direct re-invite proof".into(),
            )
        })
        .await?;
    ready("Independent Direct sender ACK", async || {
        actors.handles[0]
            .call(move |owner| {
                Ok(
                    owner.repository.request_delivery(unrelated, request)? == Some(2)
                        && owner.repository.counts(unrelated)?.debt == 0,
                )
            })
            .await
    })
    .await?;
    let direct = actors.handles[0]
        .call(move |owner| {
            Ok(owner
                .repository
                .request(unrelated, request)?
                .context("Exact Direct request")?
                .0
                .event
                .context("Exact Direct event")?)
        })
        .await?;
    actors.handles[2]
        .call(move |owner| {
            let row = owner
                .repository
                .history_point(c, direct)?
                .context("Independent receiver original")?;
            ensure!(row.request == request && row.text == "Independent Direct re-invite proof");
            Ok(())
        })
        .await?;
    drop(receive);
    drop(send);
    let offered = room_record(&actors.handles[1], room, Phase::Invited, 1)
        .await
        .context("Deliver retained re-invitation")?;
    ensure!(
        offered.head == removed_head
            && parse_id(&room_view_id(&actors.handles[1], room, "invitation").await?)?
                == invitation
    );
    actors.handles[1]
        .call(move |owner| {
            let link = live_link(owner, b)?;
            let before = owner.repository.generation();
            ensure!(
                owner.group_ingest(&link, held)?.is_none()
                    && owner.repository.generation() == before
            );
            Ok(())
        })
        .await
        .context("Idempotent receipt of exact offer")?;
    let root = actors._dir.path().join("b/root");
    actors.handles[1]
        .call(move |owner| {
            owner.join_room(&root, room, removed_head, invitation, true)?;
            owner.join_room(&root, room, removed_head, invitation, true)
        })
        .await?;
    let candidate = parse_id(&room_view_id(&actors.handles[0], room, "scoped_candidate").await?)?;
    actors.handles[0]
        .call(move |owner| owner.accept_scoped_room_candidate(room, removed_head, candidate))
        .await?;
    let fresh = room_record(&actors.handles[1], room, Phase::Active, 2).await?;
    ensure!(
        fresh
            .local
            .as_ref()
            .is_some_and(|leaf| leaf.data.id != old_id && leaf.data.peer.device != old_device)
            && fresh.head.epoch == removed_head.epoch + 1
    );
    let next_head = fresh.head;
    let fresh_leaf = fresh.local.context("Fresh leaf")?.data.id;

    actors.handles[1]
        .call(move |owner| {
            let link = live_link(owner, b)?;
            let revision = owner.group_record_exact(room, next_head)?.revision;
            let refusal = owner.group_ingest(&link, removal).unwrap_err();
            ensure!(
                refusal.to_string().contains("Group frame recipient"),
                "{refusal:#}"
            );
            let current = owner.group_record_exact(room, next_head)?;
            ensure!(
                current.revision == revision
                    && current
                        .local
                        .as_ref()
                        .is_some_and(|leaf| leaf.data.id == fresh_leaf)
            );
            let history = owner
                .repository
                .group_history(room, &[incoming, outgoing])?;
            ensure!(
                history.len() == 2
                    && history[0].1 == HistoryOrigin::Incoming
                    && history[1].1 == HistoryOrigin::Own
            );
            Ok(())
        })
        .await?;
    let event = actors.handles[1]
        .call(move |owner| {
            owner.send_group(
                room,
                next_head,
                [213; 16],
                "Ordinary original from the fresh leaf".into(),
            )
        })
        .await?;
    wait_room_message(&actors.handles[0], room, event).await?;
    acknowledged(&actors.handles[1], room, event).await?;
    println!(
        "SCOPED_REINVITATION_COMPLETE room={} invite={} fresh_leaf={} old_removal_refused=true room_event={} room_debt=0 direct_event={} direct_debt=0",
        hex(&room),
        hex(&invitation),
        hex(&fresh_leaf),
        hex(&event),
        hex(&direct)
    );
    Ok(())
}
