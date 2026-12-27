//! Disposable two-party probe. Only run with a trusted framing and pairing
//! controller via private stdin/stdout pipes, never as a public service.
mod link;
use anyhow::{Context, Result, bail, ensure};
use kilogram_core_v2::ProfileCommands;
use kilogram_core_v2::{
    Id, Profile, Request,
    experimental::{Catalog, Engine, Owner},
};
use kilogram_identity::{DeviceId, DeviceIdentity};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError},
    time::Instant,
};
use vodozemac::{
    Curve25519PublicKey,
    olm::{Account, OlmMessage, SessionConfig},
};
use zeroize::Zeroizing;

const MAX_LINE: u64 = 512 * 1024;

#[derive(Deserialize)]
struct Start {
    path: PathBuf,
    engine: Engine,
    device: Id,
    storage: Id,
    reopen: Option<(DeviceId, Id)>,
}

#[derive(Serialize, Deserialize)]
struct Offer {
    device: DeviceId,
    curve: Id,
    prekey: Id,
    proof: Vec<u8>,
}

impl Offer {
    fn bytes(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_allocvec(&(
            "kilogram2.test.offer.1",
            self.device,
            self.curve,
            self.prekey,
        ))?)
    }
}

#[derive(Deserialize)]
struct Pair {
    expected: DeviceId,
    peer: Offer,
    hello: Option<Vec<u8>>,
}

fn input<T: for<'a> Deserialize<'a>>() -> Result<T> {
    use io::Read;
    let mut line = Zeroizing::new(Vec::new());
    io::stdin()
        .lock()
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)?;
    ensure!(line.last() == Some(&b'\n'), "missing or overlong command");
    Ok(serde_json::from_slice(&line)?)
}

