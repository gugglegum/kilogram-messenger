//! Counts during one isolated test interval, across both Owners. No plaintext or IDs exported.
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

#[derive(Default)]
struct Probe {
    queue: QueueTrace,
    seen: HashSet<[u8; 32]>,
    counts: [usize; 5],
    reused: usize,
    by_kind: BTreeMap<super::Namespace, usize>,
    writes: Vec<([usize; 5], CommitTiming)>,
    readable: Option<std::time::Instant>,
    marks: Vec<(&'static str, std::time::Instant)>,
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

/// Elapsed time in consecutive phases on the committing Owner. Formatting and
/// printing happen only after the delivery and receipt interval has ended.
pub(super) struct CommitTiming {
    last: std::time::Instant,
    slices: Vec<(&'static str, u128)>,
    pub io: IoTiming,
    pub seals: [usize; 5],
    pub index: [u64; 8],
    pub puts: [u64; 6],
    pub reads_by_tree: [u32; 27],
    pub rows: [u64; 8],
}

#[derive(Default, Debug, Clone, Copy)]
pub(super) struct IoTiming {
    pub reads: u64,
    pub writes: u64,
    pub bytes: usize,
    pub syncs: u64,
    pub read_ns: u128,
    pub write_ns: u128,
    pub sync_ns: u128,
    pub resize_ns: u128,
}

impl CommitTiming {
    pub fn start() -> Self {
        Self {
            last: std::time::Instant::now(),
            slices: Vec::with_capacity(24),
            io: IoTiming::default(),
            seals: [0; 5],
            index: [0; 8],
            puts: [0; 6],
            reads_by_tree: [0; 27],
            rows: [0; 8],
        }
    }
    pub fn mark(&mut self, phase: &'static str) {
        let now = std::time::Instant::now();
        self.slices.push((phase, (now - self.last).as_nanos()));
        self.last = now;
    }
}

pub(super) fn committed(sizes: [usize; 5], timing: CommitTiming) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut()
        && p.writes.len() < 16
    {
        p.writes.push((sizes, timing));
    }
}

pub fn counts() -> [usize; 5] {
    ACTIVE.lock().unwrap().as_ref().unwrap().counts
}

/// One monotonic clock across both loopback owners. Emit only after ACK.
pub fn mark(label: &'static str) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut()
        && p.marks.len() < 96
    {
        p.marks.push((label, std::time::Instant::now()));
    }
}

pub fn readable() {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        p.readable.get_or_insert_with(std::time::Instant::now);
    }
}

pub fn finish() -> ([usize; 5], Option<std::time::Instant>) {
    let p = ACTIVE.lock().unwrap().take().unwrap();
    p.queue.report();
    if let Some((_, start)) = p.marks.first() {
        let trace = p.marks.iter().map(|(label, at)| {
            format!("{label}={}", at.duration_since(*start).as_micros())
        }).collect::<Vec<_>>().join(" ");
        eprintln!("DIRECT_PATH_US {trace}");
    }
    eprintln!("DIRECT_OPEN_TYPES {:?}", p.by_kind);
    eprintln!("DIRECT_REUSED count={}", p.reused);
    for ([values, nodes, anchor, manifest, directory], timing) in p.writes {
        let phases = timing
            .slices
            .iter()
            .map(|(label, ns)| format!("{label}={ns}"))
            .collect::<Vec<_>>()
            .join(" ");
        eprintln!("DIRECT_COMMIT_NS {phases} {:?}", timing.io);
        let [reads, values_read, leaves, branches, page_bytes, prepare, single, publish] = timing.index;
        eprintln!("DIRECT_INDEX reads={reads} values_read={values_read} leaves={leaves} branches={branches} page_bytes={page_bytes} prepare_ns={prepare} single_ns={single} publish_ns={publish}");
        let [node_hit, node_get, value_hit, value_get, node_skip, value_skip, tail_nodes, tail_values] = timing.rows;
        eprintln!("DIRECT_ROWS node_hit={node_hit} node_get={node_get} value_hit={value_hit} value_get={value_get} node_skip={node_skip} value_skip={value_skip} tail_nodes={tail_nodes} tail_values={tail_values}");
        eprintln!("DIRECT_TREE_READS {:?}", timing.reads_by_tree);
        let [count, check, prep, seal, stage, insert] = timing.puts;
        eprintln!("DIRECT_PUTS count={count} check_ns={check} prep_ns={prep} seal_ns={seal} stage_ns={stage} insert_ns={insert}");
        let [values_sealed, transient, logical, node_seals, pages] = timing.seals;
        eprintln!("DIRECT_SEALS values={values_sealed} transient={transient} logical={logical} node_seals={node_seals} pages={pages} root=1 directory={}", usize::from(directory > 0));
        eprintln!(
            "DIRECT_WRITE values={values} nodes={nodes} anchor={anchor} manifest={manifest} directory={directory}"
        );
    }
    (p.counts, p.readable)
}

#[derive(Default)]
struct QueueTrace {
    owner: Option<std::thread::ThreadId>,
    times: Vec<(&'static str, std::time::Instant)>,
    writes: Vec<(u64, Vec<u8>)>,
    sizes: BTreeMap<super::Namespace, Vec<usize>>,
}

pub fn phase(name: &'static str) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut() {
        let q = &mut p.queue;
        if name == "queue" {
            q.owner = Some(std::thread::current().id());
        }
        if q.owner == Some(std::thread::current().id()) {
            q.times.push((name, std::time::Instant::now()));
            if name == "end" {
                q.owner = None;
            }
        }
    }
}

pub(super) fn put(kind: super::Namespace, len: usize) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut()
        && p.queue.owner == Some(std::thread::current().id())
    {
        p.queue.sizes.entry(kind).or_default().push(len);
    }
}

