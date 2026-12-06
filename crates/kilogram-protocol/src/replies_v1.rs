//! A reply references one original and the selected version in its own scope.
use crate::{
    groups_v1::{self as group, Head, Limited, RequestId, Signed},
    ordered_dialog_v2::{self as wire, Id, Value, a, b, decode, encode, u},
};
use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] =
    b"kilogram/m1/ordered-dialog/cbor/2/files/1/groups/2/channels/1/revisions/1/replies/1";
pub const SCOPED_ALPN: &[u8] = b"kilogram/m1/ordered-dialog/scoped/1/replies/1";
pub const DIRECT_KIND: u8 = 6;
pub const DIRECT_REVISION_KIND: u8 = 7;
pub const GROUP_EVENT: &[u8] = b"groups/1/reply";
pub const CHANNEL_EVENT: &[u8] = b"channels/1/reply";
pub const GROUP_REVISION: &[u8] = b"groups/1/reply-revision";
pub const CHANNEL_REVISION: &[u8] = b"channels/1/reply-revision";
pub const MAX_TEXT: usize = 3840;
pub const MAX_BODY: usize = 4096;
pub const MAX_REFERENCE: usize = 256;

pub fn is_revision_kind(kind: u8) -> bool {
    matches!(
        kind,
        crate::revisions_v1::DIRECT_KIND | DIRECT_REVISION_KIND
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Version {
    OriginalText,
    Edit(Id),
    FileCard,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Scope {
    Direct { dialog: Id, epoch: Id },
    Room { head: Head },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    pub scope: Scope,
    pub event: Id,
    pub version: Version,
}

/// Local immutable composer target. It is never included in the reply wire body.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CapturedTarget {
    Direct {
        reference: Reference,
        certificates: [Id; 2],
    },
    Room {
        reference: Reference,
        audience: crate::channels_v1::Audience,
        leaf: crate::group_files_v1::LeafIdentity,
    },
}

impl CapturedTarget {
    pub fn reference(self) -> Reference {
        match self {
            Self::Direct { reference, .. } | Self::Room { reference, .. } => reference,
        }
    }
}

impl Reference {
    pub fn check(self) -> wire::Result<()> {
        let valid_scope = match self.scope {
            Scope::Direct { dialog, epoch } => dialog != [0; 32] && epoch != [0; 32],
            Scope::Room { head } => head.id != [0; 32],
        };
        if !valid_scope
            || self.event == [0; 32]
            || matches!(self.version, Version::Edit(edit) if edit == [0; 32] || edit == self.event)
        {
            return Err(wire::Error::Invalid("reply reference"));
        }
        Ok(())
    }

    fn value(self) -> Value {
        let scope = match self.scope {
            Scope::Direct { dialog, epoch } => a([u(0), b(dialog), b(epoch)]),
            Scope::Room { head } => a([u(1), b(head.id), u(head.epoch)]),
        };
        let version = match self.version {
            Version::OriginalText => a([u(0)]),
            Version::Edit(event) => a([u(1), b(event)]),
            Version::FileCard => a([u(2)]),
        };
        a([scope, b(self.event), version])
    }

    fn parse(value: &Value) -> wire::Result<Self> {
        encode(value, MAX_REFERENCE)?;
        let fields = value.fields(3)?;
        let scope = fields[0].fields(3)?;
        let scope = match scope[0].uint()? {
            0 => Scope::Direct {
                dialog: scope[1].fixed()?,
                epoch: scope[2].fixed()?,
            },
            1 => Scope::Room {
                head: Head {
                    id: scope[1].fixed()?,
                    epoch: scope[2].uint()?,
                },
            },
            _ => return Err(wire::Error::Invalid("reply scope")),
        };
        let version = match fields[2].list()? {
            [kind] if kind.uint()? == 0 => Version::OriginalText,
            [kind, event] if kind.uint()? == 1 => Version::Edit(event.fixed()?),
            [kind] if kind.uint()? == 2 => Version::FileCard,
            _ => return Err(wire::Error::Invalid("reply version")),
        };
        let reference = Self {
            scope,
            event: fields[1].fixed()?,
            version,
        };
        reference.check()?;
        Ok(reference)
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    pub target: Reference,
    pub body: String,
}

impl std::fmt::Debug for Text {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("ReplyText")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl Text {
    pub fn value(&self) -> wire::Result<Value> {
        self.target.check()?;
        if self.body.trim().is_empty() || self.body.len() > MAX_TEXT {
            return Err(wire::Error::Invalid("reply text"));
        }
        let value = a([u(1), self.target.value(), b(self.body.as_bytes())]);
        encode(&value, MAX_BODY)?;
        Ok(value)
    }

    pub fn parse(value: &Value) -> wire::Result<Self> {
        encode(value, MAX_BODY)?;
        let fields = value.fields(3)?;
        let body = fields[2].text()?;
        if fields[0].uint()? != 1 || body.trim().is_empty() || body.len() > MAX_TEXT {
            return Err(wire::Error::Invalid("reply text"));
        }
        Ok(Self {
            target: Reference::parse(&fields[1])?,
            body: body.to_owned(),
        })
    }

    pub fn encode(&self) -> wire::Result<Vec<u8>> {
        Ok(encode(&self.value()?, MAX_BODY)?)
    }

    pub fn decode(bytes: &[u8]) -> wire::Result<Self> {
        Self::parse(&decode(bytes, MAX_BODY)?)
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
    pub parents: Limited<Id, { group::MEMBERS }>,
    pub text: Text,
}

pub fn event_id(event: &Signed<Event>) -> group::Result<Id> {
    Ok(group::digest(
        b"reply-event-id/v1",
        &group::encode(event, group::MAX_APPLICATION)?,
    ))
}
