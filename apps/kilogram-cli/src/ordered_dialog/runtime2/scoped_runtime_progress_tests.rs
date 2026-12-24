use super::*;

#[cfg(feature = "verification-scoped-fixture")]
#[path = "scoped_direct_latency_tests.rs"]
mod latency;

#[path = "prepared_test_pair.rs"]
pub(super) mod prepared;
#[cfg(feature = "verification-idle-probe")]
#[path = "scoped_idle_resource_tests.rs"]
mod idle_resource;

#[path = "scoped_runtime_idle_tests.rs"]
mod idle;

#[derive(Clone, Debug, Eq, PartialEq)]
struct Original {
    request: [u8; 16],
    event: Id,
    role: u8,
    ordinal: u64,
    sequence: u64,
    ciphertext: Id,
}

fn original_id(series: u8, counter: u16) -> [u8; 16] {
    let mut request = [series; 16];
    request[14..].copy_from_slice(&counter.to_be_bytes());
    request
}

fn body(series: u8, counter: u16) -> String {
    format!("Direct progress {series}/{counter}")
}

async fn active(handle: &Handle2, context: u8) -> Result<()> {
    ready("progress context not ready", async || {
        handle
            .call(move |owner| Ok(owner.snapshot(context)?.head.active))
            .await
    })
    .await
}

// Subscribe before reading the durable fact. A wake is never a successful
// delivery by itself. Retain the old overall limit, including Owner reads.
pub(super) async fn on_commit(
    handle: &Handle2,
    seconds: u64,
    mut check: impl AsyncFnMut() -> Result<bool>,
) -> Result<()> {
    let mut changes = handle.committed.subscribe();
    tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            changes.borrow_and_update();
            if check().await? { return Ok(()); }
            changes.changed().await.context("Owner stopped before commit")?;
        }
    }).await?
}

async fn same_direction(
    sender: &Handle2,
    receiver: &Handle2,
    from: u8,
    to: u8,
    series: u8,
    range: std::ops::Range<u16>,
) -> Result<Vec<Original>> {
    let mut result = Vec::new();
    for lower in range.clone().step_by(4) {
        let upper = (lower + 4).min(range.end);
        sender
            .call(move |o| {
                for counter in lower..upper {
                    o.queue(from, original_id(series, counter), body(series, counter))?;
                }
                Ok(())
            })
            .await?;
        let delivered = on_commit(sender, 30, async || {
            sender
                .call(move |o| {
                    for counter in lower..upper {
                        if o.repository
                            .request_delivery(from, original_id(series, counter))?
                            != Some(2)
                        {
                            return Ok(false);
                        }
                    }
                    Ok(o.repository.counts(from)?.debt == 0)
                })
                .await
        })
        .await;
        if delivered.is_err() {
            let request = original_id(series, lower);
            let sender_state = sender.call(move |o| Ok(serde_json::json!({
                "counts":o.repository.counts(from)?, "frontiers":o.repository.frontiers(from)?.next,
                "request":hex(&request), "event":o.repository.request(from, request)?.and_then(|(q, _)| q.event).map(|id|hex(&id)),
                "delivery":o.repository.request_delivery(from, request)?, "active":o.snapshot(from)?.head.active,
            }))).await?;
            let receiver_state = receiver.call(move |o| Ok(serde_json::json!({
                "counts":o.repository.counts(to)?, "frontiers":o.repository.frontiers(to)?.next,
            }))).await?;
            anyhow::bail!(
                "Direct batch {series}/{lower}..{upper}; sender={sender_state}; receiver={receiver_state}"
            );
        }
        let outgoing = sender
            .call(move |o| {
                let mut rows = Vec::new();
                for counter in lower..upper {
                    let request = original_id(series, counter);
                    let (queued, _) = o
                        .repository
                        .request(from, request)?
                        .context("accepted request")?;
                    let event = queued.event.context("materialized request")?;
                    let row = o
                        .repository
                        .history_point(from, event)?
                        .context("sender row")?;
                    let source = o
                        .repository
                        .source(from, row.role, row.ordinal)?
                        .context("sender authenticated source")?;
                    ensure!(
                        row.request == request
                            && row.text == body(series, counter)
                            && source.id == event
                    );
                    rows.push(Original {
                        request,
                        event,
                        role: row.role,
                        ordinal: row.ordinal,
                        sequence: row.sequence,
                        ciphertext: wire::hash(b"", &source.raw),
                    });
                }
                Ok(rows)
            })
            .await?;
        let expected = outgoing.clone();
        receiver.call(move |o| {
            for (counter, entry) in (lower..upper).zip(expected) {
                let row = o.repository.history_point(to, entry.event)?.context("authenticated receiver row")?;
                let source = o.repository.source(to, entry.role, entry.ordinal)?.context("receiver authenticated source")?;
                let raw = o.repository.receipt(to, entry.role, entry.ordinal)?.context("receiver durable receipt")?;
                ensure!((row.request, row.sequence, row.ordinal, row.text) == (entry.request, entry.sequence, entry.ordinal, body(series, counter)));
                ensure!(source.id == entry.event && wire::hash(b"", &source.raw) == entry.ciphertext);
                let signed = wire::ParsedReceipt2::parse(&raw)?;
                ensure!(signed.fields().event == entry.event);
                println!("DIRECT_PROGRESS_ORIGINAL series={series} ordinal={} sequence={} request={} event={} raw={} receipt={}",
                    entry.ordinal, entry.sequence, hex(&entry.request), hex(&entry.event), hex(&entry.ciphertext), hex(&signed.id()));
            }
            Ok(())
        }).await?;
        result.extend(outgoing);
    }
    ensure!(result.len() == range.len());
    ensure!(
        result
            .windows(2)
            .all(|pair| pair[0].ordinal + 1 == pair[1].ordinal
                && pair[0].sequence + 1 == pair[1].sequence)
    );
    ensure!(
        result
            .iter()
            .map(|row| row.event)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == result.len()
    );
    Ok(result)
}

