use super::{Frame, Pair};
use anyhow::{Context, Result, bail, ensure};
use futures_executor::block_on;
use libsignal_protocol::{
    CiphertextMessage, DeviceId, GenericSignedPreKey, IdentityKeyPair, IdentityKeyStore,
    InMemSignalProtocolStore as Store, KeyPair, KyberPreKeyRecord, KyberPreKeyStore, PreKeyBundle,
    PreKeyRecord, PreKeySignalMessage, PreKeyStore, ProtocolAddress, SessionRecord, SessionStore,
    SignalMessage, SignedPreKeyRecord, SignedPreKeyStore, Timestamp, initiate_session, kem,
    message_decrypt, message_encrypt,
};
use std::time::SystemTime;

struct End {
    address: ProtocolAddress,
    store: Store,
}

impl End {
    fn new(name: &str, registration: u32) -> Result<Self> {
        let address = ProtocolAddress::new(name.to_owned(), DeviceId::new(1)?);
        let store = Store::new(IdentityKeyPair::generate(&mut rand::rng()), registration)?;
        Ok(Self { address, store })
    }

    async fn publish(&mut self) -> Result<PreKeyBundle> {
        let mut rng = rand::rng();
        let id = self.store.get_identity_key_pair().await?;
        let once = KeyPair::generate(&mut rng);
        let signed = KeyPair::generate(&mut rng);
        let pq = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut rng);
        let sig = id
            .private_key()
            .calculate_signature(&signed.public_key.serialize(), &mut rng)?;
        let pq_sig = id
            .private_key()
            .calculate_signature(&pq.public_key.serialize(), &mut rng)?;
        let now = Timestamp::from_epoch_millis(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
        );
        let (one_id, signed_id, pq_id) = (1u32.into(), 2u32.into(), 3u32.into());
        self.store
            .save_pre_key(one_id, &PreKeyRecord::new(one_id, &once))
            .await?;
        self.store
            .save_signed_pre_key(
                signed_id,
                &SignedPreKeyRecord::new(signed_id, now, &signed, &sig),
            )
            .await?;
        self.store
            .save_kyber_pre_key(pq_id, &KyberPreKeyRecord::new(pq_id, now, &pq, &pq_sig))
            .await?;
        Ok(PreKeyBundle::new(
            self.store.get_local_registration_id().await?,
            self.address.device_id(),
            Some((one_id, once.public_key)),
            signed_id,
            signed.public_key,
            sig.into_vec(),
            pq_id,
            pq.public_key,
            pq_sig.into_vec(),
            *id.identity_key(),
        )?)
    }

    async fn reload(&mut self, peer: &ProtocolAddress) -> Result<usize> {
        let session = self
            .store
            .load_session(peer)
            .await?
            .context("missing session")?;
        ensure!(session.current_pq_state().is_some_and(|s| !s.is_empty()));
        let bytes = session.serialize()?;
        self.store
            .store_session(peer, &SessionRecord::deserialize(&bytes)?)
            .await?;
        Ok(bytes.len())
    }
}

pub(super) struct Signal(End, End);

