use super::*;
use db::reading::{Change, Mark, Point, Summary, Target};

pub(super) fn initialize(repository: &mut db::RuntimeRepository, marker: u8) -> Result<()> {
    let before = repository.reading_layout()?;
    let token = [marker; 32];
    let upgrade = db::groups::GroupsUpgrade { source_generation: before.generation, source_digest: before.digest, token };
    let operation = db::AccountOperation::InitializeReading(upgrade.clone());
    ensure!(repository.account_commit(before.generation, token, operation.clone(),
        &mut || Err(db::Error::PolicyRejected("reading test refusal"))).is_err(), "Reading initialization gate");
    ensure!(repository.reading_layout()? == before, "Refused initialization changed Vault");
    let report = repository.account_commit(before.generation, token, operation.clone(), &mut || Ok(()))?;
    ensure!(report.encoded_plan_bytes != 0 && repository.reading_layout()?.upgrade == Some(upgrade));
    let retry = repository.account_commit(before.generation, token, operation, &mut || Ok(()))?;
    ensure!(retry.duplicate && retry.generation == report.generation);
    println!("READING_LAYOUT changed_nodes={} plan_bytes={} buffer_bound={} exact_retry=true", report.changed_nodes,
        report.encoded_plan_bytes, report.app_buffer_bound_bytes);
    Ok(())
}

fn summary(repo: &db::RuntimeRepository, target: Target) -> Result<Summary> {
    repo.reading_summaries(&[target], Some(target))?.pop().flatten().context("Reading summary")
}

pub(super) async fn assert_room_marks(actors: &Accounts, room: Id, event: Id, sender: usize, receivers: &[usize]) -> Result<()> {
    let active = actors.handles[sender].call(|owner| Ok(owner.repository.reading_layout()?.upgrade.is_some())).await?;
    if !active { return Ok(()); }
    let target = Target::Room(room);
    let own = actors.handles[sender].call(move |owner| summary(&owner.repository, target)).await?;
    ensure!(own.exact_count == 0 && own.cut == 0);
    for &receiver in receivers {
        let current = actors.handles[receiver].call(move |owner| summary(&owner.repository, target)).await?;
        ensure!(current.exact == vec![(1, event)] && current.first.is_some_and(|point| point.event() == event));
    }
    println!("READING_ROOM id={} original={} sender_count=0 receivers={receivers:?}", hex(&room), hex(&event));
    Ok(())
}

#[test]
fn reading_vault_exact_originals_overflow_and_captured_cut() -> Result<()> {
    std::thread::Builder::new().name("kilogram-reading-fixture".into()).stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_config(true, true, true).await?;
            let result = async {
                exercise_scoped_rooms(&actors, &slots).await?;
                direct(&actors, &slots).await
            }.await;
            let cleanup = actors.close().await;
            if cleanup.is_ok() { println!("READING_CLEAN actors=3"); }
            result.and(cleanup)
        }))?.join().map_err(|_| anyhow::anyhow!("Reading fixture panicked"))?
}

fn target(owner: &mut Owner2, slot: u8) -> Result<Target> {
    let context = owner.repository.snapshot(slot)?.head.context;
    let pair = owner.repository.scoped_pairs()?.into_iter().find(|pair| pair.address.wire.contains(&context))
        .context("Scoped reading pair")?;
    Ok(Target::Direct(db::contacts::ContextRef { relationship: pair.address.card, context }))
}

async fn send_range(actors: &Accounts, sender: u8, receiver: u8, lo: u8, hi: u8) -> Result<()> {
    for start in (lo..=hi).step_by(4) {
        let end = hi.min(start + 3);
        actors.handles[0].call(move |owner| {
            for n in start..=end {
                owner.queue(sender, [n; 16], format!("Reading original {n}"))?;
            }
            Ok(())
        }).await?;
        actors.wait(1, receiver, 2 + u64::from(end)).await?;
        ready("Exact reading sender ACK", async || {
            actors.handles[0].call(move |owner| Ok(owner.repository.request_delivery(sender, [end; 16])? == Some(2))).await
        }).await?;
    }
    Ok(())
}

