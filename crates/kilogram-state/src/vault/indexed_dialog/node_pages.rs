//! A bounded page at the physical root address of one radix tree. The
//! logical tree, child addresses, digests and accounting do not change.
//! Old single-node envelopes remain readable. Root pages have no nested members.
//! Connected branch blocks can also start below a root (see node_blocks).
use super::*;
use std::sync::Arc;

#[path = "node_blocks.rs"]
mod blocks;
pub(super) use blocks::blocked;

const TAG: u8 = 6;
const MEMBERS: usize = 8; // includes root
pub(super) const CAP: usize = 4096;
const DOMAIN: &[u8] = b"node-page/v1";

pub(in crate::vault::indexed_dialog) type Cache =
    super::super::checked_envelopes::Checked<Arc<Page>, 64, CAP>;

pub(in crate::vault::indexed_dialog) struct Page {
    root: Id,
    entries: BTreeMap<Id, (Node, Summary)>,
}

pub(in crate::vault::indexed_dialog) fn packed(raw: &[u8]) -> bool {
    raw.first() == Some(&TAG) || blocked(raw)
}

// A zero node length was invalid in a page. Use it inside the encrypted
// payload for a branch with two single-owner summaries. The hash input
// remains the full canonical Node encoding. No narrowing on overflow.
const SHORT_BRANCH: u16 = 0;

fn small_share(s: &Summary) -> Option<(u8, [u32; 3])> {
    let owner = s.used.iter().position(|&n| n != 0)?;
    let fields = [
        s.count.try_into().ok()?,
        s.used[owner].try_into().ok()?,
        s.reserved[owner].try_into().ok()?,
    ];
    if s.used[owner + 1..].iter().any(|&v| v != 0)
        || s.reserved[..owner]
            .iter()
            .chain(&s.reserved[owner + 1..])
            .any(|&v| v != 0)
    {
        return None;
    }
    Some((owner.try_into().ok()?, fields))
}

// A standalone node starts with a bit count in 0..=256. This escape
// therefore cannot alias the existing representation, including bit 0.
const SHORT_SINGLE: [u8; 2] = u16::MAX.to_be_bytes();

pub(super) fn single(node: &Node) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(125));
    if !pack_branch(node, &mut bytes) {
        return None;
    }
    bytes[..2].copy_from_slice(&SHORT_SINGLE);
    Some(bytes)
}

pub(super) fn decode_single(raw: &[u8], cap: usize, contacts: bool) -> Result<Node> {
    let expanded;
    let canonical = if let Some(short) = raw.strip_prefix(&SHORT_SINGLE) {
        let mut input = Reader::new(short);
        expanded = zeroize::Zeroizing::new(expand_branch(&mut input)?.encode());
        input.end()?;
        expanded.as_slice()
    } else {
        raw
    };
    if canonical.len() + 41 > cap {
        return Err(Error::Integrity("expanded node bound"));
    }
    // Only the canonical encoding has a fixed offset for the node kind.
    let node = Node::decode(canonical)?;
    if !contacts && canonical[34] >= 2 {
        return Err(Error::Integrity("contact node in legacy scope"));
    }
    Ok(node)
}

fn pack_branch(node: &Node, bytes: &mut Vec<u8>) -> bool {
    let Body::Branch { left, right } = &node.body else {
        return false;
    };
    let (Some(a), Some(b)) = (small_share(left), small_share(right)) else {
        return false;
    };
    // Branches always have 0..=255 significant prefix bits.
    let Ok(bits) = u8::try_from(node.bits) else {
        return false;
    };
    bytes.extend_from_slice(&SHORT_BRANCH.to_be_bytes());
    bytes.push(bits);
    bytes.extend_from_slice(&node.prefix[..usize::from(node.bits).div_ceil(8)]);
    for (child, (owner, fields)) in [(left, a), (right, b)] {
        put_side(bytes, child, (owner, fields));
    }
    true
}

