//! Local checks use separate stores derived from one closed, pre-session pair.
//! Only the original disposable pair can be consumed by the loopback check.
use super::*;

use super::prepared::Pair;

#[test]
fn paired_owner_parks_until_signed_locator_and_closes_without_senders() -> Result<()> {
    std::thread::Builder::new()
        .name("paired-owner-idle".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?
                .block_on(check_pair())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Paired idle fixture panicked"))?
}

async fn check_pair() -> Result<()> {
    let mut pair = Pair::new()?;
    pair.offline(async |[a, b]| check_locators(a, b).await)
        .await?;
    // The second branch never sees the first branch's locator or generation.
    pair.offline(async |owners| {
        for mut owner in owners {
            for c in owner.enabled.clone() {
                ensure!(owner.snapshot(c)?.spec.own_locator.is_none());
                ensure!(owner.snapshot(c)?.spec.peer_locator.is_none());
                ensure!(manual_dial(&mut owner, c)? == ManualDial::WaitForChange);
                ensure!(owner.repository.counts(c)?.sources == 0);
            }
        }
        Ok(())
    })
    .await?;
    pair.check_refusals()?;
    println!("PREPARED_PAIR introductions=1 offline_branches=2 independent=true");
    Ok(())
}

async fn check_locators(mut a: Owner2, mut b: Owner2) -> Result<()> {
    let first = db::scoped_context_at(0).context("First lane")?;
    let other = db::scoped_context_at(1).context("Second lane")?;
    if a.snapshot(first)?.head.role != 0 {
        std::mem::swap(&mut a, &mut b);
    }
    let address = iroh::EndpointAddr::new(iroh::SecretKey::generate().public())
        .with_ip_addr("127.0.0.1:41000".parse()?);
    let signed = b.rotate_locator(first, [42; 32], &address)?;
    ensure!(manual_dial(&mut b, first)? == ManualDial::WaitForChange);
    let mut owner = a;
    owner.account_network_requested = true;
    let initial = owner.repository.generation();
    let (handle, thread) = owner_thread(owner)?;
    let mut finished = handle.finished.clone();
    let mut idle = handle.idle_probe.subscribe();
    let mut primary = handle.transport_changes[context_index(first)].subscribe();
    let secondary = handle.transport_changes[context_index(other)].subscribe();

    let check = tokio::time::timeout(Duration::from_secs(15), async {
        handle
            .call(move |owner| {
                ensure!(manual_dial(owner, first)? == ManualDial::WaitForChange);
                ensure!(manual_dial(owner, other)? == ManualDial::WaitForChange);
                ensure!(owner.repository.generation() == initial);
                Ok(())
            })
            .await?;
        ensure!(
            idle.recv().await?.is_none(),
            "Unaddressed pair scheduled a retry"
        );
        // Publish between the role check and awaiting the watch. The hint
        // must survive this race, but cannot authorize the other lane.
        let after = handle
            .call(move |owner| {
                ensure!(owner.import_locator(other, signed.clone()).is_err());
                ensure!(owner.repository.generation() == initial);
                owner.import_locator(first, signed)?;
                Ok(owner.repository.generation())
            })
            .await?;
        primary.changed().await?;
        ensure!(!secondary.has_changed()? && after > initial);
        idle = idle.resubscribe();
        handle
            .call(move |owner| {
                ensure!(manual_dial(owner, first)? == ManualDial::Connect);
                ensure!(manual_dial(owner, other)? == ManualDial::WaitForChange);
                ensure!(owner.repository.generation() == after);
                for c in [first, other] {
                    ensure!(owner.snapshot(c)?.head.phase == 0);
                }
                Ok(())
            })
            .await?;
        ensure!(
            idle.recv().await?.is_none(),
            "Idle pair has a polling deadline"
        );
        Ok::<(), anyhow::Error>(())
    })
    .await;
    drop(handle);
    ensure!(
        tokio::time::timeout(Duration::from_secs(5), finished.changed())
            .await?
            .is_err()
    );
    thread
        .join()
        .map_err(|_| anyhow::anyhow!("Paired Owner panicked"))?;
    check??;
    Ok(())
}

// Explicit integration case. A single contact and a single authenticated
// connection are shared between the small protocol transitions.
#[test]
#[cfg_attr(
    not(feature = "verification-scoped-fixture"),
    ignore = "explicit two-owner loopback integration"
)]
fn parked_pair_wakes_both_ways_and_delivers_rooms_and_file() -> Result<()> {
    std::thread::Builder::new()
        .name("paired-owner-events".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let mut actors = Pair::new()?.live().await?;
                    let result =
                        tokio::time::timeout(Duration::from_secs(210), exercise(&actors)).await;
                    actors.close().await?;
                    result?
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Pair integration panicked"))?
}

async fn quiet(actors: &Accounts) -> Result<()> {
    // Observe the wait boundary itself. No status request or timer is sent to
    // either Owner during the quiet interval. This is not a CPU benchmark.
    let mut left = actors.handles[0].idle_probe.subscribe();
    let mut right = actors.handles[1].idle_probe.subscribe();
    // Require a fresh park from both, so a busy Owner cannot look idle.
    for h in &actors.handles {
        h.call(|_| Ok(())).await?;
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        left.recv().await?;
        right.recv().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            tokio::select! {
                _ = left.recv() => {},
                _ = right.recv() => {},
                _ = tokio::time::sleep(Duration::from_millis(850)) => break,
            }
        }
    })
    .await
    .context("Owners still waking with no pending work")?;
    println!("PAIR_PARKED owners=2");
    Ok(())
}