fn output(value: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn attach(start: Start, catalog: Option<&Catalog>) -> Result<Owner> {
    let signer = DeviceIdentity::from_secret_bytes(start.device);
    let storage_key = Zeroizing::new(start.storage);
    if let Some((peer, scope)) = start.reopen {
        let profile = Profile {
            signer,
            peer,
            storage_key,
        };
        return match catalog {
            Some(list) => list.open_dialog(profile, scope),
            None => Owner::open(&start.path, start.engine, profile, scope),
        };
    }
    let mut account = Account::new();
    account.generate_one_time_keys(1);
    let mut offer = Offer {
        device: signer.device_id(),
        curve: account.curve25519_key().to_bytes(),
        prekey: account
            .one_time_keys()
            .values()
            .next()
            .context("missing pre-key")?
            .to_bytes(),
        proof: Vec::new(),
    };
    offer.proof = signer.sign(&offer.bytes()?).to_vec();
    output(json!({"offer": offer}))?;

    // The test controller pins both fresh participants out of band.
    let pair: Pair = input()?;
    ensure!(
        pair.expected == pair.peer.device && offer.device != pair.expected,
        "pairing"
    );
    pair.expected
        .verify(&pair.peer.bytes()?, &pair.peer.proof)?;
    let config = SessionConfig::version_1();
    let peer = Curve25519PublicKey::from_bytes(pair.peer.curve);
    let (session, initial) = if let Some(bytes) = pair.hello {
        let OlmMessage::PreKey(first) = OlmMessage::from_parts(0, &bytes)? else {
            bail!("hello")
        };
        let result = account.create_inbound_session(config, peer, &first)?;
        let transcript = postcard::to_allocvec(&(
            "kilogram2.test.init.1",
            &pair.peer,
            &offer,
            result.session.session_id(),
        ))?;
        pair.expected.verify(&transcript, &result.plaintext)?;
        (result.session, None)
    } else {
        let mut session = account.create_outbound_session(
            config,
            peer,
            Curve25519PublicKey::from_bytes(pair.peer.prekey),
        )?;
        let transcript = postcard::to_allocvec(&(
            "kilogram2.test.init.1",
            &offer,
            &pair.peer,
            session.session_id(),
        ))?;
        let (kind, bytes) = session.encrypt(signer.sign(&transcript))?.to_parts();
        ensure!(kind == 0, "pre-key required");
        (session, Some(bytes))
    };
    let profile = Profile {
        signer,
        peer: pair.expected,
        storage_key,
    };
    let owner = match catalog {
        Some(list) => list.create_dialog(profile, session)?,
        None => Owner::create(&start.path, start.engine, profile, session)?,
    };
    if let Some(bytes) = initial {
        output(json!({"hello":bytes}))?;
    }
    Ok(owner)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Command {
    Send {
        request: Request,
        text: String,
    },
    SendReady(Vec<(Request, String)>),
    Lookup(Request),
    Row {
        outgoing: bool,
        number: u64,
    },
    Page {
        outgoing: bool,
        before: Option<u64>,
        limit: usize,
    },
    Envelope(u64),
    Buffered(u64),
    Listen,
    Dial {
        port: u16,
        certificate: Vec<u8>,
    },
    Accept(Vec<u8>),
    SendOriginal(u64),
    SendReceipt(u64),
    SendReceipts([u64; 2]),
    SendRange([u64; 2]),
    RangeProof([u64; 2]),
    Covered(u64),
    SendFrontier,
    Take,
    Proof(u64),
    Committed(u64),
    Status,
    Writes,
    Checkpoint,
    Prepare,
    Finish,
    Compact,
    Storage,
    Consolidate,
    Flush,
    Close,
    Crash,
}

fn handle(owner: &mut Owner, link: &mut link::Link, command: Command) -> Result<Value> {
    Ok(match command {
        Command::SendReady(messages) => json!(owner.send_ready(messages)?),
        Command::Send { request, text } => json!(owner.send(request, text)?),
        Command::Lookup(request) => json!(owner.lookup(request)?),
        Command::Row { outgoing, number } => json!(owner.row(outgoing, number)?),
        Command::Page {
            outgoing,
            before,
            limit,
        } => json!(owner.history_before(outgoing, before, limit)?),
        Command::Envelope(n) => json!(owner.envelope(n)?),
        Command::Buffered(n) => json!(owner.buffered(n)?),
        Command::Listen => json!(link.listen()?),
        Command::Dial { port, certificate } => {
            link.connect(Some(port), certificate)?;
            json!(true)
        }
        Command::Accept(cert) => {
            link.connect(None, cert)?;
            json!(true)
        }
        Command::SendOriginal(n) => {
            let wire = owner.envelope(n)?.context("no envelope")?;
            json!(link.send(owner.scope(), link::Frame::Original(wire))?)
        }
        Command::SendRange([first, last]) => {
            let proof = owner.range_receipt(first, last)?;
            json!(link.send(owner.scope(), link::Frame::Range(proof))?)
        }
        Command::RangeProof([first, last]) => json!(owner.range_receipt(first, last)?),
        Command::Covered(n) => json!(owner.committed(n)?.and_then(|r| r.range())),
        Command::SendReceipts([first, last]) => {
            let proofs = owner.receipts(first, last)?;
            json!(link.send(owner.scope(), link::Frame::StoredBatch(proofs))?)
        }
        Command::SendReceipt(n) => {
            let proof = owner.receipt(n)?.context("no receipt")?;
            json!(link.send(owner.scope(), link::Frame::Stored(proof))?)
        }
        Command::SendFrontier => {
            json!(link.send(owner.scope(), link::Frame::Resume(owner.frontier()?))?)
        }
        Command::Take => {
            let (wire_id, frame) = link.take(owner.scope())?;
            let value = match frame {
                link::Frame::Original(wire) => json!(owner.receive(Instant::now(), wire)?),
                link::Frame::Range(ack) => {
                    owner.acknowledge_range(ack)?;
                    json!(owner.debt()?)
                }
                link::Frame::StoredBatch(acks) => {
                    owner.acknowledge_batch(&acks)?;
                    json!(owner.debt()?)
                }
                link::Frame::Stored(ack) => {
                    owner.acknowledge(ack)?;
                    json!(owner.debt()?)
                }
                link::Frame::Resume(point) => {
                    json!(owner.resume_after(point, 0)?)
                }
            };
            json!([wire_id, value])
        }
        Command::Proof(n) => json!(owner.receipt(n)?),
        Command::Committed(n) => json!(owner.committed(n)?),
        Command::Close => {
            owner.shutdown()?;
            json!(owner.frontier()?)
        }
        Command::Flush => {
            owner.flush()?;
            json!(owner.frontier()?)
        }
        Command::Prepare => json!(owner.begin_checkpoint()?),
        Command::Finish => json!(owner.finish_checkpoint()?),
        Command::Compact => json!(owner.compact_metadata()?),
        Command::Checkpoint => {
            owner.checkpoint()?;
            json!(owner.generation())
        }
        Command::Consolidate => {
            owner.consolidate_profile()?;
            json!(true)
        }
        Command::Storage => json!({
            "generation": owner.generation(), "opening": owner.opening(), "journal_cost":owner.journal_cost(),
            "archive": owner.archive_reads(), "tail": owner.tail(), "collection":owner.last_collection(),
        }),
        Command::Writes => json!(owner.write_meter()?.snapshot()),
        Command::Status => json!({
            "frontier":owner.frontier()?, "debt":owner.debt()?, "pending":owner.pending_count(),
            "stats":owner.stats(),
        }),
        // Deliberately skip destructors and shutdown for the disposable fixture.
        Command::Crash => std::process::exit(73),
    })
}

fn main() -> Result<()> {
    let start: Start = input()?;
    // In this disposable single-dialog example the controller supplies one
    // account secret. The catalog derives its own separated keys from it.
    let mut opening = None;
    let mut repaired = false;
    let catalog = if start.engine == Engine::Segmented {
        let path = start.path.clone();
        let local = DeviceIdentity::from_secret_bytes(start.device).device_id();
        if start.reopen.is_some() {
            let (cards, writer) = Catalog::first_page(&path, local, &start.storage, 20)?;
            ensure!(cards.len() == 1, "expected one prior card");
            opening = Some(cards[0]);
            repaired = writer.is_some();
            Some(match writer {
                Some(recovered) => recovered,
                None => Catalog::open(&path, local, &start.storage)?,
            })
        } else {
            Some(Catalog::create(&path, local, &start.storage)?)
        }
    } else {
        None
    };
    let volume = std::path::absolute(&start.path)?
        .parent()
        .context("missing volume")?
        .to_path_buf();
    let mut owner = attach(start, catalog.as_ref())?;
    let mut current = None;
    if let Some(list) = catalog {
        let cards = list.snapshot()?.page(20)?;
        ensure!(cards.len() == 1, "expected one current card");
        current = Some(cards[0]);
    }
    let mut link = link::Link::new()?;
    output(
        json!({"native":!cfg!(feature="redb-control"),"catalog_repair":repaired,"prior_card":opening,"card":current,"scope":owner.scope(), "pid":std::process::id(), "certificate":link.certificate()}),
    )?;
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        loop {
            let item = input::<Command>();
            let stop = matches!(item, Ok(Command::Close | Command::Crash) | Err(_));
            if tx.send(item).is_err() || stop {
                break;
            }
        }
    });
    let mut last_activity = Instant::now();
    let mut serviced = false;
    loop {
        let idle = (!serviced && owner.maintenance_due())
            .then_some(last_activity + kilogram_core_v2::experimental::QUIET);
        let deadline = owner.deadline().into_iter().chain(idle).min();
        let input = match deadline {
            None => rx.recv().context("reader closed")?,
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    owner.advance(now)?;
                    if idle.is_some_and(|at| at <= now) {
                        serviced = true;
                        if let Err(error) =
                            owner.on_idle(now.duration_since(last_activity), false, || {
                                fs4::available_space(&volume)
                            })
                        {
                            eprintln!("idle maintenance deferred: {error}");
                        }
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => bail!("reader closed"),
            },
        };
        owner.advance(Instant::now())?;
        let Ok(command) = input else {
            owner.shutdown()?;
            bail!("controller disconnected");
        };
        let close = matches!(command, Command::Close);
        let value = handle(&mut owner, &mut link, command)?;
        if close {
            let meter = owner.write_meter().ok();
            drop(owner);
            let mut end = value;
            if let Some(meter) = meter {
                end["writes"] = json!(meter.snapshot());
            }
            output(end)?;
            break;
        }
        output(value)?;
        last_activity = Instant::now();
        serviced = false;
    }
    reader
        .join()
        .map_err(|_| anyhow::anyhow!("reader panicked"))?;
    Ok(())
}
