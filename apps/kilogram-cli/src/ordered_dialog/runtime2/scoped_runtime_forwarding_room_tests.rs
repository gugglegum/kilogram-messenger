use super::*;
use crate::ordered_dialog::runtime2::owner::Owner2;
use db::forwarding::{Destination, FileDraft, Slot};
use db::group_attachments::{Copy as RoomCopy, State as RoomFile};
use db::groups::{Application, ChannelEpoch, ChannelState, Record};
use kilogram_protocol::channels_v1::{self as channel, Audience, Kind};
use kilogram_protocol::groups_v1::{Delivery, Packet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

const GROUP_QUEUE: usize = 64;
const BYTES: &[u8] = b"Exact compound forwarding fixture\0\xff\xa5";

fn numbered(domain: u8, index: usize) -> [u8; 16] {
    let mut request = [domain; 16];
    request[8..].copy_from_slice(&(index as u64).to_be_bytes());
    request
}

fn get_room(owner: &Owner2, id: Id) -> Result<Record> {
    owner
        .repository
        .group_record(id)?
        .context("Fixture room record")
}

fn queued(record: &Record) -> usize {
    record
        .debts
        .iter()
        .filter_map(|debt| debt.event)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

fn ordinary_ready(owner: &Owner2, context: u8, object: Id) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    let copy = owner.file_copy(context, object)?;
    ensure!(matches!(copy.state, db::AttachmentState::Ready(_)));
    Ok(zeroize::Zeroizing::new(postcard::to_allocvec(&copy)?))
}

#[derive(Clone, Copy)]
struct ExactFile {
    room: Id,
    capture: Id,
    slot_revision: u64,
    request: [u8; 16],
    draft: FileDraft,
}

#[derive(PartialEq, Eq)]
struct RoomState {
    layout: db::groups::Layout,
    slot: Slot,
    record: Record,
    secrets: zeroize::Zeroizing<Vec<u8>>,
    outbox: Vec<Packet>,
    copy: RoomCopy,
    descriptor: Id,
    file_intent: Option<db::group_attachments::Intent>,
    pending_channel: Option<ChannelState>,
    original_channel: Option<channel::PublicationIntent>,
    epoch: Option<ChannelEpoch>,
    request: Option<db::groups::RequestReceipt>,
}

fn before_commit(owner: &mut Owner2, file: ExactFile) -> Result<RoomState> {
    let record = get_room(owner, file.room)?;
    let repo = &mut owner.repository;
    let outbox = record
        .debts
        .iter()
        .map(|debt| repo.group_packet(file.room, debt.wire_id))
        .collect::<db::Result<_>>()?;
    let copy = repo
        .group_file_copies()?
        .into_iter()
        .find(|row| row.object == file.draft.object)
        .context("Forward-owned Ready")?;
    let descriptor = repo
        .group_file_draft(copy.object)?
        .context("Ready descriptor")?
        .descriptor()?;
    let epoch = (record.kind()? == Kind::Channel)
        .then(|| repo.channel_epoch(file.room, record.head))
        .transpose()?;
    Ok(RoomState {
        layout: repo.forwarding_layout()?,
        slot: repo.forwarding_slot()?,
        secrets: repo
            .group_secrets(file.room)?
            .context("Durable MLS and scoped room state")?,
        request: repo.group_request(file.room, file.request)?,
        file_intent: repo.group_file_intent(copy.object)?,
        pending_channel: repo.channel_state(file.room)?,
        original_channel: repo.channel_original_intent(file.room, file.request)?,
        record,
        outbox,
        copy,
        descriptor: descriptor.digest()?,
        epoch,
    })
}

async fn prepare_file(actor: &Handle2, source: Source, room: Id, capture: Id) -> Result<ExactFile> {
    actor
        .call(move |owner| {
            let revision = owner.repository.forwarding_slot()?.revision;
            let target = owner.capture_forward_destination(Target::Room(room))?;
            owner.prepare_forward(revision, capture, source, target)?;
            Ok(())
        })
        .await?;
    let mut file = None;
    ready("compound room file becomes Ready", async || {
        file = actor
            .call(move |owner| {
                let slot = owner.repository.forwarding_slot()?;
                let Phase::Prepared(intent) = &slot.phase else {
                    anyhow::bail!("Missing room preparation")
                };
                ensure!(intent.source == source && intent.capture == capture);
                if intent.expires.is_none() {
                    return Ok(None);
                }
                let draft = slot.file_reservation().context("Forward reserved object")?;
                ensure!(owner.group_copy(room, draft.object)?.state == RoomFile::Ready);
                Ok(Some(ExactFile {
                    room,
                    capture,
                    slot_revision: slot.revision,
                    request: intent.request,
                    draft,
                }))
            })
            .await?;
        Ok(file.is_some())
    })
    .await?;
    file.context("Ready forwarding request")
}

fn refusal(
    owner: &mut Owner2,
    file: ExactFile,
    expected: &str,
    stop_at_gate: bool,
) -> Result<RoomState> {
    let before = before_commit(owner, file)?;
    ensure!(before.copy.state == RoomFile::Ready && before.copy.revision == file.draft.revision);
    ensure!(
        before.request.is_none()
            && before.file_intent.is_none()
            && before.original_channel.is_none()
    );
    ensure!(
        before
            .pending_channel
            .as_ref()
            .is_none_or(|value| !value.intents.iter().any(|row| row.request == file.request))
    );
    let previous_stop = owner.stop.swap(stop_at_gate, Ordering::AcqRel);
    let outcome = owner.send_forward(file.slot_revision, file.capture);
    owner.stop.store(previous_stop, Ordering::Release);
    let error = outcome.expect_err("Refused compound operation returned success");
    ensure!(
        error.to_string().contains(expected),
        "Wrong refusal: {error:#}"
    );
    ensure!(
        before_commit(owner, file)? == before,
        "Refused compound operation changed protected state"
    );
    Ok(before)
}

fn accept_and_replay(owner: &mut Owner2, file: ExactFile, before: RoomState) -> Result<(Id, Id)> {
    // Drop the successful return before the caller can obtain the EventId.
    drop(owner.send_forward(file.slot_revision, file.capture)?);
    let repo = &mut owner.repository;
    let accepted_layout = repo.forwarding_layout()?;
    let receipt = repo
        .group_request(file.room, file.request)?
        .context("Room receipt after commit")?;
    let accepted = repo.forwarding_slot()?;
    let after = get_room(owner, file.room)?;
    let repo = &mut owner.repository;
    let event = receipt.event;
    let position = after.events.iter().filter(|row| row.event == event).count();
    ensure!(position == 1 && after.events.len() == before.record.events.len() + 1);
    let Phase::Accepted(captured) = accepted.phase else {
        anyhow::bail!("No durable acceptance")
    };
    ensure!(
        captured.request == file.request
            && captured.event == Some(event)
            && captured.intent == receipt.intent
    );
    let copy = repo
        .group_file_copies()?
        .into_iter()
        .find(|entry| entry.object == file.draft.object)
        .context("Published copy")?;
    ensure!(copy.attachment == file.draft.attachment && copy.state == RoomFile::Sent(event));
    let descriptor = repo
        .group_file(file.room, event)?
        .context("Published descriptor")?
        .descriptor()?;
    ensure!(
        descriptor.digest()? == before.descriptor
            && descriptor.attachment_id == file.draft.attachment
    );
    let persisted_secrets = repo
        .group_secrets(file.room)?
        .context("Published MLS state")?;
    ensure!(persisted_secrets != before.secrets);
    let my_debts: Vec<_> = after
        .debts
        .iter()
        .filter(|debt| debt.event == Some(event))
        .collect();
    ensure!(my_debts.len() == 1);
    let wire = my_debts[0].wire_id;
    let packet = repo.group_packet(file.room, wire)?;
    ensure!(
        repo.group_file_intent(file.draft.object)?.is_none(),
        "Remember must be consumed by Publish"
    );
    if let Some(old_epoch) = before.epoch {
        ensure!(
            after.head.epoch == before.record.head.epoch + 1
                && after.roster == before.record.roster
        );
        let old = repo.channel_epoch(file.room, old_epoch.head)?;
        let current = repo.channel_epoch(file.room, after.head)?;
        ensure!(
            old.positions == old_epoch.positions
                && old.positions.len() == channel::EPOCH_PUBLICATIONS
        );
        ensure!(
            old.prefix.is_some()
                && current.positions.len() == 1
                && current.positions[0].event == event
        );
        let intent = repo
            .channel_original_intent(file.room, file.request)?
            .context("Accepted channel intent")?;
        ensure!(intent.digest()? == receipt.intent);
        ensure!(
            matches!(intent.content, channel::ContentIntent::File { object, revision, .. }
                        if object == file.draft.object && revision == file.draft.revision)
        );
        let channel = repo
            .channel_state(file.room)?
            .context("Publisher channel state")?;
        ensure!(
            channel.membership == before.pending_channel.context("Old audience")?.membership
                && !channel
                    .intents
                    .iter()
                    .any(|row| row.request == file.request)
        );
        ensure!(
            before
                .record
                .debts
                .iter()
                .filter(|debt| debt.event.is_some())
                .all(|debt| after.debts.contains(debt)),
            "Rollover lost an eligible offline publication"
        );
    } else {
        ensure!(after.head == before.record.head);
        ensure!(
            repo.channel_original_intent(file.room, file.request)?
                .is_none()
        );
    }
    owner.recover()?;
    let status = owner.forward_status()?;
    let replay = owner.send_forward(file.slot_revision, file.capture)?;
    ensure!(
        status == replay
            && replay["state"] == "accepted"
            && replay["event"] == hex(&event)
            && replay["request"] == hex(&file.request)
    );
    let repo = &mut owner.repository;
    ensure!(repo.forwarding_layout()? == accepted_layout && repo.forwarding_slot()? == accepted);
    ensure!(
        repo.group_secrets(file.room)?.context("Reopened MLS")? == persisted_secrets
            && repo.group_packet(file.room, wire)? == packet
    );
    ensure!(repo.group_file_copies()?.iter().any(|entry| *entry == copy));
    println!(
        "FORWARD_ROOM_COMMIT room={} request={} event={} object={} wire={} old_epoch={} new_epoch={} old_debt={} final_rollback=true exact_replay=true",
        hex(&file.room),
        hex(&file.request),
        hex(&event),
        hex(&copy.object),
        hex(&wire),
        before.record.head.epoch,
        after.head.epoch,
        queued(&before.record)
    );
    Ok((event, descriptor.plaintext_digest))
}

async fn exact_receive(
    actor: &Handle2,
    file: ExactFile,
    event: Id,
    digest: Id,
    path: PathBuf,
) -> Result<()> {
    wait_room_message(actor, file.room, event).await?;
    let export = file.capture;
    let output = path.to_string_lossy().into_owned();
    actor.call(move |owner| {
        let record = get_room(owner, file.room)?;
        ensure!(record.events.iter().filter(|row| row.event == event).count() == 1);
        let row = owner.repository.group_event(file.room, event)?.context("Received original")?;
        ensure!(matches!(row.event, Application::File(ref signed) if signed.data.request == file.request));
        let (_, descriptor) = owner.group_file_descriptor(file.room, event)?;
        ensure!(descriptor.attachment_id == file.draft.attachment && descriptor.plaintext_digest == digest);
        owner.download_group_file(file.room, record.head, event, None, false)
    }).await?;
    ready(
        "verified compound file arrives by room transfer",
        async || {
            actor
                .call(move |owner| {
                    Ok(owner.repository.group_file_copies()?.iter().any(|row| {
            matches!(row.state, RoomFile::Verified { event: saved, .. } if saved == event)
        }))
                })
                .await
        },
    )
    .await?;
    actor.call(move |owner| {
        let copy = owner.repository.group_file_copies()?.into_iter()
            .find(|row| matches!(row.state, RoomFile::Verified { event: saved, .. } if saved == event))
            .context("Verified receiver copy")?;
        owner.export_group_file(file.room, event, copy.object, copy.revision, export, output, None)?;
        Ok(())
    }).await?;
    ready("compound file exported", async || {
        actor
            .call(move |owner| Ok(owner.group_export_status(file.room, export)?.0 == "saved"))
            .await
    })
    .await?;
    ensure!(std::fs::read(path)? == BYTES);
    println!(
        "FORWARD_ROOM_RECEIVED event={} request={} digest={} bytes={} once=true",
        hex(&event),
        hex(&file.request),
        hex(&digest),
        BYTES.len()
    );
    Ok(())
}

async fn exercise(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let a_b = slots[0][0];
    let b_a = slots[1][0];
    let sender = actors.handles[0].clone();
    let reader = actors.handles[1].clone();
    for (actor, context) in [(&sender, a_b), (&reader, b_a)] {
        ready("bilateral scoped file and channel features", async || {
            actor
                .call(move |owner| {
                    Ok(owner.snapshot(context)?.head.active
                        && owner.file_view(context)?["supported"] == true
                        && owner.repository.group_file_feature(context)?.is_some()
                        && owner.repository.channel_feature(context)?.is_some())
                })
                .await
        })
        .await?;
    }
    let root = actors._dir.path().join("a/root");
    let (group, channel) = sender
        .call(move |owner| {
            let layout = owner.repository.forwarding_layout()?;
            let token = [150; 32];
            owner.repository.account_commit(
                layout.generation,
                token,
                db::AccountOperation::InitializeForwarding(db::groups::GroupsUpgrade {
                    source_generation: layout.generation,
                    source_digest: layout.digest,
                    token,
                }),
                &mut || Ok(()),
            )?;
            let group =
                owner.create_scoped_room(&root, [181; 16], "Rollback group".into(), Kind::Group)?;
            let channel = owner.create_scoped_room(
                &root,
                [182; 16],
                "Rollover channel".into(),
                Kind::Channel,
            )?;
            Ok((group, channel))
        })
        .await?;
    let group_head = add_scoped_member(actors, group, a_b, 1, 1).await?.head;
    let channel_head = add_scoped_member(actors, channel, a_b, 1, 1).await?.head;

    let path = actors._dir.path().join("source.bin");
    std::fs::write(&path, BYTES)?;
    let object = sender
        .call(move |owner| owner.import_file(a_b, path))
        .await?;
    ready("ordinary Direct source copy", async || {
        sender
            .call(move |owner| Ok(owner.file_outcome(object) == Some("ready")))
            .await
    })
    .await?;
    let original_request = [180; 16];
    sender
        .call(move |owner| {
            let revision = owner.file_copy(a_b, object)?.revision;
            owner.queue_file(a_b, object, revision, original_request)?;
            Ok(())
        })
        .await?;
    let mut source = None;
    ready("original Direct file acknowledged", async || {
        source = sender
            .call(move |owner| {
                if owner.repository.request_delivery(a_b, original_request)? != Some(2) {
                    return Ok(None);
                }
                let event = owner
                    .repository
                    .request_body(a_b, original_request)?
                    .and_then(|(row, _)| row.event)
                    .context("Original Direct event")?;
                let target = owner.snapshot(a_b)?.context_ref.context("Original wire")?;
                let revision = owner.file_copy(a_b, object)?.revision;
                Ok(Some(Source {
                    target: Target::Direct(target),
                    event,
                    selection: Selection::File { object, revision },
                }))
            })
            .await?;
        Ok(source.is_some())
    })
    .await?;
    let source = source.context("Verified forwarding source")?;
    let other_path = actors._dir.path().join("ordinary-ready.bin");
    std::fs::write(&other_path, b"An unrelated ordinary Ready")?;
    let other = sender
        .call(move |owner| owner.import_file(a_b, other_path))
        .await?;
    ready(
        "unrelated ordinary Ready preserved at pressure",
        async || {
            sender
                .call(move |owner| Ok(owner.file_outcome(other) == Some("ready")))
                .await
        },
    )
    .await?;

    let audience = sender
        .call(move |owner| {
            let Destination::Channel { audience, .. } =
                owner.capture_forward_destination(Target::Room(channel))?
            else {
                anyhow::bail!("Publisher destination missing")
            };
            Ok(audience)
        })
        .await?;
    let first = sender
        .call(move |owner| channel_text(owner, channel, audience, 0))
        .await?;
    wait_room_message(&reader, channel, first).await?;
    ready(
        "first channel debt acknowledged before carrier stops",
        async || {
            sender
                .call(move |owner| Ok(queued(&get_room(owner, channel)?) == 0))
                .await
        },
    )
    .await?;
    actors.stops[1].send_replace(true);
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(join) = actors.tasks[1].join_next().await {
            join?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;

    let offline_last = sender
        .call(move |owner| {
            let mut last = first;
            for index in 1..channel::EPOCH_PUBLICATIONS {
                last = channel_text(owner, channel, audience, index)?;
            }
            for index in 0..GROUP_QUEUE {
                owner.send_group(
                    group,
                    group_head,
                    numbered(218, index),
                    format!("Queue pressure original {index}"),
                )?;
            }
            ensure!(queued(&get_room(owner, group)?) == GROUP_QUEUE);
            let channel_record = get_room(owner, channel)?;
            ensure!(
                channel_record.head == channel_head
                    && queued(&channel_record) == channel::EPOCH_PUBLICATIONS - 1
            );
            ensure!(
                owner
                    .repository
                    .channel_epoch(channel, channel_head)?
                    .positions
                    .len()
                    == channel::EPOCH_PUBLICATIONS
            );
            Ok(last)
        })
        .await?;
    ensure!(
        reader
            .call(move |owner| Ok(owner
                .repository
                .group_event(channel, offline_last)?
                .is_none()))
            .await?
    );

    let reserved = prepare_file(&sender, source, group, [219; 32]).await?;
    let reserved_dir = actors
        ._dir
        .path()
        .join("a/attachments-v1")
        .join(hex(&reserved.draft.object));
    ensure!(reserved_dir.is_dir());
    let other_ready = sender
        .call(move |owner| {
            let before = refusal(owner, reserved, "Групповая очередь заполнена", false)?;
            ensure!(queued(&before.record) == GROUP_QUEUE);
            let ordinary = ordinary_ready(owner, a_b, other)?;
            let status = owner.forward_status()?;
            ensure!(status["state"] == "prepared" && status["request"] == hex(&reserved.request));
            owner.cancel_forward(reserved.slot_revision, Some(reserved.capture))?;
            Ok(ordinary)
        })
        .await?;
    ready(
        "reserved Cancel and cleanup under full group queue",
        async || {
            sender
                .call(move |owner| {
                    Ok(matches!(
                        owner.repository.forwarding_slot()?.phase,
                        Phase::Empty
                    ))
                })
                .await
        },
    )
    .await?;
    ensure!(!reserved_dir.exists());
    let ordinary_snapshot = other_ready.clone();
    sender
        .call(move |owner| {
            ensure!(
                queued(&get_room(owner, group)?) == GROUP_QUEUE
                    && owner
                        .repository
                        .group_request(group, reserved.request)?
                        .is_none()
            );
            ensure!(ordinary_ready(owner, a_b, other)? == ordinary_snapshot);
            ensure!(owner.repository.history_file(a_b, source.event)?.is_some());
            Ok(())
        })
        .await?;
    println!(
        "FORWARD_ROOM_PRESSURE group={} queued={} refused_request={} retired_object={} ordinary_ready={} cleanup=true",
        hex(&group),
        GROUP_QUEUE,
        hex(&reserved.request),
        hex(&reserved.draft.object),
        hex(&other)
    );

    let publication = prepare_file(&sender, source, channel, [220; 32]).await?;
    let (event, hash) = sender
        .call(move |owner| {
            let before = refusal(owner, publication, "OwnerStopped", true)?;
            ensure!(
                before
                    .epoch
                    .as_ref()
                    .is_some_and(|epoch| epoch.positions.len() == channel::EPOCH_PUBLICATIONS)
            );
            ensure!(
                before
                    .record
                    .debts
                    .iter()
                    .any(|debt| debt.event == Some(offline_last))
            );
            accept_and_replay(owner, publication, before)
        })
        .await?;
    ensure!(
        reader
            .call(
                move |owner| Ok(get_room(owner, channel)?.head == channel_head
                    && owner.repository.group_event(channel, event)?.is_none())
            )
            .await?
    );
    let (stop, stopping) = tokio::sync::watch::channel(false);
    start_transport(
        &mut actors.tasks[1],
        &reader,
        &actors.endpoints[1],
        None,
        &slots[1],
        None,
        stopping,
    );
    actors.stops[1] = stop;

    wait_room_message(&reader, channel, offline_last).await?;
    exact_receive(
        &reader,
        publication,
        event,
        hash,
        actors._dir.path().join("received-channel.bin"),
    )
    .await?;
    ready(
        "ordinary group debt releases after the reader returns",
        async || {
            sender
                .call(move |owner| Ok(queued(&get_room(owner, group)?) == 0))
                .await
        },
    )
    .await?;
    sender
        .call(move |owner| {
            let slot = owner.repository.forwarding_slot()?;
            owner.dismiss_forward(slot.revision, publication.capture)?;
            Ok(())
        })
        .await?;

    let next = prepare_file(&sender, source, group, [221; 32]).await?;
    ensure!(next.request != reserved.request && next.draft.object != reserved.draft.object);
    let (event, hash) = sender
        .call(move |owner| {
            let before = refusal(owner, next, "OwnerStopped", true)?;
            accept_and_replay(owner, next, before)
        })
        .await?;
    exact_receive(
        &reader,
        next,
        event,
        hash,
        actors._dir.path().join("received-group.bin"),
    )
    .await?;
    ready(
        "compound Group and Channel receipts durably acknowledged",
        async || {
            sender
                .call(move |owner| {
                    let Some(group_ack) = owner.repository.group_event(group, event)? else {
                        return Ok(false);
                    };
                    Ok(group_ack.deliveries.len() == 1
                        && group_ack
                            .deliveries
                            .iter()
                            .all(|(_, state)| *state == Delivery::Stored)
                        && queued(&get_room(owner, group)?) == 0
                        && queued(&get_room(owner, channel)?) == 0)
                })
                .await
        },
    )
    .await?;
    sender
        .call(move |owner| {
            ensure!(ordinary_ready(owner, a_b, other)? == other_ready);
            ensure!(owner.repository.history_file(a_b, source.event)?.is_some());
            Ok(())
        })
        .await?;
    println!(
        "FORWARD_ROOM_PRESSURE_RELEASE prior={} new={} group_and_channel_debt=0",
        hex(&reserved.request),
        hex(&next.request)
    );
    Ok(())
}

fn channel_text(owner: &mut Owner2, id: Id, audience: Audience, index: usize) -> Result<Id> {
    owner.publish_channel_text(
        id,
        audience,
        numbered(216, index),
        [217; 32],
        format!("Original publication {index}"),
    )
}

#[test]
fn message_forwarding_room_compound_rollback_rollover_and_pressure() -> Result<()> {
    std::thread::Builder::new()
        .name("forwarding-room-r1".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, false, true, true, true).await?;
                    let outcome = exercise(&mut actors, &slots).await;
                    let closed = actors.close().await;
                    if closed.is_ok() {
                        println!("FORWARD_ROOM_CLEAN actors=3");
                    }
                    outcome.and(closed)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Forwarding compound fixture panicked"))?
}
