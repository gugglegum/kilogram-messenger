//! Pre-loss policy coordination across the ordinary verified room carriers.
//! Receiving the creator's proposal is never local approval.
use super::*;

const POLICY_PROGRESS: &[u8] = b"vault room policy progress/v1";
const POLICY_PROGRESS_BYTES: usize = 12 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct RoomPolicyProgress {
    pub proposal: group::Signed<recovery::Policy>,
    pub received: group::Limited<group::Signed<recovery::PolicyReceipt>, { group::MEMBERS }>,
    pub installed: group::Limited<Id, { group::MEMBERS }>,
}

#[derive(Clone, Serialize)]
pub struct SaveRoomPolicyProgress {
    pub expected_revision: u64,
    pub wall: u64,
    pub progress: RoomPolicyProgress,
}

impl RoomPolicyProgress {
    pub fn assembled(&self) -> Result<Option<RecoveryPolicyProof>> {
        let members = &self.proposal.data.members;
        if self.received.len() < members.len() {
            return Ok(None);
        }
        let mut receipts = Vec::with_capacity(members.len());
        for member in members.iter() {
            let receipt = self.received.iter().find(|row| row.data.leaf == member.leaf).ok_or(Error::Conflict)?;
            receipts.push(receipt.clone());
        }
        let receipts = group::Limited::new(receipts).map_err(|_| Error::Quota)?;
        recovery::Policy::verify(
            &self.proposal, &receipts, members, self.proposal.data.creator, self.proposal.data.roster,
        ).map_err(|_| Error::Conflict)?;
        Ok(Some(RecoveryPolicyProof { policy: self.proposal.clone(), receipts }))
    }

    fn check(&self, current: &Record) -> Result<()> {
        let subject = &self.proposal.data;
        if current.phase != Phase::Active || subject.head != current.head
            || subject.room != current.id() || subject.roster != roster_digest(current)?
            || subject.genesis != current.genesis_digest()?
            || subject.members.len() != current.roster.len()
            || subject.members.iter().zip(current.roster.iter()).any(|(pin, leaf)| {
                pin.leaf != leaf.data.id || pin.device != leaf.data.peer.device
                    || &leaf.data.peer.account != pin.floor.authority.as_bytes()
                    || leaf.data.peer.certificate != pin.floor.digest
            })
            || current.local.as_ref().is_none_or(|own| !current.roster.contains(own))
            || subject.revision == 0
            || self.received.windows(2).any(|pair| pair[0].data.leaf >= pair[1].data.leaf)
            || self.installed.windows(2).any(|pair| pair[0] >= pair[1])
            || !self.installed.is_empty() && self.received.len() != subject.members.len()
            || self.installed.iter().any(|id| !subject.members.iter().any(|member| &member.leaf == id))
        {
            return Err(Error::Conflict);
        }
        let creator = current.roster.iter().find(|row| row.data.peer == current.creator())
            .ok_or(Error::OwnerMismatch)?;
        if subject.creator != creator.data.id {
            return Err(Error::Conflict);
        }
        recovery::Policy::check_proposal(&self.proposal, creator.data.peer.device)
            .map_err(|_| Error::Conflict)?;
        for receipt in self.received.iter() {
            let leaf = current.roster.iter().find(|row| row.data.id == receipt.data.leaf)
                .ok_or(Error::Conflict)?;
            recovery::Policy::check_local_approval(
                &self.proposal, receipt, creator.data.peer.device, leaf.data.peer.device,
            ).map_err(|_| Error::Conflict)?;
        }
        if self.received.len() == subject.members.len() {
            let proof = self.assembled()?.ok_or(Error::Conflict)?;
            proof.validate(current, subject.roster)?;
        }
        Ok(())
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    fn room_policy_progress(&mut self, room: Id) -> Result<Option<RoomPolicyProgress>> {
        self.get(retained_key(room, POLICY_PROGRESS)?)?
            .map(|raw| runtime2::unpack(&raw, POLICY_PROGRESS_BYTES))
            .transpose()
    }

    pub(in crate::vault::indexed_dialog) fn check_save_room_policy_progress(
        &mut self,
        save: &SaveRoomPolicyProgress,
    ) -> Result<bool> {
        let subject = &save.progress.proposal.data;
        if self.root.layout != RootLayout::RuntimeRecovery20
            || save.wall < self.account_profile()?.wall_high_water
        {
            return Err(Error::PolicyRejected("room preparation permission changed"));
        }
        let current = self.group_record(subject.room)?.ok_or(Error::OwnerMismatch)?;
        if current.revision != save.expected_revision { return Err(Error::StaleGeneration); }
        save.progress.check(&current)?;
        if let Some(policy) = self.room_recovery_policy(subject.room)? {
            if policy.policy.data.revision > subject.revision
                || (policy.policy.data.revision == subject.revision && policy.policy != save.progress.proposal)
            {
                return Err(Error::Conflict);
            }
        }
        if let Some(known) = self.room_policy_progress(subject.room)? {
            if known.proposal == save.progress.proposal && known.received == save.progress.received
                && known.installed == save.progress.installed
            {
                return Ok(false);
            }
            if subject.revision < known.proposal.data.revision
                || subject.revision == known.proposal.data.revision
                    && (known.proposal != save.progress.proposal
                        || !known.received.iter().all(|receipt| save.progress.received.contains(receipt))
                        || !known.installed.iter().all(|leaf| save.progress.installed.contains(leaf)))
            {
                return Err(Error::Conflict);
            }
        }
        Ok(true)
    }

    pub(in crate::vault::indexed_dialog) fn apply_save_room_policy_progress(
        &mut self,
        save: &SaveRoomPolicyProgress,
    ) -> Result<()> {
        if !self.check_save_room_policy_progress(save)? { return Ok(()); }
        let raw = runtime2::packed(&save.progress, POLICY_PROGRESS_BYTES)?;
        self.put(retained_key(save.progress.proposal.data.room, POLICY_PROGRESS)?, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn room_policy_progress(&self, room: Id) -> Result<Option<RoomPolicyProgress>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.room_policy_progress(room))
    }
}
