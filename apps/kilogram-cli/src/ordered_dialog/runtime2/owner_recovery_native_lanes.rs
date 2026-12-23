//! Reuse scoped membership and native setup after both durable rehearsal
//! votes. This step does not install a provider or publish a locator.
use super::{Current, NativeAuthority, *};
use crate::ordered_dialog::runtime2::owner_scoped::advance::{
    AdvanceApproval, LaneContribution, advance_permission_end, advance_permission_start,
    stage_native_lane,
};
use kilogram_protocol::{
    groups_v1,
    recovery_direct_v1::{ArchiveVote, Intent, NativeOpening, Review},
};
use serde::{Deserialize, Serialize};

fn offer_terms(review: &Review, expires: u64) -> Result<wire::ScopedOfferTerms> {
    Ok(wire::ScopedOfferTerms {
        request: review.request,
        scope: review.prior.scope,
        wire: review.prior.lanes,
        kind: wire::ScopedOfferKind::RecoveryNative {
            review: review.digest()?,
            previous_epochs: review.prior.epochs,
            previous_grants: review.prior.floors.map(|part| part.digest),
            next_grants: review.next.map(|part| part.digest),
        },
        displayed_name: None,
        expires,
    })
}

pub(in crate::ordered_dialog::runtime2) fn capture_rehearsal_pair(
    review: &Review,
    offers: [&wire::ScopedPairOffer; 2],
    expires: u64,
    wall: u64,
) -> Result<(wire::ScopedPairIntent, wire::ScopedPairBinding)> {
    let expected = offer_terms(review, expires)?;
    ensure!(
        offers.iter().all(|offer| offer.terms() == &expected),
        "Показанная подготовка изменилась"
    );
    Ok(wire::ScopedPairIntent::capture(offers, wall)?)
}

