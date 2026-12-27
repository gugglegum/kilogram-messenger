//! Ready rows of several open dialogs can share one profile transaction.
//! The sealed TIP authenticates positions in this dialog's bounded tail,
//! and a digest over the ordered encrypted frames. No global replay.
use super::*;
use std::collections::VecDeque;

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Joint {
    pub(super) slots: Vec<u16>,
    pub(super) bytes: u64,
    hash: Id,
}
pub(crate) type Pieces = VecDeque<(u16, Vec<u8>)>;

impl Joint {
    pub(crate) fn push(&mut self, pos: u16, data: &[u8]) -> Result<()> {
        ensure!(
            u64::from(pos) < CUT_COMMITS && self.slots.last().is_none_or(|last| *last < pos),
            "bad shared position"
        );
        ensure!(
            data.len() > FRAME_OVERHEAD && data.len() <= MAX_FRAME && self.bytes < CUT_BYTES,
            "shared frame limit"
        );
        self.slots.push(pos);
        self.bytes += data.len() as u64;
        self.hash = crate::digest(&(self.hash, pos, blake3::hash(data).as_bytes()))?;
        Ok(())
    }
}
pub(crate) struct Staged {
    joint: Joint,
    next: (Stats, Id),
    session: Zeroizing<Vec<u8>>,
}

impl Store {
    #[cfg(feature = "redb-control")]
    fn piece_key(&self, n: u16) -> [u8; 35] {
        append::piece_key(self.namespace, n)
    }

    #[cfg(feature = "redb-control")]
    pub(super) fn pieces(&self) -> Result<Pieces> {
        let mut frames = Pieces::new();
        if self.joint.slots.is_empty() {
            ensure!(self.joint == Joint::default(), "empty shared tail");
            return Ok(frames);
        }
        ensure!(
            self.shared && self.joint.slots.len() <= CUT_COMMITS as usize,
            "shared tail limit"
        );
        let snapshot = self.index_snapshot()?;
        let mut check = Joint::default();
        for &pos in &self.joint.slots {
            let frame = snapshot
                .lookup(&self.piece_key(pos))?
                .context("missing shared frame")?;
            check.push(pos, &frame)?;
            frames.push_back((pos, frame));
        }
        ensure!(check == self.joint, "inconsistent shared journal");
        Ok(frames)
    }

    #[cfg(feature = "redb-control")]
    pub(crate) fn stage_joint(&self, batch: &Batch) -> Result<(Staged, append::Part)> {
        ensure!(
            self.shared && !self.uncertain && !self.due(),
            "shared append unavailable"
        );
        let Batch::Change { session, .. } = batch else {
            anyhow::bail!("expected change")
        };
        let frame = seal(&self.cipher, &self.chain, batch)?;
        let next = self.next(&frame)?;
        let pos = u16::try_from(self.tail().commits)?;
        let mut joint = self.joint.clone();
        joint.push(pos, &frame)?;
        let snapshot = self.index_snapshot()?;
        let key = self.head_key(TIP);
        let tag = snapshot.lookup(&key)?.context("missing tip")?;
        let (base, chain, anchor, previous): (Stats, Id, Id, Joint) =
            decode(&unseal(&self.cipher, &self.tip_aad, &tag)?)?;
        ensure!(
            base == self.base
                && chain == self.base_chain
                && anchor == self.anchor
                && previous == self.joint,
            "stale joint append"
        );

        ensure!(
            snapshot.lookup(&self.piece_key(pos))?.is_none(),
            "occupied frame"
        );
        Ok((
            Staged {
                joint,
                next,
                session: session.apply(&self.session)?,
            },
            append::Part {
                scope: self.namespace,
                position: pos,
                frame,
            },
        ))
    }

    #[cfg(not(feature = "redb-control"))]
    pub(crate) fn stage_joint(
        &self,
        batch: &Batch,
    ) -> Result<(Staged, crate::experimental::catalog::Part)> {
        ensure!(
            self.shared && !self.uncertain && !self.due(),
            "shared append unavailable"
        );
        let Batch::Change { session, .. } = batch else {
            anyhow::bail!("expected change")
        };
        let frame = seal(&self.cipher, &self.chain, batch)?;
        let next = self.next(&frame)?;
        let pos = u16::try_from(self.tail().commits)?;
        let mut joint = self.joint.clone();
        joint.push(pos, &frame)?;
        Ok((
            Staged {
                joint,
                next,
                session: session.apply(&self.session)?,
            },
            crate::experimental::catalog::Part {
                scope: self.namespace,
                generation: self.generation,
                anchor: self.anchor,
                pos,
                frame,
            },
        ))
    }
    pub(crate) fn install_joint(&mut self, staged: Staged) {
        (self.stats, self.chain) = staged.next;
        self.joint = staged.joint;
        self.session = staged.session;
    }
}

#[cfg(all(test, feature = "redb-control"))]
mod tests {
    use super::*;
    use crate::{DeviceIdentity, Profile, ProfileCommands, Ready, experimental::Catalog};
    #[test]
    #[ignore = "integration"]
    fn lost_shared_frame_does_not_discard_peer_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("account");
        let signer = DeviceIdentity::generate()?;
        let local = signer.device_id();
        let db = Catalog::create(&path, local, &[1; 32])?;
        let profile = |peer| Profile {
            signer: DeviceIdentity::from_secret_bytes(signer.secret_bytes()),
            peer,
            storage_key: Zeroizing::new([1; 32]),
        };
        let peers = [
            DeviceIdentity::generate()?.device_id(),
            DeviceIdentity::generate()?.device_id(),
        ];
        let [a_session, _] = crate::tests::sessions()?;
        let [b_session, _] = crate::tests::sessions()?;
        let mut a = db.create_dialog(profile(peers[0]), a_session)?;
        let mut b = db.create_dialog(profile(peers[1]), b_session)?;
        let ids = db.commit_ready(
            [&mut a, &mut b]
                .into_iter()
                .map(|owner| Ready {
                    owner,
                    outgoing: vec![([3; 16], "same".into())],
                })
                .collect(),
        )?;
        let scopes = [a.scope(), b.scope()];
        let key = a.storage.store.piece_key(a.storage.store.joint.slots[0]);
        let Medium::Table(handle) = &a.storage.store.medium else {
            unreachable!()
        };
        let tx = handle.begin_write()?;
        ensure!(tx.open_table(HEAD)?.remove(key.as_slice())?.is_some());
        tx.commit()?;
        assert!(a.checkpoint().is_err());
        drop((a, b, db));
        let db = Catalog::open(&path, local, &[1; 32])?;
        assert!(db.open_dialog(profile(peers[0]), scopes[0]).is_err());
        let b = db.open_dialog(profile(peers[1]), scopes[1])?;
        assert_eq!(b.lookup([3; 16])?, Some((1, ids[1][0])));
        Ok(())
    }
}
