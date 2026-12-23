//! Kilogram application bindings for MLS. MLS ciphertext is opaque at this layer.
use std::{fmt, marker::PhantomData};

use kilogram_identity::{DeviceId, DeviceIdentity};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, SeqAccess, Visitor},
};

pub const ALPN: &[u8] = b"kilogram/m1/ordered-dialog/cbor/2/files/1/groups/1";
pub const MEMBERS: usize = 4;
pub const MAX_CONTROL: usize = 64 * 1024;
pub const MAX_APPLICATION: usize = 12 * 1024;
pub const MAX_TEXT: usize = 4096;
pub const INVITATION_TTL: u64 = 24 * 60 * 60;
pub const DELIVERY_TTL: u64 = 7 * INVITATION_TTL;
pub const SNAPSHOT_LIMIT: usize = 128 * 1024;
pub type Id = [u8; 32];
pub type RequestId = [u8; 16];
pub const HEAD_ANCESTOR_LIMIT: usize = 65;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("Invalid group frame")]
    Encoding,
    #[error("Group frame exceeds its bound")]
    Limit,
    #[error("Group frame signature is invalid")]
    Signature,
    #[error("Group frame binding is invalid")]
    Binding,
}

/// This representation is transparent on the wire and caps reservation and length on decode.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Limited<T, const N: usize>(Vec<T>);

impl<T, const N: usize> Default for Limited<T, N> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T, const N: usize> Limited<T, N> {
    pub fn new(records: Vec<T>) -> Result<Self> {
        (records.len() <= N)
            .then_some(Self(records))
            .ok_or(Error::Limit)
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }

    pub fn push(&mut self, value: T) -> Result<()> {
        if self.0.len() == N {
            return Err(Error::Limit);
        }
        self.0.push(value);
        Ok(())
    }

    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.0.retain(keep);
    }

    pub fn insert(&mut self, position: usize, value: T) -> Result<()> {
        if self.0.len() == N || position > self.0.len() {
            return Err(Error::Limit);
        }
        self.0.insert(position, value);
        Ok(())
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.0.iter_mut()
    }
}

impl<T, const N: usize> std::ops::Deref for Limited<T, N> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Limited<T, N> {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        struct Bounded<T, const N: usize>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Bounded<T, N> {
            type Value = Limited<T, N>;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(out, "a sequence of at most {N} items")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut source: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let expected = source.size_hint().unwrap_or_default();
                if expected > N {
                    return Err(de::Error::custom("group sequence length"));
                }
                let mut records = Vec::with_capacity(expected);
                while let Some(record) = source.next_element()? {
                    if records.len() == N {
                        return Err(de::Error::custom("group sequence limit"));
                    }
                    records.push(record);
                }
                Ok(Limited(records))
            }
        }
        decoder.deserialize_seq(Bounded::<T, N>(PhantomData))
    }
}

pub fn encode<T: Serialize>(value: &T, cap: usize) -> Result<Vec<u8>> {
    let bytes = postcard::to_allocvec(value).map_err(|_| Error::Encoding)?;
    (bytes.len() <= cap).then_some(bytes).ok_or(Error::Limit)
}

pub fn decode<T: for<'a> Deserialize<'a> + Serialize>(bytes: &[u8], cap: usize) -> Result<T> {
    if bytes.is_empty() || bytes.len() > cap {
        return Err(Error::Limit);
    }
    let data = postcard::from_bytes(bytes).map_err(|_| Error::Encoding)?;
    if encode(&data, cap)? != bytes {
        return Err(Error::Encoding);
    }
    Ok(data)
}

