use super::*;

fn send(owner: &mut Owner, n: u8) -> Ready<'_, experimental::Backend> {
    Ready {
        owner,
        outgoing: vec![([n; 16], format!("shared {n}"))],
    }
}

#[test]
#[ignore = "integration"]
fn shared_ready_atomic_unknown_and_independent_replay() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let a = DeviceIdentity::generate()?;
    let b = DeviceIdentity::generate()?;
    let c = DeviceIdentity::generate()?;
    let ab = || dialog(&a, b.device_id(), 7);
    let ac = || dialog(&a, c.device_id(), 7);
    let db = Catalog::create(&path, a.device_id(), &[7; 32])?;
    let [al, br] = sessions()?;
    let [ar, cr] = sessions()?;
    let mut x = db.create_dialog(ab(), al)?;
    let mut y = db.create_dialog(ac(), ar)?;
    let scopes = [x.scope(), y.scope()];
    let mut bob = Owner::create(
        &dir.path().join("b"),
        Engine::Journal,
        dialog(&b, a.device_id(), 8),
        br,
    )?;
    let mut charlie = Owner::create(
        &dir.path().join("c"),
        Engine::Journal,
        dialog(&c, a.device_id(), 9),
        cr,
    )?;
    let other = Catalog::create(&dir.path().join("other"), a.device_id(), &[7; 32])?;
    assert!(
        other
            .commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])
            .is_err()
    );
    y.storage.store.fault = Some(Fault::BeforeSync);
    assert!(
        db.commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])
            .is_err()
    );
    assert!(x.debt().is_err() && y.debt().is_err());
    drop((x, y));
    let mut x = db.open_dialog(ab(), scopes[0])?;
    let mut y = db.open_dialog(ac(), scopes[1])?;
    assert_eq!((x.debt()?, y.debt()?), (0, 0));
    x.storage.store.fault = Some(Fault::AfterSync);
    assert!(
        db.commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])
            .is_err()
    );
    assert!(x.envelope(1).is_err() && y.envelope(1).is_err());
    drop((x, y, db));
    let db = Catalog::open(&path, a.device_id(), &[7; 32])?;
    assert!(db.snapshot()?.page(4)?.iter().all(|c| c.needs_refresh));
    let mut x = db.open_dialog(ab(), scopes[0])?;
    let mut y = db.open_dialog(ac(), scopes[1])?;
    let before = x.write_meter()?.snapshot()[0];
    let ids = db.commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])?;
    assert_eq!(before.bytes, x.write_meter()?.snapshot()[0].bytes);
    assert_ne!(ids[0], ids[1]);
    let mut conflict = send(&mut y, 1);
    conflict.outgoing[0].1.push('!');
    assert!(db.commit_ready(vec![send(&mut x, 2), conflict]).is_err());
    assert!(x.lookup([2; 16])?.is_none());
    x.send([2; 16], "ordinary".into())?;
    db.commit_ready(vec![send(&mut x, 3), send(&mut y, 2)])?;
    let (release, hold) = std::sync::mpsc::channel();
    x.storage.store.hold = Some(hold);
    x.begin_checkpoint()?;
    db.commit_ready(vec![send(&mut x, 4), send(&mut y, 3)])?;
    release.send(())?;
    x.finish_checkpoint()?;
    y.send([4; 16], "ordinary".into())?;
    let wires = (1..=4)
        .map(|n| Ok((wire(&x, n)?, wire(&y, n)?)))
        .collect::<Result<Vec<_>>>()?;
    drop((x, y, db));
    let db = Catalog::open(&path, a.device_id(), &[7; 32])?;
    let mut x = db.open_dialog(ab(), scopes[0])?;
    let mut y = db.open_dialog(ac(), scopes[1])?;
    for (i, (left, right)) in wires.into_iter().enumerate() {
        let n = i as u64 + 1;
        assert_eq!(wire(&x, n)?, left);
        assert_eq!(wire(&y, n)?, right);
        bob.receive(Instant::now(), left)?;
        charlie.receive(Instant::now(), right)?;
    }
    bob.flush()?;
    charlie.flush()?;
    x.acknowledge_range(bob.range_receipt(1, 4)?)?;
    y.acknowledge_range(charlie.range_receipt(1, 4)?)?;
    let mut got = Vec::new();
    for (peer, owner) in [(&mut bob, &mut x), (&mut charlie, &mut y)] {
        got.push(peer.send([9; 16], "return".into())?);
        owner.receive(Instant::now(), wire(peer, 1)?)?;
        assert!(owner.range_receipt(1, 1).is_err());
    }
    db.commit_ready(vec![
        Ready {
            owner: &mut x,
            outgoing: vec![],
        },
        Ready {
            owner: &mut y,
            outgoing: vec![],
        },
    ])?;
    x.checkpoint()?;
    y.storage.store.fault = Some(Fault::BeforeInstall);
    assert!(y.checkpoint().is_err());
    drop((x, y, db));
    let db = Catalog::open(&path, a.device_id(), &[7; 32])?;
    let x = db.open_dialog(ab(), scopes[0])?;
    let mut y = db.open_dialog(ac(), scopes[1])?;
    assert_eq!((x.debt()?, y.debt()?), (0, 0));
    assert_eq!(x.row(false, 1)?.1, got[0]);
    assert_eq!(y.row(false, 1)?.1, got[1]);
    y.checkpoint()?;
    Ok(())
}