async fn settled(h: &Handle2, room: Id, event: Id) -> Result<()> {
    use kilogram_protocol::groups_v1::Delivery;
    on_commit(h, 75, async || {
        h.call(move |o| {
            let row = o.repository.group_event(room, event)?.context("Sender original")?;
            let saved = o.repository.group_record(room)?.context("Sender room")?;
            Ok(row.deliveries.len() == 1
                && row.deliveries[0].1 == Delivery::Stored
                && !saved.debts.iter().any(|debt| debt.event == Some(event)))
        }).await
    }).await.context("Missing durable room acknowledgement")?;
    println!("PAIR_STORED event={} debt=0", hex(&event));
    Ok(())
}

async fn exercise(actors: &Accounts) -> Result<()> {
    use kilogram_protocol::channels_v1::Kind;
    let c = db::scoped_context_at(0).context("First lane")?;
    let binding = move |o: &mut Owner2| -> Result<_> {
        o.require(c, true)?;
        let lease = o.leases[context_index(c)].as_ref().context("No lease")?;
        ensure!(transport::event_link(&lease.connection));
        Ok(lease.binding)
    };
    let mut original = Vec::new();
    for h in &actors.handles {
        on_commit(h, 30, async || {
            h.call(move |o| Ok(o.snapshot(c)?.head.active)).await
        })
        .await?;
        original.push(h.call(binding).await?);
    }
    let a = &actors.handles[0];
    let b = &actors.handles[1];
    let role = a
        .call(move |o| Ok(o.snapshot(c)?.head.role as usize))
        .await?;
    quiet(actors).await?;
    let [dialer, listener] = [&actors.handles[role], &actors.handles[1 - role]];
    same_direction(listener, dialer, c, c, 71, 0..1).await?;
    quiet(actors).await?;
    tiny_file(actors, dialer, listener, c).await?;
    println!("PAIR_FILE verified=true reported=true");
    let path = actors._dir.path().join("a/root");
    let room = a
        .call(move |o| o.create_scoped_room(&path, [181; 16], "Events".into(), Kind::Group))
        .await?;
    let head = add_scoped_member(actors, room, c, 1, 1).await?.head;
    let id = b
        .call(move |o| o.send_group(room, head, [183; 16], "Group".into()))
        .await?;
    on_commit(a, 75, async || {
        a.call(move |o| {
            Ok(o.repository
                .group_event(room, id)?
                .is_some_and(|r| !r.waiting))
        })
        .await
    })
    .await?;
    println!("PAIR_ROOMS group received event={}", hex(&id));
    settled(b, room, id).await?;
    let path = actors._dir.path().join("a/root");
    let channel = a
        .call(move |o| o.create_scoped_room(&path, [182; 16], "Updates".into(), Kind::Channel))
        .await?;
    add_scoped_member(actors, channel, c, 1, 1).await?;
    let id = a
        .call(move |owner| {
            let view = owner.group_view()?;
            let card = view["groups"]
                .as_array()
                .context("Rooms")?
                .iter()
                .find(|card| card["id"] == hex(&channel))
                .context("Channel")?;
            let audience = serde_json::from_value(card["channel_audience"].clone())?;
            owner.publish_channel_text(channel, audience, [184; 16], [185; 32], "Channel".into())
        })
        .await?;
    on_commit(b, 75, async || {
        b.call(move |o| {
            Ok(o.repository
                .group_event(channel, id)?
                .is_some_and(|r| !r.waiting))
        })
        .await
    })
    .await?;
    println!("PAIR_ROOMS channel received event={}", hex(&id));
    settled(a, channel, id).await?;
    quiet(actors).await?;
    for (i, h) in actors.handles.iter().enumerate() {
        ensure!(
            h.call(binding).await? == original[i],
            "Unexpected reconnection"
        );
        ensure!(
            h.resources.room_timeouts.load(std::sync::atomic::Ordering::Relaxed) == 0,
            "Room phase timed out"
        );
    }
    println!("PAIR_EVENTS same_binding=true direct=2 group=1 channel=1 file_bytes=5");
    Ok(())
}

