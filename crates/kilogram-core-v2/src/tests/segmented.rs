use super::*;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

fn sidecar(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".kga");
    PathBuf::from(name)
}

fn key(n: u64) -> Request {
    (n as u128).to_be_bytes()
}

#[test]
fn archived_requests_and_late_receipts_survive_multiple_generations() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let t = Instant::now();
    for n in 1..=12 {
        a.send(key(n), format!("note-{n}"))?;
        b.receive(t, wire(&a, n)?)?;
        if n == 6 {
            b.flush()?;
        }
    }
    let old_wire = wire(&a, 7)?;
    a.checkpoint()?;
    b.checkpoint()?;
    assert_eq!(b.pending_count(), 6);
    assert_eq!(b.frontier()?.number, 6);
    drop((a, b));
    let mut a = va.open()?;
    let mut b = vb.open()?;
    assert_eq!(a.archive_reads().bytes + b.archive_reads().bytes, 0);
    assert_eq!(a.debt()?, 12);
    let id = a.row(true, 7)?.1;
    let before = a.stats();
    assert_eq!(a.send(key(7), "note-7".to_owned())?, id);
    assert!(a.send(key(7), "other".to_owned()).is_err());
    assert_eq!(a.stats(), before);
    assert_eq!(a.lookup(key(7))?, Some((7, id)));
    assert_eq!(a.lookup(key(25))?, None);
    assert_eq!(wire(&a, 7)?, old_wire);
    assert_eq!(
        a.resume(b.frontier()?)?.collect::<Vec<_>>(),
        (1..=12).map(|n| (n, n <= 6)).collect::<Vec<_>>()
    );
    for n in 7..=12 {
        b.receive(t, wire(&a, n)?)?;
    }
    b.flush()?;
    assert_eq!(b.receive(t, old_wire)?, id);
    let ack = b.receipt(7)?.context("missing proof")?;
    a.acknowledge(ack.clone())?;
    for n in [1, 3, 5, 11] {
        a.acknowledge(b.receipt(n)?.context("proof")?)?;
    }
    drop(a);
    let mut a = va.open()?;
    assert_eq!(a.archive_reads().bytes, 0);
    assert_eq!(a.debt()?, 7);
    assert_eq!(a.tail().commits, 5);
    assert_eq!(a.committed(7)?, Some(ack.clone()));
    a.acknowledge(ack.clone())?;
    a.checkpoint()?;
    assert_eq!(a.generation(), 2);
    drop(a);
    let mut a = va.open()?;
    assert_eq!(a.committed(7)?, Some(ack));
    assert!(a.envelope(7)?.is_none());
    let prefix = b.frontier()?;
    let plan = a.resume_after(prefix, 0)?;
    assert_eq!(
        plan.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        vec![2, 4, 6, 8, 9, 10, 12]
    );
    for (n, proof) in plan {
        assert!(proof);
        a.acknowledge(b.receipt(n)?.context("prefix")?)?;
    }
    a.checkpoint()?;
    b.checkpoint()?;
    drop((a, b));
    let mut a = va.open()?;
    let mut b = vb.open()?;
    assert_eq!(a.debt()?, 0);
    assert_eq!(a.tail().commits, 0);
    assert_eq!(b.frontier()?, prefix);
    let next = a.send(key(13), "after cut".into())?;
    assert_eq!(b.receive(t, wire(&a, 13)?)?, next);
    b.flush()?;
    a.acknowledge(b.receipt(13)?.context("successor")?)?;
    assert_eq!(a.debt()?, 0);
    Ok(())
}

#[test]
fn unknown_cut_uses_only_committed_root_and_keeps_old_prefix() -> Result<()> {
    for installed in [false, true] {
        let dir = tempdir()?;
        let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
        a.send(key(1), "first".into())?;
        a.checkpoint()?;
        drop(a);
        let old = std::fs::read(sidecar(&v.path))?;
        let mut a = v.open()?;
        let id = a.send(key(2), "next".into())?;
        let exact = wire(&a, 2)?;
        a.store.fault = Some(if installed {
            Fault::AfterInstall
        } else {
            Fault::BeforeInstall
        });
        assert!(a.checkpoint().is_err());
        assert!(a.lookup(key(2)).is_err());
        assert!(a.envelope(2).is_err());
        drop(a);
        let staged = std::fs::read(sidecar(&v.path))?;
        assert!(staged.len() > old.len() && staged.starts_with(&old));
        let mut a = v.open()?;
        assert_eq!(a.generation(), if installed { 2 } else { 1 });
        assert_eq!(a.tail().commits, if installed { 0 } else { 1 });
        assert_eq!(a.debt()?, 2);
        assert_eq!(wire(&a, 2)?, exact);
        assert_eq!(a.lookup(key(2))?, Some((2, id)));
        a.checkpoint()?;
        assert_eq!(a.generation(), 2);
        drop(a);
        assert!(std::fs::read(sidecar(&v.path))?.starts_with(&old));
        assert_eq!(v.open()?.row(true, 1)?.0.text, "first");
    }
    Ok(())
}

