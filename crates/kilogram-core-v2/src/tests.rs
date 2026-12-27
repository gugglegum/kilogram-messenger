use super::*;
use crate::experimental::{Catalog, Engine, Maintenance, Owner, QUIET, Timeline, store::Fault};
use anyhow::bail;
use std::path::Path;
use tempfile::tempdir;
use vodozemac::olm::{Account, SessionConfig};

struct Vault {
    signer: DeviceIdentity,
    peer: DeviceId,
    key: Zeroizing<Id>,
    scope: Id,
    path: std::path::PathBuf,
    engine: Engine,
}

impl Vault {
    fn profile(&self) -> Profile {
        Profile {
            signer: DeviceIdentity::from_secret_bytes(self.signer.secret_bytes()),
            storage_key: self.key.clone(),
            peer: self.peer,
        }
    }

    fn open(&self) -> Result<Owner> {
        Owner::open(&self.path, self.engine, self.profile(), self.scope)
    }
}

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

fn pair(dir: &Path, engine: Engine) -> Result<[(Vault, Owner); 2]> {
    let [left, right] = sessions()?;
    let signers = [DeviceIdentity::generate()?, DeviceIdentity::generate()?];
    let create = |i: usize, session| -> Result<_> {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *key).map_err(|_| anyhow::anyhow!("random"))?;
        let mut vault = Vault {
            signer: DeviceIdentity::from_secret_bytes(signers[i].secret_bytes()),
            peer: signers[1 - i].device_id(),
            key,
            scope: [0; 32],
            path: dir.join(i.to_string()),
            engine,
        };
        let owner = Owner::create(&vault.path, engine, vault.profile(), session)?;
        vault.scope = owner.scope();
        Ok((vault, owner))
    };
    Ok([create(0, left)?, create(1, right)?])
}

fn wire(a: &Owner, n: u64) -> Result<Envelope> {
    a.envelope(n)?.context("missing envelope")
}

