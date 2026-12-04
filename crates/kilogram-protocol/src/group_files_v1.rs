//! Attachment bindings for the versioned group application lane.

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    attachments_v1::{self as file, BlobBinding, BlobDescriptor, BlobScope},
    groups_v1::{self as group, Head, Id, Limited, Peer, RequestId, Roster, Signed},
    ordered_dialog_v1::{Value, a, b, u},
};

pub const ALPN: &[u8] = b"kilogram/m1/ordered-dialog/cbor/2/files/1/groups/2";
const EVENT_SIGNATURE: &[u8] = b"group-file-event-v1";
const EVENT_ID: &[u8] = b"group-file-event-id-v1";
const AUTHOR_LEAF: &[u8] = b"group-file-leaf-v1";
const AUDIENCE: &[u8] = b"group-file-audience-v1";
const MAX_EVENT_HEADER: usize = 1024;
const CHANNEL_EVENT_SIGNATURE: &[u8] = b"channels/1/file-publication";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LeafIdentity {
    pub member: Id,
    pub peer: Peer,
    pub incarnation: Id,
}

impl LeafIdentity {
    pub fn from_leaf(leaf: &Signed<group::Leaf>) -> group::Result<Self> {
        Ok(Self {
            member: leaf.data.id,
            peer: leaf.data.peer,
            incarnation: group::digest(AUTHOR_LEAF, &group::encode(leaf, MAX_EVENT_HEADER)?),
        })
    }

    fn value(self) -> Value {
        a([
            b(self.member),
            b(self.peer.account),
            b(self.peer.device),
            b(self.peer.certificate),
            b(self.incarnation),
        ])
    }

    fn parse(value: &Value) -> file::Result<Self> {
        let fields = value.fields(5)?;
        Ok(Self {
            member: fields[0].fixed()?,
            peer: Peer {
                account: fields[1].fixed()?,
                device: fields[2].fixed()?,
                certificate: fields[3].fixed()?,
            },
            incarnation: fields[4].fixed()?,
        })
    }
}

pub type Audience = Limited<LeafIdentity, { group::MEMBERS - 1 }>;

pub fn original_audience(own: &Signed<group::Leaf>, roster: &Roster) -> group::Result<Audience> {
    if !roster.contains(own) || roster.len() < 2 {
        return Err(group::Error::Binding);
    }
    let mut recipients = roster
        .iter()
        .filter(|leaf| *leaf != own)
        .map(LeafIdentity::from_leaf)
        .collect::<group::Result<Vec<_>>>()?;
    recipients.sort_unstable_by_key(|leaf| leaf.member);
    if recipients
        .windows(2)
        .any(|pair| pair[0].member == pair[1].member)
        || recipients.iter().any(|leaf| leaf.member == own.data.id)
    {
        return Err(group::Error::Binding);
    }
    Limited::new(recipients)
}

pub fn audience_digest(audience: &Audience) -> group::Result<Id> {
    if audience.is_empty()
        || audience
            .windows(2)
            .any(|pair| pair[0].member >= pair[1].member)
    {
        return Err(group::Error::Binding);
    }
    Ok(group::digest(
        AUDIENCE,
        &group::encode(audience, MAX_EVENT_HEADER)?,
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GroupFileScope {
    pub group: Id,
    pub origin: Head,
    pub author: LeafIdentity,
    pub audience: Id,
}

impl GroupFileScope {
    pub fn from_roster(
        head: Head,
        author: &Signed<group::Leaf>,
        roster: &Roster,
    ) -> group::Result<(Self, Audience)> {
        let recipients = original_audience(author, roster)?;
        Ok((
            Self {
                group: author.data.group,
                origin: head,
                author: LeafIdentity::from_leaf(author)?,
                audience: audience_digest(&recipients)?,
            },
            recipients,
        ))
    }

    /// Reuse the group file ledgers and worker with a reserved scope
    /// discriminator. A semantic membership revision is independent of MLS
    /// rollover. FileEvent carries the actual origin epoch separately.
    pub fn from_channel(
        membership: Id,
        publisher: &Signed<group::Leaf>,
        roster: &Roster,
    ) -> group::Result<(Self, Audience)> {
        if membership == [0; 32] {
            return Err(group::Error::Binding);
        }
        Self::from_roster(Head { epoch: u64::MAX, id: membership }, publisher, roster)
    }

    pub fn is_channel(self) -> bool {
        self.origin.epoch == u64::MAX
    }
}

impl file::scope::Sealed for GroupFileScope {}

impl BlobScope for GroupFileScope {
    const DESCRIPTOR_DOMAIN: &'static [u8] = b"kg:group:file-descriptor/v1\0";
    const CHUNK_DOMAIN: &'static [u8] = b"kg:group:file-chunk/v1\0";
    const MANIFEST_DOMAIN: &'static [u8] = b"kg:group:file-manifest/v1\0";

    fn descriptor_domain(self) -> &'static [u8] {
        if self.is_channel() { b"kg:channel:file-descriptor/v1\0" } else { Self::DESCRIPTOR_DOMAIN }
    }

    fn chunk_domain(self) -> &'static [u8] {
        if self.is_channel() { b"kg:channel:file-chunk/v1\0" } else { Self::CHUNK_DOMAIN }
    }

    fn manifest_domain(self) -> &'static [u8] {
        if self.is_channel() { b"kg:channel:file-manifest/v1\0" } else { Self::MANIFEST_DOMAIN }
    }

    fn value(self) -> Value {
        a([
            b(self.group),
            u(self.origin.epoch),
            b(self.origin.id),
            self.author.value(),
            b(self.audience),
        ])
    }

    fn parse(value: &Value) -> file::Result<Self> {
        let fields = value.fields(5)?;
        Ok(Self {
            group: fields[0].fixed()?,
            origin: Head {
                epoch: fields[1].uint()?,
                id: fields[2].fixed()?,
            },
            author: LeafIdentity::parse(&fields[3])?,
            audience: fields[4].fixed()?,
        })
    }
}

