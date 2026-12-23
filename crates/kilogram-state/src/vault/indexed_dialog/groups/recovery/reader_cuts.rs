//! One retained explicit cut per continuing reader. Bound signatures survive
//! reopen and a newer captured position cannot reuse either prior approval.
use super::*;

const READER_CUTS: &[u8] = b"vault room explicit continuing cuts/v1";
const READER_CUT_BYTES: usize = 32 * 1024;
type Cuts = group::Limited<RoomCutProgress, { group::MEMBERS - 1 }>;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoomCutProgress {
    pub reader: group::Signed<recovery::Cut>,
    pub holder: Option<group::Signed<recovery::Cut>>,
    pub creator: Option<group::Signed<recovery::Cut>>,
}

#[derive(Clone, Serialize)]
pub struct SaveRoomCutProgress {
    pub scope: RecoveryScope,
    pub settings_generation: u64,
    pub expected_stamp: Option<Id>,
    pub wall: u64,
    pub value: RoomCutProgress,
}

impl RoomCutProgress {
    pub fn stamp(&self) -> Result<Id> {
        Ok(group::digest(b"kg/room-recovery/cut-progress/v1", &encode(self)?))
    }

    pub fn proof(&self) -> Option<ReaderGap> {
        Some(ReaderGap { current: self.reader.data.clone(), own: self.reader.clone(),
            holder: self.holder.as_ref()?.clone(), successor: self.creator.as_ref()?.clone() })
    }

