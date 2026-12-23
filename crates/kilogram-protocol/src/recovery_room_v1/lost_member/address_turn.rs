use super::*;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomIssuerLookup {
    pub room: Id,
    pub previous: Id,
    pub request: RequestId,
    pub policy: Id,
    pub paired: Id,
    pub claim: Id,
    pub challenge: Id,
}

