use super::*;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

fn parts(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".kga");
    PathBuf::from(name)
}

fn sidecar(path: &Path) -> PathBuf {
    parts(path).join("0000000000000000.block")
}
fn blocks(path: &Path) -> Result<std::collections::BTreeMap<PathBuf, Vec<u8>>> {
    let mut blocks = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(parts(path))? {
        let name = entry?.path();
        if matches!(
            name.extension().and_then(|x| x.to_str()),
            Some("block" | "pending")
        ) {
            blocks.insert(name.clone(), std::fs::read(name)?);
        }
    }
    Ok(blocks)
}
fn spool(path: &Path, first: u64) -> PathBuf {
    parts(path).join(format!("{first:016x}.kgw"))
}
fn key(n: u64) -> Request {
    (n as u128).to_be_bytes()
}

#[test]
#[ignore = "integration"]
fn archive_budget_counts_the_sealed_file_and_allows_one_large_row() -> Result<()> {
    // Two rows with these text lengths fill exactly eight 4 KiB clusters,
    // including the sequence length, envelope and authenticated tag.
    for extra in [0, 1] {
        let dir = tempdir()?;
        let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
        let sizes = [16_244, 16_245 + extra, MAX_TEXT];
        for (i, len) in sizes.iter().enumerate() {
            a.send(key(i as u64 + 1), "x".repeat(*len))?;
        }
        a.checkpoint()?;
        drop(a);
        let stored = blocks(&v.path)?;
        let lengths = stored.values().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(lengths.len(), 2 + extra, "{lengths:?}");
        assert!(lengths[..1 + extra].iter().all(|&n| n <= 32 * 1024));
        if extra == 0 {
            assert_eq!(lengths[0], 32 * 1024);
        }
        assert!(lengths[1 + extra] > 32 * 1024);
        let reopened = v.open()?;
        for (i, len) in sizes.iter().enumerate() {
            assert_eq!(reopened.row(true, i as u64 + 1)?.0.text, "x".repeat(*len));
        }
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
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
#[ignore = "integration"]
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
        a.storage.store.fault = Some(if installed {
            Fault::AfterInstall
        } else {
            Fault::BeforeInstall
        });
        assert!(a.checkpoint().is_err());
        assert!(a.lookup(key(2)).is_err());
        assert!(a.envelope(2).is_err());
        drop(a);
        let staged = std::fs::read(sidecar(&v.path))?;
        assert_eq!(staged, old);
        assert_eq!(blocks(&v.path)?.len(), 2);
        let mut a = v.open()?;
        assert_eq!(a.generation(), if installed { 2 } else { 1 });
        assert_eq!(a.tail().commits, if installed { 0 } else { 1 });
        assert_eq!(spool(&v.path, 2).try_exists()?, installed);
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
#[ignore = "integration"]
fn archived_corruption_is_never_an_absent_request() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    a.send(key(1), "never recreate this".into())?;
    a.checkpoint()?;
    drop(a);
    let cold = sidecar(&v.path);
    let a = v.open()?;
    assert!(a.lookup(key(1))?.is_some());
    let mut file = std::fs::OpenOptions::new().write(true).open(&cold)?;
    let len = file.metadata()?.len();
    let last = *std::fs::read(&cold)?.last().context("missing archive")?;
    file.seek(SeekFrom::End(-1))?;
    file.write_all(&[last ^ 1])?;
    file.sync_all()?;
    drop(file);
    assert!(a.lookup(key(1)).is_err());
    drop(a);
    let mut a = v.open()?;
    assert_eq!(a.archive_reads().bytes, 0);
    let stats = a.stats();
    assert!(a.lookup(key(1)).is_err());
    assert!(a.send(key(1), "never recreate this".into()).is_err());
    assert_eq!(a.stats(), stats);
    drop(a);
    // Restore the history block, then independently remove the index root.
    let mut file = std::fs::OpenOptions::new().write(true).open(&cold)?;
    file.seek(SeekFrom::End(-1))?;
    file.write_all(&[last])?;
    file.sync_all()?;
    drop(file);
    #[cfg(not(feature = "redb-control"))]
    {
        let path = v.path.with_added_extension("kgi0");
        let bytes = std::fs::read(&path)?;
        std::fs::write(&path, vec![0; bytes.len()])?;
    }
    #[cfg(feature = "redb-control")]
    {
        let db = redb::Database::open(&v.path)?;
        let tx = db.begin_write()?;
        tx.open_table(OBJECTS)?.retain(|_, _| false)?;
        tx.commit()?;
    }
    let mut a = v.open()?;
    assert!(a.lookup(key(1)).is_err());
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

// One fresh pair covers both sides of a tiny cut. The real 256-row cut
// and the 2048-row index split still run separately at their original sizes.
#[test]
#[ignore = "integration"]
fn small_cut_retry_paging_and_buffered_delivery() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    a.storage.store.test_outbox_limit = Some(3);
    let batch = |start, end| {
        (start..=end)
            .map(|n: u64| (key(n), n.to_string()))
            .collect()
    };
    let mut ids = a.send_ready(batch(1, 3))?;
    assert_eq!(a.generation(), 0);
    let first = wire(&a, 1)?;
    ids.extend(a.send_ready(batch(4, 5))?);
    assert_eq!(a.generation(), 1);
    drop(a);
    let mut a = va.open()?;
    a.storage.store.test_outbox_limit = Some(3);
    assert_eq!(a.opening().replay.commits, 1);
    assert_eq!(a.archive_reads().bytes, 0);
    assert_eq!(a.debt()?, 5);
    assert!(a.resume(Frontier::default()).is_err());
    let saved = a.tail();
    assert_eq!(a.send_ready(batch(1, 5))?, ids);
    assert!(a.send(key(1), "different".into()).is_err());
    assert_eq!(a.tail(), saved);
    assert_eq!(wire(&a, 1)?, first);
    let end = a.history_before(true, None, 3)?;
    assert_eq!(
        end.iter().map(|(r, _)| r.number).collect::<Vec<_>>(),
        [3, 4, 5]
    );
    let start = a.history_before(true, Some(3), 3)?;
    assert_eq!(
        start.iter().map(|(r, _)| r.number).collect::<Vec<_>>(),
        [1, 2]
    );
    let t = Instant::now();
    let point = b.frontier()?;
    assert_eq!(
        a.resume_after(point, 0)?,
        [(1, false), (2, false), (3, false)]
    );
    assert_eq!(a.resume_after(point, 3)?, [(4, false), (5, false)]);
    assert_eq!(
        a.resume_after(point, 2)?,
        [(3, false), (4, false), (5, false)]
    );
    assert!(a.resume_after(point, 5)?.is_empty());
    for (i, event) in ids.iter().enumerate() {
        let n = i as u64 + 1;
        assert_eq!(a.lookup(key(n))?, Some((n, *event)));
        assert_eq!(
            b.receive(t + Duration::from_millis(i as u64 * 256), wire(&a, n)?)?,
            *event
        );
    }
    b.advance(t + AGE - Duration::from_millis(1))?;
    assert_eq!(b.pending_count(), 5);
    assert_eq!(b.frontier()?, point);
    assert!(b.receipt(1)?.is_none());
    let before = b.stats().commits;
    b.advance(t + AGE)?;
    assert_eq!(b.stats().commits, before + 1);
    drop(b);
    let b = vb.open()?;
    assert_eq!(b.row(false, 5)?.1, ids[4]);
    a.acknowledge_range(b.range_receipt(1, 5)?)?;
    drop(a);
    assert_eq!(va.open()?.debt()?, 0);
    Ok(())
}

#[test]
#[ignore = "scale"]
fn automatic_cut_and_paged_outbox() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    for n in 1..=260 {
        a.send(key(n), n.to_string())?;
    }
    assert_eq!(a.generation(), 1);
    assert_eq!(a.tail().commits, 4);
    drop(a);
    let a = v.open()?;
    assert_eq!(a.opening().replay.commits, 4);
    assert_eq!(a.archive_reads().bytes, 0);
    assert_eq!(a.debt()?, 260);
    assert_eq!(a.storage.history.sent.len(), 4);
    assert!(a.resume(Frontier::default()).is_err());
    assert_eq!(a.archive_reads().bytes, 0);
    let rows = a.history_before(true, None, 50)?;
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0].0.number, 211);
    assert_eq!(rows[49].0.number, 260);
    assert!((1..=2).contains(&a.archive_reads().blocks));
    let blocks = a.archive_reads().blocks;
    let mix = a.history_before(true, Some(221), 50)?;
    assert_eq!(
        (
            mix.first().context("missing oldest")?.0.number,
            mix.last().context("missing newest")?.0.number
        ),
        (171, 220)
    );
    assert!((1..=2).contains(&(a.archive_reads().blocks - blocks)));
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
#[ignore = "integration"]
fn segmented_store_rejects_mixed_writer_and_lost_tail() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    a.send(key(1), "one".into())?;
    drop(a);
    #[cfg(feature = "redb-control")]
    assert!(Owner::open(&v.path, Engine::Redb, v.profile(), v.scope).is_err());
    let mut a = v.open()?;
    a.checkpoint()?;
    a.send(key(2), "second".into())?;
    let lost = a.tail().sealed_bytes;
    drop(a);
    // Drop a complete frame but retain the authenticated journal tip.
    let mut name = v.path.as_os_str().to_owned();
    name.push(".kgj1");
    let data = std::fs::read(&name)?;
    std::fs::write(&name, &data[lost as usize..])?;
    assert!(matches!(v.open(), Err(e) if e.to_string().contains("journal suffix")));
    Ok(())
}

