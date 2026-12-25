use super::*;
use crate::ordered_dialog::runtime2::data::SendInput2;

const ORIGINAL: [u8; 16] = [231; 16];
const REFUSED: [u8; 16] = [233; 16];
const QUOTA: [u8; 16] = [235; 16];
const BODY: &str = "Last scoped original before the counter ceiling";

#[test]
fn scoped_counter_queued_exhaustion_and_original_reopen() -> Result<()> {
    std::thread::Builder::new()
        .name("scoped-counter-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts(false).await?;
            let outcome = check(&actors, &slots).await;
            actors.close().await.and(outcome)
        }))?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped counter fixture panicked"))?
}

async fn check(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let c = slots[0][0];
    let other = slots[0][2];
    actors.wait(0, c, 2).await?;
    actors.wait(0, other, 2).await?;
    let quota_lane = slots[0][1];
    actors.wait(0, quota_lane, 2).await?;
    let (conflict, legacy_before) = actors.handles[0].call(move |owner| {
        let legacy_before = owner.repository.account_profile()?.next_author_sequence;
        // This scenario specifically needs a pending ticket before exhaustion.
        let busy = owner.window.reserve(c, 1)?;
        let before_write = owner.repository.generation();
        owner.repository.verification_io_fault("before_write", 0)?;
        assert!(owner.queue(c, ORIGINAL, BODY.into()).is_err());
        owner.recover()?;
        assert_eq!(owner.repository.generation(), before_write);
        assert!(owner.repository.request(c, ORIGINAL)?.is_none());
        let accepted = owner.queue(c, ORIGINAL, BODY.into())?;
        drop(busy);
        assert!(accepted.event.is_none());
        let before = owner.snapshot(c)?;
        assert_eq!(owner.repository.counts(c)?.queued, 1);
        owner.repository.verification_scoped_counter(c, before.profile.next_author_sequence)?;
        let checkpoint = owner.repository.generation();
        let counts = serde_json::to_value(owner.repository.counts(c)?)?;
        let error = owner.queue(c, REFUSED, "No counter remains".into()).expect_err("exhausted admission");
        assert!(format!("{error:#}").contains("scoped author sequence"));
        let after = owner.snapshot(c)?;
        assert_eq!(owner.repository.generation(), checkpoint);
        assert_eq!(after.head.native_hash, before.head.native_hash);
        assert_eq!(serde_json::to_value(owner.repository.counts(c)?)?, counts);
        assert!(owner.repository.request(c, REFUSED)?.is_none());
        assert!(owner.repository.scoped_author_evidence(c, before.head.role, u64::MAX - 1)?.is_none());
        // Model the two signed originals as branches from one actual native
        // state. Retain the alternative only inside this test.
        let (snapshot, current) = owner.require(c, false)?;
        let mut trial = owner.native(c, &snapshot)?;
        let selected = owner.selected(&snapshot)?;
        let (conflict, _) = owner.trial_send(c, &snapshot, &mut trial, &selected, &snapshot.selection,
            SendInput2 {
                credential: &current.peers[usize::from(snapshot.head.role)],
                sequence: u64::MAX - 1,
                request: [234; 16],
                body: db::HistoryBody::Text("Competing signed evidence in this fixture".into()),
            })?;
        // The real Owner scheduler commits the queue after this closure.
        // The test consumer never receives the original admission reply.
        Ok((conflict, legacy_before))
    }).await?;
    actors.wait(0, c, 3).await?;
    actors.wait(1, slots[1][0], 3).await?;
    let event = actors.handles[0].call(move |owner| {
        let role = owner.repository.snapshot(c)?.head.role;
        owner.repository.source(c, role, 1)?
            .map(|source| source.id).context("committed original")
    }).await?;
    actors.handles[0].call(move |owner| {
        owner.recover()?;
        let generation = owner.repository.generation();
        let original = owner.queue(c, ORIGINAL, BODY.into())?;
        assert_eq!(original.event, Some(event));
        assert!(owner.queue(c, ORIGINAL, "different body".into()).is_err());
        assert_eq!(owner.repository.generation(), generation);
        let snapshot = owner.snapshot(c)?;
        assert_eq!(snapshot.profile.next_author_sequence, u64::MAX);
        assert_eq!(owner.repository.account_profile()?.next_author_sequence, legacy_before);
        let role = snapshot.head.role;
        let raw = owner.repository.source(c, role, 1)?.context("exact authenticated source")?.raw;
        owner.repository.verification_scoped_author(c, &raw)?;
        assert_ne!(conflict.id(), event);
        assert!(matches!(owner.repository.verification_scoped_author(c, conflict.raw()), Err(db::Error::Conflict)));
        assert_eq!(owner.repository.generation(), generation);
        assert_eq!(owner.snapshot(c)?.head.native_hash, snapshot.head.native_hash);
        assert_eq!(owner.repository.scoped_author_evidence(c, role, u64::MAX - 1)?.context("author evidence")?.event, event);
        owner.repository.verification_scoped_quota(quota_lane, true)?;
        let quota_before = owner.repository.generation();
        let quota_state = owner.snapshot(quota_lane)?;
        let error = owner.queue(quota_lane, QUOTA, "Ordinary shared quota refusal".into()).expect_err("quota must be enforced");
        assert!(error.chain().any(|cause| matches!(cause.downcast_ref::<db::Error>(), Some(db::Error::Quota))));
        assert_eq!(owner.repository.generation(), quota_before);
        assert_eq!(owner.snapshot(quota_lane)?.head.native_hash, quota_state.head.native_hash);
        assert!(owner.repository.request(quota_lane, QUOTA)?.is_none());
        // The exhausted request never claimed the account-wide binding.
        owner.queue(other, REFUSED, "Independent scoped context".into())?;
        Ok(())
    }).await?;
    actors.wait(2, slots[2][0], 3).await?;
    actors.handles[0].call(move |owner| {
        owner.repository.verification_scoped_quota(quota_lane, false)?;
        owner.queue(quota_lane, QUOTA, "Ordinary shared quota refusal".into())?;
        Ok(())
    }).await?;
    actors.wait(1, slots[1][1], 3).await?;
    println!("SCOPED_COUNTER last_sequence={} prewrite_refusal=true exact_request_reopen=true genuine_signed_conflict=true quota_release=true unrelated_scope_progress=true", u64::MAX - 1);
    Ok(())
}
