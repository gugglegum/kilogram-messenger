//! An exact readback is read-only at the responder. The distinct reciprocal
//! action likewise returns existing receipts and may record verified peer
//! evidence. Neither action authorizes a local replacement.
use super::*;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadOutcomeHello {
    pub slot: Id,
    pub subject: Subject,
    pub challenge: Id,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadOutcomeChallenge {
    pub subject: Subject,
    pub challenges: [Id; 2],
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadOutcomeReply {
    pub session: Signed<Session>,
    pub receipt: Option<Signed<Committed>>,
    pub prepared: Option<Signed<Prepared>>,
    pub consent: Option<Signed<Consent>>,
    pub refused: Option<Signed<Aborted>>,
}

impl CheckedIntent {
    pub fn check_readout_hello(&self, received: &ReadOutcomeHello, local: Role) -> Result<()> {
        let remote = match local {
            Role::Coordinator => Role::Partner,
            Role::Partner => Role::Coordinator,
        };
        if received.slot != self.intent.prior.pair
            || received.challenge == [0; 32]
            || received.subject != self.subject(remote)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn check_readout_reply(
        &self,
        reply: &ReadOutcomeReply,
        expected: &Session,
        preparations: Option<[&Signed<Prepared>; 2]>,
    ) -> Result<()> {
        if !expected.action.carries_outcome() {
            return Err(Error::Binding);
        }
        self.verify_session(&reply.session, expected)?;
        let role = expected.subject.role;
        if let Some(refusal) = &reply.refused {
            if reply.receipt.is_some() || reply.prepared.is_some() || reply.consent.is_some() {
                return Err(Error::Binding);
            }
            return self.verify_abort(refusal, role);
        }
        // A retained receipt is independently readable after consent expiry.
        // The Owner uses the current wall only if installing a newer consent.
        if let Some(consent) = &reply.consent {
            self.verify_consent(consent, role, consent.data.not_before, 1)?;
        }
        if let Some(prepared) = &reply.prepared {
            self.verify_prepared(prepared, role)?;
        }
        if let Some(receipt) = &reply.receipt {
            let pair = preparations.ok_or(Error::Binding)?;
            self.verify_commit(receipt, role, self.verify_preparations(pair)?)?;
            if reply
                .prepared
                .as_ref()
                .is_some_and(|prepared| prepared != pair[role.index()])
            {
                return Err(Error::Binding);
            }
        }
        Ok(())
    }
}
