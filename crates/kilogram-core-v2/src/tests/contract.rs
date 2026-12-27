//! Run these same public scenarios for every profile implementation. No
//! physical filenames inside a profile, storage internals or test-only hooks.
#[cfg(feature = "experimental-store")]
use crate::experimental::Catalog;
#[cfg(not(feature = "experimental-store"))]
use crate::sqlcipher::Database as Catalog;
use crate::{
    CommitError, Dialog, Id, Profile, ProfileCommands, Ready,
    storage::{Binding, CardReader, CommitResult, ProfileStore, Update},
};
use anyhow::{Context, Result, bail, ensure};
use kilogram_identity::{DeviceId, DeviceIdentity};
use std::{cell::Cell, path::Path, time::Instant};
use vodozemac::olm::{Account, OlmMessage, Session, SessionConfig};
use zeroize::Zeroizing;

pub(crate) fn sessions() -> Result<[Session; 2]> {
    let a = Account::new();
    let mut b = Account::new();
    b.generate_one_time_keys(1);
    let otk = *b.one_time_keys().values().next().context("missing key")?;
    let cfg = SessionConfig::version_1();
    let mut left = a.create_outbound_session(cfg, b.curve25519_key(), otk)?;
    let OlmMessage::PreKey(first) = left.encrypt(b"pair")? else {
        bail!("expected pre-key");
    };
    let mut right = b
        .create_inbound_session(cfg, a.curve25519_key(), &first)?
        .session;
    ensure!(left.decrypt(&right.encrypt(b"pair-ok")?)? == b"pair-ok");
    Ok([left, right])
}

fn profile(local: &DeviceIdentity, peer: &DeviceIdentity, key: Id) -> Profile {
    Profile {
        signer: DeviceIdentity::from_secret_bytes(local.secret_bytes()),
        peer: peer.device_id(),
        storage_key: Zeroizing::new(key),
    }
}

fn roundtrip<P: ProfileStore>() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (a_path, b_path) = (dir.path().join("a"), dir.path().join("b"));
    let (a, b) = (DeviceIdentity::generate()?, DeviceIdentity::generate()?);
    let ab = || profile(&a, &b, [1; 32]);
    let ba = || profile(&b, &a, [2; 32]);
    let [al, br] = sessions()?;
    let mut right = P::create(&b_path, b.device_id(), &[2; 32])?.create_dialog(ba(), br)?;
    let scope = right.scope();
    let request = [7; 16];
    let send = |owner: &mut Dialog<P::Dialog>| owner.send(request, "kept".into());

    let db = P::create(&a_path, a.device_id(), &[1; 32])?;
    let mut left = db.create_dialog(ab(), al)?;
    assert_eq!(scope, left.scope());
    let event = send(&mut left)?;
    let encrypted = left.envelope(1)?.context("missing initial wire")?;
    left.shutdown()?;
    drop((left, db));

    assert!(P::open(&a_path, a.device_id(), &[3; 32]).is_err());
    let db = P::open(&a_path, a.device_id(), &[1; 32])?;
    let mut left = db.open_dialog(ab(), scope)?;
    assert_eq!(left.lookup(request)?, Some((1, event)));
    assert_eq!(send(&mut left)?, event);
    let err = left
        .send(request, "other".into())
        .err()
        .context("unexpected successful write")?;
    assert!(matches!(
        err.downcast_ref::<CommitError>(),
        Some(CommitError::Conflict)
    ));
    assert_eq!(left.debt()?, 1);
    let wire = left.envelope(1)?.context("missing retry envelope")?;
    assert_eq!(wire, encrypted);
    let now = Instant::now();
    assert_eq!(right.receive(now, wire.clone())?, event);
    assert_eq!(right.buffered(1)?.context("missing preview")?.text, "kept");
    assert_eq!(right.receipt(1)?, None);
    right.flush()?;
    let proof = right.receipt(1)?.context("missing receipt")?;
    assert_eq!(proof.event, event);
    assert_eq!(right.receive(now, wire)?, event);
    assert_eq!(right.history_before(false, None, 2)?.len(), 1);
    left.acknowledge(proof.clone())?;
    assert_eq!(left.debt()?, 0);
    assert_eq!(left.envelope(1)?, None);

    // Drop the reply immediately after the durable write, without shutdown.
    left.send([8; 16], "lost response".into())?;
    drop((left, db));
    let db = P::open(&a_path, a.device_id(), &[1; 32])?;
    let mut left = db.open_dialog(ab(), scope)?;
    assert_eq!(left.committed(1)?, Some(proof.clone()));
    left.acknowledge(proof)?;
    let (number, second) = left.lookup([8; 16])?.context("missing result")?;
    assert_eq!(number, 2);
    let wire = left.envelope(2)?.context("missing retry envelope")?;
    assert_eq!(left.send([8; 16], "lost response".into())?, second);
    assert_eq!(left.envelope(2)?, Some(wire.clone()));
    assert_eq!(left.history_before(true, None, 3)?.len(), 2);
    assert_eq!(left.resume_after(right.frontier()?, 0)?, [(2, false)]);
    assert_eq!(right.receive(now, wire)?, second);
    right.shutdown()?;
    drop(right);
    let b_db = P::open(&b_path, b.device_id(), &[2; 32])?;
    let right = b_db.open_dialog(ba(), scope)?;
    left.acknowledge(right.receipt(2)?.context("missing receipt")?)?;
    left.shutdown()?;
    drop((left, db));
    let db = P::open(&a_path, a.device_id(), &[1; 32])?;
    let left = db.open_dialog(ab(), scope)?;
    assert_eq!(left.debt()?, 0);
    assert_eq!(left.lookup(request)?, Some((1, event)));
    assert_eq!(left.row(true, 2)?, right.row(false, 2)?);
    let mut cards = db.snapshot()?;
    let page = cards.page(1)?;
    assert_eq!(page[0].scope, scope);
    assert_eq!(page[0].outstanding, 0);
    assert!(!page[0].needs_refresh);
    assert!(cards.page(1)?.is_empty());
    Ok(())
}

