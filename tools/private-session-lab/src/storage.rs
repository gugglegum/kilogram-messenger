//! Test fixture only. Two databases with the real messages, sessions and outbox
//! schema. Other metadata widths are controlled substitutes, not Direct events.
use super::{Pair, olm::Olm, signal::Signal};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::json;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

const N: u64 = 38;
const SCHEMA: &str = include_str!("../../../crates/kilogram-core-v2/src/sqlcipher/schema.sql");
type Keys = [[u8; 32]; 2];

pub(super) trait Persist: Pair {
    fn snapshot(&self, side: usize) -> Result<Vec<u8>>;
    fn identity(&self, _: usize) -> Result<Vec<u8>> {
        Ok(vec![])
    }
    fn restore(states: [Vec<u8>; 2], identities: [Vec<u8>; 2]) -> Result<Self>;
    fn replay(&mut self, body: &[u8]) -> Result<Vec<u8>>;
}

fn open(path: &Path, key: &[u8; 32], init: bool, layout: &str, page: u32) -> Result<Connection> {
    if init {
        fs::File::create_new(path)?;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut raw = Zeroizing::new(Vec::with_capacity(67));
    raw.extend_from_slice(b"x'");
    for b in key {
        write!(&mut *raw, "{b:02x}")?;
    }
    raw.push(b'\'');
    db.key(Some("main"), raw.as_slice(), false)?;
    // Must precede the first access on every open, including recovery.
    db.pragma_update(None, "cipher_page_size", page)?;
    let bytes = page.to_string();
    for (setting, expected) in [
        ("cipher_page_size", bytes.as_str()),
        ("cipher_use_hmac", "1"),
        ("cipher_plaintext_header_size", "0"),
    ] {
        let actual: String = db.pragma_query_value(None, setting, |r| r.get(0))?;
        ensure!(actual == expected);
    }
    db.execute_batch(
        "PRAGMA locking_mode=EXCLUSIVE;PRAGMA trusted_schema=OFF;PRAGMA temp_store=MEMORY;
        PRAGMA foreign_keys=ON;PRAGMA synchronous=FULL;PRAGMA journal_mode=WAL;",
    )?;
    let mode: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    let sync: i64 = db.pragma_query_value(None, "synchronous", |r| r.get(0))?;
    ensure!(mode == "wal" && sync == 2);
    if init {
        if layout == "inline-rowid" {
            let (before, table) = SCHEMA
                .split_once("CREATE TABLE messages (")
                .context("messages")?;
            let (definition, after) = table
                .split_once(") STRICT, WITHOUT ROWID;")
                .context("without rowid")?;
            ensure!(!definition.contains(';'));
            db.execute_batch(&format!(
                "{before}CREATE TABLE messages ({definition}) STRICT;{after}"
            ))?;
        } else {
            db.execute_batch(SCHEMA)?;
        }
        db.execute_batch(
            "CREATE TABLE fixture (id INTEGER PRIMARY KEY,identity BLOB NOT NULL) STRICT;
        INSERT INTO dialogs VALUES(1,zeroblob(32),zeroblob(32),0,zeroblob(128),zeroblob(8));",
        )?;
        if layout != "separate" {
            db.execute_batch("ALTER TABLE messages ADD COLUMN pending BLOB;")?;
        }
    }
    let without: i32 = db.query_row(
        "SELECT wr FROM pragma_table_list WHERE schema='main' AND name='messages'",
        [],
        |r| r.get(0),
    )?;
    ensure!((without == 0) == (layout == "inline-rowid"));
    Ok(db)
}
fn checkpoint(db: &Connection) -> Result<()> {
    let busy: i64 = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    ensure!(busy == 0);
    Ok(())
}
fn sessions<P: Persist>(db: &[Connection; 2]) -> Result<P> {
    let read = |side: usize, q: &str| db[side].query_row(q, [], |r| r.get::<_, Vec<u8>>(0));
    let state = "SELECT state FROM sessions WHERE dialog=1";
    let key = "SELECT identity FROM fixture WHERE id=1";
    P::restore(
        [read(0, state)?, read(1, state)?],
        [read(0, key)?, read(1, key)?],
    )
}

fn text(n: u64) -> [u8; 17] {
    let mut data = [b'a'; 17];
    data[..8].copy_from_slice(&n.to_le_bytes());
    data
}

fn insert(db: &Connection, n: u64, wire: Option<&[u8]>, inline: bool) -> Result<()> {
    let key = n.to_be_bytes();
    let mut id = [0; 32];
    id[..8].copy_from_slice(&key);
    let stmt = if inline {
        "INSERT INTO messages(dialog,outgoing,n,request,event,wire,pos,stamp,payload,binding,pending)
         VALUES(1,?1,?2,?3,?4,?4,?2,1798689661,?5,zeroblob(16),?6)"
    } else {
        "INSERT INTO messages(dialog,outgoing,n,request,event,wire,pos,stamp,payload,binding)
         VALUES(1,?1,?2,?3,?4,?4,?2,1798689661,?5,zeroblob(16))"
    };
    let input = text(n);
    let common = (&id[..16], id);
    if inline {
        db.execute(
            stmt,
            params![wire.is_some(), key, common.0, common.1, input, wire],
        )?;
    } else {
        db.execute(
            stmt,
            params![wire.is_some(), key, common.0, common.1, input],
        )?;
        if let Some(packet) = wire {
            db.execute(
                "INSERT INTO outbox(dialog,n,envelope) VALUES(1,?,?)",
                params![key, packet],
            )?;
        }
    }
    Ok(())
}

fn advance(db: &Connection, state: &[u8]) -> Result<()> {
    ensure!(db.execute("UPDATE sessions SET state=? WHERE dialog=1", [state])? == 1);
    ensure!(db.execute("UPDATE dialogs SET revision=revision+1 WHERE id=1", [])? == 1);
    Ok(())
}

fn pending(db: &Connection, inline: bool) -> Result<Vec<Vec<u8>>> {
    let mut q = db.prepare(if inline {
        "SELECT pending FROM messages WHERE pending IS NOT NULL ORDER BY n"
    } else {
        "SELECT envelope FROM outbox ORDER BY n"
    })?;
    Ok(q.query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn ack(db: &mut Connection, inline: bool) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute("INSERT INTO proofs VALUES (1,1,zeroblob(99))", [])?;
    let changed = if inline {
        tx.execute(
            "UPDATE messages SET pending=NULL,proof=1 WHERE outgoing=1 AND pending IS NOT NULL",
            [],
        )?
    } else {
        ensure!(tx.execute("DELETE FROM outbox WHERE dialog=1", [])? == N as usize);
        tx.execute("UPDATE messages SET proof=1 WHERE outgoing=1", [])?
    };
    ensure!(changed == N as usize);
    tx.execute("UPDATE dialogs SET revision=revision+1 WHERE id=1", [])?;
    tx.commit()?;
    Ok(())
}

fn rows(db: &Connection) -> Result<u64> {
    let mut q = db.prepare("SELECT n,payload FROM messages ORDER BY n")?;
    let mut rows = q.query([])?;
    let mut n = 0u64;
    while let Some(row) = rows.next()? {
        n += 1;
        ensure!(
            row.get::<_, Vec<u8>>(0)? == n.to_be_bytes() && row.get::<_, Vec<u8>>(1)? == text(n)
        );
    }
    Ok(n)
}

fn files(dir: &Path, suffix: &str) -> Result<u64> {
    let mut bytes = 0;
    for name in ["a", "b"] {
        bytes += fs::metadata(dir.join(format!("{name}.db{suffix}")))?.len();
    }
    Ok(bytes)
}
fn gate(event: serde_json::Value) -> Result<()> {
    println!("{event}");
    io::stdout().flush()?;
    let mut go = [0u8];
    io::stdin().read_exact(&mut go)?;
    ensure!(go == [1]);
    Ok(())
}

// Compare the cost of the same ledger and indexes at different page sizes.
// Roll back each sample. The logical page count is not a disk-write counter.
fn footprint(dir: &Path, keys: &Keys, page: u32, layout: &str) -> Result<()> {
    let mut db = open(&dir.join("ledger.db"), &keys[0], true, layout, page)?;
    let count = |d: &Connection| d.pragma_query_value(None, "page_count", |r| r.get::<_, i64>(0));
    let start = count(&db)?;
    let mut samples = vec![];
    let rows = 512u64;
    for len in [17, 128, 256, 512, 1024] {
        let tx = db.transaction()?;
        {
            let mut add=tx.prepare("INSERT INTO messages(dialog,outgoing,n,request,event,wire,pos,stamp,payload,binding)
                VALUES(1,0,?1,zeroblob(16),zeroblob(32),zeroblob(32),?1,1798689661,zeroblob(?2),zeroblob(16))")?;
            for n in 1..=rows {
                add.execute(params![n.to_be_bytes(), len])?;
            }
        }
        let growth = (count(&tx)? - start) * i64::from(page);
        samples.push(json!({"len":len,"growth":growth}));
        tx.rollback()?;
        ensure!(count(&db)? == start);
    }
    println!(
        "{}",
        json!({"page":page,"rows":rows,"ledger":samples,"layout":layout})
    );
    Ok(())
}

fn trial<P: Persist>(dir: &Path, keys: &Keys, mode: &str, layout: &str, page: u32) -> Result<()> {
    let inline = layout != "separate";
    let path = |n: &str| dir.join(format!("{n}.db"));
    let fresh = matches!(mode, "batch" | "loss" | "alternate" | "state");
    let mut db = [
        open(&path("a"), &keys[0], fresh, layout, page)?,
        open(&path("b"), &keys[1], fresh, layout, page)?,
    ];
    let version: String = db[0].pragma_query_value(None, "cipher_version", |r| r.get(0))?;
    ensure!(version.starts_with("4."));
    if fresh {
        let mut pair = P::prepare()?;
        ensure!(pair.deliver(false, b"hello")?.prekey);
        ensure!(!pair.deliver(true, b"ready")?.prekey);
        for (i, d) in db.iter().enumerate() {
            d.execute("INSERT INTO fixture VALUES(1,?)", [pair.identity(i)?])?;
            d.execute(
                "INSERT INTO sessions VALUES(1,?,zeroblob(16))",
                [pair.snapshot(i)?],
            )?;
            checkpoint(d)?;
        }
        let mut pair = sessions::<P>(&db)?;
        ensure!(files(dir, "-wal")? == 0);
        let initial = files(dir, "")?;
        for (d, name) in db.iter().zip(["a", "b"]) {
            let pages: u32 = d.pragma_query_value(None, "page_count", |r| r.get(0))?;
            ensure!(u64::from(pages) * u64::from(page) == fs::metadata(path(name))?.len());
        }
        gate(json!({"event":"ready","version":version,"page":page}))?;
        let alt = mode == "alternate";
        let state_only = mode == "state";
        for n in 1..=N {
            let tx = if alt { (n % 2 == 0) as usize } else { 0 };
            let rx = 1 - tx;
            let frame = pair.deliver(tx == 1, &text(n))?;
            ensure!(!frame.prekey);
            let write = db[tx].transaction()?;
            if !state_only {
                insert(&write, n, Some(&frame.body), inline)?;
            }
            advance(&write, &pair.snapshot(tx)?)?;
            write.commit()?;
            if alt {
                let save = db[rx].transaction()?;
                insert(&save, n, None, inline)?;
                advance(&save, &pair.snapshot(rx)?)?;
                save.commit()?;
            }
        }
        let sent = files(dir, "-wal")?;
        if mode == "loss" {
            ensure!(rows(&db[1])? == 0 && pending(&db[0], inline)?.len() == N as usize);
            // Receiver processed everything, but never flushed. Abandon both connections.
            std::process::exit(71);
        }
        if !alt && !state_only {
            let save = db[1].transaction()?;
            for n in 1..=N {
                insert(&save, n, None, inline)?;
            }
            advance(&save, &pair.snapshot(1)?)?;
            save.commit()?;
        }
        let received = files(dir, "-wal")?;
        if !alt && !state_only {
            ack(&mut db[0], inline)?;
        }
        let wal = files(dir, "-wal")?;
        for d in &db {
            checkpoint(d)?;
        }
        gate(
            json!({"event":"done","send":sent,"receive":received-sent,"ack":wal-received,
            "wal":wal,"initial_bytes":initial,"db_bytes":files(dir,"")?,"states":[pair.snapshot(0)?.len(),pair.snapshot(1)?.len()]}),
        )?;
        for d in &db {
            ensure!(rows(d)? == if state_only { 0 } else { N });
        }
        if mode == "batch" {
            ensure!(pending(&db[0], inline)?.is_empty());
        }
        if !state_only {
            sessions::<P>(&db)?.deliver(true, b"reopened")?;
        }
    } else {
        let mut pair = sessions::<P>(&db)?;
        let pending_frames = pending(&db[0], inline)?;
        ensure!(rows(&db[0])? == N);
        match mode {
            "replay" => {
                ensure!(rows(&db[1])? == 0 && pending_frames.len() == N as usize);
                let tx = db[1].transaction()?;
                for (i, frame) in pending_frames.iter().enumerate() {
                    let n = i as u64 + 1;
                    ensure!(pair.replay(frame)? == text(n));
                    insert(&tx, n, None, inline)?;
                }
                advance(&tx, &pair.snapshot(1)?)?;
                tx.commit()?;
                // Kill the receiver after COMMIT but before the sender gets its receipt.
                std::process::exit(72);
            }
            "confirm" => {
                ensure!(rows(&db[1])? == N && pending_frames.len() == N as usize);
                ack(&mut db[0], inline)?;
            }
            "verify" => {
                ensure!(rows(&db[1])? == N && pending_frames.is_empty());
                ensure!(
                    db[0].query_row("SELECT count(*) FROM messages WHERE proof=1", [], |r| r
                        .get::<_, i64>(0))?
                        == N as i64
                );
                ensure!(!pair.deliver(false, b"next")?.prekey);
                pair.deliver(true, b"next reply")?;
            }
            _ => bail!("unknown stage"),
        }
    }
    for d in &db {
        let result: String = d.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
        ensure!(result == "ok");
    }
    Ok(())
}

pub(super) fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(2);
    let engine = args.next().context("engine")?;
    let dir = args.next().context("path")?;
    let mode = args.next().context("mode")?;
    let layout = args.next().context("layout")?;
    let layout = layout.to_str().context("layout")?;
    ensure!(matches!(layout, "separate" | "inline" | "inline-rowid"));
    let page = args
        .next()
        .map(|s| s.to_string_lossy().parse::<u32>())
        .transpose()?
        .unwrap_or(4096);
    ensure!(matches!(page, 1024 | 2048 | 4096 | 8192) && args.next().is_none());
    let mut keys = Zeroizing::new([[0u8; 32]; 2]);
    for key in keys.iter_mut() {
        io::stdin().read_exact(key)?;
    }
    let dir = Path::new(&dir);
    ensure!(dir.is_dir() && dir.is_absolute());
    let mode = mode.to_str().context("mode")?;
    match engine.to_str() {
        Some("ledger") if mode == "footprint" => footprint(dir, &keys, page, layout),
        Some("olm") => trial::<Olm>(dir, &keys, mode, layout, page),
        Some("signal") => trial::<Signal>(dir, &keys, mode, layout, page),
        _ => bail!("unsupported storage engine"),
    }
}