    pub fn checked(&self, intent: &recovery::CheckedIntent, decision: &group::Signed<recovery::Decision>) -> Result<()> {
        use recovery::CutRole;
        intent.check_cut_vote(&self.reader, decision, CutRole::Reader).map_err(|_| Error::Conflict)?;
        if self.creator.is_some() && self.holder.is_none() { return Err(Error::Conflict); }
        for (role, vote) in [(CutRole::Holder, &self.holder), (CutRole::Creator, &self.creator)] {
            if let Some(vote) = vote {
                if vote.data != self.reader.data { return Err(Error::Conflict); }
                intent.check_cut_vote(vote, decision, role).map_err(|_| Error::Conflict)?;
            }
        }
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_cut_rows(&mut self, room: Id) -> Result<Cuts> {
        self.get(retained_key(room, READER_CUTS)?)?
            .map(|raw| runtime2::unpack(&raw, READER_CUT_BYTES)).transpose().map(Option::unwrap_or_default)
    }

    fn cut_context(&mut self, scope: RecoveryScope, value: &recovery::Cut) -> Result<(Record, recovery::CutRole, recovery::CheckedIntent, recovery::ConfirmedCreatorLeaf)> {
        use recovery::CutRole;
        let RecoveryScope::Room { room, leaf, revision } = scope else { return Err(Error::OwnerMismatch); };
        let room_record = self.group_record(room)?.ok_or(Error::OwnerMismatch)?;
        let own = room_record.local.as_ref().filter(|row| room_record.roster.contains(row)).ok_or(Error::OwnerMismatch)?;
        if room != value.room || room_record.phase != Phase::Active
            || room_record.kind()? != kilogram_protocol::channels_v1::Kind::Channel || value.policy_revision != revision
        {
            return Err(Error::Conflict);
        }
        let (role, pinned, result) = if let Some(active) = self.active_creator_continuation(room)? {
            if active.scope != scope { return Err(Error::OwnerMismatch); }
            active.checked(&room_record)?;
            (CutRole::Creator, active.prior.clone(), active.certificate.clone())
        } else {
            let old = self.room_recovery_policy(room)?.ok_or(Error::OwnerMismatch)?;
            if own.data.id != leaf || old.policy.data.revision != revision { return Err(Error::OwnerMismatch); }
            if leaf == old.policy.data.holder {
                let result = self.room_recovery_decision(room)?.ok_or(Error::OwnerMismatch)?;
                (CutRole::Holder, old, result.certificate())
            } else {
                if leaf != value.reader || leaf == old.policy.data.creator || room_record.head != value.from {
                    return Err(Error::PolicyRejected("local reader position changed"));
                }
                let saved = self.room_observed_reader_decision(room)?.ok_or(Error::OwnerMismatch)?;
                (CutRole::Reader, old, saved.proof)
            }
        };
        let subject = &pinned.policy.data;
        let policy = recovery::Policy::verify(&pinned.policy, &pinned.receipts, &subject.members, subject.creator, subject.roster)
            .map_err(|_| Error::Conflict)?;
        let reader = policy.exact_member(value.reader).map_err(|_| Error::Conflict)?;
        if !room_record.roster.iter().any(|row| row.data.id == reader.leaf && row.data.peer.device == reader.device
            && row.data.peer.certificate == reader.floor.digest && &row.data.peer.account == reader.floor.authority.as_bytes())
        {
            return Err(Error::PolicyRejected("reader no longer belongs to room"));
        }
        let intent = policy.check_creator_successor(&result.intent, &result.proof, subject.head, subject.roster, result.intent.data.key_package)
            .map_err(|_| Error::Conflict)?;
        intent.check_stage(&result.holder_stage, &result.candidate_stage).map_err(|_| Error::Conflict)?;
        let decision = intent.check_decision(&result.holder_stage.data, &result.decision).map_err(|_| Error::Conflict)?;
        if role != CutRole::Reader {
            let change = room_record.creator_history.transition_to(result.holder_stage.data.head).ok_or(Error::OwnerMismatch)?;
            if change.decision != decision || room_record.creator() != change.after { return Err(Error::Conflict); }
        }
        Ok((room_record, role, intent, result))
    }

    fn changed_room_cut(&mut self, save: &SaveRoomCutProgress) -> Result<Option<Cuts>> {
        let settings = self.read_recovery_settings()?;
        if settings.generation != save.settings_generation || !settings.allows(save.scope)
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room cut permission changed"));
        }
        let candidate = &save.value;
        let value = &candidate.reader.data;
        let (record, role, intent, result) = self.cut_context(save.scope, value)?;
        candidate.checked(&intent, &result.decision)?;
        if role == recovery::CutRole::Reader {
            let epoch = self.channel_epoch(record.id(), record.head)?;
            let cursor = epoch.positions.last().map(|position| recovery::ReaderPosition {
                epoch: record.head.epoch, height: position.sequence, event: position.event,
            });
            let gap = epoch.prefix.as_ref().map(|prefix| {
                encode(prefix).map(|raw| group::digest(b"kg/room-recovery/known-prefix/v1", &raw))
            }).transpose()?;
            if epoch.waiting_decision.is_some() || value.cursor != cursor || value.known_gap_digest != gap {
                return Err(Error::PolicyRejected("reader position changed"));
            }
        }
        let mut rows = self.room_cut_rows(value.room)?.to_vec();
        if let Some(index) = rows.iter().position(|row| row.reader.data.reader == value.reader) {
            let old = &rows[index];
            if old == candidate { return Ok(None); }
            if save.expected_stamp != Some(old.stamp()?) || old.reader.data.decision != value.decision { return Err(Error::Conflict); }
            if old.reader == candidate.reader {
                if old.holder.as_ref().is_some_and(|vote| candidate.holder.as_ref() != Some(vote))
                    || old.creator.as_ref().is_some_and(|vote| candidate.creator.as_ref() != Some(vote))
                { return Err(Error::Conflict); }
            } else if value.revision <= old.reader.data.revision
                || role == recovery::CutRole::Reader && old.reader.data.revision.checked_add(1) != Some(value.revision)
                || role != recovery::CutRole::Creator && candidate.holder.is_some() || candidate.creator.is_some()
            { return Err(Error::Conflict); }
            rows[index] = candidate.clone();
        } else {
            if save.expected_stamp.is_some() || role == recovery::CutRole::Reader && value.revision != 1 { return Err(Error::Conflict); }
            rows.push(candidate.clone());
        }
        Ok(Some(group::Limited::new(rows).map_err(|_| Error::Quota)?))
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_cut_progress(&mut self, save: &SaveRoomCutProgress) -> Result<()> {
        self.changed_room_cut(save).map(|_| ())
    }

    pub(in crate::vault::indexed_dialog) fn save_room_cut_progress(&mut self, save: &SaveRoomCutProgress) -> Result<()> {
        let Some(rows) = self.changed_room_cut(save)? else { return Ok(()); };
        let raw = runtime2::packed(&rows, READER_CUT_BYTES)?;
        self.put(retained_key(save.value.reader.data.room, READER_CUTS)?, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn room_cut_progress(&self, room: Id) -> Result<Vec<RoomCutProgress>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(Vec::new()); }
        self.read_groups(|work| Ok(work.room_cut_rows(room)?.to_vec()))
    }
}
