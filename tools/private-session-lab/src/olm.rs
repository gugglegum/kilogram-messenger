use super::{Frame, Pair};
use anyhow::{Context, Result, bail, ensure};
use vodozemac::olm::{Account, OlmMessage, Session, SessionConfig};

pub(super) struct Olm {
    sender: Session,
    receiver: Option<Session>,
    bob: Account,
    alice: vodozemac::Curve25519PublicKey,
}

impl crate::storage::Persist for Olm {
    fn snapshot(&self, side: usize) -> Result<Vec<u8>> {
        let session = if side == 0 {
            &self.sender
        } else {
            self.receiver.as_ref().context("missing receiver")?
        };
        Ok(serde_json::to_vec(&session.pickle())?)
    }

    fn restore([a, b]: [Vec<u8>; 2], _: [Vec<u8>; 2]) -> Result<Self> {
        // After establishment the two pickles are sufficient. No new introduction.
        let bob = Account::new();
        Ok(Self {
            sender: Session::from_pickle(serde_json::from_slice(&a)?),
            receiver: Some(Session::from_pickle(serde_json::from_slice(&b)?)),
            alice: bob.curve25519_key(),
            bob,
        })
    }

    fn replay(&mut self, body: &[u8]) -> Result<Vec<u8>> {
        let msg = OlmMessage::from_parts(1, body)?;
        Ok(self
            .receiver
            .as_mut()
            .context("missing receiver")?
            .decrypt(&msg)?)
    }
}

impl Pair for Olm {
    fn prepare() -> Result<Self> {
        let alice = Account::new();
        let mut bob = Account::new();
        bob.generate_one_time_keys(1);
        let once = *bob
            .one_time_keys()
            .values()
            .next()
            .context("missing one-time key")?;
        let sender = alice.create_outbound_session(
            SessionConfig::version_1(),
            bob.curve25519_key(),
            once,
        )?;
        Ok(Self {
            sender,
            receiver: None,
            bob,
            alice: alice.curve25519_key(),
        })
    }

    fn deliver(&mut self, reverse: bool, plain: &[u8]) -> Result<Frame> {
        let from = if reverse {
            self.receiver.as_mut().context("missing receiver")?
        } else {
            &mut self.sender
        };
        let (kind, body) = from.encrypt(plain)?.to_parts();
        let message = OlmMessage::from_parts(kind, &body)?;
        let actual = if reverse {
            self.sender.decrypt(&message)?
        } else if let Some(to) = self.receiver.as_mut() {
            to.decrypt(&message)?
        } else {
            let OlmMessage::PreKey(first) = message else {
                bail!("missing Olm introduction")
            };
            let result =
                self.bob
                    .create_inbound_session(SessionConfig::version_1(), self.alice, &first)?;
            self.receiver = Some(result.session);
            result.plaintext
        };
        ensure!(actual == plain);
        Ok(Frame {
            body,
            prekey: kind == 0,
            pq_update: 0,
        })
    }

    fn roundtrip_state(&mut self) -> Result<[usize; 2]> {
        fn restore(session: &mut Session) -> Result<usize> {
            let bytes = serde_json::to_vec(&session.pickle())?;
            *session = Session::from_pickle(serde_json::from_slice(&bytes)?);
            Ok(bytes.len())
        }
        Ok([
            restore(&mut self.sender)?,
            restore(self.receiver.as_mut().context("missing session")?)?,
        ])
    }
}