impl Owner2 {
    fn recovery_native_approval(
        &mut self,
        current: &Current,
        opening: &NativeOpening,
        offers: [&wire::ScopedPairOffer; 2],
    ) -> Result<AdvanceApproval> {
        let wall = opening.not_before;
        let (intent, pair) =
            capture_rehearsal_pair(&current.review.review, offers, opening.expires, wall)?;
        let role = current.basis.role.index() as u8;
        let root_path = self
            .recovery_root_dir
            .as_ref()
            .context("Корень подготовленной связи недоступен")?;
        let account = self.repository.account_profile()?;
        let root = AccountRootState::load(root_path)?;
        let cert = DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?;
        ensure!(
            root.account_id().as_bytes() == &account.account
                && cert.device_id() == self.device().device_id(),
            "Профиль подтверждения связи изменился"
        );
        let grant = pair
            .credential(role)?
            .scoped_grant()
            .cloned()
            .context("Неверное новое удостоверение")?;
        let other_entry = pair.credential(1 - role)?;
        let other = other_entry
            .scoped_grant()
            .context("Неверное удостоверение собеседника")?;
        let signer = LocalScopedDevice::resume(grant, &current.keys)?;
        let start = advance_permission_start(intent.expires);
        let end = advance_permission_end(intent.expires)?;
        let consent = |lane| -> Result<_> {
            let body = pair.consent_bytes(lane, start, end)?;
            Ok(signer.sign_consent(&root, &cert, &body)?.to_vec())
        };
        let membership = if role == 0 {
            Some([
                signer.membership(&root, &cert, other, intent.wire[0])?,
                signer.membership(&root, &cert, other, intent.wire[1])?,
            ])
        } else {
            None
        };
        let digest = intent.digest()?;
        let approval = signer.consent(intent, role, &pair, wall)?;
        Ok(AdvanceApproval {
            intent: digest,
            credential: approval,
            consent: [consent(0)?, consent(1)?],
            membership,
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(in crate::ordered_dialog::runtime2) struct NativeRound {
    pub own: [LaneContribution; 2],
    pub last_peer: [LaneContribution; 2],
    providers: [Option<Vec<u8>>; 2],
}

impl NativeRound {
    /// Once the peers have retained the same rehearsal opening, subsequent
    /// fresh authenticated control connections may replay only its old frame.
    fn take_step(
        &mut self,
        profile: &db::RuntimeProfile,
        pair: &db::ScopedPairPrepare,
        opening: &NativeOpening,
        specs: &[db::RuntimeContextSpec; 2],
        keys: &db::ScopedPairKeys,
        incoming: [LaneContribution; 2],
        wall: u64,
    ) -> Result<Option<[db::ScopedAdvanceLane; 2]>> {
        let mut next = self.clone();
        let mut staged = Vec::new();
        for (index, peer) in incoming.iter().enumerate() {
            let old = &next.last_peer[index];
            ensure!(
                [
                    (&old.hello, &peer.hello),
                    (&old.proof, &peer.proof),
                    (&old.control, &peer.control)
                ]
                .into_iter()
                .all(|(stored, supplied)| stored.is_empty() || stored == supplied),
                "Уже подтверждён другой шаг подготовки"
            );
            let (profile, head) =
                pair.recovery_native_basis(profile.incarnation, profile.claim, index)?;
            // The token is only the signed rehearsal reference inside the
            // native Hello. A later real signed locator uses its ordinary API.
            let token = groups_v1::digest(
                b"direct-recovery/1/prepared-locator-reference",
                &opening.digest()?,
            );
            let lane = stage_native_lane(
                (&profile, &head),
                &specs[index],
                keys,
                pair.intent.request,
                opening.endpoints,
                token,
                opening.exporter,
                &mut next.own[index],
                peer,
                &mut next.providers[index],
                wall,
            )?;
            staged.push(lane);
        }
        next.last_peer = incoming;
        *self = next;
        Ok(match staged.as_mut_slice() {
            [Some(_), Some(_)] => {
                let [Some(a), Some(b)]: [Option<db::ScopedAdvanceLane>; 2] = staged
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("Lane count changed"))?
                else {
                    anyhow::bail!("Two lanes are required")
                };
                Some([a, b])
            }
            _ => None,
        })
    }
}

// NativeOpening is produced and persisted only after both current scoped
// role proofs have authorized its original actual recovery exporter.

#[derive(Default, Serialize, Deserialize)]
struct NativeRoundState {
    offers: [Option<wire::ScopedPairOffer>; 2],
    approvals: [Option<AdvanceApproval>; 2],
    round: NativeRound,
    agreed: Option<[Id; 2]>,
    archive: Option<NativeArchive>,
}

#[derive(Serialize, Deserialize)]
struct NativeArchive {
    salt: Id,
    own: Signed<ArchiveVote>,
    peer: Option<Signed<ArchiveVote>>,
    intent: Option<Intent>,
    final_local: Option<FinalChoice>,
    final_peer: Option<FinalChoice>,
}

impl Drop for NativeArchive {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.salt.zeroize();
    }
}

impl NativeRoundState {
    fn read(checkpoint: &db::DirectNativeCheckpoint) -> Result<Self> {
        if checkpoint.round.is_empty() {
            return Ok(Self::default());
        }
        let (decoded, tail): (Self, _) = postcard::take_from_bytes(&checkpoint.round)?;
        ensure!(
            tail.is_empty() && decoded.agreed == checkpoint.agreed_epochs,
            "Сохранённое состояние подготовки изменилось"
        );
        Ok(decoded)
    }

    fn offers(&self) -> Result<[&wire::ScopedPairOffer; 2]> {
        let [a, b] = self.offers.each_ref().map(Option::as_ref);
        Ok([
            a.context("Первое приглашение подготовки недоступно")?,
            b.context("Второе приглашение подготовки недоступно")?,
        ])
    }

    fn approved(&self) -> Result<[&AdvanceApproval; 2]> {
        let [a, b] = self.approvals.each_ref().map(Option::as_ref);
        Ok([
            a.context("Первое подтверждение подготовки недоступно")?,
            b.context("Второе подтверждение подготовки недоступно")?,
        ])
    }
}

impl Owner2 {
    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2) fn read_native_rehearsal_epochs(
        &self,
        scope: db::RecoveryScope,
        wall: u64,
    ) -> Result<Option<[Id; 2]>> {
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            return Ok(None);
        };
        let Some(saved) = self.repository.direct_native_checkpoint(slot)? else {
            return Ok(None);
        };
        let current = self.current_native_rehearsal(scope, wall)?;
        ensure!(saved.opening.review == current.basis.review.digest()?);
        Ok(NativeRoundState::read(&saved)?.agreed)
    }

