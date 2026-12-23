//! Fresh point admission on the private recovery directions. A route and a
//! newer signed scoped grant are inputs to this check, not an ordinary lease.
use super::*;
use crate::groups_v1::Limited;
use kilogram_identity::{MAX_SCOPED_GRANT_BYTES, ScopedGrant};

const HELLO: &[u8] = b"direct-recovery/1/proposal-handshake";
const HOLDER: &[u8] = b"direct-recovery/1/proposal-holder";

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProposeHello {
    pub pair: Id,
    pub request: RequestId,
    pub generation: u64,
    pub role: Role,
    pub challenge: Id,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProposalHolder {
    pub grant: Limited<u8, MAX_SCOPED_GRANT_BYTES>,
    pub session: Signed<(Session, ScopedAuthorityFloor)>,
}

impl ProposeHello {
    pub fn subject(&self, before: &Predecessor, role: Role) -> Result<Subject> {
        before.validate()?;
        if self.pair != before.pair
            || self.request == [0; 16]
            || self.challenge == [0; 32]
            || before.generation.checked_add(1) != Some(self.generation)
        {
            return Err(Error::Binding);
        }
        Ok(Subject {
            request: self.request,
            intent: wire::digest(
                HELLO,
                &wire::encode(&(before, self.request, self.role), CONTROL_CAP)?,
            ),
            generation: self.generation,
            role,
        })
    }

    fn check_session(&self, before: &Predecessor, session: &Session, role: Role) -> Result<()> {
        if session.subject != self.subject(before, role)?
            || session.action != Action::Propose
            || session.challenges[self.role.index()] != self.challenge
            || session.exporter == [0; 32]
            || !distinct(session.challenges)
            || !distinct(session.endpoints)
        {
            return Err(Error::Binding);
        }
        Ok(())
    }

    pub fn prove_holder(
        &self,
        before: &Predecessor,
        session: Session,
        grant: &VerifiedScopedGrant,
        signer: &DeviceIdentity,
        minimum: ScopedAuthorityFloor,
    ) -> Result<ProposalHolder> {
        let role = session.subject.role;
        self.check_session(before, &session, role)?;
        let retained = before.floors[role.index()];
        let device = validate_floor(grant, retained, minimum, role == self.role)?;
        if signer.device_id().as_bytes() != &device {
            return Err(Error::Binding);
        }
        Ok(ProposalHolder {
            grant: Limited::new(grant.encode().map_err(|_| Error::Binding)?)?,
            session: Signed::new(signer, HOLDER, (session, grant.floor()), CONTROL_CAP)?,
        })
    }

    pub fn verify_holder(
        &self,
        before: &Predecessor,
        expected: &Session,
        holder: &ProposalHolder,
        minimum: ScopedAuthorityFloor,
    ) -> Result<VerifiedScopedGrant> {
        let role = expected.subject.role;
        self.check_session(before, expected, role)?;
        let grant = ScopedGrant::decode(&holder.grant).map_err(|_| Error::Binding)?;
        let device = validate_floor(
            &grant,
            before.floors[role.index()],
            minimum,
            role == self.role,
        )?;
        if &holder.session.data.0 != expected || holder.session.data.1 != grant.floor() {
            return Err(Error::Binding);
        }
        holder.session.verify(device, HOLDER, CONTROL_CAP)?;
        Ok(grant)
    }
}

fn validate_floor(
    grant: &VerifiedScopedGrant,
    retained: ScopedAuthorityFloor,
    minimum: ScopedAuthorityFloor,
    require_new: bool,
) -> Result<Id> {
    if minimum.scope != retained.scope
        || minimum.authority != retained.authority
        || minimum.revision < retained.revision
        || (minimum.revision == retained.revision && minimum.digest != retained.digest)
        || (require_new && grant.floor().revision <= retained.revision)
    {
        return Err(Error::Binding);
    }
    grant.check_floor(minimum).map_err(|_| Error::Binding)?;
    let credential = grant.active_credential().map_err(|_| Error::Binding)?.0;
    Ok(*credential.device_id().as_bytes())
}
