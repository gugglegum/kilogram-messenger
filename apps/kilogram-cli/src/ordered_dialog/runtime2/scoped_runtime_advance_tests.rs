//! Controlled public approval exchange followed by actual Owner persistence,
//! fresh provider admission, signed history and normal LAN-loopback delivery.
use super::*;
use crate::ordered_dialog::runtime2::owner_scoped::advance::{AdvanceApproval, PreparedAdvanceOffer, protect_successor_provider, successor_hello, successor_transcript};
use kilogram_identity::{ScopedAdvanceClaim, ScopedAdvanceFrontier, ScopedAuthorityAdvance, VerifiedScopedGrant};

#[path = "scoped_runtime_recovery_commit_tests.rs"]
pub(super) mod recovery_commit;

const REQUEST: [u8; 16] = [197; 16];
const ORIGINAL: [u8; 16] = [198; 16];
const SUCCESSOR: [u8; 16] = [199; 16];

struct Before {
    snapshots: [db::RuntimeSnapshot; 2],
    account: Id,
    claim: Id,
    frontier: [[ScopedAdvanceFrontier; 2]; 2],
    root: AccountRootState,
    certificate: DeviceCertificate,
    endpoint: Id,
}

async fn capture(actors: &Accounts, node: usize, context: [u8; 2]) -> Result<Before> {
    let (account, claim, snapshots, frontier, certificate) = actors.handles[node].call(move |owner| {
        let snapshots = [owner.snapshot(context[0])?, owner.snapshot(context[1])?];
        let mut frontier = [[ScopedAdvanceFrontier { ordinal: 0, sequence: 0, event: [0; 32] }; 2]; 2];
        for (index, c) in context.into_iter().enumerate() {
            let f = owner.repository.frontiers(c)?;
            for role in [0_u8, 1] {
                let ordinal = f.next[usize::from(role)].checked_sub(1).context("Missing initial lane")?;
                let source = owner.repository.source(c, role, ordinal)?.context("Missing frontier source")?;
                let event = wire::ParsedEvent2::parse(&source.raw)?;
                frontier[index][usize::from(role)] = ScopedAdvanceFrontier { ordinal, sequence: event.core().sequence, event: event.id() };
            }
        }
        let account = owner.repository.account_profile()?;
        Ok((account.account, account.claim, snapshots, frontier, DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?))
    }).await?;
    let root = AccountRootState::load(actors._dir.path().join(if node == 0 { "a/root" } else { "b/root" }))?;
    Ok(Before { snapshots, account, claim, frontier, root, certificate, endpoint: *actors.endpoints[node].id().as_bytes() })
}

fn grant(raw: &[u8]) -> Result<VerifiedScopedGrant> {
    Ok(wire::ParsedCredentialBundle::parse(raw)?.verify_root()?.scoped_grant()
        .context("Expected scoped identity")?.clone())
}

fn selected_controls(
    old: [&Before; 2], spec: &[db::RuntimeContextSpec; 2], index: usize, local: [&db::ScopedPairKeys; 2], wall: u64,
) -> Result<[db::ScopedAdvanceLane; 2]> {
    let context = old[0].snapshots[index].head.context;
    let devices = local.map(db::ScopedPairKeys::signing);
    // Controlled approval transcript on strongly pinned endpoints. The
    // actual successor link still goes through production TLS admission.
    let binding = wire::hash(b"kg:scoped-advance:controlled-transcript\0", &context);
    let hello = |role: usize| successor_hello(context, &spec[role], old.map(|before| before.endpoint),
        shared_admin::random::<32>()?, binding, REQUEST, &devices[role]);
    let hellos = [hello(0)?, hello(1)?];
    let transcript = wire::initial_transcript2(binding, hellos[0].raw(), hellos[1].raw())?;
    let proof = |role: usize| wire::ParsedFrame2::sign(
        wire::FrameBody2::proof(transcript, context, spec[role].certs)?, binding, REQUEST, &devices[role]);
    let proofs = [proof(0)?, proof(1)?];
    let (transcript, initial_pair) = successor_transcript(context, &spec[0], binding, hellos.each_ref(), proofs.each_ref())?;
    let (a, offer) = handshake::prepare_native_offer(context, spec[0].certs, transcript, &devices[0])?;
    let (b, grant) = handshake::prepare_native_grant(context, offer.id(), transcript, &devices[1])?;
    let build = |role: usize, native| protect_successor_provider(
        &old[role].snapshots[index], spec[role].clone(), initial_pair.clone(), offer.raw().to_vec(), grant.raw().to_vec(), native, local[role], wall);
    Ok([build(0, &a)?, build(1, &b)?])
}

