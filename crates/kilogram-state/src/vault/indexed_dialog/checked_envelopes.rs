//! Memoize successful opens within one open Vault. Always reread the actual
//! envelope from the current transaction. A key, root or digest alone is not a hit.
//! Small LRU sets keep colliding hot paths resident without relaxing the byte checks.
use super::{Id, Summary, tree::Node};
use std::sync::Mutex;
use zeroize::Zeroizing;

pub(super) type Nodes = Checked<(Node, Summary, bool), 1024, 512>;
// Include the common 4,216-byte negotiated selection without increasing
// the aggregate raw/plain ceiling (112 * 4608 < 128 * 4096).
pub(super) const METADATA_CAP: usize = 4608;
// Each Direct turn touches many related metadata rows. Let them share all
// 112 slots: eight collisions must not evict a hot row while other sets are
// empty. Nodes and structures still use the small partitioned sets.
pub(super) type Metadata = Checked<(Zeroizing<Vec<u8>>, Id), 112, METADATA_CAP, 112>;

// A proof-only read can use the structure of a previously authenticated
// text projection, or the size and transition hash of Native. No body is retained.
#[derive(Clone)]
pub(super) enum Shape {
    Text(super::history_types::Binding),
    Native(usize, Id),
    // No queue plaintext. A reader must supply and authenticate its own bytes.
    Queue,
}
pub(super) const SHAPE_CAP: usize = 8192;
pub(super) type Shapes = Checked<(Shape, Id, u64), 32, SHAPE_CAP>;

struct Entry<T> {
    address: Id,
    aad: Box<[u8]>,
    raw: Box<[u8]>,
    checked: T,
}

pub(super) struct Checked<T, const N: usize, const MAX: usize, const WAYS: usize = 8> {
    // Rotate pointers on a hit, not the contents of up to 112 entries.
    slots: Mutex<Vec<Vec<Box<Entry<T>>>>>,
}

impl<T, const N: usize, const MAX: usize, const WAYS: usize> Default for Checked<T, N, MAX, WAYS> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(Vec::new()),
        }
    }
}

impl<T: Clone, const N: usize, const MAX: usize, const WAYS: usize> Checked<T, N, MAX, WAYS> {
    fn index(address: &Id) -> usize {
        usize::from(u16::from_le_bytes([address[0], address[1]])) % (N / WAYS)
    }

    pub(super) fn lookup(&self, address: &Id, aad: &[u8], raw: &[u8]) -> Option<T> {
        let mut slots = self.slots.lock().ok()?;
        let set = slots.get_mut(Self::index(address))?;
        let at = set.iter().position(|e| {
            e.address == *address && e.aad.as_ref() == aad && e.raw.as_ref() == raw
        })?;
        set[..=at].rotate_right(1);
        Some(set[0].checked.clone())
    }

    pub(super) fn remember(
        &self,
        address: &Id,
        aad: &[u8],
        raw: &[u8],
        checked: impl FnOnce() -> T,
    ) {
        if raw.len() > MAX || aad.len() > 512 {
            return;
        }
        if let Ok(mut slots) = self.slots.lock() {
            if slots.is_empty() {
                slots.resize_with(N / WAYS, || Vec::with_capacity(WAYS));
            }
            let set = &mut slots[Self::index(address)];
            if let Some(at) = set.iter().position(|e| e.address == *address && e.aad.as_ref() == aad) {
                set.remove(at);
            } else if set.len() == WAYS {
                set.pop();
            }
            set.insert(0, Box::new(Entry {
                address: *address,
                aad: aad.into(),
                raw: raw.into(),
                checked: checked(),
            }));
        }
    }
}
