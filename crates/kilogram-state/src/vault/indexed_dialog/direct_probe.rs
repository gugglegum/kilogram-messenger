//! Counts during one isolated test interval, across both Owners. No plaintext or IDs exported.
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

#[derive(Default)]
struct Probe {
    seen: HashSet<[u8; 32]>,
    counts: [usize; 5],
    reused: usize,
    by_kind: BTreeMap<super::Namespace, usize>,
    writes: Vec<[usize; 5]>,
    readable: Option<std::time::Instant>,
}

static ACTIVE: Mutex<Option<Probe>> = Mutex::new(None);

pub fn start() {
    assert!(ACTIVE.lock().unwrap().replace(Probe::default()).is_none());
}

pub(super) fn opened(kind: Option<super::Namespace>, raw: &[u8]) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        let i = if let Some(namespace) = kind {
            *p.by_kind.entry(namespace).or_default() += 1;
            2
        } else {
            0
        };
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

pub(super) fn reused() {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        p.reused += 1;
    }
}

pub(super) fn committed(sizes: [usize; 5]) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut()
        && p.writes.len() < 16
    {
        p.writes.push(sizes);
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
    eprintln!("DIRECT_OPEN_TYPES {:?}", p.by_kind);
    eprintln!("DIRECT_REUSED count={}", p.reused);
    for [values, nodes, anchor, manifest, directory] in p.writes {
        eprintln!("DIRECT_WRITE values={values} nodes={nodes} anchor={anchor} manifest={manifest} directory={directory}");
    }
    (p.counts, p.readable)
}
