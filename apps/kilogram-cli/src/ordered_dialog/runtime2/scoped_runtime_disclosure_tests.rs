use super::*;
use crate::ordered_dialog::runtime2::{admission::Link2, scoped_disclosure::Frame};
use db::DisclosureDirection;
use kilogram_protocol::groups_v1::{self as group, Payload};

const REQUEST: [u8; 16] = [229; 16];

#[test]
fn scoped_disclosure_retries_exact_receipt_before_and_after_receiver_reopen() -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-disclosure-retry".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts(false).await?;
                    let result = exercise(&mut actors, &slots).await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped disclosure fixture panicked"))?
}

async fn wait_for_disclosure_lane(actors: &Accounts, node: usize, lane: u8) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (active, details) = actors.handles[node]
            .call(move |owner| {
                let snapshot = owner.snapshot(lane)?;
                let active = snapshot.head.active;
                let ready_count = snapshot.head.ready.iter().flatten().count();
                let has_ref = snapshot.context_ref.is_some();
                let details =
                    format!("node={node} c={lane} active={active} ready={ready_count} ref={has_ref}");
                let resolved = snapshot
                    .context_ref
                    .map(|reference| {
                        owner.repository.resolve_context(reference).map(|context| context.ordinal())
                    })
                    .transpose()
                    .with_context(|| format!("{details} round_trip=error"))?;
                let details = format!("{details} round_trip={resolved:?}");
                if active {
                    ensure!(
                        resolved == Some(lane),
                        "Disclosure context round-trip failed: {details}"
                    );
                    owner
                        .require(lane, false)
                        .with_context(|| format!("Disclosure currentness: {details}"))?;
                }
                Ok((active, details))
            })
            .await
            .with_context(|| format!("Disclosure readiness node={node} c={lane}"))?;
        if active {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "Disclosure lane not active: {details}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn exercise(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let a = slots[0][0];
    let b = slots[1][0];
    let other = slots[0][2];
    let c = slots[2][0];
    for (node, lane) in [(0, a), (0, other), (1, b), (2, c)] {
        wait_for_disclosure_lane(actors, node, lane).await?;
    }
    let subject = send_private_disclosure(actors, [a, other]).await?;
    ready("Recipient did not retain the exact disclosure offer", async || {
        actors.handles[1].call(move |owner| {
            let context = owner.snapshot(b)?.context_ref.context("Disclosure recipient")?;
            Ok(owner.disclosure_view(context)?["received"]["id"] == hex(&subject))
        }).await
    }).await?;
    actors.handles[2].call(move |owner| {
        let context = owner.snapshot(c)?.context_ref.context("Unrelated disclosure scope")?;
        assert!(owner.repository.scoped_disclosure(context, DisclosureDirection::Received)?.is_none());
        assert!(owner.confirm_disclosure(c, subject).is_err());
        Ok(())
    }).await?;

    // Hold the real auxiliary turn before confirming. Look up outgoing work
    // on its live carrier but stop at selection, before any stream write.
    // The Direct turn remains available throughout.
    let held_turn = tokio::time::timeout(
        Duration::from_secs(10), actors.handles[1].group_turn.clone().acquire_owned(),
    ).await??;
    let receipt = actors.handles[1].call(move |owner| {
        let context = owner.snapshot(b)?.context_ref.context("Disclosure recipient")?;
        let before = owner.repository.generation();
        assert!(owner.confirm_disclosure(b, [0; 32]).is_err());
        assert_eq!(owner.repository.generation(), before);
        owner.confirm_disclosure(b, subject).context("Disclosure confirm")?;
        let committed = owner.repository.generation();
        assert!(committed > before);
        owner.confirm_disclosure(b, subject).context("Disclosure confirm repeat")?;
        assert_eq!(owner.repository.generation(), committed);

        assert!(owner.repository.group_records()?.is_empty(), "Fixture must have no rooms");
        let record = owner.repository.scoped_disclosure(context, DisclosureDirection::Received)?
            .context("Durable disclosure confirmation")?;
        assert_eq!(record.offer.reference()?, subject);
        assert_eq!(record.offer.intent().request, REQUEST);
        let signed = record.receipt.context("Durable signed receipt")?;
        let lease = owner.leases[context_index(b)].as_ref().context("Admitted disclosure carrier")?;
        let link = Link2 { c: b, binding: lease.binding, generation: lease.generation,
            valid: lease.valid.clone(), deadline: lease.deadline };
        let mut selected = 0;
        for _ in 0..8 {
            let Some(packet) = owner.group_outgoing(&link)? else { continue; };
            let Payload::ScopedDisclosure { control } = packet.data.payload else {
                anyhow::bail!("Unexpected packet in empty-room fixture");
            };
            let Frame::Receipt { offer, confirmation } = group::decode(&control, wire::SCOPED_LINK_CAP)? else {
                anyhow::bail!("Expected a disclosure receipt");
            };
            assert_eq!(offer, subject);
            assert_eq!(confirmation, signed);
            selected += 1;
        }
        let digest = wire::hash(b"disclosure verify fixture", &group::encode(&signed, wire::SCOPED_LINK_CAP)?);
        println!("SCOPED_DISCLOSURE_WITHHELD subject={} request={} receipt={} selected={selected} turns=8 rooms=0",
            hex(&subject), hex(&REQUEST), hex(&digest));
        ensure!(selected >= 2, "Signed receipt did not get another bounded selection without rooms");
        Ok(signed)
    }).await?;
    let negative = receipt.clone();
    actors.handles[0].call(move |owner| {
        let context = owner.snapshot(a)?.context_ref.context("Disclosure sender")?;
        let before = owner.repository.generation();
        assert!(owner.ingest_disclosure(a, Frame::Receipt {
            offer: [0; 32], confirmation: negative.clone(),
        }).is_err());
        assert!(owner.ingest_disclosure(other, Frame::Receipt { offer: subject, confirmation: negative }).is_err());
        assert_eq!(owner.repository.generation(), before);
        let record = owner.repository.scoped_disclosure(context, DisclosureDirection::Sent)?
            .context("Exact original on sender before reply")?;
        assert_eq!(record.offer.reference()?, subject);
        assert!(record.receipt.is_none());
        Ok(())
    }).await?;
    tokio::try_join!(
        ordinary(&actors.handles[0], &actors.handles[1], a, b, [241; 16]),
        ordinary(&actors.handles[1], &actors.handles[0], b, a, [242; 16]),
        ordinary(&actors.handles[0], &actors.handles[2], other, c, [243; 16]),
    )?;

    advance::reopen_receiver(actors, [a, slots[0][1]], [b, slots[1][1]]).await?;
    drop(held_turn);
    let reopened = receipt.clone();
    actors.handles[1].call(move |owner| {
        let context = owner.snapshot(b)?.context_ref.context("Reopened recipient")?;
        let record = owner.repository.scoped_disclosure(context, DisclosureDirection::Received)?
            .context("Reopened durable disclosure")?;
        assert_eq!(record.offer.reference()?, subject);
        assert_eq!(record.offer.intent().request, REQUEST);
        assert_eq!(record.receipt, Some(reopened));
        Ok(())
    }).await?;
    ready("Exact signed acknowledgement did not reach the sender after receiver reopen", async || {
        let expected = receipt.clone();
        actors.handles[0].call(move |owner| {
            let context = owner.snapshot(a)?.context_ref.context("Disclosure sender")?;
            let record = owner.repository.scoped_disclosure(context, DisclosureDirection::Sent)?
                .context("Current disclosure to confirm")?;
            assert_eq!(record.offer.reference()?, subject);
            Ok(record.receipt.as_ref() == Some(&expected))
        }).await
    }).await?;
    actors.handles[0].call(move |owner| {
        owner.recover()?;
        let context = owner.snapshot(a)?.context_ref.context("Reopened sender")?;
        let saved = owner.repository.scoped_disclosure(context, DisclosureDirection::Sent)?
            .context("Reopened sender confirmation")?;
        assert_eq!(saved.offer.reference()?, subject);
        assert_eq!(saved.offer.intent().request, REQUEST);
        assert_eq!(saved.receipt.as_ref(), Some(&receipt));
        let before = owner.repository.generation();
        let digest = wire::hash(b"disclosure verify fixture", &group::encode(&receipt, wire::SCOPED_LINK_CAP)?);
        owner.ingest_disclosure(a, Frame::Receipt { offer: subject, confirmation: receipt })?;
        assert_eq!(owner.repository.generation(), before);
        assert_eq!(owner.disclosure_view(context)?["sent"]["confirmed"], true);
        println!("SCOPED_DISCLOSURE_COMMITTED subject={} request={} receipt={} receiver_owner_reopen=true sender_repository_reopen=true exact_repeat_no_write=true",
            hex(&subject), hex(&REQUEST), hex(&digest));
        Ok(())
    }).await?;
    ordinary(&actors.handles[1], &actors.handles[0], b, a, [244; 16]).await?;
    Ok(())
}

async fn ordinary(author: &Handle2, reader: &Handle2, from: u8, to: u8, request: [u8; 16]) -> Result<()> {
    let text = format!("Ordinary disclosure continuation {:02x}", request[0]);
    let expected = text.clone();
    author.call(move |owner| owner.queue(from, request, text)).await?;
    ready("Ordinary disclosure continuation not acknowledged", async || {
        author.call(move |owner| Ok(owner.repository.request_delivery(from, request)? == Some(2))).await
    }).await?;
    let event = author.call(move |owner| {
        assert_eq!(owner.repository.counts(from)?.debt, 0);
        owner.repository.request(from, request)?.context("Exact ordinary request")?.0.event
            .context("Exact ordinary event")
    }).await?;
    reader.call(move |owner| {
        let row = owner.repository.history_point(to, event)?.context("Ordinary recipient original")?;
        assert_eq!((row.request, row.text), (request, expected));
        Ok(())
    }).await?;
    println!("SCOPED_DISCLOSURE_DIRECT request={} event={} acknowledged=true", hex(&request), hex(&event));
    Ok(())
}
