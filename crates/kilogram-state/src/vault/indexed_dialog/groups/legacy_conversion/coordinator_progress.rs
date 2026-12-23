//! Coordinator receipts refer to the unchanged frozen Legacy plan.
use super::*;
use kilogram_protocol::{channels_v1 as channel, legacy_room_conversion_v1 as conversion};

#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CoordinatorProgress {
    prefix: Option<group::Signed<channel::EpochPrefix>>,
    readers: group::Limited<group::Signed<conversion::LegacyPrefixSeen>, { group::MEMBERS - 1 }>,
    installed: group::Limited<group::Signed<conversion::Installed>, { group::MEMBERS }>,
}

impl CoordinatorProgress {
    pub fn prefix(&self) -> Option<&group::Signed<channel::EpochPrefix>> {
        self.prefix.as_ref()
    }

    pub fn save_prefix(
        &mut self, plan: &conversion::Checked<'_>, prefix: group::Signed<channel::EpochPrefix>,
        retained: &[channel::Position],
    ) -> Result<bool> {
        if &prefix.data.positions[..] != retained {
            return Err(Error::Conflict);
        }
        plan.verify_legacy_conversion_publisher_prefix(&prefix).map_err(|_| Error::Conflict)?;
        if let Some(known) = &self.prefix {
            if known != &prefix { return Err(Error::Conflict); }
            return Ok(false);
        }
        self.prefix = Some(prefix);
        Ok(true)
    }

    pub fn save_reader(
        &mut self, plan: &conversion::Checked<'_>, previous: Id,
        receipt: group::Signed<conversion::LegacyPrefixSeen>,
    ) -> Result<bool> {
        let prefix = self.prefix.as_ref().ok_or(Error::OwnerMismatch)?;
        plan.verify_legacy_conversion_reader_prefix(prefix, previous, &receipt).map_err(|_| Error::Conflict)?;
        if let Some(known) = self.readers.iter().find(|row| row.data.leaf == previous) {
            if known != &receipt { return Err(Error::Conflict); }
            return Ok(false);
        }
        let mut readers = self.readers.to_vec();
        readers.push(receipt);
        readers.sort_unstable_by_key(|row| row.data.leaf);
        self.readers = group::Limited::new(readers).map_err(|_| Error::Quota)?;
        Ok(true)
    }

    pub fn complete_prefix(
        &self, plan: &conversion::Checked<'_>, expected_readers: usize,
    ) -> Result<Option<conversion::LegacyChannelConversionPrefix>> {
        let Some(prefix) = self.prefix.clone() else { return Ok(None); };
        if self.readers.len() != expected_readers { return Ok(None); }
        let result = conversion::LegacyChannelConversionPrefix { prefix, readers: self.readers.clone() };
        plan.check_legacy_conversion_prefix(&result).map_err(|_| Error::Conflict)?;
        Ok(Some(result))
    }

    pub fn save_installed(
        &mut self, plan: &conversion::Checked<'_>, previous: Id,
        head: group::Head, roster: &group::Roster, receipt: group::Signed<conversion::Installed>,
    ) -> Result<bool> {
        plan.verify_conversion_installed(previous, head, roster, &receipt).map_err(|_| Error::Conflict)?;
        let leaf = receipt.data.leaf;
        if let Some(known) = self.installed.iter().find(|row| row.data.leaf == leaf) {
            if known != &receipt { return Err(Error::Conflict); }
            return Ok(false);
        }
        self.installed.push(receipt).map_err(|_| Error::Quota)?;
        Ok(true)
    }

    pub fn complete_installed(
        &self, plan: &conversion::Plan, checked: &conversion::Checked<'_>,
        head: group::Head, roster: &group::Roster,
    ) -> Result<Option<group::Limited<group::Signed<conversion::Installed>, { group::MEMBERS }>>> {
        if self.installed.len() != plan.seats.len() { return Ok(None); }
        let ordered = plan.seats.iter().map(|seat| {
            self.installed.iter().find(|receipt| receipt.data.leaf == seat.scoped.leaf().data.id)
                .cloned().ok_or(Error::Conflict)
        }).collect::<Result<Vec<_>>>()?;
        checked.check_durable_final(head, roster, &ordered).map_err(|_| Error::Conflict)?;
        Ok(Some(group::Limited::new(ordered).map_err(|_| Error::Quota)?))
    }

    pub(super) fn successor_count(&self, before: &Self) -> Result<usize> {
        if before.prefix.as_ref().is_some_and(|known| self.prefix.as_ref() != Some(known))
            || !before.readers.iter().all(|known| self.readers.contains(known))
            || !before.installed.iter().all(|known| self.installed.contains(known))
        {
            return Err(Error::Conflict);
        }
        Ok(usize::from(before.prefix.is_none() && self.prefix.is_some())
            + (self.readers.len() - before.readers.len())
            + (self.installed.len() - before.installed.len()))
    }

    /// Validate every retained association against the current protected
    /// native state. One additional receipt per Work is checked separately.
    pub(super) fn check(
        &self, plan: &conversion::Plan, checked: &conversion::Checked<'_>,
        prefix_positions: Option<&[channel::Position]>,
        prepared: Option<&LocalConversionStage>,
    ) -> Result<()> {
        if let Some(prefix) = &self.prefix {
            if prefix_positions != Some(&prefix.data.positions[..])
                || self.readers.windows(2).any(|pair| pair[0].data.leaf >= pair[1].data.leaf)
            {
                return Err(Error::Conflict);
            }
            checked.verify_legacy_conversion_publisher_prefix(prefix).map_err(|_| Error::Conflict)?;
            for entry in self.readers.iter() {
                checked.verify_legacy_conversion_reader_prefix(prefix, entry.data.leaf, entry)
                    .map_err(|_| Error::Conflict)?;
            }
        } else if !self.readers.is_empty() {
            return Err(Error::Conflict);
        }
        if !self.installed.is_empty() {
            let prepared = prepared.ok_or(Error::OwnerMismatch)?;
            if &prepared.turn.plan != plan || prepared.turn.prepared.len() != plan.seats.len() {
                return Err(Error::Conflict);
            }
            let last = prepared.turn.prepared.last().ok_or(Error::Conflict)?;
            let mut leaves = std::collections::BTreeSet::new();
            for receipt in self.installed.iter() {
                let seat = plan.seats.iter().find(|seat| seat.scoped.leaf().data.id == receipt.data.leaf)
                    .ok_or(Error::Conflict)?;
                if !leaves.insert(receipt.data.leaf) { return Err(Error::Conflict); }
                checked.verify_conversion_installed(seat.old, last.stage.data.child, &last.after, receipt)
                    .map_err(|_| Error::Conflict)?;
            }
        }
        Ok(())
    }
}
