//! Read the current retained preparation without mutating consent.
use super::*;

impl RuntimeRepository {
    pub fn legacy_conversion_choices(&self, room: Id) -> Result<Option<LegacyConversionChoices>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.legacy_conversion_choices(room))
    }

    pub fn legacy_conversion_coordinator_plan(&self, room: Id) -> Result<Option<conversion::Plan>> {
        Ok(self.legacy_conversion_choices(room)?.as_ref().and_then(|row| row.plan().cloned()))
    }

    pub fn observed_legacy_conversion(&self, room: Id) -> Result<Option<ObservedLegacyConversion>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.read_observed_legacy_conversion(room))
    }
}