// Decorate the public commit boundary, retaining the actual provider transaction.
struct Lost<P>(P, Cell<bool>);
impl<P: ProfileStore> ProfileStore for Lost<P> {
    type Dialog = P::Dialog;
    type Cards = P::Cards;
    fn create(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Ok(Self(P::create(path, local, key)?, Cell::new(false)))
    }
    fn open(path: &Path, local: DeviceId, key: &Id) -> Result<Self> {
        Ok(Self(P::open(path, local, key)?, Cell::new(false)))
    }
    fn snapshot(&self) -> Result<Self::Cards> {
        self.0.snapshot()
    }
    fn insert(&self, binding: Binding<'_>, session: &Session) -> Result<Self::Dialog> {
        self.0.insert(binding, session)
    }
    fn load(&self, binding: Binding<'_>) -> Result<(Self::Dialog, Session)> {
        self.0.load(binding)
    }
    fn owns(&self, d: &Self::Dialog) -> bool {
        self.0.owns(d)
    }
    fn commit_group(&self, updates: &mut [Update<'_, Self::Dialog>]) -> CommitResult {
        if !self.1.replace(true) {
            return Err(CommitError::Refused(anyhow::anyhow!("no space")));
        }
        self.0.commit_group(updates)?;
        Err(CommitError::Unknown(anyhow::anyhow!("lost group reply")))
    }
}

fn group<P: ProfileStore>() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("account");
    let a = DeviceIdentity::generate()?;
    let b = DeviceIdentity::generate()?;
    let c = DeviceIdentity::generate()?;
    let ab = || profile(&a, &b, [1; 32]);
    let ac = || profile(&a, &c, [1; 32]);
    let db = Lost::<P>::create(&path, a.device_id(), &[1; 32])?;
    let [first, _] = sessions()?;
    let mut x = db.create_dialog(ab(), first)?;
    let [second, _] = sessions()?;
    let mut y = db.create_dialog(ac(), second)?;
    let (sx, sy) = (x.scope(), y.scope());
    let submit = |p: &Lost<P>, x: &mut Dialog<P::Dialog>, y: &mut Dialog<P::Dialog>| {
        p.commit_ready(vec![
            Ready {
                owner: x,
                outgoing: vec![([4; 16], "one".into())],
            },
            Ready {
                owner: y,
                outgoing: vec![([5; 16], "two".into())],
            },
        ])
    };
    let e = submit(&db, &mut x, &mut y)
        .err()
        .context("unexpected successful write")?;
    assert!(matches!(
        e.downcast_ref::<CommitError>(),
        Some(CommitError::Refused(_))
    ));
    assert_eq!((x.debt()?, y.debt()?), (0, 0));
    let e = submit(&db, &mut x, &mut y)
        .err()
        .context("unexpected successful write")?;
    assert!(matches!(
        e.downcast_ref::<CommitError>(),
        Some(CommitError::Unknown(_))
    ));
    assert!(x.send([6; 16], "blocked".into()).is_err());
    assert!(y.envelope(1).is_err());
    drop((x, y, db));
    let db = Lost::<P>::open(&path, a.device_id(), &[1; 32])?;
    let mut x = db.open_dialog(ab(), sx)?;
    let mut y = db.open_dialog(ac(), sy)?;
    let ids = (x.row(true, 1)?.1, y.row(true, 1)?.1);
    let wire = (
        x.envelope(1)?.context("missing retry envelope")?,
        y.envelope(1)?.context("missing retry envelope")?,
    );
    assert_eq!(submit(&db, &mut x, &mut y)?, [vec![ids.0], vec![ids.1]]);
    assert_eq!(
        (
            x.envelope(1)?.context("missing retry envelope")?,
            y.envelope(1)?.context("missing retry envelope")?
        ),
        wire
    );
    assert_eq!((x.debt()?, y.debt()?), (1, 1));
    Ok(())
}

