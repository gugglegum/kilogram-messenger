//! Transfer the candidate's new directions to the committed room atomically.
//! The previous creator's direction and the ordinary room carrier are separate.
use super::*;
use kilogram_protocol::recovery_route_v1::ReadKey;

const CREATOR_CONTINUATION: &[u8] = b"vault active room recovery directions/v1";
const CREATOR_CONTINUATION_CAP: usize = 96 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct ActiveCreatorContinuation {
    pub scope: RecoveryScope,
    pub prior: RecoveryPolicyProof,
    pub certificate: recovery::ConfirmedCreatorLeaf,
    holder_direction: ReadKey,
    creator_direction: ReadKey,
    publisher: Id,
}

impl Drop for ActiveCreatorContinuation {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.publisher.zeroize();
    }
}

impl ActiveCreatorContinuation {
    pub fn checked(&self, record: &Record) -> Result<recovery::VerifiedPolicy> {
        let body = &self.prior.policy.data;
        if self.scope != (RecoveryScope::Room { room: record.id(), leaf: body.creator, revision: body.revision })
            || record.phase != Phase::Active
            || record.local.as_ref() != Some(self.certificate.proof.leaf())
            || record.creator() != self.certificate.proof.leaf().data.peer
            || self.creator_direction.shares_material(&self.holder_direction)
            || [self.holder_direction.commitment().ok(), self.creator_direction.commitment().ok()]
                != self.certificate.intent.data.next_routes.map(Some)
            || self.publisher == [0; 32]
            || self.creator_direction.record_key() != kilogram_identity::DeviceIdentity::from_secret_bytes(self.publisher).device_id().as_bytes()
        {
            return Err(Error::Conflict);
        }
        let transition = record.creator_history.transition_to(self.certificate.decision.data.stage.head)
            .ok_or(Error::OwnerMismatch)?;
        let policy = recovery::Policy::verify(&self.prior.policy, &self.prior.receipts, &body.members, body.creator, body.roster)
            .map_err(|_| Error::Conflict)?;
        self.certificate.check(&policy, transition.parent, body.roster, transition.child, transition.decision)
            .map_err(|_| Error::Conflict)?;
        let holder = policy.exact_member(body.holder).map_err(|_| Error::Conflict)?;
        if !record.roster.iter().any(|row| row.data.id == holder.leaf && row.data.peer.device == holder.device
            && row.data.peer.certificate == holder.floor.digest && &row.data.peer.account == holder.floor.authority.as_bytes())
        {
            return Err(Error::PolicyRejected("room holder no longer current"));
        }
        Ok(policy)
    }

    pub(super) fn announcement(&self, record: &Record) -> Result<ActiveRoomRoute> {
        use kilogram_protocol::recovery_route_v1::{Binding, Use};
        self.checked(record)?;
        let body = &self.prior.policy.data;
        let generation = body.revision.checked_add(1).ok_or(Error::Bound("room route generation"))?;
        Ok(ActiveRoomRoute { scope: self.scope,
            binding: Binding { slot: self.certificate.holder_stage.data.intent, generation, destination: 1 },
            purpose: Use::ContinueCreator, key: self.creator_direction.clone(),
            publisher: Some(Zeroizing::new(self.publisher)), peer: body.holder })
    }
}

impl<'a, N, V> Work<'a, N, V>
where
    N: ReadableTable<&'static [u8], &'static [u8]>,
    V: ReadableTable<&'static [u8], &'static [u8]>,
{
    pub(super) fn active_creator_continuation(&mut self, room: Id) -> Result<Option<ActiveCreatorContinuation>> {
        self.get(retained_key(room, CREATOR_CONTINUATION)?)?
            .map(|raw| runtime2::unpack(&Zeroizing::new(raw), CREATOR_CONTINUATION_CAP)).transpose()
    }

    pub(super) fn save_creator_continuation(&mut self, record: &Record, scope: RecoveryScope,
        proposal: &CandidateProposal, prior: RecoveryPolicyProof, certificate: recovery::ConfirmedCreatorLeaf) -> Result<()> {
        let capability = ActiveCreatorContinuation { scope, prior, certificate,
            holder_direction: proposal.selected.holder_direction.clone(), creator_direction: proposal.keys.proposed_direction().clone(),
            publisher: *proposal.keys.publication() };
        capability.checked(record)?;
        let raw = Zeroizing::new(runtime2::packed(&capability, CREATOR_CONTINUATION_CAP)?);
        self.put(retained_key(record.id(), CREATOR_CONTINUATION)?, &raw, 0, true)
    }
}

impl RuntimeRepository {
    pub fn active_creator_continuation(&self, room: Id) -> Result<Option<ActiveCreatorContinuation>> {
        if self.requires_reopen() { return Err(Error::ReopenRequired); }
        if self.store.root.layout != RootLayout::RuntimeRecovery20 { return Ok(None); }
        self.read_groups(|work| work.active_creator_continuation(room))
    }
}
