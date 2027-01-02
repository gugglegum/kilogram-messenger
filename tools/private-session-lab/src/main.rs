//! Two synthetic peers. No networking, production profiles or keys on disk.
use anyhow::{Result, bail, ensure};
use serde_json::json;
use std::time::Instant;

mod mls;
mod olm;
mod signal;
mod storage;

struct Frame {
    body: Vec<u8>,
    prekey: bool,
    pq_update: usize,
}

trait Pair: Sized {
    // Both sides get their public inputs directly. Time the first encrypted
    // message separately from the publication of a bundle or invitation.
    fn prepare() -> Result<Self>;
    fn deliver(&mut self, reverse: bool, plain: &[u8]) -> Result<Frame>;
    fn roundtrip_state(&mut self) -> Result<[usize; 2]>;
}

fn sample<P: Pair>(engine: &str, case: &str, count: u32) -> Result<()> {
    let start = Instant::now();
    let mut peers = P::prepare()?;
    let setup_us = start.elapsed().as_micros();
    let mut intro = Vec::new();
    if case != "no-reply" {
        let hello = peers.deliver(false, &[1; 17])?;
        let answer = peers.deliver(true, &[2; 17])?;
        ensure!(hello.prekey == (engine != "mls") && !answer.prekey);
        intro = vec![hello.body.len(), answer.body.len()];
    }
    let mut bytes = 0;
    let mut prekeys = 0;
    let mut pq_updates = 0;
    let mut largest = 0;
    let timer = Instant::now();
    for n in 0..count {
        let mut plain = [b'x'; 17];
        plain[..4].copy_from_slice(&n.to_le_bytes());
        let frame = peers.deliver(case == "alternate" && n % 2 == 1, &plain)?;
        bytes += frame.body.len();
        prekeys += u32::from(frame.prekey);
        pq_updates += frame.pq_update;
        largest = largest.max(frame.body.len());
    }
    let exchange_us = timer.elapsed().as_micros();
    // Re-load the actual encoded sessions before continuing in both directions.
    let state = peers.roundtrip_state()?;
    peers.deliver(true, &[3; 17])?;
    ensure!(!peers.deliver(false, &[4; 17])?.prekey);
    println!(
        "{}",
        json!({
            "engine":engine, "case":case, "n":count, "setup_us":setup_us,
            "intro_bytes":intro, "body_bytes":bytes, "prekeys":prekeys,
            "pq_update_bytes":pq_updates, "max_frame":largest,
            "exchange_us":exchange_us, "state_bytes":state
        })
    );
    Ok(())
}

fn run<P: Pair>(engine: &str) -> Result<()> {
    for (case, n) in [
        ("no-reply", 38),
        ("one-way", 38),
        ("one-way", 1000),
        ("alternate", 1000),
    ] {
        sample::<P>(engine, case, n)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("olm") => run::<olm::Olm>("olm"),
        Some("signal") => run::<signal::Signal>("signal"),
        Some("mls") => run::<mls::Mls>("mls"),
        Some("groups") => mls::groups(),
        Some("db") => storage::run(),
        _ => bail!("expected olm, signal, mls, groups or db"),
    }
}
