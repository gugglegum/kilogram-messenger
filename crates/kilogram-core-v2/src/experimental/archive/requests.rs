//! An immutable, sorted run per frozen group of requests. A directory can
//! buffer 1024 entries. On overflow the root drains up to one batch per
//! child to leave space for fresh runs. Below it, follow just one path per
//! branch. Even a cascading merge has at most four paths of 64 steps.
use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

type Entry = (Request, u64);
const WIDTH: usize = 4;
const MOVE: usize = crate::MAX_ITEMS;
const LIMIT: usize = WIDTH * MOVE;
const RUNS: usize = 8;
const LEVELS: usize = size_of::<Request>() * 4;
const CACHE: usize = 32;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Directory {
    pub(super) segments: Vec<Addr>,
    pub(super) children: [Option<Addr>; WIDTH],
}

struct Loaded {
    directory: Directory,
    rows: Vec<Entry>,
}

// One bounded cache per dialog. A directory hash covers all its immutable
// segments. Neither a different generation nor another chat can alias it.
#[derive(Clone, Default)]
pub(super) struct Cache(RefCell<VecDeque<(Addr, Arc<Loaded>)>>);

fn branch(request: Request, depth: usize) -> usize {
    // All 128 bits participate, low bits first for sequential big-endian IDs.
    usize::from((request[15 - depth / 4] >> (2 * (depth % 4))) & 3)
}

fn split_root(rows: &mut Vec<Entry>, per_child: usize) -> [Vec<Entry>; WIDTH] {
    let mut bins: [Vec<Entry>; WIDTH] = Default::default();
    rows.retain(|pair| {
        let bin = &mut bins[branch(pair.0, 0)];
        if bin.len() == per_child {
            return true;
        }
        bin.push(*pair);
        false
    });
    bins
}

