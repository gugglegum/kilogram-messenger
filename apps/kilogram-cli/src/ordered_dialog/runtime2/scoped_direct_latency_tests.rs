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
    // A separate history-depth probe. Keep the original alternating
    // series and its pauses unchanged. Both end on exact ACK checkpoints.
    let depth = std::env::var_os("KILOGRAM_TEST_DIRECT_DEPTH").is_some();
    let mut originals = Vec::new();
    let next = if depth { [41u64, 1] } else { [5, 5] };
    for seq in 0..if depth { 40u8 } else { 8 } {
        if seq > 0 {
            tokio::time::sleep(Duration::from_millis(if depth { 300 } else { 750 })).await;
        }
        let role = if depth { 0 } else { seq % 2 };
        let n = usize::from(links[0].0 != role);
        let sender = &handles[n];
        let request = [120 + seq; 16];
        let body = "one local message";
        eprintln!("DIRECT_BEGIN seq={seq} role={role}");
        db::direct_probe::start();
        db::direct_probe::mark("start");
        let start = Instant::now();
        let (wait, work, q) = sender
            .call(move |o| {
                let entered = Instant::now();
                let before = db::direct_probe::counts();
                db::direct_probe::phase("queue");
                let outcome = o.queue(c, request, body.into())?;
                ensure!(outcome.event.is_some(), "expected immediate materialization");
                db::direct_probe::phase("end");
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
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("observed");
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
        if depth {
            originals.push((event, request, role, receipts.remove(0)));
        }
        eprintln!(
            "DIRECT_EXACT seq={seq} request={} event={} debt=0",
            hex(&request),
            hex(&event)
        );
    }
    for (index, h) in handles.iter().enumerate() {
        on_commit(h, 30, async || {
            h.call(move |o| {
                let head = o.snapshot(c)?.head;
                let peer = usize::from(1 - head.role);
                if head.ack_next != next[peer] {
                    return Ok(false);
                }
                let tips = o.repository.frontiers(c)?;
                ensure!(head.peer_source_next == next[peer] && tips.next == next);
                ensure!(head.peer_source_last == tips.tails[peer]);
                Ok(true)
            }).await
        }).await?;
        ensure!(bound(h, c).await? == links[index]);
    }
    eprintln!("DIRECT_CURSOR durable={},{} retained_bindings=true", next[0], next[1]);
    if depth {
        // Cold point lookups on both sides, long after the active segment changed.
        for (index, h) in handles.iter().enumerate() {
            let expected = originals.clone();
            h.call(move |o| {
                o.recover()?;
                for (offset, (event, request, role, receipt)) in expected.iter().enumerate().rev() {
                    let row = o.repository.history_point(c, *event)?.context("missing archived original")?;
                    ensure!(row.request == *request && row.text == "one local message"
                        && row.role == *role && row.ordinal == offset as u64 + 1);
                    ensure!(o.repository.receipt(c, row.role, row.ordinal)?.as_ref() == Some(receipt));
                }
                eprintln!("DIRECT_ARCHIVE owner={index} reopened=true exact={}", expected.len());
                Ok(())
            }).await?;
        }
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

// The receiver mailbox is held only while the other real Owner produces
// three signed originals. The ordinary network can replay them afterwards.
async fn atomic_and_gap(actors: &Accounts) -> Result<()> {
    let c = db::scoped_context_at(0).context("first lane")?;
    let handles = &actors.handles;
    for h in handles {
        on_commit(h, 60, async || {
            h.call(move |o| Ok(o.snapshot(c)?.head.active)).await
        })
        .await?;
    }
    let links = [bound(&handles[0], c).await?, bound(&handles[1], c).await?];
    ensure!(links[0].0 != links[1].0 && links[0].1 == links[1].1);
    let (held, waiting) = tokio::sync::oneshot::channel();
    let (tx, rx) = std::sync::mpsc::sync_channel::<([Vec<u8>; 3], Vec<Value>)>(1);
    let reader = handles[1].call(move |o| {
        held.send(()).map_err(|_| anyhow::anyhow!("sender stopped"))?;
        let ([first, second, third], heads) = rx.recv_timeout(Duration::from_secs(12))?;
        let event = wire::ParsedEvent2::parse(&first)?;
        let role = event.core().role;
        let n = event.core().n;
        let generation = o.repository.generation();
        let last = o.repository.last_commit()?;
        let credit = serde_json::to_value(o.repository.credits()?)?;
        let receipts = o.repository.counts(c)?.receipts;
        let initial = o.snapshot(c)?.head;
        let native = initial.native_hash;
        let start = o.repository.frontiers(c)?;
        ensure!(n == 1 && initial.peer_source_next == n);
        ensure!(initial.peer_source_last == start.tails[usize::from(role)]);
        o.test_reaction_authority_read_failure = Some((c, "ReceiveText"));
        let failed = o.ingest_live_text(c, first.clone(), &Default::default());
        o.test_reaction_authority_read_failure = None;
        let error = failed.err().context("staged receive unexpectedly committed")?;
        ensure!(matches!(error.downcast_ref::<db::Error>(),
            Some(db::Error::PolicyRejected("AuthorityReadFailure"))), "{error:#}");
        ensure!(o.repository.generation() == generation && o.repository.last_commit()? == last);
        ensure!(serde_json::to_value(o.repository.credits()?)? == credit);
        ensure!(o.snapshot(c)?.head.native_hash == native);
        ensure!(o.repository.pending_status(c)? == (0, false));
        // The point receipt reader requires an existing source. Prove
        // absence against the committed counters and the bounded page.
        ensure!(o.repository.source(c, role, n)?.is_none());
        ensure!(o.repository.counts(c)?.receipts == receipts);
        ensure!(o.repository.receipts(c, n, 1)?.is_empty());
        // The rejected transaction reached the final gate with a valid signature.
        // Neither another signature nor another signed packet can inherit that check.
        for offset in [1, 67] {
            let mut altered = first.clone();
            let at = altered.len().checked_sub(offset).context("short signed frame")?;
            altered[at] ^= 1;
            let parsed = wire::ParsedEvent2::parse(&altered)?;
            ensure!(parsed.id() != event.id());
            ensure!(o.ingest_live_text(c, altered, &Default::default()).is_err());
            ensure!(o.repository.generation() == generation && o.repository.last_commit()? == last);
            ensure!(o.repository.source(c, role, n)?.is_none());
        }
        eprintln!("DIRECT_SIGNATURE changed_signature=refused changed_payload=refused unchanged=true");
        let refused = o.snapshot(c)?.head;
        ensure!((refused.peer_source_next, refused.peer_source_last)
            == (initial.peer_source_next, initial.peer_source_last));
        let (id, reply) = o.ingest_push(c, first.clone(), &Default::default())?;
        let (ack, unsent) = reply.context("missing correlated receipt")?;
        // Strict independent check on the bytes actually committed. A
        // different signer cannot claim to be this source's receiver.
        let (snapshot, current) = o.require(c, true)?;
        let selection = o.selected(&snapshot)?;
        let inputs = policy::CurrentInputs::new(&snapshot);
        ensure!(inputs.matches(&snapshot) && o.known_selection(&snapshot)?.is_some());
        // The same ordinal can be rebound. Even a single changed byte
        // must miss before considering the previously checked credentials.
        let mut changed = snapshot.clone();
        changed.spec.credentials[usize::from(role)].push(0);
        ensure!(!inputs.matches(&changed) && o.known_selection(&changed)?.is_none());
        let mut changed = snapshot.clone();
        changed.head.role ^= 1;
        ensure!(!inputs.matches(&changed) && o.known_selection(&changed)?.is_none());
        let mut changed = snapshot.clone();
        changed.context_ref.as_mut().context("scoped reference")?.relationship[0] ^= 1;
        ensure!(!inputs.matches(&changed) && o.known_selection(&changed)?.is_none());
        let mut changed = snapshot.clone();
        changed.profile.policy_generation ^= 1;
        ensure!(!inputs.matches(&changed));
        let mut changed = snapshot.clone();
        changed.profile.enrollment.authority.push(0);
        ensure!(!inputs.matches(&changed));
        let mut changed = snapshot.clone();
        changed.spec.consent.push(0);
        ensure!(!inputs.matches(&changed) && o.current(&changed, now()?).is_err());
        let mut changed = snapshot.clone();
        changed.selection.proof.push(0);
        ensure!(o.known_selection(&changed)?.is_none() && o.selected(&changed).is_err());
        let mut stale = snapshot.clone();
        stale.profile.wall_high_water = u64::MAX;
        ensure!(inputs.matches(&stale) && o.current(&stale, now()?).is_err());
        ensure!(o.known_selection(&snapshot)?.is_some());
        eprintln!("DIRECT_POLICY same=true credentials_role_binding_consent_proof_clock=refused");
        let author = &current.peers[usize::from(role)];
        let receiver = &current.peers[usize::from(1 - role)];
        let verified = event.clone().verify(&selection, author)?;
        let raw = o.repository.receipt(c, role, n)?.context("durable receipt")?;
        let parsed = wire::ParsedReceipt2::parse(&raw)?;
        parsed.clone().verify(&verified, &selection, receiver)?;
        let signer = o.context_device(c)?;
        let expected = wire::ParsedReceipt2::sign(parsed.fields().clone(), signer)?;
        ensure!(expected.raw() == raw);
        let sign = wire::ParsedReceipt2::sign_for_event;
        ensure!(sign(&verified, &selection, receiver, &DeviceIdentity::generate()?).is_err());
        ensure!(sign(&verified, &selection, author, signer).is_err());
        let mut altered = raw;
        *altered.last_mut().context("missing receipt signature")? ^= 1;
        ensure!(wire::ParsedReceipt2::parse(&altered)?.verify(&verified, &selection, receiver).is_err());
        eprintln!("DIRECT_LOCAL_RECEIPT strict=true exact=true other_key=refused wrong_role=refused altered=refused");
        let check = crate::ordered_dialog::runtime2::runtime::check_push_ack;
        check(&ack, &[id], n + 1)?;
        ensure!(check(&ack, &[[0; 32]], n + 1).is_err());
        ensure!(check(&ack, &[id], n + 2).is_err());
        ensure!(check(&ack, &[id, id], n + 1).is_err());
        let mut malformed = ack.fields(8)?.to_vec();
        let entry = malformed[6].list()?[0].clone();
        malformed[6] = a([entry.clone(), entry]);
        ensure!(check(&a(malformed), &[id], n + 1).is_err());
        let mut missing = ack.fields(8)?.to_vec();
        missing[7] = a([a([u(n), b(id)])]);
        ensure!(check(&a(missing), &[id], n + 1).is_err());
        // Lose the response before the write. A retry must be able to
        // retrieve exactly the same signed bytes through normal repair.
        drop(unsent);
        let (fallback, progress) = o.ack_body(c, None)?;
        ensure!(fallback == ack && progress.is_some() && o.snapshot(c)?.head.ack_next == initial.ack_next);
        eprintln!("DIRECT_REPLY exact=true dropped_before_write=true repair_exact=true wrong_event_ordinal_extra_missing=refused");
        ensure!(id == event.id() && o.repository.generation() == generation + 1);
        ensure!(o.repository.pending_status(c)? == (0, false));
        let (replay, reply) = o.ingest_push(c, first, &Default::default())?;
        ensure!(replay == id && reply.is_none());
        ensure!(o.repository.generation() == generation + 1);
        let head = o.snapshot(c)?.head;
        ensure!((head.peer_source_next, head.peer_source_last) == (n + 1, Some(id)));
        ensure!(!o.accept_head(c, &heads[0])?);
        let mut wrong = heads[0].fields(9)?.to_vec();
        wrong[4] = a([u(n + 1), opt(Some(b([0xee; 32])))]);
        ensure!(o.accept_head(c, &a(wrong)).is_err());
        ensure!(o.repository.generation() == generation + 1);
        let (late, reply) = o.ingest_push(c, third, &Default::default())?;
        ensure!(reply.is_none());
        ensure!(o.repository.pending(c, n + 2)?.is_some() && !o.drain(c)?);
        ensure!(o.repository.history_point(c, late)?.is_none());
        ensure!(o.snapshot(c)?.head.peer_source_next == n + 1);
        let gap = o.repository.generation();
        ensure!(o.accept_head(c, &heads[2])? && o.accept_head(c, &heads[0])?);
        ensure!(o.repository.generation() == gap + 1);
        let middle = o.ingest_live_text(c, second, &Default::default())?;
        ensure!(o.drain(c)? && o.repository.pending_status(c)? == (0, false));
        let fixed = o.repository.generation();
        let head = o.snapshot(c)?.head;
        ensure!((head.peer_source_next, head.peer_source_last) == (n + 3, Some(late)));
        ensure!(!o.accept_head(c, &heads[2])? && o.repository.generation() == fixed);
        eprintln!("DIRECT_CURSOR contiguous_extra=0 conflicting_tip=refused gap_commits=1 stale_repair=true caught_up_extra=0");
        for (offset, expected) in [id, middle, late].into_iter().enumerate() {
            let item = o.repository.history_point(c, expected)?.context("missing after gap")?;
            ensure!(item.request == [180 + offset as u8; 16]);
            let receipt = o.repository.receipt(c, role, n + offset as u64)?.context("missing receipt")?;
            ensure!(wire::ParsedReceipt2::parse(&receipt)?.fields().event == expected);
        }
        let snapshot = o.snapshot(c)?;
        let head = snapshot.head.ack_next;
        let page = o.repository.receipts(c, head, 4)?;
        ensure!(head == 1 && page.len() == 3);
        for (offset, row) in page.iter().enumerate() {
            ensure!(row.ordinal == head + offset as u64);
            let one = o.repository.receipt(c, role, row.ordinal)?.context("missing receipt")?;
            ensure!(one == row.raw && row.id == wire::ParsedReceipt2::parse(&one)?.id());
        }
        let ids = page.iter().map(|row| row.id).collect::<Vec<_>>();
        let mut wrong = ids.clone();
        wrong[1] = ids[2];
        let mut short = ids.clone();
        short.push([0xee; 32]);
        let last = o.repository.last_commit()?;
        for (index, candidate) in [wrong, short, ids].into_iter().enumerate() {
            let mut arrived = false;
            let result = o.repository.commit(fixed, [201 + index as u8; 32],
                db::RuntimeOperation::AckProgress {
                    context: c, fence: snapshot.fence(now()?), first: head, ids: candidate,
                }, &mut || { arrived = true; Err(db::Error::PolicyRejected("checkpoint gate")) });
            match index {
                0 => ensure!(!arrived && matches!(result, Err(db::Error::Conflict))),
                1 => ensure!(!arrived && matches!(result, Err(db::Error::Integrity("missing ACK receipt")))),
                _ => ensure!(arrived && matches!(result, Err(db::Error::PolicyRejected("checkpoint gate")))),
            }
            ensure!(o.repository.generation() == fixed && o.repository.last_commit()? == last);
            ensure!(o.snapshot(c)?.head.ack_next == head);
        }
        eprintln!("DIRECT_ACK_PAGE exact=3 wrong_middle=refused missing_tail=refused final_gate=refused unchanged=true");
        eprintln!("DIRECT_ATOMIC gate_refused=true unchanged=true retry_generations=1 replay_generations=0 gap_order=1,3,2 receipts=3");
        Ok(())
    });
    let writer = async {
        waiting.await?;
        handles[0]
            .call(move |o| {
                let role = o.snapshot(c)?.head.role;
                let n = o.repository.frontiers(c)?.next[usize::from(role)];
                let mut heads = Vec::new();
                let mut rows = [Vec::new(), Vec::new(), Vec::new()];
                for (offset, raw) in rows.iter_mut().enumerate() {
                    let request = [180 + offset as u8; 16];
                    let text = format!("atomic {offset}");
                    let before = o.repository.generation();
                    if offset == 0 {
                        let head = o.snapshot(c)?.head;
                        let last = o.repository.last_commit()?;
                        let credit = serde_json::to_value(o.repository.credits()?)?;
                        o.test_reaction_authority_read_failure = Some((c, "SendText"));
                        let failure = o.queue(c, request, text.clone());
                        o.test_reaction_authority_read_failure = None;
                        let error = failure.err().context("staged send committed")?;
                        ensure!(matches!(error.downcast_ref::<db::Error>(),
                            Some(db::Error::PolicyRejected("AuthorityReadFailure"))), "{error:#}");
                        ensure!(o.repository.generation() == before && o.repository.last_commit()? == last);
                        ensure!(o.repository.request(c, request)?.is_none());
                        ensure!(o.repository.counts(c)?.queued == 0 && o.repository.counts(c)?.debt == 0);
                        ensure!(o.snapshot(c)?.head.native_hash == head.native_hash);
                        ensure!(serde_json::to_value(o.repository.credits()?)? == credit);
                    }
                    let queued = o.queue(c, request, text.clone())?;
                    ensure!(queued.event.is_some() == (offset == 0));
                    ensure!(o.repository.generation() == before + 1);
                    let generation = o.repository.generation();
                    ensure!(o.repository.request(c, request)? == Some((queued.clone(), text.clone())));
                    ensure!(o.queue(c, request, text)? == queued);
                    ensure!(o.queue(c, request, "conflicting body".into()).is_err());
                    ensure!(o.repository.generation() == generation);
                    if offset > 0 {
                        ensure!(o.materialize(c)?);
                    } else {
                        ensure!(o.repository.counts(c)?.queued == 0 && o.repository.counts(c)?.debt == 1);
                        ensure!(o.repository.source(c, role, n)?.context("inline source")?.id
                            == queued.event.context("inline outcome")?);
                    }
                    heads.push(o.head_body(c)?);
                    *raw = o
                        .repository
                        .source(c, role, n + offset as u64)?
                        .context("missing source")?
                        .raw;
                }
                // Independently verify the committed bytes without the sender memo.
                let (snapshot, current) = o.require(c, true)?;
                let selection = o.selected(&snapshot)?;
                let author = &current.peers[usize::from(role)];
                let memo = o.repository.event_signatures();
                for raw in &rows {
                    let event = wire::ParsedEvent2::parse(raw)?;
                    event.clone().verify(&selection, author)?;
                    event.clone().verify_using(&selection, author, Some(memo))?;
                    let mut bad = raw.clone();
                    *bad.last_mut().context("event signature")? ^= 1;
                    ensure!(wire::ParsedEvent2::parse(&bad)?
                        .verify_using(&selection, author, Some(memo)).is_err());
                    let other = DeviceIdentity::generate()?;
                    let alien = memo.sign_local(event.core().clone(), &event.packet(), &other)?;
                    ensure!(alien.verify_using(&selection, author, Some(memo)).is_err());
                    let mut altered = event.core().clone();
                    altered.request[0] ^= 1;
                    let altered = wire::sign_event(altered, &event.packet(), o.context_device(c)?)?;
                    let mut splice = altered.raw().to_vec();
                    let end = splice.len() - 64;
                    splice[end..].copy_from_slice(&raw[raw.len() - 64..]);
                    ensure!(wire::ParsedEvent2::parse(&splice)?
                        .verify_using(&selection, author, Some(memo)).is_err());
                }
                eprintln!("DIRECT_LOCAL_SIGNATURE strict=3 changed_body_key_signature=refused");
                eprintln!("DIRECT_INLINE gate_refused=true unchanged=true retry_generations=1 replay_generations=0 backlog_deferred=2");
                tx.send((rows, heads))
                    .map_err(|_| anyhow::anyhow!("receiver stopped"))?;
                Ok(())
            })
            .await
    };
    tokio::try_join!(reader, writer)?;
    // Cross live traffic in both directions. The original three receipts
    // must also retire from the real sender's debt, without reconnecting.
    let send = async |index: usize| -> Result<()> {
        handles[index]
            .call(move |o| {
                o.queue(c, [190 + index as u8; 16], "crossing".into())?;
                Ok(())
            })
            .await
    };
    tokio::try_join!(send(0), send(1))?;
    for (index, h) in handles.iter().enumerate() {
        let request = [190 + index as u8; 16];
        on_commit(h, 30, async || {
            h.call(move |o| {
                Ok(o.repository.request_delivery(c, request)? == Some(2)
                    && o.repository.counts(c)?.debt == 0)
            })
            .await
        })
        .await?;
        let id = h
            .call(move |o| {
                o.repository
                    .request(c, request)?
                    .context("missing crossing request")?
                    .0
                    .event
                    .context("missing crossing original")
            })
            .await?;
        handles[1 - index]
            .call(move |o| {
                let row = o
                    .repository
                    .history_point(c, id)?
                    .context("missing crossing readback")?;
                ensure!(row.request == request && row.text == "crossing");
                Ok(())
            })
            .await?;
        ensure!(bound(h, c).await? == links[index]);
    }
    eprintln!("DIRECT_CROSS exact=2 debt=0 original_binding=true");
    // The single reverse receipt was advertised, but the cursor has not
    // checkpointed. Simulate losing only that hint and verify exact replay.
    let again = handles[0].call(move |o| {
        let baseline = o.snapshot(c)?.head.ack_next;
        let slot = context_index(c);
        o.advertised[slot] = None;
        let (_, retry) = o.ack_body(c, None)?;
        ensure!(baseline == 1 && retry.is_some());
        let lane = 1 - o.snapshot(c)?.head.role;
        o.repository.receipt(c, lane, baseline)?
            .context("missing durable replay receipt")
    }).await?;
    handles[1].call(move |o| {
        let generation = o.repository.generation();
        o.acknowledge(c, again, &Default::default())?;
        ensure!(o.repository.generation() == generation);
        Ok(())
    }).await?;
    eprintln!("DIRECT_REPLAY same_receipt=true additional_generations=0");
    // No other Owner job can run between the Queue, rejected fold, reopen
    // and Materialize, or provide a clean close that folds the pack for us.
    handles[0].call(move |o| {
        let request = [197; 16];
        let body = "one local message";
        let snapshot = o.snapshot(c)?;
        let reject = |o: &mut Owner2, s: &db::RuntimeSnapshot| -> Result<()> {
            let generation = o.repository.generation();
            let last = o.repository.last_commit()?;
            let packed = o.repository.verification_queue_pack_bytes();
            let mut arrived = false;
            let result = o.repository.commit(generation, [213; 32],
                db::RuntimeOperation::Queue {
                    context: c, fence: s.fence(now()?), request: [198;16], text: "rollback".to_owned()
                }, &mut || { arrived = true; Err(db::Error::PolicyRejected("queue gate")) });
            ensure!(arrived && matches!(result, Err(db::Error::PolicyRejected("queue gate"))));
            ensure!(generation == o.repository.generation() && last == o.repository.last_commit()?);
            ensure!(o.repository.request(c,[198;16])?.is_none());
            ensure!(o.repository.verification_queue_pack_bytes() == packed);
            Ok(())
        };
        reject(o, &snapshot)?;
        // A busy scheduling window must not prevent a durable local enqueue.
        let held = o.window.reserve(c, 1)?;
        let queued = o.queue(c, request, body.into())?;
        drop(held);
        ensure!(queued.event.is_none());
        let generation = o.repository.generation();
        let size = o.repository.verification_queue_pack_bytes();
        ensure!((1..=8192).contains(&size));
        let snapshot = o.snapshot(c)?;
        reject(o, &snapshot)?;
        let received = o.repository.frontiers(c)?;
        let peer = usize::from(1 - snapshot.head.role);
        ensure!(received.next[peer] > 1);
        o.recover()?;
        let durable = o.snapshot(c)?.head;
        ensure!((durable.peer_source_next, durable.peer_source_last)
            == (received.next[peer], received.tails[peer]));
        ensure!(o.repository.verification_queue_pack_bytes() == size);
        ensure!(o.queue(c, request, body.into())? == queued);
        ensure!(o.queue(c, request, "other".into()).is_err());
        ensure!(o.repository.generation() == generation);
        ensure!(o.repository.counts(c)?.queued == 1);
        ensure!(o.materialize(c)?);
        ensure!(o.repository.verification_queue_pack_bytes() == 0);
        let saved = o.repository.request(c, request)?.context("packed original")?;
        ensure!(saved.0.event.is_some() && saved.1 == body);
        o.recover()?;
        ensure!(o.repository.request(c, request)? == Some(saved));
        ensure!(o.repository.counts(c)?.queued == 0);
        eprintln!("DIRECT_PACK bytes={size} refused=2 reopens=2 folded=true");
        Ok(())
    }).await
}

#[test]
fn direct_atomic_refusal_gap_and_crossed_delivery() -> Result<()> {
    use kilogram_protocol::attachments_v1::{FeatureClaims, FeatureKind, FileFeatureProof1};
    let devices = [DeviceIdentity::generate()?, DeviceIdentity::generate()?];
    let signers = devices.each_ref().map(|d| d.device_id());
    let claims = FeatureClaims {
        context: [1; 32], dialog: [2; 32], epoch: [3; 32], mode: [4; 32],
        consent: [5; 32], certificates: [[6; 32], [7; 32]],
        not_before: 1, expires: 101, negotiation_binding: [8; 32],
    };
    for kind in [FeatureKind::Direct, FeatureKind::Group, FeatureKind::Channel,
        FeatureKind::Revision, FeatureKind::Reply, FeatureKind::Reaction] {
        let mut offer = FileFeatureProof1::offer_kind(claims, kind);
        offer.sign(0, &devices[0])?;
        let original = offer.encode()?;
        ensure!(offer.countersign(1, &devices[1], [signers[1]; 2]).is_err());
        ensure!(offer.encode()? == original);
        ensure!(offer.clone().countersign(1, &devices[0], signers).is_err());
        let sent = offer.clone();
        ensure!(sent.check_response_to(&sent).is_err());
        let hash = offer.countersign(1, &devices[1], signers)?;
        let bytes = offer.encode()?;
        let mut reply = FileFeatureProof1::decode_kind(&bytes, kind)?;
        reply.check_response_to(&sent)?;
        ensure!(reply.verify(signers)? == hash);
        ensure!(reply.countersign(0, &devices[0], signers)? == hash);
        ensure!(reply.encode()? == bytes);
        ensure!(reply.countersign(0, &devices[1], signers).is_err());
        let mut reverse = FileFeatureProof1::offer_kind(claims, kind);
        reverse.sign(1, &devices[1])?;
        reply.check_response_to(&reverse)?;
        ensure!(reply.countersign(1, &devices[1], signers)? == hash);
        let mut changed = reply.clone();
        changed.sign(0, &devices[1])?;
        let bad = changed.encode()?;
        ensure!(changed.check_response_to(&sent).is_err());
        ensure!(changed.countersign(0, &devices[0], signers).is_err());
        ensure!(changed.encode()? == bad);
        let mut other = FileFeatureProof1::offer_kind(
            FeatureClaims { negotiation_binding: [9; 32], ..claims }, kind,
        );
        other.sign(0, &devices[0])?;
        ensure!(reply.check_response_to(&other).is_err());
    }
    eprintln!("DIRECT_FEATURE_RESPONSE exact_offer=true missing_changed_wrong_link=refused repair=false");
    eprintln!("DIRECT_FEATURES kinds=6 roles=2 wrong_signers=refused exact=true");
    use kilogram_protocol::attachments_v1::{DirectFeatureOffer, FileFrameHeader as Header};
    let controls = FeatureClaims { consent: [19; 32], ..claims };
    let relay = |proofs| -> Result<_> {
        let wire = Header::DirectFeatures(proofs).encode()?;
        let Header::DirectFeatures(set) = Header::decode(&wire)? else {
            anyhow::bail!("unexpected feature set header")
        };
        Ok(set)
    };
    for local in 0..2 {
        let peer = 1 - local;
        let sent = DirectFeatureOffer::sign(controls, claims, local, &devices[local])?;
        let request = relay(sent.encode()?)?;
        let respond = |raw: &[Vec<u8>; 4]| DirectFeatureOffer::finish(
            raw, None, controls, claims, peer, &devices[peer], signers,
        );
        let (reply, id) = respond(&request)?;
        let reply = relay(reply)?;
        let accept = |raw: &[Vec<u8>; 4]| DirectFeatureOffer::finish(
            raw, Some(&sent), controls, claims, local, &devices[local], signers,
        );
        ensure!(accept(&reply)? == (reply.clone(), id));
        ensure!(accept(&request).is_err() && respond(&reply).is_err());
        let mut mixed = request.clone();
        mixed.swap(0, 3);
        ensure!(respond(&mixed).is_err());
        let wrong = FeatureClaims { negotiation_binding: [91; 32], ..claims };
        ensure!(DirectFeatureOffer::finish(
            &reply, Some(&sent), controls, wrong, local, &devices[local], signers,
        ).is_err());
        for (index, kind) in [FeatureKind::Revision, FeatureKind::Reply,
            FeatureKind::Reaction, FeatureKind::Direct].into_iter().enumerate()
        {
            let proof = FileFeatureProof1::decode_kind(&reply[index], kind)?;
            let strict = proof.verify(signers)?;
            ensure!(kind != FeatureKind::Direct || strict == id);
            let mut bad = reply.clone();
            *bad[index].last_mut().context("missing signature")? ^= 1;
            ensure!(accept(&bad).is_err());
            bad[index].clear();
            ensure!(relay(bad).is_err());
        }
    }
    eprintln!("DIRECT_SET roles=2 strict=8 incomplete_mixed_stale_corrupt=refused");
    let extend = Owner2::extend_direct_change;
    let first = extend(None, 6, 7);
    assert_eq!(extend(first, 7, 8), Some((6, 8)));
    assert_eq!(extend(first, 8, 9), Some((8, 9)));
    assert_eq!(extend(first, 7, 9), None);
    assert_eq!(extend(first, 7, 7), None);
    assert_eq!(extend(None, u64::MAX, 0), None);
    run_pair(true)
}

#[test]
fn direct_delivery_cold_and_live() -> Result<()> {
    run_pair(false)
}

fn run_pair(faults: bool) -> Result<()> {
    std::thread::Builder::new()
        .name("live-direct".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let mut actors = prepared::Pair::new()?.live().await?;
                    let result = if faults {
                        atomic_and_gap(&actors).await
                    } else {
                        series(&actors).await
                    };
                    let closed = actors.close().await;
                    result.and(closed)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Direct fixture panicked"))?
}