async fn tiny_file(actors: &Accounts, a: &Handle2, b: &Handle2, c: u8) -> Result<()> {
    let file = actors._dir.path().join("tiny.bin");
    std::fs::write(&file, b"event")?;
    let object = a.call(move |o| o.import_file(c, file)).await?;
    on_commit(a, 30, async || {
        a.call(move |o| Ok(o.file_outcome(object) == Some("ready")))
            .await
    })
    .await
    .context("File import")?;
    a.call(move |o| {
        let revision = o.file_view(c)?["records"]
            .as_array()
            .context("Files")?
            .iter()
            .find(|row| row["object"] == hex(&object))
            .and_then(|r| r["revision"].as_u64())
            .context("Prepared file")?;
        o.queue_file(c, object, revision, [63; 16])
    })
    .await?;
    on_commit(b, 60, async || {
        b.call(move |o| Ok(o.repository.counts(c)?.sources == 4))
            .await
    })
    .await?;
    on_commit(a, 30, async || {
        a.call(move |o| {
            Ok(o.repository.request_delivery(c, [63; 16])? == Some(2)
                && o.repository.counts(c)?.debt == 0)
        })
        .await
    })
    .await
    .context("Missing file acknowledgement")?;
    let event = a
        .call(move |o| {
            o.repository
                .request_body(c, [63; 16])?
                .and_then(|(row, _)| row.event)
                .context("File event")
        })
        .await?;
    println!("PAIR_FILE event={} delivery=2 debt=0", hex(&event));
    quiet(actors).await?;
    b.call(move |o| o.download_file(c, event, false)).await?;
    on_commit(b, 30, async || {
        b.call(move |o| {
            Ok(o.file_view(c)?["records"]
                .as_array()
                .context("Copies")?
                .iter()
                .any(|r| {
                    r["event"] == hex(&event)
                        && r["state"] == "verified"
                        && r["verification_reported"] == true
                }))
        })
        .await
    })
    .await
    .context("File verification receipt")?;
    quiet(actors).await?;
    Ok(())
}
