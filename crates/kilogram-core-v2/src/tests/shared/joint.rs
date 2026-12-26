use super::*;

fn send(owner: &mut Owner, n: u8) -> Ready<'_> {
    Ready {
        owner,
        outgoing: vec![([n; 16], format!("shared {n}"))],
    }
}

#[test]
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
    y.store.fault = Some(Fault::BeforeSync);
    assert!(
        db.commit_ready(vec![send(&mut x, 1), send(&mut y, 1)])
            .is_err()
    );
    assert!(x.debt().is_err() && y.debt().is_err());
    drop((x, y));
    let mut x = db.open_dialog(ab(), scopes[0])?;
    let mut y = db.open_dialog(ac(), scopes[1])?;
    assert_eq!((x.debt()?, y.debt()?), (0, 0));
    x.store.fault = Some(Fault::AfterSync);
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
    x.store.hold = Some(hold);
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
    y.store.fault = Some(Fault::BeforeInstall);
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
        let growth = if db_path.metadata()?.len() > length {
            set[0].write_meter()?.snapshot()[0].resizes - resizes
        } else {
            0
        };
        assert_eq!(joint.1 - before.1, 1 + growth);
        assert_eq!(solo.1 - joint.1, len as u64);
    }
    Ok(())
}