#[test]
#[ignore = "integration"]
fn crash_replay_ack_and_unknown_last_message() -> Result<()> {
    for engine in [
        Engine::Journal,
        #[cfg(feature = "redb-control")]
        Engine::Redb,
        Engine::Segmented,
    ] {
        let dir = tempdir()?;
        let [(va, mut a), (vb, mut b)] = pair(dir.path(), engine)?;
        let t = Instant::now();
        assert_eq!(va.scope, vb.scope);
        assert!(va.open().is_err());
        let initial = b.stats();
        assert!(b.deadline().is_none());
        for i in 1..=10 {
            let event = a.send([i; 16], "one local message".into())?;
            assert_eq!(
                b.receive(
                    t + Duration::from_millis(i as u64 * 256),
                    wire(&a, i.into())?
                )?,
                event
            );
        }
        let last = wire(&a, 10)?;
        b.receive(t + AGE, last.clone())?;
        assert_eq!(b.deadline(), Some(t + AGE + Duration::from_millis(256)));
        assert_eq!(b.pending_count(), 10);
        assert_eq!(b.stats().commits, initial.commits);
        assert!(b.receipt(10)?.is_none());
        drop((a, b));
        let mut a = va.open()?;
        let mut b = vb.open()?;
        assert_eq!(wire(&a, 10)?, last);
        assert_eq!(a.debt()?, 10);
        let before = a.stats().commits;
        a.send([1; 16], "one local message".into())?;
        assert!(a.send([1; 16], "different".into()).is_err());
        assert_eq!(a.stats().commits, before);
        assert_eq!(b.frontier()?.number, 0);
        assert!(b.receive(t, last.clone()).is_err());
        for (n, proof) in a.resume(b.frontier()?)? {
            assert!(!proof);
            b.receive(t, wire(&a, n)?)?;
        }
        b.advance(t + AGE - Duration::from_millis(1))?;
        assert!(b.receipt(10)?.is_none());
        b.advance(t + AGE)?;
        assert_eq!(b.stats().commits, initial.commits + 1);
        assert_eq!(b.pending_count(), 0);
        let ack = b.receipt(10)?.context("receipt")?;
        let prefix = b.frontier()?;
        drop(b);
        let mut b = vb.open()?;
        assert_eq!(b.receipt(10)?, Some(ack.clone()));
        b.receive(t, last)?;
        assert_eq!(b.pending_count(), 0);
        let mut bad = ack.clone();
        bad.signature[0] ^= 1;
        assert!(a.acknowledge(bad).is_err());
        assert_eq!(a.debt()?, 10);
        let plan = a.resume(prefix)?.collect::<Vec<_>>();
        for (n, proof) in plan {
            assert!(proof);
            a.acknowledge(b.receipt(n)?.context("saved prefix")?)?;
        }
        a.acknowledge(ack)?;
        assert_eq!(a.debt()?, 0);
        assert!(
            a.resume(Frontier {
                number: 0,
                event: None
            })
            .is_err()
        );
        assert!(
            a.resume(Frontier {
                number: 10,
                event: Some([9; 32])
            })
            .is_err()
        );
        let event = a.send([11; 16], "unknown tail".into())?;
        b.receive(t, wire(&a, 11)?)?;
        drop(b);
        let mut b = vb.open()?;
        assert_eq!(b.frontier()?, prefix);
        assert_eq!(a.resume(prefix)?.collect::<Vec<_>>(), vec![(11, false)]);
        assert_eq!(b.receive(t, wire(&a, 11)?)?, event);
        b.flush()?;
        drop(b);
        let b = vb.open()?;
        assert_eq!(b.row(false, 11)?.1, event);
        assert_eq!(
            a.resume(b.frontier()?)?.collect::<Vec<_>>(),
            vec![(11, true)]
        );
        a.acknowledge(b.receipt(11)?.context("last")?)?;
        drop(a);
        assert_eq!(va.open()?.debt()?, 0);
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn bad_ciphertext_deadline_pressure_and_dependent_send() -> Result<()> {
    let dir = tempdir()?;
    let [(va, mut a), (vb, mut b)] = pair(dir.path(), Engine::Journal)?;
    let t = Instant::now();
    a.send([1; 16], "x".repeat(MAX_TEXT))?;
    let mut invalid = wire(&a, 1)?;
    *invalid.bytes.last_mut().context("ciphertext")? ^= 1;
    assert!(b.receive(t, invalid).is_err());
    assert!(b.deadline().is_none());
    b.receive(t, wire(&a, 1)?)?;
    a.send([2; 16], "x".repeat(MAX_TEXT))?;
    b.receive(t, wire(&a, 2)?)?;
    assert_eq!(b.frontier()?.number, 1);
    assert_eq!(b.pending_count(), 1);
    a.send([3; 16], "third".into())?;
    b.receive(t + AGE, wire(&a, 3)?)?;
    assert_eq!(b.frontier()?.number, 2);
    let before = b.stats().commits;
    b.send([4; 16], "answer".into())?;
    assert_eq!(b.stats().commits, before + 1);
    drop((a, b));
    let b = vb.open()?;
    let mut a = va.open()?;
    assert_eq!(b.frontier()?.number, 3);
    a.receive(t, wire(&b, 1)?)?;
    a.flush()?;
    assert_eq!(a.row(false, 1)?.0.text, "answer");
    Ok(())
}

#[test]
#[ignore = "integration"]
fn unknown_write_outcome_latches_until_reopen() -> Result<()> {
    for engine in [
        Engine::Journal,
        #[cfg(feature = "redb-control")]
        Engine::Redb,
        Engine::Segmented,
    ] {
        for persisted in [false, true] {
            let dir = tempdir()?;
            let [(vault, mut a), (_, mut b)] = pair(dir.path(), engine)?;
            a.storage.store.fault = Some(if persisted {
                Fault::AfterSync
            } else {
                Fault::BeforeWrite
            });
            assert!(a.send([1; 16], "text".into()).is_err());
            assert!(a.lookup([1; 16]).is_err());
            assert!(a.send([2; 16], "next".into()).is_err());
            assert!(a.envelope(1).is_err());
            drop(a);
            let mut a = vault.open()?;
            assert_eq!(a.lookup([1; 16])?.is_some(), persisted);
            a.send([1; 16], "text".into())?;
            assert_eq!(a.debt()?, 1);
            b.receive(Instant::now(), wire(&a, 1)?)?;
            b.flush()?;
            a.storage.store.fault = Some(Fault::AfterSync);
            assert!(a.acknowledge(b.receipt(1)?.context("receipt")?).is_err());
            assert!(a.debt().is_err());
            drop(a);
            assert_eq!(vault.open()?.debt()?, 0);
        }
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn unconfirmed_receiver_write_cannot_issue_proof_before_reopen() -> Result<()> {
    let dir = tempdir()?;
    let [(_, mut a), (vb, mut b)] = pair(dir.path(), Engine::Journal)?;
    let event = a.send([1; 16], "in cache".into())?;
    b.receive(Instant::now(), wire(&a, 1)?)?;
    b.storage.store.fault = Some(Fault::BeforeSync);
    assert!(b.flush().is_err());
    assert!(b.receipt(1).is_err());
    assert!(b.frontier().is_err());
    assert_eq!(a.debt()?, 1);
    drop(b);
    // The full write is visible on this machine. Open syncs it before use.
    let b = vb.open()?;
    assert_eq!(b.frontier()?.event, Some(event));
    a.acknowledge(b.receipt(1)?.context("missing receipt after reopen")?)?;
    assert_eq!(a.debt()?, 0);
    Ok(())
}

#[test]
#[ignore = "integration"]
fn split_prefix_and_crossed_sends() -> Result<()> {
    for engine in [
        Engine::Journal,
        #[cfg(feature = "redb-control")]
        Engine::Redb,
        Engine::Segmented,
    ] {
        let dir = tempdir()?;
        let [(va, mut a), (vb, mut b)] = pair(dir.path(), engine)?;
        let t = Instant::now();
        a.send([1; 16], "left".into())?;
        b.send([1; 16], "right".into())?;
        b.receive(t, wire(&a, 1)?)?;
        a.receive(t, wire(&b, 1)?)?;
        a.flush()?;
        for n in 2..=10 {
            a.send([n; 16], n.to_string())?;
            b.receive(t, wire(&a, n.into())?)?;
            if n == 6 {
                b.flush()?;
            }
        }
        assert_eq!(b.pending_count(), 4);
        assert_eq!(b.frontier()?.number, 6);
        let six = b.receipt(6)?;
        drop((a, b));
        let mut a = va.open()?;
        let mut b = vb.open()?;
        let plan = a.resume(b.frontier()?)?.collect::<Vec<_>>();
        assert_eq!(plan, (1..=10).map(|n| (n, n <= 6)).collect::<Vec<_>>());
        assert_eq!(b.receipt(6)?, six);
        for (n, proof) in plan {
            if proof {
                a.acknowledge(b.receipt(n)?.context("missing earlier receipt")?)?;
            } else {
                b.receive(t, wire(&a, n)?)?;
            }
        }
        assert_eq!(a.debt()?, 4);
        b.flush()?;
        for n in 7..=10 {
            a.acknowledge(b.receipt(n)?.context("missing replay receipt")?)?;
        }
        b.acknowledge(a.receipt(1)?.context("missing reverse receipt")?)?;
        assert_eq!((a.debt()?, b.debt()?), (0, 0));
        assert_eq!(b.row(false, 10)?.0.text, "10");
        assert_eq!(a.row(false, 1)?.0.text, "right");
    }
    Ok(())
}

#[test]
#[ignore = "integration"]
fn journal_rejects_torn_frames_and_wrong_binding_without_repair() -> Result<()> {
    let dir = tempdir()?;
    let [(vault, mut a), _] = pair(dir.path(), Engine::Journal)?;
    let message = "private content absent in plaintext";
    a.send([1; 16], message.into())?;
    drop(a);
    assert!(Owner::open(&vault.path, vault.engine, vault.profile(), [0; 32]).is_err());
    let mut wrong = vault.profile();
    wrong.storage_key[0] ^= 1;
    assert!(Owner::open(&vault.path, vault.engine, wrong, vault.scope).is_err());
    let data = std::fs::read(&vault.path)?;
    assert!(!data.windows(message.len()).any(|x| x == message.as_bytes()));
    let mut corrupt = data.clone();
    let pos = corrupt.len() - 1;
    corrupt[pos] ^= 1;
    for invalid in [&corrupt[..], &data[..pos], &data[..3], &[255; 4]] {
        std::fs::write(&vault.path, invalid)?;
        assert!(vault.open().is_err());
        assert_eq!(std::fs::read(&vault.path)?, invalid);
    }
    Ok(())
}

mod contract;
#[cfg(not(feature = "redb-control"))]
mod native;
mod ranges;
mod segmented;
mod shared;
