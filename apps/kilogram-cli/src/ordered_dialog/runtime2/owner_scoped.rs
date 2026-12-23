use super::{owner::Owner2, *};
use kilogram_identity::{
    AccountRootState, DeviceCertificate, DeviceEncryptionIdentity, DeviceIdentity,
    ScopedAuthorityNonce, VerifiedScopedGrant,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use zeroize::Zeroizing;

pub(crate) mod advance;

const SEALED_PAIR_CAP: usize = 4096;

#[derive(Serialize, Deserialize)]
struct LocalPairSecrets {
    version: u8,
    account: Id,
    claim: Id,
    slot: u8,
    card: Id,
    intent: Id,
    keys: db::ScopedPairKeys,
}

#[derive(Serialize, Deserialize)]
struct LocalOfferSecrets {
    account: Id,
    claim: Id,
    offer: Id,
    keys: db::ScopedPairKeys,
}

pub(crate) struct LocalScopedDevice {
    grant: VerifiedScopedGrant,
    nonce: ScopedAuthorityNonce,
    signing: DeviceIdentity,
    encryption: DeviceEncryptionIdentity,
}

impl LocalScopedDevice {
    pub(crate) fn issue(
        root: &AccountRootState,
        local_device: &DeviceCertificate,
        scope: wire::ScopedIdentityScope,
    ) -> Result<Self> {
        let signing = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let nonce = ScopedAuthorityNonce::generate()?;
        let grant = root.prepare_scoped_grant(
            local_device,
            scope,
            &nonce,
            1,
            Some((signing.device_id(), encryption.public_key())),
        )?;
        Ok(Self {
            grant,
            nonce,
            signing,
            encryption,
        })
    }

    pub(crate) fn resume(grant: VerifiedScopedGrant, keys: &db::ScopedPairKeys) -> Result<Self> {
        let (certificate, _) = grant.active_credential()?;
        let signing = keys.signing();
        let encryption = keys.encryption();
        ensure!(certificate.device_id() == signing.device_id()
            && certificate.encryption_public_key() == encryption.public_key(),
            "Ключи не соответствуют текущему контекстному устройству");
        Ok(Self { grant, nonce: keys.authority_nonce()?, signing, encryption })
    }

    pub(crate) fn successor(
        &self,
        root: &AccountRootState,
        local_device: &DeviceCertificate,
        known_revision: u64,
    ) -> Result<Self> {
        let old = self.grant.floor();
        ensure!(old.scope.purpose == wire::ScopedPurpose::Direct && known_revision >= old.revision,
            "Смена устройства относится к другой переписке");
        let signing = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let revision = known_revision.checked_add(1).context("Версия устройства исчерпана")?;
        let nonce = ScopedAuthorityNonce::from_protected_bytes(Zeroizing::new(*self.nonce.protected_bytes()))?;
        let grant = root.prepare_scoped_grant(local_device, old.scope, &nonce, revision,
            Some((signing.device_id(), encryption.public_key())))?;
        grant.check_pin(old.scope, old.authority)?;
        Ok(Self { grant, nonce, signing, encryption })
    }

    pub(in crate::ordered_dialog::runtime2) fn recover_from_descriptor(
        root: &AccountRootState,
        local_device: &DeviceCertificate,
        descriptor: &kilogram_state::ScopedRecoveryDescriptor,
        prior: kilogram_identity::ScopedAuthorityFloor,
        known: kilogram_identity::ScopedAuthorityFloor,
    ) -> Result<Self> {
        ensure!(
            !descriptor.inactive
                && descriptor.scope == prior.scope
                && &descriptor.authority == prior.authority.as_bytes()
                && descriptor.device_revision == prior.revision
                && known.scope == prior.scope
                && known.authority == prior.authority
                && (known.revision > prior.revision || known == prior),
            "Преемственность контекстного удостоверения пока недоступна"
        );
        let revision = known.revision.checked_add(1).context("Версия устройства исчерпана")?;
        let nonce = ScopedAuthorityNonce::from_protected_bytes(
            Zeroizing::new(descriptor.derivation_nonce),
        )?;
        ensure!(root.scoped_authority_id(prior.scope, &nonce)? == prior.authority,
            "Комплект относится к другой контекстной власти");
        let signing = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let grant = root.prepare_scoped_grant(
            local_device,
            prior.scope,
            &nonce,
            revision,
            Some((signing.device_id(), encryption.public_key())),
        )?;
        grant.check_floor(known)?;
        Ok(Self { grant, nonce, signing, encryption })
    }

    pub(crate) fn keys(&self) -> db::ScopedPairKeys {
        db::ScopedPairKeys::from_devices(&self.signing, &self.encryption, *self.nonce.protected_bytes())
    }

    pub(crate) fn grant(&self) -> &VerifiedScopedGrant {
        &self.grant
    }

    pub(super) fn room_keys(&self) -> Result<super::scoped_rooms::LocalKeys> {
        ensure!(self.grant.floor().scope.purpose != wire::ScopedPurpose::Direct, "A Direct device cannot be used for a room");
        Ok(super::scoped_rooms::LocalKeys::new(&self.signing, &self.nonce))
    }

    pub(crate) fn offer(
        &self,
        terms: wire::ScopedOfferTerms,
        wall: u64,
    ) -> Result<wire::ScopedPairOffer> {
        Ok(wire::ScopedPairOffer::sign(
            terms,
            &self.grant,
            &self.signing,
            wall,
        )?)
    }

    pub(crate) fn protect_offer_keys(&self, account: Id, claim: Id, offer: &wire::ScopedPairOffer) -> Result<Vec<u8>> {
        ensure!(offer.terms().scope == self.grant.floor().scope, "Scoped offer key target changed");
        let data = LocalOfferSecrets {
            account, claim, offer: offer.digest()?,
            keys: db::ScopedPairKeys::from_devices(&self.signing, &self.encryption, *self.nonce.protected_bytes()),
        };
        protect_pair(&Zeroizing::new(postcard::to_allocvec(&data)?))
    }

    pub(crate) fn open_offer_keys(
        account: Id, claim: Id, offer: &wire::ScopedPairOffer, sealed: &[u8],
    ) -> Result<Self> {
        ensure!(!sealed.is_empty() && sealed.len() <= SEALED_PAIR_CAP, "Scoped offer key envelope length");
        let plaintext = unprotect_pair(sealed)?;
        let stored: LocalOfferSecrets = postcard::from_bytes(&plaintext)?;
        let grant = offer.verify(offer.terms().expires.saturating_sub(1))?;
        let (device, _) = grant.active_credential()?;
        let signing = stored.keys.signing();
        let encryption = stored.keys.encryption();
        ensure!(stored.account == account && stored.claim == claim && stored.offer == offer.digest()?
            && device.device_id() == signing.device_id()
            && device.encryption_public_key() == encryption.public_key(), "Scoped offer key envelope binding");
        Ok(Self { grant, nonce: stored.keys.authority_nonce()?, signing, encryption })
    }

    pub(crate) fn consent(
        &self,
        intent: wire::ScopedPairIntent,
        role: u8,
        binding: &wire::ScopedPairBinding,
        wall: u64,
    ) -> Result<wire::ScopedPairConsent> {
        Ok(wire::ScopedPairConsent::prepare(
            intent,
            role,
            binding,
            &self.signing,
            wall,
        )?)
    }

    pub(crate) fn sign_consent(
        &self,
        root: &AccountRootState,
        local_device: &DeviceCertificate,
        body: &[u8],
    ) -> Result<[u8; 64]> {
        Ok(root.sign_scoped_context_consent(local_device, &self.grant, &self.nonce, body)?)
    }

    pub(crate) fn membership(
        &self,
        root: &AccountRootState,
        local_device: &DeviceCertificate,
        peer: &VerifiedScopedGrant,
        context: Id,
    ) -> Result<Vec<u8>> {
        Ok(root
            .sign_scoped_context_membership(
                local_device,
                [&self.grant, peer],
                &self.nonce,
                context,
            )?
            .encode()?)
    }

    pub(crate) fn protect_owner_keys(
        &self,
        account: Id,
        claim: Id,
        preparation: &db::ScopedPairPrepare,
    ) -> Result<Vec<u8>> {
        let binding = preparation.binding()?;
        let expected = binding.credential(preparation.local_role)?;
        ensure!(
            expected.certificate().device_id() == self.signing.device_id()
                && expected.scoped_grant().map(|grant| grant.floor()) == Some(self.grant.floor()),
            "Scoped key envelope role changed"
        );
        let keys = db::ScopedPairKeys::from_devices(
            &self.signing,
            &self.encryption,
            *self.nonce.protected_bytes(),
        );
        let raw = Zeroizing::new(postcard::to_allocvec(&LocalPairSecrets {
            version: 1,
            account,
            claim,
            slot: preparation.slot,
            card: preparation.card,
            intent: preparation.intent.digest()?,
            keys,
        })?);
        protect_pair(&raw)
    }

    #[cfg(test)]
    pub(crate) fn revoked_grant(
        &self,
        root: &AccountRootState,
        device: &DeviceCertificate,
    ) -> Result<Vec<u8>> {
        Ok(root
            .prepare_scoped_grant(device, self.grant.floor().scope, &self.nonce, 2, None)?
            .encode()?)
    }
}

pub(super) fn protect_pair(raw: &[u8]) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        Ok(stellar_agent_windows_identity::dpapi_protect(raw)?)
    }
    #[cfg(not(windows))]
    {
        let _ = raw;
        anyhow::bail!("Scoped key import requires local protected storage")
    }
}