#[test]
#[ignore = "integration"]
fn public_profile_delivery_and_readback() -> Result<()> {
    roundtrip::<Catalog>()
}

#[test]
#[ignore = "integration"]
fn public_profile_group_unknown_and_retry() -> Result<()> {
    group::<Catalog>()
}

// Includes the crash model for a volatile receiver and a mixed
// incoming + outgoing commit that advances a single session.
fn recover_buffer<P: ProfileStore>() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (a, b) = (DeviceIdentity::generate()?, DeviceIdentity::generate()?);
    let ab = || profile(&a, &b, [1; 32]);
    let ba = || profile(&b, &a, [2; 32]);
    let (pa, pb) = (dir.path().join("a"), dir.path().join("b"));
    let [al, br] = sessions()?;
    let db = P::create(&pa, a.device_id(), &[1; 32])?;
    let mut left = db.create_dialog(ab(), al)?;
    let scope = left.scope();
    assert!(P::open(&pa, a.device_id(), &[1; 32]).is_err());
    let mut right = P::create(&pb, b.device_id(), &[2; 32])?.create_dialog(ba(), br)?;
    let ids = left.send_ready((1..=10).map(|k| ([k; 16], k.to_string())).collect())?;
    let saved = left.envelope(2)?.context("missing wire")?;
    let now = Instant::now();
    for n in 1..=3 {
        right.receive(now, left.envelope(n)?.context("missing wire")?)?;
    }
    assert!(right.receipt(1)?.is_none());
    drop(right);
    let mut right = P::open(&pb, b.device_id(), &[2; 32])?.open_dialog(ba(), scope)?;
    assert_eq!(right.frontier()?.number, 0);
    assert_eq!(left.resume_after(right.frontier()?, 0)?.len(), 10);
    assert!(left.delete_local(true, 2, ids[1])?);
    assert_eq!(left.envelope(2)?, Some(saved.clone()));
    for n in 1..=10 {
        right.receive(now, left.envelope(n)?.context("missing retry")?)?;
    }
    assert!(right.range_receipt(1, 10).is_err());
    right.send([1; 16], "reply".into())?;
    assert_eq!(right.frontier()?.number, 10);
    left.receive(now, right.envelope(1)?.context("missing reply")?)?;
    left.advance(now + crate::AGE)?;
    right.acknowledge(left.receipt(1)?.context("missing proof")?)?;
    let first = right.range_receipt(1, 4)?;
    let overlap = right.range_receipt(3, 10)?;
    left.acknowledge_range(first.clone())?;
    left.acknowledge_range(overlap.clone())?;
    left.acknowledge_range(first.clone())?;
    assert!(right.delete_local(false, 2, ids[1])?);
    assert_eq!(right.receive(now, saved)?, ids[1]);
    assert!(right.row(false, 2).is_err());
    right.mark_read(right.frontier()?)?;
    left.shutdown()?;
    right.shutdown()?;
    drop((left, right, db));
    let left = P::open(&pa, a.device_id(), &[1; 32])?.open_dialog(ab(), scope)?;
    let db = P::open(&pb, b.device_id(), &[2; 32])?;
    let right = db.open_dialog(ba(), scope)?;
    assert_eq!(db.snapshot()?.page(1)?[0].unread(), Some(0));
    assert_eq!((left.debt()?, right.debt()?), (0, 0));
    assert_eq!(
        left.committed(3)?.context("missing first")?.range(),
        Some(first)
    );
    assert_eq!(
        left.committed(5)?.context("missing overlap")?.range(),
        Some(overlap)
    );
    assert_eq!(left.lookup([2; 16])?, Some((2, ids[1])));
    assert!(left.row(true, 2).is_err());
    let newest = left.history_before(true, None, 5)?;
    let mut rest = left.history_before(true, Some(newest[0].0.number), 8)?;
    rest.extend(newest);
    assert_eq!(rest.len(), 9);
    assert_eq!(rest, right.history_before(false, None, 10)?);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn public_profile_buffer_range_and_deletion() -> Result<()> {
    recover_buffer::<Catalog>()
}