fn prepare(a: &Before, b: &Before, exchange: [PreparedAdvanceOffer; 2], approvals: [AdvanceApproval; 2], wall: u64) -> Result<[db::ScopedAdvanceStage; 2]> {
    let roles = if a.snapshots[0].head.role == 0 { [a, b] } else { [b, a] };
    let former = &roles[0].snapshots[0].spec.credentials;
    let before = [grant(&former[0])?, grant(&former[1])?];
    assert_eq!(roles[0].frontier, roles[1].frontier);
    let scope = before[0].floor().scope;
    let wire = roles[0].snapshots.each_ref().map(|s| s.head.context);
    let owner = roles[0];
    let [a_offer, b_offer] = exchange.each_ref().map(|offer| wire::ScopedPairOffer::decode(&offer.offer));
    let offers = [a_offer?, b_offer?];
    let (intent, pair) = wire::ScopedPairIntent::capture(offers.each_ref(), wall)?;
    let local_keys = |role: usize| -> Result<_> {
        let node = roles[role];
        Ok(LocalScopedDevice::open_offer_keys(node.account, node.claim, &offers[role], &exchange[role].sealed)?.keys())
    };
    let key_zero = local_keys(0)?;
    let key_one = local_keys(1)?;
    let nonce = key_zero.authority_nonce()?;
    let after = [offers[0].verify(wall)?, offers[1].verify(wall)?];
    let local = [&key_zero, &key_one];
    let specs = AdvanceApproval::assemble(approvals.each_ref(), &intent, &pair)?;
    let expires = intent.expires;
    let not_before = wire::ParsedConsent2::parse(&specs[0].consent)?.interval().0;
    let mut permissions = [[0; 32]; 2];
    let mut epochs = [[0; 32]; 2];
    let mut lanes = [Vec::new(), Vec::new()];
    for (index, mut spec) in specs.into_iter().enumerate() {
        permissions[index] = wire::ParsedConsent2::parse(&spec.consent)?.reference();
        let author = spec.clone();
        spec.role = 1;
        let [a, b] = selected_controls(roles, &[author, spec], index, local, wall)?;
        epochs[index] = handshake::selection_for_spec(&a.spec, &a.selection, None)?.e();
        lanes[0].push(a);
        lanes[1].push(b);
    }
    let previous_epochs = [owner.snapshots[0].head.epoch.context("First previous epoch")?,
        owner.snapshots[1].head.epoch.context("Second previous epoch")?];
    let claim = ScopedAdvanceClaim { scope, wire, role: 0,
        previous_grants: before.each_ref().map(|g| g.floor().digest), next_grants: after.each_ref().map(|g| g.floor().digest),
        previous_epochs, next_epochs: epochs, frontier: owner.frontier, permissions, request: REQUEST, not_before, expires };
    let root = owner.root.authorize_scoped_advance(&owner.certificate, &nonce, &claim, before.each_ref(), after.each_ref(), wall)?;
    let peer = ScopedAuthorityAdvance::approve_as_peer(&claim, &root, before.each_ref(), after.each_ref(), &local[1].signing(), wall)?;
    let device = ScopedAuthorityAdvance::prove_successor(&claim, before.each_ref(), after.each_ref(), &key_zero.signing(), wall)?;
    let authorization = ScopedAuthorityAdvance::assemble(claim, root, peer, device, before.each_ref(), after.each_ref(), wall)?;
    let make = |role: usize, lanes: Vec<_>| -> Result<_> {
        Ok(db::ScopedAdvanceStage { target: roles[role].snapshots[0].context_ref.context("Scoped target")?,
            authorization: authorization.clone(), lanes: lanes.try_into().map_err(|_| anyhow::anyhow!("two lanes"))?,
            local_keys: local[role].clone(), wall })
    };
    let [a_lanes, b_lanes] = lanes;
    let ordered = [make(0, a_lanes)?, make(1, b_lanes)?];
    Ok(if a.snapshots[0].head.role == 0 { ordered } else { let [a, b] = ordered; [b, a] })
}

