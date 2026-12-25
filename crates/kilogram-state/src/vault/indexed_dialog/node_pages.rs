//! A bounded page at the physical root address of one radix tree. The
//! logical tree, child addresses, digests and accounting do not change.
//! Old single-node envelopes remain readable. Pages never refer to pages.
use super::*;
use std::sync::Arc;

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

pub(super) fn packed(raw: &[u8]) -> bool {
    raw.first() == Some(&TAG)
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
            bytes.extend_from_slice(address);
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
            let len = usize::from(input.u16()?);
            if len + 41 > cap
                || page
                    .entries
                    .last_key_value()
                    .is_some_and(|(k, _)| k >= &address)
            {
                return Err(Error::Integrity("node page order/length"));
            }
            let raw = input.take(len)?;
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
pub(super) struct Pages(BTreeMap<u16, Arc<Page>>);

pub(super) fn scratch_bound(count: usize) -> usize {
    count * (3 * CAP + MEMBERS * 3 * (std::mem::size_of::<(Id, Node, Summary)>() + 128))
}

impl Pages {
    pub(super) fn bound(&self) -> usize {
        self.0.len() * (CAP + MEMBERS * 3 * (std::mem::size_of::<(Id, Node, Summary)>() + 128))
    }

    pub(super) fn rebind(&mut self, crypto: &Crypto) {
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
        let Some((node, proof)) = self.0.get(&scope).and_then(|p| p.entries.get(&address)) else {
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
    // Changed/deleted members are first removed; overflow uses ordinary rows.
    pub(super) fn page_plan(&self) -> Result<BTreeMap<u16, Page>> {
        let mut plans = BTreeMap::new();
        for (&address, pending) in &self.pending_scopes {
            if !pending.root {
                continue;
            }
            let scope = pending.scope;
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
    if page.root == address {
        return Ok(true);
    }
    if page.entries.len() >= MEMBERS {
        return Ok(false);
    }
    page.insert(address, (node.clone(), summary))?;
    Ok(true)
}
