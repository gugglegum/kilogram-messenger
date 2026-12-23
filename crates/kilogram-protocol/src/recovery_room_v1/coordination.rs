//! Pre-loss control between a room creator and an existing member. These
//! frames carry a proposal, a durable approval, or a signed introduction.
//! Neither direction seed nor a direct invitation is present.
use super::*;
use super::introduction::Introduction;
use super::session::{Purpose, SessionBinding};

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Coordination {
    Observe,
    Install { approvals: Limited<Signed<PolicyReceipt>, { wire::MEMBERS }> },
    IssueIntroduction { request: RequestId, counterpart: Id },
    DeliverIntroductions { pair: [Signed<Introduction>; 2] },
    ReadReady { request: RequestId, counterpart: Id },
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomCoordinationHello {
    pub proposal: Signed<Policy>,
    pub recipient: Id,
    pub action: Coordination,
    pub challenge: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum CoordinationReply {
    Observed { approval: Option<Signed<PolicyReceipt>> },
    Installed { policy: Id },
    Introduction(Signed<Introduction>),
    Delivered { request: RequestId },
    Ready { proofs: Option<([Signed<RoomRoute>; 2], [Signed<ReadyRoute>; 2])> },
}

impl RoomCoordinationHello {
    /// The Owner independently checks both leaves against the current
    /// authenticated room and verifies the installed private carrier.
    pub fn session_binding(&self, creator: Membership, recipient: Membership) -> Result<SessionBinding> {
        let value = &self.proposal.data;
        if self.challenge == [0; 32]
            || creator.leaf != value.creator
            || recipient.leaf != self.recipient
            || self.recipient == value.creator
            || !value.members.contains(&creator)
            || !value.members.contains(&recipient)
        {
            return Err(Error::Binding);
        }
        Policy::check_proposal(&self.proposal, creator.device)?;
        let policy = wire::digest(POLICY, &wire::encode(value, CAP)?);
        let selected = wire::digest(b"room-recovery/1/coordination-action", &wire::encode(&self.action, CAP)?);
        let mut request = [0; 16];
        request.copy_from_slice(&selected[..16]);
        if request == [0; 16] { return Err(Error::Binding); }
        Ok(SessionBinding {
            room: value.room,
            genesis: value.genesis,
            policy,
            request,
            parent: value.head,
            selected,
            leaves: [creator.leaf, recipient.leaf],
            purpose: Purpose::CoordinatePolicy,
        })
    }
}

impl Coordination {
    pub fn counterpart(&self, recipient: Id) -> Id {
        match self {
            Self::IssueIntroduction { counterpart, .. } | Self::ReadReady { counterpart, .. } => *counterpart,
            Self::DeliverIntroductions { pair } => {
                if pair[0].data.member == recipient { pair[1].data.member } else { pair[0].data.member }
            }
            Self::Observe | Self::Install { .. } => [0; 32],
        }
    }
}
