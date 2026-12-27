//! Opt-in local space diagnostic. No transport, real account or saved secrets.
//! Run only under a new disposable path. The Python driver owns its lifetime.
use anyhow::{Context, Result, bail, ensure};
use kilogram_core_v2::ProfileCommands;
use kilogram_core_v2::{Profile, experimental::Catalog};
use kilogram_identity::{DeviceId, DeviceIdentity};
use serde_json::{Value, json};
use std::{fs, path::Path};
use vodozemac::olm::{Account, OlmMessage, Session, SessionConfig};
use zeroize::Zeroizing;

const COUNT: usize = 16;

fn session() -> Result<Session> {
    let a = Account::new();
    let mut b = Account::new();
    b.generate_one_time_keys(1);
    let otk = *b.one_time_keys().values().next().context("missing key")?;
    let cfg = SessionConfig::version_1();
    let mut left = a.create_outbound_session(cfg, b.curve25519_key(), otk)?;
    let OlmMessage::PreKey(first) = left.encrypt(b"pair")? else {
        bail!("expected pre-key")
    };
    let mut right = b
        .create_inbound_session(cfg, a.curve25519_key(), &first)?
        .session;
    ensure!(left.decrypt(&right.encrypt(b"pair-ok")?)? == b"pair-ok");
    Ok(left)
}

#[cfg(not(feature = "redb-control"))]
fn inspect(path: &Path, _compact: bool) -> Result<Value> {
    Ok(json!({"length":path.metadata()?.len(),"native":true}))
}
#[cfg(feature = "redb-control")]
fn inspect(path: &Path, compact: bool) -> Result<Value> {
    let mut db = redb::Database::builder()
        .set_cache_size(4 * 1024 * 1024)
        .open(path)?;
    let changed = compact && db.compact()?;
    let tx = db.begin_write()?;
    let s = tx.stats()?;
    tx.abort()?;
    drop(db);
    Ok(json!({
        "changed":changed, "length":path.metadata()?.len(),
        "pages":s.allocated_pages(), "page_size":s.page_size(),
        "leaves":s.leaf_pages(),"branches":s.branch_pages(),
        "stored":s.stored_bytes(), "metadata":s.metadata_bytes(),
        "fragmented":s.fragmented_bytes()
    }))
}

fn main() -> Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .context("new profile directory")?;
    let dir = Path::new(&root);
    fs::create_dir(dir)?;
    let path = dir.join("profile");
    if let Some(count) = std::env::args().nth(2) {
        return groups(&path, count.parse()?);
    }
    let device = DeviceIdentity::generate()?;
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *key).map_err(|_| anyhow::anyhow!("random"))?;
    let profile = |peer: DeviceId| Profile {
        signer: DeviceIdentity::from_secret_bytes(device.secret_bytes()),
        peer,
        storage_key: key.clone(),
    };
    let catalog = Catalog::create(&path, device.device_id(), &key)?;
    let mut lengths = vec![path.metadata()?.len()];
    let mut expected = Vec::new();
    for n in 1..=COUNT {
        let peer = DeviceIdentity::generate()?.device_id();
        let mut chat = catalog.create_dialog(profile(peer), session()?)?;
        let text = format!("one message in dialog {n}");
        let event = chat.send([1; 16], text.clone())?;
        chat.checkpoint()?;
        chat.shutdown()?;
        expected.push((peer, chat.scope(), event, text));
        drop(chat);
        lengths.push(path.metadata()?.len());
    }
    drop(catalog);
    let initial = path.metadata()?.len();
    // Two control files are copies of precisely the same *closed* database.
    // Keep sidecars in place. Only the original goes through compact().
    let original = dir.join("closed");
    let control = dir.join("control");
    fs::copy(&path, &original)?;
    fs::copy(&path, &control)?;
    ensure!(fs::read(&path)? == fs::read(&control)? && fs::read(&path)? == fs::read(&original)?);
    let normal = inspect(&control, false)?;
    #[cfg(not(feature = "redb-control"))]
    {
        let catalog = Catalog::open(&path, device.device_id(), &key)?;
        let (peer, scope, _, _) = expected.first().context("missing sample")?;
        catalog
            .open_dialog(profile(*peer), *scope)?
            .consolidate_profile()?;
    }
    let packed = inspect(&path, true)?;
    #[cfg(feature = "redb-control")]
    ensure!(normal["stored"] == packed["stored"]);
    fs::copy(&path, dir.join("packed"))?;
    let catalog = Catalog::open(&path, device.device_id(), &key)?;
    ensure!(catalog.snapshot()?.remaining() as usize == COUNT);
    for (peer, scope, event, text) in expected {
        let chat = catalog.open_dialog(profile(peer), scope)?;
        ensure!(chat.lookup([1; 16])? == Some((1, event)));
        ensure!(chat.row(true, 1)?.0.text == text && chat.debt()? == 1);
    }
    drop(catalog);
    println!(
        "{}",
        json!({"dialogs":COUNT, "active":lengths, "closed":initial,
                         "control":normal, "packed":packed, "verified":path.metadata()?.len()})
    );
    Ok(())
}