#[test]
#[ignore = "scale"]
fn shared_ready_profile_sync_budgets() -> Result<()> {
    let dir = tempdir()?;
    let a = DeviceIdentity::generate()?;
    let db = Catalog::create(&dir.path().join("profile"), a.device_id(), &[7; 32])?;
    let mut chats = Vec::new();
    for _ in 0..16 {
        let [session, _] = sessions()?;
        chats.push(db.create_dialog(
            dialog(&a, DeviceIdentity::generate()?.device_id(), 7),
            session,
        )?);
    }
    let measure = |chats: &[Owner]| -> Result<(u64, u64)> {
        let mut counters = vec![chats[0].write_meter()?.snapshot()[0]];
        for owner in chats {
            counters.push(owner.write_meter()?.snapshot()[2]);
        }
        Ok((
            counters.iter().map(|s| s.bytes).sum(),
            counters.iter().map(|s| s.syncs).sum(),
        ))
    };
    for (i, len) in [16, 2, 4, 8, 16].into_iter().enumerate() {
        let set = &mut chats[..len];
        let before = measure(set)?;
        let db_path = dir.path().join("profile");
        let length = db_path.metadata()?.len();
        let resizes = set[0].write_meter()?.snapshot()[0].resizes;
        let key = i as u8 * 2 + 1;
        db.commit_ready(set.iter_mut().map(|o| send(o, key)).collect())?;
        let joint = measure(set)?;
        for chat in set.iter_mut() {
            chat.send([key + 1; 16], format!("shared {}", key + 1))?;
        }
        let solo = measure(set)?;
        println!(
            "PROFILE_READY fresh={} chats={len} shared_bytes={} syncs={} solo_bytes={} syncs={}",
            i == 0,
            joint.0 - before.0,
            joint.1 - before.1,
            solo.0 - joint.0,
            solo.1 - joint.1
        );
        let growth = if cfg!(feature = "redb-control") && db_path.metadata()?.len() > length {
            set[0].write_meter()?.snapshot()[0].resizes - resizes
        } else {
            0
        };
        assert_eq!(joint.1 - before.1, 1 + growth);
        assert_eq!(solo.1 - joint.1, len as u64);
        if i > 0 {
            assert!(
                joint.0 - before.0
                    <= solo.0 - joint.0
                        + 128
                        + if cfg!(feature = "redb-control") {
                            0
                        } else {
                            128 * len as u64
                        }
            );
        }
    }
    Ok(())
}

