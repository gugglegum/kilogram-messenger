use super::*;
use super::lane::advance_lane;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdvanceEndorsements {
    pub authority: Vec<u8>,
    pub successor: Vec<u8>,
    pub peer: Vec<u8>,
}

impl AdvanceEndorsements {
    fn signatures(&self) -> Result<Option<[[u8; 64]; 3]>> {
        ensure!([&self.authority, &self.peer, &self.successor].into_iter()
            .all(|value| matches!(value.len(), 0 | 64)), "Неверная подпись смены устройства");
        if self.authority.is_empty() || self.peer.is_empty() || self.successor.is_empty() {
            return Ok(None);
        }
        Ok(Some([self.authority.as_slice().try_into()?, self.peer.as_slice().try_into()?, self.successor.as_slice().try_into()?]))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AdvanceDraftBasis {
    pub prepared: PreparedAdvanceOffer,
    pub counterpart: wire::ScopedPairOffer,
    pub approvals: [AdvanceApproval; 2],
}

impl AdvanceDraftBasis {
    fn confirm(&self, before: &db::ScopedAdvanceBasis, wall: u64) -> Result<(wire::ScopedPairIntent, wire::ScopedPairBinding, [db::RuntimeContextSpec; 2], u8)> {
        let own = wire::ScopedPairOffer::decode(&self.prepared.offer)?;
        let (intent, pair) = wire::ScopedPairIntent::capture([&own, &self.counterpart], wall)?;
        let wire::ScopedOfferKind::Advance { advancing_role, .. } = &own.terms().kind else {
            anyhow::bail!("Выбрано приглашение другого типа");
        };
        ensure!(own.terms().kind == before.offer_kind(*advancing_role)? && intent.scope == before.scope
            && intent.wire == before.wire && intent.offers[usize::from(before.local_role)] == own.digest()?,
            "Показанная смена устройства изменилась");
        let mut specs = AdvanceApproval::assemble(self.approvals.each_ref(), &intent, &pair)?;
        for spec in &mut specs { spec.role = before.local_role; }
        Ok((intent, pair, specs, *advancing_role))
    }
}

#[derive(Serialize, Deserialize)]
struct ProtectedAdvanceStep {
    request: [u8; 16],
    intent: Id,
    account: Id,
    account_claim: Id,
    target: db::contacts::ContextRef,
    binding: Id,
    endpoints: [Id; 2],
    providers: [Option<Vec<u8>>; 2],
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AdvanceRound {
    pub lanes: [LaneContribution; 2],
    pub endorsements: AdvanceEndorsements,
}

#[derive(Serialize)]
pub(in crate::ordered_dialog::runtime2) struct AdvanceRoundResult {
    pub own: AdvanceRound,
    pub protected: Vec<u8>,
    pub staged: bool,
}

impl Owner2 {
    /// Performs one bounded step of the private, explicitly approved control
    /// exchange. The caller durably saves the returned local checkpoint and
    /// public contribution before emitting a frame to the counterpart.
    pub(in crate::ordered_dialog::runtime2) fn advance_round(
        &mut self,
        root_dir: &std::path::Path,
        target: db::contacts::ContextRef,
        draft: &AdvanceDraftBasis,
        exchange: [Id; 2],
        binding: Id,
        locators: [Id; 2],
        own: AdvanceRound,
        remote: &AdvanceRound,
        checkpoint: &[u8],
        continuation: Option<&AdvanceReady>,
    ) -> Result<AdvanceRoundResult> {
        const PRIVATE_LIMIT: usize = 96 * 1024;
        let mut own = own;
        ensure!(checkpoint.len() <= PRIVATE_LIMIT && !locators.contains(&[0; 32]) && binding != [0; 32],
            "Недопустимый этап смены устройства");
        let basis = self.repository.scoped_advance_basis(target)?;
        let account = self.repository.account_profile()?;
        let wall = now()?;
        ensure!(wall >= account.wall_high_water && !self.stop.load(Ordering::Acquire), "Подтверждение устройства недоступно");
        let current = wire::ScopedPairOffer::decode(&draft.prepared.offer)?;
        let late = wall >= current.terms().expires;
        if late {
            ensure!(continuation.is_some() && !checkpoint.is_empty()
                && own.lanes.iter().all(|lane| !lane.hello.is_empty() && !lane.proof.is_empty() && !lane.control.is_empty())
                && !own.endorsements.authority.is_empty() && !own.endorsements.successor.is_empty(),
                "Срок новой смены устройства истёк");
        }
        let approved_wall = if late { current.terms().expires.checked_sub(1).context("Срок смены устройства")? } else { wall };
        let (intent, pair, specs, advancing_role) = draft.confirm(&basis, approved_wall)?;
        ensure!(!late || basis.local_role == advancing_role, "Другая сохранённая смена устройства");
        let mut protected = if checkpoint.is_empty() {
            ensure!(own.lanes.iter().all(|lane| lane == &LaneContribution::default())
                && own.endorsements == AdvanceEndorsements::default(), "Сохранённая подготовка устройства недоступна");
            ProtectedAdvanceStep { request: intent.request, intent: intent.digest()?, account: account.account,
                account_claim: account.claim, target, binding, endpoints: exchange, providers: [None, None] }
        } else {
            let raw = unprotect_pair(checkpoint)?;
            let (protected, rest): (ProtectedAdvanceStep, &[u8]) = postcard::take_from_bytes(&raw)?;
            ensure!(rest.is_empty() && protected.request == intent.request && protected.intent == intent.digest()?
                && protected.account == account.account && protected.account_claim == account.claim
                && protected.target == target && protected.binding == binding && protected.endpoints == exchange,
                "Сохранена подготовка другого устройства");
            protected
        };
        let keys = LocalScopedDevice::open_offer_keys(account.account, account.claim, &current, &draft.prepared.sealed)?.keys();
        let mut lanes = Vec::new();
        let context = self.repository.resolve_context(target)?.ordinal();
        for (index, spec) in specs.iter().enumerate() {
            let old = self.snapshot(context.checked_add(index as u8).context("Вторая переписка недоступна")?)?;
            lanes.push(advance_lane(&old, spec, &keys, intent.request, exchange, locators[index], binding,
                &mut own.lanes[index], &remote.lanes[index], &mut protected.providers[index], approved_wall)?);
        }
        let mut staged = false;
        if let [Some(a), Some(b)] = lanes.as_slice() {
            let epochs = [a, b].map(|lane| handshake::selection_for_spec(&lane.spec, &lane.selection, None).map(|selection| selection.e()));
            let [a_epoch, b_epoch] = epochs;
            let before = basis.grants.each_ref().map(|bytes| kilogram_identity::ScopedGrant::decode(bytes));
            let [before_a, before_b] = before;
            let before = [before_a?, before_b?];
            let [after_a, after_b] = [pair.credential(0)?, pair.credential(1)?];
            let after = [after_a.scoped_grant().context("Новое устройство")?, after_b.scoped_grant().context("Новое устройство")?];
            let claim = kilogram_identity::ScopedAdvanceClaim {
                scope: basis.scope, wire: basis.wire, role: advancing_role,
                previous_grants: before.each_ref().map(|grant| grant.floor().digest),
                next_grants: after.map(|grant| grant.floor().digest), previous_epochs: basis.epochs,
                next_epochs: [a_epoch?, b_epoch?], frontier: basis.frontier,
                permissions: [wire::ParsedConsent2::parse(&a.spec.consent)?.reference(), wire::ParsedConsent2::parse(&b.spec.consent)?.reference()],
                request: intent.request, not_before: advance_permission_start(intent.expires), expires: intent.expires,
            };
            use kilogram_identity::ScopedAuthorityAdvance as Advance;
            let signed = if basis.local_role == advancing_role {
                ensure!(remote.endorsements.authority.is_empty() && remote.endorsements.successor.is_empty(),
                    "Ответ подписан другой ролью");
                if !late {
                    let root = AccountRootState::load(root_dir)?;
                    let cert = DeviceCertificate::decode_and_verify(&account.enrollment.certificate)?;
                    ensure!(root.account_id().as_bytes() == &account.account && cert.device_id() == self.device().device_id(),
                        "Профиль подтверждения устройства изменился");
                    own.endorsements.authority = root.authorize_scoped_advance(&cert, &keys.authority_nonce()?,
                        &claim, before.each_ref(), after, wall)?.to_vec();
                    own.endorsements.successor = Advance::prove_successor(&claim, before.each_ref(), after, &keys.signing(), wall)?.to_vec();
                }
                AdvanceEndorsements { peer: remote.endorsements.peer.clone(), ..own.endorsements.clone() }
            } else {
                ensure!(remote.endorsements.peer.is_empty(), "Ответ подписан другой ролью");
                if remote.endorsements.authority.is_empty() { AdvanceEndorsements::default() }
                else {
                    let signature = remote.endorsements.authority.as_slice().try_into()?;
                    own.endorsements.peer = Advance::approve_as_peer(&claim, signature, before.each_ref(), after, &keys.signing(), wall)?.to_vec();
                    AdvanceEndorsements { peer: own.endorsements.peer.clone(), ..remote.endorsements.clone() }
                }
            };
            if let Some([authority, peer, successor]) = signed.signatures()? {
                let authorization = Advance::assemble(claim, authority, peer, successor, before.each_ref(), after, approved_wall)?;
                let previous = self.repository.pending_scoped_advance(target)?;
                let stage = db::ScopedAdvanceStage { target, authorization, lanes: [a.clone(), b.clone()],
                    local_keys: keys, wall: previous.as_ref().map_or(approved_wall, |stage| stage.wall) };
                if late {
                    self.store_scoped_advance(stage, continuation)?;
                } else {
                    self.stage_scoped_advance(stage)?;
                }
                staged = true;
            }
        }
        let raw = Zeroizing::new(postcard::to_allocvec(&protected)?);
        let protected = protect_pair(&raw)?;
        ensure!(protected.len() <= PRIVATE_LIMIT, "Превышен размер подготовки устройства");
        Ok(AdvanceRoundResult { own, protected, staged })
    }
}
