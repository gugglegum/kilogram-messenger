//! Draft terminal Work for an already fully prepared same-room conversion.
//! The retained original Genesis remains the origin for historical content.
use super::*;

const COMPLETE: &[u8] = b"vault legacy room scoped conversion accepted/v1";
const COMPLETE_CAP: usize = 3 * group::MAX_CONTROL + 8192;

#[derive(Clone, Serialize, Deserialize)]
pub struct LegacyConversionResult {
    plan: Id,
    old_request: group::Signed<conversion::ConversionRequest>,
    old_roster: group::Roster,
    final_notice: LegacyConversionNotice,
    parent: group::Head,
    parent_revision: u64,
    head: group::Head,
    decision: Id,
    channel_prefix: Option<Id>,
    anchor_digest: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LegacyConversionNotice {
    pub request: group::RequestId,
    pub parent: group::Head,
    pub successor: group::Head,
    pub decision: Id,
    pub anchor: group::Signed<AdmissionOrigin>,
    pub receipts: group::Limited<group::Signed<conversion::Installed>, { group::MEMBERS }>,
}

impl LegacyConversionResult {
    pub fn parent(&self) -> group::Head { self.parent }
    pub fn request(&self) -> &group::Signed<conversion::ConversionRequest> { &self.old_request }
    pub fn roster(&self) -> &group::Roster { &self.old_roster }
    pub fn notice(&self) -> &LegacyConversionNotice { &self.final_notice }

    fn check(&self, record: &Record) -> Result<()> {
        let boundary = record.creator_history.1.as_ref().ok_or(Error::OwnerMismatch)?;
        boundary.check(record)?;
        let old = conversion::ConversionRequest::verify(&self.old_request, record.opening()?, self.parent, &self.old_roster)
            .map_err(|_| Error::Conflict)?;
        let notice = &self.final_notice;
        if old.reference() == [0; 32] || self.parent != notice.parent || self.head != notice.successor
            || self.decision != notice.decision || self.old_request.data.request != notice.request
            || notice.anchor.data.room != record.id() || boundary.anchor() != &notice.anchor
            || self.plan != notice.receipts.first().ok_or(Error::Conflict)?.data.plan
            || self.anchor_digest != group::digest(b"kg/room/legacy-conversion/scoped-anchor/v1", &encode(&notice.anchor)?)
            || boundary.decision() != self.decision
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl RuntimeRepository {
    pub fn legacy_conversion_readback(&self, room: Id) -> Result<Option<LegacyConversionResult>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| {
            let Some(result) = work.read_legacy_conversion_result(room)? else { return Ok(None); };
            let record = work.group_record(room)?.ok_or(Error::OwnerMismatch)?;
            result.check(&record)?;
            Ok(Some(result))
        })
    }
}

#[derive(Clone, Serialize)]
pub struct FinishLegacyRoomConversion {
    pub room: Id,
    pub old_head: group::Head,
    pub old_revision: u64,
    pub wall: u64,
    pub consent_version: u64,
    pub settings_generation: u64,
    pub displayed: Id,
    pub receipts: group::Limited<group::Signed<conversion::Installed>, { group::MEMBERS }>,
    pub channel_prefix: Option<conversion::LegacyChannelConversionPrefix>,
    pub anchor: group::Signed<AdmissionOrigin>,
    pub group: Box<Apply>,
    pub channel: Option<Box<ChannelApply>>,
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn read_legacy_conversion_result(&mut self, room: Id) -> Result<Option<LegacyConversionResult>> {
        self.get(retained_key(room, COMPLETE)?)?.map(|raw| runtime2::unpack(&raw, COMPLETE_CAP)).transpose()
    }

