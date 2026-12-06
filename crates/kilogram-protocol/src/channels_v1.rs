//! Signed application bindings for single-publisher closed channels.
//!
//! The group wire module supplies the bounded encoding and MLS-independent
//! container shapes. A channel never accepts a signature from a group domain.
use crate::groups_v1::{
    self as group, Error, Head, Id, Limited, Peer, RequestId, Result, Roster, Signed,
};
use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] = b"kilogram/m1/ordered-dialog/cbor/2/files/1/groups/2/channels/1";
pub const EPOCH_PUBLICATIONS: usize = 64;
pub const PREFIX_LIMIT: usize = 16 * 1024;
pub const GENESIS: &[u8] = b"channels/1/genesis";
const SCOPED_GROUP_GENESIS: &[u8] = b"scoped-room/v1/group-genesis";
const SCOPED_CHANNEL_GENESIS: &[u8] = b"scoped-room/v1/channel-genesis";
pub const PUBLISHER: &[u8] = b"channels/1/publisher-leaf";
pub const READER: &[u8] = b"channels/1/reader-leaf";
pub const FRAME: &[u8] = b"channels/1/frame";
pub const INVITE: &[u8] = b"channels/1/invite";
pub const ADVANCE: &[u8] = b"channels/1/advance";
pub const CLOSE: &[u8] = b"channels/1/close";
pub const PUBLICATION: &[u8] = b"channels/1/publication";
pub const HEADER: &[u8] = b"channels/1/publication-header";
pub const PREFIX: &[u8] = b"channels/1/epoch-prefix";
pub const POSITION: &[u8] = b"channels/1/position";

/// Signed genesis and leaf domains carry the conversation kind and roles
/// without extending the serialized fields of an existing group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Group,
    Channel,
}

impl Kind {
    pub fn from_genesis(genesis: &Signed<group::Genesis>) -> Result<Self> {
        Self::genesis_mode(genesis).map(|(kind, _)| kind)
    }

    pub fn genesis_mode(genesis: &Signed<group::Genesis>) -> Result<(Self, bool)> {
        let author = genesis.data.creator.device;
        for (kind, scoped) in [(Self::Channel, false), (Self::Group, false), (Self::Channel, true), (Self::Group, true)] {
            if genesis.verify(author, kind.genesis(scoped), 1024).is_ok() {
                return Ok((kind, scoped));
            }
        }
        Err(Error::Signature)
    }

