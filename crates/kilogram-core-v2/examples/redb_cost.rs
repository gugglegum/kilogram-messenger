//! Isolate the backend from TLS, the session and archive work. This is
//! a controlled sensitivity check, not a reconstruction of redb pages.
// Use precisely the file adapter and cache of the owner, without
// exposing database handles or diagnostic functions in the public API.
#[path = "../src/experimental/store_io.rs"]
#[allow(dead_code, unused_imports)]
mod store_io;
use anyhow::{Result, ensure};
use redb::TableDefinition;
use std::sync::{Arc, atomic::Ordering};
use tempfile::tempdir;

const TABLE: TableDefinition<&[u8], &[u8]> = TableDefinition::new("probe");

fn main() -> Result<()> {
    for (records, width, rounds) in [
        (1usize, 1, 23),
        (1, 1596, 23),
        (1, 4000, 23),
        (1, 4500, 23),
        (4, 4500, 23),
        (6, 3000, 23),
        (1, 18000, 23),
    ] {
        let dir = tempdir()?;
        let counts = Arc::new(store_io::Counts::default());
        let db = store_io::open(&dir.path().join("db"), true, counts.clone())?;
        let update = |index: usize| -> Result<()> {
            let tx = db.begin_write()?;
            {
                let mut table = tx.open_table(TABLE)?;
                for i in 0..records {
                    let key = *blake3::hash(&i.to_le_bytes()).as_bytes();
                    let bytes = vec![index as u8; width];
                    table.insert(key.as_slice(), bytes.as_slice())?;
                }
            }
            tx.commit()?;
            Ok(())
        };
        update(0)?;
        let before = counts.written.load(Ordering::Relaxed);
        let pages = counts.pages.load(Ordering::Relaxed);
        for i in 1..=rounds {
            update(i)?;
        }
        let total = counts.written.load(Ordering::Relaxed) - before;
        let blocks = (counts.pages.load(Ordering::Relaxed) - pages) / 4096;
        let tx = db.begin_write()?;
        let stats = tx.stats()?;
        ensure!(stats.stored_bytes() >= (records * width) as u64);
        println!(
            "BACKEND records={records} width={width} rounds={rounds} bytes={total} page_size={} units_4k={blocks} payload={} fragmented={} leaves={}",
            stats.page_size(),
            stats.stored_bytes(),
            stats.fragmented_bytes(),
            stats.leaf_pages()
        );
        tx.abort()?;
    }
    Ok(())
}