#[test]
#[ignore = "scale"]
fn byte_limit_rotates_before_count_limit() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    let text = "x".repeat(MAX_TEXT);
    for n in 1..=20 {
        a.send(key(n), text.clone())?;
    }
    a.finish_checkpoint()?;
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
#[ignore = "scale"]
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
            a.storage.history.insert_received(Incoming {
                original: Original {
                    row,
                    signature: vec![0; 64],
                },
                wire: [3; 32],
            })?;
            if a.storage.history.received.len() == 1024 || n == total {
                a.checkpoint()?;
            }
        }
        let hot = std::fs::metadata(&v.path)?.len();
        let cold = blocks(&v.path)?.values().map(Vec::len).sum::<usize>();
        drop(a);
        let view = Timeline::open(&v.path, v.profile(), v.scope)?;
        assert_eq!(view.archive_reads().bytes, 0);
        #[cfg(feature = "redb-control")]
        let (misses, cached) = view.cache().context("missing read-only cache")?;
        #[cfg(feature = "redb-control")]
        assert!(misses < 32 && cached <= 128 * 1024);
        let screen = view.history_before(false, None, 50)?;
        assert!(view.archive_reads().blocks <= 2);
        #[cfg(feature = "redb-control")]
        println!(
            "TIMELINE n={n} misses={misses} cached={cached} page_bytes={}",
            view.archive_reads().bytes
        );
        drop(view);
        a = v.open()?;
        assert_eq!(a.opening().archive_read_bytes, 0);
        assert_eq!(a.archive_reads().bytes, 0);
        assert_eq!(a.opening().replay.commits, 0);
        assert!(a.opening().checkpoint_bytes < 16 * 1024);
        assert!(a.storage.history.received.is_empty());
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
        assert_eq!(rows, screen);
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
        assert_eq!(a.storage.history.sent.len(), 1);
        assert!(a.storage.history.received.is_empty());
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
#[cfg(feature = "redb-control")]
const OBJECTS: redb::TableDefinition<&[u8], &[u8]> =
    redb::TableDefinition::new("kilogram2.objects.1");

