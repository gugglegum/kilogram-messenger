//! Offline prototype of a pairwise, challenge-bound freshness check.
//! Only contact a known peer over an authenticated confidential channel.
//! No decision here grants the right to reuse a restored sending ratchet.
use super::{
    AccountId, DeviceId, DeviceIdentity, Digest, Error, Result, Roster, View, encoded, entropy,
};
use serde::{Deserialize, Serialize};

/// Opaque identifier of one direction, dialog and session generation. Never
/// use a global account identifier as a contact's stream identifier.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stream(pub [u8; 32]);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Prefix {
    pub through: u64,
    pub digest: Digest,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Scope {
    Own(AccountId),
    Conversation(Stream),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Observation {
    Devices(View),
    Saved(Prefix),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    /// Agreement with this witness only. Another device may have newer data.
    Matches,
    /// Fetch and verify the missing changes before advancing any local cursor.
    Ahead,
    /// The witness knows a shorter prefix. It may have lost its own state.
    Behind,
    /// Same owner checkpoint but a different set of issued grants.
    Reconcile,
    /// Incompatible checkpoints or different digests at the same position.
    Conflict,
    /// Nobody answered. Never treat silence as evidence of freshness.
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Query {
    requester: DeviceId,
    witness: DeviceId,
    scope: Scope,
    nonce: Digest,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Answer {
    observed: Observation,
    signature: Vec<u8>,
}

/// Keep this handle only for the lifetime of the live authenticated connection.
/// Consume it on the first answer or timeout. Never serialize it with the folder.
pub struct Pending {
    query: Query,
    local: Observation,
}

impl Pending {
    fn new(
        requester: DeviceId,
        witness: DeviceId,
        scope: Scope,
        local: Observation,
    ) -> Result<(Self, Query)> {
        if requester == witness {
            return Err(Error::Binding);
        }
        let query = Query {
            requester,
            witness,
            scope,
            nonce: *entropy()?,
        };
        Ok((
            Self {
                query: query.clone(),
                local,
            },
            query,
        ))
    }

    pub fn own_device(
        roster: &Roster,
        requester: DeviceId,
        witness: DeviceId,
    ) -> Result<(Self, Query)> {
        if roster.issuer(requester).is_none() || roster.issuer(witness).is_none() {
            return Err(Error::Authority);
        }
        Self::new(
            requester,
            witness,
            Scope::Own(roster.head().owner),
            Observation::Devices(roster.view()?),
        )
    }

    pub fn conversation(
        requester: DeviceId,
        pinned_contact: DeviceId,
        stream: Stream,
        local: Prefix,
    ) -> Result<(Self, Query)> {
        Self::new(
            requester,
            pinned_contact,
            Scope::Conversation(stream),
            Observation::Saved(local),
        )
    }

    pub fn finish(self, answer: Option<&Answer>) -> Result<Comparison> {
        let Some(answer) = answer else {
            return Ok(Comparison::Unknown);
        };
        Ok(self.verify(answer)?.0)
    }

    /// Return the peer's signed claim for subsequent verification of the
    /// actual events. The answer cannot advance a roster or acknowledge data.
    pub fn verify(self, answer: &Answer) -> Result<(Comparison, Observation)> {
        use Comparison::*;
        self.query.witness.verify(
            &encoded("freshness", &(&self.query, answer.observed))?,
            &answer.signature,
        )?;
        let comparison = match (self.local, answer.observed) {
            (Observation::Devices(local), Observation::Devices(peer)) => {
                if local.head.owner != peer.head.owner {
                    return Err(Error::Binding);
                }
                Ok(if local == peer {
                    Matches
                } else if local.head == peer.head {
                    Reconcile
                } else if local.head.revision == peer.head.revision {
                    Conflict
                } else if local.head.revision < peer.head.revision {
                    Ahead
                } else {
                    Behind
                })
            }
            (Observation::Saved(local), Observation::Saved(peer)) => Ok(if local == peer {
                Matches
            } else if local.through == peer.through {
                Conflict
            } else if local.through < peer.through {
                Ahead
            } else {
                Behind
            }),
            _ => Err(Error::Binding),
        }?;
        Ok((comparison, answer.observed))
    }
}

impl Query {
    fn answer(
        &self,
        local: &DeviceIdentity,
        authenticated: DeviceId,
        scope: Scope,
        observed: Observation,
    ) -> Result<Answer> {
        if self.requester != authenticated
            || self.witness != local.device_id()
            || self.witness == authenticated
            || self.scope != scope
        {
            return Err(Error::Binding);
        }
        let signature = local
            .sign(&encoded("freshness", &(self, observed))?)
            .to_vec();
        Ok(Answer {
            observed,
            signature,
        })
    }

    pub fn own_device(
        &self,
        local: &DeviceIdentity,
        authenticated: DeviceId,
        roster: &Roster,
    ) -> Result<Answer> {
        if roster.issuer(authenticated).is_none() || roster.issuer(local.device_id()).is_none() {
            return Err(Error::Authority);
        }
        self.answer(
            local,
            authenticated,
            Scope::Own(roster.head().owner),
            Observation::Devices(roster.view()?),
        )
    }

    /// The caller resolves the stream from its own authenticated mapping and
    /// reads the continuous COMMITTED prefix for that sender. Never echo values
    /// supplied by the requester or reveal any other dialog.
    pub fn conversation(
        &self,
        local: &DeviceIdentity,
        authenticated: DeviceId,
        stream: Stream,
        saved: Prefix,
    ) -> Result<Answer> {
        self.answer(
            local,
            authenticated,
            Scope::Conversation(stream),
            Observation::Saved(saved),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn transfer<T: Serialize + serde::de::DeserializeOwned>(item: &T) -> Result<T> {
        Ok(postcard::from_bytes(&postcard::to_allocvec(item)?)?)
    }

    #[test]
    fn one_peer_can_detect_a_stale_sender_but_cannot_certify_global_freshness() -> Result<()> {
        use Comparison::*;
        let pc = DeviceIdentity::generate()?.device_id();
        let bob = DeviceIdentity::generate()?;
        let stream = Stream([2; 32]);
        let old = Prefix {
            through: 15,
            digest: [3; 32],
        };
        let later = Prefix {
            through: 18,
            digest: [4; 32],
        };
        let divergent = Prefix {
            through: 15,
            digest: [5; 32],
        };
        for (local, remote, result) in [
            (old, old, Matches),
            (old, later, Ahead),
            (later, old, Behind),
            (old, divergent, Conflict),
        ] {
            let (pending, query) = Pending::conversation(pc, bob.device_id(), stream, local)?;
            let answer = transfer(&query)?.conversation(&bob, pc, stream, remote)?;
            assert_eq!(pending.finish(Some(&transfer(&answer)?))?, result);
        }
        let (pending, _) = Pending::conversation(pc, bob.device_id(), stream, old)?;
        assert_eq!(pending.finish(None)?, Unknown);
        Ok(())
    }

    #[test]
    fn reply_cannot_cross_requests_streams_or_participants() -> Result<()> {
        let pc = DeviceIdentity::generate()?.device_id();
        let bob = DeviceIdentity::generate()?;
        let other = DeviceIdentity::generate()?;
        let stream = Stream([7; 32]);
        let saved = Prefix {
            through: 8,
            digest: [2; 32],
        };
        let (pending, q) = Pending::conversation(pc, bob.device_id(), stream, saved)?;
        assert!(Pending::conversation(pc, pc, stream, saved).is_err());
        assert!(q.conversation(&other, pc, stream, saved).is_err());
        assert!(
            q.conversation(&bob, other.device_id(), stream, saved)
                .is_err()
        );
        assert!(q.conversation(&bob, pc, Stream([3; 32]), saved).is_err());
        let mut reply = q.conversation(&bob, pc, stream, saved)?;
        let (new, _) = Pending::conversation(pc, bob.device_id(), stream, saved)?;
        assert!(new.finish(Some(&reply)).is_err());
        reply.observed = Observation::Saved(Prefix {
            through: 500,
            ..saved
        });
        assert!(pending.finish(Some(&reply)).is_err());
        Ok(())
    }

    #[test]
    fn own_devices_compare_grants_epochs_forks_and_peer_authority() -> Result<()> {
        let pc = DeviceIdentity::generate()?;
        let phone = DeviceIdentity::generate()?;
        let spare = DeviceIdentity::generate()?;
        let tablet = DeviceIdentity::generate()?;
        let (words, mut roster, _) = Roster::create(&pc)?;
        let add = |r: &mut Roster, d: &DeviceIdentity| -> Result<()> {
            let req = super::super::Request::new(r.head(), d, [2; 32])?;
            let grant = r.approve(&pc, req, [2; 32])?;
            r.admit(&grant)?;
            Ok(())
        };
        add(&mut roster, &phone)?;
        add(&mut roster, &spare)?;
        let ask = |local: &Roster, remote: &Roster| -> Result<Comparison> {
            let (pending, q) = Pending::own_device(local, pc.device_id(), phone.device_id())?;
            pending.finish(Some(&q.own_device(&phone, pc.device_id(), remote)?))
        };
        let old = roster.clone();
        add(&mut roster, &tablet)?;
        assert_eq!(ask(&old, &roster)?, Comparison::Reconcile);
        let mut fork = roster.clone();
        let revoke =
            |r: &mut Roster, id| -> Result<()> { r.advance(&r.revoke(&words, &pc, &[id].into())?) };
        let change = roster.revoke(&words, &pc, &[spare.device_id()].into())?;
        roster.advance(&change)?;
        revoke(&mut fork, tablet.device_id())?;
        assert_eq!(ask(&old, &roster)?, Comparison::Ahead);
        let (pending, query) = Pending::own_device(&old, pc.device_id(), phone.device_id())?;
        let answer = query.own_device(&phone, pc.device_id(), &roster)?;
        let (Comparison::Ahead, Observation::Devices(confirmed)) =
            pending.verify(&transfer(&answer)?)?
        else {
            return Err(Error::Binding);
        };
        let mut recovered = old.clone();
        assert!(recovered.catch_up(&[], &[], confirmed).is_err());
        recovered.catch_up(&[transfer(&change)?], &[], confirmed)?;
        assert_eq!(ask(&recovered, &roster)?, Comparison::Matches);
        assert_eq!(ask(&roster, &fork)?, Comparison::Conflict);
        revoke(&mut roster, phone.device_id())?;
        assert!(ask(&old, &roster).is_err());
        assert!(ask(&roster, &old).is_err());
        Ok(())
    }
}