#[cfg(feature = "redb-control")]
#[test]
#[ignore = "integration"]
fn shared_append_crashes_and_slot_selection() -> Result<()> {
    use crate::experimental::store::append::Crash;
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let a = DeviceIdentity::generate()?;
    let b = DeviceIdentity::generate()?.device_id();
    let c = DeviceIdentity::generate()?.device_id();
    let open = || Catalog::open(&path, a.device_id(), &[7; 32]);
    let db = Catalog::create(&path, a.device_id(), &[7; 32])?;
    let [al, _] = sessions()?;
    let [ar, _] = sessions()?;
    let mut x = db.create_dialog(dialog(&a, b, 7), al)?;
    let mut y = db.create_dialog(dialog(&a, c, 7), ar)?;
    let (left, right) = (x.scope(), y.scope());
    let warm = db.commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])?;
    let ids = db.commit_ready(vec![send(&mut x, 2), send(&mut y, 2)])?;
    let file = path.with_added_extension("chats").join("active.kgp0");
    let prior = x.storage.store.profile_bytes()?;
    x.storage.store.interrupt_profile(Crash::Extension)?;
    assert!(
        db.commit_ready(vec![send(&mut x, 3), send(&mut y, 3)])
            .is_err()
    );
    drop((x, y, db));
    assert!(std::fs::read(&file)?.starts_with(&prior));
    assert!(file.metadata()?.len() > prior.len() as u64);
    let db = open()?;
    let mut x = db.open_dialog(dialog(&a, b, 7), left)?;
    assert_eq!(x.storage.store.profile_bytes()?, prior);
    let y = db.open_dialog(dialog(&a, c, 7), right)?;
    assert!(x.lookup([3; 16])?.is_none() && y.lookup([3; 16])?.is_none());
    assert_eq!(x.lookup([2; 16])?, Some((2, ids[0][0])));
    assert_eq!(y.lookup([2; 16])?, Some((2, ids[1][0])));
    let expected = (wire(&x, 2)?, wire(&y, 2)?);
    x.checkpoint()?;
    x.storage.store.interrupt_profile(Crash::BeforeFold)?;
    assert!(x.consolidate_profile().is_err());
    assert!(y.consolidate_profile().is_err());
    drop((x, y, db));
    let db = open()?;
    let x = db.open_dialog(dialog(&a, b, 7), left)?;
    let y = db.open_dialog(dialog(&a, c, 7), right)?;
    assert_eq!((x.generation(), y.generation()), (1, 0));
    assert_eq!((wire(&x, 2)?, wire(&y, 2)?), expected);
    x.storage.store.interrupt_profile(Crash::AfterFold)?;
    assert!(x.consolidate_profile().is_err());
    drop((x, y, db));
    assert!(file.metadata()?.len() > 44);
    let db = open()?;
    assert_eq!(file.metadata()?.len(), 0);
    let mut x = db.open_dialog(dialog(&a, b, 7), left)?;
    let mut y = db.open_dialog(dialog(&a, c, 7), right)?;
    assert_eq!((wire(&x, 2)?, wire(&y, 2)?), expected);
    let before = x.write_meter()?.snapshot()[0].bytes;
    assert_eq!(
        db.commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])?,
        warm
    );
    x.consolidate_profile()?;
    assert_eq!(x.write_meter()?.snapshot()[0].bytes, before);
    drop((db, x, y));
    // A valid record from the previous generation cannot select an old slot.
    let live = file.with_extension("kgp1");
    let current = std::fs::read(&live)?;
    std::fs::write(&live, &prior)?;
    assert!(open().is_err());
    assert_eq!(std::fs::read(&live)?, prior);
    std::fs::write(&live, current)?;
    let db = open()?;
    assert_eq!(db.open_dialog(dialog(&a, b, 7), left)?.debt()?, 2);
    Ok(())
}

