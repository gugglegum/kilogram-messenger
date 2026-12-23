//! Draft exact local effective-mode check and the old signed channel prefix.
//! Use with the terminal compound Work, after validating all plan receipts.
use super::*;

impl Record {
    pub(in crate::vault::indexed_dialog) fn check_complete_conversion(
        &self, before: &Record, decision: Id, creator_child: group::Head, creator: group::Peer,
        anchor: &group::Signed<AdmissionOrigin>,
    ) -> Result<()> {
        if self.id() != before.id() || self.origin != before.origin
            || before.current_scoped()? || self.creator() != creator
            || creator == before.creator() || before.head.epoch.checked_add(1) != Some(creator_child.epoch)
        {
            return Err(Error::Conflict);
        }
        let mut expected = self.clone();
        expected.creator_history = before.creator_history.clone();
        expected.finish_scoped_conversion(before, CreatorReplacement {
            parent: before.head, child: creator_child, before: before.creator(), after: creator, decision,
        }, decision, anchor.clone())?;
        if expected.creator_history != self.creator_history || !self.current_scoped()? { return Err(Error::Conflict); }
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn check_legacy_conversion_channel(
        &mut self, before: &Record, work: &FinishLegacyRoomConversion,
        approved: &conversion::Checked<'_>, decision: Id,
    ) -> Result<()> {
        use kilogram_protocol::channels_v1 as wire;

        let kind = before.kind()?;
        let Some(change) = work.channel.as_ref() else {
            return if kind == wire::Kind::Group && work.channel_prefix.is_none() { Ok(()) } else { Err(Error::Conflict) };
        };
        if kind != wire::Kind::Channel || change.reaction.is_some() { return Err(Error::Conflict); }
        let confirmed = work.channel_prefix.as_ref().ok_or(Error::Conflict)?;
        approved.check_legacy_conversion_prefix(confirmed).map_err(|_| Error::Conflict)?;
        let previous = self.channel_state(work.room)?.ok_or(Error::OwnerMismatch)?;
        if !previous.intents.is_empty() {
            return Err(Error::PolicyRejected("Legacy channel still has an unresolved publication"));
        }
        let expected = ChannelState { membership: decision, cursors: Default::default(),
            intents: Default::default(), skipped: previous.skipped };
        if change.state.as_ref() != Some(&expected)
            || change.windows.as_ref().is_none_or(|windows| !windows.is_empty())
        {
            return Err(Error::Conflict);
        }
        let [sealed, child] = &change.epochs[..] else { return Err(Error::Conflict); };
        let mut old = self.channel_epoch(work.room, before.head)?;
        if old.prefix.as_ref().is_some_and(|known| known != &confirmed.prefix)
            || old.waiting_decision.is_some() || !old.skipped.is_empty()
            || child != &ChannelEpoch::new(work.group.record.head)
            || confirmed.prefix.data.positions != old.positions
        {
            return Err(Error::Conflict);
        }
        old.prefix = Some(confirmed.prefix.clone());
        if sealed != &old { return Err(Error::Conflict); }
        self.check_channel_apply(&work.group, change)
    }
}