#[test]
fn archived_corruption_is_never_an_absent_request() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    a.send(key(1), "never recreate this".into())?;
    a.checkpoint()?;
    drop(a);
    let cold = sidecar(&v.path);
    let mut file = std::fs::OpenOptions::new().write(true).open(&cold)?;
    let len = file.metadata()?.len();
    let last = *std::fs::read(&cold)?.last().context("missing archive")?;
    file.seek(SeekFrom::End(-1))?;
    file.write_all(&[last ^ 1])?;
    file.sync_all()?;
    drop(file);
    let mut a = v.open()?;
    assert_eq!(a.archive_reads().bytes, 0);
    let stats = a.stats();
    assert!(a.lookup(key(1)).is_err());
    assert!(a.send(key(1), "never recreate this".into()).is_err());
    assert!(a.send(key(2), "new".into()).is_err());
    assert_eq!(a.stats(), stats);
    drop(a);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&cold)?
        .set_len(len - 1)?;
    assert!(v.open().is_err());
    std::fs::remove_file(&cold)?;
    assert!(v.open().is_err());
    assert!(!cold.exists());
    Ok(())
}

#[test]
fn automatic_cut_and_paged_outbox() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    for n in 1..=260 {
        a.send(key(n), n.to_string())?;
    }
    assert_eq!(a.generation(), 1);
    assert_eq!(a.tail().commits, 5);
    drop(a);
    let a = v.open()?;
    assert_eq!(a.opening().replay.commits, 5);
    assert_eq!(a.archive_reads().bytes, 0);
    assert_eq!(a.debt()?, 260);
    assert_eq!(a.history.sent.len(), 5);
    assert!(a.resume(Frontier::default()).is_err());
    assert_eq!(a.archive_reads().bytes, 0);
    let rows = a.history_before(true, None, 50)?;
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0].0.number, 211);
    assert_eq!(rows[49].0.number, 260);
    assert!(a.archive_reads().blocks <= 2);
    let earlier = a.history_before(true, Some(rows[0].0.number), 256)?;
    assert_eq!(earlier.len(), 210);
    assert_eq!(earlier[209].0.number, 210);
    for (i, pair) in earlier.iter().chain(&rows).enumerate() {
        assert_eq!(pair.0.text, (i + 1).to_string());
        assert_eq!(pair.0.number, (i + 1) as u64);
    }
    assert!(a.history_before(true, Some(1), 1)?.is_empty());
    assert!(a.history_before(true, Some(0), 1).is_err());
    assert!(a.history_before(true, Some(262), 1).is_err());
    assert!(a.history_before(true, None, 257).is_err());
    assert!(a.history_before(false, None, 1)?.is_empty());
    assert_eq!(a.resume_after(Frontier::default(), 0)?.len(), 256);
    assert_eq!(
        a.resume_after(Frontier::default(), 256)?,
        (257..=260).map(|n| (n, false)).collect::<Vec<_>>()
    );
    for n in [1, 63, 64, 127, 255, 256, 260] {
        let (row, event) = a.row(true, n)?;
        assert_eq!(row.text, n.to_string());
        assert_eq!(a.lookup(key(n))?, Some((n, event)));
        assert_eq!(wire(&a, n)?.number, n);
    }
    Ok(())
}

#[test]
fn segmented_store_rejects_mixed_writer_and_lost_tail() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    a.send(key(1), "one".into())?;
    drop(a);
    assert!(Owner::open(&v.path, Engine::Redb, v.profile(), v.scope).is_err());
    let mut a = v.open()?;
    a.checkpoint()?;
    a.send(key(2), "second".into())?;
    let number = a.stats().commits - 1;
    drop(a);
    {
        // Simulate loss of a *complete* authenticated suffix, leaving the
        // remaining prefix and the storage engine itself internally intact.
        let db = redb::Database::open(&v.path)?;
        let table: redb::TableDefinition<u64, &[u8]> =
            redb::TableDefinition::new("kilogram2.batches.1");
        let tx = db.begin_write()?;
        assert!(tx.open_table(table)?.remove(number)?.is_some());
        tx.commit()?;
    }
    assert!(matches!(v.open(), Err(e) if e.to_string().contains("journal suffix")));
    Ok(())
}

