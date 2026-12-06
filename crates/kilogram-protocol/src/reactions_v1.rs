//! A reaction sets one actor's choice on one authenticated message version.
use crate::{
    groups_v1::{self as group, Head, Limited, RequestId, Signed},
    ordered_dialog_v2::{self as wire, Id, Value, a, b},
    replies_v1::{Reference, Scope},
};
use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] =
    b"kilogram/m1/ordered-dialog/cbor/2/files/1/groups/2/channels/1/revisions/1/replies/1/reactions/1";
pub const SCOPED_ALPN: &[u8] = b"kilogram/m1/ordered-dialog/scoped/1/replies/1/reactions/1";
pub const DIRECT_KIND: u8 = 8;
pub const MAX_BODY: usize = 384;
pub const MAX_APPLICATION: usize = 1024;
pub const MAX_CIPHERTEXT: usize = 2048;
pub const MAX_PACKET: usize = 4096;
pub const GROUP_EVENT: &[u8] = b"groups/1/reaction";
pub const CHANNEL_EVENT: &[u8] = b"channels/1/reader-reaction";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Choice {
    Like,
    Heart,
    Laugh,
    Surprise,
    Sad,
}

impl Choice {
    pub fn index(self) -> usize {
        self as usize
    }

    pub const PALETTE: [Self; 5] = [
        Self::Like,
        Self::Heart,
        Self::Laugh,
        Self::Surprise,
        Self::Sad,
    ];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Position {
    Direct { role: u8, ordinal: u64 },
    Group { member: Id, sequence: u32 },
    Channel { sequence: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub target: Reference,
    pub position: Position,
    pub audience: Id,
    pub choice: Option<Choice>,
}

impl Intent {
    pub fn check(&self) -> group::Result<()> {
        self.target.check().map_err(|_| group::Error::Binding)?;
        let valid = match (self.target.scope, self.position) {
            (Scope::Direct { .. }, Position::Direct { role, ordinal }) => role <= 1 && ordinal != 0,
            (Scope::Room { .. }, Position::Group { member, sequence }) => {
                member != [0; 32] && sequence != 0
            }
            (Scope::Room { .. }, Position::Channel { sequence }) => {
                (1..=crate::channels_v1::EPOCH_PUBLICATIONS as u32).contains(&sequence)
            }
            _ => false,
        };
        if !valid || self.audience == [0; 32] {
            return Err(group::Error::Binding);
        }
        Ok(())
    }

    pub fn digest(&self) -> group::Result<Id> {
        self.check()?;
        Ok(group::digest(
            b"reaction-intent/v1",
            &group::encode(self, MAX_BODY)?,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Body {
    pub intent: Intent,
    pub step: u64,
}

impl Body {
    pub fn check(&self) -> group::Result<()> {
        self.intent.check()?;
        if self.step == 0 {
            return Err(group::Error::Binding);
        }
        Ok(())
    }

    pub fn value(&self) -> wire::Result<Value> {
        self.check()
            .map_err(|_| wire::Error::Invalid("reaction body"))?;
        let encoded =
            group::encode(self, MAX_BODY).map_err(|_| wire::Error::Invalid("reaction body"))?;
        Ok(a([b(encoded)]))
    }

    pub fn parse(value: &Value) -> wire::Result<Self> {
        let body: Self = group::decode(value.fields(1)?[0].bytes()?, MAX_BODY)
            .map_err(|_| wire::Error::Invalid("reaction body"))?;
        body.check()
            .map_err(|_| wire::Error::Invalid("reaction body"))?;
        Ok(body)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GroupEvent {
    pub group: Id,
    pub head: Head,
    pub member: Id,
    pub request: RequestId,
    pub sequence: u32,
    pub previous: Option<Id>,
    pub parents: Limited<Id, { group::MEMBERS }>,
    pub body: Body,
}

impl GroupEvent {
    pub fn id(event: &Signed<Self>) -> group::Result<Id> {
        Ok(group::digest(
            b"group-reaction-id/v1",
            &group::encode(event, MAX_APPLICATION)?,
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChannelEvent {
    pub channel: Id,
    pub head: Head,
    pub reader: Id,
    pub publisher: Id,
    pub request: RequestId,
    pub body: Body,
}

impl ChannelEvent {
    pub fn id(event: &Signed<Self>) -> group::Result<Id> {
        Ok(group::digest(
            b"channel-reader-reaction-id/v1",
            &group::encode(event, MAX_APPLICATION)?,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Effect {
    Applied,
    TargetUnavailable,
    AuthorityChanged,
    Capacity,
    Superseded,
    Conflicted,
    Sequence,
}

impl Effect {
    pub fn code(self) -> u64 {
        self as u64 + 1
    }

    pub fn from_code(code: u64) -> Option<Self> {
        match code {
            1 => Some(Self::Applied),
            2 => Some(Self::TargetUnavailable),
            3 => Some(Self::AuthorityChanged),
            4 => Some(Self::Capacity),
            5 => Some(Self::Superseded),
            6 => Some(Self::Conflicted),
            7 => Some(Self::Sequence),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub wire_id: Id,
    pub event: Id,
    pub request: RequestId,
    pub delivery: group::Delivery,
    pub effect: Option<Effect>,
}
