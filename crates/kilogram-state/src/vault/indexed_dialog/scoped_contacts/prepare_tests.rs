use super::*;
use super::super::{db, VALUES};
use redb::ReadableDatabase;
use crate::StateDirectoryLock;
use crate::vault::indexed_dialog::{
    AccountCreationClaim, AccountOperation, AttachmentUpgrade, Config, ExpectedOwner,
    RuntimeEnrollment, RuntimeRepository, groups,
};
use kilogram_identity::{
    AccountRootState, DeviceCapability, DeviceCertificate, DeviceEncryptionIdentity,
    DeviceIdentity, ScopedAuthorityNonce, VerifiedScopedGrant,
};
use zeroize::Zeroizing;

struct Party {
    grant: VerifiedScopedGrant,
    root_device: DeviceCertificate,
    device: DeviceIdentity,
    encryption: DeviceEncryptionIdentity,
    nonce: ScopedAuthorityNonce,
}

fn grant(root: &AccountRootState, scope: ScopedIdentityScope) -> Result<Party> {
    let account_device = DeviceIdentity::generate().map_err(|_| Error::Conflict)?;
    let account_encryption = DeviceEncryptionIdentity::generate().map_err(|_| Error::Conflict)?;
    let account_cert = root
        .issue_device_certificate(
            account_device.device_id(),
            account_encryption.public_key(),
            &DeviceCapability::MESSAGING,
        )
        .map_err(|_| Error::Conflict)?;
    let device = DeviceIdentity::generate().map_err(|_| Error::Conflict)?;
    let encryption = DeviceEncryptionIdentity::generate().map_err(|_| Error::Conflict)?;
    let nonce = ScopedAuthorityNonce::generate().map_err(|_| Error::Conflict)?;
    let grant = root
        .prepare_scoped_grant(
            &account_cert,
            scope,
            &nonce,
            1,
            Some((device.device_id(), encryption.public_key())),
        )
        .map_err(|_| Error::Conflict)?;
    Ok(Party {
        grant,
        root_device: account_cert,
        device,
        encryption,
        nonce,
    })
}