async fn approve_exchange(actors: &Accounts, a: &Before, b: &Before) -> Result<([PreparedAdvanceOffer; 2], [AdvanceApproval; 2])> {
    let [left, right] = if a.snapshots[0].head.role == 0 { [0, 1] } else { [1, 0] };
    let states = [a, b];
    let target_for = |node: usize| states[node].snapshots[0].context_ref.context("Scoped target");
    let root_for = |node| actors._dir.path().join(if node == 0 { "a/root" } else { "b/root" });
    let root = root_for(left);
    let target = target_for(left)?;
    let offered = actors.handles[left].call(move |o| o.prepare_advance_offer(&root, target, REQUEST, None, false)).await?;
    let left_offer = wire::ScopedPairOffer::decode(&offered.offer)?;
    let answer = {
        let root = root_for(right);
        let target = target_for(right)?;
        let offer = left_offer.clone();
        actors.handles[right].call(move |o| o.prepare_advance_offer(&root, target, REQUEST, Some(offer), false)).await?
    };
    let right_offer = wire::ScopedPairOffer::decode(&answer.offer)?;
    let (intent, _) = wire::ScopedPairIntent::capture([&left_offer, &right_offer], now()?)?;
    let displayed = intent.digest()?;
    let exchange = [offered, answer];
    let mut approvals = Vec::new();
    for (index, node) in [left, right].into_iter().enumerate() {
        let root = root_for(node);
        let target = target_for(node)?;
        let own = exchange[index].clone();
        let counterpart = if index == 0 { right_offer.clone() } else { left_offer.clone() };
        approvals.push(actors.handles[node].call(move |o| {
            let before = o.repository.generation();
            assert!(o.approve_advance_offer(&root, target, &own, &counterpart, [0; 32]).is_err());
            assert_eq!(o.repository.generation(), before);
            o.approve_advance_offer(&root, target, &own, &counterpart, displayed)
        }).await?);
    }
    Ok((exchange, approvals.try_into().map_err(|_| anyhow::anyhow!("two approvals"))?))
}

#[test]
fn scoped_advance_preserves_both_history_and_native_sequence_domains() -> Result<()> {
    std::thread::Builder::new().name("scoped-authority-advance".into()).stack_size(8 * 1024 * 1024).spawn(|| {
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_with(false, false).await?;
            let result = exercise(&mut actors, [slots[0][0], slots[0][1]], [slots[1][0], slots[1][1]]).await;
            let cleanup = actors.close().await;
            result.and(cleanup)
        })
    })?.join().map_err(|_| anyhow::anyhow!("Scoped device advance fixture panicked"))?
}

