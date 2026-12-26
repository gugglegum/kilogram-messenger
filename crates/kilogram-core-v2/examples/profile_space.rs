//! Opt-in local space diagnostic. No transport, real account or saved secrets.
//! Run only under a new disposable path. The Python driver owns its lifetime.
use anyhow::{Context, Result, bail, ensure};
use kilogram_core_v2::{Catalog, Profile};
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
    let packed = inspect(&path, true)?;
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