    fn native_round_state(
        &self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        turn: &StreamTurn,
    ) -> Result<(Current, db::DirectNativeCheckpoint, NativeRoundState)> {
        let current = self.exact_rehearsal_turn(auth, session, turn)?;
        let saved = self
            .repository
            .direct_native_checkpoint(current.slot)?
            .context("Сохранённая подготовка недоступна")?;
        ensure!(
            &saved.opening == opening && saved.approved.iter().all(Option::is_some),
            "Подготовка не подтверждена обоими устройствами"
        );
        let state = NativeRoundState::read(&saved)?;
        Ok((current, saved, state))
    }

    fn save_round_state(
        &mut self,
        auth: &NativeAuthority,
        current: &Current,
        mut checkpoint: db::DirectNativeCheckpoint,
        state: &NativeRoundState,
        turn: &StreamTurn,
    ) -> Result<()> {
        let next = Zeroizing::new(postcard::to_allocvec(state)?);
        let final_readout = final_choice::provisional_readout(current, state)?;
        if next.as_slice() == checkpoint.round && checkpoint.agreed_epochs == state.agreed
            && (final_readout.is_none() || checkpoint.final_readout == final_readout)
        {
            return Ok(());
        }
        let expected = Some(checkpoint.stamp()?);
        use zeroize::Zeroize;
        checkpoint.round.zeroize();
        checkpoint.round = next.to_vec();
        checkpoint.agreed_epochs = state.agreed;
        if final_readout.is_some() { checkpoint.final_readout = final_readout; }
        self.store_native_rehearsal(auth, current, expected, checkpoint, None, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn native_rehearsal_offer(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        turn: &StreamTurn,
    ) -> Result<wire::ScopedPairOffer> {
        let (current, checkpoint, mut state) =
            self.native_round_state(auth, session, opening, turn)?;
        let role = current.basis.role.index();
        if let Some(retained) = &state.offers[role] {
            return Ok(retained.clone());
        }
        let offer = wire::ScopedPairOffer::sign(
            offer_terms(&current.basis.review, opening.expires)?,
            &current.basis.grants[role],
            &current.keys.signing(),
            opening.not_before,
        )?;
        state.offers[role] = Some(offer.clone());
        self.save_round_state(auth, &current, checkpoint, &state, turn)?;
        Ok(offer)
    }

    pub(in crate::ordered_dialog::runtime2) fn native_rehearsal_approve_lanes(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        peer: wire::ScopedPairOffer,
        turn: &StreamTurn,
    ) -> Result<AdvanceApproval> {
        let (current, checkpoint, mut state) =
            self.native_round_state(auth, session, opening, turn)?;
        let role = current.basis.role.index();
        ensure!(
            state.offers[1 - role]
                .as_ref()
                .is_none_or(|old| old == &peer),
            "Приглашение собеседника изменилось"
        );
        if let Some(known) = &state.approvals[role] {
            ensure!(
                state.offers[1 - role].as_ref() == Some(&peer),
                "Сохранено другое приглашение"
            );
            return Ok(known.clone());
        }
        state.offers[1 - role] = Some(peer);
        let value = self.recovery_native_approval(&current, opening, state.offers()?)?;
        state.approvals[role] = Some(value.clone());
        self.save_round_state(auth, &current, checkpoint, &state, turn)?;
        Ok(value)
    }

    pub(in crate::ordered_dialog::runtime2) fn native_rehearsal_step(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        peer_approval: &AdvanceApproval,
        incoming: Option<[LaneContribution; 2]>,
        turn: &StreamTurn,
    ) -> Result<([LaneContribution; 2], Option<[Id; 2]>)> {
        let (current, checkpoint, mut state) =
            self.native_round_state(auth, session, opening, turn)?;
        let role = current.basis.role.index();
        ensure!(
            state.approvals[1 - role]
                .as_ref()
                .is_none_or(|old| old == peer_approval),
            "Подтверждение собеседника изменилось"
        );
        state.approvals[1 - role] = Some(peer_approval.clone());
        let (pair, specs) = recovery_native_pair(&current, opening, &state)?;
        let profile = self.repository.account_profile()?;
        let (profile, _) = pair.recovery_native_basis(profile.incarnation, profile.claim, 0)?;
        let incoming = incoming.unwrap_or_else(|| state.round.last_peer.clone());
        let completed = state.round.take_step(
            &profile,
            &pair,
            opening,
            &specs,
            &current.keys,
            incoming,
            current.wall,
        )?;
        let output = state.round.own.clone();
        let epochs = if let Some([a, b]) = completed {
            let first = handshake::selection_for_spec(&a.spec, &a.selection, None)?.e();
            let second = handshake::selection_for_spec(&b.spec, &b.selection, None)?.e();
            ensure!(
                first != second
                    && !current.basis.review.prior.epochs.contains(&first)
                    && !current.basis.review.prior.epochs.contains(&second),
                "Новые эпохи подготовки совпали с прежними"
            );
            Some([first, second])
        } else {
            None
        };
        self.save_round_state(auth, &current, checkpoint, &state, turn)?;
        Ok((output, epochs))
    }

    pub(in crate::ordered_dialog::runtime2) fn finish_native_rehearsal(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        peer_approval: &AdvanceApproval,
        last: [LaneContribution; 2],
        agreed: [Id; 2],
        turn: &StreamTurn,
    ) -> Result<()> {
        let (_, actual) =
            self.native_rehearsal_step(auth, session, opening, peer_approval, Some(last), turn)?;
        ensure!(actual == Some(agreed), "Подготовка новых эпох изменилась");
        let (current, checkpoint, mut state) =
            self.native_round_state(auth, session, opening, turn)?;
        ensure!(
            state.agreed.is_none_or(|old| old == agreed),
            "Сохранены другие новые эпохи"
        );
        state.agreed = Some(agreed);
        self.save_round_state(auth, &current, checkpoint, &state, turn)
    }

    pub(in crate::ordered_dialog::runtime2) fn native_archive_vote(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        turn: &StreamTurn,
    ) -> Result<Signed<ArchiveVote>> {
        let (current, checkpoint, mut state) =
            self.native_round_state(auth, session, opening, turn)?;
        let epochs = state.agreed.context("Новые линии ещё не подтверждены")?;
        let review = &current.basis.review;
        let role = current.basis.role;
        let mut revision = 1;
        let mut peer = None;
        if let Some(known) = &state.archive {
            let bound = self.repository.direct_history_commitment(
                current.slot,
                &review.prior,
                known.salt,
            )?;
            if known.own.data.bound == bound {
                return Ok(known.own.clone());
            }
            ensure!(known.final_local.is_none(), "Подтверждённая граница прежней истории изменилась");
            revision = known
                .own
                .data
                .revision
                .checked_add(1)
                .context("Версия старой истории исчерпана")?;
            peer = known.peer.clone();
        }
        let salt = shared_admin::random()?;
        let bound = self
            .repository
            .direct_history_commitment(current.slot, &review.prior, salt)?;
        let own = review.archive_vote(
            role,
            &current.basis.grants[role.index()],
            &current.keys.signing(),
            epochs,
            bound,
            revision,
        )?;
        state.archive = Some(NativeArchive {
            salt,
            own: own.clone(),
            peer,
            intent: None,
            final_local: None,
            final_peer: None,
        });
        self.save_round_state(auth, &current, checkpoint, &state, turn)?;
        Ok(own)
    }

    pub(in crate::ordered_dialog::runtime2) fn retain_native_archive_vote(
        &mut self,
        auth: &NativeAuthority,
        session: &Session,
        opening: &NativeOpening,
        sent: Signed<ArchiveVote>,
        peer: Signed<ArchiveVote>,
        turn: &StreamTurn,
    ) -> Result<()> {
        let (current, checkpoint, mut state) =
            self.native_round_state(auth, session, opening, turn)?;
        let epochs = state.agreed.context("Новые линии ещё не подтверждены")?;
        let archive = state
            .archive
            .as_mut()
            .context("Граница прежней истории недоступна")?;
        let review = &current.basis.review;
        let bound =
            self.repository
                .direct_history_commitment(current.slot, &review.prior, archive.salt)?;
        ensure!(
            archive.own == sent && archive.own.data.bound == bound,
            "Граница прежней истории изменилась"
        );
        ensure!(
            archive
                .peer
                .as_ref()
                .is_none_or(|old| old == &peer || old.data.revision < peer.data.revision),
            "Собеседник подтвердил другую версию истории"
        );
        ensure!(archive.final_local.is_none() || archive.peer.as_ref() == Some(&peer),
            "Собеседник изменил уже подтверждённую границу истории");
        let votes = if current.basis.role == Role::Coordinator {
            [&archive.own, &peer]
        } else {
            [&peer, &archive.own]
        };
        let intent = review.final_intent(
            current.basis.grants.each_ref(),
            votes,
            current.votes()?,
            epochs,
            current.wall,
        )?;
        archive.peer = Some(peer);
        archive.intent = Some(intent);
        self.save_round_state(auth, &current, checkpoint, &state, turn)
    }

    #[cfg(test)]
    pub(in crate::ordered_dialog::runtime2) fn native_final_intent(
        &self,
        scope: db::RecoveryScope,
        wall: u64,
    ) -> Result<Option<Intent>> {
        let db::RecoveryScope::Direct { slot, .. } = scope else {
            return Ok(None);
        };
        let Some(saved) = self.repository.direct_native_checkpoint(slot)? else {
            return Ok(None);
        };
        let current = self.current_native_rehearsal(scope, wall)?;
        ensure!(saved.opening.review == current.basis.review.digest()?);
        let state = NativeRoundState::read(&saved)?;
        if let Some(archive) = &state.archive
            && self.repository.direct_history_commitment(
                slot,
                &current.basis.review.prior,
                archive.salt,
            )? == archive.own.data.bound
        {
            return Ok(archive.intent.clone());
        }
        Ok(None)
    }
}

fn recovery_native_pair(
    current: &Current,
    opening: &NativeOpening,
    state: &NativeRoundState,
) -> Result<(db::ScopedPairPrepare, [db::RuntimeContextSpec; 2])> {
    let role = current.basis.role.index();
    let (intent, verified) = capture_rehearsal_pair(
        &current.basis.review,
        state.offers()?,
        opening.expires,
        opening.not_before,
    )?;
    let approvals = state.approved()?;
    let mut specs = AdvanceApproval::assemble(approvals, &intent, &verified)?;
    for spec in &mut specs {
        spec.role = role as u8;
    }
    let retained = match current.source.ready.proof.target() {
        kilogram_state::PreparationTarget::Legacy(row)
        | kilogram_state::PreparationTarget::Scoped(row) => row,
    };
    let pair = db::ScopedPairPrepare {
        slot: current.slot,
        card: retained.card,
        local_role: role as u8,
        intent,
        grants: [
            current.basis.grants[0].encode()?,
            current.basis.grants[1].encode()?,
        ],
        approvals: approvals.map(|approval| approval.credential.clone()),
        cutover: None,
    };
    Ok((pair, specs))
}

#[path = "owner_recovery_final_choice.rs"]
mod final_choice;
pub(in crate::ordered_dialog::runtime2) use final_choice::FinalChoice;
