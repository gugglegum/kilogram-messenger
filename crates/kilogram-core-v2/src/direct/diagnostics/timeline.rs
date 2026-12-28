//! Bounded observation for link-check only. No IDs, addresses or content.
//! Trace marks stay in memory until a requested diagnostic snapshot.
use super::{Instant, RelayUrl, Result, emit, json, region};
use std::sync::{Mutex, OnceLock};

type Mark = (u64, &'static str, &'static str, usize);
const LIMIT: usize = 256;
struct Trace {
    start: Instant,
    marks: Vec<Mark>,
    skipped: u64,
}
static TRACE: OnceLock<Mutex<Trace>> = OnceLock::new();

pub(super) fn enable() {
    if std::env::var("KILOGRAM_LINK_PHASES").as_deref() != Ok("1") {
        return;
    }
    TRACE.get_or_init(|| {
        Mutex::new(Trace {
            start: Instant::now(),
            marks: Vec::with_capacity(LIMIT),
            skipped: 0,
        })
    });
    let _ = iroh::endpoint::RELAY_OBSERVER.set(record);
}

fn record(url: &RelayUrl, label: &'static str, n: usize) {
    if let Some(lock) = TRACE.get()
        && let Ok(mut trace) = lock.lock()
    {
        let us = trace.start.elapsed().as_micros() as u64;
        if trace.marks.len() < LIMIT {
            trace.marks.push((us, region(url), label, n));
        } else {
            trace.skipped += 1;
        }
    }
}

pub(super) fn drain(stage: &str, kind: &str, at: Instant) -> Result<()> {
    let Some(lock) = TRACE.get() else {
        return Ok(());
    };
    let (marks, origin, skipped) = {
        let mut trace = lock
            .lock()
            .map_err(|_| anyhow::anyhow!("trace unavailable"))?;
        let origin = at.saturating_duration_since(trace.start).as_micros();
        let skipped = std::mem::take(&mut trace.skipped);
        // Keep writes allocation-free, even while the snapshot is emitted.
        let marks = std::mem::replace(&mut trace.marks, Vec::with_capacity(LIMIT));
        (marks, origin, skipped)
    };
    for (i, batch) in marks.chunks(40).enumerate() {
        emit(
            json!({"event":"phases","stage":stage,"before":kind,"origin_us":origin,
                    "skipped":if i==0 {skipped} else {0}, "marks":batch}),
        )?;
    }
    Ok(())
}