pub(super) fn page(offset: u64, bytes: &[u8]) {
    if let Some(p) = ACTIVE.lock().unwrap().as_mut()
        && p.queue.owner == Some(std::thread::current().id())
        && p.queue.writes.len() < 128
        && bytes.len() <= 32768
    {
        p.queue.writes.push((offset, bytes.to_vec()));
    }
}

impl QueueTrace {
    // Diagnostic only, decoded after the interval. Assumes redb 4.2, region 0,
    // a single leaf per directory and variable-width table definitions.
    fn report(&self) {
        use std::collections::BTreeMap;
        let phases = self
            .times
            .windows(2)
            .map(|p| format!("{}={}", p[1].0, (p[1].1 - p[0].1).as_nanos()))
            .collect::<Vec<_>>()
            .join(" ");
        eprintln!("DIRECT_QUEUE_NS {phases}");
        eprintln!("DIRECT_PUT {:?}", self.sizes);
        let mut pages: BTreeMap<_, _> = self
            .writes
            .iter()
            .map(|(off, b)| (*off, b.as_slice()))
            .collect();
        let Some(h) = pages.remove(&0) else { return };
        let u32at = |b: &[u8], n| u32::from_le_bytes(b[n..n + 4].try_into().unwrap()) as usize;
        let page = |b: &[u8], n| {
            let p = u64::from_le_bytes(b[n..n + 8].try_into().unwrap());
            assert_eq!(p >> 20 & 0xfffff, 0);
            (1 + u32at(h, 16) as u64 + ((p & 0xfffff) << (p >> 59))) * 4096
        };
        let count = |b: &[u8]| usize::from(u16::from_le_bytes([b[2], b[3]]));
        assert_eq!(u32at(h, 12), 4096);
        let slot = 64 + 128 * usize::from(h[9] & 1);
        let mut stack = Vec::new();
        let mut result = BTreeMap::new();
        for (root, system) in [(slot + 8, false), (slot + 40, true)] {
            let Some(b) = pages.remove(&page(h, root)) else {
                continue;
            };
            assert_eq!(b[0], 1);
            let n = count(b);
            let mut k = 4 + 8 * n;
            let mut val = u32at(b, 4 * n);
            for j in 0..n {
                let end = u32at(b, 4 + 4 * j);
                let label = match &b[k..end] {
                    b"od2-values-v5" => "values",
                    b"od2-nodes-v5" => "nodes",
                    b"vault-meta-v1" => "meta",
                    b"od2-queue-pack-v1" => "queue_pack",
                    _ if system => "system",
                    _ => "other",
                };
                if b[val + 9] != 0 {
                    stack.push((label, page(b, val + 10)));
                }
                k = end;
                val = u32at(b, 4 + 4 * (n + j));
            }
            *result.entry(("directory", 1)).or_insert(0usize) += b.len();
        }
        while let Some((label, addr)) = stack.pop() {
            if let Some(b) = pages.remove(&addr) {
                *result.entry((label, b[0])).or_insert(0usize) += b.len();
                if b[0] == 2 {
                    let n = count(b) + 1;
                    for k in 0..n {
                        stack.push((label, page(b, 8 + 16 * n + 8 * k)));
                    }
                }
            }
        }
        eprintln!(
            "DIRECT_PAGES header={} unmatched={} {:?}",
            h.len(),
            pages.values().map(|p| p.len()).sum::<usize>(),
            result
        );
    }
}
