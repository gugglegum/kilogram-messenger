//! Open an existing encrypted profile strictly, or initialize a fresh directory.
use super::*;
use rusqlite::OpenFlags;
use std::fs::{self, File};

const SCHEMA: &str = include_str!("schema.sql");
pub(super) const FILE: &str = "history.db";

pub(super) fn schema_digest(db: &Connection) -> Result<Id> {
    let mut statement = db.prepare(
        "SELECT type,name,tbl_name,sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY type,name",
    )?;
    let rows = statement
        .query_map([], |r| {
            Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    digest(&rows)
}

fn initialize(db: &mut Connection, local: DeviceId) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    tx.execute(
        "INSERT INTO profile VALUES(1,?,?)",
        params![postcard::to_allocvec(&local)?, schema_digest(&tx)?],
    )?;
    install_peer_reads(&tx)?;
    install_receipt_times(&tx)?;
    install_profiles_and_files(&tx)?;
    install_queue(&tx)?;
    tx.commit()?;
    Ok(())
}

fn validate(db: &Connection, local: DeviceId) -> Result<i64> {
    let app: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    ensure!(
        app == 1262965298 && matches!(version, 3..=7),
        "not a supported Kilogram profile"
    );
    let (device, schema): (Vec<u8>, Id) = db.query_row(
        "SELECT device,schema_digest FROM profile WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(decode::<DeviceId>(&device)? == local, "wrong local device");
    ensure!(schema_digest(db)? == schema, "profile schema changed");
    let has_reads: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='peer_reads')",
        [],
        |row| row.get(0),
    )?;
    let has_times: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='receipt_times')",
        [],
        |row| row.get(0),
    )?;
    let has_files: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='file_parts')",
        [],
        |row| row.get(0),
    )?;
    let has_queue: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='file_queue')",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        has_queue == (version >= 7)
            && has_reads == (version >= 4)
            && has_times == (version >= 5)
            && has_files == (version >= 6),
        "profile version mismatch"
    );
    Ok(version)
}

fn install_queue(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE file_queue (
        id INTEGER PRIMARY KEY,
        scope BLOB NOT NULL REFERENCES contacts(scope) ON DELETE CASCADE,
        token BLOB NOT NULL CHECK(length(token)=32),
        offer TEXT NOT NULL, received INTEGER NOT NULL CHECK(received>=0),
        UNIQUE(scope,token)
    ) STRICT;
    CREATE INDEX file_pending ON file_queue(scope,id);
    PRAGMA user_version=7;",
    )?;
    ensure!(
        tx.execute(
            "UPDATE profile SET schema_digest=? WHERE id=1",
            [schema_digest(tx)?]
        )? == 1
    );
    Ok(())
}

// Both paths start with the checked v3 schema. No history backfill for reads.
fn install_peer_reads(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE peer_reads (
            scope BLOB PRIMARY KEY REFERENCES contacts(scope),
            through BLOB NOT NULL CHECK(length(through)=8)
        ) STRICT, WITHOUT ROWID;
        PRAGMA user_version=4;",
    )?;
    ensure!(
        tx.execute(
            "UPDATE profile SET schema_digest=? WHERE id=1",
            [schema_digest(tx)?]
        )? == 1,
        "missing profile"
    );
    Ok(())
}

// No backfill. Legacy proof rows have an unknown time, and the first new
// read interval must start strictly after any pre-existing read boundary.
fn install_receipt_times(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE proofs ADD COLUMN observed INTEGER;
         CREATE TABLE receipt_times (
            scope BLOB NOT NULL REFERENCES contacts(scope),
            reading INTEGER NOT NULL CHECK(reading IN (0,1)),
            through BLOB NOT NULL CHECK(length(through)=8),
            after_n BLOB NOT NULL CHECK(length(after_n)=8 AND after_n < through),
            observed INTEGER NOT NULL,
            PRIMARY KEY(scope,reading,through)
         ) STRICT, WITHOUT ROWID;
         PRAGMA user_version=5;",
    )?;
    ensure!(
        tx.execute(
            "UPDATE profile SET schema_digest=? WHERE id=1",
            [schema_digest(tx)?]
        )? == 1,
        "missing profile"
    );
    Ok(())
}

