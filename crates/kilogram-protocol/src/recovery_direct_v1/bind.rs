//! Only the exact committed successor may exchange ordinary signed locators.
//! The locator remains subject to ordinary certificate, time and route checks.
use super::*;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct BindLocator {
    pub subject: Subject,
    pub lane: u8,
    pub raw: wire::Limited<u8, { CONTROL_CAP - 256 }>,
}

impl CheckedIntent {
    pub fn check_bind_locator(&self, value: &BindLocator, role: Role, lane: u8) -> Result<()> {
        if lane > 1
            || value.subject != self.subject(role)
            || value.lane != lane
            || value.raw.is_empty()
        {
            return Err(Error::Binding);
        }
        Ok(())
    }
}