impl View<'_> {
    fn directory(&self, id: Addr) -> Result<Arc<Loaded>> {
        let mut cache = self.archive.cache.0.borrow_mut();
        if let Some(pos) = cache.iter().position(|(key, _)| *key == id) {
            let item = cache.remove(pos).context("cache position")?;
            let result = item.1.clone();
            cache.push_front(item);
            return Ok(result);
        }
        let directory: Directory = self.object(id)?;
        ensure!(
            (1..=RUNS).contains(&directory.segments.len()),
            "request runs"
        );
        let mut rows = vec![];
        for hash in &directory.segments {
            let run: Vec<Entry> = self.object(*hash)?;
            ensure!(
                !run.is_empty()
                    && rows.len() + run.len() <= LIMIT
                    && run.windows(2).all(|pair| pair[0].0 < pair[1].0),
                "invalid request run"
            );
            rows.extend(run);
        }
        rows.sort_unstable_by_key(|row| row.0);
        ensure!(
            rows.windows(2).all(|p| p[0].0 != p[1].0),
            "overlapping requests"
        );
        let loaded = Arc::new(Loaded { directory, rows });
        if cache.len() == CACHE {
            cache.pop_back();
        }
        cache.push_front((id, loaded.clone()));
        Ok(loaded)
    }

    pub fn request(&self, id: Request) -> Result<Option<u64>> {
        let mut next = self.archive.root.requests;
        for depth in 0..=LEVELS {
            let Some(hash) = next else { return Ok(None) };
            let node = self.directory(hash)?;
            if let Ok(i) = node.rows.binary_search_by_key(&id, |entry| entry.0) {
                return Ok(Some(node.rows[i].1));
            }
            if depth == LEVELS {
                ensure!(
                    node.directory.children.iter().all(Option::is_none),
                    "request depth"
                );
                return Ok(None);
            }
            next = node.directory.children[branch(id, depth)];
        }
        bail!("invalid request directory")
    }

    pub(super) fn requests(&self, history: &History, out: &mut Append) -> Result<Option<Addr>> {
        let old = self.archive.root.requests;
        if history.sent.is_empty() {
            return Ok(old);
        }
        let mut rows: Vec<_> = history
            .sent
            .iter()
            .map(|s| {
                let row = &s.record.original.row;
                (row.request, row.number)
            })
            .collect();
        ensure!(rows.len() <= MOVE, "oversize request group");
        rows.sort_unstable_by_key(|row| row.0);
        ensure!(
            rows.windows(2).all(|p| p[0].0 != p[1].0),
            "duplicate request"
        );
        self.add_run(old, rows, out, 0).map(Some)
    }

    fn add_run(
        &self,
        mut old: Option<Addr>,
        mut added: Vec<Entry>,
        out: &mut Append,
        start: usize,
    ) -> Result<Addr> {
        let mut parents: Vec<(Directory, usize)> = vec![];
        for depth in start..=LEVELS {
            let prior = old.map(|id| self.directory(id)).transpose()?;
            if let Some(id) = old {
                out.retire.push(id);
            }
            let mut dir = Directory::default();
            let mut descend = None;
            if let Some(node) = prior {
                dir.children = node.directory.children;
                let runs = &node.directory.segments;
                if node.rows.len() + added.len() > LIMIT || runs.len() >= RUNS {
                    out.merges += 1;
                    if depth == 0 {
                        out.root_merges += 1;
                    }
                    out.retire.extend(runs.iter().copied());
                    added.extend_from_slice(&node.rows);
                    added.sort_unstable_by_key(|row| row.0);
                    ensure!(
                        added.windows(2).all(|p| p[0].0 != p[1].0),
                        "duplicate request"
                    );
                    if added.len() > LIMIT && depth == 0 {
                        // Each child gets at most MOVE. At least one bucket
                        // has that many, so the remaining root is never full
                        // beyond LIMIT, even for skewed IDs. The input count
                        // exceeds WIDTH*MOVE, leaving a nonempty root.
                        let bins = split_root(&mut added, MOVE);
                        for (child, rows) in dir.children.iter_mut().zip(bins) {
                            if !rows.is_empty() {
                                *child = Some(self.add_run(*child, rows, out, 1)?);
                            }
                        }
                    } else if added.len() > LIMIT {
                        ensure!(depth < LEVELS, "request depth");
                        let mut counts = [0; WIDTH];
                        for row in &added {
                            counts[branch(row.0, depth)] += 1;
                        }
                        // At least one child has >= MOVE entries. Because the
                        // incoming batch is bounded, that single move suffices.
                        let index = (0..WIDTH)
                            .max_by_key(|i| counts[*i])
                            .context("invalid fanout")?;
                        let mut moved = Vec::with_capacity(MOVE);
                        added.retain(|row| {
                            if moved.len() < MOVE && branch(row.0, depth) == index {
                                moved.push(*row);
                                false
                            } else {
                                true
                            }
                        });
                        descend = Some((index, moved));
                    }
                } else {
                    dir.segments.clone_from(runs);
                }
            }
            dir.segments.push(self.stage(out, &added)?);
            out.run_bytes += out.insert.last().context("missing request run")?.1.len() as u64;
            if let Some((index, rows)) = descend {
                old = dir.children[index];
                parents.push((dir, index));
                added = rows;
                continue;
            }
            let mut hash = self.stage(out, &dir)?;
            while let Some((mut ancestor, index)) = parents.pop() {
                ancestor.children[index] = Some(hash);
                hash = self.stage(out, &ancestor)?;
            }
            return Ok(hash);
        }
        bail!("invalid request path")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_split_preserves_sorted_skewed_and_balanced_ids() {
        // Exercise minimum and maximum final batches, including a one-child
        // distribution. There are no sessions, signed rows or files here.
        for capacity in [1, 2, MOVE] {
            for extra in [1, capacity] {
                for step in [1, WIDTH] {
                    let mut rows = (1..=capacity * WIDTH + extra)
                        .map(|n| (((n * step) as u128).to_be_bytes(), n as u64))
                        .collect::<Vec<_>>();
                    let expected = rows.clone();
                    let bins = split_root(&mut rows, capacity);
                    assert!((1..=capacity * WIDTH).contains(&rows.len()));
                    assert!(rows.windows(2).all(|w| w[0].0 < w[1].0));
                    for (i, bin) in bins.into_iter().enumerate() {
                        assert!(bin.len() <= capacity);
                        assert!(bin.iter().all(|(id, _)| branch(*id, 0) == i));
                        assert!(bin.windows(2).all(|w| w[0].0 < w[1].0));
                        rows.extend(bin);
                    }
                    rows.sort_unstable();
                    assert_eq!(rows, expected);
                }
            }
        }
    }
}