#[cfg(feature = "redb-control")]
#[test]
#[ignore = "scale"]
fn shared_append_record_limit_damage_and_independent_packing() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let signer = DeviceIdentity::generate()?;
    let db = Catalog::create(&path, signer.device_id(), &[7; 32])?;
    let (p, q) = (
        DeviceIdentity::generate()?.device_id(),
        DeviceIdentity::generate()?.device_id(),
    );
    let [al, _] = sessions()?;
    let [ar, _] = sessions()?;
    let mut a = db.create_dialog(dialog(&signer, p, 7), al)?;
    let mut b = db.create_dialog(dialog(&signer, q, 7), ar)?;
    let (x, y) = (a.scope(), b.scope());
    let mut ids = Vec::new();
    let log = path.with_added_extension("chats").join("active.kgp0");
    let (release, hold) = std::sync::mpsc::channel();
    let mut hold = Some(hold);
    for i in 1..=68 {
        ids.push(db.commit_ready(vec![send(&mut a, i), send(&mut b, i)])?);
        if i == 2 {
            a.storage.store.hold = hold.take();
            assert!(a.begin_checkpoint()?);
        }
        if i == 65 {
            assert!(log.metadata()?.len() > 44);
        }
        if i == 66 {
            assert_eq!(log.metadata()?.len(), 0);
        }
    }
    release.send(())?;
    a.finish_checkpoint()?;
    assert_eq!(a.generation(), 1);
    assert_eq!(b.generation(), 0);
    drop((a, b, db));
    let live = log.with_extension("kgp1");
    let good = std::fs::read(&live)?;
    let mut corrupt = good.clone();
    corrupt[42] ^= 1;
    std::fs::write(&live, &corrupt)?;
    assert!(Catalog::open(&path, signer.device_id(), &[7; 32]).is_err());
    assert_eq!(std::fs::read(&live)?, corrupt);
    std::fs::write(&live, good)?;
    let db = Catalog::open(&path, signer.device_id(), &[7; 32])?;
    let a = db.open_dialog(dialog(&signer, p, 7), x)?;
    let b = db.open_dialog(dialog(&signer, q, 7), y)?;
    for (i, pair) in ids.into_iter().enumerate() {
        let n = i as u64 + 1;
        assert_eq!(a.lookup([n as u8; 16])?, Some((n, pair[0][0])));
        assert_eq!(b.lookup([n as u8; 16])?, Some((n, pair[1][0])));
    }
    Ok(())
}

// A single group may be larger than the entire profile replay budget.
// It must either publish with the old overlay, or preserve both old streams.
#[cfg(feature = "redb-control")]
#[test]
#[ignore = "integration"]
fn shared_oversize_group_is_one_atomic_fold() -> Result<()> {
    use crate::experimental::store::append::Crash;
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let signer = DeviceIdentity::generate()?;
    let peers = [
        DeviceIdentity::generate()?.device_id(),
        DeviceIdentity::generate()?.device_id(),
    ];
    let db = Catalog::create(&path, signer.device_id(), &[7; 32])?;
    let [al, _] = sessions()?;
    let [ar, _] = sessions()?;
    let mut a = db.create_dialog(dialog(&signer, peers[0], 7), al)?;
    let mut b = db.create_dialog(dialog(&signer, peers[1], 7), ar)?;
    let scope = [a.scope(), b.scope()];
    db.commit_ready(vec![send(&mut a, 1), send(&mut b, 1)])?;
    let second = db.commit_ready(vec![send(&mut a, 2), send(&mut b, 2)])?;
    fn large(chat: &mut Owner) -> Ready<'_, experimental::Backend> {
        Ready {
            owner: chat,
            outgoing: vec![([3; 16], "x".repeat(32768)), ([4; 16], "y".repeat(32768))],
        }
    }
    a.storage.store.interrupt_profile(Crash::BeforeFold)?;
    let fail = db.commit_ready(vec![large(&mut a), large(&mut b)]);
    assert!(matches!(fail,Err(ref e) if e.to_string()=="before profile fold"));
    drop((a, b, db));
    let db = Catalog::open(&path, signer.device_id(), &[7; 32])?;
    let mut a = db.open_dialog(dialog(&signer, peers[0], 7), scope[0])?;
    let mut b = db.open_dialog(dialog(&signer, peers[1], 7), scope[1])?;
    for (i, c) in [&a, &b].into_iter().enumerate() {
        assert_eq!(c.lookup([2; 16])?, Some((2, second[i][0])));
        assert!(c.lookup([3; 16])?.is_none());
    }
    // Warm the catalog cards after attach without touching the old pieces.
    a.send([5; 16], "solo".into())?;
    b.send([5; 16], "solo".into())?;
    a.storage.store.interrupt_profile(Crash::AfterFold)?;
    let fail = db.commit_ready(vec![large(&mut a), large(&mut b)]);
    assert!(matches!(fail,Err(ref e) if e.to_string()=="after profile fold"));
    drop((a, b, db));
    let db = Catalog::open(&path, signer.device_id(), &[7; 32])?;
    let mut a = db.open_dialog(dialog(&signer, peers[0], 7), scope[0])?;
    let mut b = db.open_dialog(dialog(&signer, peers[1], 7), scope[1])?;
    assert_eq!(a.storage.store.profile_bytes()?.len(), 44);
    let before = a.write_meter()?.snapshot()[0].bytes;
    let ids = db.commit_ready(vec![large(&mut a), large(&mut b)])?;
    assert_eq!(before, a.write_meter()?.snapshot()[0].bytes);
    for (i, c) in [&a, &b].into_iter().enumerate() {
        assert_eq!(c.debt()?, 5);
        assert_eq!(c.lookup([3; 16])?, Some((4, ids[i][0])));
        assert_eq!(c.lookup([4; 16])?, Some((5, ids[i][1])));
        assert_eq!(c.row(true, 5)?.0.text, "y".repeat(32768));
    }
    Ok(())
}

