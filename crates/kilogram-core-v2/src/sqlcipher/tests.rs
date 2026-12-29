use super::*;
use crate::tests::sessions;
use std::{
    fs,
    io::{Read, Write},
    process::{Command, Stdio},
};
use tempfile::tempdir;

const A: Id = [1; 32];
const B: Id = [2; 32];
const KEY: Id = [0x55; 32];
const MARKER: &str = "Kilogram history encryption probe / 981f374ae726";

#[cfg(all(windows, feature = "direct"))]
#[test]
#[ignore = "integration"]
fn sql_contact_upgrade_and_times() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("v4");
    let db = WindowsProfile::create(&path, device(A))?;
    let [al, _] = sessions()?;
    let mut chat = db.create_dialog(DeviceIdentity::from_secret_bytes(A), device(B), al)?;
    let scope = chat.scope();
    let first = chat.send([3; 16], MARKER.into())?;
    for i in 4..7 {
        chat.send([i; 16], MARKER.into())?;
    }
    drop(chat);
    // Reconstruct a real encrypted v4 file in this test's temporary directory.
    let conn = &db.database.0.db;
    conn.execute_batch(
        "DROP INDEX proof_owner; DROP INDEX proof_references;
         DROP TABLE file_queue; DROP TABLE file_parts; ALTER TABLE profile DROP COLUMN presentation;
         ALTER TABLE contacts DROP COLUMN presentation;
         DROP TABLE receipt_times; ALTER TABLE proofs DROP COLUMN observed; PRAGMA user_version=4;",
    )?;
    conn.execute(
        "UPDATE profile SET schema_digest=? WHERE id=1",
        [connection::schema_digest(conn)?],
    )?;
    conn.execute(
        "INSERT INTO contacts(scope,peer,endpoint,ip,port,transcript,alias)
            VALUES(?,?,?,x'00000000',1,?,'First')",
        params![scope, postcard::to_allocvec(&device(B))?, B, A],
    )?;
    conn.execute(
        "INSERT INTO peer_reads(scope,through) VALUES(?,?)",
        params![scope, 1u64.to_be_bytes()],
    )?;
    drop(db);
    let db = WindowsProfile::open(&path, device(A))?;
    assert_eq!(db.presentation()?.name, "");
    let me = crate::direct::Presentation {
        name: "Первый".into(),
        about: "Моя карточка".into(),
        avatar: String::new(),
    };
    db.save_presentation(&me)?;
    assert_eq!(db.receipt_times(scope, 1, &[])?, [None, None]);
    let stamps = [
        Observation {
            reading: false,
            after: 1,
            through: 2,
            at: 30,
        },
        Observation {
            reading: true,
            after: 1,
            through: 3,
            at: 40,
        },
        Observation {
            reading: true,
            after: 3,
            through: 4,
            at: 70,
        },
    ];
    assert_eq!(db.receipt_times(scope, 2, &stamps)?, [Some(30), Some(40)]);
    db.save_observations(&[(scope, &stamps)])?;
    db.save_observations(&[(
        scope,
        &[Observation {
            at: 50,
            ..stamps[0]
        }],
    )])?;
    assert!(db.set_alias(B, Some("bad")).is_err());
    db.set_alias(scope, Some("  Второй  "))?;
    assert_eq!(db.details(&db.snapshot()?.page(4)?[0])?.name, "Второй");
    db.set_alias(scope, None)?;
    drop(db);
    let db = WindowsProfile::open(&path, device(A))?;
    let card = db.snapshot()?.page(4)?.remove(0);
    assert_eq!(db.presentation()?.name, me.name);
    assert_eq!(db.presentation()?.about, me.about);
    assert!(db.details(&card)?.profile.name.is_empty());
    assert!(db.details(&card)?.name.is_empty());
    assert_eq!(card.outstanding, 4);
    let chat = db.open_dialog(DeviceIdentity::from_secret_bytes(A), device(B), scope)?;
    assert_eq!(chat.lookup([3; 16])?, Some((1, first)));
    assert_eq!(db.receipt_times(scope, 1, &[])?, [None, None]);
    assert_eq!(db.receipt_times(scope, 2, &[])?, [Some(30), Some(40)]);
    assert_eq!(db.receipt_times(scope, 3, &[])?, [None, Some(40)]);
    assert_eq!(db.receipt_times(scope, 4, &[])?, [None, Some(70)]);
    drop(chat);
    check_delete_chat(db, &path, scope, first)?;
    Ok(())
}