#[test]
fn byte_limit_rotates_before_count_limit() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    let text = "x".repeat(MAX_TEXT);
    for n in 1..=20 {
        a.send(key(n), text.clone())?;
    }
    assert_eq!(a.generation(), 1);
    drop(a);
    let a = v.open()?;
    assert!(a.tail().commits < 10);
    assert_eq!(a.archive_reads().bytes, 0);
    let rows = a.history_before(true, None, 256)?;
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0].0.number, 13);
    for n in [1, 15, 16, 20] {
        assert_eq!(a.row(true, n)?.0.text, text);
        assert_eq!(wire(&a, n)?.number, n);
    }
    Ok(())
}

// Synthetic validated rows isolate storage work from public-key operations.
// No ratchet, receipt or signature claims for this fixture.
#[test]
fn startup_reads_only_checkpoint_and_fixed_suffix() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    let mut n = 0u64;
    let sizes: &[u64] = if std::env::var_os("KILOGRAM_V2_DEEP_ARCHIVE").is_some() {
        &[1, 1024, 16_384, 100_000]
    } else {
        &[1, 1024]
    };
    for &total in sizes {
        while n < total {
            let previous = a.frontier()?.event;
            n += 1;
            let row = Row {
                number: n,
                request: key(n),
                previous,
                text: "one local message".into(),
            };
            a.history.insert_received(Incoming {
                original: Original {
                    row,
                    signature: vec![0; 64],
                },
                wire: [3; 32],
            })?;
            if a.history.received.len() == 1024 || n == total {
                a.checkpoint()?;
            }
        }
        let hot = std::fs::metadata(&v.path)?.len();
        let cold = std::fs::metadata(sidecar(&v.path))?.len();
        drop(a);
        a = v.open()?;
        assert_eq!(a.opening().archive_read_bytes, 0);
        assert_eq!(a.archive_reads().bytes, 0);
        assert_eq!(a.opening().replay.commits, 0);
        assert!(a.opening().checkpoint_bytes < 16 * 1024);
        assert!(a.history.received.is_empty());
        assert_eq!(a.frontier()?.number, n);
        let probe = n.div_ceil(2);
        let (row, _) = a.row(false, probe)?;
        assert_eq!(row.number, probe);
        assert_eq!(row.request, key(probe));
        let reads = a.archive_reads();
        assert_eq!(reads.blocks, 1);
        assert!(reads.pages <= 4 && reads.bytes <= 65536);
        println!(
            "COLD_OPEN n={n} generation={} hot={hot} cold={cold} open={} lookup={}",
            a.generation(),
            serde_json::to_string(&a.opening())?,
            serde_json::to_string(&reads)?
        );
        assert_eq!(a.row(false, 1)?.0.number, 1);
        assert_eq!(a.row(false, n)?.0.number, n);
        let before = a.archive_reads();
        let rows = a.history_before(false, None, 50)?;
        assert_eq!(rows.len(), n.min(50) as usize);
        for (i, (row, _)) in rows.iter().rev().enumerate() {
            assert_eq!(row.number, n - i as u64);
        }
        let after = a.archive_reads();
        assert!(after.blocks - before.blocks <= 2);
        println!(
            "LAST_PAGE n={n} rows={} blocks={} bytes={}",
            rows.len(),
            after.blocks - before.blocks,
            after.bytes - before.bytes
        );
        let event = a.send(key(total), "active".into())?;
        drop(a);
        a = v.open()?;
        assert_eq!(a.opening().replay.commits, 1);
        assert_eq!(a.opening().archive_read_bytes, 0);
        assert_eq!(a.history.sent.len(), 1);
        assert!(a.history.received.is_empty());
        assert_eq!(a.frontier()?.number, n);
        assert_eq!(
            a.lookup(key(total))?.context("missing hot request")?.1,
            event
        );
        assert_eq!(a.archive_reads().bytes, 0);
        println!(
            "TAIL_OPEN n={n} open={}",
            serde_json::to_string(&a.opening())?
        );
    }
    Ok(())
}