fn prepare_pair(
    home: &std::path::Path,
) -> Result<(
    ScopedPairPrepare,
    ScopedPairInstall,
    ScopedPairKeys,
    Vec<u8>,
)> {
    let local = AccountRootState::create(home.join("local")).map_err(|_| Error::Conflict)?;
    let remote = AccountRootState::create(home.join("remote")).map_err(|_| Error::Conflict)?;
    let scope = ScopedIdentityScope {
        purpose: ScopedPurpose::Direct,
        id: [20; 32],
        incarnation: [21; 32],
    };
    let mut peers = [
        (&local, grant(&local, scope)?),
        (&remote, grant(&remote, scope)?),
    ];
    let local_role = u8::from(
        peers[0].1.grant.floor().authority.as_bytes()
            > peers[1].1.grant.floor().authority.as_bytes(),
    );
    if local_role == 1 {
        peers.swap(0, 1);
    }
    let [(_, first), (_, second)] = &peers;
    let intent = ScopedPairIntent {
        request: [23; 16],
        scope,
        wire: [[24; 32], [25; 32]],
        grants: [first.grant.floor().digest, second.grant.floor().digest],
        offers: [[37; 32], [38; 32]],
        expires: 200,
    };
    let binding = ScopedPairBinding::from_confirmed_grants(
        intent.wire,
        [first.grant.clone(), second.grant.clone()],
    )
    .map_err(|_| Error::Conflict)?;
    let approvals = [
        ScopedPairConsent::prepare(intent.clone(), 0, &binding, &first.device, 100)
            .map_err(|_| Error::Conflict)?,
        ScopedPairConsent::prepare(intent.clone(), 1, &binding, &second.device, 100)
            .map_err(|_| Error::Conflict)?,
    ];
    let candidate = ScopedPairPrepare {
        slot: 3,
        card: [22; 32],
        local_role,
        intent,
        approvals,
        cutover: None,
        grants: [
            first.grant.encode().map_err(|_| Error::Conflict)?,
            second.grant.encode().map_err(|_| Error::Conflict)?,
        ],
    };
    let spec = |wire_slot: u8| -> Result<runtime2::RuntimeContextSpec> {
        let consents = binding
            .consent_bytes(wire_slot, 90, 300)
            .map_err(|_| Error::Conflict)?;
        let sign = |(root, party): &(&AccountRootState, Party)| {
            root.sign_scoped_context_consent(
                &party.root_device,
                &party.grant,
                &party.nonce,
                &consents,
            )
            .map_err(|_| Error::Conflict)
        };
        let signed = binding
            .assemble_consent(wire_slot, 90, 300, [sign(&peers[0])?, sign(&peers[1])?])
            .map_err(|_| Error::Conflict)?;
        let membership = peers[0]
            .0
            .sign_scoped_context_membership(
                &first.root_device,
                [&first.grant, &second.grant],
                &first.nonce,
                candidate.intent.wire[usize::from(wire_slot)],
            )
            .and_then(|proof| proof.encode())
            .map_err(|_| Error::Conflict)?;
        let a = binding.credential(0).map_err(|_| Error::Conflict)?;
        let b = binding.credential(1).map_err(|_| Error::Conflict)?;
        Ok(runtime2::RuntimeContextSpec {
            role: local_role,
            accounts: [
                *a.certificate().account_id().as_bytes(),
                *b.certificate().account_id().as_bytes(),
            ],
            certs: [a.cert_ref(), b.cert_ref()],
            credentials: [a.raw().to_vec(), b.raw().to_vec()],
            membership,
            consent: signed.raw().to_vec(),
            own_locator: None,
            peer_locator: None,
            own_locator_revision: 0,
            peer_locator_revision: 0,
        })
    };
    let local = &peers[usize::from(local_role)].1;
    let install = ScopedPairInstall {
        slot: candidate.slot,
        card: candidate.card,
        request: candidate.intent.request,
        specs: [spec(0)?, spec(1)?],
    };
    let keys = ScopedPairKeys::from_devices(
        &local.device,
        &local.encryption,
        *local.nonce.protected_bytes(),
    );
    let (remote_root, remote) = &peers[usize::from(1 - local_role)];
    let revocation = remote_root
        .prepare_scoped_grant(&remote.root_device, scope, &remote.nonce, 2, None)
        .and_then(|grant| grant.encode())
        .map_err(|_| Error::Conflict)?;
    Ok((candidate, install, keys, revocation))
}

