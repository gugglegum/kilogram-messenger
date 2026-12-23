//! Durable state of one exact Direct cutover. Transport admission and the
//! compound replacement of the two runtime lanes remain Owner operations.
use kilogram_identity::{MAX_SCOPED_GRANT_BYTES, ScopedGrant};
use kilogram_protocol::{
    groups_v1::{Id, Limited, RequestId, Signed},
    recovery_direct_v1::{
        Aborted, CheckedIntent, Committed, Consent, Intent, Predecessor, Prepared, Role, Subject,
    },
};
use serde::{Deserialize, Serialize};

use crate::vault::indexed_dialog::{Error, Result};

const ROLES: [Role; 2] = [Role::Coordinator, Role::Partner];

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Phase {
    Proposed,
    Prepared,
    LocalCommitted,
    BothCommitted,
    Aborting,
    Aborted,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
struct ConsentWindow {
    decisions: [u64; 2],
    expires: u64,
    old_route_expires: u64,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cutover {
    slot: u8,
    role: Role,
    intent: Intent,
    grants: [Limited<u8, MAX_SCOPED_GRANT_BYTES>; 2],
    choice: Signed<Subject>,
    consent: [Option<Signed<Consent>>; 2],
    prepared: [Option<Signed<Prepared>>; 2],
    prepared_wall: Option<u64>,
    consent_window: Option<ConsentWindow>,
    committed: [Option<Signed<Committed>>; 2],
    aborted: [Option<Signed<Aborted>>; 2],
    refused_continuation: Option<RefusedContinuation>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub slot: u8,
    pub intent: Intent,
    pub grants: [Limited<u8, MAX_SCOPED_GRANT_BYTES>; 2],
    pub choice: Signed<Subject>,
    pub wall: u64,
}

impl Cutover {
    pub fn select(role: Role, retained: &Predecessor, selection: &Selection) -> Result<Self> {
        let value = Self {
            slot: selection.slot,
            role,
            intent: selection.intent.clone(),
            grants: selection.grants.clone(),
            choice: selection.choice.clone(),
            consent: [None, None],
            prepared: [None, None],
            prepared_wall: None,
            consent_window: None,
            committed: [None, None],
            aborted: [None, None],
            refused_continuation: None,
        };
        value.checked(retained)?;
        Ok(value)
    }

    pub fn request(&self) -> RequestId {
        self.intent.request
    }

    pub fn generation(&self) -> u64 {
        self.intent.next_generation
    }

    pub fn slot(&self) -> u8 {
        self.slot
    }

    pub fn local_role(&self) -> Role {
        self.role
    }

    pub fn intent(&self) -> &Intent {
        &self.intent
    }

    pub fn local_subject(&self) -> Result<Subject> {
        Ok(self.checked(&self.intent.prior)?.subject(self.role))
    }

    pub fn prepared(&self, role: Role) -> Option<&Signed<Prepared>> {
        self.prepared[role.index()].as_ref()
    }

    pub(super) fn matches_selection(&self, selection: &Selection) -> bool {
        self.slot == selection.slot
            && self.intent == selection.intent
            && self.grants == selection.grants
            && self.choice == selection.choice
    }

    pub fn phase(&self) -> Phase {
        let local = self.role.index();
        if self.committed[local].is_some() {
            if self.committed[1 - local].is_some() {
                Phase::BothCommitted
            } else {
                Phase::LocalCommitted
            }
        } else if self.aborted.iter().all(Option::is_some) {
            Phase::Aborted
        } else if self.aborted.iter().any(Option::is_some) && self.refused_continuation.is_none() {
            Phase::Aborting
        } else if self.prepared.iter().any(Option::is_some) {
            Phase::Prepared
        } else {
            Phase::Proposed
        }
    }

    pub fn old_route_overlap(&self, wall: u64) -> bool {
        self.phase() == Phase::Prepared
            && self.aborted.iter().all(Option::is_none)
            && self.prepared.iter().any(Option::is_none)
            && self.consent_window.is_some_and(|window| wall < window.old_route_expires)
            && self.prepared_wall.is_some_and(|prepared| {
                wall.checked_sub(prepared)
                    .is_some_and(|elapsed| elapsed < 600)
            })
            && self
                .checked(&self.intent.prior)
                .is_ok_and(|intent| self.current_consent(&intent, wall).is_ok())
    }

    /// Eligibility only. The local commit still verifies the exact stage,
    /// current consent, authority and predecessor after publication drain.
    pub fn local_commit_end(&self, wall: u64) -> Result<Option<u64>> {
        if self.phase() != Phase::Prepared || self.prepared.iter().any(Option::is_none) {
            return Ok(None);
        }
        let Some(window) = self.consent_window else { return Err(invalid()); };
        let [Some(a), Some(b)] = self.consent.each_ref().map(Option::as_ref) else {
            return Err(invalid());
        };
        if [a.data.decision, b.data.decision] != window.decisions || wall >= window.expires {
            return Ok(None);
        }
        if [a, b]
            .iter()
            .any(|entry| !(entry.data.not_before..entry.data.expires).contains(&wall))
        {
            return Ok(None);
        }
        let verified = self.checked(&self.intent.prior)?;
        self.current_consent(&verified, wall)?;
        self.preparations(&verified)?;
        Ok(Some(window.expires))
    }

    pub fn local_receipt(
        &self,
        request: RequestId,
        digest: Id,
    ) -> Result<Option<&Signed<Committed>>> {
        let verified = self.checked(&self.intent.prior)?;
        if request != self.request() || digest != verified.subject(self.role).intent {
            return Err(Error::Conflict);
        }
        Ok(self.committed[self.role.index()].as_ref())
    }

    pub fn abort_proof(&self, role: Role) -> Option<&Signed<Aborted>> {
        self.aborted[role.index()].as_ref()
    }

    pub fn peer_receipt(&self) -> Option<&Signed<Committed>> {
        self.committed[1 - self.role.index()].as_ref()
    }

    pub fn consent_for(&self, role: Role) -> Option<&Signed<Consent>> {
        self.consent[role.index()].as_ref()
    }

    pub fn next_local_consent(&self, wall: u64) -> Result<Option<u64>> {
        if !matches!(self.phase(), Phase::Prepared | Phase::LocalCommitted) { return Ok(None); }
        let window = self.consent_window.ok_or_else(invalid)?;
        let known = self.consent_for(self.role).ok_or_else(invalid)?;
        if wall < window.expires
            || (known.data.decision > window.decisions[self.role.index()] && wall < known.data.expires)
        {
            return Ok(None);
        }
        Ok(Some(known.data.decision.checked_add(1).ok_or(Error::Conflict)?))
    }

    pub fn refresh_consent(&mut self, consent: Signed<Consent>, wall: u64) -> Result<bool> {
        let role = consent.data.subject.role;
        let position = role.index();
        if self.consent[position].as_ref() == Some(&consent) {
            return Ok(false);
        }
        if (self.aborted.iter().any(Option::is_some) && self.refused_continuation.is_none())
            || self.phase() == Phase::BothCommitted
        {
            return Err(Error::Conflict);
        }
        let floor = self.consent[position]
            .as_ref()
            .map_or(1, |prior| prior.data.decision.saturating_add(1));
        if self.consent[position]
            .as_ref()
            .is_some_and(|prior| consent.data.decision <= prior.data.decision)
        {
            return Err(Error::Conflict);
        }
        if self.consent_window.is_some_and(|window| consent.data.not_before < window.expires) {
            return Err(Error::Conflict);
        }
        self.checked(&self.intent.prior)?
            .verify_consent(&consent, role, wall, floor)
            .map_err(|_| invalid())?;
        self.consent[position] = Some(consent);
        if let Some(window) = self.consent_window
            && let [Some(a), Some(b)] = self.consent.each_ref().map(Option::as_ref)
            && [a, b].iter().zip(window.decisions).all(|(item, decision)| {
                item.data.decision > decision && (item.data.not_before..item.data.expires).contains(&wall)
            })
        {
            self.consent_window = Some(ConsentWindow {
                decisions: [a.data.decision, b.data.decision],
                expires: a.data.expires.min(b.data.expires),
                old_route_expires: window.old_route_expires,
            });
        }
        Ok(true)
    }

    /// Local stage must be durable in the same Work as its Prepared proof.
    /// A peer proof can arrive later, after consent expiry, without enabling commit.
    pub fn record_prepared(&mut self, prepared: Signed<Prepared>, wall: u64) -> Result<bool> {
        let role = prepared.data.subject.role;
        let position = role.index();
        if let Some(existing) = &self.prepared[position] {
            return if existing == &prepared {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        if self.aborted[position].is_some() || self.committed.iter().any(Option::is_some)
            || (role == self.role && self.aborted.iter().any(Option::is_some))
        {
            return Err(Error::Conflict);
        }
        let verified = self.checked(&self.intent.prior)?;
        if role == self.role {
            self.current_consent(&verified, wall)?;
        }
        verified
            .verify_prepared(&prepared, role)
            .map_err(|_| invalid())?;
        if role == self.role {
            let [Some(a), Some(b)] = self.consent.each_ref().map(Option::as_ref) else { return Err(invalid()); };
            let end = a.data.expires.min(b.data.expires);
            self.consent_window = Some(ConsentWindow {
                decisions: [a.data.decision, b.data.decision],
                expires: end,
                old_route_expires: end,
            });
            self.prepared_wall = Some(wall);
        }
        self.prepared[position] = Some(prepared);
        Ok(true)
    }

    /// Called only as part of the compound lane/route transition. The caller
    /// re-reads current authority and generation inside that transaction.
    pub fn commit_local(
        &mut self,
        receipt: Signed<Committed>,
        retained: &Predecessor,
        wall: u64,
    ) -> Result<bool> {
        let role = self.role;
        if let Some(existing) = &self.committed[role.index()] {
            return if existing == &receipt {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        if self.aborted.iter().any(Option::is_some) && self.refused_continuation.is_none() {
            return Err(Error::Conflict);
        }
        self.check_refused_continuation()?;
        let verified = self.checked(retained)?;
        self.current_consent(&verified, wall)?;
        let digest = self.preparations(&verified)?;
        verified
            .verify_commit(&receipt, role, digest)
            .map_err(|_| invalid())?;
        self.committed[role.index()] = Some(receipt);
        Ok(true)
    }

    /// A committed peer receipt is immutable. A fresh, independently verified
    /// session is needed to read or import it. Stale consent does not erase it.
    pub fn record_peer_commit(&mut self, receipt: Signed<Committed>) -> Result<bool> {
        let role = ROLES[1 - self.role.index()];
        let position = role.index();
        if let Some(existing) = &self.committed[position] {
            return if existing == &receipt {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        // Our refusal cannot erase an already committed peer receipt. The
        // local stage remains fenced until an independent explicit choice.
        if self.aborted[position].is_some() {
            return Err(Error::Conflict);
        }
        let verified = self.checked(&self.intent.prior)?;
        verified
            .verify_commit(&receipt, role, self.preparations(&verified)?)
            .map_err(|_| invalid())?;
        self.committed[position] = Some(receipt);
        Ok(true)
    }

    pub fn record_abort(&mut self, proof: Signed<Aborted>) -> Result<bool> {
        let role = proof.data.subject.role;
        if let Some(existing) = &self.aborted[role.index()] {
            return if existing == &proof {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        if self.committed.iter().any(Option::is_some) {
            return Err(Error::Conflict);
        }
        self.checked(&self.intent.prior)?
            .verify_abort(&proof, role)
            .map_err(|_| invalid())?;
        self.aborted[role.index()] = Some(proof);
        Ok(true)
    }

    pub fn verify(&self) -> Result<()> {
        let verified = self.checked(&self.intent.prior)?;
        if self.prepared[self.role.index()].is_some() != self.prepared_wall.is_some() {
            return Err(Error::Integrity("Direct preparation clock"));
        }
        self.check_refused_continuation()?;
        let local = self.role.index();
        if self.committed[local].is_some() && self.aborted.iter().any(Option::is_some) && self.refused_continuation.is_none()
            || self.committed[1 - local].is_some() && self.aborted[1 - local].is_some()
        {
            return Err(Error::Conflict);
        }
        if self.prepared_wall.is_some() != self.consent_window.is_some() {
            return Err(Error::Integrity("Direct preparation consent window"));
        }
        if let Some(window) = self.consent_window {
            if window.old_route_expires > window.expires
                || self.prepared_wall.is_none_or(|prepared| prepared >= window.old_route_expires)
                || window.decisions.contains(&0)
                || self.consent.iter().zip(window.decisions).any(|(latest, floor)| {
                    latest.as_ref().is_none_or(|signed| signed.data.decision < floor)
                })
            {
                return Err(Error::Integrity("Direct preparation consent window"));
            }
        }
        for role in ROLES {
            let i = role.index();
            if let Some(consent) = &self.consent[i] {
                verified
                    .verify_consent(consent, role, consent.data.not_before, 1)
                    .map_err(|_| invalid())?;
            }
            if let Some(prepared) = &self.prepared[i] {
                verified
                    .verify_prepared(prepared, role)
                    .map_err(|_| invalid())?;
            }
            if let Some(committed) = &self.committed[i] {
                verified
                    .verify_commit(committed, role, self.preparations(&verified)?)
                    .map_err(|_| invalid())?;
            }
            if let Some(aborted) = &self.aborted[i] {
                verified
                    .verify_abort(aborted, role)
                    .map_err(|_| invalid())?;
            }
        }
        Ok(())
    }

    pub(super) fn checked(&self, retained: &Predecessor) -> Result<CheckedIntent> {
        if usize::from(self.slot) >= crate::indexed_dialog::contacts::MAX_RELATIONSHIPS {
            return Err(Error::OwnerMismatch);
        }
        let [a, b] = self
            .grants
            .each_ref()
            .map(|bytes| ScopedGrant::decode(bytes).map_err(|_| invalid()));
        let checked = self
            .intent
            .clone()
            .check(retained, [&a?, &b?])
            .map_err(|_| invalid())?;
        checked
            .verify_selection(&self.choice)
            .map_err(|_| invalid())?;
        Ok(checked)
    }

    fn current_consent(&self, checked: &CheckedIntent, wall: u64) -> Result<()> {
        if let Some(window) = self.consent_window {
            if wall >= window.expires || self.consent.iter().zip(window.decisions)
                .any(|(latest, agreed)| latest.as_ref().is_none_or(|signed| signed.data.decision != agreed))
            {
                return Err(invalid());
            }
        }
        for role in ROLES {
            let consent = self.consent[role.index()].as_ref().ok_or_else(invalid)?;
            checked
                .verify_consent(consent, role, wall, 1)
                .map_err(|_| invalid())?;
        }
        Ok(())
    }

    fn preparations(&self, checked: &CheckedIntent) -> Result<Id> {
        let [left, right] = self
            .prepared
            .each_ref()
            .map(|entry| entry.as_ref().ok_or_else(invalid));
        checked
            .verify_preparations([left?, right?])
            .map_err(|_| invalid())
    }
}

fn invalid() -> Error {
    Error::PolicyRejected("Direct recovery proof not current")
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
struct RefusedContinuation {
    refusal: Id,
    peer_commit: Id,
    decision: u64,
}

fn continuation_digest<T: Serialize>(domain: &[u8], signed: &Signed<T>) -> Result<Id> {
    let bytes = kilogram_protocol::groups_v1::encode(signed, kilogram_protocol::recovery_direct_v1::CONTROL_CAP)
        .map_err(|_| invalid())?;
    Ok(kilogram_protocol::groups_v1::digest(domain, &bytes))
}

impl Cutover {
    pub fn next_refusal_continuation(&self, wall: u64) -> Result<Option<(Id, Id, u64)>> {
        let local = self.role.index();
        if self.refused_continuation.is_some() || self.committed[local].is_some()
            || self.aborted[1 - local].is_some()
        {
            return Ok(None);
        }
        let (Some(refusal), Some(peer)) = (&self.aborted[local], self.peer_receipt()) else {
            return Ok(None);
        };
        let window = self.consent_window.ok_or_else(invalid)?;
        if wall < window.expires { return Ok(None); }
        let latest = self.consent_for(self.role).ok_or_else(invalid)?;
        Ok(Some((continuation_digest(b"kg/direct/refusal-continuation/v1", refusal)?,
            continuation_digest(b"kg/direct/known-peer-commit/v1", peer)?,
            latest.data.decision.checked_add(1).ok_or(Error::Conflict)?)))
    }

    pub fn acknowledge_committed_peer(&mut self, consent: Signed<Consent>, wall: u64,
        refusal: Id, peer_commit: Id) -> Result<bool>
    {
        if let Some(retained) = self.refused_continuation {
            return if retained.refusal == refusal && retained.peer_commit == peer_commit
                && self.consent_for(self.role) == Some(&consent) { Ok(false) } else { Err(Error::Conflict) };
        }
        let Some((saved_refusal, saved_peer, new_decision)) = self.next_refusal_continuation(wall)? else {
            return Err(Error::Conflict);
        };
        if (refusal, peer_commit) != (saved_refusal, saved_peer) || consent.data.subject.role != self.role
            || consent.data.decision != new_decision
        {
            return Err(Error::Conflict);
        }
        let mut next = self.clone();
        next.refused_continuation = Some(RefusedContinuation { refusal, peer_commit, decision: new_decision });
        if !next.refresh_consent(consent, wall)? { return Err(Error::Conflict); }
        next.check_refused_continuation()?;
        *self = next;
        Ok(true)
    }

    fn check_refused_continuation(&self) -> Result<()> {
        let Some(saved) = self.refused_continuation else { return Ok(()); };
        let local = self.role.index();
        let (Some(refusal), Some(peer), Some(consent)) = (&self.aborted[local], self.peer_receipt(), self.consent_for(self.role)) else {
            return Err(Error::Conflict);
        };
        if self.aborted[1 - local].is_some() || saved.refusal != continuation_digest(b"kg/direct/refusal-continuation/v1", refusal)?
            || saved.peer_commit != continuation_digest(b"kg/direct/known-peer-commit/v1", peer)?
            || saved.decision == 0 || consent.data.decision < saved.decision
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub fn has_explicit_refusal_continuation(&self) -> bool {
        self.refused_continuation.is_some()
    }

    pub fn saved_refusal_continuation(&self) -> Option<(Id, Id, u64)> {
        self.refused_continuation.map(|value| (value.refusal, value.peer_commit, value.decision))
    }
}
