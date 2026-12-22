use super::*;
use crate::ordered_dialog::runtime2::notifications::{Body, Request, Response, SessionKey};
use db::notifications::{Change, Update};
use db::reading::Target;

const INSTANCE: Id = [188; 32];
const NONCE: [u8; 16] = [41; 16];
const TEXT: &str = "Incoming notification exact Direct original";
const GROUP: &str = "Incoming notification exact group original";
const CHANNEL: &str = "Incoming notification exact channel original";

fn with_notification_fault<T>(
    schedule: serde_json::Value,
    check: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let path = std::env::var_os("KILOGRAM_TEST_OD2_SCHEDULE").context("Disposable authority/time schedule")?;
    let before = std::fs::read(&path)?;
    let replace = |bytes: &[u8]| -> Result<()> {
        let parent = std::path::Path::new(&path).parent().context("Schedule parent")?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    };
    replace(&serde_json::to_vec(&schedule)?)?;
    let outcome = check();
    replace(&before)?;
    outcome
}

fn take_exact(owner: &mut Owner2, session: SessionKey, event: Id) -> Result<u64> {
    let Response::Tickets(tickets) = owner.notification_request(INSTANCE, Request::Take { session })?
    else { anyhow::bail!("Notification tickets missing") };
    ensure!(tickets.len() == 1 && tickets[0].event == event);
    Ok(tickets[0].id)
}

fn issue_exact(owner: &mut Owner2, session: SessionKey, event: Id) -> Result<String> {
    let ticket = take_exact(owner, session, event)?;
    let Response::Granted(grant) = owner.notification_request(INSTANCE, Request::Reserve { session, ticket })?
    else { anyhow::bail!("Notification grant missing") };
    Ok(grant.token)
}

fn migrate(owner: &mut Owner2) -> Result<()> {
    let repo = &mut owner.repository;
    let layout = repo.forwarding_layout()?;
    let upgrade = |layout: db::groups::Layout, token| db::groups::GroupsUpgrade {
        source_generation: layout.generation, source_digest: layout.digest, token,
    };
    let forward = upgrade(layout.clone(), [181; 32]);
    repo.account_commit(layout.generation, forward.token, db::AccountOperation::InitializeForwarding(forward), &mut || Ok(()))?;
    let previous = repo.notifications_layout()?;
    let notifications = upgrade(previous.clone(), [182; 32]);
    let operation = db::AccountOperation::InitializeNotifications(notifications.clone());
    ensure!(repo.account_commit(previous.generation, notifications.token, operation.clone(),
        &mut || Err(db::Error::PolicyRejected("withheld notifications migration"))).is_err());
    ensure!(repo.notifications_layout()? == previous && repo.notification_preferences().is_err());
    let result = repo.account_commit(previous.generation, notifications.token, operation.clone(), &mut || Ok(()))?;
    let retry = repo.account_commit(previous.generation, notifications.token, operation, &mut || Ok(()))?;
    ensure!(retry.duplicate && result.generation == retry.generation);
    owner.recover()?;
    let preferences = owner.repository.notification_preferences()?;
    ensure!(!preferences.enabled && !preferences.sound && preferences.revision == 0);
    ensure!(owner.repository.notifications_layout()?.upgrade == Some(notifications));
    Ok(())
}

fn attach(owner: &mut Owner2) -> Result<SessionKey> {
    let Response::Attached(session) = owner.notification_request(INSTANCE, Request::Attach { nonce: NONCE })?
    else { anyhow::bail!("Exact notification session did not attach") };
    Ok(session)
}