// Optional metadata stays inside SQLCipher. Existing contacts retain their local
// aliases. A transfer is scoped to the paired generation, including on deletion.
// A one-time index build avoids scanning other chats for each deleted proof.
fn install_profiles_and_files(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE profile ADD COLUMN presentation BLOB;
         ALTER TABLE contacts ADD COLUMN presentation BLOB;
         CREATE INDEX proof_owner ON proofs(dialog);
         CREATE INDEX proof_references ON messages(proof) WHERE proof IS NOT NULL;
         CREATE TABLE file_parts (
            scope BLOB NOT NULL REFERENCES contacts(scope) ON DELETE CASCADE,
            token BLOB NOT NULL CHECK(length(token)=32),
            source INTEGER NOT NULL CHECK(source IN (0,1)),
            part INTEGER NOT NULL,
            data BLOB NOT NULL,
            PRIMARY KEY(scope,token,source,part)
         ) STRICT, WITHOUT ROWID;
         PRAGMA user_version=6;",
    )?;
    ensure!(
        tx.execute(
            "UPDATE profile SET schema_digest=? WHERE id=1",
            [schema_digest(tx)?]
        )? == 1,
        "missing profile"
    );
    Ok(())
}

fn unlock(db: &Connection, key: &Id) -> Result<()> {
    // SQLCipher raw-key notation through sqlite3_key_v2. No SQL string,
    // command line, textual passphrase or extra password KDF.
    const HEX: &[u8] = b"0123456789abcdef";
    let mut raw = Zeroizing::new([0u8; 67]);
    raw[..2].copy_from_slice(b"x'");
    for (i, b) in key.iter().enumerate() {
        raw[2 + 2 * i] = HEX[usize::from(b >> 4)];
        raw[3 + 2 * i] = HEX[usize::from(b & 15)];
    }
    raw[66] = b'\'';
    db.key(Some("main"), raw.as_slice(), false)?;
    let version: String = db.query_row("PRAGMA cipher_version", [], |r| r.get(0))?;
    ensure!(version.starts_with("4."), "SQLCipher 4 required");
    let hmac: String = db.query_row("PRAGMA cipher_use_hmac", [], |r| r.get(0))?;
    let header: String = db.query_row("PRAGMA cipher_plaintext_header_size", [], |r| r.get(0))?;
    let size: String = db.query_row("PRAGMA cipher_page_size", [], |r| r.get(0))?;
    ensure!(
        hmac == "1" && header == "0" && size == "4096",
        "unexpected SQLCipher settings"
    );
    Ok(())
}

impl Database {
    pub(super) fn connect(path: &Path, local: DeviceId, key: &Id, create: bool) -> Result<Self> {
        let lock_path = path.join("writer.lock");
        let lock = File::options()
            .read(true)
            .write(true)
            .create_new(create)
            .open(lock_path)?;
        lock.try_lock().context("profile already in use")?;
        let file = path.join(FILE);
        if create {
            File::create_new(&file)?;
        } else {
            ensure!(
                fs::metadata(&file)?.len() >= 4096,
                "empty or truncated profile"
            );
        }
        let mut db = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        unlock(&db, key)?;
        // Keep the SQLite writer lock as well as the profile directory lease.
        let locking: String = db.query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))?;
        ensure!(locking == "exclusive", "exclusive writer required");
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;
            PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;",
        )?;
        if !create {
            validate(&db, local)?;
        }
        let mode: String = db.query_row(
            if create {
                "PRAGMA journal_mode=WAL"
            } else {
                "PRAGMA journal_mode"
            },
            [],
            |r| r.get(0),
        )?;
        ensure!(mode == "wal", "profile requires WAL");
        for (setting, expected) in [
            ("synchronous", 2),
            ("foreign_keys", 1),
            ("temp_store", 2),
            ("trusted_schema", 0),
        ] {
            let actual: i64 = db.pragma_query_value(None, setting, |r| r.get(0))?;
            ensure!(actual == expected, "incorrect {setting}");
        }
        db.execute_batch("PRAGMA wal_autocheckpoint=256; PRAGMA journal_size_limit=1048576;")?;
        if create {
            initialize(&mut db, local)?;
            ensure!(validate(&db, local)? == 7);
        } else if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? < 7 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if validate(&tx, local)? == 3 {
                install_peer_reads(&tx)?;
            }
            if validate(&tx, local)? == 4 {
                install_receipt_times(&tx)?;
            }
            if validate(&tx, local)? == 5 {
                install_profiles_and_files(&tx)?;
            }
            ensure!(validate(&tx, local)? == 6);
            install_queue(&tx)?;
            ensure!(validate(&tx, local)? == 7);
            tx.commit()?;
        }
        Ok(Self(Rc::new(Shared {
            db,
            local,
            binding: binding_key(key),
            active: RefCell::default(),
            uncertain: Cell::new(false),
            #[cfg(test)]
            lose_commit_reply: Cell::new(false),
            _lock: lock,
        })))
    }
}
