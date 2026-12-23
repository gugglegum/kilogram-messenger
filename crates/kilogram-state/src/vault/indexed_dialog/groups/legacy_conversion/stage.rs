//! Draft protected Work for one authorized Legacy room conversion. Keep the
//! active Record on its old authenticated Head until the compound completion.
use super::*;
use kilogram_protocol::legacy_room_conversion_v1 as conversion;

pub(super) const STAGED: &[u8] = b"vault legacy room scoped conversion/v1";
// Detached state occupies a single Vault value. The account operation has its own envelope bound.
pub(super) const MAX_STAGE: usize = MAX_VALUE;

#[derive(Clone, Serialize, Deserialize)]
pub struct LegacyRoomConversion {
    pub plan: conversion::Plan,
    pub approvals: group::Limited<conversion::Approval, { group::MEMBERS }>,
    pub prefix: Option<conversion::LegacyChannelConversionPrefix>,
    pub prepared: group::Limited<ConversionTurn, { group::MEMBERS }>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ConversionTurn {
    pub stage: group::Signed<conversion::Stage>,
    pub commit: group::Limited<u8, { group::MAX_CONTROL }>,
    pub welcome: Option<group::Limited<u8, { group::MAX_CONTROL }>>,
    pub after: group::Roster,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct LocalConversionStage {
    pub consent_version: u64,
    pub before_revision: u64,
    pub turn: LegacyRoomConversion,
    pub local_leaf: Id,
    provider: Vec<u8>,
}

impl Drop for LocalConversionStage {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.provider.zeroize();
    }
}

impl LocalConversionStage {
    pub fn from_provider(
        consent_version: u64,
        before_revision: u64,
        turn: LegacyRoomConversion,
        local_leaf: Id,
        source: Zeroizing<Vec<u8>>,
    ) -> Result<Self> {
        if source.is_empty() || source.len() > group::SNAPSHOT_LIMIT {
            return Err(Error::Bound("conversion MLS provider"));
        }
        Ok(Self { consent_version, before_revision, turn, local_leaf, provider: source.to_vec() })
    }

    pub fn provider(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.provider.clone())
    }

    pub fn with_local_provider(mut self, next: Zeroizing<Vec<u8>>) -> Result<Self> {
        if next.is_empty() || next.len() > group::SNAPSHOT_LIMIT {
            return Err(Error::Bound("conversion MLS provider"));
        }
        use zeroize::Zeroize;
        self.provider.zeroize();
        self.provider = next.to_vec();
        Ok(self)
    }

    pub(in crate::vault::indexed_dialog) fn check(&self, before: &Record) -> Result<()> {
        if self.consent_version == 0 || self.before_revision != before.revision
            || before.phase != Phase::Active || before.closure.is_some() || before.conflict.is_some()
            || self.provider.is_empty() || self.provider.len() > group::SNAPSHOT_LIMIT
        {
            return Err(Error::Conflict);
        }
        let plan = &self.turn.plan;
        let verified = plan.check(before.opening()?, before.head, &before.roster)
            .map_err(|_| Error::PolicyRejected("Legacy room conversion changed"))?;
        verified.check_approvals(&self.turn.approvals).map_err(|_| Error::Conflict)?;
        match (&self.turn.prefix, before.kind()?) {
            (None, kilogram_protocol::channels_v1::Kind::Group) => (),
            (Some(prefix), kilogram_protocol::channels_v1::Kind::Channel) => {
                verified.check_legacy_conversion_prefix(prefix).map_err(|_| Error::Conflict)?;
            }
            _ => return Err(Error::Conflict),
        }
        let original = before.local.as_ref().ok_or(Error::OwnerMismatch)?.data.id;
        let mut local_leaf = original;
        let mut current_head = before.head;
        let mut current_roster = &before.roster;
        for (index, transition) in self.turn.prepared.iter().enumerate() {
            let stage = &transition.stage.data;
            match transition.welcome.as_ref() {
                Some(welcome) if [stage.removed, stage.committer].contains(&local_leaf) =>
                    verified.check_stage(index, current_head, current_roster, &transition.after,
                        &transition.stage, &transition.commit, welcome, &self.turn.approvals),
                None if stage.removed != local_leaf =>
                    verified.check_continuing_stage(index, current_head, current_roster, &transition.after,
                        &transition.stage, &transition.commit, &self.turn.approvals),
                _ => return Err(Error::Conflict),
            }.map_err(|_| Error::Conflict)?;
            if stage.removed == local_leaf { local_leaf = stage.added; }
            current_head = transition.stage.data.child;
            current_roster = &transition.after;
        }
        if self.local_leaf != local_leaf || !current_roster.iter().any(|row| row.data.id == local_leaf) {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(in crate::vault::indexed_dialog) fn read_legacy_conversion(&mut self, room: Id) -> Result<Option<LocalConversionStage>> {
        self.get(retained_key(room, STAGED)?)?.map(|raw| runtime2::unpack(&Zeroizing::new(raw), MAX_STAGE)).transpose()
    }

}

impl RuntimeRepository {
    pub fn legacy_conversion_stage(&self, room: Id) -> Result<Option<LocalConversionStage>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        self.read_groups(|work| work.read_legacy_conversion(room))
    }
}
