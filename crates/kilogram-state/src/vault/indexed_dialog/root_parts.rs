//! One current root, two independently sealed records, no delta chain.
//! The hot record under ANCHOR authenticates the exact encrypted directory
//! record in a separate redb table. Both belong to the same transaction.
//! Full anchors still open; a reader unaware of this encoding rejects its tag.
use super::*;
use std::sync::Arc;

const DIRECTORY: TableDefinition<&str, &[u8]> = TableDefinition::new("od2-root-directory-v1");
const KEY: &str = "current";
const TAG: &[u8] = b"\0KGROOT\x01";
const CAP: usize = 16 * 1024;
const PART_CAP: usize = CAP + 128;

fn directory_aad(incarnation: Id) -> Vec<u8> {
    let mut aad = b"kilogram:a3:v5:root-directory:v1\0".to_vec();
    aad.extend(incarnation);
    aad
}

pub(super) struct DirectoryRecord {
    plain: Zeroizing<Vec<u8>>,
    raw: Vec<u8>,
    // Computed at construction from this immutable ciphertext only.
    digest: Id,
}

impl DirectoryRecord {
    fn matches(&self, sections: [&[u8]; 4]) -> bool {
        let mut input = Reader::new(&self.plain);
        for bytes in sections {
            if input.u16().ok().map(usize::from) != Some(bytes.len())
                || input.take(bytes.len()).ok() != Some(bytes)
            {
                return false;
            }
        }
        input.end().is_ok()
    }
}

// Validation and packing share one encoding. Only the transaction stamp can
// change in between, and only after duplicate detection.
pub(super) struct CheckedRoot {
    bytes: Zeroizing<Vec<u8>>,
    cuts: [usize; 6],
}

impl CheckedRoot {
    pub fn check(root: &Root) -> Result<Option<Self>> {
        if !root.layout.scoped() {
            root.check()?;
            return Ok(None);
        }
        let mut cuts = [0; 6];
        let bytes = root.checked_sections(&mut cuts)?;
        Ok(Some(Self { bytes, cuts }))
    }
}

pub(super) type Directory = Option<Arc<DirectoryRecord>>;

pub(super) fn raw(record: &Directory) -> Option<&[u8]> {
    record.as_ref().map(|r| r.raw.as_slice())
}

pub(super) fn load(tx: &redb::ReadTransaction) -> Result<Option<Vec<u8>>> {
    let table = match tx.open_table(DIRECTORY) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(e) => return Err(db(e)),
    };
    let row = table
        .get(KEY)
        .map_err(db)?
        .ok_or(Error::Integrity("missing root directory"))?;
    if row.value().len() > PART_CAP {
        return Err(Error::Integrity("root directory bound"));
    }
    Ok(Some(row.value().to_vec()))
}

fn append(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
}

pub(super) struct PackedRoot {
    canonical: Zeroizing<Vec<u8>>,
    pub directory: Directory,
    hot: Option<Zeroizing<Vec<u8>>>,
}

impl PackedRoot {
    pub fn payload(&self) -> &[u8] {
        self.hot.as_deref().unwrap_or(&self.canonical)
    }

    pub fn new(
        root: &Root,
        key: &Id,
        prior: &Directory,
        checked: Option<CheckedRoot>,
    ) -> Result<Self> {
        if !root.layout.scoped() {
            if prior.is_some() {
                return Err(Error::Integrity("root layout regression"));
            }
            return Ok(Self {
                canonical: root.encode(),
                directory: None,
                hot: None,
            });
        }
        let (canonical, cuts) = if let Some(CheckedRoot { mut bytes, cuts }) = checked {
            bytes[cuts[0]..cuts[1]].copy_from_slice(&root.commit_stamp());
            (bytes, cuts)
        } else {
            let mut cuts = [0; 6];
            (root.encode_sections(&mut cuts), cuts)
        };
        if root.contacts.is_none() || canonical.len() > CAP {
            return Err(Error::Bound("contacts anchor cap"));
        }
        let [a, b, c, d, e, f] = cuts;
        // Identity, directory, quotas, inactive legacy ledgers and upgrades.
        let fixed = [
            &canonical[..a],
            &canonical[b..c],
            &canonical[d..e],
            &canonical[f..],
        ];
        let variable_len = (b - a) + (d - c) + (f - e);
        let directory = match prior {
            Some(old) if old.matches(fixed) => Arc::clone(old),
            _ => {
                let fixed_len = canonical.len() - variable_len + 8;
                let mut plain = Zeroizing::new(Vec::with_capacity(fixed_len));
                for bytes in fixed {
                    append(&mut plain, bytes);
                }
                let raw = seal(key, &directory_aad(root.incarnation), &plain)?;
                Arc::new(DirectoryRecord {
                    digest: *blake3::hash(&raw).as_bytes(),
                    raw,
                    plain,
                })
            }
        };
        let mut hot = Zeroizing::new(Vec::with_capacity(TAG.len() + 32 + 6 + variable_len));
        hot.extend_from_slice(TAG);
        hot.extend_from_slice(&directory.digest);
        // Generation + commit identity, tree summaries, scoped lanes.
        for bytes in [&canonical[a..b], &canonical[c..d], &canonical[e..f]] {
            append(&mut hot, bytes);
        }
        Ok(Self {
            canonical,
            directory: Some(directory),
            hot: Some(hot),
        })
    }

