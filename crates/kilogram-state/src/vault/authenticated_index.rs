//! Format5 compressed binary radix tree. Digests cover canonical plaintext; AAD covers addresses.
use super::{Crypto, Error, Id, NODE_CAP, Reader, Result, Summary};
use std::collections::{BTreeMap, VecDeque};

#[path = "indexed_dialog/node_pages.rs"]
pub(super) mod pages;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Body {
    Leaf {
        hash: Id,
        length: u64,
        charge: u64,
        reserved: u64,
        owner: u8,
        segment: Option<super::history_segments::Position>,
    },
    Branch {
        left: Summary,
        right: Summary,
    },
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Node {
    pub prefix: Id,
    pub bits: u16,
    pub body: Body,
}
pub(super) fn bit(key: Id, at: u16) -> bool {
    key[usize::from(at / 8)] & (0x80 >> (at % 8)) != 0
}
pub(super) fn prefix(mut key: Id, bits: u16) -> Id {
    profiled!(Prefix, {
        let whole = usize::from(bits / 8);
        if whole < key.len() {
            key[whole] &= !(u8::MAX >> (bits % 8));
            key[whole + 1..].fill(0);
        }
        key
    })
}
fn common(a: Id, b: Id) -> u16 {
    profiled!(Common, {
        a.iter().zip(&b).position(|(x, y)| x != y).map_or(256, |i| {
            (i * 8 + (a[i] ^ b[i]).leading_zeros() as usize) as u16
        })
    })
}
pub(super) fn child(parent: &Node, right: bool) -> (Id, u16) {
    let mut p = parent.prefix;
    if right {
        p[usize::from(parent.bits / 8)] |= 0x80 >> (parent.bits % 8);
    }
    (p, parent.bits + 1)
}
impl Node {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(200);
        out.extend_from_slice(&self.bits.to_be_bytes());
        out.extend_from_slice(&self.prefix);
        match self.body {
            Body::Leaf {
                hash,
                length,
                charge,
                reserved,
                owner,
                segment,
            } => {
                out.push(
                    if segment.is_some() {
                        4
                    } else if owner < 2 && charge == length + 41 + 32 + 2 * NODE_CAP as u64 {
                        0
                    } else {
                        2
                    },
                );
                out.extend_from_slice(&hash);
                out.extend_from_slice(&length.to_be_bytes());
                out.extend_from_slice(&charge.to_be_bytes());
                out.extend_from_slice(&reserved.to_be_bytes());
                out.push(owner);
                if let Some(position) = segment {
                    position.encode(&mut out);
                }
            }
            Body::Branch { left, right } => {
                if left.extended() || right.extended() {
                    out.push(3);
                    left.encode_contacts(&mut out);
                    right.encode_contacts(&mut out);
                } else {
                    out.push(1);
                    left.encode(&mut out);
                    right.encode(&mut out);
                }
            }
        }
        out
    }
    fn decode(raw: &[u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        let bits = r.u16()?;
        let p = r.id()?;
        if bits > 256 || prefix(p, bits) != p {
            return Err(Error::Integrity("node prefix"));
        }
        let kind = r.byte()?;
        let body = match kind {
            0 | 2 | 4 if bits == 256 => {
                let hash = r.id()?;
                let length = r.u64()?;
                let charge = r.u64()?;
                let reserved = r.u64()?;
                let owner = r.byte()?;
                let cap = if kind == 0 {
                    NODE_CAP
                } else {
                    super::types::CONTACT_NODE_CAP
                };
                if usize::from(owner) >= if kind == 0 { 2 } else { super::types::OWNERS }
                    || length > super::MAX_VALUE as u64
                    || charge != length + 41 + 32 + 2 * cap as u64
                {
                    return Err(Error::Integrity("leaf bounds"));
                }
                Body::Leaf {
                    hash,
                    length,
                    charge,
                    reserved,
                    owner,
                    segment: if kind == 4 {
                        Some(super::history_segments::Position::decode(&mut r, length)?)
                    } else {
                        None
                    },
                }
            }
            1 | 3 if bits < 256 => {
                let left = if kind == 1 {
                    Summary::decode(&mut r)?
                } else {
                    Summary::decode_contacts(&mut r)?
                };
                let right = if kind == 1 {
                    Summary::decode(&mut r)?
                } else {
                    Summary::decode_contacts(&mut r)?
                };
                if left.count == 0 || right.count == 0 {
                    return Err(Error::Integrity("empty branch"));
                }
                if kind == 3 && !left.extended() && !right.extended() {
                    return Err(Error::Integrity("noncanonical contact branch"));
                }
                Body::Branch { left, right }
            }
            _ => return Err(Error::Integrity("node kind")),
        };
        r.end()?;
        Ok(Self {
            prefix: p,
            bits,
            body,
        })
    }
    fn summary(&self, crypto: &Crypto, scope: u16) -> Result<Summary> {
        self.encoded_summary(crypto, scope, &self.encode())
    }
    fn encoded_summary(&self, crypto: &Crypto, scope: u16, encoded: &[u8]) -> Result<Summary> {
        // One bounded, contiguous input avoids reinitializing a streaming
        // hasher per branch. Preserve exactly the same domain and bytes.
        let mut input = crypto.aad(scope, b"node", [0; 32])?;
        input.extend_from_slice(encoded);
        self.with_digest(*blake3::keyed_hash(&crypto.integrity, &input).as_bytes())
    }
    fn with_digest(&self, digest: Id) -> Result<Summary> {
        let mut s = Summary {
            digest,
            ..Summary::default()
        };
        match self.body {
            Body::Leaf {
                charge,
                reserved,
                owner,
                ..
            } => {
                s.count = 1;
                s.used[usize::from(owner)] = charge;
                s.reserved[usize::from(owner)] = reserved;
            }
            Body::Branch { left, right } => {
                s.count = left
                    .count
                    .checked_add(right.count)
                    .ok_or(Error::Bound("node count"))?;
                for c in 0..super::types::OWNERS {
                    s.used[c] = left.used[c]
                        .checked_add(right.used[c])
                        .ok_or(Error::Bound("used"))?;
                    s.reserved[c] = left.reserved[c]
                        .checked_add(right.reserved[c])
                        .ok_or(Error::Bound("reserved"))?;
                }
            }
        }
        Ok(s)
    }
}

// The first digest is computed when the node is linked into its parent.
// Retain the exact preimage only for this Work, never in the table write set.
#[derive(Clone)]
struct PendingNode {
    scope: u16,
    root: bool,
    encoded: Vec<u8>,
    digest: Id,
}

/// A bounded operation overlay, never a cache of the whole persistent tree.
pub(super) struct Tree<'a, T: redb::ReadableTable<&'static [u8], &'static [u8]>> {
    pub table: &'a T,
    crypto: Crypto,
    // Address derivation is invariant only for this binding. No node,
    // digest or proof is trusted because its address is memoized.
    addresses: BTreeMap<(u16, u16, Id), Id>,
    pub changed: BTreeMap<Id, Option<Vec<u8>>>,
    pub(super) original_nodes: super::OriginalRows,
    // These rows existed inside a block. Delay standalone accounting
    // until the final layout tells us whether that row is touched at all.
    embedded: std::collections::BTreeSet<Id>,
    // Verified nodes only, scoped to this operation/read transaction. No history cache.
    decoded: BTreeMap<Id, (Node, Summary)>,
    // Only a short history read enables this fixed FIFO. Full candidate proofs
    // still clear; a reused node must match scope and the expected proof version.
    read_reuse: bool,
    reused: BTreeMap<Id, (u16, Node, Summary)>,
    reuse_fifo: VecDeque<Id>,
    // Trusted new nodes already live in decoded. The changed map reserves their
    // exact envelope lengths; only final versions are sealed before publication.
    pending_scopes: BTreeMap<Id, PendingNode>,
    pages: pages::Pages,
    pub(super) pack_nodes: bool,
    #[cfg(test)]
    pub(super) root_only: bool,
    page_peak: usize,
    pub(super) logical_plan: super::OverlaySize,
    pub snapshot_reads: Option<Box<super::runtime2::SnapshotReads>>,
    pub reads: u64,
    #[cfg(feature = "verification-scoped-fixture")]
    pub index_stats: [u64; 8],
    #[cfg(feature = "verification-scoped-fixture")]
    pub row_reads: [u32; 27],
    pub plan_bytes: super::OverlaySize,
}
impl<'a, T: redb::ReadableTable<&'static [u8], &'static [u8]>> Tree<'a, T> {
    // Read-only history pages discard proofs between candidates; write overlays remain intact.
    pub fn clear_read_proofs(&mut self) {
        self.pages.clear_blocks(&self.changed);
        self.decoded
            .retain(|address, _| self.pending_scopes.contains_key(address));
    }
    pub fn enable_read_reuse(&mut self) {
        self.read_reuse = true;
    }
    #[cfg(test)]
    pub fn read_reuse_sizes(&self) -> (usize, usize) {
        (self.reused.len(), self.reuse_bound_bytes())
    }
    fn reuse_bound_bytes(&self) -> usize {
        (self.reused.len() + 11) * 3 * (std::mem::size_of::<(Id, (u8, Node, Summary))>() + 128)
            + self.reuse_fifo.capacity() * 32
    }
    fn reuse(&mut self, address: Id, scope: u16, node: Node, summary: Summary) {
        if !self.read_reuse || self.reused.contains_key(&address) {
            return;
        }
        while self.reused.len() >= 512 || self.reuse_bound_bytes() + 4096 > 1024 * 1024 {
            if let Some(old) = self.reuse_fifo.pop_front() {
                self.reused.remove(&old);
            } else {
                break;
            }
        }
        self.reused.insert(address, (scope, node, summary));
        self.reuse_fifo.push_back(address);
    }
    /// Conservative bound from live lengths/capacities; includes sparse BTree nodes.
    pub fn buffer_bound_bytes(&self) -> usize {
        let decoded =
            (self.decoded.len() + 11) * 3 * (std::mem::size_of::<(Id, (Node, Summary))>() + 128);
        let changed =
            (self.changed.len() + 11) * 3 * (std::mem::size_of::<(Id, Option<Vec<u8>>)>() + 128)
                + self
                    .changed
                    .values()
                    .flatten()
                    .map(Vec::capacity)
                    .sum::<usize>();
        let addresses = if self.addresses.is_empty() { 0 } else {
            (self.addresses.len() + 11) * 3 * (std::mem::size_of::<((u16, u16, Id), Id)>() + 64)
        };
        let pending = self.pending_scopes.values().map(|n| n.encoded.capacity()).sum::<usize>();
        addresses + decoded + changed + self.reuse_bound_bytes() + pending
            + self.pages.bound() + self.page_peak + self.original_nodes.bound()
            + (self.embedded.len() + 11) * 3 * 96
            + (self.pending_scopes.len() + 11) * 3 * 192
    }
    pub fn new(table: &'a T, crypto: &Crypto) -> Self {
        Self {
            table,
            crypto: crypto.clone(),
            addresses: BTreeMap::new(),
            changed: BTreeMap::new(),
            original_nodes: super::OriginalRows::default(),
            embedded: Default::default(),
            decoded: BTreeMap::new(),
            read_reuse: false,
            reused: BTreeMap::new(),
            reuse_fifo: VecDeque::new(),
            pending_scopes: BTreeMap::new(),
            pages: Default::default(),
            pack_nodes: false,
            #[cfg(test)]
            root_only: false,
            page_peak: 0,
            logical_plan: Default::default(),
            snapshot_reads: None,
            reads: 0,
            #[cfg(feature = "verification-scoped-fixture")]
            index_stats: [0; 8],
            #[cfg(feature = "verification-scoped-fixture")]
            row_reads: [0; 27],
            plan_bytes: super::OverlaySize::default(),
        }
    }
    /// Isolated scratch overlay for Root7's digest excluding its own checkpoints.
    /// Normal append/range/allocator paths do not use or mutate this fork.
    pub fn fork_for_digest(&self) -> Self {
        let mut result = Self::new(self.table, &self.crypto);
        result.changed = self.changed.clone();
        result.embedded = self.embedded.clone();
        result.decoded = self.decoded.clone();
        result.pending_scopes = self.pending_scopes.clone();
        result.pages = self.pages.clone();
        result.pack_nodes = self.pack_nodes;
        result.plan_bytes = self.plan_bytes;
        result
    }
    pub fn rebind(&mut self, crypto: Crypto) {
        // Even a pending node with identical bytes may now belong to a
        // different hash domain. Clearing forces the full proof below.
        for pending in self.pending_scopes.values_mut() {
            pending.encoded.clear();
        }
        self.pages.rebind(&crypto);
        self.crypto = crypto;
        self.addresses.clear();
        self.clear_read_proofs();
        self.reused.clear();
        self.reuse_fifo.clear();
    }