#[cfg(all(windows, feature = "direct"))]
fn check_delete_chat(db: WindowsProfile, path: &Path, scope: Id, first: Id) -> Result<()> {
    let [al, _] = sessions()?;
    let mut other = db.create_dialog(DeviceIdentity::from_secret_bytes(A), device(KEY), al)?;
    let keep = other.scope();
    let kept = other.send([3; 16], "keep".into())?;
    drop(other);
    let conn = &db.database.0.db;
    conn.execute(
        "INSERT INTO contacts(scope,peer,endpoint,ip,port,transcript,alias)
            VALUES(?,?,?,x'00000000',1,?,'Keep')",
        params![keep, postcard::to_allocvec(&device(KEY))?, KEY, B],
    )?;
    conn.execute(
        "INSERT INTO file_parts(scope,token,source,part,data) VALUES(?,?,1,0,x'01')",
        params![scope, B],
    )?;
    // Fail on the last write. Neither the old proof clock nor the outgoing
    // queue can be lost when deletion is refused.
    conn.execute_batch(
        "CREATE TEMP TRIGGER reject_delete BEFORE DELETE ON contacts
         BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    assert!(matches!(
        db.delete_chat(scope),
        Err(CommitError::Refused(_))
    ));
    conn.execute_batch("DROP TRIGGER temp.reject_delete;")?;
    assert_eq!(db.receipt_times(scope, 2, &[])?, [Some(30), Some(40)]);
    let chat = db.open_dialog(DeviceIdentity::from_secret_bytes(A), device(B), scope)?;
    assert_eq!(chat.lookup([3; 16])?, Some((1, first)));
    drop(chat);
    db.delete_chat(scope)?;
    assert!(db.delete_chat(scope).is_err());
    drop(db);
    let db = WindowsProfile::open(path, device(A))?;
    let cards = db.snapshot()?.page(4)?;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].scope, keep);
    assert_eq!(db.routes()?.len(), 1);
    let chat = db.open_dialog(DeviceIdentity::from_secret_bytes(A), device(KEY), keep)?;
    assert_eq!(chat.lookup([3; 16])?, Some((1, kept)));
    assert!(
        db.open_dialog(DeviceIdentity::from_secret_bytes(A), device(B), scope)
            .is_err()
    );
    let counts: i64 = db.database.0.db.query_row(
        "SELECT (SELECT count(*) FROM messages) + (SELECT count(*) FROM outbox)
         + (SELECT count(*) FROM sessions) + (SELECT count(*) FROM file_parts)
         + (SELECT count(*) FROM peer_reads) + (SELECT count(*) FROM receipt_times)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(counts, 3);
    Ok(())
}
fn profile(local: Id, peer: Id) -> Profile {
    Profile {
        signer: DeviceIdentity::from_secret_bytes(local),
        peer: device(peer),
        storage_key: Zeroizing::new(KEY),
    }
}
fn device(secret: Id) -> DeviceId {
    DeviceIdentity::from_secret_bytes(secret).device_id()
}

