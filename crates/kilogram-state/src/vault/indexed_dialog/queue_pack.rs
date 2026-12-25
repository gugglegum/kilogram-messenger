//! One bounded, authenticated set of physical replacements. Existing envelopes
//! keep their original addresses, AAD and verification path. No deletion,
//! deferred durability, unbounded log or dependence on a later flush.
//! A writer unaware of the wrapper cannot decode the new anchor.
use super::*;
use std::sync::Arc;

pub(super) const KEY: &str = "od2-queue-pack-v1";
const TAG: &[u8] = b"\0KGQP\x01";
const CAP: usize = 8 * 1024;
const MAX_ROWS: usize = 64;
type Rows = BTreeMap<Id, Vec<u8>>;
type Changes = BTreeMap<Id, Option<Vec<u8>>>;
pub(super) type Pack = Option<Arc<QueuePack>>;

pub(super) struct QueuePack {
    raw: Vec<u8>,
    pub nodes: Rows,
    pub values: Rows,
}

pub(super) fn raw(pack: &Pack) -> Option<&[u8]> {
    pack.as_ref().map(|p| p.raw.as_slice())
}

// Isolate the oversized value. Otherwise redb splits the hot anchor and
// sentinel from this leaf and must rewrite a branch on each queue commit.
const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new(KEY);

fn unique<'a>(inline: Option<&'a [u8]>, separate: Option<&'a [u8]>) -> Result<Option<&'a [u8]>> {
    match (inline, separate) {
        (Some(_), Some(_)) => Err(Error::Integrity("duplicate queue pack")),
        (Some(raw), _) | (_, Some(raw)) if raw.len() > CAP => {
            Err(Error::Integrity("queue pack cap"))
        }
        _ => Ok(inline.or(separate)),
    }
}

// Previously committed packs in the metadata table remain readable until
// folded. Never choose between two competing versions, even if identical.
pub(super) fn load<M: ReadableTable<&'static str, &'static [u8]>>(
    tx: &redb::ReadTransaction,
    meta: &M,
) -> Result<Option<Vec<u8>>> {
    let old = meta.get(KEY).map_err(db)?;
    let row = match tx.open_table(TABLE) {
        Ok(table) => table.get(KEY).map_err(db)?,
        Err(redb::TableError::TableDoesNotExist(_)) => None,
        Err(e) => return Err(db(e)),
    };
    Ok(unique(
        old.as_ref().map(|g| g.value()),
        row.as_ref().map(|g| g.value()),
    )?
    .map(<[u8]>::to_vec))
}

pub(super) fn install(
    tx: &redb::WriteTransaction,
    meta: &mut redb::Table<'_, &'static str, &'static [u8]>,
    prior: &Pack,
    next: &Pack,
) -> Result<()> {
    if prior.is_none() && next.is_none() {
        return Ok(());
    }
    let mut table = tx.open_table(TABLE).map_err(db)?;
    let legacy = {
        let old = meta.get(KEY).map_err(db)?;
        let row = table.get(KEY).map_err(db)?;
        if unique(
            old.as_ref().map(|g| g.value()),
            row.as_ref().map(|g| g.value()),
        )? != raw(prior)
        {
            return Err(Error::Integrity("queue pack changed"));
        }
        old.is_some()
    };
    if legacy {
        meta.remove(KEY).map_err(db)?;
    }
    if let Some(bytes) = raw(next) {
        table.insert(KEY, bytes).map_err(db)?;
    } else if !legacy {
        table.remove(KEY).map_err(db)?;
    }
    Ok(())
}

pub(super) fn create(nodes: &Changes, values: &Changes) -> Option<Arc<QueuePack>> {
    let mut bytes = Vec::with_capacity(CAP);
    let mut groups = [Rows::new(), Rows::new()];
    for (rows, saved) in [nodes, values].into_iter().zip(&mut groups) {
        if rows.is_empty() || rows.len() > MAX_ROWS {
            return None;
        }
        bytes.push(rows.len() as u8);
        for (k, v) in rows {
            let v = v.as_ref()?;
            if v.len() < 41 || v.len() > CAP || bytes.len() + 34 + v.len() > CAP {
                return None;
            }
            bytes.extend_from_slice(k);
            bytes.extend_from_slice(&(v.len() as u16).to_be_bytes());
            bytes.extend_from_slice(v);
            saved.insert(*k, v.clone());
        }
    }
    let [nodes, values] = groups;
    Some(Arc::new(QueuePack {
        raw: bytes,
        nodes,
        values,
    }))
}

fn parse(raw: Vec<u8>) -> Result<Arc<QueuePack>> {
    fn group(r: &mut Reader<'_>) -> Result<Rows> {
        let n = usize::from(r.byte()?);
        if !(1..=MAX_ROWS).contains(&n) {
            return Err(Error::Integrity("queue pack count"));
        }
        let mut rows = Rows::new();
        for _ in 0..n {
            let key = r.id()?;
            let len = usize::from(r.u16()?);
            if len < 41 || rows.last_key_value().is_some_and(|(prev, _)| prev >= &key) {
                return Err(Error::Integrity("queue pack order/length"));
            }
            rows.insert(key, r.take(len)?.to_vec());
        }
        Ok(rows)
    }
    let mut r = Reader::new(&raw);
    let nodes = group(&mut r)?;
    let values = group(&mut r)?;
    r.end()?;
    Ok(Arc::new(QueuePack { raw, nodes, values }))
}