async fn direct(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let source = slots[0][0];
    let destination = slots[1][0];
    let other = slots[1][1];
    let target_sender = actors.handles[0].call(move |owner| target(owner, source)).await?;
    let (main, alternate) = actors.handles[1].call(move |owner| Ok((target(owner, destination)?, target(owner, other)?))).await?;
    send_range(actors, source, destination, 1, 63).await?;
    actors.handles[1].call(move |owner| {
        ensure!(summary(&owner.repository, main)?.exact_count == 63);
        Ok(())
    }).await?;
    send_range(actors, source, destination, 64, 64).await?;
    actors.handles[1].call(move |owner| {
        let current = summary(&owner.repository, main)?;
        ensure!(current.exact_count == 64 && current.cut == 64 && !current.overflow);
        Ok(())
    }).await?;
    send_range(actors, source, destination, 65, 65).await?;
    actors.handles[0].call(move |owner| {
        ensure!(summary(&owner.repository, target_sender)?.cut == 0);
        Ok(())
    }).await?;
    let capture = actors.handles[1].call(move |owner| {
        let repo = &mut owner.repository;
        let initial = summary(repo, main)?;
        let overflow = initial.overflow_last.context("Overflow point")?;
        let first = initial.first.context("First exact point")?;
        ensure!(initial.exact_count == 64 && initial.cut == 65 && initial.overflow);
        ensure!(summary(repo, alternate)?.cut == 0);
        ensure!(repo.reading_point(alternate, initial.binding, first).is_err());
        let cursor = repo.reading_point(main, initial.binding, first)?.context("Single-original cursor")?;
        let page = repo.history(destination, Some(&cursor), 4)?;
        ensure!(page.finished && page.items.len() == 1 && page.items[0].id == first.event());
        let continuation = repo.history_position(destination, Some(&page.cursor))?;
        ensure!(continuation.next != continuation.frontiers);
        let mark = Mark { target: main, binding: initial.binding, change: Change::Visible(initial.exact) };
        let generation = repo.generation();
        ensure!(repo.account_commit(generation, [214; 32], db::AccountOperation::Reading(mark.clone()),
            &mut || Err(db::Error::PolicyRejected("reading mark refusal"))).is_err());
        ensure!(summary(repo, main)?.exact_count == 64);
        let report = repo.account_commit(generation, [214; 32], db::AccountOperation::Reading(mark), &mut || Ok(()))?;
        owner.recover()?;
        let remaining = summary(&owner.repository, main)?;
        ensure!(remaining.exact_count == 0 && remaining.overflow_last == Some(overflow) && remaining.cut == 65);
        println!("READING_OVERFLOW count=0 unknown=true position={} report_bytes={} vault_reopen=true", hex(&overflow.event()), report.encoded_plan_bytes);
        Ok(remaining)
    }).await?;
    send_range(actors, source, destination, 66, 66).await?;
    actors.handles[1].call(move |owner| {
        let repo = &mut owner.repository;
        let late = summary(repo, main)?;
        ensure!(late.cut == 66 && late.overflow_last != capture.overflow_last);
        let change = db::AccountOperation::Reading(Mark { target: main, binding: capture.binding, change: Change::Through(capture.cut) });
        let generation = repo.generation();
        repo.account_commit(generation, [215; 32], change.clone(), &mut || Ok(()))?;
        ensure!(repo.account_commit(generation, [215; 32], change, &mut || Ok(()))?.duplicate);
        owner.recover()?;
        let remaining = summary(&owner.repository, main)?;
        ensure!(remaining.exact_count == 0 && remaining.overflow_last == late.overflow_last && remaining.cut == 66);
        let point = remaining.overflow_last.context("Preserved arrival")?;
        ensure!(matches!(point, Point::Direct(_)));
        println!("READING_CAPTURED_CUT cut=65 remaining=66 event={} exact_replay=true", hex(&point.event()));
        Ok(())
    }).await
}

#[test]
fn local_search_direct_captures_frontier_and_only_confirmed_projection() -> Result<()> {
    std::thread::Builder::new().name("kilogram-search-fixture".into()).stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts_config(true, true, true).await?;
            let result = direct_search(&actors, slots[0][0], slots[1][0]).await;
            let cleanup = actors.close().await;
            if cleanup.is_ok() { println!("LOCAL_SEARCH_CLEAN actors=3"); }
            result.and(cleanup)
        }))?.join().map_err(|_| anyhow::anyhow!("Search fixture panicked"))?
}