    fn checked_finish_legacy_conversion(&mut self, work: &FinishLegacyRoomConversion) -> Result<Option<LegacyConversionResult>> {
        if self.root.layout != RootLayout::RuntimeRecovery20 { return Err(Error::UnsupportedRuntimeProfile); }
        let next = &work.group.record;
        let channel_prefix = work.channel_prefix.as_ref().map(|prefix| {
            let raw = encode(prefix)?;
            Ok::<_, Error>(group::digest(b"kg/room/legacy-conversion/old-prefix/v1", &raw))
        }).transpose()?;
        let anchor_digest = group::digest(b"kg/room/legacy-conversion/scoped-anchor/v1", &encode(&work.anchor)?);
        if let Some(known) = self.read_legacy_conversion_result(work.room)? {
            return if next.id() == work.room && next.head == known.head && work.displayed == known.plan
                && work.old_head == known.parent && work.old_revision == known.parent_revision
                && work.receipts == known.final_notice.receipts && channel_prefix == known.channel_prefix && anchor_digest == known.anchor_digest { Ok(None) } else { Err(Error::Conflict) };
        }
        let old = self.group_record(work.room)?.ok_or(Error::OwnerMismatch)?;
        let saved = self.read_legacy_conversion(work.room)?.ok_or(Error::OwnerMismatch)?;
        saved.check(&old)?;
        if saved.turn.prefix != work.channel_prefix || saved.check_anchor(&old, &work.anchor)? != anchor_digest { return Err(Error::Conflict); }
        if self.read_recovery_settings()?.generation != work.settings_generation || work.wall < self.account_profile()?.wall_high_water || work.old_head != old.head
            || work.old_revision != old.revision || work.consent_version != saved.consent_version
            || saved.turn.prepared.len() != saved.turn.plan.seats.len() || !old.debts.is_empty()
        {
            return Err(Error::Conflict);
        }
        let selected = saved.turn.plan.check(old.opening()?, old.head, &old.roster).map_err(|_| Error::Conflict)?;
        let first = saved.turn.prepared.first().ok_or(Error::OwnerMismatch)?;
        let last = saved.turn.prepared.last().ok_or(Error::OwnerMismatch)?;
        let plan = first.stage.data.plan;
        let final_head = last.stage.data.child;
        let creator = selected.check_durable_final(final_head, &last.after, &work.receipts).map_err(|_| Error::Conflict)?;
        if work.displayed != plan || next.head != final_head || next.roster != last.after || next.origin != old.origin
            || next.creator() != creator || !next.current_scoped()? || next.phase != old.phase
            || next.pending.is_some() || !next.frontier.is_empty() || next.events != old.events
            || !next.gaps.is_empty() || !next.debts.is_empty() || next.transitions != old.transitions
            || next.closure != old.closure || next.conflict != old.conflict || next.unconfirmed != old.unconfirmed
            || next.local.as_ref().map(|local| local.data.id) != Some(saved.local_leaf)
            || work.group.request.is_some() || !work.group.history.is_empty() || !work.group.enqueue.is_empty()
            || !work.group.delivery.is_empty() || !work.group.discard.is_empty()
            || work.group.retain_transition.is_some() || work.group.retire_transition.is_some()
            || work.group.abandoned.as_slice() != &old.gaps[..]
            || !matches!(&work.group.secrets, SecretChange::Replace(raw)
                if group::scoped::borrowed_recovered_snapshot(raw).is_ok_and(|value| value.is_some_and(|snapshot|
                    snapshot.mls == saved.provider().as_slice())))
        {
            return Err(Error::Conflict);
        }
        let mut seen = old.seen.clone();
        for event in seen.iter_mut().filter(|row| row.delivery == group::Delivery::AwaitingParent) {
            event.delivery = group::Delivery::EpochChanged;
        }
        if next.seen != seen { return Err(Error::Conflict); }
        let decision = group::digest(b"kg/room/legacy-conversion/final/v1", &encode(&(
            plan, first.stage.data.child, final_head, &work.receipts, channel_prefix, anchor_digest,
        ))?);
        // The Record boundary must equal this authenticated conversion, not
        // a caller-supplied mode override. This checks both the exact first
        // creator replacement and final room mode marker.
        next.check_complete_conversion(&old, decision, first.stage.data.child, creator, &work.anchor)?;
        self.group_check_with_authority(&work.group, RoomMutation::LegacyConversion)?;
        self.check_legacy_conversion_channel(&old, work, &selected, decision)?;
        let local = self.read_legacy_local_seat(work.room)?.ok_or(Error::OwnerMismatch)?;
        let final_notice = LegacyConversionNotice { request: saved.turn.plan.request, parent: old.head,
            successor: final_head, decision, anchor: work.anchor.clone(), receipts: work.receipts.clone() };
        let result = LegacyConversionResult { plan, old_request: local.request.clone(), old_roster: old.roster,
            final_notice, parent: old.head, parent_revision: old.revision, head: final_head, decision,
            channel_prefix, anchor_digest };
        result.check(next)?;
        Ok(Some(result))
    }

    pub(in crate::vault::indexed_dialog) fn check_finish_legacy_conversion(&mut self, work: &FinishLegacyRoomConversion) -> Result<()> {
        self.checked_finish_legacy_conversion(work).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn finish_legacy_conversion(&mut self, work: FinishLegacyRoomConversion) -> Result<()> {
        let Some(result) = self.checked_finish_legacy_conversion(&work)? else { return Ok(()); };
        let raw = runtime2::packed(&result, COMPLETE_CAP)?;
        self.remove(retained_key(work.room, STAGED)?)?;
        self.put(retained_key(work.room, COMPLETE)?, &raw, 0, true)?;
        self.remove_legacy_local_seat(work.room)?;
        self.remove_legacy_conversion_vote(work.room)?;
        self.remove_legacy_conversion_choices(work.room)?;
        self.remove_legacy_conversion_observation(work.room)?;
        if let Some(channel) = work.channel { self.apply_channel_with_retained_boundary(*work.group, *channel, Some(work.old_head))?; }
        else { self.group_apply(*work.group)?; }
        let mut profile = self.account_profile()?;
        profile.wall_high_water = profile.wall_high_water.max(work.wall);
        self.save_account(&profile)
    }
}