// Controlled isolated intervals. Publish a boundary, then wait on stdin.
// The driver neither sees keys nor measures profile creation as a send.
fn groups(path: &Path, count: usize) -> Result<()> {
    use kilogram_core_v2::{Ready, experimental::Owner};
    use std::io::{self, Write};
    ensure!([2, 4, 8, 16].contains(&count), "group size");
    let device = DeviceIdentity::generate()?;
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *key).map_err(|_| anyhow::anyhow!("random"))?;
    let profile = |peer| Profile {
        signer: DeviceIdentity::from_secret_bytes(device.secret_bytes()),
        peer,
        storage_key: key.clone(),
    };
    let catalog = Catalog::create(path, device.device_id(), &key)?;
    let mut chats = Vec::new();
    let mut expected = Vec::new();
    for _ in 0..count {
        let peer = DeviceIdentity::generate()?.device_id();
        let mut chat = catalog.create_dialog(profile(peer), session()?)?;
        // Same initial state for both paths, including dirty catalog.
        chat.send([0; 16], "warm".to_string())?;
        expected.push((peer, chat.scope(), Vec::new()));
        chats.push(chat);
    }
    let measure = |chats: &[Owner]| -> Result<(u64, u64)> {
        let db = chats[0].write_meter()?.snapshot()[0];
        let mut total = (db.bytes, db.syncs);
        for chat in chats {
            let item = chat.write_meter()?.snapshot()[2];
            total.0 += item.bytes;
            total.1 += item.syncs;
        }
        Ok(total)
    };
    let mut n = 0u8;
    println!("ready");
    io::stdout().flush()?;
    for together in [false, true, true, false] {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        ensure!(line.trim() == "run", "missing start");
        let before = measure(&chats)?;
        let mut steps = Vec::new();
        for _ in 0..12 {
            let from = path.metadata()?.len();
            let start = chats[0].write_meter()?.snapshot()[0];
            let meter = measure(&chats)?;
            n += 1;
            let make = || ([n; 16], "one local message".to_string());
            let ids = if together {
                catalog.commit_ready(
                    chats
                        .iter_mut()
                        .map(|owner| Ready {
                            owner,
                            outgoing: vec![make()],
                        })
                        .collect(),
                )?
            } else {
                chats
                    .iter_mut()
                    .map(|chat| chat.send_ready(vec![make()]))
                    .collect::<Result<Vec<_>>>()?
            };
            let to = path.metadata()?.len();
            let end = chats[0].write_meter()?.snapshot()[0];
            let now = measure(&chats)?;
            steps.push(
                json!({"from":from,"to":to,"resizes":end.resizes-start.resizes,
                "syncs":now.1-meter.1,"bytes":now.0-meter.0}),
            );
            ensure!(ids.len() == count);
            for (row, events) in expected.iter_mut().zip(ids) {
                ensure!(events.len() == 1);
                row.2.push(events[0]);
            }
        }
        let after = measure(&chats)?;
        println!(
            "{}",
            json!({"joint":together,"bytes":after.0-before.0,"syncs":after.1-before.1,"steps":steps})
        );
        io::stdout().flush()?;
    }
    // Worst case, force the entire remaining shared journal into redb
    // while no chat has cut its unacknowledged sends yet.
    let before = measure(&chats)?;
    chats[0].consolidate_profile()?;
    let after = measure(&chats)?;
    chats[0].consolidate_profile()?;
    ensure!(after == measure(&chats)?);
    println!(
        "{}",
        json!({"native":!cfg!(feature="redb-control"),"bytes":after.0-before.0,"syncs":after.1-before.1})
    );
    drop((chats, catalog));
    let catalog = Catalog::open(path, device.device_id(), &key)?;
    for (peer, scope, rows) in expected {
        let chat = catalog.open_dialog(profile(peer), scope)?;
        ensure!(chat.debt()? == 49);
        for (i, event) in rows.into_iter().enumerate() {
            ensure!(chat.lookup([i as u8 + 1; 16])? == Some((i as u64 + 2, event)));
        }
    }
    println!("reopened");
    Ok(())
}