async fn direct_search(actors: &Accounts, source: u8, destination: u8) -> Result<()> {
    use crate::ordered_dialog::runtime2::search::{SearchPage, SearchProgress};
    use kilogram_protocol::revisions_v1 as revisions;
    for (node, lane) in [(0, source), (1, destination)] {
        ready("Scoped search Direct handshakes", async || {
            actors.handles[node].call(move |owner| {
                let snapshot = owner.snapshot(lane)?;
                if !snapshot.head.active { return Ok(false); }
                let reference = snapshot.context_ref.context("Scoped search ContextRef")?;
                ensure!(owner.repository.resolve_context(reference)?.ordinal() == lane);
                owner.require(lane, false)?;
                Ok(true)
            }).await
        }).await.with_context(|| format!("wait for search lane node={node} c={lane}"))?;
    }
    send_range(actors, source, destination, 1, 68).await.context("Seed Direct original range")?;
    let receiver = &actors.handles[1];
    let initial = receiver.call(move |owner| {
        let address = target(owner, destination)?;
        let page: SearchPage = serde_json::from_value(owner.search_begin(address, "READING ORIGINAL 1")?)?;
        ensure!(page.total >= 68 && page.scanned == 0);
        Ok(page)
    }).await?;
    send_range(actors, source, destination, 69, 69).await?;
    let (page, event) = receiver.call(move |owner| {
        let address = target(owner, destination)?;
        let before = summary(&owner.repository, address)?;
        let mut page = initial;
        while page.progress == SearchProgress::Scanning {
            let next_step = page.step + 1;
            let next = owner.search_step(&page.token, next_step, false)?;
            ensure!(next == owner.search_step(&page.token, next_step, false)?);
            let after: SearchPage = serde_json::from_value(next)?;
            ensure!(after.total == page.total && (1..=4).contains(&(after.scanned - page.scanned)));
            page = after;
        }
        ensure!(page.progress == SearchProgress::Complete && page.scanned == page.total
            && page.hits.len() == 11 && page.matches == 11);
        let event = kilogram_runtime_ipc::ordered2::id(&page.hits.iter()
            .find(|hit| hit.excerpt == "Reading original 1").context("Exact result")?.event)?;
        let (found, point, _) = owner.search_point(&page.token, page.page, event)?;
        ensure!(found == address && point.event() == event);
        ensure!(owner.search_point(&page.token, page.page + 1, event).is_err());
        ensure!(owner.search_point(&page.token, page.page, [0; 32]).is_err());
        let cursor = owner.repository.reading_point(found, before.binding, point)?.context("Exact cursor")?;
        let view = owner.repository.history(destination, Some(&cursor), 1)?;
        ensure!(view.items.len() == 1 && view.items[0].id == event && view.items[0].text == "Reading original 1");
        ensure!(summary(&owner.repository, address)? == before);
        println!("LOCAL_SEARCH_DIRECT total={} scanned={} same_step=true exact_original={} unread_unchanged=true",
            page.total, page.scanned, hex(&event));
        Ok((page, event))
    }).await?;
    actors.handles[0].call(move |owner| {
        let address = target(owner, source)?;
        let page: SearchPage = serde_json::from_value(owner.search_begin(address, "Reading original 1")?)?;
        let original = owner.repository.direct_revision_original(source, event)?.context("Revision subject")?;
        let intent = revisions::Revision { original, predecessor:event, version:1,
            request:[220; 16], edit_stamp:[220; 32], audience:None,
            operation:revisions::Operation::Edit("Proof of updated search projection".into()) };
        let snapshot = owner.repository.snapshot(source)?;
        let operation = db::RuntimeOperation::QueueRevision { context:source,
            fence:snapshot.fence(now()?), revision:db::HistoryRevision::from_revision(&intent)? };
        let generation = owner.repository.generation();
        let projection = owner.repository.projection_generation();
        let id = [229; 32];
        let refusal = owner.repository.commit(generation, id, operation.clone(),
            &mut || Err(db::Error::PolicyRejected("disposable test gate")));
        ensure!(matches!(refusal, Err(db::Error::PolicyRejected("disposable test gate"))));
        ensure!(owner.repository.generation() == generation && owner.repository.projection_generation() == projection);
        owner.search_status(&page.token)?;
        let admitted = owner.repository.commit(generation, id, operation.clone(), &mut || Ok(()))?;
        let stamp = owner.repository.projection_generation();
        ensure!(stamp == admitted.generation && stamp != projection && owner.search_status(&page.token).is_err());
        ensure!(owner.repository.commit(generation, id, operation, &mut || Ok(()))?.duplicate
            && stamp == owner.repository.projection_generation());
        Ok(())
    }).await?;
    ready("Search receiver applied edit", async || receiver.call(move |owner| {
        Ok(owner.direct_version_projection(destination, event)?["text"] == "Proof of updated search projection")
    }).await).await?;
    receiver.call(move |owner| {
        let target = target(owner, destination)?;
        ensure!(owner.search_point(&page.token, page.page, event).is_err());
        let mut current: SearchPage = serde_json::from_value(owner.search_begin(target, "SEARCH PROJECTION")?)?;
        while current.progress == SearchProgress::Scanning {
            current = serde_json::from_value(owner.search_step(&current.token, current.step + 1, false)?)?;
        }
        ensure!(current.hits.len() == 1 && current.hits[0].event == hex(&event)
            && current.hits[0].excerpt == "Proof of updated search projection");
        let replaced: SearchPage = serde_json::from_value(owner.search_begin(target, "SEARCH PROJECTION")?)?;
        ensure!(replaced.token != current.token && owner.search_status(&current.token).is_err());
        owner.search.cancel(&current.token);
        owner.search_status(&replaced.token)?;
        owner.recover()?;
        ensure!(owner.search_status(&replaced.token).is_err());
        println!("LOCAL_SEARCH_PROJECTION abort_unchanged=true capability_commit=true duplicate_unchanged=true edit_original={} aba_refused=true repository_reopen=true", hex(&event));
        Ok(())
    }).await
}
