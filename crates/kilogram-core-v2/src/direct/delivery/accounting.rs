//! No network, clocks to wait for, or user profiles. Count serialized Direct
//! packets (before QUIC) and verify replay across two SQLCipher reopen points.
use super::*;
use anyhow::bail;

const COUNT: u64 = 38;

fn route(device: &DeviceIdentity, id: u8) -> Route {
    Route {
        device: device.device_id(),
        ip: Ipv4Addr::LOCALHOST,
        endpoint: *iroh::SecretKey::from_bytes(&[id; 32]).public().as_bytes(),
        port: 31000 + u16::from(id),
    }
}

struct Side {
    signer: DeviceIdentity,
    db: WindowsProfile,
    peer: Peer,
}

impl Side {
    fn stage(path: &Path, signer: DeviceIdentity, review: pair::Review) -> Result<Self> {
        let db = WindowsProfile::create(path, signer.device_id())?;
        db.stage(review.contact, &review.session, "fixture", &review.profile)?;
        let mut peer = Peer::new(review.contact, false, Network::local(), false);
        peer.prepare_signature(&signer)?;
        Ok(Self { signer, db, peer })
    }

    fn reopen(self, path: &Path) -> Result<Self> {
        let Self { signer, db, peer } = self;
        let contact = peer.contact;
        drop((peer, db));
        let db = WindowsProfile::open(path, signer.device_id())?;
        let mut peer = Peer::new(contact, true, Network::local(), false);
        peer.prepare_signature(&signer)?;
        Ok(Self { signer, db, peer })
    }

    fn dialog(&mut self) -> Result<&mut Dialog<Rows>> {
        self.peer.open(&self.db, &self.signer)
    }

    fn exchange(&mut self, to: &mut Self, action: Action) -> Result<(Reply, usize)> {
        let request = postcard::to_allocvec(&Packet::Chat {
            scope: self.peer.contact.scope,
            signature: self.peer.signature.clone(),
            action,
        })?;
        let Packet::Chat {
            scope,
            signature,
            action,
        } = decode(&request)?
        else {
            bail!("expected chat");
        };
        assert_eq!(scope, to.peer.contact.scope);
        let mut events = Vec::new();
        to.peer
            .authenticate(&to.db, &to.signer, signature, &mut events)?;
        let reply = to.peer.incoming(&to.db, &to.signer, action, &mut events)?;
        let response = postcard::to_allocvec(&Response::Chat {
            signature: to.peer.signature.clone(),
            reply,
        })?;
        let Response::Chat { signature, reply } = decode(&response)? else {
            bail!("expected reply");
        };
        self.peer
            .authenticate(&self.db, &self.signer, signature, &mut events)?;
        Ok((reply, request.len() + response.len()))
    }
}

#[test]
#[ignore = "integration"]
fn direct_private_chat_replay_accounting() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    let (x, y) = (DeviceIdentity::generate()?, DeviceIdentity::generate()?);
    let (ra, rb) = (route(&x, 1), route(&y, 2));
    let (mut invite, ticket) = pair::Invitation::issue(ra, &x)?;
    let (join, _, proposal) = pair::Joining::begin(rb, &y, &ticket)?;
    let (left, answer) = invite.receive(&x, rb.endpoint, proposal)?;
    let right = join.finish(rb.device, answer)?;
    assert_eq!(left.code(), right.code());
    let mut tx = Side::stage(&a, x, left)?;
    let mut rx = Side::stage(&b, y, right)?;
    let (reply, hello) = tx.exchange(&mut rx, Action::Hello)?;
    assert!(matches!(reply, Reply::Ready));
    let mut pushes = 0;
    let mut envelopes = 0;
    let mut originals = Vec::new();
    for n in 1..=COUNT {
        let owner = tx.dialog()?;
        let id = owner.send(u128::from(n).to_be_bytes(), "x".repeat(17))?;
        let wire = owner.envelope(n)?.context("missing wire")?;
        envelopes += postcard::to_allocvec(&wire)?.len();
        let (reply, bytes) = tx.exchange(&mut rx, Action::Push(wire.clone()))?;
        assert!(matches!(reply, Reply::Buffered));
        pushes += bytes;
        originals.push((n, id, wire));
    }
    let last = originals.last().context("missing event")?.1;
    let (reply, read) = rx.exchange(
        &mut tx,
        Action::Read {
            through: COUNT,
            event: last,
        },
    )?;
    assert!(matches!(reply, Reply::Ready));
    assert_eq!(rx.dialog()?.frontier()?.number, 0);
    assert_eq!(rx.dialog()?.pending_count(), COUNT as usize);
    assert_eq!(tx.dialog()?.debt()?, COUNT as usize);

    // Drop the volatile tail. Replay must use the exact same ciphertext.
    let mut tx = tx.reopen(&a)?;
    let mut rx = rx.reopen(&b)?;
    assert_eq!(rx.dialog()?.pending_count(), 0);
    for (n, _, wire) in &originals {
        let retry = tx.dialog()?.envelope(*n)?.context("lost debt")?;
        assert_eq!(&retry, wire);
        let (reply, _) = tx.exchange(&mut rx, Action::Push(retry))?;
        assert!(matches!(reply, Reply::Buffered));
    }
    rx.dialog()?.flush()?;
    let mut rx = rx.reopen(&b)?;
    assert_eq!(rx.dialog()?.frontier()?.number, COUNT);
    for (n, id, _) in &originals {
        assert_eq!(rx.dialog()?.row(false, *n)?.1, *id);
    }
    let proof = rx.dialog()?.range_receipt(1, COUNT)?;
    let proof_bytes = postcard::to_allocvec(&proof)?.len();
    let (reply, saved) = rx.exchange(&mut tx, Action::Saved(proof.clone()))?;
    assert!(matches!(reply, Reply::Ready));
    assert_eq!(tx.dialog()?.debt()?, 0);
    let mut tx = tx.reopen(&a)?;
    assert_eq!(tx.dialog()?.debt()?, 0);
    assert_eq!(
        tx.dialog()?.committed(COUNT)?.and_then(|r| r.range()),
        Some(proof)
    );
    let grant = postcard::to_allocvec(&tx.peer.signature)?.len();
    assert_eq!(tx.peer.signature.len(), rx.peer.signature.len());
    println!(
        "chat_bytes messages={COUNT} grant_field={grant} hello_roundtrip={hello} envelopes={envelopes} push_roundtrips={pushes} read_roundtrip={read} range_proof={proof_bytes} saved_roundtrip={saved}"
    );
    Ok(())
}