async fn receiver(actors: &Accounts, node: usize) -> Result<SessionKey> {
    actors.handles[node].call(|owner| {
        migrate(owner)?;
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Attach { nonce: NONCE })?, Response::Unavailable));
        let update = Update { revision: 0, change: Change::Enabled(true) };
        let Response::Preferences(enabled) = owner.notification_request(INSTANCE, Request::Update {
            operation: [183; 32], update,
        })? else { anyhow::bail!("Enable settings") };
        ensure!(enabled.enabled && enabled.revision == 1 && !enabled.sound);
        ensure!(owner.notification_request(INSTANCE, Request::Update {
            operation: [184; 32], update: Update { revision: 0, change: Change::Sound(true) },
        }).is_err());
        let session = attach(owner)?;
        ensure!(owner.notification_request(INSTANCE, Request::Attach { nonce: [42; 16] }).is_err());
        ensure!(owner.notification_request([189; 32], Request::Take { session }).is_err());
        println!("NOTIFICATIONS_PREFERENCES default_off=true final_gate_rollback=true exact_upgrade_replay=true repository_reopen=true cas_stale_refused=true");
        Ok(session)
    }).await
}

fn reserve_open(owner: &mut Owner2, session: SessionKey, expected: Id, body: &str, room: Option<(Id, bool)>) -> Result<String> {
    let Response::Tickets(tickets) = owner.notification_request(INSTANCE, Request::Take { session })? else {
        anyhow::bail!("No notification take response")
    };
    ensure!(tickets.len() == 1 && tickets[0].event == expected, "Exact incoming and no control/own tickets");
    let ticket = tickets[0];
    match (room, ticket.target) {
        (None, Target::Direct(_)) => {}
        (Some((expected, _)), Target::Room(actual)) if expected == actual => {}
        _ => anyhow::bail!("Wrong notification target"),
    }
    let Response::Granted(grant) = owner.notification_request(INSTANCE, Request::Reserve { session, ticket: ticket.id })?
    else { anyhow::bail!("Notification grant missing") };
    ensure!(!grant.sound && (1..=500).contains(&grant.remaining_ms));
    ensure!(matches!(owner.notification_request(INSTANCE, Request::Reserve { session, ticket: ticket.id })?, Response::Unavailable));
    let token = grant.token;
    ensure!(owner.notification_request([189; 32], Request::Open { session, token: token.clone() }).is_err());
    ensure!(matches!(owner.notification_request(INSTANCE, Request::Open {
        session, token: String::from("file:///irrelevant"),
    })?, Response::Unavailable));
    let Response::Opened(card) = owner.notification_request(INSTANCE, Request::Open { session, token: token.clone() })?
    else { anyhow::bail!("Exact token did not open") };
    ensure!(card.event == expected && card.target == ticket.target && card.channel == room.is_some_and(|(_, channel)| channel)
        && matches!(card.body, Body::Text(actual) if actual == body));
    ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token: token.clone() })?, Response::Unavailable));
    ensure!(matches!(owner.notification_request(INSTANCE, Request::Refresh { session, event: expected })?, Response::Opened(_)));
    ensure!(matches!(owner.notification_request(INSTANCE, Request::CloseCard { session, event: expected })?, Response::Completed));
    ensure!(matches!(owner.notification_request(INSTANCE, Request::Refresh { session, event: expected })?, Response::Unavailable));
    println!("NOTIFICATIONS_EXACT_OPEN kind={} event={} reserve_once=true cross_instance_refused=true input_refused=true open_once=true back=true",
        match room { None => "direct", Some((_, false)) => "group", Some((_, true)) => "channel" }, hex(&expected));
    Ok(token)
}