fn put_side(bytes: &mut Vec<u8>, child: &Summary, (owner, fields): (u8, [u32; 3])) {
    bytes.extend_from_slice(&child.digest);
    bytes.push(owner);
    for value in fields {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
}

fn side(input: &mut Reader<'_>) -> Result<Summary> {
    fn number(input: &mut Reader<'_>) -> Result<u64> {
        Ok(u32::from_be_bytes(
            input.take(4)?.try_into().map_err(|_| Error::Integrity("short branch number"))?,
        ) as u64)
    }
    let digest = input.id()?;
    let owner = usize::from(input.byte()?);
    let count = number(input)?;
    let mut s = Summary { digest, count, ..Summary::default() };
    if owner >= s.used.len() || count == 0 {
        return Err(Error::Integrity("short branch owner/count"));
    }
    s.used[owner] = number(input)?;
    s.reserved[owner] = number(input)?;
    if s.used[owner] == 0 {
        return Err(Error::Integrity("short branch empty share"));
    }
    Ok(s)
}

fn expand_branch(input: &mut Reader<'_>) -> Result<Node> {
    let bits = u16::from(input.byte()?);
    let len = usize::from(bits).div_ceil(8);
    let mut key = [0; 32];
    key[..len].copy_from_slice(input.take(len)?);
    if prefix(key, bits) != key {
        return Err(Error::Integrity("short branch prefix"));
    }
    Ok(Node {
        bits,
        prefix: key,
        body: Body::Branch {
            left: side(input)?,
            right: side(input)?,
        },
    })
}

impl Page {
    fn insert(&mut self, address: Id, entry: (Node, Summary)) -> Result<()> {
        if self.entries.len() >= MEMBERS || self.entries.insert(address, entry).is_some() {
            return Err(Error::Integrity("node page member"));
        }
        Ok(())
    }

    fn encode(&self, pending: &BTreeMap<Id, PendingNode>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(CAP));
        bytes.push(self.entries.len() as u8);
        for (address, (node, _)) in &self.entries {
            bytes.extend_from_slice(address);
            if pack_branch(node, &mut bytes) {
                continue;
            }
            // seal_changes already verified this exact canonical preimage.
            // Retained siblings and rebound nodes have no staged encoding.
            let fallback;
            let encoded = match pending.get(address) {
                Some(entry) if !entry.encoded.is_empty() => entry.encoded.as_slice(),
                _ => {
                    fallback = node.encode();
                    fallback.as_slice()
                }
            };
            bytes.extend_from_slice(&(encoded.len() as u16).to_be_bytes());
            bytes.extend_from_slice(encoded);
        }
        if bytes.len() + 42 > CAP {
            return Err(Error::Bound("node page"));
        }
        Ok(bytes)
    }

    fn decode(crypto: &Crypto, scope: u16, root: Id, bytes: &[u8], cap: usize) -> Result<Self> {
        let mut input = Reader::new(bytes);
        let count = usize::from(input.byte()?);
        if !(2..=MEMBERS).contains(&count) {
            return Err(Error::Integrity("node page count"));
        }
        let mut page = Self {
            root,
            entries: BTreeMap::new(),
        };
        for _ in 0..count {
            let address = input.id()?;
            let size = input.u16()?;
            let len = usize::from(size);
            if len + 41 > cap
                || page
                    .entries
                    .last_key_value()
                    .is_some_and(|(k, _)| k >= &address)
            {
                return Err(Error::Integrity("node page order/length"));
            }
            let expanded;
            let raw = if size == SHORT_BRANCH {
                expanded = expand_branch(&mut input)?.encode();
                if expanded.len() + 41 > cap {
                    return Err(Error::Integrity("expanded branch bound"));
                }
                expanded.as_slice()
            } else {
                input.take(len)?
            };
            let node = Node::decode(raw)?;
            if node.encode() != raw || (raw[34] >= 2 && crypto.contacts.is_none()) {
                return Err(Error::Integrity("node page encoding"));
            }
            let proof = node.encoded_summary(crypto, scope, raw)?;
            page.insert(address, (node, proof))?;
        }
        input.end()?;
        if !page.entries.contains_key(&root) {
            return Err(Error::Integrity("node page root"));
        }
        Ok(page)
    }
}

#[derive(Default, Clone)]
pub(super) struct Pages(BTreeMap<u16, Arc<Page>>, blocks::Loaded);

pub(super) fn scratch_bound(count: usize) -> usize {
    count * (3 * CAP + MEMBERS * 3 * (std::mem::size_of::<(Id, Node, Summary)>() + 128))
}

impl Pages {
    pub(super) fn bound(&self) -> usize {
        self.1.bound() + self.0.len() * (CAP + MEMBERS * 3 * (std::mem::size_of::<(Id, Node, Summary)>() + 128))
    }

    pub(super) fn rebind(&mut self, crypto: &Crypto) {
        self.1.rebind(crypto);
        self.0.retain(|scope, page| {
            crypto.address(*scope, b"node", &[0; 34]).ok() == Some(page.root)
        });
    }