async fn exercise(actors: &mut Accounts, a: [u8; 2], b: [u8; 2]) -> Result<()> {
    for (node, lanes) in [a, b].into_iter().enumerate() {
        for c in lanes {
            actors.wait(node, c, 2).await?;
            ready("Prior session did not become Ready", async || actors.handles[node].call(move |o| {
                Ok(o.snapshot(c)?.head.active)
            }).await).await?;
        }
    }
    let original = a[0];
    actors.handles[0].call(move |o| o.queue(original, ORIGINAL, "Prior device original".into())).await?;
    ready("Prior original not acknowledged", async || actors.handles[0].call(move |o| {
        Ok(o.repository.request_delivery(original, ORIGINAL)? == Some(2))
    }).await).await?;
    let a_before = capture(actors, 0, a).await?;
    let b_before = capture(actors, 1, b).await?;
    let (offers, approvals) = approve_exchange(actors, &a_before, &b_before).await?;
    let stages = prepare(&a_before, &b_before, offers, approvals, now()?)?;
    let epochs = stages[0].authorization.claim().next_epochs;
    let mut readiness = Vec::new();
    for (node, stage) in stages.into_iter().enumerate() {
        let lanes = if node == 0 { a } else { b };
        readiness.push(actors.handles[node].call(move |o| {
            let target = stage.target;
            o.stage_scoped_advance(stage.clone())?;
            o.stage_scoped_advance(stage)?;
            o.recover()?;
            let before = o.repository.generation();
            for c in lanes {
                assert!(o.repository.snapshot(c)?.scoped_advance_pending);
                let error = o.queue(c, [181; 16], "Must preserve the signed frontier".into()).unwrap_err();
                assert!(format!("{error:#}").contains("scoped successor frontier staged"));
                assert!(o.repository.request(c, [181; 16])?.is_none());
            }
            if node == 0 {
                o.queue(lanes[0], ORIGINAL, "Prior device original".into())?;
                assert_eq!(o.repository.request_delivery(lanes[0], ORIGINAL)?, Some(2));
            }
            assert_eq!(o.repository.generation(), before);
            Ok((target, o.scope_advance_ready(target, REQUEST)?.ready))
        }).await?);
    }
    let mut locators = Vec::new();
    for node in 0..2 {
        let lanes = if node == 0 { a } else { b };
        let addr = actors.endpoints[node].addr();
        let (target, local) = readiness[node].clone();
        let peer = readiness[1 - node].1.clone();
        locators.push(actors.handles[node].call(move |o| {
            let before = o.repository.generation();
            assert!(o.scope_advance_finish(target, REQUEST, local).is_err());
            assert_eq!(o.repository.generation(), before);
            o.scope_advance_finish(target, REQUEST, peer.clone())?;
            o.scope_advance_finish(target, REQUEST, peer)?;
            o.recover()?;
            assert_eq!(o.repository.scoped_advance_outcome(target)?, Some(REQUEST));
            lanes.into_iter().map(|c| o.rotate_locator(c, [122 + node as u8; 32], &addr)).collect::<Result<Vec<_>>>()
        }).await?);
    }
    for (node, lanes) in [a, b].into_iter().enumerate() {
        for (index, c) in lanes.into_iter().enumerate() {
            let remote = locators[1 - node][index].clone();
            actors.handles[node].call(move |o| o.import_locator(c, remote)).await?;
        }
    }
    for (node, lanes) in [a, b].into_iter().enumerate() {
        for (index, c) in lanes.into_iter().enumerate() {
            ready("Successor session never became Ready", async || actors.handles[node].call(move |o| {
                let s = o.snapshot(c)?;
                Ok(s.head.active && s.head.epoch == Some(epochs[index]))
            }).await).await?;
        }
    }
    #[cfg(feature = "verification-scoped-fixture")]
    let hold = crate::ordered_dialog::runtime2::hooks::scoped_receipts::Hold::new(epochs[0]);
    actors.handles[0].call(move |o| {
        let (original_result, original_text) = o.repository.request(a[0], ORIGINAL)?.context("Prior request lost")?;
        assert_eq!(original_text, "Prior device original");
        assert_eq!(o.repository.request_delivery(a[0], ORIGINAL)?, Some(2));
        assert!(original_result.event.is_some());
        o.queue(a[0], SUCCESSOR, "Successor device original".into())
    }).await?;
    actors.wait(0, a[0], 6).await?;
    let (rows, sequence) = actors.handles[0].call(move |o| {
        let c = a[0];
        let role = o.snapshot(c)?.head.role;
        let page = o.repository.history(c, None, 12)?;
        let first = page.items.iter().find(|row| row.text == "Prior device original").context("prior history")?;
        let second = page.items.iter().find(|row| row.text == "Successor device original").context("successor history")?;
        assert_eq!(second.sequence, first.sequence + 2); // one signed successor Genesis in between
        assert_eq!(o.repository.scoped_author_evidence(c, role, first.sequence)?.context("prior author")?.event, first.id);
        assert_eq!(o.repository.scoped_author_evidence(c, role, second.sequence)?.context("next author")?.event, second.id);
        Ok(([first.id, second.id], second.sequence))
    }).await?;
    println!("SCOPED_ADVANCE_LOCAL exact_old_original=true atomic_two_lanes=true signed_continuation=true reopen=true");
    actors.wait(1, b[0], 6).await?;
    let c = b[0];
    let proof = receiver_receipt(&actors.handles[1], c, rows, sequence).await?;
    #[cfg(feature = "verification-scoped-fixture")]
    {
        ready("Exact receipt never reached the before-write barrier", async || Ok(hold.contains(proof))).await?;
        let before = sender_debt(&actors.handles[0], a[0], rows[1]).await?;
        assert_eq!(before, Some(1));
        println!("SCOPED_ADVANCE_ACK_WITHHELD receipt={} debt=1", hex(&proof));
        reopen_receiver(actors, a, b).await?;
        assert_eq!(receiver_receipt(&actors.handles[1], c, rows, sequence).await?, proof);
        assert_eq!(sender_debt(&actors.handles[0], a[0], rows[1]).await?, Some(1));
        drop(hold);
        println!("SCOPED_ADVANCE_ACK_RELEASED receipt={} receiver_reopened=true", hex(&proof));
        // Establish the new authenticated carrier before measuring receipt
        // recovery. The bounded wait below is for durable ACK after admission.
        after_admission(&actors.handles[1], c).await?;
        println!("SCOPED_ADVANCE_RECEIVER_READMITTED c={c}");
    }
    let acknowledged = ready("Successor original not acknowledged after becoming readable", async || actors.handles[0].call(move |o| {
        Ok(o.repository.counts(a[0])?.debt == 0 && o.repository.request_delivery(a[0], SUCCESSOR)? == Some(2))
    }).await).await;
    if acknowledged.is_err() {
        let body = actors.handles[1].call(move |o| {
            let snapshot = o.snapshot(c)?;
            let rows = o.repository.receipts(c, snapshot.head.ack_next, 16)?;
            eprintln!("SCOPED_ADVANCE_RECEIVER c={c} ack_next={} receipt_ids={:?}", snapshot.head.ack_next, rows.iter().map(|r| hex(&r.id)).collect::<Vec<_>>());
            o.ack_body(c, None).map(|(body, _)| body)
        }).await;
        let diagnostic = actors.handles[0].call(move |o| {
            let counts = o.repository.counts(a[0])?;
            let state = o.repository.request_delivery(a[0], SUCCESSOR)?;
            let sources = o.repository.debt_page(a[0], 1, 16)?;
            eprintln!("SCOPED_ADVANCE_SENDER state={state:?} debt={} events={:?}", counts.debt, sources.iter().map(|r| hex(&r.id)).collect::<Vec<_>>());
            Ok(o.ack_items(a[0], &body?).map(|(items, _)| items.len()))
        }).await;
        eprintln!("SCOPED_ADVANCE_ACK_READBACK {diagnostic:?}");
    }
    acknowledged?;
    actors.handles[0].call(move |o| {
        let before = o.snapshot(a[0])?.profile.next_author_sequence;
        let (original, body) = o.repository.request(a[0], SUCCESSOR)?.context("exact successor request")?;
        assert_eq!(original.event, Some(rows[1]));
        assert_eq!(body, "Successor device original");
        assert_eq!(o.repository.request_delivery(a[0], SUCCESSOR)?, Some(2));
        assert_eq!(o.repository.counts(a[0])?.debt, 0);
        let role = o.snapshot(a[0])?.head.role;
        let raw = o.repository.receipt(a[0], role, 1)?.context("successor durable sender receipt")?;
        let receipt = wire::ParsedReceipt2::parse(&raw)?;
        assert_eq!(receipt.id(), proof);
        let page = o.repository.history(a[0], None, 12)?;
        assert_eq!(page.items.iter().filter(|row| row.request == SUCCESSOR).count(), 1);
        println!("SCOPED_ADVANCE_ACK_COMMITTED request={} event={} sequence={sequence} receipt={} debt=0 counter={before}",
            hex(&SUCCESSOR), hex(&rows[1]), hex(&proof));
        Ok(())
    }).await?;
    #[cfg(feature = "verification-scoped-fixture")]
    {
        // An auxiliary turn may finish before writing its lane byte. Verify
        // ordinary messaging remains on the very same admitted connection.
        let role = actors.handles[0].call(move |o| Ok(o.snapshot(a[0])?.head.role)).await?;
        let (dialer, reader, slot, peer_slot) = if role == 0 { (0, 1, a[0], b[0]) } else { (1, 0, b[0], a[0]) };
        abandoned_lane(&actors.handles[dialer], &actors.handles[reader], slot, peer_slot).await?;
    }
    for (index, (send, receive)) in [(a[0], b[0]), (a[1], b[1])].into_iter().enumerate() {
        ordinary_send(&actors.handles[0], &actors.handles[1], send, receive, [201 + 2 * index as u8; 16]).await?;
        ordinary_send(&actors.handles[1], &actors.handles[0], receive, send, [202 + 2 * index as u8; 16]).await?;
    }
    actors.handles[0].call(move |o| {
        o.recover()?;
        let before = o.snapshot(a[0])?.profile.next_author_sequence;
        let original = o.queue(a[0], SUCCESSOR, "Successor device original".into())?;
        assert_eq!(original.event, Some(rows[1]));
        assert_eq!(o.snapshot(a[0])?.profile.next_author_sequence, before);
        assert_eq!(o.repository.request_delivery(a[0], SUCCESSOR)?, Some(2));
        assert_eq!(o.repository.counts(a[0])?.debt, 0);
        let page = o.repository.history(a[0], None, 12)?;
        assert_eq!(page.items.iter().filter(|row| row.request == SUCCESSOR).count(), 1);
        println!("SCOPED_ADVANCE_SENDER_REOPEN request={} event={} counter={before} debt=0", hex(&SUCCESSOR), hex(&rows[1]));
        Ok(())
    }).await?;
    println!("SCOPED_ADVANCE exact_old_original=true atomic_two_lanes=true signed_continuation=true reopen=true");
    Ok(())
}