async fn direct(actors: &Accounts, slots: &[Vec<u8>], session: SessionKey) -> Result<()> {
    let (a, b) = (&actors.handles[0], &actors.handles[1]);
    let (ab, ba) = (slots[0][0], slots[1][0]);
    let request = [186; 16];
    a.call(move |owner| owner.queue(ab, request, TEXT.into()).map(|_| ())).await?;
    ready("notification original durable sender ACK", async || {
        a.call(move |owner| Ok(owner.repository.request_delivery(ab, request)? == Some(2))).await
    }).await?;
    let event = a.call(move |owner| {
        ensure!(owner.repository.counts(ab)?.debt == 0);
        owner.repository.request(ab, request)?.and_then(|(result, _)| result.event).context("Exact event")
    }).await?;
    b.call(move |owner| {
        let row = owner.repository.history_point(ba, event)?.context("Exact receiver row")?;
        let receipt = owner.repository.receipt(ba, row.role, row.ordinal)?.context("Exact receiver receipt")?;
        ensure!(wire::ParsedReceipt2::parse(&receipt)?.fields().event == event);
        let target = Target::Direct(owner.snapshot(ba)?.context_ref.context("Scoped context")?);
        let before = owner.repository.reading_summaries(&[target], Some(target))?.pop().flatten().context("Reading summary")?;
        ensure!(before.exact.iter().any(|(_, id)| *id == event));
        let token = reserve_open(owner, session, event, TEXT, None)?;
        let after = owner.repository.reading_summaries(&[target], Some(target))?.pop().flatten().context("Reading readback")?;
        ensure!(before == after);
        owner.recover()?;
        ensure!(owner.notification_request(INSTANCE, Request::Open { session, token }).is_err());
        ensure!(owner.repository.history_point(ba, event)?.is_some());
        println!("NOTIFICATIONS_DIRECT event={} request={} durable_ack=true debt=0 exact_receipt={} reading_unchanged=true reopen_invalidates=true",
            hex(&event), hex(&request), hex(&wire::ParsedReceipt2::parse(&receipt)?.id()));
        Ok(())
    }).await
}

async fn direct_consent_fence(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let (a, b) = (&actors.handles[0], &actors.handles[1]);
    let (from, to) = (slots[0][0], slots[1][0]);
    let session = b.call(attach).await?;
    let event = committed_batch(actors, from, to, 105, 105).await?[0];
    b.call(move |owner| {
        let token = issue_exact(owner, session, event)?;
        let snapshot = owner.snapshot(to)?;
        let expiry = owner.current(&snapshot, now()?)?.consent.interval().1;
        let generation = owner.repository.generation();
        with_notification_fault(serde_json::json!({"clock": expiry}), || {
            let refusal = owner.current(&snapshot, now()?).err().context("Expired Direct consent must be refused")?;
            ensure!(format!("{refusal:#}").contains("ConsentExpired"), "{refusal:#}");
            ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token: token.clone() })?,
                Response::Unavailable));
            Ok(())
        })?;
        ensure!(owner.repository.generation() == generation && owner.repository.history_point(to, event)?.is_some());
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token })?, Response::Unavailable));
        Ok(())
    }).await?;
    let healthy = committed_batch(actors, from, to, 106, 106).await?[0];
    b.call(move |owner| {
        reserve_open(owner, session, healthy, "Notification pressure original 106", None)?;
        println!("NOTIFICATIONS_DIRECT_CONSENT event={} expiry_refused=true consumed=true retained=true healthy={}",
            hex(&event), hex(&healthy));
        Ok(())
    }).await
}

