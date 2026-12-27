use super::*;
mod joint;
use std::sync::Arc;

fn dialog(signer: &DeviceIdentity, peer: DeviceId, key: u8) -> Profile {
    Profile {
        signer: DeviceIdentity::from_secret_bytes(signer.secret_bytes()),
        peer,
        storage_key: Zeroizing::new([key; 32]),
    }
}

#[test]
#[ignore = "scale"]
fn shared_profile_separate_owners_promote_and_recover() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let a = DeviceIdentity::generate()?;
    let b = DeviceIdentity::generate()?;
    let c = DeviceIdentity::generate()?;
    let target = || dialog(&a, b.device_id(), 7);
    let sibling = || dialog(&a, c.device_id(), 7);
    let db = Catalog::create(&path, a.device_id(), &[7; 32])?;
    let [ab, ba] = sessions()?;
    let [ac, ca] = sessions()?;
    let mut left = db.create_dialog(target(), ab)?;
    let mut right = db.create_dialog(sibling(), ac)?;
    let mut bob = Owner::create(
        &dir.path().join("bob"),
        Engine::Journal,
        dialog(&b, a.device_id(), 8),
        ba,
    )?;
    let mut charlie = Owner::create(
        &dir.path().join("charlie"),
        Engine::Journal,
        dialog(&c, a.device_id(), 9),
        ca,
    )?;
    let (x, y) = (left.scope(), right.scope());
    assert_ne!(x, y);
    assert!(Arc::ptr_eq(
        &left.storage.store.counts,
        &right.storage.store.counts
    ));
    assert_eq!(left.write_meter()?.snapshot()[3].bytes, 0);
    assert!(db.open_dialog(target(), x).is_err());
    assert!(db.timeline(sibling(), y).is_err());
    assert!(db.open_dialog(dialog(&a, b.device_id(), 8), x).is_err());
    assert!(db.open_dialog(dialog(&c, b.device_id(), 7), x).is_err());
    #[cfg(feature = "redb-control")]
    assert!(left.compact_metadata().is_err());
    #[cfg(not(feature = "redb-control"))]
    left.compact_metadata()?;
    let t = Instant::now();
    let ex = left.send([1; 16], "same request, Bob".into())?;
    let ey = right.send([1; 16], "same request, Charlie".into())?;
    assert_eq!(bob.receive(t, wire(&left, 1)?)?, ex);
    assert_eq!(charlie.receive(t, wire(&right, 1)?)?, ey);
    bob.flush()?;
    charlie.flush()?;
    let (release, hold) = std::sync::mpsc::channel();
    left.storage.store.hold = Some(hold);
    assert!(left.begin_checkpoint()?);
    right.checkpoint()?;
    let wrong = charlie.receipts(1, 1)?;
    assert!(left.acknowledge_batch(&wrong).is_err());
    right.acknowledge_batch(&wrong)?;
    right.checkpoint()?;
    #[cfg(feature = "redb-control")]
    assert!(right.last_collection().inline_bytes > 0);
    #[cfg(not(feature = "redb-control"))]
    assert!(right.last_collection().paged_values > 0);
    release.send(())?;
    left.finish_checkpoint()?;
    #[cfg(feature = "redb-control")]
    assert!(left.last_collection().inline_bytes > 0);
    #[cfg(not(feature = "redb-control"))]
    assert!(left.last_collection().paged_values > 0);
    let saved = wire(&left, 1)?;
    left.send([2; 16], "X".repeat(12_000))?;
    let wire2 = wire(&left, 2)?;
    // A large unconfirmed envelope no longer fills the inline database.
    // Drive promotion with real index entries and proofs while keeping two
    // older envelopes live across both installation faults.
    bob.receive(t, wire2.clone())?;
    for first in (3u8..=98).step_by(16) {
        left.send_ready(
            (first..first + 16)
                .map(|k| ([k; 16], k.to_string()))
                .collect(),
        )?;
        for n in first..first + 16 {
            bob.receive(t, wire(&left, u64::from(n))?)?;
        }
    }
    bob.flush()?;
    left.acknowledge_batch(&bob.receipts(3, 98)?)?;
    left.storage.store.fault = Some(Fault::BeforeInstall);
    assert!(left.checkpoint().is_err());
    drop(left);
    assert_eq!(right.lookup([1; 16])?, Some((1, ey)));
    let mut left = db.open_dialog(target(), x)?;
    assert_eq!(left.generation(), 1);
    assert!(
        left.storage
            .store
            .archive
            .as_ref()
            .is_some_and(|a| a.inline.is_some() == cfg!(feature = "redb-control"))
    );
    assert_eq!(wire(&left, 1)?, saved);
    assert_eq!(wire(&left, 2)?, wire2);
    left.storage.store.fault = Some(Fault::AfterInstall);
    assert!(left.checkpoint().is_err());
    drop(left);
    let mut left = db.open_dialog(target(), x)?;
    assert_eq!(left.generation(), 2);
    assert!(
        left.storage
            .store
            .archive
            .as_ref()
            .is_some_and(|a| a.inline.is_none())
    );
    assert_eq!(wire(&left, 2)?, wire2);
    assert_eq!(left.committed(98)?, bob.receipt(98)?);
    let receipts = bob.receipts(1, 2)?;
    left.acknowledge_batch(&receipts)?;
    left.checkpoint()?;
    assert_eq!(left.last_collection().envelopes_retired, 2);
    assert!(left.delete_local(true, 1, ex)?);
    assert_eq!(right.row(true, 1)?.1, ey);
    left.shutdown()?;
    right.shutdown()?;
    drop((left, right, db));
    let db = Catalog::open(&path, a.device_id(), &[7; 32])?;
    assert!(db.open_dialog(target(), y).is_err());
    assert!(db.open_dialog(sibling(), x).is_err());
    let preview = db.timeline(target(), x)?;
    assert_eq!(preview.history_before(true, None, 100)?.len(), 97);
    assert!(db.open_dialog(target(), x).is_err());
    drop(preview);
    let mut left = db.open_dialog(target(), x)?;
    let snapshot = db.snapshot()?;
    #[cfg(feature = "redb-control")]
    assert!(left.compact_metadata().is_err());
    #[cfg(not(feature = "redb-control"))]
    left.compact_metadata()?;
    drop(snapshot);
    left.compact_metadata()?;
    let right = db.open_dialog(sibling(), y)?;
    assert_eq!(left.lookup([1; 16])?, Some((1, ex)));
    assert!(left.row(true, 1).is_err());
    assert_eq!(right.lookup([1; 16])?, Some((1, ey)));
    assert_eq!(right.committed(1)?, Some(wrong[0].clone()));
    assert_eq!(left.committed(1)?, Some(receipts[0].clone()));
    assert_eq!(left.committed(2)?, Some(receipts[1].clone()));
    assert_eq!(left.debt()? + right.debt()?, 0);
    assert_eq!(db.snapshot()?.remaining(), 2);
    Ok(())
}

