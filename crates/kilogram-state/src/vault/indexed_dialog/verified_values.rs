//! One Work's proofs. Only specifically allowed records can seed the open Vault's
//! bounded memo after commit. No transaction proof survives publication.
use super::{Error, Id, Result, Summary, tree};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

pub(super) const ENTRY_CAP: usize = 128;
pub(super) const BYTE_CAP: usize = 1024 * 1024;
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Version {
    pub hash: Id,
    pub length: u64,
    pub charge: u64,
    pub reserved: u64,
    pub owner: u8,
    pub segment: Option<super::history_segments::Position>,
}
impl Version {
    pub fn of(node: &tree::Node) -> Result<Self> {
        match node.body {
            tree::Body::Leaf {
                hash,
                length,
                charge,
                reserved,
                owner,
                segment,
            } => Ok(Self {
                hash,
                length,
                charge,
                reserved,
                owner,
                segment,
            }),
            _ => Err(Error::Integrity("cached value leaf")),
        }
    }
}
struct Entry {
    root: Summary,
    version: Option<Version>,
    plain: Option<Zeroizing<Vec<u8>>>,
    issued: Option<Issued>,
}

// Captured only by a successful local seal. This is discarded along with
// the transaction entry on replacement, eviction, scope change or abort.
struct Issued {
    address: Id,
    aad: Box<[u8]>,
    raw: Box<[u8]>,
    namespace: super::Namespace,
}

impl Issued {
    fn bytes(&self) -> usize {
        self.aad.len() + self.raw.len()
    }
}
#[derive(Default)]
pub(super) struct VerifiedValues {
    entries: BTreeMap<(u16, Id), Entry>,
    bytes: usize,
}
impl VerifiedValues {
    pub fn stamp(&self, scope: u16, key: Id) -> Option<(Summary, Option<Version>)> {
        self.entries.get(&(scope, key)).map(|e| (e.root, e.version))
    }
    pub fn copy(&mut self, scope: u16, key: Id, root: Summary) -> Result<Option<Vec<u8>>> {
        let entry = self
            .entries
            .get_mut(&(scope, key))
            .ok_or(Error::Integrity("value cache entry"))?;
        entry.root = root;
        Ok(entry.plain.as_ref().map(|p| p.to_vec()))
    }
    pub fn remove(&mut self, scope: u16, key: Id) {
        if let Some(entry) = self.entries.remove(&(scope, key)) {
            self.bytes -= entry.plain.as_ref().map_or(0, |p| p.capacity())
                + entry.issued.as_ref().map_or(0, Issued::bytes);
        }
    }
    pub fn insert(
        &mut self,
        scope: u16,
        key: Id,
        root: Summary,
        version: Option<Version>,
        plain: Option<Zeroizing<Vec<u8>>>,
    ) {
        self.remove(scope, key);
        let bytes = plain.as_ref().map_or(0, |p| p.capacity());
        if bytes > BYTE_CAP {
            return;
        }
        if self.entries.len() >= ENTRY_CAP || self.bytes + bytes > BYTE_CAP {
            self.entries.clear();
            self.bytes = 0;
        }
        self.bytes += bytes;
        self.entries.insert(
            (scope, key),
            Entry {
                root,
                version,
                plain,
                issued: None,
            },
        );
    }
    pub fn issued(
        &mut self,
        scope: u16,
        key: super::Key,
        address: Id,
        aad: Vec<u8>,
        raw: &[u8],
    ) {
        let Some(entry) = self.entries.get_mut(&(scope, key.bytes)) else { return };
        let size = aad.len() + raw.len();
        if self.bytes + size > BYTE_CAP || entry.issued.is_some() {
            return;
        }
        entry.issued = Some(Issued {
            address,
            aad: aad.into_boxed_slice(),
            raw: raw.into(),
            namespace: key.namespace,
        });
        self.bytes += size;
    }

    /// The caller has already committed. No fallible work or disk reads here.
    /// A later lookup still has to prove its own leaf and reread the envelope.
    pub fn publish(self, crypto: &super::Crypto, changes: &BTreeMap<Id, Option<Vec<u8>>>) {
        for entry in self.entries.into_values() {
            let (Some(issued), Some(version), Some(plain)) =
                (entry.issued, entry.version, entry.plain)
            else { continue };
            let Issued { address, aad, raw, namespace } = issued;
            let physical = version.segment.map_or(address, |pos| pos.address);
            let actual = changes.get(&physical).and_then(Option::as_deref).and_then(|bytes| {
                match version.segment {
                    Some(pos) => pos.read(namespace, bytes, version.length).ok(),
                    None => Some(bytes),
                }
            });
            if actual != Some(raw.as_ref()) {
                continue;
            }
            if matches!(namespace, super::Namespace::Native | super::Namespace::Projection) {
                crypto.remember_shape(namespace, &address, &aad, &raw, &plain, version.hash);
            } else {
                crypto.checked_metadata.remember(&address, &aad, &raw, || (plain, version.hash));
            }
        }
    }

    pub fn buffer_bound_bytes(&self) -> usize {
        self.bytes
            + (self.entries.len() + 11) * 3 * (std::mem::size_of::<((u8, Id), Entry)>() + 128)
    }
    #[cfg(test)]
    pub fn sizes(&self) -> (usize, usize) {
        (self.entries.len(), self.bytes)
    }
}
