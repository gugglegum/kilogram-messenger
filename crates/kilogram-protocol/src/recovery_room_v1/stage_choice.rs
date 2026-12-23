//! A new local decision can extend permission for the same durable room
//! stage without extending the old route or changing the stage identity.
use super::*;

const ROOM_STAGE_CHOICE: &[u8] = b"room-recovery/1/stage-choice";
const MAX_STAGE_CHOICE: u64 = 10 * 60;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomStageChoice {
    pub request: RequestId,
    pub stage: Id,
    pub side: Side,
    pub revision: u64,
    pub issued: u64,
    pub expires: u64,
}

impl CheckedIntent {
    fn stage_choice_signer(&self, choice: &RoomStageChoice, holder: &Signed<Stage>) -> Result<Id> {
        self.check_holder_stage(holder)?;
        let stage = wire::digest(ROOM_STAGE_CHOICE, &wire::encode(holder, CAP)?);
        if choice.request != self.intent.request || choice.stage != stage || choice.revision == 0
            || choice.issued == 0 || choice.expires <= choice.issued || choice.expires - choice.issued > MAX_STAGE_CHOICE
        {
            return Err(Error::Binding);
        }
        Ok(match choice.side { Side::Holder => self.holder.device, Side::Other => self.intent.new_leaf.device })
    }

    pub fn sign_room_stage_choice(
        &self, holder: &Signed<Stage>, side: Side, revision: u64, wall: u64,
        signing: &kilogram_identity::DeviceIdentity,
    ) -> Result<Signed<RoomStageChoice>> {
        let stage = wire::digest(ROOM_STAGE_CHOICE, &wire::encode(holder, CAP)?);
        let value = RoomStageChoice { request: self.intent.request, stage, side, revision, issued: wall,
            expires: wall.checked_add(MAX_STAGE_CHOICE).ok_or(Error::Binding)? };
        if signing.device_id().as_bytes() != &self.stage_choice_signer(&value, holder)? { return Err(Error::Binding); }
        Signed::new(signing, ROOM_STAGE_CHOICE, value, CAP)
    }

    pub fn check_room_stage_choice(&self, holder: &Signed<Stage>, value: &Signed<RoomStageChoice>) -> Result<()> {
        value.verify(self.stage_choice_signer(&value.data, holder)?, ROOM_STAGE_CHOICE, CAP)
    }

    pub fn room_stage_consent(&self, holder: &Signed<Stage>, values: [&Signed<RoomStageChoice>; 2], wall: u64) -> Result<u64> {
        if values[0].data.revision != values[1].data.revision { return Err(Error::Binding); }
        for (side, value) in [Side::Holder, Side::Other].into_iter().zip(values) {
            self.check_room_stage_choice(holder, value)?;
            if value.data.side != side || !(value.data.issued..value.data.expires).contains(&wall) { return Err(Error::Binding); }
        }
        Ok(values[0].data.expires.min(values[1].data.expires))
    }
}