#[test]
fn sustained_direct_progress_ack_across_observed_boundary() -> Result<()> {
    std::thread::Builder::new().name("sustained-direct-fixture".into()).stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_config(false, true, true).await?;
            let result = async {
                let (a, b, c) = (&actors.handles[0], &actors.handles[1], &actors.handles[2]);
                let (ab, ba, ac, ca) = (slots[0][0], slots[1][0], slots[0][2], slots[2][0]);
                for (owner, lane) in [(a, ab), (b, ba), (a, ac), (c, ca)] { active(owner, lane).await?; }
                let mut originals = same_direction(a, b, ab, ba, 71, 0..120).await?;
                let (tail, other) = tokio::try_join!(
                    same_direction(a, b, ab, ba, 71, 120..160),
                    same_direction(a, c, ac, ca, 72, 0..8),
                )?;
                originals.extend(tail);
                ensure!(originals[0].ordinal < 126 && originals[159].ordinal > 126);
                ensure!(originals.windows(2).all(|pair| pair[0].ordinal + 1 == pair[1].ordinal));
                let reverse = same_direction(b, a, ba, ab, 73, 0..4).await?;
                let last = originals.last().context("last original")?.clone();
                a.call(move |o| {
                    o.recover()?;
                    ensure!(o.repository.request_delivery(ab, last.request)? == Some(2));
                    ensure!(o.repository.counts(ab)?.debt == 0 && o.repository.history_point(ab, last.event)?.is_some());
                    Ok(())
                }).await?;
                let later = same_direction(a, b, ab, ba, 74, 0..1).await?;
                ensure!(later[0].ordinal == originals[159].ordinal + 1);
                println!("DIRECT_PROGRESS_CROSSING same_live_owners={} first={} last={} reverse={} independent={} sender_repository_reopen=true next={} all_durable_ack=true debt=0",
                    originals.len(), originals[0].ordinal, originals[159].ordinal, reverse.len(), other.len(), later[0].ordinal);
                Ok(())
            }.await;
            let cleanup = actors.close().await;
            result.and(cleanup)
        }))?.join().map_err(|_| anyhow::anyhow!("Direct progress fixture panicked"))?
}