#[test]
fn sql_unsigned_page_order() -> Result<()> {
    let list = [1u64, 255, 256, i64::MAX as u64, 1 << 63, u64::MAX];
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE t(n BLOB PRIMARY KEY) WITHOUT ROWID")?;
    for n in list.into_iter().rev() {
        db.execute("INSERT INTO t VALUES(?)", [n.to_be_bytes()])?;
    }
    let mut stmt = db.prepare("SELECT n FROM t WHERE n>? ORDER BY n LIMIT 4")?;
    let data = stmt
        .query_map([255u64.to_be_bytes()], |r| {
            Ok(u64::from_be_bytes(r.get(0)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(data, list[2..]);
    db.execute_batch(include_str!("schema.sql"))?;
    for (query, index) in [
        (read::REQUEST, "command_results"),
        (read::HISTORY, "PRIMARY KEY"),
        (read::PENDING, "PRIMARY KEY"),
    ] {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {query}"))?;
        let plan = stmt
            .query_map(
                rusqlite::params_from_iter(vec![0; stmt.parameter_count()]),
                |r| r.get::<_, String>(3),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(plan.len(), 1, "{plan:?}");
        assert!(
            plan[0].contains("SEARCH") && plan[0].contains(index),
            "{plan:?}"
        );
    }
    Ok(())
}

fn inspect_files(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let p = entry?.path();
        if p.file_name() == Some(std::ffi::OsStr::new("writer.lock")) {
            assert_eq!(fs::metadata(&p)?.len(), 0);
            continue;
        }
        let data = fs::read(&p).with_context(|| format!("read {}", p.display()))?;
        assert!(!data.windows(MARKER.len()).any(|x| x == MARKER.as_bytes()));
        assert!(!data.windows(KEY.len()).any(|x| x == KEY));
        assert!(!data.starts_with(b"SQLite format 3\0"));
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn sql_encrypted_pages_key_and_schema_guards() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("fresh");
    let file = path.join(connection::FILE);
    let db = Database::create(&path, device(A), &KEY)?;
    assert!(Database::open(&path, device(A), &KEY).is_err());
    let [al, _] = sessions()?;
    let mut owner = db.create_dialog(profile(A, B), al)?;
    let scope = owner.scope();
    assert!(db.open_dialog(profile(A, B), scope).is_err());
    owner.send([7; 16], MARKER.into())?;
    let conn = &db.0.db;
    let version: String = conn.query_row("PRAGMA cipher_version", [], |r| r.get(0))?;
    let provider: String = conn.query_row("PRAGMA cipher_provider", [], |r| r.get(0))?;
    assert!(version.starts_with("4.21.") && provider.to_lowercase().contains("openssl"));
    conn.execute(
        "CREATE TEMP TABLE test_copy AS SELECT payload FROM messages",
        [],
    )?;
    let copy: Vec<u8> = conn.query_row("SELECT payload FROM test_copy", [], |r| r.get(0))?;
    assert!(copy.windows(MARKER.len()).any(|x| x == MARKER.as_bytes()));
    let temp: String = conn.query_row(
        "SELECT file FROM pragma_database_list WHERE name='temp'",
        [],
        |r| r.get(0),
    )?;
    assert!(temp.is_empty());
    assert!(fs::metadata(path.join("history.db-wal"))?.len() >= 32 + 24 + 4096);
    inspect_files(&path)?;
    drop((owner, db));
    inspect_files(&path)?;
    let prior = fs::read(&file)?;
    assert!(prior.len() > 4096);
    assert!(Database::create(&path, device(A), &KEY).is_err());
    assert!(Database::open(&path, device(B), &KEY).is_err());
    assert!(Database::open(&path, device(A), &[3; 32]).is_err());
    assert_eq!(fs::read(&file)?, prior);
    let db = Database::open(&path, device(A), &KEY)?;
    assert_eq!(
        db.open_dialog(profile(A, B), scope)?.row(true, 1)?.0.text,
        MARKER
    );
    let mut check = db.0.db.prepare("PRAGMA cipher_integrity_check")?;
    assert!(check.query([])?.next()?.is_none());
    drop(check);
    db.0.db.execute_batch("PRAGMA user_version=9")?;
    drop(db);
    let newer = fs::read(&file)?;
    assert!(Database::open(&path, device(A), &KEY).is_err());
    assert_eq!(fs::read(&file)?, newer);
    let mut damaged = prior;
    damaged[200] ^= 1;
    fs::write(&file, &damaged)?;
    assert!(Database::open(&path, device(A), &KEY).is_err());
    assert_eq!(fs::read(&file)?, damaged);

    let plain = dir.path().join("plain");
    fs::create_dir(&plain)?;
    File::create_new(plain.join("writer.lock"))?;
    let p = plain.join(connection::FILE);
    Connection::open(&p)?.execute_batch("CREATE TABLE ordinary(id INTEGER)")?;
    let original = fs::read(&p)?;
    assert!(original.starts_with(b"SQLite format 3\0"));
    assert!(Database::open(&plain, device(A), &KEY).is_err());
    assert_eq!(fs::read(&p)?, original);
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "integration"]
fn sql_dpapi_roundtrip_and_lost_key() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("win");
    let db = WindowsProfile::create(&path, device(A))?;
    let [al, _] = sessions()?;
    let mut dialog = db.create_dialog(DeviceIdentity::from_secret_bytes(A), device(B), al)?;
    let event = dialog.send([3; 16], MARKER.into())?;
    let scope = dialog.scope();
    drop((dialog, db));
    let db = WindowsProfile::open(&path, device(A))?;
    assert_eq!(db.snapshot()?.page(4)?[0].scope, scope);
    let reopened = db.open_dialog(DeviceIdentity::from_secret_bytes(A), device(B), scope)?;
    assert_eq!(reopened.lookup([3; 16])?, Some((1, event)));
    drop((reopened, db));
    let file = path.join(connection::FILE);
    let bytes = fs::read(&file)?;
    let envelope = path.join(windows::KEY_FILE);
    let mut blob = fs::read(&envelope)?;
    blob[0] ^= 1;
    fs::write(&envelope, &blob)?;
    assert!(WindowsProfile::open(&path, device(A)).is_err());
    assert_eq!(fs::read(&envelope)?, blob);
    fs::remove_file(&envelope)?;
    assert!(WindowsProfile::open(&path, device(A)).is_err());
    assert!(WindowsProfile::create(&path, device(A)).is_err());
    assert!(!envelope.exists());
    assert_eq!(fs::read(&file)?, bytes);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn sql_full_aborts_both_dialogs() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("group");
    let db = Database::create(&path, device(A), &KEY)?;
    let [al, br] = sessions()?;
    let mut x = db.create_dialog(profile(A, B), al)?;
    let mut snapshot = db.snapshot()?;
    let [second, _] = sessions()?;
    let mut y = db.create_dialog(profile(A, [3; 32]), second)?;
    let (sx, sy) = (x.scope(), y.scope());
    assert_eq!(snapshot.page(1)?[0].scope, sx);
    assert!(snapshot.page(1)?.is_empty());
    drop(snapshot);
    let submit = |x: &mut Dialog<Rows>, y: &mut Dialog<Rows>| {
        db.commit_ready(vec![
            Ready {
                owner: x,
                outgoing: vec![([4; 16], "first".into())],
            },
            Ready {
                owner: y,
                outgoing: vec![([4; 16], "y".repeat(MAX_TEXT))],
            },
        ])
    };
    let conn = &db.0.db;
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    conn.pragma_update(None, "max_page_count", pages)?;
    let err = submit(&mut x, &mut y)
        .err()
        .context("unexpected successful write")?;
    let Some(CommitError::Refused(cause)) = err.downcast_ref::<CommitError>() else {
        return Err(err);
    };
    let sql = cause
        .downcast_ref::<rusqlite::Error>()
        .context("missing SQL error")?;
    assert_eq!(sql.sqlite_error_code(), Some(rusqlite::ErrorCode::DiskFull));
    for owner in [&x, &y] {
        assert_eq!(owner.lookup([4; 16])?, None);
        assert_eq!(owner.debt()?, 0);
    }
    assert!(
        db.snapshot()?
            .page(2)?
            .iter()
            .all(|c| c.outgoing.number == 0)
    );
    conn.pragma_update(None, "max_page_count", pages + 128)?;
    let ids = submit(&mut x, &mut y)?;
    drop((x, y, db));
    let db = Database::open(&path, device(A), &KEY)?;
    let x = db.open_dialog(profile(A, B), sx)?;
    let y = db.open_dialog(profile(A, [3; 32]), sy)?;
    assert_eq!(x.lookup([4; 16])?, Some((1, ids[0][0])));
    assert_eq!(y.lookup([4; 16])?, Some((1, ids[1][0])));
    let mut b = Database::create(&dir.path().join("b"), device(B), &KEY)?
        .create_dialog(profile(B, A), br)?;
    assert_eq!(
        b.receive(Instant::now(), x.envelope(1)?.context("missing wire")?)?,
        ids[0][0]
    );
    Ok(())
}

#[test]
#[ignore = "integration"]
fn sql_restart_unclosed() -> Result<()> {
    // Re-enter only this case through the same stable harness path. Exit
    // without unwinding: SQLite must recover the committed WAL frames.
    const CHILD: &str = "KILOGRAM_SQL_CRASH_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        // The parent joins this child unconditionally. No timer polling.
        let _watchdog = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(74);
        });
        let dir = Path::new(&path);
        let mut start = [0; 1];
        std::io::stdin().read_exact(&mut start)?;
        ensure!(start == [42]);
        let [al, br] = sessions()?;
        let mut a =
            Database::create(&dir.join("a"), device(A), &KEY)?.create_dialog(profile(A, B), al)?;
        let mut b =
            Database::create(&dir.join("b"), device(B), &KEY)?.create_dialog(profile(B, A), br)?;
        a.send([7; 16], "saved".into())?;
        let now = Instant::now();
        b.receive(now, a.envelope(1)?.context("missing wire")?)?;
        b.flush()?;
        let event = a.send([8; 16], MARKER.into())?;
        let wire = a.envelope(2)?.context("missing second wire")?;
        b.receive(now, wire.clone())?;
        assert_eq!(b.receipt(2)?, None);
        assert_eq!(b.pending_count(), 1);
        let mut witness = File::create_new(dir.join("witness"))?;
        witness.write_all(&digest(&(a.scope(), event, wire))?)?;
        witness.sync_all()?;
        std::process::exit(73);
    }
    let dir = tempdir()?;
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "sqlcipher::tests::sql_restart_unclosed",
            "--test-threads=1",
        ])
        .env(CHILD, dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let start = child
        .stdin
        .take()
        .context("missing child pipe")?
        .write_all(&[42]);
    let status = child.wait()?;
    start?;
    assert_eq!(status.code(), Some(73));
    let open = |name: &str, local, peer| -> Result<_> {
        let path = dir.path().join(name);
        assert!(fs::metadata(path.join("history.db-wal"))?.len() >= 32 + 24 + 4096);
        inspect_files(&path)?;
        let db = Database::open(&path, device(local), &KEY)?;
        let scope = db.snapshot()?.page(1)?[0].scope;
        db.open_dialog(profile(local, peer), scope)
    };
    let mut a = open("a", A, B)?;
    let mut b = open("b", B, A)?;
    assert_eq!(b.frontier()?.number, 1);
    assert_eq!(b.row(false, 1)?.0.text, "saved");
    assert_eq!(b.pending_count(), 0);
    assert_eq!(b.receipt(2)?, None);
    assert_eq!(a.resume_after(b.frontier()?, 0)?, [(1, true), (2, false)]);
    let event = a.send([8; 16], MARKER.into())?;
    let wire = a.envelope(2)?.context("lost retry envelope")?;
    assert_eq!(
        fs::read(dir.path().join("witness"))?,
        digest(&(a.scope(), event, &wire))?
    );
    assert_eq!(b.receive(Instant::now(), wire)?, event);
    b.shutdown()?;
    a.acknowledge_range(b.range_receipt(1, 2)?)?;
    assert_eq!(a.debt()?, 0);
    assert_eq!(b.row(false, 2)?.0.text, MARKER);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn sql_swapped_rows_and_sessions() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("a");
    let db = Database::create(&path, device(A), &KEY)?;
    let [al, _] = sessions()?;
    let [other, _] = sessions()?;
    let mut x = db.create_dialog(profile(A, B), al)?;
    let y = db.create_dialog(profile(A, B), other)?;
    let sy = y.scope();
    let sx = x.scope();
    let old = db.0.db.query_row(
        "SELECT state,binding FROM sessions WHERE dialog=?",
        [x.storage.state.id],
        |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
    )?;
    x.send([6; 16], "only in x".into())?;
    let (a, b) = (x.storage.state.id, y.storage.state.id);
    // A logical programming error, on authenticated pages, not a byte flip.
    db.0.db.execute(
        "INSERT INTO messages
        SELECT ?,outgoing,n,request,event,wire,pos,stamp,payload,binding,proof FROM messages WHERE dialog=?",
        params![b, a],
    )?;
    assert!(y.lookup([6; 16]).is_err());
    assert!(y.row(true, 1).is_err());
    assert_eq!(x.row(true, 1)?.0.text, "only in x");
    drop(y);
    db.0.db.execute(
        "UPDATE sessions SET state=(SELECT state FROM sessions WHERE dialog=?) WHERE dialog=?",
        params![a, b],
    )?;
    assert!(db.open_dialog(profile(A, B), sy).is_err());
    drop(x);
    db.0.db.execute(
        "UPDATE sessions SET state=?,binding=? WHERE dialog=?",
        params![old.0, old.1, a],
    )?;
    assert!(db.open_dialog(profile(A, B), sx).is_err());
    Ok(())
}