async fn receiver_receipt(handle: &Handle2, c: u8, rows: [Id; 2], sequence: u64) -> Result<Id> {
    handle.call(move |o| {
        assert!(o.repository.history_point(c, rows[0])?.is_some());
        let row = o.repository.history_point(c, rows[1])?.context("successor canonical receiver event")?;
        assert_eq!((row.request, row.sequence), (SUCCESSOR, sequence));
        let role = o.snapshot(c)?.head.role;
        let raw = o.repository.receipt(c, 1 - role, 1)?.context("successor durable receiver receipt")?;
        let receipt = wire::ParsedReceipt2::parse(&raw)?;
        assert_eq!(receipt.fields().event, rows[1]);
        let page = o.repository.history(c, None, 12)?;
        assert_eq!(page.items.iter().filter(|entry| entry.request == SUCCESSOR).count(), 1);
        println!("SCOPED_ADVANCE_RECEIPT c={c} event={} receipt={}", hex(&rows[1]), hex(&receipt.id()));
        Ok(receipt.id())
    }).await
}

#[cfg(feature = "verification-scoped-fixture")]
async fn sender_debt(handle: &Handle2, c: u8, event: Id) -> Result<Option<u8>> {
    handle.call(move |o| {
        let debt = o.repository.debt_page(c, 1, 16)?;
        assert_eq!(debt.iter().map(|source| source.id).collect::<Vec<_>>(), [event]);
        assert_eq!(o.repository.counts(c)?.debt, 1);
        Ok(o.repository.request_delivery(c, SUCCESSOR)?)
    }).await
}