#[test]
fn scoped_pair_prepare_commits_once_and_reopens_exact_original() -> Result<()> {
    let fixtures = tempfile::tempdir()?;
    let (candidate, install, keys, revocation) = prepare_pair(fixtures.path())?;
    let owner = ExpectedOwner {
        account: [1; 32],
        claim: [10; 32],
    };
    let config = Config::default();
    let data = fixtures.path().join("vault");
    std::fs::create_dir(&data)?;
    let mut repository = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(&data)?,
        AccountCreationClaim {
            account: owner.account,
            claim: owner.claim,
            signing_secret: Zeroizing::new([2; 32]),
            encryption_secret: Zeroizing::new([3; 32]),
        },
        RuntimeEnrollment {
            device: [4; 32],
            certificate: vec![5; 32],
            authority: vec![6; 32],
            authority_revision: 1,
        },
        config,
    )?;
    let layout = repository.attachment_layout()?;
    repository.account_commit(
        layout.generation,
        [11; 32],
        AccountOperation::InitializeAttachments(AttachmentUpgrade {
            source_generation: layout.generation,
            source_digest: layout.digest,
            token: [11; 32],
        }),
        &mut || Ok(()),
    )?;
    for (marker, layout, operation) in [
        (
            12,
            RuntimeRepository::groups_layout as fn(&RuntimeRepository) -> Result<groups::Layout>,
            AccountOperation::InitializeGroups as fn(groups::GroupsUpgrade) -> AccountOperation,
        ),
        (
            13,
            RuntimeRepository::group_files_layout,
            AccountOperation::InitializeGroupFiles,
        ),
        (
            14,
            RuntimeRepository::channels_layout,
            AccountOperation::InitializeChannels,
        ),
        (
            15,
            RuntimeRepository::revisions_layout,
            AccountOperation::InitializeRevisions,
        ),
        (
            16,
            RuntimeRepository::scoped_identity_layout,
            AccountOperation::InitializeScopedIdentity,
        ),
    ] {
        let layout = layout(&repository)?;
        let token = [marker; 32];
        if marker == 16 {
            // The first split must be atomic, including table creation.
            let update = operation(groups::GroupsUpgrade {
                source_generation: layout.generation,
                source_digest: layout.digest,
                token,
            });
            assert!(matches!(
                repository.account_commit(layout.generation, token, update,
                    &mut || Err(Error::PolicyRejected("withheld directory install"))),
                Err(Error::PolicyRejected("withheld directory install"))
            ));
            drop(repository);
            repository = RuntimeRepository::open(StateDirectoryLock::acquire(&data)?, owner, config)?;
            assert_eq!(repository.generation(), layout.generation);
            let tx = repository.store.vault.database.begin_read().map_err(db)?;
            assert!(super::super::root_parts::load(&tx)?.is_none());
        }
        repository.account_commit(
            layout.generation,
            token,
            operation(groups::GroupsUpgrade {
                source_generation: layout.generation,
                source_digest: layout.digest,
                token,
            }),
            &mut || Ok(()),
        )?;
    }
    let before = repository.generation();
    let request = || AccountOperation::PrepareScopedPair(Box::new(candidate.clone()), keys.clone());
    assert!(matches!(
        repository.account_commit(before, [26; 32], request(), &mut || Err(
            Error::PolicyRejected("fixture before scoped pair commit")
        )),
        Err(Error::PolicyRejected("fixture before scoped pair commit"))
    ));
    assert_eq!(repository.generation(), before);
    repository.account_commit(before, [26; 32], request(), &mut || Ok(()))?;
    let first = candidate.first_slot()?;
    // Two records in the very same namespace. Never retain device secrets.
    {
        let crypto = &repository.store.crypto;
        let tx = repository.store.vault.database.begin_read().map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        for (key, cached) in [(profile_key(first)?, true), (keys_key(first)?, false)] {
            let scope = key.slot()? as u16;
            let address = crypto.address(scope, b"value", &key.bytes)?;
            let aad = crypto.aad(scope, b"value", address)?;
            let raw = values.get(address.as_slice()).map_err(db)?.ok_or(Error::OwnerMismatch)?;
            assert_eq!(crypto.checked_metadata.lookup(&address, &aad, raw.value()).is_some(), cached);
        }
    }
    assert!(!repository.relationship_ready(first.tag())?);
    assert_eq!(
        repository
            .profile_for_context(first.tag())?
            .next_author_sequence,
        0
    );
    drop(repository);
    let mut repository =
        RuntimeRepository::open(StateDirectoryLock::acquire(&data)?, owner, config)?;
    assert!(
        repository
            .account_commit(before, [26; 32], request(), &mut || Ok(()))?
            .duplicate
    );
    repository.read_groups(|work| {
        let slot = candidate.first_slot()?;
        let (key, original) = prepare_request(&candidate)?;
        assert_eq!(work.root.context_id(slot.tag())?, candidate.intent.wire[0]);
        assert_eq!(work.get(key)?, Some(original.encode()));
        let saved = work.get(pending_key(slot)?)?.ok_or(Error::Conflict)?;
        assert_eq!(saved, runtime2::packed(&candidate, PAIR_METADATA_CAP)?);
        Ok(())
    })?;
    let mut conflicting = candidate.clone();
    conflicting.card = [32; 32];
    assert!(matches!(
        repository.account_commit(
            repository.generation(),
            [27; 32],
            AccountOperation::PrepareScopedPair(Box::new(conflicting), keys),
            &mut || Ok(())
        ),
        Err(Error::Conflict)
    ));
    assert!(!repository.relationship_ready(first.tag())?);
    let install_generation = repository.generation();
    repository.account_commit(
        install_generation,
        [28; 32],
        AccountOperation::InstallScopedPair(Box::new(install.clone())),
        &mut || Ok(()),
    )?;
    assert!(repository.relationship_ready(first.tag())?);
    let c = first.tag();
    let snapshot = repository.ready_snapshot(c)?.ok_or(Error::OwnerMismatch)?;
    assert!(repository.store.published_anchor.as_ref().and_then(|a| a.snapshot.as_ref()).is_some());
    assert_eq!(repository.snapshot(c)?.context_ordinal, c);
    let key = profile_key(first)?;
    let address = repository.store.crypto.address(key.slot()? as u16, b"value", &key.bytes)?;
    let stored = |r: &RuntimeRepository| -> Result<Vec<u8>> {
        let tx = r.store.vault.database.begin_read().map_err(db)?;
        let values = tx.open_table(VALUES).map_err(db)?;
        let row = values.get(address.as_slice()).map_err(db)?.ok_or(Error::OwnerMismatch)?;
        Ok(row.value().to_vec())
    };
    let original = stored(&repository)?;
    // Out-of-band damage must be noticed even on a hit with identical generation.
    for corrupt in [true, false] {
        let mut bytes = original.clone();
        if corrupt {
            bytes[0] ^= 1;
        }
        let tx = repository.store.vault.database.begin_write().map_err(db)?;
        {
            let mut values = tx.open_table(VALUES).map_err(db)?;
            values.insert(address.as_slice(), bytes.as_slice()).map_err(db)?;
        }
        tx.commit().map_err(db)?;
        if corrupt {
            assert!(repository.ready_snapshot(c).is_err());
        }
    }
    super::super::root_parts::exercise_directory(&repository.store)?;
    let directory = |r: &RuntimeRepository| -> Result<Vec<u8>> {
        let tx = r.store.vault.database.begin_read().map_err(db)?;
        super::super::root_parts::load(&tx)?.ok_or(Error::OwnerMismatch)
    };
    let saved_directory = directory(&repository)?;
    let wall = snapshot.profile.wall_high_water + 1;
    let block = |context, fence| runtime2::RuntimeOperation::Block {
        context, fence, reason: "clock fixture".into(), evidence: vec![vec![42]],
    };
    repository.commit(snapshot.root_generation, [83; 32], block(c, snapshot.fence(wall)), &mut || Ok(()))?;
    assert!(repository.store.published_anchor.as_ref().is_some_and(|a| a.snapshot.is_none()));
    assert_eq!(stored(&repository)?, original);
    assert_eq!(directory(&repository)?, saved_directory);
    assert_eq!(repository.clock_high_water()?, wall);
    drop(repository);
    let mut repository =
        RuntimeRepository::open(StateDirectoryLock::acquire(&data)?, owner, config)?;
    assert_eq!(directory(&repository)?, saved_directory);
    let contexts = repository.registered_context_slots()?;
    assert_eq!(contexts.len(), 2);
    for (wire, c) in contexts.into_iter().enumerate() {
        assert!(repository.relationship_ready(c)?);
        assert_eq!(
            repository.context_slot_for_wire(candidate.intent.wire[wire])?,
            c
        );
        let snapshot = repository.snapshot(c)?;
        assert_eq!(snapshot.profile.wall_high_water, wall);
        let generation = repository.generation();
        assert!(matches!(
            repository.commit(generation, [84; 32], block(c, snapshot.fence(wall - 1)), &mut || Ok(())),
            Err(Error::PolicyRejected("clock rollback"))
        ));
        assert_eq!(repository.generation(), generation);
        assert_eq!(snapshot.profile.next_author_sequence, 0);
        assert_eq!(snapshot.spec.role, candidate.local_role);
        assert_eq!(
            repository
                .scoped_pair_keys(c)?
                .signing()
                .device_id()
                .as_bytes(),
            &snapshot.profile.enrollment.device
        );
    }
    let c = first.tag();
    let target = contacts::ContextRef {
        relationship: candidate.card,
        context: candidate.intent.wire[0],
    };
    let now = repository.generation();
    let update = AccountOperation::PinScopedAuthority {
        target,
        raw: revocation,
    };
    assert!(matches!(
        repository.account_commit(now, [29; 32], update.clone(), &mut || Err(
            Error::PolicyRejected("fixture before scoped revocation")
        )),
        Err(Error::PolicyRejected("fixture before scoped revocation"))
    ));
    assert!(!repository.snapshot(c)?.scoped_authority_changed);
    repository.account_commit(now, [29; 32], update, &mut || Ok(()))?;
    assert!(repository.snapshot(c)?.scoped_authority_changed);
    assert!(repository.snapshot(c + 1)?.scoped_authority_changed);
    let metadata = repository.scoped_recovery_companion()?;
    let digest = metadata.metadata_digest()?;
    let mut revision = metadata.revision();
    for (marker, next) in [(52_u8, revision + 1), (53, revision + 2)] {
        let generation = repository.generation();
        let reserve = || AccountOperation::ReserveScopedRecovery { revision: next };
        assert!(matches!(repository.account_commit(generation, [marker; 32], reserve(),
            &mut || Err(Error::PolicyRejected("withheld publication"))),
            Err(Error::PolicyRejected("withheld publication"))));
        assert_eq!(repository.generation(), generation);
        repository.account_commit(generation, [marker; 32], reserve(), &mut || Ok(()))?;
        let captured = repository.scoped_recovery_companion()?;
        assert_eq!(captured.revision(), next);
        assert_eq!(captured.metadata_digest()?, digest);
        revision = next;
    }
    drop(repository);
    let mut repository =
        RuntimeRepository::open(StateDirectoryLock::acquire(&data)?, owner, config)?;
    assert!(repository.snapshot(c)?.scoped_authority_changed);
    let rollback = AccountOperation::PinScopedAuthority {
        target,
        raw: candidate.grants[usize::from(1 - candidate.local_role)].clone(),
    };
    assert!(
        repository
            .account_commit(repository.generation(), [30; 32], rollback, &mut || Ok(()))
            .is_err()
    );
    assert_eq!(repository.scoped_recovery_companion()?.revision(), revision);
    assert!(matches!(repository.account_commit(repository.generation(), [54; 32],
        AccountOperation::ReserveScopedRecovery { revision }, &mut || Ok(())), Err(Error::StaleGeneration)));
    Ok(())
}

