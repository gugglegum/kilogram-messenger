//! A revision has its own request and event identity. Its predecessor is a
//! presentation dependency, separate from the transport's causal parents.
use crate::{
    channels_v1::Audience,
    group_files_v1::LeafIdentity,
    groups_v1::{self as group, Head, Id, Limited, Peer, RequestId, Signed},
};
use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] =
    b"kilogram/m1/ordered-dialog/cbor/2/files/1/groups/2/channels/1/revisions/1";
pub const DIRECT_KIND: u8 = 5;
pub const GROUP_EVENT: &[u8] = b"groups/1/revision";
pub const CHANNEL_EVENT: &[u8] = b"channels/1/revision";
pub const MAX_EDITS: u8 = 8;
pub const MAX_BODY: usize = 6 * 1024;
pub const MAX_WAITING: usize = 8;
pub const MAX_ACCOUNT_WAITING: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Scope {
    Direct { context: Id, dialog: Id, epoch: Id },
    Group { id: Id, head: Head },
    Channel { id: Id, head: Head },
}

impl Scope {
    pub fn id(self) -> Id {
        match self {
            Self::Direct { context, .. } => context,
            Self::Group { id, .. } | Self::Channel { id, .. } => id,
        }
    }

    fn check(self) -> group::Result<()> {
        let valid = match self {
            Self::Direct {
                context,
                dialog,
                epoch,
            } => ![context, dialog, epoch].contains(&[0; 32]),
            Self::Group { id, head } | Self::Channel { id, head } => {
                id != [0; 32] && head.id != [0; 32]
            }
        };
        if valid {
            Ok(())
        } else {
            Err(group::Error::Binding)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Author {
    Direct { role: u8, peer: Peer },
    Member(LeafIdentity),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Original {
    pub scope: Scope,
    pub event: Id,
    pub author: Author,
    pub audience: Option<Audience>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Operation {
    Edit(String),
    Retract,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    pub original: Original,
    pub predecessor: Id,
    pub version: u8,
    pub request: RequestId,
    pub edit_stamp: Id,
    pub audience: Option<Audience>,
    pub operation: Operation,
}

impl Revision {
    pub fn check(&self) -> group::Result<()> {
        self.original.scope.check()?;
        let direct = matches!(self.original.scope, Scope::Direct { .. });
        if self.original.event == [0; 32]
            || self.predecessor == [0; 32]
            || self.request == [0; 16]
            || self.edit_stamp == [0; 32]
            || (self.version == 1) != (self.original.event == self.predecessor)
            || direct != self.audience.is_none()
            || direct != self.original.audience.is_none()
        {
            return Err(group::Error::Binding);
        }
        let peer = match self.original.author {
            Author::Direct { role, peer } if direct && role < 2 => peer,
            Author::Member(leaf)
                if !direct && leaf.member != [0; 32] && leaf.incarnation != [0; 32] =>
            {
                leaf.peer
            }
            _ => return Err(group::Error::Binding),
        };
        if [peer.account, peer.device, peer.certificate].contains(&[0; 32]) {
            return Err(group::Error::Binding);
        }
        match &self.operation {
            Operation::Edit(text)
                if (1..=MAX_EDITS).contains(&self.version)
                    && !text.trim().is_empty()
                    && text.len() <= group::MAX_TEXT =>
            {
                Ok(())
            }
            Operation::Retract if (1..=MAX_EDITS + 1).contains(&self.version) => Ok(()),
            _ => Err(group::Error::Binding),
        }
    }

    pub fn encode(&self) -> group::Result<Vec<u8>> {
        self.check()?;
        group::encode(self, MAX_BODY)
    }

    pub fn decode(bytes: &[u8]) -> group::Result<Self> {
        let revision: Self = group::decode(bytes, MAX_BODY)?;
        revision.check()?;
        Ok(revision)
    }

    pub fn intent(&self) -> group::Result<Id> {
        Ok(group::digest(b"revisions/1/intent", &self.encode()?))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub group: Id,
    pub head: Head,
    pub member: Id,
    pub sequence: u32,
    pub previous: Option<Id>,
    pub parents: Limited<Id, { group::MEMBERS }>,
    pub revision: Revision,
}

impl Event {
    pub fn check(&self, channel: bool) -> group::Result<()> {
        self.revision.check()?;
        let group = match self.revision.original.scope {
            Scope::Group { id, .. } if !channel => id,
            Scope::Channel { id, .. } if channel => id,
            _ => return Err(group::Error::Binding),
        };
        let Author::Member(leaf) = self.revision.original.author else {
            return Err(group::Error::Binding);
        };
        if group != self.group
            || leaf.member != self.member
            || self.sequence == 0
            || (self.sequence == 1) != self.previous.is_none()
            || channel && !self.parents.is_empty()
        {
            return Err(group::Error::Binding);
        }
        Ok(())
    }

    pub fn id(event: &Signed<Self>) -> group::Result<Id> {
        Ok(group::digest(
            b"revisions/1/event-id",
            &group::encode(event, group::MAX_APPLICATION)?,
        ))
    }
}