    pub const fn genesis(self, scoped: bool) -> &'static [u8] {
        match (self, scoped) {
            (Self::Group, false) => group::GENESIS,
            (Self::Channel, false) => GENESIS,
            (Self::Group, true) => SCOPED_GROUP_GENESIS,
            (Self::Channel, true) => SCOPED_CHANNEL_GENESIS,
        }
    }

    pub const fn leaf(self, publisher: bool) -> &'static [u8] {
        match (self, publisher) {
            (Self::Group, _) => group::LEAF,
            (Self::Channel, true) => PUBLISHER,
            (Self::Channel, false) => READER,
        }
    }

    pub fn check_leaf(self, id: Id, creator: Peer, leaf: &Signed<group::Leaf>) -> Result<()> {
        let publisher = leaf.data.peer == creator;
        if leaf.data.group != id
            || self == Self::Channel && (leaf.data.invitation == [0; 32]) != publisher
        {
            return Err(Error::Binding);
        }
        leaf.verify(leaf.data.peer.device, self.leaf(publisher), 1024)
    }

    pub const fn frame(self) -> &'static [u8] {
        match self {
            Self::Group => group::FRAME,
            Self::Channel => FRAME,
        }
    }

    pub const fn invitation(self) -> &'static [u8] {
        match self {
            Self::Group => group::INVITE,
            Self::Channel => INVITE,
        }
    }

    pub const fn transition(self) -> &'static [u8] {
        match self {
            Self::Group => group::TRANSITION,
            Self::Channel => ADVANCE,
        }
    }

    pub const fn terminal(self) -> &'static [u8] {
        match self {
            Self::Group => group::TERMINAL,
            Self::Channel => CLOSE,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Audience {
    /// The signed genesis ID or last signed Add/Remove decision ID.
    pub revision: Id,
    /// Digest of the full signed roster including the role and leaf incarnation.
    pub roster: Id,
}

impl Audience {
    pub fn new(revision: Id, roster: &Roster) -> Result<Self> {
        Ok(Self {
            revision,
            roster: group::digest(
                b"channels/1/roster",
                &group::encode(roster, group::MAX_CONTROL)?,
            ),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PublicationIntent {
    pub channel: Id,
    pub publisher_leaf: Id,
    pub audience: Audience,
    pub request: RequestId,
    pub content: ContentIntent,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ContentIntent {
    Text {
        draft_stamp: Id,
        body_digest: Id,
    },
    File {
        object: Id,
        revision: u64,
        descriptor_digest: Id,
    },
    Revision { intent: Id },
    Reply { draft_stamp: Id, body_digest: Id },
    ReplyRevision { intent: Id },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PublicationKind {
    Text,
    File,
    Revision,
    Reply,
    ReplyRevision,
}

/// This signature can be verified without opening the MLS message. A reader
/// checks the signed origin, sequence and expiry before touching its ratchet.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PublicationHeader {
    pub channel: Id,
    pub head: Head,
    pub publisher_leaf: Id,
    pub audience: Audience,
    pub request: RequestId,
    pub kind: PublicationKind,
    pub sequence: u32,
    pub previous: Option<Id>,
    pub event: Id,
    pub issued: u64,
    pub expires: u64,
}

impl PublicationHeader {
    pub fn check(&self) -> Result<()> {
        if self.sequence == 0
            || self.sequence as usize > EPOCH_PUBLICATIONS
            || (self.sequence == 1) != self.previous.is_none()
            || self.issued.checked_add(group::DELIVERY_TTL) != Some(self.expires)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn position(signed: &Signed<Self>, wire: Id) -> Result<Position> {
        Ok(Position {
            sequence: signed.data.sequence,
            previous: signed.data.previous,
            event: signed.data.event,
            wire,
            expires: signed.data.expires,
            header: group::digest(HEADER, &group::encode(signed, group::MAX_APPLICATION)?),
        })
    }
}

impl PublicationIntent {
    pub fn digest(&self) -> Result<Id> {
        Ok(group::digest(
            b"channels/1/publication-intent",
            &group::encode(self, group::MAX_APPLICATION)?,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub sequence: u32,
    pub previous: Option<Id>,
    pub event: Id,
    pub wire: Id,
    pub expires: u64,
    pub header: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EpochPrefix {
    pub channel: Id,
    pub parent: Head,
    pub decision: Id,
    pub positions: Limited<Position, EPOCH_PUBLICATIONS>,
}

impl EpochPrefix {
    pub fn check(&self, channel: Id, parent: Head, decision: Id) -> Result<()> {
        if self.channel != channel || self.parent != parent || self.decision != decision {
            return Err(Error::Binding);
        }
        let mut previous = None;
        for (index, position) in self.positions.iter().enumerate() {
            if position.sequence as usize != index + 1
                || position.previous != previous
                || position.expires == 0
            {
                return Err(Error::Binding);
            }
            previous = Some(position.event);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Skip {
    pub channel: Id,
    pub parent: Head,
    pub position: Position,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub reader_leaf: Id,
    pub head: Head,
    pub sequence: u32,
    pub event: Option<Id>,
    pub prefix: Option<Id>,
}

impl Cursor {
    pub fn check(&self) -> Result<()> {
        if self.sequence as usize > EPOCH_PUBLICATIONS
            || (self.sequence == 0) != self.event.is_none()
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
}

/// Publisher's signed frame reports that this reader's requested head has
/// fallen out of the retained transition window.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WindowExhausted {
    pub reader_leaf: Id,
    pub requested: Head,
    pub earliest: Head,
}

impl WindowExhausted {
    pub fn check(&self) -> Result<()> {
        if self.reader_leaf == [0; 32]
            || self.requested.id == [0; 32]
            || self.earliest.id == [0; 32]
            || self.requested.epoch >= self.earliest.epoch
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
}