// Recreate a stop after writing the entire group extension but before
// replacing its first 44 bytes. Neither member may skip the missing record.
#[cfg(not(feature = "redb-control"))]
#[test]
#[ignore = "integration"]
fn native_large_joint_extension_publishes_all_or_none() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("account");
    let signer = DeviceIdentity::generate()?;
    let peers = [
        DeviceIdentity::generate()?.device_id(),
        DeviceIdentity::generate()?.device_id(),
    ];
    let db = Catalog::create(&path, signer.device_id(), &[7; 32])?;
    let open = || Catalog::open(&path, signer.device_id(), &[7; 32]);
    let [al, _] = sessions()?;
    let [ar, _] = sessions()?;
    let mut a = db.create_dialog(dialog(&signer, peers[0], 7), al)?;
    let mut b = db.create_dialog(dialog(&signer, peers[1], 7), ar)?;
    let scopes = [a.scope(), b.scope()];
    let first = db.commit_ready(vec![send(&mut a, 1), send(&mut b, 1)])?;
    let prior = std::fs::read(&path)?;
    fn large(owner: &mut Owner) -> Ready<'_, experimental::Backend> {
        Ready {
            owner,
            outgoing: vec![([2; 16], "x".repeat(32768)), ([3; 16], "y".repeat(32768))],
        }
    }
    let ids = db.commit_ready(vec![large(&mut a), large(&mut b)])?;
    let wires = [wire(&a, 3)?, wire(&b, 3)?];
    drop((a, b, db));
    let full = std::fs::read(&path)?;
    assert!(full.len() > prior.len() + 256 * 1024);
    let mut interrupted = full.clone();
    interrupted[..prior.len()].copy_from_slice(&prior);
    std::fs::write(&path, interrupted)?;
    {
        let db = open()?;
        assert_eq!(std::fs::read(&path)?, prior);
        for i in 0..2 {
            let chat = db.open_dialog(dialog(&signer, peers[i], 7), scopes[i])?;
            assert_eq!(chat.lookup([1; 16])?, Some((1, first[i][0])));
            assert_eq!(chat.debt()?, 1);
            assert!(chat.lookup([2; 16])?.is_none() && chat.lookup([3; 16])?.is_none());
        }
    }
    // Replay the complete image as a second independent recovery case.
    std::fs::write(&path, full)?;
    let db = open()?;
    let mut a = db.open_dialog(dialog(&signer, peers[0], 7), scopes[0])?;
    let mut b = db.open_dialog(dialog(&signer, peers[1], 7), scopes[1])?;
    let before = a.write_meter()?.snapshot()[0];
    assert_eq!(db.commit_ready(vec![large(&mut a), large(&mut b)])?, ids);
    assert_eq!(a.write_meter()?.snapshot()[0].bytes, before.bytes);
    a.consolidate_profile()?;
    drop((a, b, db));
    let db = open()?;
    for i in 0..2 {
        let chat = db.open_dialog(dialog(&signer, peers[i], 7), scopes[i])?;
        assert_eq!(chat.debt()?, 3);
        assert_eq!(chat.lookup([3; 16])?, Some((3, ids[i][1])));
        assert_eq!(wire(&chat, 3)?, wires[i]);
    }
    Ok(())
}