pub fn digest(label: &[u8], bytes: &[u8]) -> Id {
    let mut hash = blake3::Hasher::new_derive_key("kilogram groups application v1");
    hash.update(&(label.len() as u64).to_le_bytes());
    hash.update(label);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Peer {
    pub account: Id,
    pub device: Id,
    pub certificate: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Signed<T> {
    pub author: Id,
    pub data: T,
    signature: [[u8; 32]; 2],
}

impl<T: Serialize> Signed<T> {
    pub fn new(signer: &DeviceIdentity, label: &[u8], data: T, cap: usize) -> Result<Self> {
        let signature = signer.sign(&digest(label, &encode(&data, cap)?));
        let (first, last) = signature.split_at(32);
        Ok(Self {
            author: *signer.device_id().as_bytes(),
            data,
            signature: [
                first.try_into().map_err(|_| Error::Signature)?,
                last.try_into().map_err(|_| Error::Signature)?,
            ],
        })
    }

    pub fn verify(&self, author: Id, label: &[u8], cap: usize) -> Result<()> {
        if self.author != author {
            return Err(Error::Binding);
        }
        DeviceId::from_bytes(self.author)
            .verify(
                &digest(label, &encode(&self.data, cap)?),
                &self.signature.concat(),
            )
            .map_err(|_| Error::Signature)
    }
}

pub const GENESIS: &[u8] = b"genesis";
pub const LEAF: &[u8] = b"leaf";
pub const FRAME: &[u8] = b"frame";
pub const EVENT: &[u8] = b"event";
pub const INVITE: &[u8] = b"invite";
pub const TRANSITION: &[u8] = b"transition";
pub const TERMINAL: &[u8] = b"terminal";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Genesis {
    pub group: Id,
    pub title: String,
    pub creator: Peer,
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Head {
    pub epoch: u64,
    pub id: Id,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Leaf {
    pub group: Id,
    pub id: Id,
    pub peer: Peer,
    pub signature_key: Id,
    pub invitation: Id,
}

pub type Roster = Limited<Signed<Leaf>, MEMBERS>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Invitation {
    pub id: Id,
    pub genesis: Signed<Genesis>,
    pub head: Head,
    pub audience: Limited<Peer, MEMBERS>,
    pub target: Peer,
    pub expires: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Add { invitation: Id, member: Id },
    Remove { member: Id },
    ChannelRotate,
    ScopedAdd { invitation: Id, member: Id, proof: Box<scoped::ScopedLeafProof> },
    RecoveredMember { proof: Box<crate::recovery_room_v1::LostMemberTransition> },
}

impl Change {
    pub fn added(&self) -> Option<(Id, Id)> {
        match self {
            Self::Add { invitation, member } | Self::ScopedAdd { invitation, member, .. } => Some((*invitation, *member)),
            Self::Remove { .. } | Self::ChannelRotate | Self::RecoveredMember { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub group: Id,
    pub parent: Head,
    pub head: Head,
    pub commit: Limited<u8, MAX_CONTROL>,
    pub previous_roster: Roster,
    pub roster: Roster,
    pub change: Change,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Closure {
    pub group: Id,
    pub parent: Head,
    pub roster: Roster,
}

pub fn closed_head(closure: &Signed<Closure>) -> Result<Head> {
    Ok(Head {
        epoch: closure
            .data
            .parent
            .epoch
            .checked_add(1)
            .ok_or(Error::Limit)?,
        id: digest(TERMINAL, &encode(closure, MAX_CONTROL)?),
    })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Decision {
    Commit(Signed<Transition>),
    Close(Signed<Closure>),
}

impl Decision {
    pub fn parent(&self) -> Head {
        match self {
            Self::Commit(commit) => commit.data.parent,
            Self::Close(close) => close.data.parent,
        }
    }

    pub fn previous_roster(&self) -> &Roster {
        match self {
            Self::Commit(commit) => &commit.data.previous_roster,
            Self::Close(close) => &close.data.roster,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub group: Id,
    pub head: Head,
    pub member: Id,
    pub request: RequestId,
    pub sequence: u32,
    pub previous: Option<Id>,
    pub parents: Limited<Id, MEMBERS>,
    pub text: String,
}

pub fn event_id(event: &Signed<Event>) -> Result<Id> {
    Ok(digest(b"event-id", &encode(event, MAX_APPLICATION)?))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Delivery {
    Queued,
    AwaitingParent,
    Stored,
    Unknown,
    EpochChanged,
    Expired,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Payload {
    Invite(Signed<Invitation>),
    Readiness {
        invitation: Signed<Invitation>,
    },
    Join {
        invitation: Id,
        leaf: Signed<Leaf>,
        package: Limited<u8, MAX_CONTROL>,
    },
    Advance(Signed<Transition>),
    Welcome {
        transition: Signed<Transition>,
        welcome: Limited<u8, MAX_CONTROL>,
    },
    Text {
        event: Id,
        ciphertext: Limited<u8, MAX_APPLICATION>,
    },
    Leave {
        member: Id,
    },
    Removed {
        previous: Head,
        member: Id,
        commit: Id,
    },
    Closed(Signed<Closure>),
    Receipt {
        wire_id: Id,
        delivery: Delivery,
    },
    Decline {
        invitation: Id,
    },
    HeadHint {
        // Locator only. A matching head identifies which signed decision to
        // ask for; these hashes do not authorize a roster or a transition.
        ancestors: Limited<Head, HEAD_ANCESTOR_LIMIT>,
    },
    RelayAdvance(Signed<Transition>),
    DecisionEvidence(Decision),
    File {
        event: Id,
        ciphertext: Limited<u8, MAX_APPLICATION>,
    },
    ChannelPublication {
        header: Signed<crate::channels_v1::PublicationHeader>,
        ciphertext: Limited<u8, MAX_APPLICATION>,
    },
    ChannelPrefix(Signed<crate::channels_v1::EpochPrefix>),
    ChannelSkip(Signed<crate::channels_v1::Skip>),
    ChannelCursor(crate::channels_v1::Cursor),
    ChannelWindowExhausted(crate::channels_v1::WindowExhausted),
    Revision {
        event: Id,
        ciphertext: Limited<u8, MAX_APPLICATION>,
    },
    ScopedControl {
        control: Limited<u8, MAX_CONTROL>,
    },
    ScopedDisclosure {
        control: Limited<u8, MAX_CONTROL>,
    },
    Reply {
        event: Id,
        ciphertext: Limited<u8, MAX_APPLICATION>,
    },
    ReplyRevision {
        event: Id,
        ciphertext: Limited<u8, MAX_APPLICATION>,
    },
    Reaction {
        event: Id,
        ciphertext: Limited<u8, { crate::reactions_v1::MAX_CIPHERTEXT }>,
    },
    ChannelReaction {
        event: Id,
        step: u64,
        ciphertext: Limited<u8, { crate::reactions_v1::MAX_CIPHERTEXT }>,
    },
    ReactionReceipt(crate::reactions_v1::Receipt),
    ChannelReactionStatus {
        event: Id,
        wire_id: Id,
        request: RequestId,
    },
}

impl Payload {
    pub fn requires_reactions(&self) -> bool {
        matches!(
            self,
            Self::Reaction { .. }
                | Self::ChannelReaction { .. }
                | Self::ReactionReceipt(_)
                | Self::ChannelReactionStatus { .. }
        )
    }

    pub fn requires_replies(&self) -> bool {
        use crate::channels_v1::PublicationKind;
        matches!(self, Self::Reply { .. } | Self::ReplyRevision { .. })
            || matches!(self, Self::ChannelPublication { header, .. }
                if matches!(header.data.kind, PublicationKind::Reply | PublicationKind::ReplyRevision))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub group: Id,
    pub head: Head,
    pub target: Id,
    pub payload: Payload,
}

pub type Packet = Signed<Message>;

pub fn frame_id(packet: &Packet) -> Result<Id> {
    Ok(digest(b"frame-id", &encode(packet, MAX_CONTROL)?))
}

pub mod scoped;
