//! Counts during one isolated test interval, across both Owners. No plaintext or IDs exported.
use std::collections::HashSet;
use std::sync::Mutex;

#[derive(Default)]
struct Probe {
    seen: HashSet<[u8; 32]>,
    counts: [usize; 5],
    readable: Option<std::time::Instant>,
}

static ACTIVE: Mutex<Option<Probe>> = Mutex::new(None);

pub fn start() {
    assert!(ACTIVE.lock().unwrap().replace(Probe::default()).is_none());
}

pub(super) fn opened(node: bool, raw: &[u8]) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        let i = if node { 0 } else { 2 };
        p.counts[i] += 1;
        if p.seen.insert(*blake3::hash(raw).as_bytes()) {
            p.counts[i + 1] += 1;
        }
    }
}

pub(super) fn snapshot() {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        p.counts[4] += 1;
    }
}

pub fn counts() -> [usize; 5] {
    ACTIVE.lock().unwrap().as_ref().unwrap().counts
}

pub fn readable() {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        p.readable.get_or_insert_with(std::time::Instant::now);
    }
}

pub fn finish() -> ([usize; 5], Option<std::time::Instant>) {
    let p = ACTIVE.lock().unwrap().take().unwrap();
    (p.counts, p.readable)
}
