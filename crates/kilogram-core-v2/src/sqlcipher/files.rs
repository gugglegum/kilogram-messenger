//! A blob belongs to one pairing generation. A remote request can only
//! read a local offer for that exact contact, never a downloaded cache entry.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) const PART: usize = 60 * 1024;
pub(super) fn insert(
    tx: &Transaction<'_>,
    scope: Id,
    token: Id,
    local: bool,
    content: &[u8],
) -> Result<()> {
    let mut statement = tx
        .prepare_cached("INSERT INTO file_parts(scope,token,source,part,data) VALUES(?,?,?,?,?)")?;
    for (part, bytes) in content.chunks(PART).enumerate() {
        statement.execute(params![scope, token, local, u32::try_from(part)?, bytes])?;
    }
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

    pub(crate) fn store_file(&self, scope: Id, token: Id, content: &[u8]) -> Result<()> {
        let shared = &self.database.0;
        shared.check()?;
        shared.atomic(|tx| insert(tx, scope, token, false, content))?;
        Ok(())
    }
}