#[test]
#[ignore = "integration"]
fn sql_unknown_fences_entire_profile() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("a");
    let db = Database::create(&path, device(A), &KEY)?;
    let [al, _] = sessions()?;
    let [br, _] = sessions()?;
    let mut x = db.create_dialog(profile(A, B), al)?;
    let mut other = db.create_dialog(profile(A, [3; 32]), br)?;
    let mut cards = db.snapshot()?;
    let scope = x.scope();
    db.0.lose_commit_reply.set(true);
    let error = x
        .send([7; 16], "unknown".into())
        .err()
        .context("unexpected success")?;
    assert!(matches!(
        error.downcast_ref::<CommitError>(),
        Some(CommitError::Unknown(_))
    ));
    assert!(x.lookup([7; 16]).is_err());
    assert!(other.send([7; 16], "unsafe".into()).is_err());
    assert!(cards.page(2).is_err());
    assert!(db.snapshot().is_err());
    drop((x, other, cards, db));
    let db = Database::open(&path, device(A), &KEY)?;
    let mut x = db.open_dialog(profile(A, B), scope)?;
    let (n, event) = x.lookup([7; 16])?.context("missing durable request")?;
    assert_eq!(n, 1);
    let wire = x.envelope(1)?.context("missing durable wire")?;
    assert_eq!(event, x.send([7; 16], "unknown".into())?);
    assert_eq!(x.envelope(1)?, Some(wire));
    assert_eq!(x.debt()?, 1);
    assert_eq!(db.snapshot()?.page(2)?[0].outgoing.number, 0);
    Ok(())
}
