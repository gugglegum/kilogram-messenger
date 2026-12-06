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
