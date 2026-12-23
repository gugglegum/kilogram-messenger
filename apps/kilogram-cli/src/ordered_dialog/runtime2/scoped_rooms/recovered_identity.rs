//! Version-two proof used only after an authorized and committed creator cutover.
//! Old invitations and old room snapshots still use the ordinary proof shape.
use super::*;
use kilogram_protocol::recovery_room_v1 as recovery;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) enum MemberProof {
    Ordinary(scoped::ScopedLeafProof),
    Confirmed(Box<ConfirmedMember>),
    Resumed(Box<ResumedMember>),
    Returned(Box<ReturnedMember>),
    Admitted(Box<super::admitted::AdmittedMember>),
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct ConfirmedMember {
    prior: db::groups::RecoveryPolicyProof,
    certificate: recovery::ConfirmedCreatorLeaf,
    transition: db::groups::CreatorReplacement,
}

impl ConfirmedMember {
    pub(in crate::ordered_dialog::runtime2) fn from_durable(
        prior: db::groups::RecoveryPolicyProof,
        certificate: recovery::ConfirmedCreatorLeaf,
        record: &db::groups::Record,
    ) -> Result<Self> {
        let transition = record
            .creator_history
            .transition_to(certificate.decision.data.stage.head)
            .context("Решение о создателе ещё не сохранено")?;
        let value = Self {
            prior,
            certificate,
            transition,
        };
        value.check_record(record)?;
        value.verify(record.kind()?, record.id(), record.creator())?;
        Ok(value)
    }

    fn check_record(&self, record: &db::groups::Record) -> Result<()> {
        ensure!(
            record.id() == self.prior.policy.data.room
                && record.creator_history.transition_to(self.transition.child)
                    == Some(self.transition)
                && self.transition.after == self.certificate.proof.leaf().data.peer,
            "Сохранённое решение о создателе изменилось"
        );
        Ok(())
    }

    fn checked_prior(
        &self,
        kind: Kind,
        room: group::Id,
        creator: group::Peer,
    ) -> Result<recovery::VerifiedPolicy> {
        let pinned = &self.prior.policy.data;
        ensure!(
            pinned.room == room
                && pinned.kind
                    == match kind {
                        Kind::Group => recovery::Kind::Group,
                        Kind::Channel => recovery::Kind::Channel,
                    }
                && pinned.head == self.transition.parent
                && self.transition.after == creator
                && self.certificate.proof.leaf().data.peer == creator,
            "Новая роль больше не подтверждена"
        );
        let previous = pinned
            .members
            .iter()
            .find(|row| row.leaf == pinned.creator)
            .context("Предыдущее участие недоступно")?;
        ensure!(
            previous.device == self.transition.before.device
                && previous.floor.digest == self.transition.before.certificate
                && previous.floor.authority.as_bytes() == &self.transition.before.account,
            "Предыдущий создатель изменился"
        );
        Ok(recovery::Policy::verify(
            &self.prior.policy,
            &self.prior.receipts,
            &pinned.members,
            pinned.creator,
            pinned.roster,
        )?)
    }

    fn verify(
        &self,
        kind: Kind,
        room: group::Id,
        creator: group::Peer,
    ) -> Result<kilogram_identity::VerifiedScopedGrant> {
        let prior = self.checked_prior(kind, room, creator)?;
        Ok(self.certificate.check(
            &prior,
            self.transition.parent,
            self.prior.policy.data.roster,
            self.transition.child,
            self.transition.decision,
        )?)
    }

    fn carrier_leaf(
        &self,
        kind: Kind,
        room: group::Id,
        creator: group::Peer,
    ) -> Result<scoped::CarrierLeaf<'_>> {
        let prior = self.checked_prior(kind, room, creator)?;
        Ok(self.certificate.carrier_leaf(
            &prior,
            self.transition.parent,
            self.prior.policy.data.roster,
            self.transition.child,
            self.transition.decision,
        )?)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct ResumedMember {
    prior: db::groups::RecoveryPolicyProof,
    certificate: recovery::ResumeCertificate,
}

impl ResumedMember {
    pub(in crate::ordered_dialog::runtime2) fn from_durable(
        prior: db::groups::RecoveryPolicyProof, certificate: recovery::ResumeCertificate,
        record: &db::groups::Record,
    ) -> Result<Self> {
        let value = Self { prior, certificate };
        value.check_record(record)?;
        value.verify(record.kind()?, record.id(), record.creator())?;
        Ok(value)
    }

    fn checked_prior(&self) -> Result<recovery::VerifiedPolicy> {
        let body = &self.prior.policy.data;
        Ok(recovery::Policy::verify(&self.prior.policy, &self.prior.receipts,
            &body.members, body.creator, body.roster)?)
    }

    fn check_record(&self, record: &db::groups::Record) -> Result<()> {
        let certificate = &self.certificate;
        let creator = record.creator_history.transition_to(certificate.prior.holder_stage.data.head)
            .context("Смена издателя больше не подтверждена")?;
        ensure!(record.id() == certificate.request.room && record.kind()? == Kind::Channel
            && creator.parent == certificate.prior.intent.data.parent
            && creator.after == certificate.prior.proof.leaf().data.peer
            && creator.decision == certificate.request.prior_decision
            && record.head.epoch >= certificate.stage.head.epoch
            && (record.head.epoch != certificate.stage.head.epoch || record.head == certificate.stage.head),
            "Сохранённое решение о возвращении читателя изменилось");
        Ok(())
    }

    fn verify(&self, kind: Kind, room: group::Id, creator: group::Peer) -> Result<kilogram_identity::VerifiedScopedGrant> {
        ensure!(kind == Kind::Channel && self.certificate.request.room == room);
        let policy = self.checked_prior()?;
        self.certificate.checked(&policy)?;
        kind.check_leaf(room, creator, self.certificate.replacement.leaf())?;
        ensure!(self.certificate.replacement.leaf().data.peer != creator);
        Ok(kilogram_identity::ScopedGrant::decode(self.certificate.replacement.grant())?)
    }

    fn carrier_leaf(&self, kind: Kind, room: group::Id, creator: group::Peer) -> Result<scoped::CarrierLeaf<'_>> {
        ensure!(kind == Kind::Channel && self.certificate.request.room == room);
        Ok(self.certificate.carrier_leaf(&self.checked_prior()?, creator)?)
    }
}

impl MemberProof {
    pub(in crate::ordered_dialog::runtime2) fn leaf(&self) -> &group::Signed<group::Leaf> {
        match self {
            Self::Ordinary(proof) => proof.leaf(),
            Self::Confirmed(proof) => proof.certificate.proof.leaf(),
            Self::Resumed(proof) => proof.certificate.replacement.leaf(),
            Self::Returned(proof) => proof.leaf(),
            Self::Admitted(proof) => proof.leaf(),
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn verify(
        &self,
        kind: Kind,
        room: group::Id,
        creator: group::Peer,
    ) -> Result<kilogram_identity::VerifiedScopedGrant> {
        match self {
            Self::Ordinary(proof) => Ok(proof.verify(kind, room, creator)?),
            Self::Confirmed(proof) => proof.verify(kind, room, creator),
            Self::Resumed(proof) => proof.verify(kind, room, creator),
            Self::Returned(proof) => proof.verify(kind, room, creator),
            Self::Admitted(proof) => proof.verify(kind, room, creator),
        }
    }

    pub(in crate::ordered_dialog::runtime2) fn carrier_leaf(
        &self,
        kind: Kind,
        room: group::Id,
        creator: group::Peer,
    ) -> Result<scoped::CarrierLeaf<'_>> {
        match self {
            Self::Ordinary(proof) => Ok(proof.carrier_leaf(kind, room, creator)?),
            Self::Confirmed(proof) => proof.carrier_leaf(kind, room, creator),
            Self::Resumed(proof) => proof.carrier_leaf(kind, room, creator),
            Self::Returned(proof) => proof.carrier_leaf(kind, room, creator),
            Self::Admitted(proof) => proof.carrier_leaf(kind, room, creator),
        }
    }

    pub(super) fn check_record(&self, record: &db::groups::Record) -> Result<()> {
        match self {
            Self::Ordinary(_) => Ok(()),
            Self::Confirmed(proof) => proof.check_record(record),
            Self::Resumed(proof) => proof.check_record(record),
            Self::Returned(proof) => proof.check_record(record),
            Self::Admitted(proof) => proof.check_record(record),
        }
    }
}

impl MemberProof {
    pub(super) fn as_ordinary(&self) -> Result<&scoped::ScopedLeafProof> {
        match self {
            Self::Ordinary(proof) => Ok(proof),
            Self::Confirmed(_) | Self::Resumed(_) | Self::Returned(_) | Self::Admitted(_) => anyhow::bail!("Для восстановленного участия требуется подтверждённая версия приглашения"),
        }
    }
}