    pub(super) fn get(
        &self,
        scope: u16,
        address: Id,
        ent: (Id, u16),
        expected: Summary,
    ) -> Result<Option<Node>> {
        let Some((node, proof)) = self.0.get(&scope).and_then(|p| p.entries.get(&address))
            .or_else(|| self.1.get(scope, &address)) else {
            return Ok(None);
        };
        if *proof != expected || node.bits < ent.1 || prefix(node.prefix, ent.1) != ent.0 {
            return Err(Error::Integrity("page node proof"));
        }
        Ok(Some(node.clone()))
    }
}

impl<T: redb::ReadableTable<&'static [u8], &'static [u8]>> Tree<'_, T> {
    pub(super) fn read_page(
        &mut self,
        scope: u16,
        address: Id,
        raw: &[u8],
        expected: Summary,
    ) -> Result<Node> {
        let aad = self.crypto.aad(scope, DOMAIN, address)?;
        let page = if let Some(hit) = self.crypto.checked_pages.lookup(&address, &aad, raw) {
            hit
        } else {
            #[cfg(feature = "verification-scoped-fixture")]
            super::super::direct_probe::opened(None, raw);
            let bytes = super::super::open(&self.crypto.node, &aad, &raw[1..], CAP - 1)?;
            let checked = Arc::new(Page::decode(
                &self.crypto,
                scope,
                address,
                &bytes,
                self.node_cap(),
            )?);
            self.crypto
                .checked_pages
                .remember(&address, &aad, raw, || checked.clone());
            checked
        };
        self.pages.0.insert(scope, page);
        self.pages
            .get(scope, address, ([0; 32], 0), expected)?
            .ok_or(Error::Integrity("page root proof"))
    }

    // Only insert freshly changed nodes. No scan of the rest of the tree.
    // Keep every untouched member, even if the scope has grown past the cap.
    // Give changed branches already on this page their slot before admitting
    // new ones. Never copy their prior version, or retain a deleted child.
    pub(super) fn page_plan(&self) -> Result<BTreeMap<u16, Page>> {
        let mut plans = BTreeMap::new();
        for (&address, pending) in &self.pending_scopes {
            if !pending.root {
                continue;
            }
            let scope = pending.scope;
            if self.blocks_enabled(scope) {
                continue;
            }
            let old = self.pages.0.get(&scope);
            if old.is_none() && !self.pack_nodes {
                continue;
            }
            let entry = self
                .decoded
                .get(&address)
                .ok_or(Error::Integrity("page root missing"))?;
            // No possible children to pack under a single leaf.
            if matches!(entry.0.body, Body::Leaf { .. }) {
                continue;
            }
            let mut page = Page {
                root: address,
                entries: BTreeMap::new(),
            };
            if let Some(prior) = old {
                if address != prior.root {
                    return Err(Error::Integrity("node page binding"));
                }
                for (&k, entry) in &prior.entries {
                    if !self.changed.contains_key(&k) {
                        page.insert(k, entry.clone())?;
                    } else if self.pack_nodes
                        && k != address
                        && self.pending_scopes.get(&k).is_some_and(|p| p.scope == scope && !p.root)
                        && let Some(updated) = self.decoded.get(&k)
                        && matches!(updated.0.body, Body::Branch { .. })
                    {
                        // seal_changes still verifies every pending preimage
                        // and its summary before publishing any page.
                        page.insert(k, updated.clone())?;
                    }
                }
            }
            page.insert(address, entry.clone())?;
            plans.insert(scope, page);
        }
        Ok(plans)
    }

    pub(super) fn publish_pages(&mut self, plans: BTreeMap<u16, Page>) -> Result<()> {
        for (scope, page) in plans {
            let address = page.root;
            if page.entries.len() == 1 {
                let (node, proof) = &page.entries[&address];
                let aad = self.crypto.aad(scope, b"node", address)?;
                let target = self
                    .changed
                    .get_mut(&address)
                    .and_then(Option::as_mut)
                    .ok_or(Error::Integrity("missing single root"))?;
                self.crypto.seal_node(&aad, &node.encode(), target)?;
                self.crypto
                    .checked_nodes
                    .remember(&address, &aad, target, || {
                        (node.clone(), *proof, self.crypto.contacts.is_some())
                    });
                continue;
            }
            let aad = self.crypto.aad(scope, DOMAIN, address)?;
            let encoded = page.encode(&self.pending_scopes)?;
            let mut raw = vec![TAG; encoded.len() + 42];
            self.crypto.seal_node(&aad, &encoded, &mut raw[1..])?;
            let page = Arc::new(page);
            self.crypto
                .checked_pages
                .remember(&address, &aad, &raw, || page.clone());
            for k in page.entries.keys() {
                if *k != address && self.changed.contains_key(k) {
                    self.replace_physical(*k, None)?;
                }
            }
            self.replace_physical(address, Some(raw))?;
        }
        Ok(())
    }

    fn replace_physical(&mut self, address: Id, raw: Option<Vec<u8>>) -> Result<()> {
        let old = self
            .changed
            .get(&address)
            .ok_or(Error::Integrity("node page plan"))?;
        self.plan_bytes.replace(Some(old), raw.as_deref(), || {
            Err(Error::Integrity("page overlay"))
        })?;
        self.changed.insert(address, raw);
        Ok(())
    }
}