pub(super) fn unprotect_pair(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    #[cfg(windows)]
    {
        Ok(Zeroizing::new(
            stellar_agent_windows_identity::dpapi_unprotect(sealed)?,
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = sealed;
        anyhow::bail!("Scoped key import requires local protected storage")
    }
}

fn open_pair_secrets(
    owner: &mut Owner2,
    preparation: &db::ScopedPairPrepare,
    sealed: &[u8],
) -> Result<db::ScopedPairKeys> {
    ensure!(
        !sealed.is_empty() && sealed.len() <= SEALED_PAIR_CAP,
        "Scoped key envelope length"
    );
    let raw = unprotect_pair(sealed)?;
    let secret: LocalPairSecrets = postcard::from_bytes(&raw)?;
    let profile = owner.repository.account_profile()?;
    ensure!(
        secret.version == 1
            && secret.account == profile.account
            && secret.claim == profile.claim
            && secret.slot == preparation.slot
            && secret.card == preparation.card
            && secret.intent == preparation.intent.digest()?,
        "Scoped key envelope target changed"
    );
    Ok(secret.keys)
}

impl Owner2 {
    pub(super) fn import_peer_scoped_cutover(
        &mut self,
        target: db::contacts::ContextRef,
        expected: Id,
        decision: db::ScopedCutoverDecision,
    ) -> Result<()> {
        if let Some(retired) = self.repository.retired_scoped_cutover(target)?
            && retired.intent.digest()? == expected
        {
            ensure!(retired.peer == decision, "Conflicting retired scoped cutover decision");
            return Ok(());
        }
        let progress = self
            .repository
            .scoped_cutover_read(target)?
            .context("No prepared scoped cutover for this contact")?;
        ensure!(
            progress.intent.digest()? == expected && decision.role() == 1 - progress.local_role,
            "Scoped cutover peer decision changed"
        );
        if let Some(prior) = progress.peer {
            ensure!(prior == decision, "Conflicting scoped cutover decision");
            return Ok(());
        }
        let stop = self.stop.clone();
        let generation = self.repository.generation();
        let output = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::RecordScopedCutover {
                card: target.relationship,
                slot: progress.slot,
                wall: now()?,
                decision,
            },
            &mut || {
                if stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        output?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    pub(super) fn retire_scoped_cutover(&mut self, target: db::contacts::ContextRef, intent: Id) -> Result<()> {
        let generation = self.repository.generation();
        let stop = self.stop.clone();
        let outcome = self.repository.account_commit(generation, shared_admin::random()?,
            db::AccountOperation::RetireScopedCutover { target, intent }, &mut || {
                if stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        outcome?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    pub(super) fn prepare_scoped_pair(
        &mut self,
        preparation: db::ScopedPairPrepare,
        sealed: &[u8],
        generation: u64,
        operation: Id,
    ) -> Result<()> {
        let keys = open_pair_secrets(self, &preparation, sealed)?;
        let deadline = preparation.intent.expires;
        self.commit_scoped_registration(
            generation,
            operation,
            Some(deadline),
            db::AccountOperation::PrepareScopedPair(Box::new(preparation), keys),
        )
    }

    pub(super) fn install_scoped_pair(
        &mut self,
        install: db::ScopedPairInstall,
        generation: u64,
        operation: Id,
    ) -> Result<()> {
        let deadline = self.repository.scoped_install_deadline(&install)?;
        self.commit_scoped_registration(
            generation,
            operation,
            deadline,
            db::AccountOperation::InstallScopedPair(Box::new(install)),
        )
    }

    pub(super) fn commit_scoped_registration(
        &mut self,
        generation: u64,
        operation: Id,
        deadline: Option<u64>,
        action: db::AccountOperation,
    ) -> Result<()> {
        let profile = self.repository.account_profile()?;
        let certificate = kilogram_identity::DeviceCertificate::decode_and_verify(
            &profile.enrollment.certificate,
        )?;
        let authority = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(
            &profile.enrollment.authority,
        )?;
        let authorized = kilogram_identity::verify_device_authorization_with_snapshot(
            certificate.account_id(),
            &certificate,
            &authority,
            &kilogram_identity::DeviceCapability::MESSAGING,
        )
        .is_ok();
        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let outcome = self
            .repository
            .account_commit(generation, operation, action, &mut || {
                if stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                if !authorized
                    || hooks::load().map_or(true, |schedule| schedule.authority_read_failure)
                {
                    return Err(db::Error::PolicyRejected("LocalAccountDeviceNotAuthorized"));
                }
                let at = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                if at < clock.load(Ordering::Acquire)
                    || deadline.is_some_and(|deadline| at >= deadline)
                {
                    return Err(db::Error::PolicyRejected(
                        "scoped registration clock or deadline",
                    ));
                }
                Ok(())
            });
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        outcome?;
        self.refresh_registered_contexts()?;
        self.catalogue_changes.send_replace(());
        Ok(())
    }

    /// The caller resolves the composer outcome and supplies the displayed
    /// intent. The Owner fences the durable queues and signs their exact
    /// legacy history positions.
    pub(super) fn decide_scoped_cutover(
        &mut self,
        target: db::contacts::ContextRef,
        expected: Id,
        decline: bool,
    ) -> Result<db::ScopedCutoverDecision> {
        use db::ScopedCutoverDecision as Decision;
        let progress = self
            .repository
            .scoped_cutover_read(target)?
            .context("No prepared scoped cutover for this contact")?;
        ensure!(
            progress.intent.digest()? == expected,
            "Scoped cutover changed"
        );
        if let Some(prior) = progress.local {
            ensure!(
                matches!(prior, Decision::Refuse(_)) == decline,
                "Scoped decision is final"
            );
            return Ok(prior);
        }

        let deadline = progress.intent.expires;
        let wall = now()?;
        let mut permissions = Vec::new();
        let decision = if decline {
            Decision::Refuse(wire::ScopedCutoverRefusal::prepare(
                &progress.intent,
                progress.local_role,
                self.device(),
            )?)
        } else {
            ensure!(wall < deadline, "Scoped cutover offer expired");
            let first = progress.slot * 2;
            let mut frontier = Vec::new();
            for c in [first, first + 1] {
                let (snapshot, current) = self.require(c, false)?;
                let role = usize::from(progress.local_role);
                ensure!(
                    snapshot.head.role == progress.local_role
                        && snapshot.head.active
                        && current.peers[role].cert_ref() == progress.intent.legacy_certs[role]
                        && self.repository.counts(c)?.queued == 0,
                    "Resolve admitted legacy originals before sealing"
                );
                let cursor = self.repository.frontiers(c)?;
                let last = cursor.tails[role].map(|event| (cursor.next[role] - 1, event));
                frontier.push(wire::LegacyTail {
                    wire: snapshot.head.context,
                    epoch: snapshot.head.epoch,
                    last,
                });
                permissions.push((snapshot, current));
            }
            let frontier = frontier
                .try_into()
                .map_err(|_| anyhow::anyhow!("Two legacy positions"))?;
            let signer = self.repository.scoped_cutover_signer(target, expected)?;
            Decision::Seal(wire::ScopedCutoverSeal::prepare(
                &progress.intent,
                progress.local_role,
                frontier,
                self.device(),
                &signer,
            )?)
        };

        let stop = self.stop.clone();
        let clock = self.clock_high_water.clone();
        let generation = self.repository.generation();
        let outcome = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::RecordScopedCutover {
                card: target.relationship,
                slot: progress.slot,
                wall,
                decision: decision.clone(),
            },
            &mut || {
                if stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                if decline {
                    return Ok(());
                }
                let at = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                if at >= deadline || at < clock.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("cutover clock or deadline"));
                }
                if hooks::load().map_or(true, |schedule| schedule.authority_read_failure) {
                    return Err(db::Error::PolicyRejected("AuthorityReadFailure"));
                }
                for (snapshot, current) in &permissions {
                    current
                        .check_time(snapshot, at)
                        .map_err(|_| db::Error::PolicyRejected("cutover predecessor permission"))?;
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        outcome?;
        self.catalogue_changes.send_replace(());
        let durable = self
            .repository
            .scoped_cutover_read(target)?
            .and_then(|progress| progress.local)
            .context("Scoped decision readback unavailable")?;
        ensure!(durable == decision, "Scoped decision readback mismatch");
        Ok(durable)
    }
}
