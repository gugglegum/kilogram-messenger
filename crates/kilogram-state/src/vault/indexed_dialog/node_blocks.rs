//! Connected pages of radix branches. Each band covers four significant
//! bit positions. A path visits at most one page per populated band on
//! a fully packed tree. Compressed edges can jump across empty bands.
//! Keep the logical node codec, addresses, proofs and quotas unchanged.
use super::*;
use std::collections::BTreeSet;

const BLOCK: u8 = 7;
const DOMAIN: &[u8] = b"node-block/v1";
const WIDTH: u16 = 4;
const MAX: usize = (1 << WIDTH) - 1;
// At most 15 (bit, prefix, flags) headers and 16 external summaries.
const _: () = assert!(42 + MAX * 34 + (MAX + 1) * 45 <= CAP);
type Entry = (Node, Summary);

pub(in crate::vault::indexed_dialog::tree) fn blocked(raw: &[u8]) -> bool {
    raw.first() == Some(&BLOCK)
}

fn eligible(scope: u16) -> bool {
    use super::super::super::types::{CONTACT_ROOTS, Namespace, SCOPED_AUTHOR_BASE};
    use Namespace::*;
    let slot = usize::from(scope);
    // GlobalRequest shares slot 59. Other roots keep their existing codec.
    slot == 59
        || slot >= SCOPED_AUTHOR_BASE
        || (slot >= CONTACT_ROOTS
            && [
                Event, LaneA, LaneB, Projection, Request, ReceiptA, ReceiptB, SeenA, SeenB,
                Control, Admission,
            ]
            .iter()
            .any(|ns| *ns as usize == (slot - CONTACT_ROOTS) % 24))
}

#[derive(Default, Clone)]
pub(super) struct Loaded {
    // All entries in a block are connected to its root. A mutation of
    // any member always rewrites or removes that root on the same path.
    members: BTreeMap<(u16, Id), (Arc<Page>, (Id, u16))>,
}

impl Loaded {
    pub(super) fn bound(&self) -> usize {
        self.members.len() * (3 * (std::mem::size_of::<Entry>() + 288) + CAP / 2)
    }

    pub(super) fn get(&self, scope: u16, address: &Id) -> Option<&Entry> {
        self.members.get(&(scope, *address))?.0.entries.get(address)
    }

    pub(super) fn rebind(&mut self, crypto: &Crypto) {
        self.members.retain(|(scope, _), (page, (prefix, bits))| {
            let mut key = [0; 34];
            key[..2].copy_from_slice(&bits.to_be_bytes());
            key[2..].copy_from_slice(prefix);
            crypto.address(*scope, b"node", &key).ok() == Some(page.root)
        });
    }
}

impl Pages {
    pub(in crate::vault::indexed_dialog::tree) fn embedded(&self, scope: u16, key: Id) -> bool {
        self.1
            .members
            .get(&(scope, key))
            .is_some_and(|(page, _)| page.root != key)
    }

    pub(in crate::vault::indexed_dialog::tree) fn clear_blocks(
        &mut self,
        changed: &BTreeMap<Id, Option<Vec<u8>>>,
    ) {
        self.1
            .members
            .retain(|_, (page, _)| changed.contains_key(&page.root));
    }
}

// One plan across all touched scopes. A legacy root page may also have
// disconnected members, so each connected component gets its own row.
// Never scan a subtree or pull untouched standalone nodes into the plan.
#[derive(Default)]
pub(in crate::vault::indexed_dialog::tree) struct Plan {
    scopes: BTreeSet<u16>,
    entries: BTreeMap<(u16, Id), Entry>,
}

impl Plan {
    pub(in crate::vault::indexed_dialog::tree) fn stage(
        &mut self,
        scope: u16,
        address: Id,
        node: &Node,
        summary: Summary,
    ) -> bool {
        if !self.scopes.contains(&scope) || !matches!(node.body, Body::Branch { .. }) {
            return false;
        }
        self.entries
            .insert((scope, address), (node.clone(), summary));
        true
    }