#[cfg(feature = "verification-scoped-fixture")]
pub(super) async fn reopen_receiver(actors: &mut Accounts, peer_lanes: [u8; 2], lanes: [u8; 2]) -> Result<()> {
    reopen_receiver_with_applications(actors, peer_lanes, lanes, false, false).await
}

#[cfg(feature = "verification-scoped-fixture")]
pub(super) async fn reopen_receiver_with_applications(
    actors: &mut Accounts,
    peer_lanes: [u8; 2],
    lanes: [u8; 2],
    replies: bool,
    reactions: bool,
) -> Result<()> {
    let node = 1;
    let (expected, route) = actors.handles[node].call(|o| {
        let owner = o.repository.account_profile()?;
        Ok((db::ExpectedOwner { account: owner.account, claim: owner.claim }, o.route.clone()))
    }).await?;
    let former_endpoint = actors.endpoints[node].id();
    actors.handles[node].stop.store(true, Ordering::Release);
    actors.stops[node].send_replace(true);
    actors.endpoints[node].close().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(task) = actors.tasks[node].join_next().await { task?; }
        Ok::<_, anyhow::Error>(())
    }).await??;
    actors.threads.remove(node).join().map_err(|_| anyhow::anyhow!("old receiver owner panic"))?;
    let resources = actors.resources[node].snapshot();
    assert_eq!((resources["connections"].as_u64(), resources["handshakes"].as_u64()), (Some(0), Some(0)));
    let base = actors._dir.path().join("b");
    let repository = db::RuntimeRepository::open(StateDirectoryLock::acquire(base.join("data"))?, expected, db::Config::default())?;
    let endpoint = transport::bind_account_revisions(&route, false, false, true, true).await?;
    transport::enable_scoped_identity(&endpoint, false, false, true, true, replies, reactions);
    assert_ne!(endpoint.id(), former_endpoint);
    let mut owner = Owner2::new(repository, route, lanes.to_vec())?;
    owner.start_files(&base)?;
    owner.account_network_requested = true;
    owner.diagnostics = Arc::new(diagnostics::Counters::contacts(true));
    let address = endpoint.addr();
    let locators = lanes.into_iter().map(|c| owner.rotate_locator(c, [126; 32], &address)).collect::<Result<Vec<_>>>()?;
    for (peer, locator) in peer_lanes.into_iter().zip(locators) {
        actors.handles[0].call(move |o| o.import_locator(peer, locator)).await?;
    }
    actors.resources[node] = owner.resources.clone();
    let (handle, thread) = owner_thread(owner)?;
    let (stop, stopping) = tokio::sync::watch::channel(false);
    // The restarted owner advertises a fresh endpoint as on desktop startup.
    // Import its real signed locators in the manual loopback fixture.
    actors.endpoints[node] = endpoint;
    start_transport(&mut actors.tasks[node], &handle, &actors.endpoints[node], None, &lanes, None, stopping);
    actors.handles[node] = handle;
    actors.threads.insert(node, thread);
    actors.stops[node] = stop;
    println!("SCOPED_ADVANCE_RECEIVER_REOPEN old_resources=0 same_owner=true fresh_endpoint=true");
    Ok(())
}

