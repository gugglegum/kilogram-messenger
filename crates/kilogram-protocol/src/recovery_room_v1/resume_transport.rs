//! On the holder-reader and publisher-holder routes, exchange only exact
//! bounded recovery controls. Ordinary messages and locators are absent.
use super::*;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum ResumeTurn {
    Checkpoint,
    Offer,
    Confirm,
    Readback,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeHello {
    pub peer: CutPeer,
    pub turn: ResumeTurn,
    pub selected: Id,
}

impl ResumeHello {
    pub fn challenge(&self) -> Id {
        match &self.peer {
            CutPeer::Reader(reader) => reader.challenge,
            CutPeer::Creator { challenge, .. } => *challenge,
        }
    }

    pub fn reader_session(&self, mut selected: SessionBinding) -> Result<SessionBinding> {
        if !matches!(self.peer, CutPeer::Reader(_)) || selected.purpose != Purpose::ReaderReadback
            || self.selected == [0; 32] || self.challenge() == [0; 32]
        { return Err(Error::Binding); }
        selected.purpose = Purpose::ResumeReader;
        selected.selected = wire::digest(b"kg/room-recovery/resume-reader-route/v1",
            &wire::encode(&(selected.selected, self.turn, self.selected), CAP)?);
        Ok(selected)
    }
}

impl VerifiedPolicy {
    /// The new publisher route still proves both exact roles under the old
    /// policy. A Resume packet cannot use a session bound for a Cut.
    pub fn check_resume_broker_session(&self, hello: &ResumeHello, durable: &ConfirmedCreatorLeaf,
        decision: Id) -> Result<(SessionBinding, Membership)> {
        let CutPeer::Creator { room, decision: selected, holder, creator, challenge } = &hello.peer else { return Err(Error::Binding); };
        if *room != self.policy.room || *selected != decision || *holder != self.holder.leaf
            || *creator != durable.proof.leaf().data.id || *challenge == [0; 32] || hello.selected == [0; 32]
            || !self.policy.allow_cut || self.policy.kind != Kind::Channel
        { return Err(Error::Binding); }
        let grant = durable.check(self, self.policy.head, self.policy.roster, durable.holder_stage.data.head, decision)?;
        let current = Membership { leaf: *creator, device: durable.proof.leaf().data.peer.device, floor: grant.floor() };
        let selected = wire::digest(b"kg/room-recovery/resume-broker-route/v1", &wire::encode(&(decision, hello.turn, hello.selected), CAP)?);
        Ok((SessionBinding { room: *room, genesis: self.policy.genesis, policy: self.digest,
            request: durable.intent.data.request, parent: durable.holder_stage.data.head, selected,
            leaves: [*creator, *holder], purpose: Purpose::ResumeBroker,
        }, current))
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeReaderPosition {
    pub reader: Id,
    pub retained: Head,
}

impl ResumeReaderPosition {
    pub fn selection(&self) -> Result<Id> {
        if self.reader == [0; 32] || self.retained.id == [0; 32] { return Err(Error::Binding); }
        Ok(wire::digest(b"kg/room-recovery/resume-reader-position/v1", &wire::encode(self, CAP)?))
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResumeReceipt {
    pub confirmations: [Signed<ResumeReaderStage>; 3],
    pub committed: Signed<ResumeCommitted>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ReaderResumeControl {
    Checkpoint(ResumeReaderPosition),
    Offer(Box<ResumeOffer>),
    Confirm(Signed<ResumeReaderStage>),
    Readback(RequestId),
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ResumeBrokerControl {
    Checkpoint(ResumeReaderPosition),
    Offer {
        checkpoints: Box<[Signed<ResumeCheckpoint>; 2]>,
        offer: Box<ResumeOffer>,
        holder: Signed<ResumeReader>,
    },
    Confirm {
        request: RequestId,
        holder: Signed<ResumeReaderStage>,
        reader: Signed<ResumeReaderStage>,
    },
    Readback(RequestId),
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ResumeReaderReadback {
    Waiting,
    Checkpoints(Box<[Signed<ResumeCheckpoint>; 2]>),
    Stage(Box<ResumeStageEnvelope>),
    Committed(Box<ResumeReceipt>),
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ResumeBrokerReadback {
    Waiting,
    Checkpoint(Box<Signed<ResumeCheckpoint>>),
    Stage(Box<ResumeStageEnvelope>),
    Committed(Box<ResumeReceipt>),
}

impl ResumeOffer {
    pub fn selection(&self) -> Result<Id> {
        Ok(wire::digest(b"kg/room-recovery/resume-offer-selection/v1", &wire::encode(&self.request, CAP)?))
    }
}

impl ResumeReaderStage {
    pub fn selection(&self) -> Result<Id> {
        Ok(wire::digest(b"kg/room-recovery/resume-confirm-selection/v1", &wire::encode(self, CAP)?))
    }
}

pub fn resume_readback_selection(request: RequestId) -> Result<Id> {
    if request == [0; 16] { return Err(Error::Binding); }
    Ok(wire::digest(b"kg/room-recovery/resume-readback-selection/v1", &request))
}

impl ReaderResumeControl {
    pub fn check_hello(&self, hello: &ResumeHello) -> Result<()> {
        let (turn, chosen) = match self {
            Self::Checkpoint(position) => (ResumeTurn::Checkpoint, position.selection()?),
            Self::Offer(offer) => (ResumeTurn::Offer, offer.selection()?),
            Self::Confirm(stage) => (ResumeTurn::Confirm, stage.data.selection()?),
            Self::Readback(request) => (ResumeTurn::Readback, resume_readback_selection(*request)?),
        };
        if !matches!(hello.peer, CutPeer::Reader(_)) || hello.turn != turn || hello.selected != chosen { return Err(Error::Binding); }
        Ok(())
    }
}

impl ResumeBrokerControl {
    pub fn check_hello(&self, hello: &ResumeHello) -> Result<()> {
        let (turn, chosen) = match self {
            Self::Checkpoint(position) => (ResumeTurn::Checkpoint, position.selection()?),
            Self::Offer { offer, .. } => (ResumeTurn::Offer, offer.selection()?),
            Self::Confirm { holder, reader, .. } if holder.data == reader.data => (ResumeTurn::Confirm, holder.data.selection()?),
            Self::Confirm { .. } => return Err(Error::Binding),
            Self::Readback(request) => (ResumeTurn::Readback, resume_readback_selection(*request)?),
        };
        if !matches!(hello.peer, CutPeer::Creator { .. }) || hello.turn != turn || hello.selected != chosen { return Err(Error::Binding); }
        Ok(())
    }
}