#[test]
#[ignore = "scale"]
fn retire_envelopes_and_compact_without_rewriting_history() -> Result<()> {
    #[cfg(feature = "redb-control")]
    use redb::{ReadableDatabase, ReadableTableMetadata};
    let dir = tempdir()?;
    let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let t = Instant::now();
    for n in 1..=20 {
        a.send(key(n), format!("{n:04}-{}", "x".repeat(16_384)))?;
        b.receive(t, wire(&a, n)?)?;
    }
    b.flush()?;
    a.checkpoint()?;
    // Begin with a compact profile, so the baseline excludes previous
    // transient redb growth while staging the 20 sends.
    a.compact_metadata()?;
    drop(a);
    #[cfg(feature = "redb-control")]
    let objects = || -> Result<u64> {
        let db = redb::Database::open(&v.path)?;
        Ok(db.begin_read()?.open_table(OBJECTS)?.len()?)
    };
    #[cfg(not(feature = "redb-control"))]
    let objects =
        || -> Result<u64> { Ok(v.open()?.storage.store.view()?.native_hashes()?.len() as u64) };
    let count_before = objects()?;
    let queue = spool(&v.path, 1);
    let extent = queue.metadata()?.len();
    assert!(extent > 20 * 16384);
    let payload = blocks(&v.path)?;
    #[cfg(feature = "redb-control")]
    let size = || -> Result<u64> { Ok(std::fs::metadata(&v.path)?.len()) };
    #[cfg(not(feature = "redb-control"))]
    let size = || -> Result<u64> {
        Ok(v.path.with_added_extension("kgi0").metadata()?.len()
            + v.path.with_added_extension("kgi1").metadata()?.len())
    };
    let start = size()?;
    let mut a = v.open()?;
    let mut proofs = Vec::new();
    for n in 1..=20 {
        let proof = b.receipt(n)?.context("missing receipt")?;
        a.acknowledge(proof.clone())?;
        proofs.push(proof);
    }
    let reads = a.archive_reads().blocks;
    a.checkpoint()?;
    let change = a.last_collection();
    assert_eq!(change.envelopes_retired, 20);
    assert!(change.pages_retired > 0 && change.bytes_retired < 16384);
    assert_eq!(change.outbox_reclaimed, extent);
    assert!(!queue.try_exists()?);
    assert_eq!(change.history_appended, 0);
    assert_eq!(a.archive_reads().blocks, reads);
    let pre_compact = size()?;
    drop(a);
    let mut a = v.open()?;
    assert!(!a.maintenance_due());
    // Retiring a spool file needs no redb vacuum. Exercise the independent
    // idle/space gates with simulated metadata credit on this real database.
    a.storage.store.credit = 256 * 1024;
    assert!(a.maintenance_due());
    let before = blocks(&v.path)?;
    let skip = || Err(std::io::Error::other("unexpected probe"));
    assert_eq!(a.on_idle(Duration::ZERO, false, skip)?, Maintenance::Busy);
    assert_eq!(a.on_idle(QUIET, true, skip)?, Maintenance::Busy);
    assert_eq!(
        a.on_idle(QUIET, false, || Ok(1))?,
        Maintenance::InsufficientSpace
    );
    assert!(a.on_idle(QUIET, false, skip).is_err());
    let Maintenance::Completed {
        bytes_written: written,
    } = a.on_idle(QUIET, false, || fs4::available_space(dir.path()))?
    else {
        bail!("maintenance not performed")
    };
    assert_eq!(blocks(&v.path)?, before);
    assert_eq!(a.on_idle(QUIET, false, skip)?, Maintenance::NotWorthwhile);
    assert_eq!(a.archive_reads().blocks, 0);
    drop(a);
    let count_after = objects()?;
    // One history index page plus the directory and its sorted run.
    assert_eq!((count_before, count_after), (3, 3));
    let after = size()?;
    println!(
        "GC history={} before={} before_compact={} after={} written={} objects={}->{} change={}",
        payload.values().map(Vec::len).sum::<usize>(),
        start,
        pre_compact,
        after,
        written,
        count_before,
        count_after,
        serde_json::to_string(&change)?
    );
    #[cfg(not(feature = "redb-control"))]
    assert!(after < pre_compact);
    assert!(after < start + extent);
    assert_eq!(payload, blocks(&v.path)?);
    let a = v.open()?;
    assert!(!a.maintenance_due());
    assert_eq!(a.debt()?, 0);
    for proof in proofs {
        let n = proof.number;
        assert_eq!(a.lookup(key(n))?, Some((n, proof.event)));
        assert_eq!(a.row(true, n)?, b.row(false, n)?);
        assert!(a.envelope(n)?.is_none());
        assert_eq!(a.committed(n)?, Some(proof));
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn held_worker_allows_sends_acks_and_reopen_across_install() -> Result<()> {
    for fault in [None, Some(Fault::BeforeInstall), Some(Fault::AfterInstall)] {
        let dir = tempdir()?;
        let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
        let t = Instant::now();
        a.send(key(1), "archived".into())?;
        b.receive(t, wire(&a, 1)?)?;
        a.checkpoint()?;
        a.send(key(2), "frozen".into())?;
        b.receive(t, wire(&a, 2)?)?;
        b.flush()?;
        let first = b.receipt(1)?.context("first")?;
        let second = b.receipt(2)?.context("second")?;
        let (release, hold) = std::sync::mpsc::channel();
        a.storage.store.hold = Some(hold);
        assert!(a.begin_checkpoint()?);
        assert!(!a.begin_checkpoint()?);
        assert!(a.compact_metadata().is_err());
        a.acknowledge(first.clone())?;
        a.acknowledge(second.clone())?;
        let id = a.send(key(3), "suffix".into())?;
        assert_eq!(b.receive(t, wire(&a, 3)?)?, id);
        b.send(key(4), "reverse".into())?;
        a.receive(t, wire(&b, 1)?)?;
        a.flush()?;
        assert_eq!(a.debt()?, 1);
        assert_eq!(a.generation(), 1);
        assert!(a.checkpoint_pending());
        release.send(())?;
        let installed = !matches!(fault, Some(Fault::BeforeInstall));
        let fail = fault.is_some();
        a.storage.store.fault = fault;
        assert_eq!(a.finish_checkpoint().is_err(), fail);
        if fail {
            assert!(a.debt().is_err());
        } else {
            assert_eq!(a.debt()?, 1);
            assert_eq!(a.lookup(key(3))?, Some((3, id)));
            assert_eq!(a.committed(2)?, Some(second.clone()));
            assert_eq!(a.row(false, 1)?, b.row(true, 1)?);
        }
        drop(a);
        let mut a = v.open()?;
        assert_eq!(a.generation(), if installed { 2 } else { 1 });
        assert_eq!(a.tail().commits, if installed { 4 } else { 5 });
        assert_eq!(a.archive_reads().bytes, 0);
        assert_eq!(a.row(false, 1)?, b.row(true, 1)?);
        assert_eq!(a.committed(1)?, Some(first));
        assert_eq!(a.committed(2)?, Some(second));
        assert_eq!(a.lookup(key(3))?, Some((3, id)));
        assert_eq!(a.debt()?, 1);
        a.acknowledge(b.receipt(3)?.context("third")?)?;
        a.checkpoint()?;
        let next = a.send(key(5), "next".into())?;
        assert_eq!(b.receive(t, wire(&a, 4)?)?, next);
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn catalog_tracks_committed_frontiers_and_repairs_only_selected_chat() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let account = va.signer.device_id();
    let path = dir.path().join("list");
    let secret = [8; 32];
    let catalog = Catalog::create(&path, account, &secret)?;
    assert!(catalog.attach(&mut b).is_err());
    catalog.attach(&mut a)?;
    let card = |c: &Catalog| -> Result<Card> { c.snapshot()?.page(1)?.pop().context("empty") };
    let now = Instant::now();
    for n in 1..=3 {
        b.send(key(n), format!("incoming {n}"))?;
        a.receive(now, wire(&b, n)?)?;
    }
    assert_eq!(card(&catalog)?.unread(), Some(0));
    a.flush()?;
    assert_eq!(card(&catalog)?.unread(), None);
    a.publish_card()?;
    let original = card(&catalog)?;
    assert_eq!(original.unread(), Some(3));
    assert!(a.mark_read(Frontier::default()).is_err());
    a.mark_read(a.frontier()?)?;
    assert_eq!(card(&catalog)?.unread(), Some(0));
    a.checkpoint()?;
    let event = a.send(key(1), "first outgoing".into())?;
    // Process loss before catalog publication. Owner is authoritative.
    drop((a, catalog));
    assert!(Catalog::open(&path, account, &[9; 32]).is_err());
    let catalog = Catalog::open(&path, account, &secret)?;
    let stale = card(&catalog)?;
    assert!(stale.needs_refresh);
    assert_eq!(stale.unread(), None);
    assert_eq!(stale.outgoing.number, 0);
    let mut a = va.open()?;
    catalog.attach(&mut a)?;
    let fresh = card(&catalog)?;
    assert_eq!(fresh.outgoing.event, Some(event));
    assert_eq!(fresh.outstanding, 1);
    assert_eq!(fresh.unread(), Some(0));
    assert_eq!(fresh.incoming, original.incoming);
    assert_eq!(a.archive_reads().bytes, 0);
    b.receive(now, wire(&a, 1)?)?;
    b.flush()?;
    a.acknowledge(b.receipt(1)?.context("missing")?)?;
    a.shutdown()?;
    assert_eq!(card(&catalog)?.outstanding, 0);
    assert_eq!(card(&catalog)?.unread(), Some(0));
    Ok(())
}

#[test]
#[ignore = "scale"]
fn selective_retirement_is_atomic_across_index_branches() -> Result<()> {
    #[cfg(feature = "redb-control")]
    use redb::{ReadableDatabase, ReadableTable};
    use std::collections::BTreeSet;
    let dir = tempdir()?;
    let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let now = Instant::now();
    for n in 1..=80 {
        a.send(key(n), format!("line {n}"))?;
        b.receive(now, wire(&a, n)?)?;
    }
    b.flush()?;
    a.checkpoint()?;
    drop(a);
    #[cfg(feature = "redb-control")]
    let objects = || -> Result<BTreeSet<Vec<u8>>> {
        let db = redb::Database::open(&v.path)?;
        let tx = db.begin_read()?;
        let table = tx.open_table(OBJECTS)?;
        let mut keys = BTreeSet::new();
        for row in table.iter()? {
            let (k, v) = row?;
            ensure!(
                k.value() == blake3::hash(v.value()).as_bytes(),
                "broken object"
            );
            keys.insert(k.value().to_vec());
        }
        Ok(keys)
    };
    #[cfg(not(feature = "redb-control"))]
    let objects =
        || -> Result<BTreeSet<Vec<u8>>> { v.open()?.storage.store.view()?.native_hashes() };
    let original = objects()?;
    let sealed = std::fs::read(spool(&v.path, 1))?;
    let bytes = std::fs::read(sidecar(&v.path))?;
    let mut a = v.open()?;
    let waiting = wire(&a, 2)?;
    let proof = b.receipt(1)?.context("missing receipt")?;
    a.acknowledge(proof.clone())?;
    a.storage.store.fault = Some(Fault::BeforeInstall);
    assert!(a.checkpoint().is_err());
    drop(a);
    assert_eq!(objects()?, original);
    let mut a = v.open()?;
    assert_eq!(a.committed(1)?, Some(proof.clone()));
    assert_eq!(a.debt()?, 79);
    a.storage.store.fault = Some(Fault::AfterInstall);
    assert!(a.checkpoint().is_err());
    drop(a);
    let after = objects()?;
    // The bitmap and proof change together. Sibling envelopes stay in place.
    let retired = original.difference(&after).count();
    let reused = original.intersection(&after).count();
    println!(
        "SELECTIVE old={} retired={retired} reused={reused} current={}",
        original.len(),
        after.len()
    );
    assert_eq!((reused, retired), (2, 1));
    assert_eq!(std::fs::read(spool(&v.path, 1))?, sealed);
    assert_eq!(bytes, std::fs::read(sidecar(&v.path))?);
    let a = v.open()?;
    assert_eq!(a.generation(), 2);
    assert_eq!(a.tail().commits, 0);
    assert_eq!(a.committed(1)?, Some(proof));
    assert_eq!(wire(&a, 2)?, waiting);
    assert!(a.envelope(1)?.is_none());
    assert_eq!(
        a.resume_after(b.frontier()?, 0)?,
        (2..=80).map(|n| (n, true)).collect::<Vec<_>>()
    );
    for n in 1..=80 {
        let row = a.row(true, n)?;
        assert_eq!(a.lookup(key(n))?, Some((n, row.1)));
        assert_eq!(row, b.row(false, n)?);
    }
    Ok(())
}
#[test]
#[ignore = "integration"]
fn local_body_removal_replaces_only_the_affected_block() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let t = Instant::now();
    for n in 1..=12 {
        a.send(key(n), format!("{n:04}-{}", "x".repeat(9995)))?;
        b.receive(t, wire(&a, n)?)?;
    }
    let old_wire = wire(&a, 5)?;
    let event = a.row(true, 5)?.1;
    b.flush()?;
    b.checkpoint()?;
    let before = blocks(&vb.path)?;
    assert_eq!(before.len(), 4);
    let bytes = |data: &std::collections::BTreeMap<PathBuf, Vec<u8>>| {
        data.values().map(Vec::len).sum::<usize>()
    };
    let stats = b.write_meter()?;
    let written = stats.snapshot()[1].bytes;
    assert!(b.delete_local(false, 5, [0; 32]).is_err());
    assert_eq!(stats.snapshot()[1].bytes, written);
    assert!(b.delete_local(false, 5, event)?);
    let change = b.last_collection();
    assert_eq!(stats.snapshot()[1].bytes - written, change.history_appended);
    let after = blocks(&vb.path)?;
    assert_eq!(after.len(), 4);
    let unchanged = before
        .iter()
        .filter(|(p, body)| after.get(*p) == Some(*body))
        .count();
    assert_eq!(unchanged, 3);
    assert_eq!(
        (bytes(&before) - bytes(&after)) as u64,
        change.history_retired - change.history_appended
    );
    assert!(bytes(&before) - bytes(&after) >= 10_000);
    println!(
        "DELETE before={} after={} unchanged={unchanged} retired={} appended={}",
        bytes(&before),
        bytes(&after),
        change.history_retired,
        change.history_appended
    );
    assert!(!b.delete_local(false, 5, event)?);
    drop(b);
    let mut b = vb.open()?;
    let last = b.frontier()?;
    assert_eq!(b.receive(t, old_wire.clone())?, event);
    assert!(b.row(false, 5).is_err());
    let visible = b.history_before(false, None, 12)?;
    assert_eq!(
        visible.iter().map(|r| r.0.number).collect::<Vec<_>>(),
        (1..=12).filter(|n| *n != 5).collect::<Vec<_>>()
    );
    assert_eq!(b.frontier()?, last);
    // A local delete while delivery is pending must preserve the exact send.
    assert!(a.delete_local(true, 5, event)?);
    drop(a);
    let mut a = va.open()?;
    assert_eq!(wire(&a, 5)?, old_wire);
    assert_eq!(a.lookup(key(5))?, Some((5, event)));
    assert!(a.send(key(5), "again".into()).is_err());
    let proof = b.receipt(5)?.context("missing proof")?;
    a.acknowledge(proof.clone())?;
    assert_eq!(a.committed(5)?, Some(proof));
    assert_eq!(a.debt()?, 11);
    assert!(b.delete_local(false, 12, last.event.context("missing last")?)?);
    let successor = a.send(key(13), "next".into())?;
    assert_eq!(b.receive(t, wire(&a, 13)?)?, successor);
    b.flush()?;
    assert_eq!(b.row(false, 13)?.0.previous, last.event);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn local_body_removal_crash_resolves_from_the_installed_root() -> Result<()> {
    for installed in [false, true] {
        let dir = tempdir()?;
        let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
        let id = a.send(key(1), "do not resurrect".into())?;
        a.checkpoint()?;
        a.storage.store.fault = Some(if installed {
            Fault::AfterInstall
        } else {
            Fault::BeforeInstall
        });
        assert!(a.delete_local(true, 1, id).is_err());
        assert!(a.lookup(key(1)).is_err());
        drop(a);
        assert_eq!(blocks(&v.path)?.len(), 2);
        let view = Timeline::open(&v.path, v.profile(), v.scope)?;
        assert_eq!(view.history_before(true, None, 5)?.is_empty(), installed);
        drop(view);
        assert_eq!(blocks(&v.path)?.len(), 2);
        let mut a = v.open()?;
        assert_eq!(blocks(&v.path)?.len(), 1);
        assert_eq!(a.row(true, 1).is_err(), installed);
        assert_eq!(a.lookup(key(1))?, Some((1, id)));
        assert_eq!(a.delete_local(true, 1, id)?, !installed);
        assert_eq!(blocks(&v.path)?.len(), 1);
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn segmented_footer_and_growing_suffix_fail_closed() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let t = Instant::now();
    a.send(key(1), "first private message".into())?;
    b.receive(t, wire(&a, 1)?)?;
    b.storage.store.fault = Some(Fault::BeforeSync);
    assert!(b.flush().is_err());
    assert!(b.receipt(1).is_err());
    drop(b);
    let b = vb.open()?;
    a.acknowledge(b.receipt(1)?.context("missing durable proof")?)?;
    a.checkpoint()?;
    let id = a.send(key(2), "a private message in the active journal".into())?;
    drop(a);
    let mut name = v.path.as_os_str().to_owned();
    name.push(".kgj1");
    let file = PathBuf::from(name);
    let data = std::fs::read(&file)?;
    let text = b"a private message in the active journal";
    assert!(!data.windows(text.len()).any(|x| x == text));
    let mut bad_frame = data.clone();
    bad_frame[28] ^= 1;
    let mut bad_tip = data.clone();
    let last = data.len() - 1;
    bad_tip[last] ^= 1;
    for invalid in [&data[..3], &data[..last], &bad_frame[..], &bad_tip[..]] {
        std::fs::write(&file, invalid)?;
        assert!(v.open().is_err());
        assert_eq!(std::fs::read(&file)?, invalid);
    }
    std::fs::write(&file, &data)?;
    let mut a = v.open()?;
    assert_eq!(a.lookup(key(2))?, Some((2, id)));
    // A valid concurrent suffix survives transfer with the same event.
    let (release, hold) = std::sync::mpsc::channel();
    a.storage.store.hold = Some(hold);
    assert!(a.begin_checkpoint()?);
    let next = a.send(key(3), "suffix".into())?;
    release.send(())?;
    a.finish_checkpoint()?;
    drop(a);
    let a = v.open()?;
    assert_eq!(a.lookup(key(3))?, Some((3, next)));
    Ok(())
}

#[test]
#[ignore = "integration"]
fn ack_group_preflight_overlap_cut_and_lost_result() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let t = Instant::now();
    for n in 1..=8 {
        a.send(key(n), format!("note {n}"))?;
        b.receive(t, wire(&a, n)?)?;
        if n == 3 {
            a.checkpoint()?;
            b.flush()?;
        }
    }
    assert!(b.receipts(1, 4).is_err());
    b.flush()?;
    b.checkpoint()?;
    let reads = b.archive_reads().blocks;
    let all = b.receipts(1, 8)?;
    assert_eq!(b.archive_reads().blocks - reads, 1);
    assert!(b.receipts(0, 8).is_err() && b.receipts(2, 1).is_err());
    let stats = a.stats();
    let meter = a.write_meter()?;
    let before = meter.snapshot()[2];
    for pos in [0, 7] {
        let mut bad = all.clone();
        bad[pos].signature[0] ^= 1;
        assert!(a.acknowledge_batch(&bad).is_err());
    }
    assert!(
        a.acknowledge_batch(&[
            all[0].clone(),
            Receipt {
                number: 1,
                ..all[1].clone()
            }
        ])
        .is_err()
    );
    assert!(a.acknowledge_batch(&[]).is_err());
    assert!(
        a.acknowledge_batch(&vec![all[0].clone(); MAX_ITEMS + 1])
            .is_err()
    );
    assert_eq!(a.stats(), stats);
    assert_eq!(a.debt()?, 8);
    assert_eq!(meter.snapshot()[2].bytes, before.bytes);
    let (release, hold) = std::sync::mpsc::channel();
    a.storage.store.hold = Some(hold);
    assert!(a.begin_checkpoint()?);
    let next = a.send(key(9), "after freeze".into())?;
    b.receive(t, wire(&a, 9)?)?;
    b.flush()?;
    let nine = b.receipt(9)?.context("missing receipt")?;
    assert_eq!(nine.event, next);
    a.acknowledge_batch(&[all[3].clone(), all[0].clone(), nine.clone(), all[3].clone()])?;
    assert_eq!(a.debt()?, 6);
    assert_eq!(meter.snapshot()[2].syncs, before.syncs + 2);
    release.send(())?;
    a.finish_checkpoint()?;
    drop(a);
    let mut a = v.open()?;
    assert_eq!(a.debt()?, 6);
    assert_eq!(a.tail().commits, 2);
    assert_eq!(a.archive_reads().blocks, 0);
    assert_eq!(a.committed(9)?, Some(nine));
    a.storage.store.fault = Some(Fault::AfterSync);
    assert!(a.acknowledge_batch(&all).is_err());
    assert!(a.debt().is_err());
    drop(a);
    let mut a = v.open()?;
    assert_eq!(a.tail().commits, 3);
    assert_eq!(a.debt()?, 0);
    a.checkpoint()?;
    let e = all[3].event;
    assert!(a.delete_local(true, 4, e)?);
    drop(a);
    let mut a = v.open()?;
    let before = a.stats();
    let reads = a.archive_reads().blocks;
    a.acknowledge_batch(&all)?;
    assert_eq!(a.archive_reads().blocks - reads, 2);
    assert_eq!(a.stats(), before);
    for proof in all {
        assert_eq!(a.committed(proof.number)?, Some(proof));
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn ready_group_preflight_lost_reply_and_mixed_retries() -> Result<()> {
    for fault in [Fault::BeforeWrite, Fault::AfterSync] {
        let dir = tempdir()?;
        let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
        let t = Instant::now();
        b.send(key(1), "from B".into())?;
        a.receive(t, wire(&b, 1)?)?;
        let ready = || {
            (1..=16)
                .map(|k| (key(k), k.to_string()))
                .collect::<Vec<_>>()
        };
        let mut repeated = ready();
        repeated[13].0 = key(1);
        assert!(a.send_ready(repeated).is_err());
        assert!(a.send_ready(vec![]).is_err());
        assert!(
            a.send_ready((1..=17).map(|n| (key(n), "z".into())).collect())
                .is_err()
        );
        assert!(
            a.send_ready((1..=3).map(|n| (key(n), "x".repeat(MAX_TEXT))).collect())
                .is_err()
        );
        assert_eq!((a.pending_count(), a.debt()?), (1, 0));
        let durable = matches!(fault, Fault::AfterSync);
        let meter = a.write_meter()?;
        let before = meter.snapshot()[2];
        a.storage.store.fault = Some(fault);
        assert!(a.send_ready(ready()).is_err());
        assert!(a.lookup(key(1)).is_err());
        assert_eq!(meter.snapshot()[2].syncs - before.syncs, u64::from(durable));
        drop(a);
        let mut a = v.open()?;
        assert_eq!(a.debt()?, if durable { 16 } else { 0 });
        assert_eq!(a.receipt(1)?.is_some(), durable);
        if !durable {
            a.receive(t, wire(&b, 1)?)?;
        }
        let meter = a.write_meter()?;
        let before = meter.snapshot()[2];
        let ids = a.send_ready(ready())?;
        assert_eq!(a.send_ready(ready())?, ids);
        assert!(
            a.send_ready(vec![(key(17), "new".into()), (key(4), "conflict".into())])
                .is_err()
        );
        assert!(a.lookup(key(17))?.is_none());
        assert_eq!(
            meter.snapshot()[2].syncs - before.syncs,
            u64::from(!durable)
        );
        let more = a.send_ready(vec![
            (key(9), "9".into()),
            (key(17), "new".into()),
            (key(3), "3".into()),
        ])?;
        assert_eq!((more[0], more[2]), (ids[8], ids[2]));
        assert_eq!(a.debt()?, 17);
        for n in 1..=17 {
            let got = b.receive(t, wire(&a, n)?)?;
            assert_eq!(a.lookup(key(n))?, Some((n, got)));
        }
        b.flush()?;
        a.acknowledge_batch(&b.receipts(1, 17)?)?;
        assert_eq!(a.debt()?, 0);
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn spool_integrity_final_retirement_and_unrelated_files() -> Result<()> {
    for installed in [false, true] {
        let dir = tempdir()?;
        let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
        let t = Instant::now();
        let other = v.path.with_added_extension("0000000000000001.kgw");
        std::fs::write(&other, b"unrelated")?;
        for n in 1..=2 {
            a.send(key(n), n.to_string())?;
            b.receive(t, wire(&a, n)?)?;
            a.checkpoint()?;
        }
        b.flush()?;
        let expected = wire(&a, 1)?;
        let q = spool(&v.path, 1);
        let bytes = std::fs::read(&q)?;
        let mut bad = bytes.clone();
        bad[44] ^= 1;
        std::fs::write(&q, bad)?;
        assert!(a.envelope(1).is_err());
        std::fs::write(&q, std::fs::read(spool(&v.path, 2))?)?;
        assert!(a.envelope(1).is_err());
        std::fs::write(&q, bytes)?;
        assert_eq!(wire(&a, 1)?, expected);
        a.acknowledge_batch(&b.receipts(1, 2)?)?;
        a.storage.store.fault = Some(if installed {
            Fault::AfterInstall
        } else {
            Fault::BeforeInstall
        });
        assert!(a.checkpoint().is_err());
        drop(a);
        assert!(q.try_exists()?);
        let mut a = v.open()?;
        assert_eq!(q.try_exists()?, !installed);
        assert_eq!(a.debt()?, 0);
        a.checkpoint()?;
        assert!(!q.try_exists()? && !spool(&v.path, 2).try_exists()?);
        assert_eq!(std::fs::read(&other)?, b"unrelated");
        assert_eq!(a.committed(1)?, b.receipt(1)?);
        assert_eq!(a.committed(2)?, b.receipt(2)?);
    }
    Ok(())
}

#[test]
#[ignore = "scale"]
fn immutable_runs_split_and_exact_retry_after_reopen() -> Result<()> {
    let dir = tempdir()?;
    let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
    let mut ids = Vec::new();
    let mut old = None;
    for start in (1..=2048).step_by(16) {
        ids.extend(
            a.send_ready(
                (start..start + 16)
                    .map(|n| (key(n), n.to_string()))
                    .collect(),
            )?,
        );
        if (start + 15) % 256 == 0 {
            a.checkpoint()?;
            let change = a.last_collection();
            if start == 241 {
                old = Some(std::fs::read(sidecar(&v.path))?);
            } else if start + 15 != 1280 {
                assert_eq!(change.pages_retired, 2); // page + directory, no old sorted run
                assert!(change.request_runs < 6000);
                assert_eq!(change.run_merges, 0);
            } else {
                assert_eq!(change.pages_retired, 6); // page, directory and four runs
                assert!(change.request_runs > 18000);
                assert_eq!((change.root_merges, change.run_merges), (1, 1));
            }
        }
    }
    drop(a);
    let mut a = v.open()?;
    assert_eq!(a.archive_reads().bytes, 0);
    assert_eq!(old, Some(std::fs::read(sidecar(&v.path))?));
    let before = a.tail();
    for (i, &id) in ids.iter().enumerate() {
        let n = i as u64 + 1;
        assert_eq!(a.lookup(key(n))?, Some((n, id)));
    }
    let reads = a.archive_reads();
    assert_eq!(reads.blocks, 2048);
    assert_eq!(reads.block_expansions, 8);
    for n in [1, 2, 3, 4, 256, 257, 1024, 1280] {
        assert_eq!(a.send(key(n), n.to_string())?, ids[n as usize - 1]);
        assert!(a.send(key(n), "different".into()).is_err());
    }
    assert_eq!(a.tail(), before);
    assert_eq!(a.debt()?, 2048);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn interrupted_journal_extension_is_not_a_commit() -> Result<()> {
    for length in [1, 43, 44, 45, 129, usize::MAX] {
        let dir = tempdir()?;
        let [(v, mut a), (_, mut b)] = pair(dir.path(), Engine::Segmented)?;
        let first = a.send(key(1), "first".into())?;
        let original = wire(&a, 1)?;
        if length % 2 == 1 {
            a.checkpoint()?;
        }
        let path = v
            .path
            .with_added_extension(format!("kgj{}", a.generation() & 1));
        drop(a);
        let base = std::fs::read(&path)?;
        let mut a = v.open()?;
        let batch = || vec![(key(2), "two".to_owned()), (key(3), "three".to_owned())];
        a.storage.store.fault = Some(Fault::InterruptedExtension(length));
        assert!(a.send_ready(batch()).is_err());
        assert!(a.envelope(2).is_err());
        drop(a);
        let interrupted = std::fs::read(&path)?;
        assert!(interrupted.starts_with(&base));
        assert!(interrupted.len() > base.len());
        let preview = Timeline::open(&v.path, v.profile(), v.scope)?;
        assert_eq!(preview.history_before(true, None, 5)?.len(), 1);
        drop(preview);
        assert_eq!(std::fs::read(&path)?, interrupted);
        // Even a single changed byte in the publication marker is ambiguous.
        let mut torn = interrupted.clone();
        torn[base.len() - 1] ^= 1;
        std::fs::write(&path, &torn)?;
        assert!(v.open().is_err());
        assert_eq!(std::fs::read(&path)?, torn);
        std::fs::write(&path, &interrupted)?;
        let a = v.open()?;
        assert_eq!(
            a.opening().unpublished_bytes,
            (interrupted.len() - base.len()) as u64
        );
        drop(a);
        assert_eq!(std::fs::read(&path)?, base);
        let mut a = v.open()?;
        assert_eq!(a.lookup(key(1))?, Some((1, first)));
        assert_eq!(wire(&a, 1)?, original);
        assert!(a.lookup(key(2))?.is_none() && a.lookup(key(3))?.is_none());
        let ids = a.send_ready(batch())?;
        let originals = [wire(&a, 2)?, wire(&a, 3)?];
        drop(a);
        let mut a = v.open()?;
        assert_eq!(a.opening().unpublished_bytes, 0);
        assert_eq!(a.send_ready(batch())?, ids);
        assert_eq!([wire(&a, 2)?, wire(&a, 3)?], originals);
        for n in 1..=3 {
            let got = b.receive(Instant::now(), wire(&a, n)?)?;
            assert_eq!(a.lookup(key(n))?, Some((n, got)));
        }
        b.flush()?;
        a.acknowledge_batch(&b.receipts(1, 3)?)?;
        assert_eq!(a.debt()?, 0);
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn interrupted_journal_receive_and_proof_require_replay() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let first = a.send(key(1), "first".into())?;
    let payload = wire(&a, 1)?;
    let t = Instant::now();
    assert_eq!(b.receive(t, payload.clone())?, first);
    b.storage.store.fault = Some(Fault::InterruptedExtension(35));
    assert!(b.flush().is_err());
    assert!(b.receipt(1).is_err());
    drop(b);
    let mut b = vb.open()?;
    assert_eq!(b.opening().unpublished_bytes, 35);
    assert_eq!(b.frontier()?, Frontier::default());
    assert!(b.receipt(1)?.is_none());
    assert_eq!(b.receive(t, payload.clone())?, first);
    b.flush()?;
    let proof = b.receipt(1)?.context("missing receipt")?;
    a.storage.store.fault = Some(Fault::InterruptedExtension(usize::MAX));
    assert!(a.acknowledge(proof.clone()).is_err());
    drop(a);
    let mut a = va.open()?;
    assert!(a.opening().unpublished_bytes > 0);
    assert_eq!(a.debt()?, 1);
    assert_eq!(wire(&a, 1)?, payload);
    a.acknowledge(proof.clone())?;
    drop(a);
    let a = va.open()?;
    assert_eq!(a.committed(1)?, Some(proof));
    assert_eq!(a.debt()?, 0);
    Ok(())
}
