//! In-progress transfers live in SQLCipher, scoped to the exact pairing.
//! Never serve a downloaded blob or expose it before the final digest check.
use super::*;
use rusqlite::OptionalExtension;
use std::io::{Read, Seek};

pub(crate) const PART: usize = 60 * 1024;

pub(crate) struct Upload {
    pub file: std::fs::File,
    pub len: usize,
    pub digest: Id,
}

pub(super) fn insert(tx: &Transaction<'_>, scope: Id, token: Id, upload: &Upload) -> Result<()> {
    let mut file = &upload.file;
    file.rewind()?;
    let mut bytes = vec![0; PART];
    let mut hash = blake3::Hasher::new();
    let mut statement = tx
        .prepare_cached("INSERT INTO file_parts(scope,token,source,part,data) VALUES(?,?,1,?,?)")?;
    for (part, start) in (0..upload.len).step_by(PART).enumerate() {
        let buf = &mut bytes[..(upload.len - start).min(PART)];
        file.read_exact(buf)?;
        hash.update(buf);
        statement.execute(params![scope, token, u32::try_from(part)?, &*buf])?;
    }
    ensure!(
        file.read(&mut bytes[..1])? == 0 && hash.finalize().as_bytes() == &upload.digest,
        "file changed"
    );
    Ok(())
}

pub(super) fn enqueue(tx: &Transaction<'_>, scope: Id, token: Id, offer: &str) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO file_queue(scope,token,offer,received)
        SELECT ?1,?2,?3,0 WHERE NOT EXISTS(
        SELECT 1 FROM file_parts WHERE scope=?1 AND token=?2 AND source=0 AND part=0)
        ON CONFLICT(scope,token) DO NOTHING",
    )?
    .execute(params![scope, token, offer])?;
    Ok(())
}

impl WindowsProfile {
    pub(crate) fn file_part(
        &self,
        scope: Id,
        token: Id,
        local: bool,
        part: u32,
    ) -> Result<Option<Vec<u8>>> {
        let shared = &self.database.0;
        shared.check()?;
        Ok(shared
            .db
            .prepare_cached(
                "SELECT data FROM file_parts WHERE scope=? AND token=? AND source=? AND part=?",
            )?
            .query_row(params![scope, token, local, part], |row| row.get(0))
            .optional()?)
    }

    pub(crate) fn queue_file(&self, scope: Id, token: Id, offer: &str) -> Result<()> {
        self.database
            .0
            .atomic(|tx| enqueue(tx, scope, token, offer))?;
        Ok(())
    }

    pub(crate) fn next_file(&self, scope: Id) -> Result<Option<(String, usize)>> {
        let shared = &self.database.0;
        shared.check()?;
        Ok(shared
            .db
            .prepare_cached(
                "SELECT offer,received FROM file_queue WHERE scope=? ORDER BY id LIMIT 1",
            )?
            .query_row([scope], |row| {
                Ok((row.get(0)?, row.get::<_, u32>(1)? as usize))
            })
            .optional()?)
    }

    pub(crate) fn contains_file(&self, scope: Id, token: Id, source: bool) -> Result<bool> {
        let shared = &self.database.0;
        shared.check()?;
        Ok(shared.db.prepare_cached("SELECT EXISTS(SELECT 1 FROM file_parts WHERE scope=?1 AND token=?2 AND source=?3 AND part=0)
          AND (?3 OR NOT EXISTS(SELECT 1 FROM file_queue WHERE scope=?1 AND token=?2))")?
          .query_row(params![scope,token,source],|row|row.get(0))?)
    }

    pub(crate) fn discard_file(&self, scope: Id, token: Id) -> Result<()> {
        self.database.0.atomic(|tx| {
            ensure!(
                tx.execute(
                    "DELETE FROM file_queue WHERE scope=? AND token=?",
                    params![scope, token]
                )? == 1
            );
            tx.execute(
                "DELETE FROM file_parts WHERE scope=? AND token=? AND source=0",
                params![scope, token],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    // One transaction per receive window. Neither the checkpoint nor the
    // last part can become visible separately on crash.
    pub(crate) fn save_window(
        &self,
        scope: Id,
        token: Id,
        start: usize,
        data: &[u8],
        last: bool,
    ) -> Result<()> {
        ensure!(
            start.is_multiple_of(PART)
                && !data.is_empty()
                && (last || data.len().is_multiple_of(PART))
        );
        self.database.0.atomic(|tx| {
            let changed = if last {
                tx.execute(
                    "DELETE FROM file_queue WHERE scope=? AND token=? AND received=?",
                    params![scope, token, u32::try_from(start)?],
                )?
            } else {
                tx.execute(
                    "UPDATE file_queue SET received=? WHERE scope=? AND token=? AND received=?",
                    params![
                        u32::try_from(start + data.len())?,
                        scope,
                        token,
                        u32::try_from(start)?
                    ],
                )?
            };
            ensure!(changed == 1, "unexpected file offset");
            let mut statement = tx.prepare_cached(
                "INSERT INTO file_parts(scope,token,source,part,data) VALUES(?,?,0,?,?)",
            )?;
            for (i, buf) in data.chunks(PART).enumerate() {
                statement.execute(params![scope, token, u32::try_from(start / PART + i)?, buf])?;
            }
            Ok(())
        })?;
        Ok(())
    }
}
