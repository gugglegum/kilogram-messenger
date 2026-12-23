//! Only a digest of the displayed reader boundary is in the opening. The
//! actual position is shared after the two current room roles prove possession.
use super::*;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum CutPeer {
    Reader(ReaderHello),
    Creator { room: Id, decision: Id, holder: Id, creator: Id, challenge: Id },
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CutHello {
    pub peer: CutPeer,
    pub selection: Id,
}

impl CutHello {
    pub fn challenge(&self) -> Id {
        match &self.peer { CutPeer::Reader(value) => value.challenge, CutPeer::Creator { challenge, .. } => *challenge }
    }

    pub fn reader_session(&self, mut selected: SessionBinding) -> Result<SessionBinding> {
        if !matches!(self.peer, CutPeer::Reader(_)) || selected.purpose != Purpose::ReaderReadback
            || self.selection == [0; 32]
        { return Err(Error::Binding); }
        selected.purpose = Purpose::CoordinateReaderCut;
        selected.selected = wire::digest(b"room-recovery/1/reader-cut-route",
            &wire::encode(&(selected.selected, self.selection), CAP)?);
        Ok(selected)
    }
}

impl VerifiedPolicy {
    pub fn check_creator_cut_session(&self, hello: &CutHello, known: &ConfirmedCreatorLeaf,
        decision: Id) -> Result<(SessionBinding, Membership)> {
        let CutPeer::Creator { room, decision: selected, holder, creator, challenge } = &hello.peer else { return Err(Error::Binding); };
        if *room != self.policy.room || *selected != decision || *holder != self.holder.leaf
            || *creator != known.proof.leaf().data.id || *challenge == [0; 32] || hello.selection == [0; 32]
            || !self.policy.allow_cut || self.policy.kind != Kind::Channel
        { return Err(Error::Binding); }
        let grant = known.check(self, self.policy.head, self.policy.roster, known.holder_stage.data.head, decision)?;
        let member = Membership { leaf: *creator, device: known.proof.leaf().data.peer.device, floor: grant.floor() };
        let selected = wire::digest(b"room-recovery/1/creator-cut-route", &wire::encode(&(decision, hello.selection), CAP)?);
        Ok((SessionBinding { room: *room, genesis: self.policy.genesis, policy: self.digest,
            request: known.intent.data.request, parent: known.holder_stage.data.head,
            selected, leaves: [*creator, *holder], purpose: Purpose::CoordinateCreatorCut }, member))
    }
}

impl Cut {
    pub fn selection(&self) -> Result<Id> {
        Ok(wire::digest(b"room-recovery/1/display-reader-cut", &wire::encode(self, CAP)?))
    }
}