impl crate::storage::Persist for Signal {
    fn identity(&self, side: usize) -> Result<Vec<u8>> {
        let end = if side == 0 { &self.0 } else { &self.1 };
        Ok(block_on(end.store.get_identity_key_pair())?
            .serialize()
            .into_vec())
    }
    fn snapshot(&self, side: usize) -> Result<Vec<u8>> {
        let (end, peer) = if side == 0 {
            (&self.0, &self.1)
        } else {
            (&self.1, &self.0)
        };
        Ok(block_on(end.store.load_session(&peer.address))?
            .context("missing state")?
            .serialize()?)
    }
    fn restore([a, b]: [Vec<u8>; 2], [id_a, id_b]: [Vec<u8>; 2]) -> Result<Self> {
        let ka = IdentityKeyPair::try_from(id_a.as_slice())?;
        let kb = IdentityKeyPair::try_from(id_b.as_slice())?;
        let mut alice = End {
            address: ProtocolAddress::new("alice".into(), DeviceId::new(1)?),
            store: Store::new(ka, 1)?,
        };
        let mut bob = End {
            address: ProtocolAddress::new("bob".into(), DeviceId::new(1)?),
            store: Store::new(kb, 2)?,
        };
        block_on(alice.store.save_identity(&bob.address, kb.identity_key()))?;
        block_on(bob.store.save_identity(&alice.address, ka.identity_key()))?;
        block_on(
            alice
                .store
                .store_session(&bob.address, &SessionRecord::deserialize(&a)?),
        )?;
        block_on(
            bob.store
                .store_session(&alice.address, &SessionRecord::deserialize(&b)?),
        )?;
        Ok(Self(alice, bob))
    }
    fn replay(&mut self, body: &[u8]) -> Result<Vec<u8>> {
        let packet = CiphertextMessage::SignalMessage(SignalMessage::try_from(body)?);
        let store = &mut self.1.store;
        Ok(block_on(message_decrypt(
            &packet,
            &self.0.address,
            &self.1.address,
            &mut store.session_store,
            &mut store.identity_store,
            &mut store.pre_key_store,
            &store.signed_pre_key_store,
            &mut store.kyber_pre_key_store,
            &mut rand::rng(),
        ))?)
    }
}

impl Pair for Signal {
    fn prepare() -> Result<Self> {
        block_on(async {
            let mut a = End::new("alice", 1)?;
            let mut b = End::new("bob", 2)?;
            let bundle = b.publish().await?;
            // This lab has both endpoints. Pin the two identity keys in memory.
            let sender = a.store.get_identity_key_pair().await?;
            let recipient = b.store.get_identity_key_pair().await?;
            a.store
                .save_identity(&b.address, recipient.identity_key())
                .await?;
            b.store
                .save_identity(&a.address, sender.identity_key())
                .await?;
            initiate_session(
                &b.address,
                &a.address,
                &mut a.store.session_store,
                &mut a.store.identity_store,
                &bundle,
                SystemTime::now(),
                &mut rand::rng(),
            )
            .await?;
            Ok(Self(a, b))
        })
    }

    fn deliver(&mut self, reverse: bool, plain: &[u8]) -> Result<Frame> {
        let (tx, rx) = if reverse {
            (&mut self.1, &mut self.0)
        } else {
            (&mut self.0, &mut self.1)
        };
        let mut rng = rand::rng();
        let packet = block_on(message_encrypt(
            plain,
            &rx.address,
            &tx.address,
            &mut tx.store.session_store,
            &mut tx.store.identity_store,
            SystemTime::now(),
            &mut rng,
        ))?;
        let body = packet.serialize();
        let (parsed, prekey, pq_update) = match packet {
            CiphertextMessage::PreKeySignalMessage(_) => {
                let first = PreKeySignalMessage::try_from(body)?;
                ensure!(first.kyber_ciphertext().is_some());
                let updates = first.message().pq_ratchet().len();
                (CiphertextMessage::PreKeySignalMessage(first), true, updates)
            }
            CiphertextMessage::SignalMessage(_) => {
                let regular = SignalMessage::try_from(body)?;
                let updates = regular.pq_ratchet().len();
                (CiphertextMessage::SignalMessage(regular), false, updates)
            }
            _ => bail!("unexpected message kind"),
        };
        let store = &mut rx.store;
        let actual = block_on(message_decrypt(
            &parsed,
            &tx.address,
            &rx.address,
            &mut store.session_store,
            &mut store.identity_store,
            &mut store.pre_key_store,
            &store.signed_pre_key_store,
            &mut store.kyber_pre_key_store,
            &mut rng,
        ))?;
        ensure!(actual == plain);
        Ok(Frame {
            body: body.to_vec(),
            prekey,
            pq_update,
        })
    }

    fn roundtrip_state(&mut self) -> Result<[usize; 2]> {
        Ok([
            block_on(self.0.reload(&self.1.address))?,
            block_on(self.1.reload(&self.0.address))?,
        ])
    }
}