    fn address(&mut self, scope: u16, p: Id, bits: u16) -> Result<Id> {
        let key = (scope, bits, p);
        if let Some(address) = self.addresses.get(&key) {
            return Ok(*address);
        }
        let mut bytes = [0; 34];
        bytes[..2].copy_from_slice(&bits.to_be_bytes());
        bytes[2..].copy_from_slice(&p);
        let address = self.crypto.address(scope, b"node", &bytes)?;
        if self.addresses.len() < 256 {
            self.addresses.insert(key, address);
        }
        Ok(address)
    }
    pub(super) fn node_cap(&self) -> usize {
        if self.crypto.contacts.is_some() {
            super::types::CONTACT_NODE_CAP
        } else {
            NODE_CAP
        }
    }
    pub fn load(&mut self, scope: u16, entrance: (Id, u16), expected: Summary) -> Result<Node> {
        if expected.count == 0 {
            return Err(Error::Integrity("empty expected node"));
        }
        let address = self.address(scope, entrance.0, entrance.1)?;
        if let Some((node, summary)) = self.decoded.get(&address) {
            if *summary != expected {
                return Err(Error::Integrity("cached node proof"));
            }
            return Ok(node.clone());
        }
        if let Some((proved_scope, node, summary)) = self.reused.get(&address).cloned() {
            if proved_scope != scope || summary != expected {
                return Err(Error::Integrity("reused node proof/scope"));
            }
            return Ok(node);
        }
        if !self.changed.contains_key(&address)
            && let Some(n) = self.pages.get(scope, address, entrance, expected)?
        {
            return Ok(n);
        }
        let raw = if let Some(c) = self.changed.get(&address) {
            c.clone().ok_or(Error::Integrity("removed expected node"))?
        } else {
            self.reads += 1;
            #[cfg(feature = "verification-scoped-fixture")]
            if self.pack_nodes {
                use super::types::{CONTACT_ROOTS, SCOPED_AUTHOR_BASE};
                let index = match usize::from(scope) {
                    CONTACT_ROOTS..SCOPED_AUTHOR_BASE => (usize::from(scope) - CONTACT_ROOTS) % 24,
                    SCOPED_AUTHOR_BASE.. => 24,
                    59 => 25, // GlobalRequest
                    _ => 26,
                };
                self.row_reads[index] += 1;
            }
            let stored;
            let raw = if let Some(row) = self.crypto.queue_pack.as_ref()
                .and_then(|p| p.nodes.get(&address))
            {
                row.as_slice()
            } else {
                stored = self.table.get(address.as_slice()).map_err(super::db)?
                    .ok_or(Error::Integrity("missing expected node"))?;
                if self.pack_nodes {
                    self.original_nodes.remember(address, Some(stored.value().len()));
                }
                stored.value()
            };
            let cap = if pages::packed(raw) { pages::CAP } else { self.node_cap() };
            if raw.len() > cap {
                return Err(Error::Integrity("node envelope cap"));
            }
            if let Some(reads) = &mut self.snapshot_reads {
                reads.node(address, raw);
            }
            raw.to_vec()
        };
        if pages::blocked(&raw) {
            return self.read_block(scope, address, entrance, &raw, expected);
        }
        if entrance.1 == 0 && pages::packed(&raw) {
            return self.read_page(scope, address, &raw, expected);
        }
        let aad = self.crypto.aad(scope, b"node", address)?;
        let contacts = self.crypto.contacts.is_some();
        let reusable = !self.changed.contains_key(&address);
        if reusable
            && let Some((node, summary, mode)) = self.crypto.checked_nodes.lookup(&address, &aad, &raw)
            && mode == contacts
        {
            if summary != expected || node.bits < entrance.1 || prefix(node.prefix, entrance.1) != entrance.0 {
                return Err(Error::Integrity("node proof"));
            }
            self.remember_load(address, scope, node.clone(), expected)?;
            return Ok(node);
        }
        let plain = self.crypto.open_node(&aad, &raw)?;
        let n = profiled!(
            NodeProof,
            (|| {
                let n = pages::decode_single(&plain, self.node_cap(), contacts)?;
                if n.bits < entrance.1
                    || prefix(n.prefix, entrance.1) != entrance.0
                    || n.summary(&self.crypto, scope)? != expected
                {
                    return Err(Error::Integrity("node proof"));
                }
                Ok(n)
            })()
        )?;
        if reusable {
            self.crypto.checked_nodes.remember(&address, &aad, &raw, || (n.clone(), expected, contacts));
        }
        self.remember_load(address, scope, n.clone(), expected)?;
        Ok(n)
    }
    fn remember_load(&mut self, address: Id, scope: u16, node: Node, summary: Summary) -> Result<()> {
        // A read-only traversal already has a bounded per-snapshot cache. Do
        // not create a second copy in the write overlay on every lookup.
        // On eviction the same transaction must prove the node again.
        if self.read_reuse {
            self.reuse(address, scope, node, summary);
            Ok(())
        } else {
            self.remember(address, node, summary)
        }
    }
    fn remember(&mut self, address: Id, node: Node, summary: Summary) -> Result<()> {
        let per_entry = std::mem::size_of::<(Id, Node, Summary)>() + 64;
        if !self.decoded.contains_key(&address)
            && self
                .decoded
                .len()
                .checked_add(1)
                .and_then(|n| n.checked_mul(per_entry))
                .is_none_or(|v| v > super::MAX_PLAN)
        {
            return Err(Error::Bound("operation proof cache"));
        }
        self.decoded.insert(address, (node, summary));
        Ok(())
    }
    fn change(&mut self, address: Id, value: Option<Vec<u8>>) -> Result<()> {
        self.read_reuse = false;
        self.reused.clear();
        self.reuse_fifo.clear();
        self.pending_scopes.remove(&address);
        self.decoded.remove(&address);
        let cap = self.node_cap();
        self.plan_bytes.replace(self.changed.get(&address), value.as_deref(), || {
            // Reserve a full logical node for the old embedded member.
            // Its containing page is accounted separately at its own key.
            if self.embedded.contains(&address) {
                return Ok(Some(cap));
            }
            self.original_nodes.length(address, self.pack_nodes, || {
                Ok(self.table.get(address.as_slice()).map_err(super::db)?.map(|v| v.value().len()))
            })
        })?;
        if self.plan_bytes.payload > super::MAX_PLAN {
            return Err(Error::Bound("node plan"));
        }
        self.changed.insert(address, value);
        Ok(())
    }
    fn store(&mut self, scope: u16, entrance: (Id, u16), node: Node) -> Result<Summary> {
        let encoded = node.encode();
        let summary = node.encoded_summary(&self.crypto, scope, &encoded)?;
        self.stage_node(scope, entrance, node, encoded, summary)
    }

