//! Canonical attachment metadata and commitments for Ordered Dialog v2.
//! Authority and admission are checked by the account runtime.

use kilogram_identity::{DeviceId, DeviceIdentity, IdentityError};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::ordered_dialog_v1::{self as wire, Id, Value, a, b, decode, encode, hash, u};
use crate::{group_files_v1 as group_file, groups_v1 as group};

pub const ALPN: &[u8] = b"kilogram/m1/ordered-dialog/cbor/2/files/1";
pub const FILE_KIND: u8 = 4;
pub const CHUNK_SIZE: usize = 256 * 1024;
pub const MAX_CHUNKS: usize = 512;
pub const MAX_SIZE: u64 = (CHUNK_SIZE * MAX_CHUNKS) as u64;
pub const MAX_MANIFEST: usize = 32 * 1024;
pub const MAX_DESCRIPTOR: usize = 2 * 1024;
pub const MAX_FRAME: usize = 272 * 1024;
pub const MAX_FRAME_HEADER: usize = 4 * 1024;
pub const SEALED_OVERHEAD: usize = 1 + 24 + 16;
const VERSION: u64 = 1;
const MEDIA_TYPE: &[u8] = b"application/octet-stream";
const DESCRIPTOR_DIGEST: &[u8] = b"kg:od2:file-descriptor/v1\0";
const CHUNK_AAD: &[u8] = b"kg:od2:file-chunk/v1\0";
const MANIFEST_AAD: &[u8] = b"kg:od2:file-manifest/v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Part {
    Manifest,
    Chunk(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartRequest {
    pub binding: Id,
    pub context: Id,
    pub event: Id,
    pub attachment: Id,
    pub descriptor: Id,
    pub original: [u8; 16],
    pub part: Part,
}

impl PartRequest {
    fn value(self) -> Value {
        a([
            b(self.binding),
            b(self.context),
            b(self.event),
            b(self.attachment),
            b(self.descriptor),
            b(self.original),
            wire::opt(match self.part {
                Part::Manifest => None,
                Part::Chunk(index) => Some(u(index as u64)),
            }),
        ])
    }

    fn parse(value: &Value) -> Result<Self> {
        let fields = value.fields(7)?;
        let part = match fields[6].option()? {
            None => Part::Manifest,
            Some(index) if index.uint()? < MAX_CHUNKS as u64 => Part::Chunk(index.uint()? as usize),
            Some(_) => return Err(Error::Invalid("chunk index")),
        };
        Ok(Self {
            binding: fields[0].fixed()?,
            context: fields[1].fixed()?,
            event: fields[2].fixed()?,
            attachment: fields[3].fixed()?,
            descriptor: fields[4].fixed()?,
            original: fields[5].fixed()?,
            part,
        })
    }

    pub fn payload_limit(self) -> usize {
        match self.part {
            Part::Manifest => MAX_MANIFEST,
            Part::Chunk(_) => CHUNK_SIZE + SEALED_OVERHEAD,
        }
    }
}

pub enum FileFrameHeader {
    Feature(Vec<u8>),
    Pull(PartRequest),
    Part { request: PartRequest, length: usize },
    Unavailable(PartRequest),
    Verified(PeerVerifiedAck1),
    AckStored(PartRequest),
    GroupFeature(Vec<u8>),
    GroupPull(group_file::PartRequest),
    GroupPart { request: group_file::PartRequest, length: usize },
    GroupUnavailable(group_file::PartRequest),
    GroupVerified(group::Signed<group_file::Verified>),
    GroupAckStored(group_file::PartRequest),
    ChannelFeature(Vec<u8>),
    RevisionFeature(Vec<u8>),
    ReplyFeature(Vec<u8>),
    ReactionFeature(Vec<u8>),
    /// Fixed secondary-lane order: revision, reply, reaction, direct files.
    DirectFeatures([Vec<u8>; 4]),
    DirectFeaturesUnavailable,
}

const VERIFIED_SIGN: &[u8] = b"kg:od2:file-verified/v1\0";

/// A recipient's signed observation after its durable full-content check.
pub struct PeerVerifiedAck1 {
    pub request: PartRequest,
    pub digest: Id,
    pub size: u64,
    signature: [u8; 64],
}

impl PeerVerifiedAck1 {
    pub fn sign(
        request: PartRequest,
        digest: Id,
        size: u64,
        recipient: &DeviceIdentity,
    ) -> Result<Self> {
        let mut ack = Self {
            request,
            digest,
            size,
            signature: [0; 64],
        };
        ack.signature = recipient.sign(&ack.signing_bytes()?);
        Ok(ack)
    }

    pub fn verify(&self, recipient: DeviceId) -> Result<()> {
        recipient.verify(&self.signing_bytes()?, &self.signature)?;
        Ok(())
    }

    fn signing_bytes(&self) -> Result<Vec<u8>> {
        if self.size > MAX_SIZE || self.request.part != Part::Manifest {
            return Err(Error::Invalid("verified acknowledgement scope"));
        }
        Ok(wire::signing_bytes(
            VERIFIED_SIGN,
            &a([self.request.value(), b(self.digest), u(self.size)]),
            MAX_FRAME_HEADER,
        )?)
    }

    fn value(&self) -> Value {
        a([
            self.request.value(),
            b(self.digest),
            u(self.size),
            b(self.signature),
        ])
    }

    fn parse(value: &Value) -> Result<Self> {
        let fields = value.fields(4)?;
        let ack = Self {
            request: PartRequest::parse(&fields[0])?,
            digest: fields[1].fixed()?,
            size: fields[2].uint()?,
            signature: fields[3].fixed()?,
        };
        ack.signing_bytes()?;
        Ok(ack)
    }
}

impl FileFrameHeader {
    fn value(&self) -> Result<Value> {
        let (tag, body) = match self {
            Self::Feature(raw) if raw.len() <= PROOF_CAP => (0, b(raw)),
            Self::Feature(_) => return Err(Error::Invalid("feature frame length")),
            Self::Pull(request) => (1, request.value()),
            Self::Part { request, length }
                if (SEALED_OVERHEAD..=request.payload_limit()).contains(length) =>
            {
                (2, a([request.value(), u(*length as u64)]))
            }
            Self::Part { .. } => return Err(Error::Invalid("part frame length")),
            Self::Unavailable(request) => (3, request.value()),
            Self::Verified(ack) => (4, ack.value()),
            Self::AckStored(request) => (5, request.value()),
            Self::GroupFeature(raw) if raw.len() <= PROOF_CAP => (6, b(raw)),
            Self::GroupFeature(_) => return Err(Error::Invalid("group feature frame length")),
            Self::GroupPull(request) => (7, group_request(*request)?),
            Self::GroupPart { request, length } => {
                if !(SEALED_OVERHEAD..=request.payload_limit()?).contains(length) {
                    return Err(Error::Invalid("group part frame length"));
                }
                (8, a([group_request(*request)?, u(*length as u64)]))
            }
            Self::GroupUnavailable(request) => (9, group_request(*request)?),
            Self::GroupVerified(ack) => {
                if ack.data.request.part.is_some() || ack.data.size > MAX_SIZE {
                    return Err(Error::Invalid("group verification scope"));
                }
                ack.data.request.payload_limit()?;
                (10, b(group::encode(ack, MAX_FRAME_HEADER).map_err(|_| Error::Invalid("group file verification"))?))
            }
            Self::GroupAckStored(request) => (11, group_request(*request)?),
            Self::ChannelFeature(raw) if raw.len() <= PROOF_CAP => (12, b(raw)),
            Self::ChannelFeature(_) => return Err(Error::Invalid("channel feature frame length")),
            Self::RevisionFeature(raw) if raw.len() <= PROOF_CAP => (13, b(raw)),
            Self::RevisionFeature(_) => return Err(Error::Invalid("revision feature frame length")),
            Self::ReplyFeature(raw) if raw.len() <= PROOF_CAP => (14, b(raw)),
            Self::ReactionFeature(raw) if raw.len() <= PROOF_CAP => (15, b(raw)),
            Self::ReactionFeature(_) => return Err(Error::Invalid("reaction feature frame length")),
            Self::ReplyFeature(_) => return Err(Error::Invalid("reply feature frame length")),
            Self::DirectFeatures(proofs) => {
                if proofs.iter().any(|raw| raw.is_empty() || raw.len() > PROOF_CAP) {
                    return Err(Error::Invalid("direct feature set length"));
                }
                (16, a(proofs.iter().map(b)))
            }
            Self::DirectFeaturesUnavailable => (17, u(0)),
        };
        Ok(a([u(VERSION), u(tag), body]))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(encode(&self.value()?, MAX_FRAME_HEADER)?)
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        let value = decode(raw, MAX_FRAME_HEADER)?;
        let fields = value.fields(3)?;
        if fields[0].uint()? != VERSION {
            return Err(Error::Invalid("file frame version"));
        }
        let frame = match fields[1].uint()? {
            0 => Self::Feature(fields[2].bytes()?.to_vec()),
            1 => Self::Pull(PartRequest::parse(&fields[2])?),
            2 => {
                let part = fields[2].fields(2)?;
                Self::Part {
                    request: PartRequest::parse(&part[0])?,
                    length: usize::try_from(part[1].uint()?)
                        .map_err(|_| Error::Invalid("part frame length"))?,
                }
            }
            3 => Self::Unavailable(PartRequest::parse(&fields[2])?),
            4 => Self::Verified(PeerVerifiedAck1::parse(&fields[2])?),
            5 => Self::AckStored(PartRequest::parse(&fields[2])?),
            6 => Self::GroupFeature(fields[2].bytes()?.to_vec()),
            7 => Self::GroupPull(parse_group_request(&fields[2])?),
            8 => {
                let part = fields[2].fields(2)?;
                Self::GroupPart {
                    request: parse_group_request(&part[0])?,
                    length: usize::try_from(part[1].uint()?).map_err(|_| Error::Invalid("group part frame length"))?,
                }
            }
            9 => Self::GroupUnavailable(parse_group_request(&fields[2])?),
            10 => Self::GroupVerified(group::decode(fields[2].bytes()?, MAX_FRAME_HEADER)
                .map_err(|_| Error::Invalid("group file verification"))?),
            11 => Self::GroupAckStored(parse_group_request(&fields[2])?),
            12 => Self::ChannelFeature(fields[2].bytes()?.to_vec()),
            13 => Self::RevisionFeature(fields[2].bytes()?.to_vec()),
            14 => Self::ReplyFeature(fields[2].bytes()?.to_vec()),
            15 => Self::ReactionFeature(fields[2].bytes()?.to_vec()),
            16 => {
                let set = fields[2].fields(4)?;
                Self::DirectFeatures([
                    set[0].bytes()?.to_vec(), set[1].bytes()?.to_vec(),
                    set[2].bytes()?.to_vec(), set[3].bytes()?.to_vec(),
                ])
            }
            17 if fields[2].uint()? == 0 => Self::DirectFeaturesUnavailable,
            _ => return Err(Error::Invalid("file frame kind")),
        };
        frame.value()?;
        Ok(frame)
    }

    pub fn payload_len(&self) -> usize {
        match self {
            Self::Part { length, .. } | Self::GroupPart { length, .. } => *length,
            _ => 0,
        }
    }
}

fn group_request(request: group_file::PartRequest) -> Result<Value> {
    request.payload_limit()?;
    Ok(b(group::encode(&request, MAX_FRAME_HEADER).map_err(|_| Error::Invalid("group file request"))?))
}

fn parse_group_request(value: &Value) -> Result<group_file::PartRequest> {
    let request: group_file::PartRequest = group::decode(value.bytes()?, MAX_FRAME_HEADER)
        .map_err(|_| Error::Invalid("group file request"))?;
    request.payload_limit()?;
    Ok(request)
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("Attachment {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Wire(#[from] wire::Error),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

const PROOF_CAP: usize = 1024;
const PROOF_SIGN: &[u8] = b"kg:od2:file-support/v1\0";
const PROOF_ID: &[u8] = b"kg:od2:file-support-id/v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FeatureClaims {
    pub context: Id,
    pub dialog: Id,
    pub epoch: Id,
    pub mode: Id,
    pub consent: Id,
    pub certificates: [Id; 2],
    pub not_before: u64,
    pub expires: u64,
    pub negotiation_binding: Id,
}

impl FeatureClaims {
    fn value(self, kind: FeatureKind) -> Value {
        a([
            u(VERSION),
            b(self.context),
            b(self.dialog),
            b(self.epoch),
            b(self.mode),
            b(self.consent),
            a(self.certificates.map(b)),
            a(kind.limits().map(u)),
            u(self.not_before),
            u(self.expires),
            b(self.negotiation_binding),
        ])
    }

    fn parse(value: &Value, kind: FeatureKind) -> Result<Self> {
        let fields = value.fields(11)?;
        let certs = fields[6].fields(2)?;
        let limits = fields[7].fields(3)?;
        let claims = Self {
            context: fields[1].fixed()?,
            dialog: fields[2].fixed()?,
            epoch: fields[3].fixed()?,
            mode: fields[4].fixed()?,
            consent: fields[5].fixed()?,
            certificates: [certs[0].fixed()?, certs[1].fixed()?],
            not_before: fields[8].uint()?,
            expires: fields[9].uint()?,
            negotiation_binding: fields[10].fixed()?,
        };
        if fields[0].uint()? != VERSION
            || limits != kind.limits().map(u)
            || claims.not_before >= claims.expires
            || claims.certificates[0] == claims.certificates[1]
        {
            return Err(Error::Invalid("feature claims"));
        }
        Ok(claims)
    }

    pub fn valid_at(self, now: u64) -> bool {
        self.not_before <= now && now < self.expires
    }
}

#[derive(Clone)]
pub struct FileFeatureProof1 {
    claims: FeatureClaims,
    signatures: [Option<[u8; 64]>; 2],
    kind: FeatureKind,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum FeatureKind {
    Direct,
    Group,
    Channel,
    Revision,
    Reply,
    Reaction,
}

/// Only locally signed offers can be used to bind a response. Wire data
/// cannot be decoded into this type, and callers cannot edit its proofs.
pub struct DirectFeatureOffer {
    device: DeviceId,
    local: usize,
    proofs: [FileFeatureProof1; 4],
}

impl DirectFeatureOffer {
    const KINDS: [FeatureKind; 4] = [
        FeatureKind::Revision, FeatureKind::Reply, FeatureKind::Reaction, FeatureKind::Direct,
    ];

    pub fn sign(
        controls: FeatureClaims, files: FeatureClaims, local: usize, device: &DeviceIdentity,
    ) -> Result<Self> {
        let mut proofs = Self::KINDS.map(|kind| FileFeatureProof1::offer_kind(
            if kind == FeatureKind::Direct { files } else { controls }, kind,
        ));
        for proof in &mut proofs {
            proof.sign(local, device)?;
        }
        Ok(Self { device: device.device_id(), local, proofs })
    }

    pub fn encode(&self) -> Result<[Vec<u8>; 4]> {
        Self::encode_set(&self.proofs)
    }

    fn encode_set(proofs: &[FileFeatureProof1; 4]) -> Result<[Vec<u8>; 4]> {
        let [a, b, c, d] = proofs;
        Ok([a.encode()?, b.encode()?, c.encode()?, d.encode()?])
    }

    /// Check every remote signature and every current claim before signing
    /// any part of an offer. On a response our slot must be exactly the one
    /// we generated, under the same current device. Never repair wire bytes.
    pub fn finish(
        raw: &[Vec<u8>; 4], sent: Option<&Self>, controls: FeatureClaims, files: FeatureClaims,
        local: usize, device: &DeviceIdentity, signers: [DeviceId; 2],
    ) -> Result<([Vec<u8>; 4], Id)> {
        let peer = 1usize.checked_sub(local).ok_or(Error::Invalid("feature role"))?;
        if signers[local] != device.device_id() || signers[local] == signers[peer]
            || sent.is_some_and(|s| s.local != local || s.device != signers[local])
        {
            return Err(Error::Invalid("direct feature devices"));
        }
        let decode = |index: usize| -> Result<_> {
            let kind = Self::KINDS[index];
            let proof = FileFeatureProof1::decode_kind(&raw[index], kind)?;
            let expected = if kind == FeatureKind::Direct { files } else { controls };
            if proof.claims != expected {
                return Err(Error::Invalid("direct feature claims"));
            }
            if let Some(sent) = sent {
                proof.check_response_to(&sent.proofs[index])?;
            } else if proof.signatures[local].is_some() {
                return Err(Error::Invalid("unexpected local feature signature"));
            }
            proof.verify_signer(peer, signers[peer])?;
            Ok(proof)
        };
        let mut proofs = [decode(0)?, decode(1)?, decode(2)?, decode(3)?];
        if sent.is_none() {
            for proof in &mut proofs {
                proof.sign(local, device)?;
            }
        }
        Ok((Self::encode_set(&proofs)?, proofs[3].proof_id()?))
    }
}

impl FeatureKind {
    fn limits(self) -> [u64; 3] {
        if self == Self::Reaction {
            use crate::reactions_v1::*;
            [MAX_BODY as u64, MAX_CIPHERTEXT as u64, MAX_PACKET as u64]
        } else if self == Self::Reply {
            use crate::replies_v1;
            [replies_v1::MAX_TEXT as u64, replies_v1::MAX_BODY as u64, replies_v1::MAX_REFERENCE as u64]
        } else {
            [MAX_SIZE, CHUNK_SIZE as u64, MAX_MANIFEST as u64]
        }
    }
}

impl FileFeatureProof1 {
    pub fn offer(claims: FeatureClaims) -> Self {
        Self::offer_for(claims, false)
    }

    pub fn offer_for(claims: FeatureClaims, group: bool) -> Self {
        Self::offer_kind(claims, if group { FeatureKind::Group } else { FeatureKind::Direct })
    }

    pub fn offer_kind(claims: FeatureClaims, kind: FeatureKind) -> Self {
        Self {
            claims,
            signatures: [None, None],
            kind,
        }
    }

    pub fn claims(&self) -> FeatureClaims {
        self.claims
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(encode(
            &a([
                self.claims.value(self.kind),
                a(self
                    .signatures
                    .iter()
                    .map(|signature| wire::opt(signature.map(b)))),
            ]),
            PROOF_CAP,
        )?)
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        Self::decode_for(raw, false)
    }

    pub fn decode_for(raw: &[u8], group: bool) -> Result<Self> {
        Self::decode_kind(raw, if group { FeatureKind::Group } else { FeatureKind::Direct })
    }

    pub fn decode_kind(raw: &[u8], kind: FeatureKind) -> Result<Self> {
        let value = decode(raw, PROOF_CAP)?;
        let fields = value.fields(2)?;
        let signatures = fields[1].fields(2)?;
        let signature = |role: usize| signatures[role].option()?.map(Value::fixed).transpose();
        Ok(Self {
            claims: FeatureClaims::parse(&fields[0], kind)?,
            signatures: [signature(0)?, signature(1)?],
            kind,
        })
    }

    fn signature_input(&self, role: usize) -> Result<Vec<u8>> {
        if role >= 2 {
            return Err(Error::Invalid("feature signer role"));
        }
        Ok(wire::signing_bytes(
            match self.kind {
                FeatureKind::Direct => PROOF_SIGN,
                FeatureKind::Group => b"kg:group:file-support/v1\0",
                FeatureKind::Channel => b"kg:channel:support/v1\0",
                FeatureKind::Revision => b"kg:revision:support/v1\0",
                FeatureKind::Reply => b"kg:od2:reply-support/v1\0",
                FeatureKind::Reaction => b"kg:od2:reaction-support/v1\0",
            },
            &a([u(role as u64), self.claims.value(self.kind)]),
            PROOF_CAP,
        )?)
    }

    pub fn sign(&mut self, role: usize, signer: &DeviceIdentity) -> Result<()> {
        let message = self.signature_input(role)?;
        self.signatures[role] = Some(signer.sign(&message));
        Ok(())
    }

    pub fn verify_signer(&self, role: usize, signer: DeviceId) -> Result<()> {
        let message = self.signature_input(role)?;
        let signature = self.signatures[role]
            .as_ref()
            .ok_or(Error::Invalid("missing feature signature"))?;
        signer.verify(&message, signature)?;
        Ok(())
    }

    pub fn verify(&self, signers: [DeviceId; 2]) -> Result<Id> {
        for (role, signer) in signers.into_iter().enumerate() {
            self.verify_signer(role, signer)?;
        }
        self.proof_id()
    }

    /// Require a full response to this exact one-sided offer. This only
    /// checks correspondence. Both signatures must still be verified.
    pub fn check_response_to(&self, offer: &Self) -> Result<()> {
        let local = match offer.signatures {
            [Some(_), None] => 0,
            [None, Some(_)] => 1,
            _ => return Err(Error::Invalid("feature offer shape")),
        };
        if self.kind != offer.kind || self.claims != offer.claims
            || self.signatures[local] != offer.signatures[local]
            || self.signatures[1 - local].is_none()
        {
            return Err(Error::Invalid("feature response correspondence"));
        }
        Ok(())
    }

    /// Check the peer before countersigning. A full response already
    /// includes our signature. Verify it as received, never repair it.
    /// The current local device must match in either case.
    pub fn countersign(
        &mut self,
        local: usize,
        device: &DeviceIdentity,
        signers: [DeviceId; 2],
    ) -> Result<Id> {
        let remote = 1usize.checked_sub(local).ok_or(Error::Invalid("feature signer role"))?;
        if device.device_id() != signers[local] {
            return Err(Error::Invalid("feature signing device"));
        }
        self.verify_signer(remote, signers[remote])?;
        if self.signatures[local].is_none() {
            self.sign(local, device)?;
        }
        self.verify_signer(local, signers[local])?;
        self.proof_id()
    }

    fn proof_id(&self) -> Result<Id> {
        let label: &[u8] = match self.kind {
            FeatureKind::Direct => PROOF_ID,
            FeatureKind::Group => b"kg:group:file-support-id/v1\0",
            FeatureKind::Channel => b"kg:channel:support-id/v1\0",
            FeatureKind::Revision => b"kg:revision:support-id/v1\0",
            FeatureKind::Reply => b"kg:od2:reply-support-id/v1\0",
            FeatureKind::Reaction => b"kg:od2:reaction-support-id/v1\0",
        };
        Ok(hash(label, &self.encode()?))
    }
}
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) mod scope {
    pub trait Sealed {}
}

/// The application scope selects the exact authenticated encoding for a blob.
pub trait BlobScope: scope::Sealed + Copy + Eq {
    const DESCRIPTOR_DOMAIN: &'static [u8];
    const CHUNK_DOMAIN: &'static [u8];
    const MANIFEST_DOMAIN: &'static [u8];

    fn descriptor_domain(self) -> &'static [u8] { Self::DESCRIPTOR_DOMAIN }
    fn chunk_domain(self) -> &'static [u8] { Self::CHUNK_DOMAIN }
    fn manifest_domain(self) -> &'static [u8] { Self::MANIFEST_DOMAIN }

    fn value(self) -> Value;
    fn parse(value: &Value) -> Result<Self>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileScope {
    pub context: Id,
    pub sender_account: Id,
    pub sender_device: Id,
    pub recipient_account: Id,
    pub recipient_device: Id,
}

impl scope::Sealed for FileScope {}

impl BlobScope for FileScope {
    const DESCRIPTOR_DOMAIN: &'static [u8] = DESCRIPTOR_DIGEST;
    const CHUNK_DOMAIN: &'static [u8] = CHUNK_AAD;
    const MANIFEST_DOMAIN: &'static [u8] = MANIFEST_AAD;

    fn value(self) -> Value {
        a([
            b(self.context),
            b(self.sender_account),
            b(self.sender_device),
            b(self.recipient_account),
            b(self.recipient_device),
        ])
    }

    fn parse(value: &Value) -> Result<Self> {
        let fields = value.fields(5)?;
        Ok(Self {
            context: fields[0].fixed()?,
            sender_account: fields[1].fixed()?,
            sender_device: fields[2].fixed()?,
            recipient_account: fields[3].fixed()?,
            recipient_device: fields[4].fixed()?,
        })
    }
}

/// Safe display metadata. The name is never used as a path without a chooser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileMetadata {
    name: String,
    size: u64,
}

impl FileMetadata {
    pub fn new(name: String, size: u64) -> Result<Self> {
        if size > MAX_SIZE {
            return Err(Error::Invalid("size"));
        }
        if name.is_empty()
            || name.len() > 240
            || name.chars().count() > 128
            || matches!(name.as_str(), "." | "..")
            || name.chars().any(|ch| {
                ch.is_control()
                    || matches!(ch, '/' | '\\' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return Err(Error::Invalid("display name"));
        }
        Ok(Self { name, size })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

/// Contains the attachment key and is restricted to authenticated storage and
/// the ratchet payload. Use `FileMetadata` for UI and terminal projections.
#[derive(Clone)]
pub struct BlobDescriptor<S> {
    pub attachment_id: Id,
    pub scope: S,
    pub metadata: FileMetadata,
    pub plaintext_digest: Id,
    pub manifest_digest: Id,
    key: Zeroizing<Id>,
}

pub type FileDescriptor1 = BlobDescriptor<FileScope>;

impl<S: BlobScope> BlobDescriptor<S> {
    pub fn new(
        attachment_id: Id,
        scope: S,
        metadata: FileMetadata,
        plaintext_digest: Id,
        manifest_digest: Id,
        key: Zeroizing<Id>,
    ) -> Self {
        Self {
            attachment_id,
            scope,
            metadata,
            plaintext_digest,
            manifest_digest,
            key,
        }
    }

    pub fn key(&self) -> &Id {
        &self.key
    }

    pub fn binding(&self) -> BlobBinding<S> {
        BlobBinding {
            attachment_id: self.attachment_id,
            scope: self.scope,
            size: self.metadata.size,
        }
    }

    fn value(&self) -> Zeroizing<Value> {
        Zeroizing::new(a([
            u(VERSION),
            b(self.attachment_id),
            self.scope.value(),
            u(self.metadata.size),
            u(CHUNK_SIZE as u64),
            u(self.binding().chunk_count() as u64),
            b(self.plaintext_digest),
            b(self.manifest_digest),
            b(self.key.as_slice()),
            b(self.metadata.name.as_bytes()),
            b(MEDIA_TYPE),
        ]))
    }

    fn parse_value(value: &Value) -> Result<Self> {
        let fields = value.fields(11)?;
        let metadata = FileMetadata::new(fields[9].text()?.to_owned(), fields[3].uint()?)?;
        let descriptor = Self::new(
            fields[1].fixed()?,
            S::parse(&fields[2])?,
            metadata,
            fields[6].fixed()?,
            fields[7].fixed()?,
            Zeroizing::new(fields[8].fixed()?),
        );
        if fields[0].uint()? != VERSION
            || fields[4].uint()? != CHUNK_SIZE as u64
            || fields[5].uint()? != descriptor.binding().chunk_count() as u64
            || fields[10].bytes()? != MEDIA_TYPE
        {
            return Err(Error::Invalid(
                "descriptor version, chunk layout, or media type",
            ));
        }
        Ok(descriptor)
    }

    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(encode(&self.value(), MAX_DESCRIPTOR)?))
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        Self::parse_value(&Zeroizing::new(decode(raw, MAX_DESCRIPTOR)?))
    }

    pub fn digest(&self) -> Result<Id> {
        Ok(hash(self.scope.descriptor_domain(), &self.encode()?))
    }
}

pub struct FileEvent1 {
    pub descriptor: FileDescriptor1,
    pub feature_proof: Id,
}

impl FileEvent1 {
    pub fn payload(&self) -> Zeroizing<Value> {
        let descriptor = self.descriptor.value();
        Zeroizing::new(a([
            u(VERSION),
            (*descriptor).clone(),
            b(self.feature_proof),
        ]))
    }

    pub fn parse_payload(value: &Value, scope_context: Id) -> Result<Self> {
        let fields = value.fields(3)?;
        if fields[0].uint()? != VERSION {
            return Err(Error::Invalid("file event version"));
        }
        let descriptor = FileDescriptor1::parse_value(&fields[1])?;
        if descriptor.scope.context != scope_context {
            return Err(Error::Invalid("file event context"));
        }
        Ok(Self {
            descriptor,
            feature_proof: fields[2].fixed()?,
        })
    }
}

/// Immutable binding shared by the draft worker and descriptor projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlobBinding<S> {
    pub attachment_id: Id,
    pub scope: S,
    size: u64,
}

pub type FileBinding = BlobBinding<FileScope>;

impl<S: BlobScope> BlobBinding<S> {
    pub fn new(attachment_id: Id, scope: S, size: u64) -> Result<Self> {
        if size > MAX_SIZE {
            return Err(Error::Invalid("size"));
        }
        Ok(Self {
            attachment_id,
            scope,
            size,
        })
    }

    pub fn size(self) -> u64 {
        self.size
    }

    pub fn chunk_count(self) -> usize {
        self.size.div_ceil(CHUNK_SIZE as u64) as usize
    }

    pub fn chunk_len(self, index: usize) -> Result<usize> {
        if index >= self.chunk_count() {
            return Err(Error::Invalid("chunk index"));
        }
        Ok((self.size - (index * CHUNK_SIZE) as u64).min(CHUNK_SIZE as u64) as usize)
    }

    fn value(self) -> [Value; 4] {
        [
            u(VERSION),
            b(self.attachment_id),
            self.scope.value(),
            u(self.size),
        ]
    }

    pub fn chunk_aad(self, index: usize) -> Result<Vec<u8>> {
        let len = self.chunk_len(index)?;
        let fields = self
            .value()
            .into_iter()
            .chain([u(index as u64), u(len as u64)]);
        Ok(wire::signing_bytes(
            self.scope.chunk_domain(),
            &a(fields),
            MAX_FRAME_HEADER,
        )?)
    }

    pub fn manifest_aad(self) -> Result<Vec<u8>> {
        let fields = self
            .value()
            .into_iter()
            .chain([u(self.chunk_count() as u64)]);
        Ok(wire::signing_bytes(
            self.scope.manifest_domain(),
            &a(fields),
            MAX_FRAME_HEADER,
        )?)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChunkCommitment {
    pub ciphertext_digest: Id,
    pub plaintext_len: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlobManifest<S> {
    binding: BlobBinding<S>,
    chunks: Vec<ChunkCommitment>,
}

pub type Manifest1 = BlobManifest<FileScope>;

impl<S: BlobScope> BlobManifest<S> {
    pub fn new(binding: BlobBinding<S>, chunks: Vec<ChunkCommitment>) -> Result<Self> {
        if chunks.len() != binding.chunk_count() {
            return Err(Error::Invalid("manifest chunk count"));
        }
        for (index, chunk) in chunks.iter().enumerate() {
            if chunk.plaintext_len != binding.chunk_len(index)? {
                return Err(Error::Invalid("manifest chunk length"));
            }
        }
        Ok(Self { binding, chunks })
    }

    pub fn chunks(&self) -> &[ChunkCommitment] {
        &self.chunks
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let entries = a(self
            .chunks
            .iter()
            .map(|chunk| a([b(chunk.ciphertext_digest), u(chunk.plaintext_len as u64)])));
        let fields = self
            .binding
            .value()
            .into_iter()
            .chain([u(self.chunks.len() as u64), entries]);
        Ok(encode(&a(fields), MAX_MANIFEST - SEALED_OVERHEAD)?)
    }

    pub fn decode(raw: &[u8], binding: BlobBinding<S>) -> Result<Self> {
        let value = decode(raw, MAX_MANIFEST - SEALED_OVERHEAD)?;
        let fields = value.fields(6)?;
        if fields[..4] != binding.value() || fields[4].uint()? != binding.chunk_count() as u64 {
            return Err(Error::Invalid("manifest binding"));
        }
        let entries = fields[5].fields(binding.chunk_count())?;
        let chunks = entries
            .iter()
            .map(|entry| {
                let fields = entry.fields(2)?;
                Ok(ChunkCommitment {
                    ciphertext_digest: fields[0].fixed()?,
                    plaintext_len: usize::try_from(fields[1].uint()?)
                        .map_err(|_| Error::Invalid("manifest length"))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Self::new(binding, chunks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> FileScope {
        FileScope {
            context: [1; 32],
            sender_account: [2; 32],
            sender_device: [3; 32],
            recipient_account: [4; 32],
            recipient_device: [5; 32],
        }
    }

    #[test]
    fn attachment_descriptor_and_manifest_bind_context_and_chunk_layout() -> Result<()> {
        let metadata = FileMetadata::new("проверка-資料.bin".into(), MAX_SIZE)?;
        let descriptor = FileDescriptor1::new(
            [6; 32],
            scope(),
            metadata,
            [7; 32],
            [8; 32],
            Zeroizing::new([9; 32]),
        );
        let encoded = descriptor.encode()?;
        let decoded = FileDescriptor1::decode(&encoded)?;
        assert_eq!(decoded.digest()?, descriptor.digest()?);
        let event = FileEvent1 {
            descriptor: decoded,
            feature_proof: [10; 32],
        };
        assert!(FileEvent1::parse_payload(&event.payload(), [2; 32]).is_err());
        assert!(FileMetadata::new("../bad.bin".into(), 1).is_err());
        assert!(FileMetadata::new("oversize.bin".into(), MAX_SIZE + 1).is_err());
        let binding = event.descriptor.binding();
        let commitments = vec![
            ChunkCommitment {
                ciphertext_digest: [11; 32],
                plaintext_len: CHUNK_SIZE
            };
            MAX_CHUNKS
        ];
        let manifest = Manifest1::new(binding, commitments)?;
        let raw = manifest.encode()?;
        assert_eq!(Manifest1::decode(&raw, binding)?, manifest);
        let wrong = FileBinding::new([12; 32], scope(), MAX_SIZE)?;
        assert!(Manifest1::decode(&raw, wrong).is_err());
        assert!(Manifest1::decode(&raw[..raw.len() - 1], binding).is_err());
        assert_ne!(binding.chunk_aad(0)?, binding.chunk_aad(1)?);
        assert_ne!(binding.chunk_aad(0)?, binding.manifest_aad()?);
        Ok(())
    }

    #[test]
    fn attachment_capability_requires_both_roles_and_authenticates_the_binding() -> Result<()> {
        let a = DeviceIdentity::from_secret_bytes([3; 32]);
        let b = DeviceIdentity::from_secret_bytes([4; 32]);
        let device_ids = [a.device_id(), b.device_id()];
        let claims = FeatureClaims {
            context: [1; 32],
            dialog: [2; 32],
            epoch: [3; 32],
            mode: [4; 32],
            consent: [5; 32],
            certificates: [[6; 32], [7; 32]],
            not_before: 100,
            expires: 200,
            negotiation_binding: [8; 32],
        };
        let mut proof = FileFeatureProof1::offer(claims);
        proof.sign(0, &a)?;
        assert!(proof.verify(device_ids).is_err());
        proof.sign(1, &b)?;
        let verified = FileFeatureProof1::decode(&proof.encode()?)?;
        assert_eq!(verified.verify(device_ids)?, proof.verify(device_ids)?);
        assert!(verified.claims().valid_at(100));
        assert!(!verified.claims().valid_at(200));
        proof.claims.negotiation_binding[0] ^= 1;
        assert!(proof.verify(device_ids).is_err());
        Ok(())
    }
}