pub(super) fn stage_member(
    plans: &mut BTreeMap<u16, Page>,
    scope: u16,
    address: Id,
    node: &Node,
    summary: Summary,
) -> Result<bool> {
    let Some(page) = plans.get_mut(&scope) else {
        return Ok(false);
    };
    if page.entries.contains_key(&address) {
        return Ok(true);
    }
    // A branch over just two leaves is often created by the latest
    // split. Allow it to form the first pair with a lone root, but save
    // the other slots for branches spanning more than two leaves.
    if page.entries.len() >= MEMBERS || (page.entries.len() > 1 && summary.count == 2) {
        return Ok(false);
    }
    page.insert(address, (node.clone(), summary))?;
    Ok(true)
}

#[test]
fn short_branch_round_trip_and_bounds() -> Result<()> {
    let mut left = Summary {
        digest: [3; 32],
        count: 1,
        ..Summary::default()
    };
    left.used[0] = u64::from(u32::MAX);
    left.reserved[0] = 1234;
    let last = left.used.len() - 1;
    let mut right = Summary {
        digest: [4; 32],
        count: 17,
        ..Summary::default()
    };
    right.used[last] = 77;
    right.reserved[last] = u64::from(u32::MAX);
    for bits in 0..=255 {
        let node = Node {
            bits,
            prefix: prefix([0xfe; 32], bits),
            body: Body::Branch { left, right },
        };
        let mut bytes = vec![];
        assert!(pack_branch(&node, &mut bytes));
        let mut r = Reader::new(&bytes);
        assert_eq!(r.u16()?, SHORT_BRANCH);
        let expanded = expand_branch(&mut r)?;
        r.end()?;
        assert!(node == expanded);
        assert_eq!(node.encode(), expanded.encode());
        assert!(bytes.len() < node.encode().len());
        let single = single(&node).unwrap();
        let size = node.encode().len() + 41;
        assert!(decode_single(&single, size, true)? == node);
        for raw in [single.as_slice(), node.encode().as_slice()] {
            assert!(matches!(
                decode_single(raw, size, false),
                Err(Error::Integrity("contact node in legacy scope"))
            ));
        }
        assert!(decode_single(&single, size - 1, true).is_err());
        assert!(decode_single(&single[..single.len() - 1], size, true).is_err());
        let mut extra = single.to_vec();
        extra.push(0);
        assert!(decode_single(&extra, size, true).is_err());
        assert!(decode_single(&node.encode(), size, true)? == node);
        if bits == 1 {
            for cut in 2..bytes.len() {
                assert!(expand_branch(&mut Reader::new(&bytes[2..cut])).is_err());
            }
            // One prefix byte, then digest/owner/count/used/reserved.
            let payload = &bytes[2..];
            for (at, count, value) in [(1, 1, 1), (34, 1, 255), (35, 4, 0), (39, 4, 0)] {
                let mut bad = payload.to_vec();
                bad[at..at + count].fill(value);
                assert!(expand_branch(&mut Reader::new(&bad)).is_err());
            }
        }
    }
    for i in 0..5 {
        let mut changed = left;
        match i {
            0 => changed.used[1] = 1,
            1 => changed.reserved[1] = 1,
            2 => changed.count = 1 << 32,
            3 => changed.used[0] += 1,
            _ => changed.reserved[0] = 1 << 32,
        }
        let node = Node {
            bits: 0,
            prefix: [0; 32],
            body: Body::Branch {
                left: changed,
                right,
            },
        };
        let mut bytes = vec![];
        assert!(single(&node).is_none());
        assert!(!pack_branch(&node, &mut bytes) && bytes.is_empty());
        assert!(Node::decode(&node.encode())? == node);
    }
    Ok(())
}