async fn ordinary_send(author: &Handle2, reader: &Handle2, c: u8, target: u8, request: [u8; 16]) -> Result<()> {
    let text = format!("Ordinary original after advance {:02x}", request[0]);
    let expected = text.clone();
    let sequence = author.call(move |o| {
        let before = o.snapshot(c)?.profile.next_author_sequence;
        o.queue(c, request, text)?;
        Ok(before)
    }).await?;
    ready("Ordinary message after device advance not acknowledged", async || author.call(move |o| {
        Ok(o.repository.counts(c)?.debt == 0 && o.repository.request_delivery(c, request)? == Some(2))
    }).await).await?;
    let event = author.call(move |o| {
        let event = o.repository.request(c, request)?.context("ordinary request readback")?.0.event.context("ordinary event")?;
        let row = o.repository.history_point(c, event)?.context("ordinary sender event")?;
        assert_eq!(row.sequence, sequence);
        assert_eq!(o.repository.counts(c)?.debt, 0);
        Ok(event)
    }).await?;
    reader.call(move |o| {
        let row = o.repository.history_point(target, event)?.context("ordinary receiver event")?;
        assert_eq!((row.request, row.sequence, row.text), (request, sequence, expected));
        Ok(())
    }).await?;
    println!("SCOPED_ADVANCE_ORDINARY c={c} request={} event={} sequence={sequence} debt=0", hex(&request), hex(&event));
    Ok(())
}

#[cfg(feature = "verification-scoped-fixture")]
async fn after_admission(handle: &Handle2, c: u8) -> Result<()> {
    ready("Authenticated carrier after reopening owner", async || handle.call(move |o| {
        Ok(o.leases[context_index(c)].as_ref().is_some_and(|lease| lease.valid.load(Ordering::Acquire)))
    }).await).await
}

#[cfg(feature = "verification-scoped-fixture")]
async fn abandoned_lane(author: &Handle2, reader: &Handle2, c: u8, target: u8) -> Result<()> {
    after_admission(author, c).await?;
    let (connection, generation) = author.call(move |o| {
        let lease = o.leases[context_index(c)].as_ref().context("live fixture lease")?;
        Ok((lease.connection.clone(), lease.generation))
    }).await?;
    let (mut send, mut response) = connection.open_bi().await?;
    send.finish()?;
    let mut lane = [0];
    let end = tokio::time::timeout(Duration::from_secs(5), response.read_exact(&mut lane)).await?;
    assert!(matches!(end, Err(iroh::endpoint::ReadExactError::FinishedEarly(0))), "empty auxiliary response: {end:?}");
    ordinary_send(author, reader, c, target, [207; 16]).await?;
    author.call(move |o| {
        let current = o.leases[context_index(c)].as_ref().context("retained fixture lease")?;
        assert_eq!(current.generation, generation);
        assert!(connection.close_reason().is_none());
        println!("SCOPED_ADVANCE_EMPTY_LANE c={c} lease={generation} same_connection=true");
        Ok(())
    }).await
}