async fn rooms(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    use kilogram_protocol::channels_v1::Kind;
    let sender = &actors.handles[0];
    let receiver = &actors.handles[1];
    for (index, kind, body) in [(0, Kind::Group, GROUP), (1, Kind::Channel, CHANNEL)] {
        let root = actors._dir.path().join("a/root");
        let room = sender.call(move |owner| owner.create_scoped_room(&root, [190 + index; 16], format!("Notification fixture {index}"), kind)).await?;
        let record = add_scoped_member(actors, room, slots[0][0], 1, 1).await?;
        let head = record.head;
        let session = receiver.call(attach).await?;
        let publish = |sequence: u8| async move {
            let event = sender.call(move |owner| {
                let mut request = *b"notify-room-0000";
                request[14] = index;
                request[15] = sequence;
                if kind == Kind::Group {
                    owner.send_group(room, head, request, body.into())
                } else {
                    let view = owner.group_view()?;
                    let card = view["groups"].as_array().context("Channel cards")?.iter()
                        .find(|card| card["id"] == hex(&room)).context("Channel audience")?;
                    owner.publish_channel_text(room, serde_json::from_value(card["channel_audience"].clone())?,
                        request, [210 + sequence; 32], body.into())
                }
            }).await?;
            wait_room_message(receiver, room, event).await?;
            Ok::<_, anyhow::Error>(event)
        };
        let event = publish(1).await?;
        receiver.call(move |owner| {
            reserve_open(owner, session, event, body, Some((room, kind == Kind::Channel)))?;
            Ok(())
        }).await?;
        for (sequence, fault) in [(2, "authority"), (4, "clock")] {
            let opened = publish(sequence).await?;
            let token = receiver.call(move |owner| issue_exact(owner, session, opened)).await?;
            let pending = publish(sequence + 1).await?;
            receiver.call(move |owner| {
                let ticket = take_exact(owner, session, pending)?;
                let record = owner.group_record_exact(room, head)?;
                let generation = owner.repository.generation();
                let schedule = if fault == "authority" {
                    serde_json::json!({"authority_read_failure":true})
                } else {
                    serde_json::json!({"clock": owner.repository.account_profile()?.wall_high_water.saturating_sub(1)})
                };
                with_notification_fault(schedule, || {
                    let gate = owner.group_self_for(&record).err().context("Expected current room gate refusal")?;
                    ensure!(format!("{gate:#}").contains(if fault == "authority" { "AuthorityReadFailure" } else { "ClockBlocked" }));
                    ensure!(matches!(owner.notification_request(INSTANCE, Request::Reserve { session, ticket })?, Response::Unavailable));
                    ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token: token.clone() })?, Response::Unavailable));
                    Ok(())
                })?;
                let retained = owner.group_record_exact(room, head)?;
                ensure!(retained.phase == db::groups::Phase::Active && retained.local == record.local);
                ensure!(owner.repository.generation() == generation && owner.repository.group_history(room, &[opened, pending])?.len() == 2);
                ensure!(matches!(owner.notification_request(INSTANCE, Request::Reserve { session, ticket })?, Response::Unavailable));
                ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token })?, Response::Unavailable));
                println!("NOTIFICATIONS_ROOM_FENCE kind={kind:?} fault={fault} ticket={} token={} phase=active durable_unchanged=true spent=true",
                    hex(&pending), hex(&opened));
                Ok(())
            }).await?;
        }
        let refresh = publish(6).await?;
        receiver.call(move |owner| {
            owner.invalidate();
            ensure!(owner.leases.iter().all(Option::is_none));
            let token = issue_exact(owner, session, refresh)?;
            ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token })?,
                Response::Opened(card) if card.event == refresh));
            let generation = owner.repository.generation();
            with_notification_fault(serde_json::json!({"authority_read_failure":true}), || {
                ensure!(matches!(owner.notification_request(INSTANCE, Request::Refresh { session, event: refresh })?, Response::Unavailable));
                Ok(())
            })?;
            ensure!(owner.repository.generation() == generation);
            ensure!(matches!(owner.notification_request(INSTANCE, Request::Refresh { session, event: refresh })?,
                Response::Opened(card) if card.event == refresh));
            ensure!(matches!(owner.notification_request(INSTANCE, Request::CloseCard { session, event: refresh })?, Response::Completed));
            println!("NOTIFICATIONS_ROOM_OFFLINE kind={kind:?} open={} refresh_refused=true healthy=true no_carrier=true", hex(&refresh));
            Ok(())
        }).await?;
        let leaving = publish(7).await?;
        receiver.call(move |owner| {
            let token = issue_exact(owner, session, leaving)?;
            owner.leave_group(room, head)?;
            let changed = owner.repository.group_record(room)?.context("Actual local leave")?;
            ensure!(changed.phase == db::groups::Phase::Left);
            ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token })?, Response::Unavailable));
            ensure!(owner.repository.group_history(room, &[leaving])?.len() == 1);
            println!("NOTIFICATIONS_ROOM_LEFT kind={kind:?} event={} old_token_refused=true retained=true", hex(&leaving));
            Ok(())
        }).await?;
    }
    Ok(())
}