    pub(in crate::vault::indexed_dialog::tree) fn bound(&self) -> usize {
        if self.entries.is_empty() {
            return 0;
        }
        3 * CAP
            + (self.entries.len() + 11) * 3 * (std::mem::size_of::<Entry>() + 256)
            + MAX * 3 * (std::mem::size_of::<Entry>() + 128)
    }
}

fn shares(node: &Node) -> Option<[(u8, [u32; 3]); 2]> {
    let Body::Branch { left, right } = &node.body else {
        return None;
    };
    Some([small_share(left)?, small_share(right)?])
}

impl<T: redb::ReadableTable<&'static [u8], &'static [u8]>> Tree<'_, T> {
    pub(super) fn blocks_enabled(&self, scope: u16) -> bool {
        #[cfg(test)]
        if self.root_only {
            return false;
        }
        eligible(scope)
            && (self.pack_nodes
                || self
                    .pages
                    .1
                    .members
                    .range((scope, [0; 32])..=(scope, [255; 32]))
                    .next()
                    .is_some())
    }

    pub(in crate::vault::indexed_dialog::tree) fn block_plan(&self) -> Result<Plan> {
        let mut plan = Plan::default();
        for p in self.pending_scopes.values() {
            if p.root && self.blocks_enabled(p.scope) {
                plan.scopes.insert(p.scope);
            }
        }
        // Keep only the untouched siblings of *changed* pages. The
        // updated members come from the normal pending proof checks.
        for (&scope, page) in &self.pages.0 {
            if plan.scopes.contains(&scope) {
                for (key, entry) in &page.entries {
                    if !self.changed.contains_key(key) {
                        plan.entries.insert((scope, *key), entry.clone());
                    }
                }
            }
        }
        for (&key, (page, _)) in &self.pages.1.members {
            if self.changed.contains_key(&page.root) && !self.changed.contains_key(&key.1) {
                if !plan.scopes.contains(&key.0) {
                    return Err(Error::Integrity("missing block parent"));
                }
                plan.entries.insert(key, page.entries[&key.1].clone());
            }
        }
        Ok(plan)
    }

    // A block member which stays embedded has no standalone edit.
    // Leave even an unrelated physical row there untouched. If a member
    // becomes a page root, a leaf or a deletion, measure that physical
    // edit against the real table. The full logical reserve remains.
    pub(in crate::vault::indexed_dialog::tree) fn resolve_embedded(&mut self) -> Result<()> {
        for address in std::mem::take(&mut self.embedded) {
            if !self.changed.contains_key(&address) {
                return Err(Error::Integrity("missing embedded edit"));
            }
            self.plan_bytes.resolve_member(
                self.node_cap(),
                Some(self.original_nodes.length(address, true, || {
                    Ok(self
                        .table
                        .get(address.as_slice())
                        .map_err(super::super::super::db)?
                        .map(|row| row.value().len()))
                })?),
            )?;
        }
        Ok(())
    }

    // Only boundary summaries go on disk. For internal children the
    // reader recomputes the original canonical summary bottom up.
    fn append_branch(
        &mut self,
        scope: u16,
        address: Id,
        entry: Entry,
        plan: &mut Plan,
        page: &mut Page,
        bytes: &mut Vec<u8>,
    ) -> Result<()> {
        let (node, summary) = entry;
        let Body::Branch { left, right } = &node.body else {
            return Err(Error::Integrity("block leaf"));
        };
        let owners = shares(&node).ok_or(Error::Integrity("block owners"))?;
        bytes.push(node.bits as u8);
        bytes.extend_from_slice(&node.prefix[..usize::from(node.bits).div_ceil(8)]);
        let flags = bytes.len();
        bytes.push(0);
        for (dir, proof) in [left, right].into_iter().enumerate() {
            let ent = child(&node, dir != 0);
            if proof.count > 1 && ent.1 / WIDTH == node.bits / WIDTH {
                let key = self.address(scope, ent.0, ent.1)?;
                if let Some((n, s)) = plan.entries.get(&(scope, key))
                    && n.bits / WIDTH == node.bits / WIDTH
                    && shares(n).is_some()
                {
                    if proof != s || n.bits < ent.1 || prefix(n.prefix, ent.1) != ent.0 {
                        return Err(Error::Integrity("block child proof"));
                    }
                    bytes[flags] |= 1 << dir;
                    let sub = plan
                        .entries
                        .remove(&(scope, key))
                        .ok_or(Error::Integrity("missing block child"))?;
                    self.append_branch(scope, key, sub, plan, page, bytes)?;
                    continue;
                }
            }
            put_side(bytes, proof, owners[dir]);
        }
        if page.entries.len() >= MAX || page.entries.insert(address, (node, summary)).is_some() {
            return Err(Error::Integrity("block member"));
        }
        Ok(())
    }
    pub(in crate::vault::indexed_dialog::tree) fn publish_blocks(
        &mut self,
        mut plan: Plan,
    ) -> Result<()> {
        // Ancestors precede their children even across compressed edges.
        let mut order: Vec<_> = plan
            .entries
            .iter()
            .map(|(key, (n, _))| (n.bits, *key))
            .collect();
        order.sort_unstable();
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        for (_, (scope, address)) in order {
            let Some(entry) = plan.entries.remove(&(scope, address)) else {
                continue;
            };
            let mut page = Page {
                root: address,
                entries: BTreeMap::new(),
            };
            bytes.clear();
            if shares(&entry.0).is_some() {
                self.append_branch(scope, address, entry, &mut plan, &mut page, &mut bytes)?;
            } else {
                page.entries.insert(address, entry);
            }
            let raw = if page.entries.len() > 1 {
                if bytes.len() + 42 > CAP {
                    return Err(Error::Bound("block envelope"));
                }
                let aad = self.crypto.aad(scope, DOMAIN, address)?;
                let mut raw = vec![BLOCK; bytes.len() + 42];
                self.crypto.seal_node(&aad, &bytes, &mut raw[1..])?;
                for &k in page.entries.keys() {
                    if k != address && self.changed.contains_key(&k) {
                        self.replace_physical(k, None)?;
                        if self.embedded.remove(&k) {
                            self.plan_bytes.resolve_member(self.node_cap(), None)?;
                            self.changed.remove(&k);
                        }
                    }
                }
                self.crypto
                    .checked_pages
                    .remember(&address, &aad, &raw, || Arc::new(page));
                raw
            } else {
                let (node, proof) = &page.entries[&address];
                let aad = self.crypto.aad(scope, b"node", address)?;
                let encoded =
                    single(node).unwrap_or_else(|| zeroize::Zeroizing::new(node.encode()));
                if encoded.len() + 41 > self.node_cap() {
                    return Err(Error::Bound("single block member"));
                }
                let mut raw = vec![0; encoded.len() + 41];
                self.crypto.seal_node(&aad, &encoded, &mut raw)?;
                self.crypto
                    .checked_nodes
                    .remember(&address, &aad, &raw, || {
                        (node.clone(), *proof, self.crypto.contacts.is_some())
                    });
                #[cfg(feature = "verification-scoped-fixture")]
                {
                    self.index_stats[if matches!(node.body, Body::Leaf { .. }) {
                        2
                    } else {
                        3
                    }] += 1;
                }
                raw
            };
            if self.changed.contains_key(&address) {
                self.replace_physical(address, Some(raw))?;
            } else {
                // A previously embedded, untouched member of a legacy page
                // can be separated by a gap or a band boundary.
                self.change(address, Some(raw))?;
            }
        }
        Ok(())
    }

    fn parse_branch(
        &mut self,
        scope: u16,
        address: Id,
        ent: (Id, u16),
        band: Option<u16>,
        page: &mut Page,
        input: &mut Reader<'_>,
    ) -> Result<Summary> {
        let bits = u16::from(input.byte()?);
        let mut key = [0; 32];
        let len = usize::from(bits).div_ceil(8);
        key[..len].copy_from_slice(input.take(len)?);
        let flags = input.byte()?;
        if flags > 3
            || bits < ent.1
            || prefix(key, ent.1) != ent.0
            || prefix(key, bits) != key
            || band.is_some_and(|b| b != bits / WIDTH)
        {
            return Err(Error::Integrity("block prefix"));
        }
        let mut node = Node {
            bits,
            prefix: key,
            body: Body::Branch {
                left: Summary::default(),
                right: Summary::default(),
            },
        };
        let mut children = [Summary::default(); 2];
        for (dir, proof) in children.iter_mut().enumerate() {
            if flags & (1 << dir) == 0 {
                *proof = side(input)?;
            } else {
                let next = child(&node, dir != 0);
                let child_key = self.address(scope, next.0, next.1)?;
                *proof =
                    self.parse_branch(scope, child_key, next, Some(bits / WIDTH), page, input)?;
            }
        }
        let [left, right] = children;
        node.body = Body::Branch { left, right };
        let raw = node.encode();
        if shares(&node).is_none()
            || raw.len() + 41 > self.node_cap()
            || (raw[34] >= 2 && self.crypto.contacts.is_none())
            || Node::decode(&raw)? != node
        {
            return Err(Error::Integrity("block branch encoding"));
        }
        let summary = node.encoded_summary(&self.crypto, scope, &raw)?;
        if page.entries.len() >= MAX || page.entries.insert(address, (node, summary)).is_some() {
            return Err(Error::Integrity("block address"));
        }
        Ok(summary)
    }

    pub(in crate::vault::indexed_dialog::tree) fn read_block(
        &mut self,
        scope: u16,
        address: Id,
        ent: (Id, u16),
        raw: &[u8],
        expected: Summary,
    ) -> Result<Node> {
        if !eligible(scope) || raw.len() > CAP {
            return Err(Error::Integrity("block scope or bound"));
        }
        let aad = self.crypto.aad(scope, DOMAIN, address)?;
        let page = if let Some(hit) = self.crypto.checked_pages.lookup(&address, &aad, raw) {
            hit
        } else {
            #[cfg(feature = "verification-scoped-fixture")]
            super::super::super::direct_probe::opened(None, raw);
            let bytes = super::super::super::open(&self.crypto.node, &aad, &raw[1..], CAP - 1)?;
            let mut input = Reader::new(&bytes);
            let mut page = Page {
                root: address,
                entries: BTreeMap::new(),
            };
            self.parse_branch(scope, address, ent, None, &mut page, &mut input)?;
            input.end()?;
            if page.entries.len() < 2 {
                return Err(Error::Integrity("empty block"));
            }
            let page = Arc::new(page);
            self.crypto
                .checked_pages
                .remember(&address, &aad, raw, || page.clone());
            page
        };
        let (node, proof) = page
            .entries
            .get(&address)
            .ok_or(Error::Integrity("block root"))?;
        if *proof != expected || node.bits < ent.1 || prefix(node.prefix, ent.1) != ent.0 {
            return Err(Error::Integrity("block proof"));
        }
        if self.pages.1.bound() + MAX * 8192 > super::super::super::MAX_PLAN {
            return Err(Error::Bound("block proof cache"));
        }
        for &key in page.entries.keys() {
            if self
                .pages
                .1
                .members
                .insert((scope, key), (page.clone(), ent))
                .is_some()
            {
                return Err(Error::Integrity("overlapping block"));
            }
        }
        Ok(node.clone())
    }
}
