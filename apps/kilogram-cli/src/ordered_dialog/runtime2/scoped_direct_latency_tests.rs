use super::*;
use std::time::Instant;

async fn bound(h: &Handle2, c: u8) -> Result<(u8, Id)> {
    h.call(move |o| {
        let role = o.snapshot(c)?.head.role;
        let lease = o.leases[context_index(c)]
            .as_ref()
            .context("missing live lease")?;
        Ok((role, lease.binding))
    })
    .await
}

async fn series(actors: &Accounts) -> Result<()> {
    let c = db::scoped_context_at(0).context("first lane")?;
    let _diagnostics = timing::Report;
    let handles = &actors.handles;
    for h in handles {
        on_commit(h, 60, async || {
            h.call(move |o| Ok(o.snapshot(c)?.head.active)).await
        })
        .await?;
    }
    let links = [bound(&handles[0], c).await?, bound(&handles[1], c).await?];
    ensure!(links[0].0 != links[1].0 && links[0].1 == links[1].1);
    for seq in 0..8u8 {
        if seq > 0 {
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
        let role = seq % 2;
        let n = usize::from(links[0].0 != role);
        let sender = &handles[n];
        let request = [120 + seq; 16];
        let body = "one local message";
        eprintln!("DIRECT_BEGIN seq={seq} role={role}");
        db::direct_probe::start();
        let start = Instant::now();
        let (wait, work, q) = sender
            .call(move |o| {
                let entered = Instant::now();
                let before = db::direct_probe::counts();
                o.queue(c, request, body.into())?;
                let work = entered.elapsed().as_micros();
                let after = db::direct_probe::counts();
                Ok((
                    entered.duration_since(start).as_micros(),
                    work,
                    (after[0] - before[0], after[2] - before[2]),
                ))
            })
            .await?;
        let queued = start.elapsed().as_micros();
        let delivered = on_commit(sender, 30, async || {
            sender
                .call(move |o| {
                    let counts = o.repository.counts(c)?;
                    Ok(counts.queued == 0
                        && counts.debt == 0
                        && o.repository.request_delivery(c, request)? == Some(2))
                })
                .await
        })
        .await;
        let ack = start.elapsed().as_micros();
        let ([nodes, distinct_nodes, values, distinct_values, snapshots], readable) =
            db::direct_probe::finish();
        delivered?;
        let visible = readable
            .context("missing readable commit")?
            .duration_since(start)
            .as_micros();
        eprintln!(
            "DIRECT_SAMPLE seq={seq} role={role} wait_us={wait} work_us={work} queue_us={queued} readable_us={visible} ack_us={ack} qnodes={} qvalues={} nodes={nodes} distinct_nodes={distinct_nodes} values={values} distinct_values={distinct_values} snapshots={snapshots}",
            q.0, q.1
        );
        let event = sender
            .call(move |o| {
                o.repository
                    .request(c, request)?
                    .context("missing request")?
                    .0
                    .event
                    .context("missing event")
            })
            .await?;
        let mut receipts = Vec::new();
        for (index, h) in handles.iter().enumerate() {
            ensure!(bound(h, c).await? == links[index]);
            receipts.push(
                h.call(move |o| {
                    let row = o
                        .repository
                        .history_point(c, event)?
                        .context("missing original")?;
                    ensure!(row.request == request && row.text == body && row.role == role);
                    let receipt = o
                        .repository
                        .receipt(c, row.role, row.ordinal)?
                        .context("missing receipt")?;
                    ensure!(wire::ParsedReceipt2::parse(&receipt)?.fields().event == event);
                    Ok(receipt)
                })
                .await?,
            );
        }
        ensure!(receipts[0] == receipts[1]);
        eprintln!(
            "DIRECT_EXACT seq={seq} request={} event={} debt=0",
            hex(&request),
            hex(&event)
        );
    }
    // Outside all timed intervals. A reusable static proof is not a
    // grant for another directory entry, changed control, or expired consent.
    for h in handles {
        h.call(move |o| {
            let mut s = o.snapshot(c)?;
            ensure!(o.known_selection(&s)?.is_some());
            ensure!(o.current(&s, u64::MAX).is_err());
            let reference = s.context_ref.take().context("scoped directory pin")?;
            ensure!(o.known_selection(&s)?.is_none());
            s.context_ref = Some(reference);
            s.spec.certs[0][0] ^= 1;
            ensure!(o.known_selection(&s)?.is_none());
            s.spec.certs[0][0] ^= 1;
            s.selection.grant[0] ^= 1;
            ensure!(o.known_selection(&s)?.is_none());
            ensure!(o.restore_controls(c, &s).is_err());
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[test]
fn direct_delivery_cold_and_live() -> Result<()> {
    std::thread::Builder::new()
        .name("live-direct".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let mut actors = prepared::Pair::new()?.live().await?;
                    let result = series(&actors).await;
                    let closed = actors.close().await;
                    result.and(closed)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Direct fixture panicked"))?
}