#[test]
fn notifications_scoped_direct_group_and_channel_exact_owner() -> Result<()> {
    std::thread::Builder::new().name("notifications-owner-fixture".into()).stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_features(false, false, true, true, true).await?;
            let result = async {
                for (node, lane) in [(0, slots[0][0]), (1, slots[1][0])] {
                    ready("notification Direct ready", || actors.handles[node].call(move |owner| Ok(owner.snapshot(lane)?.head.active))).await?;
                }
                let session = receiver(&actors, 1).await?;
                direct(&actors, &slots, session).await?;
                direct_consent_fence(&actors, &slots).await?;
                rooms(&actors, &slots).await?;
                pressure(&actors, &slots).await
            }.await;
            let cleanup = actors.close().await;
            result.and(cleanup)
        }))?.join().map_err(|_| anyhow::anyhow!("Notification Owner fixture panicked"))?
}


fn pressure_request(index: u8) -> [u8; 16] {
    let mut request = *b"notify-pressure!";
    request[15] = index;
    request
}

async fn committed_batch(actors: &Accounts, from: u8, to: u8, first: u8, last: u8) -> Result<Vec<Id>> {
    let (a, b) = (&actors.handles[0], &actors.handles[1]);
    a.call(move |owner| {
        for index in first..=last {
            owner.queue(from, pressure_request(index), format!("Notification pressure original {index}"))
                .with_context(|| format!("Queue exact pressure request {index}"))?;
        }
        Ok(())
    }).await?;
    ready("pressure batch is materialized by the receiver", async || {
        let expected = a.call(move |owner| {
            let mut rows = Vec::new();
            for index in first..=last {
                if let Some(event) = owner.repository.request(from, pressure_request(index))?.and_then(|(req, _)| req.event) {
                    rows.push(event);
                }
            }
            Ok(rows)
        }).await?;
        if expected.len() != usize::from(last - first + 1) { return Ok(false); }
        b.call(move |owner| {
            for (event, index) in expected.into_iter().zip(first..=last) {
                let Some(row) = owner.repository.history_point(to, event)? else { return Ok(false) };
                ensure!(row.request == pressure_request(index) && row.text == format!("Notification pressure original {index}"));
            }
            Ok(true)
        }).await
    }).await?;
    a.call(move |owner| {
        (first..=last).map(|index| owner.repository.request(from, pressure_request(index))?.and_then(|(req, _)| req.event)
            .context("Pressure original must still exist")).collect()
    }).await
}