#[test]
fn initial_author_binding_is_exact_and_slot_local() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut pair, _, _, _) = prepare_pair(dir.path())?;
    let checked = CheckedPairs::default();
    let first = ScopedSlot::from_ordinal(0).ok_or(Error::OwnerMismatch)?;
    let other = ScopedSlot::from_ordinal(2).ok_or(Error::OwnerMismatch)?;
    let raw = runtime2::packed(&pair, PAIR_METADATA_CAP)?;
    let good = checked.original(first, &raw)?;
    let credential = |role| good.credential(role).map_err(|_| Error::Integrity("initial role"));
    let first_role = credential(0)?;
    let second_role = credential(1)?;
    assert_ne!(first_role.reference(), second_role.reference());
    assert_eq!(credential(0)?.raw(), first_role.raw());
    assert_eq!(credential(1)?.raw(), second_role.raw());
    assert!(good.credential(2).is_err());
    assert!(std::sync::Arc::ptr_eq(&good, &checked.original(first, &raw)?));
    assert!(!std::sync::Arc::ptr_eq(&good, &checked.original(other, &raw)?));
    pair.approvals.swap(0, 1);
    assert!(checked.original(first, &runtime2::packed(&pair, PAIR_METADATA_CAP)?).is_err());
    pair.approvals.swap(0, 1);
    pair.grants[0][0] ^= 1;
    assert!(checked.original(first, &runtime2::packed(&pair, PAIR_METADATA_CAP)?).is_err());
    assert!(std::sync::Arc::ptr_eq(&good, &checked.original(first, &raw)?));
    Ok(())
}