pub type GroupFileBinding = BlobBinding<GroupFileScope>;
pub type GroupFileDescriptor = BlobDescriptor<GroupFileScope>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PartRequest {
    pub binding: Id,
    pub round: Id,
    pub scope: GroupFileScope,
    pub current: Head,
    pub receiver: LeafIdentity,
    pub event: Id,
    pub attachment: Id,
    pub descriptor: Id,
    pub original: RequestId,
    /// None selects the manifest.
    pub part: Option<u16>,
}

impl PartRequest {
    pub fn payload_limit(self) -> file::Result<usize> {
        if self.round == [0; 32] {
            return Err(file::Error::Invalid("group file round"));
        }
        match self.part {
            Some(index) if usize::from(index) < file::MAX_CHUNKS => {
                Ok(file::CHUNK_SIZE + file::SEALED_OVERHEAD)
            }
            None => Ok(file::MAX_MANIFEST),
            Some(_) => Err(file::Error::Invalid("group file chunk")),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Verified {
    pub request: PartRequest,
    pub size: u64,
    pub plaintext: Id,
}

impl Verified {
    const DOMAIN: &[u8] = b"group-file-verified-v1";

    pub fn sign(self, identity: &kilogram_identity::DeviceIdentity) -> group::Result<Signed<Self>> {
        Signed::new(identity, Self::DOMAIN, self, file::MAX_FRAME_HEADER)
    }

    pub fn verify(signed: &Signed<Self>) -> group::Result<()> {
        signed.verify(
            signed.data.request.receiver.peer.device,
            Self::DOMAIN,
            file::MAX_FRAME_HEADER,
        )
    }
}

// The signed header contains a commitment to the descriptor. It can be projected
// without serializing the device's copy of the object key.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileEvent {
    pub scope: GroupFileScope,
    pub request: RequestId,
    pub sequence: u32,
    pub previous: Option<Id>,
    pub parents: Limited<Id, { group::MEMBERS }>,
    pub descriptor: Id,
}

impl FileEvent {
    pub fn sign(self, identity: &kilogram_identity::DeviceIdentity) -> group::Result<Signed<Self>> {
        Signed::new(identity, EVENT_SIGNATURE, self, MAX_EVENT_HEADER)
    }

    pub fn verify(
        signed: &Signed<Self>,
        scope: GroupFileScope,
        descriptor: &GroupFileDescriptor,
    ) -> group::Result<()> {
        if scope.is_channel() || signed.data.scope != scope
            || descriptor.scope != scope
            || descriptor.digest().map_err(|_| group::Error::Encoding)? != signed.data.descriptor
        {
            return Err(group::Error::Binding);
        }
        signed.verify(scope.author.peer.device, EVENT_SIGNATURE, MAX_EVENT_HEADER)
    }

    pub fn sign_channel(self, identity: &kilogram_identity::DeviceIdentity) -> group::Result<Signed<Self>> {
        if self.scope.is_channel() {
            return Err(group::Error::Binding);
        }
        Signed::new(identity, CHANNEL_EVENT_SIGNATURE, self, MAX_EVENT_HEADER)
    }

    pub fn verify_channel(
        signed: &Signed<Self>,
        origin: Head,
        descriptor_scope: GroupFileScope,
        descriptor: &GroupFileDescriptor,
    ) -> group::Result<()> {
        if !descriptor_scope.is_channel() || origin.epoch == u64::MAX
            || descriptor.scope != descriptor_scope
            || signed.data.scope != (GroupFileScope { origin, ..descriptor_scope })
            || descriptor.digest().map_err(|_| group::Error::Encoding)? != signed.data.descriptor
        {
            return Err(group::Error::Binding);
        }
        signed.verify(descriptor_scope.author.peer.device, CHANNEL_EVENT_SIGNATURE, MAX_EVENT_HEADER)
    }

    pub fn verify_channel_author(signed: &Signed<Self>, publisher: Peer) -> group::Result<()> {
        if signed.data.scope.author.peer != publisher || signed.data.scope.is_channel() {
            return Err(group::Error::Binding);
        }
        signed.verify(publisher.device, CHANNEL_EVENT_SIGNATURE, MAX_EVENT_HEADER)
    }
}

pub fn event_id(event: &Signed<FileEvent>) -> group::Result<Id> {
    Ok(group::digest(
        EVENT_ID,
        &group::encode(event, MAX_EVENT_HEADER)?,
    ))
}

pub fn encode_application(
    event: &Signed<FileEvent>,
    descriptor: &GroupFileDescriptor,
) -> group::Result<Zeroizing<Vec<u8>>> {
    let header = group::encode(event, MAX_EVENT_HEADER)?;
    let descriptor = descriptor.encode().map_err(|_| group::Error::Encoding)?;
    let mut out = Zeroizing::new(Vec::with_capacity(2 + header.len() + descriptor.len()));
    out.extend_from_slice(&(header.len() as u16).to_be_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&descriptor);
    Ok(out)
}

pub fn decode_application(raw: &[u8]) -> group::Result<(Signed<FileEvent>, GroupFileDescriptor)> {
    let (length, rest) = raw.split_first_chunk::<2>().ok_or(group::Error::Encoding)?;
    let (header, descriptor) = rest
        .split_at_checked(u16::from_be_bytes(*length) as usize)
        .ok_or(group::Error::Encoding)?;
    Ok((
        group::decode(header, MAX_EVENT_HEADER)?,
        GroupFileDescriptor::decode(descriptor).map_err(|_| group::Error::Encoding)?,
    ))
}