async fn pressure(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let (a, b) = (&actors.handles[0], &actors.handles[1]);
    let (from, to) = (slots[0][0], slots[1][0]);
    let session = b.call(attach).await?;
    let mut pressure_rows = Vec::new();
    for first in (109..174u8).step_by(4) {
        pressure_rows.extend(committed_batch(actors, from, to, first, (first + 3).min(173)).await?);
        b.call(attach).await?;
    }
    ensure!(pressure_rows.len() == 65);
    b.call(move |owner| {
        // Keep only the real enqueued entries alive for the cap assertions.
        // Token expiration is then checked separately without this fixture clock.
        owner.keep_fixture_notification_queue()?;
        let mut oldest_ticket = None;
        let mut newest_ticket = None;
        for (index, originals) in pressure_rows[1..25].chunks_exact(8).enumerate() {
            let Response::Tickets(tickets) = owner.notification_request(INSTANCE, Request::Take { session })?
            else { anyhow::bail!("Pressure missing bounded take") };
            ensure!(tickets.iter().map(|ticket| ticket.event).eq(originals.iter().copied()));
            if index == 0 { oldest_ticket = tickets.first().map(|ticket| ticket.id); }
            newest_ticket = tickets.last().map(|ticket| ticket.id);
        }
        let ticket = oldest_ticket.context("Original issued ticket")?;
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Reserve { session, ticket })?, Response::Unavailable));
        let ticket = newest_ticket.context("Current issued ticket")?;
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Reserve { session, ticket })?, Response::Granted(_)));
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Detach { session })?, Response::Completed));
        attach(owner)?;
        println!("NOTIFICATIONS_MAILBOX queued=64 actual_originals=65 take=8 issued=16 first_evicted=true controlled_candidate_clock=true");
        Ok(())
    }).await?;
    let mut tokens = Vec::new();
    for first in (70..102u8).step_by(4) {
        let rows = committed_batch(actors, from, to, first, first + 3).await?;
        let added = b.call(move |owner| {
            let Response::Tickets(tickets) = owner.notification_request(INSTANCE, Request::Take { session })?
            else { anyhow::bail!("Pressure missing take") };
            ensure!(tickets.iter().map(|ticket| ticket.event).collect::<Vec<_>>() == rows);
            let mut granted = Vec::new();
            for ticket in tickets {
                let Response::Granted(grant) = owner.notification_request(INSTANCE, Request::Reserve { session, ticket: ticket.id })?
                else { anyhow::bail!("Pressure reserve before 32") };
                granted.push(grant.token);
            }
            Ok(granted)
        }).await?;
        tokens.extend(added);
    }
    ensure!(tokens.len() == 32 && tokens.iter().collect::<std::collections::BTreeSet<_>>().len() == 32);
    let rejected = committed_batch(actors, from, to, 102, 102).await?[0];
    let expired = tokens.remove(0);
    b.call(move |owner| {
        let Response::Tickets(tickets) = owner.notification_request(INSTANCE, Request::Take { session })?
        else { anyhow::bail!("Pressure missing refusal take") };
        ensure!(tickets.len() == 1 && tickets[0].event == rejected);
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Reserve { session, ticket: tickets[0].id })?, Response::Unavailable));
        owner.expire_fixture_notification(&expired)?;
        ensure!(matches!(owner.notification_request(INSTANCE, Request::Open { session, token: expired })?, Response::Unavailable));
        ensure!(owner.repository.history_point(to, rejected)?.is_some());
        Ok(())
    }).await?;
    let after_expiry = committed_batch(actors, from, to, 103, 103).await?[0];
    let target = b.call(move |owner| {
        reserve_open(owner, session, after_expiry, "Notification pressure original 103", None)?;
        let context = owner.snapshot(to)?.context_ref.context("Pressure exact contact")?;
        let target = db::notifications::MuteTarget::Contact(context.relationship);
        let update = Update { revision: owner.repository.notification_preferences()?.revision,
            change: Change::Mute { target, muted: true } };
        let Response::Preferences(prefs) = owner.notification_request(INSTANCE, Request::Update { operation: [201; 32], update })
            .context("save exact Scoped notification mute")?
        else { anyhow::bail!("Mute not saved") };
        ensure!(prefs.muted(target));
        owner.recover()?;
        ensure!(owner.repository.notification_preferences()?.muted(target));
        attach(owner)?;
        Ok(target)
    }).await?;
    let other_from = slots[0][1];
    let other_to = slots[1][1];
    ready("the recipient's other wire is active after reopen", async || {
        b.call(move |owner| Ok(owner.snapshot(other_to)?.head.active)).await
    }).await?;
    let muted = committed_batch(actors, other_from, other_to, 104, 104).await?[0];
    b.call(move |owner| {
        ensure!(owner.repository.notification_preferences()?.muted(target));
        ensure!(owner.repository.history_point(other_to, muted)?.is_some());
        let Response::Tickets(tickets) = owner.notification_request(INSTANCE, Request::Take { session })?
        else { anyhow::bail!("Mute take response") };
        ensure!(tickets.is_empty());
        Ok(())
    }).await?;
    ready("both wires retain their ordinary acknowledgement progress", async || {
        a.call(move |owner| Ok(owner.repository.counts(from)?.debt == 0
            && owner.repository.counts(other_from)?.debt == 0
            && owner.repository.request_delivery(other_from, pressure_request(104))? == Some(2))).await
    }).await?;
    println!("NOTIFICATIONS_PRESSURE tokens=32 refused33={} controlled_expiry=true next={} muted_other_wire={} debt=0 ordinary_history=true",
        hex(&rejected), hex(&after_expiry), hex(&muted));
    Ok(())
}