    fn stage_node(
        &mut self,
        scope: u16,
        entrance: (Id, u16),
        node: Node,
        encoded: Vec<u8>,
        summary: Summary,
    ) -> Result<Summary> {
        let address = self.address(scope, entrance.0, entrance.1)?;
        let envelope_len = encoded.len() + 41;
        if envelope_len > self.node_cap() {
            return Err(Error::Bound("node envelope"));
        }
        if self.pack_nodes && self.crypto.queue_pack.is_none()
            && !self.changed.contains_key(&address) && self.pages.embedded(scope, address)
        {
            self.embedded.insert(address);
        }
        self.change(address, Some(vec![0; envelope_len]))?;
        self.pending_scopes.insert(address, PendingNode { scope, root: entrance.1 == 0, encoded, digest: summary.digest });
        self.remember(address, node, summary)?;
        Ok(summary)
    }
    /// No placeholder can reach a database/plan: the common engine calls this
    /// before reading changed node bytes. A newly sealed node can be reused
    /// only if a later read sees the exact envelope under the same address,
    /// associated data and expected proof. This never publishes a pending root.
    pub fn seal_changes(&mut self) -> Result<()> {
        let cap = self.node_cap();
        #[cfg(feature = "verification-scoped-fixture")]
        let start = {
            self.index_stats = [0; 8];
            std::time::Instant::now()
        };
        self.logical_plan = self.plan_bytes;
        let mut blocks = self.block_plan()?;
        let mut plans = self.page_plan()?;
        self.page_peak = pages::scratch_bound(plans.len());
        for (address, pending) in &self.pending_scopes {
            let scope = pending.scope;
            let (node, summary) = self
                .decoded
                .get(address)
                .ok_or(Error::Integrity("pending node missing"))?;
            // store() already produced the exact canonical bytes for the
            // parent digest. Rebinding invalidates that preimage explicitly.
            let rebound;
            let encoded = if pending.encoded.is_empty() {
                rebound = node.encode();
                rebound.as_slice()
            } else {
                pending.encoded.as_slice()
            };
            let canonical = Node::decode(encoded)?;
            let contacts = self.crypto.contacts.is_some();
            let proof = if pending.encoded.is_empty() {
                canonical.encoded_summary(&self.crypto, scope, encoded)?
            } else {
                canonical.with_digest(pending.digest)?
            };
            if canonical != *node || (!contacts && encoded[34] >= 2) || proof != *summary {
                return Err(Error::Integrity("pending node proof"));
            }
            let raw = self
                .changed
                .get_mut(address)
                .and_then(Option::as_mut)
                .ok_or(Error::Integrity("pending node change missing"))?;
            if raw.len() != encoded.len() + 41 || raw.len() > cap {
                return Err(Error::Integrity("pending node envelope bound"));
            }
            if blocks.stage(scope, *address, node, *summary) {
                continue;
            }
            // An ordinary queue pack only supports replacements. Keep old
            // untouched page members, but write changed children separately
            // outside inline text so inserts never synthesize deletions.
            // Leaves are terminal records. Rewriting them on a sibling's
            // update costs more bytes than sharing their envelopes saves.
            if (pending.root || (self.pack_nodes && matches!(node.body, Body::Branch { .. })))
                && pages::stage_member(&mut plans, scope, *address, node, *summary)?
            {
                continue;
            }
            let aad = self.crypto.aad(scope, b"node", *address)?;
            #[cfg(feature = "verification-scoped-fixture")]
            let seal = std::time::Instant::now();
            // Preserve the full logical bound and digest. Only overflow
            // branches of an inline write need a smaller physical envelope.
            let short = if self.pack_nodes && matches!(node.body, Body::Branch { .. }) {
                pages::single(node)
            } else {
                None
            };
            let payload = if let Some(short) = &short {
                let saved = encoded.len().checked_sub(short.len())
                    .ok_or(Error::Integrity("compact node length"))?;
                self.plan_bytes.payload = self.plan_bytes.payload.checked_sub(saved)
                    .ok_or(Error::Integrity("compact node plan"))?;
                raw.truncate(short.len() + 41);
                short.as_slice()
            } else {
                encoded
            };
            self.crypto.seal_node(&aad, payload, raw)?;
            #[cfg(feature = "verification-scoped-fixture")]
            {
                self.index_stats[6] += seal.elapsed().as_nanos() as u64;
                self.index_stats[if matches!(node.body, Body::Leaf { .. }) { 2 } else { 3 }] += 1;
            }
            self.crypto.checked_nodes.remember(address, &aad, raw, || (canonical, *summary, contacts));
        }
        #[cfg(feature = "verification-scoped-fixture")]
        let publish = std::time::Instant::now();
        self.page_peak += blocks.bound();
        self.publish_pages(plans)?;
        self.publish_blocks(blocks)?;
        self.resolve_embedded()?;
        #[cfg(feature = "verification-scoped-fixture")]
        {
            self.index_stats[7] = publish.elapsed().as_nanos() as u64;
            self.index_stats[5] = (publish - start).as_nanos() as u64 - self.index_stats[6];
            self.index_stats[4] = self.changed.values().flatten().filter(|v| pages::packed(v))
                .map(|v| v.len() as u64).sum();
        }
        Ok(())
    }
    #[cfg(feature = "verification-scoped-fixture")]
    pub(super) fn logical_nodes(&self) -> usize {
        self.pending_scopes.len()
    }
    pub fn find(&mut self, scope: u16, root: Summary, key: Id) -> Result<Option<Node>> {
        profiled!(TreeFind, self.find_inner(scope, root, key))
    }
    fn find_inner(&mut self, scope: u16, root: Summary, key: Id) -> Result<Option<Node>> {
        let mut cursor = (([0; 32], 0), root);
        while cursor.1.count != 0 {
            let n = self.load(scope, cursor.0, cursor.1)?;
            if prefix(key, n.bits) != n.prefix {
                return Ok(None);
            }
            match n.body {
                Body::Leaf { .. } => return Ok(Some(n)),
                Body::Branch { left, right } => {
                    let b = bit(key, n.bits);
                    cursor = (child(&n, b), if b { right } else { left });
                }
            }
        }
        if cursor.1 != Summary::default() {
            return Err(Error::Integrity("noncanonical empty root"));
        }
        Ok(None)
    }
    pub fn put(&mut self, scope: u16, root: Summary, leaf: Node) -> Result<Summary> {
        self.insert(scope, ([0; 32], 0), root, leaf, 0)
    }
    fn insert(
        &mut self,
        scope: u16,
        ent: (Id, u16),
        summary: Summary,
        leaf: Node,
        depth: u16,
    ) -> Result<Summary> {
        if depth > 256 {
            return Err(Error::Integrity("tree depth"));
        }
        if summary.count == 0 {
            return self.store(scope, ent, leaf);
        }
        let mut old = self.load(scope, ent, summary)?;
        let common = common(old.prefix, leaf.prefix).min(old.bits);
        if common < old.bits {
            let parent = Node {
                prefix: prefix(leaf.prefix, common),
                bits: common,
                body: Body::Branch {
                    left: Summary::default(),
                    right: Summary::default(),
                },
            };
            let new_right = bit(leaf.prefix, common);
            // The unmodified old node was loaded against this exact summary.
            let encoded = old.encode();
            let a = self.stage_node(scope, child(&parent, !new_right), old, encoded, summary)?;
            let b = self.store(scope, child(&parent, new_right), leaf)?;
            return self.store(
                scope,
                ent,
                Node {
                    body: Body::Branch {
                        left: if new_right { a } else { b },
                        right: if new_right { b } else { a },
                    },
                    ..parent
                },
            );
        }
        if old.bits == 256 {
            return self.store(scope, ent, leaf);
        }
        let Body::Branch {
            mut left,
            mut right,
        } = old.body
        else {
            return Err(Error::Integrity("branch"));
        };
        let b = bit(leaf.prefix, old.bits);
        let next = self.insert(
            scope,
            child(&old, b),
            if b { right } else { left },
            leaf,
            depth + 1,
        )?;
        if b {
            right = next
        } else {
            left = next
        };
        old.body = Body::Branch { left, right };
        self.store(scope, ent, old)
    }
    pub fn remove(&mut self, scope: u16, root: Summary, key: Id) -> Result<Summary> {
        self.delete(scope, ([0; 32], 0), root, key, 0)
    }
    fn delete(
        &mut self,
        scope: u16,
        ent: (Id, u16),
        summary: Summary,
        key: Id,
        depth: u16,
    ) -> Result<Summary> {
        if depth > 256 {
            return Err(Error::Integrity("tree depth"));
        }
        let mut n = self.load(scope, ent, summary)?;
        if prefix(key, n.bits) != n.prefix {
            return Err(Error::Integrity("retire missing leaf"));
        }
        if n.bits == 256 {
            let address = self.address(scope, ent.0, ent.1)?;
            self.change(address, None)?;
            return Ok(Summary::default());
        }
        let Body::Branch {
            mut left,
            mut right,
        } = n.body
        else {
            return Err(Error::Integrity("delete branch"));
        };
        let b = bit(key, n.bits);
        let changed = self.delete(
            scope,
            child(&n, b),
            if b { right } else { left },
            key,
            depth + 1,
        )?;
        if changed.count == 0 {
            let survivor_ent = child(&n, !b);
            let survivor = if b { left } else { right };
            let promoted = self.load(scope, survivor_ent, survivor)?;
            let address = self.address(scope, survivor_ent.0, survivor_ent.1)?;
            self.change(address, None)?;
            let encoded = promoted.encode();
            return self.stage_node(scope, ent, promoted, encoded, survivor);
        }
        if b {
            right = changed
        } else {
            left = changed
        };
        n.body = Body::Branch { left, right };
        self.store(scope, ent, n)
    }
    pub fn range(
        &mut self,
        scope: u16,
        root: Summary,
        start: Id,
        limit: usize,
    ) -> Result<Vec<Node>> {
        let mut out = Vec::with_capacity(limit);
        let mut stack = vec![(([0; 32], 0), root)];
        while let Some((ent, s)) = stack.pop() {
            if s.count == 0 {
                continue;
            }
            let n = self.load(scope, ent, s)?;
            // Skip only after authenticating this subtree's complete key interval.
            let mut max = n.prefix;
            for at in n.bits..256 {
                max[usize::from(at / 8)] |= 0x80 >> (at % 8);
            }
            if max < start {
                continue;
            }
            match n.body {
                Body::Leaf { .. } => {
                    out.push(n);
                    if out.len() == limit {
                        break;
                    }
                }
                Body::Branch { left, right } => {
                    stack.push((child(&n, true), right));
                    stack.push((child(&n, false), left));
                }
            }
        }
        Ok(out)
    }
}