pub(super) fn wrap(pack: &QueuePack, payload: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(TAG.len() + 32 + payload.len()));
    out.extend_from_slice(TAG);
    out.extend_from_slice(blake3::hash(&pack.raw).as_bytes());
    out.extend_from_slice(payload);
    out
}

pub(super) fn unwrap<'a>(plain: &'a [u8], stored: Option<&[u8]>) -> Result<(&'a [u8], Pack)> {
    match (plain.strip_prefix(TAG), stored) {
        (None, None) => Ok((plain, None)),
        (Some(tail), Some(raw))
            if raw.len() <= CAP
                && tail.get(..32) == Some(blake3::hash(raw).as_bytes().as_slice()) =>
        {
            Ok((&tail[32..], Some(parse(raw.to_vec())?)))
        }
        _ => Err(Error::Integrity("queue pack binding")),
    }
}

// Rows touched again (including deletes) already have their original physical
// lengths accounted for by OverlaySize. Only install the disjoint remainder.
pub(super) fn fold<T: ReadableTable<&'static [u8], &'static [u8]>>(
    plan: &mut usize,
    table: &T,
    prior: &Rows,
    writes: &mut Changes,
) -> Result<()> {
    for (key, value) in prior {
        if let std::collections::btree_map::Entry::Vacant(slot) = writes.entry(*key) {
            let old = table.get(key.as_slice()).map_err(db)?;
            plan_entry(plan, 0, key, old.as_ref().map(|g| g.value()), Some(value))?;
            slot.insert(Some(value.clone()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_and_separate_packs_have_one_exact_owner() -> Result<()> {
        let database = Database::builder()
            .create_with_backend(redb::backends::InMemoryBackend::new())
            .map_err(db)?;
        let rows = Changes::from([([1; 32], Some(vec![2; 41]))]);
        let pack = create(&rows, &rows);
        let bytes = raw(&pack).ok_or(Error::Integrity("pack creation"))?;
        let read = || -> Result<Option<Vec<u8>>> {
            let tx = database.begin_read().map_err(db)?;
            let meta = tx.open_table(META_TABLE).map_err(db)?;
            load(&tx, &meta)
        };
        let tx = database.begin_write().map_err(db)?;
        tx.open_table(META_TABLE)
            .map_err(db)?
            .insert(KEY, bytes)
            .map_err(db)?;
        tx.commit().map_err(db)?;
        assert_eq!(read()?.as_deref(), Some(bytes));

        // The next writer folds the legacy pack, then publishes a new one
        // separately. An aborted or inconsistent writer cannot replace it.
        for (prior, next) in [(&pack, &None), (&None, &pack)] {
            let tx = database.begin_write().map_err(db)?;
            let mut meta = tx.open_table(META_TABLE).map_err(db)?;
            install(&tx, &mut meta, prior, next)?;
            drop(meta);
            tx.commit().map_err(db)?;
            assert_eq!(read()?.as_deref(), raw(next));
        }
        let tx = database.begin_write().map_err(db)?;
        {
            let mut meta = tx.open_table(META_TABLE).map_err(db)?;
            assert!(meta.get(KEY).map_err(db)?.is_none());
            assert!(install(&tx, &mut meta, &None, &pack).is_err());
            install(&tx, &mut meta, &pack, &None)?;
        }
        tx.abort().map_err(db)?;
        assert_eq!(read()?.as_deref(), Some(bytes));
        let tx = database.begin_write().map_err(db)?;
        tx.open_table(META_TABLE)
            .map_err(db)?
            .insert(KEY, bytes)
            .map_err(db)?;
        tx.commit().map_err(db)?;
        assert!(read().is_err());
        let tx = database.begin_write().map_err(db)?;
        let mut meta = tx.open_table(META_TABLE).map_err(db)?;
        assert!(install(&tx, &mut meta, &pack, &None).is_err());
        Ok(())
    }

    #[test]
    fn exact_binding_cap_and_no_tombstones() -> Result<()> {
        let mut rows = Changes::from([([1; 32], Some(vec![2; 41])), ([3; 32], Some(vec![4; 41]))]);
        let pack = create(&rows, &rows).ok_or(Error::Integrity("pack creation"))?;
        let root = wrap(&pack, b"root");
        let (payload, reopened) = unwrap(&root, Some(&pack.raw))?;
        assert_eq!(payload, b"root");
        assert_eq!(raw(&reopened), Some(pack.raw.as_slice()));
        assert!(unwrap(&root, None).is_err());
        assert!(unwrap(b"root", Some(&pack.raw)).is_err());
        let mut bad = pack.raw.clone();
        bad[1] ^= 1;
        assert!(unwrap(&root, Some(&bad)).is_err());
        bad = pack.raw.clone();
        bad[76..108].fill(1);
        assert!(parse(bad).is_err());
        let mut extra = pack.raw.clone();
        extra.push(0);
        assert!(parse(extra).is_err());
        rows.insert([1; 32], Some(vec![2; CAP]));
        assert!(create(&rows, &rows).is_none());
        rows.insert([1; 32], None);
        assert!(create(&rows, &rows).is_none());
        Ok(())
    }
}
