use super::*;

#[test]
#[ignore = "integration"]
fn signed_range_membership_overlap_cut_and_reopen() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    for n in 1..=12 {
        a.send([n; 16], format!("text{n}"))?;
        b.receive(Instant::now(), wire(&a, n.into())?)?;
    }
    assert!(b.range_receipt(1, 12).is_err());
    b.flush()?;
    for (first, last) in [(0, 1), (3, 2), (1, 13), (2, u64::MAX)] {
        assert!(b.range_receipt(first, last).is_err());
    }
    let middle = b.range_receipt(3, 8)?;
    let whole = b.range_receipt(1, 12)?;
    let before = a.stats();
    for field in 0..4 {
        let mut bad = middle.clone();
        match field {
            0 => bad.bounds.first = 1,
            1 => bad.bounds.last = 9,
            2 => bad.bounds.commitment[0] ^= 1,
            _ => bad.signature[0] ^= 1,
        }
        assert!(a.acknowledge_range(bad).is_err());
    }
    // A genuine signature on the wrong sequence of ciphertexts.
    let old = a.storage.history.sent[4].record.wire;
    a.storage.history.sent[4].record.wire[1] ^= 1;
    assert!(a.acknowledge_range(middle.clone()).is_err());
    a.storage.history.sent[4].record.wire = old;
    let scope = a.scope;
    a.scope[0] ^= 1;
    assert!(a.acknowledge_range(middle.clone()).is_err());
    a.scope = scope;
    assert_eq!(a.stats(), before);
    assert_eq!(a.debt()?, 12);
    let single = b.receipt(5)?.context("missing receipt")?;
    a.acknowledge(single.clone())?;
    a.acknowledge_range(middle.clone())?;
    assert_eq!(a.debt()?, 6);
    assert!(
        a.acknowledge(a.committed(3)?.context("missing receipt")?)
            .is_err()
    );
    a.acknowledge(b.receipt(3)?.context("missing receipt")?)?;
    let keep = a.stats();
    a.acknowledge_range(middle.clone())?;
    assert_eq!(a.stats(), keep);
    a.checkpoint()?;
    assert_eq!(a.last_collection().proof_entries, 3);
    b.checkpoint()?;
    assert!(a.envelope(2)?.is_some() && a.envelope(9)?.is_some());
    let event = b.row(false, 4)?.1;
    a.delete_local(true, 4, event)?;
    b.delete_local(false, 4, event)?;
    drop((a, b));
    let (mut a, b) = (va.open()?, vb.open()?);
    assert_eq!(b.range_receipt(1, 12)?, whole);
    assert_eq!(a.committed(5)?, Some(single));
    a.acknowledge_range(whole.clone())?;
    assert_eq!(a.debt()?, 0);
    drop(a);
    let mut a = va.open()?;
    assert_eq!(a.archive_reads().blocks, 0);
    assert_eq!(a.debt()?, 0);
    a.checkpoint()?;
    assert_eq!(a.last_collection().proof_entries, 2);
    assert!(a.last_collection().outbox_reclaimed > 0);
    drop(a);
    let mut a = va.open()?;
    for n in 1..=12 {
        let ack = a.committed(n)?.context("missing receipt")?;
        assert_eq!(
            ack.range().as_ref(),
            match n {
                5 => None,
                3..=8 => Some(&middle),
                _ => Some(&whole),
            }
        );
        assert!(a.envelope(n)?.is_none());
    }
    let before = a.stats();
    a.acknowledge_range(whole)?;
    assert_eq!(a.stats(), before);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn signed_range_straddling_frozen_prefix_and_lost_ack() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let (release, hold) = std::sync::mpsc::channel();
    a.storage.store.hold = Some(hold);
    for n in 1..=6 {
        a.send([n; 16], n.to_string())?;
        b.receive(Instant::now(), wire(&a, n.into())?)?;
        if n == 3 {
            assert!(a.begin_checkpoint()?);
        }
    }
    b.flush()?;
    let all = b.range_receipt(1, 6)?;
    a.acknowledge_range(all.clone())?;
    release.send(())?;
    a.finish_checkpoint()?;
    assert_eq!(a.debt()?, 0);
    drop(a);
    let mut a = v.open()?;
    assert_eq!(a.archive_reads().blocks, 0);
    assert_eq!(a.debt()?, 0);
    for n in 1..=6 {
        assert_eq!(
            a.committed(n)?.context("missing receipt")?.range(),
            Some(all.clone())
        );
    }
    a.checkpoint()?;
    a.send([7; 16], "after".into())?;
    b.receive(Instant::now(), wire(&a, 7)?)?;
    b.flush()?;
    let next = b.range_receipt(4, 7)?;
    a.storage.store.fault = Some(Fault::InterruptedExtension(35));
    assert!(a.acknowledge_range(next.clone()).is_err());
    drop(a);
    let mut a = v.open()?;
    assert_eq!(a.debt()?, 1);
    a.storage.store.fault = Some(Fault::AfterSync);
    assert!(a.acknowledge_range(next.clone()).is_err());
    drop(a);
    let mut a = v.open()?;
    let before = a.stats();
    a.acknowledge_range(next)?;
    assert_eq!(a.debt()?, 0);
    assert_eq!(a.stats(), before);
    Ok(())
}
