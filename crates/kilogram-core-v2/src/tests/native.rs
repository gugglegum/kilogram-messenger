use super::*;
use std::fs;

#[test]
#[ignore = "integration"]
fn native_compaction_switch_does_not_rewrite_blocks() -> Result<()> {
    for installed in [false, true] {
        let dir = tempdir()?;
        let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
        let mut ids = Vec::new();
        for n in 1..=4 {
            ids.push(a.send([n; 16], format!("body {n}"))?);
            a.checkpoint()?;
        }
        let old = v.path.with_added_extension("kgi0");
        let next = v.path.with_added_extension("kgi1");
        let root = fs::read(&v.path)?;
        let size = old.metadata()?.len();
        let meter = a.write_meter()?;
        let before = meter.snapshot();
        let saved = wire(&a, 4)?;
        a.storage.store.fault = Some(if installed {
            Fault::AfterInstall
        } else {
            Fault::BeforeInstall
        });
        assert!(a.compact_metadata().is_err());
        assert_eq!(meter.snapshot()[1].bytes, before[1].bytes);
        assert_eq!(meter.snapshot()[4].bytes, before[4].bytes);
        drop(a);
        assert_eq!(fs::read(&v.path)? != root, installed);
        assert!(next.metadata()?.len() > 0 && next.metadata()?.len() < size);
        let mut a = v.open()?;
        assert_eq!(a.generation(), 4 + u64::from(installed));
        assert_eq!(old.metadata()?.len() == 0, installed);
        assert_eq!(next.metadata()?.len() == 0, !installed);
        assert_eq!(wire(&a, 4)?, saved);
        for (i, event) in ids.into_iter().enumerate() {
            assert_eq!(a.lookup([i as u8 + 1; 16])?, Some((i as u64 + 1, event)));
        }
        if !installed {
            a.compact_metadata()?;
        }
        a.send([5; 16], "after".into())?;
        a.checkpoint()?;
        drop(a);
        assert_eq!(v.open()?.row(true, 5)?.0.text, "after");
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn native_one_bad_dialog_does_not_disable_another() -> Result<()> {
    for damage in ["root", "index", "tail", "block", "group"] {
        let dir = tempdir()?;
        let path = dir.path().join("account");
        let a = DeviceIdentity::generate()?;
        let b = DeviceIdentity::generate()?.device_id();
        let c = DeviceIdentity::generate()?.device_id();
        let profile = |peer| Profile {
            signer: DeviceIdentity::from_secret_bytes(a.secret_bytes()),
            peer,
            storage_key: Zeroizing::new([1; 32]),
        };
        let reopen = || Catalog::open(&path, a.device_id(), &[1; 32]);
        let db = Catalog::create(&path, a.device_id(), &[1; 32])?;
        let mut x = db.create_dialog(
            profile(b),
            sessions()?.into_iter().next().context("session")?,
        )?;
        let mut y = db.create_dialog(
            profile(c),
            sessions()?.into_iter().next().context("session")?,
        )?;
        let scopes = [x.scope(), y.scope()];
        let ids = db.commit_ready(
            [&mut x, &mut y]
                .into_iter()
                .map(|owner| Ready {
                    owner,
                    outgoing: vec![([3; 16], "joint".to_owned())],
                })
                .collect(),
        )?;
        let base = x.storage.store.native_path().to_owned();
        let expected = wire(&y, 1)?;
        let (file, offset) = if damage == "group" {
            (path.clone(), x.storage.store.piece_at()? as usize + 12)
        } else {
            x.checkpoint()?;
            y.checkpoint()?;
            let file = match damage {
                "root" => base,
                "index" => base.with_added_extension("kgi0"),
                "tail" => base.with_added_extension("kgj1"),
                _ => base
                    .with_added_extension("kga")
                    .join("0000000000000000.block"),
            };
            (file, 12)
        };
        drop((x, y, db));
        let mut data = fs::read(&file)?;
        data[offset] ^= 1;
        fs::write(&file, &data)?;
        let db = reopen()?;
        assert_eq!(db.snapshot()?.remaining(), 2);
        if matches!(damage, "block" | "index") {
            let mut x = db.open_dialog(profile(b), scopes[0])?;
            assert!(x.lookup([3; 16]).is_err());
            assert!(x.send([3; 16], "duplicate".to_owned()).is_err());
        } else {
            assert!(db.open_dialog(profile(b), scopes[0]).is_err(), "{damage}");
        }
        let mut y = db.open_dialog(profile(c), scopes[1])?;
        assert_eq!(wire(&y, 1)?, expected);
        assert_eq!(y.lookup([3; 16])?, Some((1, ids[1][0])));
        let after = y.send([4; 16], "healthy".to_owned())?;
        y.checkpoint()?;
        y.shutdown()?;
        y.consolidate_profile()?;
        drop((y, db));
        let db = reopen()?;
        let y = db.open_dialog(profile(c), scopes[1])?;
        assert_eq!(y.lookup([4; 16])?, Some((2, after)));
        assert_eq!(wire(&y, 1)?, expected);
        if damage == "group" {
            assert!(db.open_dialog(profile(b), scopes[0]).is_err());
        } else {
            assert_eq!(fs::read(&file)?, data);
        }
        println!("NATIVE isolated={damage}");
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn native_directory_snapshot_extension_and_replacement() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("profile");
    let a = DeviceIdentity::generate()?;
    let key = [3; 32];
    let db = Catalog::create(&path, a.device_id(), &key)?;
    let profile = || -> Result<_> {
        Ok(Profile {
            signer: DeviceIdentity::from_secret_bytes(a.secret_bytes()),
            peer: DeviceIdentity::generate()?.device_id(),
            storage_key: Zeroizing::new(key),
        })
    };
    let mut x = db.create_dialog(
        profile()?,
        sessions()?.into_iter().next().context("session")?,
    )?;
    let mut old = db.snapshot()?;
    x.send([5; 16], "changed".into())?;
    x.shutdown()?;
    x.consolidate_profile()?;
    assert_eq!(old.page(1)?[0].outgoing.number, 0);
    let card = db.snapshot()?.page(1)?[0];
    assert_eq!(card.outgoing.number, 1);
    drop((x, db, old));
    let bytes = fs::read(&path)?;
    let mut damaged = bytes.clone();
    damaged.extend([1; 123]);
    fs::write(&path, &damaged)?;
    assert_eq!(
        Catalog::browse(&path, a.device_id(), &key)?.page(1)?,
        vec![card]
    );
    assert_eq!(fs::read(&path)?, damaged);
    assert!(Catalog::open(&path, a.device_id(), &[4; 32]).is_err());
    assert_eq!(fs::read(&path)?, damaged);
    let db = Catalog::open(&path, a.device_id(), &key)?;
    assert_eq!(fs::read(&path)?, bytes);
    drop(db);
    damaged[10] ^= 1;
    fs::write(&path, &damaged)?;
    assert!(Catalog::open(&path, a.device_id(), &key).is_err());
    assert_eq!(fs::read(&path)?, damaged);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn native_linked_crash_replay_and_zero_copy_publish() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Segmented)?;
    let t = Instant::now();
    for i in [1u8, 3] {
        let messages = vec![
            ([i; 16], "a".repeat(16000)),
            ([i + 1; 16], "b".repeat(18000)),
        ];
        a.send_ready(messages)?;
        for n in u64::from(i)..=u64::from(i) + 1 {
            b.receive(t, wire(&a, n)?)?;
        }
        b.flush()?;
    }
    let saved = wire(&a, 4)?;
    let prior = b.receipt(4)?;
    drop((a, b));
    let mut a = va.open()?;
    let mut b = vb.open()?;
    assert_eq!(a.storage.history.blocks.len(), 4);
    assert_eq!(b.storage.history.blocks.len(), 4);
    assert_eq!(wire(&a, 4)?, saved);
    assert_eq!(b.receipt(4)?, prior);
    for n in 1..=4 {
        assert_eq!(a.row(true, n)?, b.row(false, n)?);
        a.acknowledge(b.receipt(n)?.context("missing receipt")?)?;
    }
    for (v, owner) in [(&va, &mut a), (&vb, &mut b)] {
        let staged = v
            .path
            .with_added_extension("kga")
            .join("0000000000000000.pending");
        let bytes = fs::read(&staged)?;
        let meter = owner.write_meter()?;
        let before = meter.snapshot()[1].bytes;
        owner.checkpoint()?;
        assert_eq!(before, meter.snapshot()[1].bytes);
        assert_eq!(owner.last_collection().history_appended, 0);
        assert!(owner.storage.history.blocks.is_empty());
        assert_eq!(fs::read(staged.with_extension("block"))?, bytes);
        assert!(!staged.exists());
    }
    drop((a, b));
    let mut a = va.open()?;
    let mut b = vb.open()?;
    assert_eq!(a.debt()?, 0);
    assert_eq!(a.row(true, 4)?, b.row(false, 4)?);
    let next = a.send([5; 16], "next".into())?;
    assert_eq!(b.receive(t, wire(&a, 5)?)?, next);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn native_linked_authority_is_the_journal_until_install() -> Result<()> {
    for fault in [
        Fault::InterruptedExtension(5),
        Fault::AfterSync,
        Fault::BeforeInstall,
        Fault::AfterInstall,
    ] {
        let dir = tempdir()?;
        let [(v, mut a), _] = pair(dir.path(), Engine::Segmented)?;
        let pending = v
            .path
            .with_added_extension("kga")
            .join("0000000000000000.pending");
        let messages = vec![([3; 16], "x".repeat(3000)), ([4; 16], "y".repeat(3000))];
        let installed = matches!(fault, Fault::AfterInstall);
        let orphan = matches!(fault, Fault::InterruptedExtension(_));
        if matches!(fault, Fault::BeforeInstall | Fault::AfterInstall) {
            a.send_ready(messages.clone())?;
            a.storage.store.fault = Some(fault);
            assert!(a.checkpoint().is_err());
        } else {
            a.storage.store.fault = Some(fault);
            assert!(a.send_ready(messages.clone()).is_err());
        }
        drop(a);
        assert!(pending.is_file());
        let bytes = fs::read(&pending)?;
        if !orphan && !installed {
            let mut corrupted = bytes.clone();
            corrupted[40] ^= 1;
            fs::write(&pending, &corrupted)?;
            assert!(v.open().is_err());
            assert_eq!(fs::read(&pending)?, corrupted);
            fs::write(&pending, &bytes)?;
        }
        let mut a = v.open()?;
        assert_eq!(a.debt()?, if orphan { 0 } else { 2 });
        assert_eq!(pending.exists(), !installed && !orphan);
        let stats = a.stats();
        let event = a.send_ready(messages)?[0];
        assert_eq!(a.stats().commits - stats.commits, u64::from(orphan));
        let envelope = wire(&a, 1)?;
        assert!(a.delete_local(true, 1, event)?);
        drop(a);
        let a = v.open()?;
        assert!(a.row(true, 1).is_err());
        assert_eq!(a.lookup([3; 16])?, Some((1, event)));
        assert_eq!(wire(&a, 1)?, envelope);
    }
    Ok(())
}
