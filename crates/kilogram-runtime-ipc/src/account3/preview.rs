//! A bounded read-only command on the authenticated account descriptor.
use super::*;
use kilogram_protocol::groups_v1::Head;

pub const ENCODED_LIMIT: usize = 4 * 1024 * 1024;
pub const PART_LIMIT: usize = 32 * 1024;
pub const LIFETIME: Duration = Duration::from_secs(30);
const OPCODE: u64 = 5;
const REQUEST_LIMIT: usize = 512;
const RESPONSE_LIMIT: usize = PART_LIMIT + 256;
pub type Id = [u8; 32];
pub type Nonce = [u8; 16];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Target {
    Direct { relationship: Id, context: Id },
    Room { group: Id, head: Head },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub target: Target,
    pub event: Id,
    pub object: Id,
    pub attachment: Id,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Ticket {
    pub instance: Id,
    pub nonce: Nonce,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Request {
    Begin { nonce: Nonce, source: Source },
    Read { ticket: Ticket, offset: u32 },
    Seal { ticket: Ticket },
    Cancel { nonce: Nonce },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Refusal {
    Busy,
    SourceChanged,
    TooLarge,
    Integrity,
    Expired,
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Begun {
        ticket: Ticket,
        total: u32,
        digest: Id,
    },
    Loading,
    Part {
        ticket: Ticket,
        offset: u32,
        encoded: Vec<u8>,
    },
    Sealed(Ticket),
    Cancelled,
    Refused(Refusal),
}

impl Drop for Reply {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        if let Self::Part { encoded, .. } = self {
            encoded.zeroize();
        }
    }
}

/// `[3, 5, bytes]` is the canonical short array header at this version.
/// Ordinary commands keep their existing single decode in Owner.
pub fn decode_request(raw: &[u8]) -> Result<Option<Request>> {
    if !raw.starts_with(&[0x83, 3, OPCODE as u8]) {
        return Ok(None);
    }
    let value = wire::decode(raw, REQUEST_LIMIT)?;
    let fields = value.fields(3)?;
    Ok(Some(postcard::from_bytes(fields[2].bytes()?)?))
}

pub fn encode_reply(reply: &Reply) -> Result<Vec<u8>> {
    let encoded = postcard::to_allocvec(reply)?;
    ensure!(encoded.len() <= RESPONSE_LIMIT, "Preview reply size");
    Ok(wire::encode(&a([u(3), u(OPCODE), b(encoded)]), 48 * 1024)?)
}

impl Client3 {
    pub async fn image_preview(&self, request: Request) -> Result<Reply> {
        let response = self
            .frame(OPCODE, vec![b(postcard::to_allocvec(&request)?)])
            .await?;
        let bytes = response.bytes()?;
        ensure!(bytes.len() <= RESPONSE_LIMIT, "Preview reply size");
        let reply = postcard::from_bytes(bytes)?;
        if let Reply::Part { encoded, .. } = &reply {
            ensure!(
                !encoded.is_empty() && encoded.len() <= PART_LIMIT,
                "Preview part size"
            );
        }
        Ok(reply)
    }
}