pub(super) fn leaf(key: Id, hash: Id, length: u64, owner: u8, reserved: u64) -> Node {
    Node {
        prefix: key,
        bits: 256,
        body: Body::Leaf {
            hash,
            length,
            charge: length + 41 + 32 + 2 * NODE_CAP as u64,
            reserved,
            owner,
            segment: None,
        },
    }
}

#[cfg(test)]
mod contacts_codec_tests {
    #[test]
    fn common_prefix_covers_every_bit() {
        let a = [0xa5; 32];
        assert_eq!(super::common(a, a), 256);
        for at in 0..256usize {
            let mut b = a;
            b[at / 8] ^= 0x80 >> (at % 8);
            assert_eq!(super::common(a, b), at as u16);
        }
    }

    use super::*;
    #[test]
    fn contacts_codec_keeps_legacy_node_bytes_and_hash_inputs() -> super::super::Result<()> {
        let original = leaf([1; 32], [2; 32], 7, 1, 9);
        let mut golden = Vec::new();
        golden.extend(256u16.to_be_bytes());
        golden.extend([1; 32]);
        golden.push(0);
        golden.extend([2; 32]);
        for value in [7u64, 7 + 41 + 32 + 2 * 256, 9] {
            golden.extend(value.to_be_bytes());
        }
        golden.push(1);
        assert_eq!(original.encode(), golden);
        let crypto = Crypto::new(&[1; 32], [2; 32], [[3; 32], [4; 32]], [5; 32]);
        for scope in [0, 23, 24, 47, 48] {
            let encoded = original.encode();
            assert_eq!(original.summary(&crypto, scope)?.digest, crypto.hash(scope, b"node", &encoded)?);
        }
        assert_eq!(Node::decode(&golden)?.encode(), golden);
        let mut summary = Summary {
            digest: [3; 32],
            count: 1,
            ..Summary::default()
        };
        summary.used[1] = 585;
        summary.reserved[1] = 17;
        let original = Node {
            prefix: [0; 32],
            bits: 0,
            body: Body::Branch {
                left: summary,
                right: summary,
            },
        };
        let mut golden = vec![0, 0];
        golden.extend([0; 32]);
        golden.push(1);
        for _ in 0..2 {
            golden.extend([3; 32]);
            for value in [1u64, 0, 585, 0, 17] {
                golden.extend(value.to_be_bytes());
            }
        }
        assert_eq!(original.encode(), golden);
        let crypto = Crypto::new(&[1; 32], [2; 32], [[3; 32], [4; 32]], [5; 32]);
        for scope in [0, 23, 24, 47, 48] {
            let encoded = original.encode();
            assert_eq!(original.summary(&crypto, scope)?.digest, crypto.hash(scope, b"node", &encoded)?);
        }
        assert_eq!(Node::decode(&golden)?.encode(), golden);
        Ok(())
    }
    #[test]
    fn contacts_codec_bounds_all_owner_shares_and_rejects_noncanonical_masks()
    -> super::super::Result<()> {
        let mut summary = Summary {
            digest: [3; 32],
            count: 1,
            ..Summary::default()
        };
        for c in 0..super::super::types::OWNERS {
            summary.used[c] = 1097;
            summary.reserved[c] = 1;
        }
        let mut raw = Vec::new();
        summary.encode_contacts(&mut raw);
        assert_eq!(Summary::decode_contacts(&mut Reader::new(&raw))?, summary);
        let node = Node {
            prefix: [0; 32],
            bits: 0,
            body: Body::Branch {
                left: summary,
                right: summary,
            },
        };
        let bytes = node.encode();
        assert_eq!(bytes[34], 3);
        assert!(bytes.len() + 41 <= super::super::types::CONTACT_NODE_CAP);
        assert_eq!(Node::decode(&bytes)?.encode(), bytes);
        let mut unknown = raw.clone();
        unknown[40..42].copy_from_slice(&0x8000u16.to_be_bytes());
        assert!(Summary::decode_contacts(&mut Reader::new(&unknown)).is_err());
        let mut zero = Vec::new();
        zero.extend([3; 32]);
        zero.extend(1u64.to_be_bytes());
        zero.extend(1u16.to_be_bytes());
        zero.extend([0; 16]);
        assert!(Summary::decode_contacts(&mut Reader::new(&zero)).is_err());
        let mut leaf = leaf([1; 32], [2; 32], 7, 7, 9);
        if let Body::Leaf { ref mut charge, .. } = leaf.body {
            *charge = 7 + 41 + 32 + 2 * super::super::types::CONTACT_NODE_CAP as u64;
        }
        assert_eq!(leaf.encode()[34], 2);
        assert_eq!(Node::decode(&leaf.encode())?.encode(), leaf.encode());
        let mut wrong = leaf.encode();
        let last = wrong.len() - 1;
        wrong[last] = 255;
        assert!(Node::decode(&wrong).is_err());
        Ok(())
    }
}