    pub fn plan(&self, old: Option<&[u8]>, plan: &mut usize) -> Result<usize> {
        let new = raw(&self.directory);
        if new == old {
            return Ok(0);
        }
        let bytes = new.ok_or(Error::Integrity("missing directory replacement"))?;
        plan_entry(plan, 3, KEY.as_bytes(), old, new)?;
        Ok(bytes.len())
    }

    pub fn install(&self, tx: &redb::WriteTransaction, old: Option<&[u8]>) -> Result<()> {
        let Some(new) = raw(&self.directory) else {
            return Ok(());
        };
        let mut table = tx.open_table(DIRECTORY).map_err(db)?;
        if table.get(KEY).map_err(db)?.as_ref().map(|r| r.value()) != old {
            return Err(Error::StaleGeneration);
        }
        if old != Some(new) {
            table.insert(KEY, new).map_err(db)?;
        }
        Ok(())
    }
}

fn section<'a>(input: &mut Reader<'a>, target: &mut Vec<u8>) -> Result<()> {
    let n = usize::from(input.u16()?);
    if n > CAP - target.len() {
        return Err(Error::Integrity("split root length"));
    }
    target.extend_from_slice(input.take(n)?);
    Ok(())
}

pub(super) fn decode(
    key: &Id,
    incarnation: Id,
    payload: &[u8],
    stored: Option<&[u8]>,
) -> Result<(Root, Directory)> {
    let Some(rest) = payload.strip_prefix(TAG) else {
        if stored.is_some() {
            return Err(Error::Integrity("unexpected root directory"));
        }
        return Ok((Root::decode(payload)?, None));
    };
    let raw = stored.ok_or(Error::Integrity("root directory absent"))?;
    let mut hot = Reader::new(rest);
    let digest = *blake3::hash(raw).as_bytes();
    if hot.id()? != digest {
        return Err(Error::Integrity("root directory binding"));
    }
    let plain = open(key, &directory_aad(incarnation), raw, PART_CAP)?;
    let mut fixed = Reader::new(&plain);
    let mut canonical = Zeroizing::new(Vec::with_capacity(CAP));
    for _ in 0..3 {
        section(&mut fixed, &mut canonical)?;
        section(&mut hot, &mut canonical)?;
    }
    section(&mut fixed, &mut canonical)?;
    fixed.end()?;
    hot.end()?;
    let root = Root::decode(&canonical)?;
    if !root.layout.scoped() || root.incarnation != incarnation {
        return Err(Error::Integrity("split root layout"));
    }
    let directory = Some(Arc::new(DirectoryRecord {
        plain,
        digest,
        raw: raw.into(),
    }));
    let check = PackedRoot::new(&root, key, &directory, None)?;
    if check.payload() != payload || self::raw(&check.directory) != Some(raw) {
        return Err(Error::Integrity("noncanonical split root"));
    }
    Ok((root, directory))
}

#[cfg(test)]
pub(super) fn exercise_directory(store: &IndexedDialogVault) -> Result<()> {
    let get = || -> Result<Root> {
        let tx = store.vault.database.begin_read().map_err(db)?;
        let meta = tx.open_table(META_TABLE).map_err(db)?;
        read_root(
            &tx,
            &meta,
            &store.vault.master_key.0,
            RootLayout::Runtime6,
        )
    };
    let set = |bytes: Option<&[u8]>| -> Result<()> {
        let tx = store.vault.database.begin_write().map_err(db)?;
        {
            let mut table = tx.open_table(DIRECTORY).map_err(db)?;
            if let Some(b) = bytes {
                table.insert(KEY, b).map_err(db)?;
            } else {
                table.remove(KEY).map_err(db)?;
            }
        }
        tx.commit().map_err(db)
    };
    let published = store
        .published_anchor
        .as_ref()
        .ok_or(Error::OwnerMismatch)?;
    let dir = published.directory.as_ref().ok_or(Error::OwnerMismatch)?;
    let inc = store.root.incarnation;
    let key = &store.crypto.value;
    let packed = PackedRoot::new(&store.root, key, &published.directory, None)?;
    let old = store.root.encode();
    assert!(decode(key, inc, &old, None)?.0.encode() == old);
    assert!(decode(key, inc, &old, Some(&dir.raw)).is_err());
    assert!(decode(key, inc, packed.payload(), None).is_err());
    let other = seal(key, &directory_aad(inc), &dir.plain)?;
    let mut broken = dir.raw.clone();
    broken[25] ^= 1;
    for replacement in [Some(other.as_slice()), Some(broken.as_slice()), None] {
        set(replacement)?;
        assert!(get().is_err());
        let tx = store.vault.database.begin_write().map_err(db)?;
        assert!(matches!(
            packed.install(&tx, Some(&dir.raw)),
            Err(Error::StaleGeneration)
        ));
        tx.abort().map_err(db)?;
    }
    set(Some(&dir.raw))?;
    assert!(get()?.encode() == store.root.encode());
    Ok(())
}