#[test]
#[ignore = "scale"]
fn shared_profile_many_dialogs_one_database() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let a = DeviceIdentity::generate()?;
    let db = Catalog::create(&path, a.device_id(), &[7; 32])?;
    let mut cases = Vec::new();
    for n in 1..=16 {
        let peer = DeviceIdentity::generate()?.device_id();
        let [session, _] = sessions()?;
        let mut chat = db.create_dialog(dialog(&a, peer, 7), session)?;
        let text = format!("one message in dialog {n}");
        let event = chat.send([1; 16], text.clone())?;
        chat.checkpoint()?;
        chat.shutdown()?;
        cases.push((peer, chat.scope(), event, text));
    }
    drop(db);
    let top = std::fs::read_dir(dir.path())?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(
        top.len(),
        if cfg!(feature = "redb-control") { 2 } else { 3 }
    );
    #[cfg(feature = "redb-control")]
    let native_files = 0;
    #[cfg(not(feature = "redb-control"))]
    let mut native_files = 0;
    let mut bytes = 0;
    let mut journals = 0;
    let mut profile_logs = 0;
    let mut blocks = 0;
    let mut segments = 0;
    for entry in std::fs::read_dir(path.with_added_extension("chats"))? {
        let object = entry?.path();
        if object.is_file() {
            if matches!(
                object.file_name().and_then(|n| n.to_str()),
                Some("active.kgp0" | "active.kgp1")
            ) {
                bytes += object.metadata()?.len();
                profile_logs += 1;
                continue;
            }
            #[cfg(not(feature = "redb-control"))]
            if matches!(
                object.extension().and_then(|x| x.to_str()),
                Some("kgi0" | "kgi1") | None
            ) {
                bytes += object.metadata()?.len();
                native_files += 1;
                continue;
            }
            assert!(matches!(
                object.extension().and_then(|x| x.to_str()),
                Some("kgj0" | "kgj1")
            ));
            bytes += object.metadata()?.len();
            journals += 1;
        } else {
            for block in std::fs::read_dir(object)? {
                let block = block?;
                bytes += block.metadata()?.len();
                match block.path().extension().and_then(|s| s.to_str()) {
                    Some("block") => blocks += 1,
                    Some("kgw") => segments += 1,
                    _ => anyhow::bail!("unexpected sidecar"),
                }
            }
        }
    }
    assert_eq!((journals, blocks, segments), (32, 16, 16));
    assert_eq!(
        (profile_logs, native_files),
        if cfg!(feature = "redb-control") {
            (2, 0)
        } else {
            (0, 48)
        }
    );
    let size = path.metadata()?.len();
    println!(
        "SHARED dialogs=16 database={size} sidecars={bytes} total={}",
        size + bytes
    );
    let db = Catalog::open(&path, a.device_id(), &[7; 32])?;
    assert_eq!(db.snapshot()?.page(20)?.len(), 16);
    for (peer, scope, event, text) in cases.into_iter().rev() {
        let chat = db.open_dialog(dialog(&a, peer, 7), scope)?;
        assert_eq!(chat.archive_reads().bytes, 0);
        assert_eq!(chat.debt()?, 1);
        assert_eq!(chat.lookup([1; 16])?, Some((1, event)));
        assert_eq!(chat.row(true, 1)?.0.text, text);
    }
    Ok(())
}
