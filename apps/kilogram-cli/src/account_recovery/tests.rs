use super::*;
use kilogram_identity::{ScopedAuthorityNonce, ScopedIdentityScope, ScopedPurpose};
use kilogram_state::{ScopedRecoveryCompanion, ScopedRecoveryDescriptor};

fn early_fixture() -> Result<(tempfile::TempDir, Files, Secrets)> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let directory = tempfile::Builder::new()
        .prefix("gui-public-account-recovery-early-")
        .tempdir_in(base)?;
    let (root, phrase) = AccountRootState::create_recoverable(directory.path().join("original"))?;
    let device = DeviceIdentity::generate()?;
    let encryption = DeviceEncryptionIdentity::generate()?;
    let certificate = root.issue_device_certificate(
        device.device_id(),
        encryption.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    root.publish_device_list(std::slice::from_ref(&certificate))?;
    let secrets = Secrets {
        words: Zeroizing::new(phrase.expose_secret().to_owned()),
        password: Zeroizing::new("synthetic disposable recovery password".into()),
    };
    let kit = ScopedRecoveryFiles::capture(
        &root,
        &certificate,
        &ScopedRecoveryCompanion::new(1, Vec::new())?,
        secrets.password.as_bytes(),
    )?;
    let files = Files {
        package: directory.path().join("package"),
        witness: directory.path().join("proof"),
        known: Vec::new(),
    };
    fs::write(&files.package, &kit.package)?;
    fs::write(&files.witness, &kit.independent_witnesses)?;
    Ok((directory, files, secrets))
}

fn checked_idle_profile(destination: &Path, plan: &Plan, device: &str) -> Result<()> {
    let profile = Profile::acquire(destination)?;
    let public = profile.ready()?;
    assert_eq!(public.account_id.to_string(), plan.account);
    let root = AccountRootState::load(&public.account_root_dir)?;
    let list = root.published_device_list()?;
    assert_eq!(list.devices().len(), 1);
    assert_eq!(list.devices()[0].device_id().to_string(), device);
    assert!(!has_interrupted_recovery(destination)?);
    Ok(())
}

#[test]
fn account_recovery_early_markerless_directory_allows_chosen_new_target() -> Result<()> {
    let (case, files, secrets) = early_fixture()?;
    let home = case.path().join("profile");
    let plan = inspect(&home, &files, &secrets, true)?;
    let stopped = restore_inner(&plan, &files, &secrets, true, |step| {
        ensure!(
            step != RestoreStep::BeforeDirectory,
            "interrupted before directory"
        );
        Ok(())
    });
    let error = stopped.err().context("missing interruption")?;
    assert!(
        error
            .chain()
            .any(|cause| cause.to_string() == "interrupted before directory")
    );
    assert!(!home.exists());
    let attempt =
        Journal::load(&plan.target, &plan.account, true)?.context("missing reservation")?;
    let stopped = restore_inner(&plan, &files, &secrets, true, |step| {
        ensure!(
            step != RestoreStep::DirectoryCreated,
            "interrupted before marker"
        );
        Ok(())
    });
    let error = stopped.err().context("missing interruption")?;
    assert!(
        error
            .chain()
            .any(|cause| cause.to_string() == "interrupted before marker")
    );
    assert!(home.is_dir() && !home.join(RESERVATION).exists() && !home.join("setup.json").exists());
    fs::write(home.join("unrelated"), b"keep existing contents")?;
    assert!(restore(&plan, &files, &secrets, true).is_err());
    assert_eq!(fs::read(home.join("unrelated"))?, b"keep existing contents");
    assert_eq!(
        Journal::load(&plan.target, &plan.account, true)?
            .context("lost reservation")?
            .claim,
        attempt.claim,
    );
    std::fs::create_dir(case.path().join("alternate"))?;
    let destination = case.path().join("alternate/profile");
    let moved = Files {
        package: case.path().join("alternate/copied-package"),
        witness: case.path().join("alternate/copied-proof"),
        known: Vec::new(),
    };
    fs::copy(&files.package, &moved.package)?;
    fs::copy(&files.witness, &moved.witness)?;
    let changed = inspect(&destination, &moved, &secrets, true)?;
    assert!(changed.changes_recovery_destination());
    fs::create_dir(&destination)?;
    fs::write(destination.join("unrelated"), b"keep refused destination")?;
    let refused = restore(&changed, &moved, &secrets, true)
        .err()
        .context("occupied target accepted")?;
    assert!(refused.is::<EarlyDestinationError>());
    assert_eq!(
        Journal::load(&plan.target, &plan.account, true)?
            .context("lost reservation")?
            .claim,
        attempt.claim,
    );
    assert_eq!(
        fs::read(destination.join("unrelated"))?,
        b"keep refused destination"
    );
    assert!(!destination.join(RESERVATION).exists());
    assert!(restore(&changed, &moved, &secrets, true).is_err());
    fs::create_dir(case.path().join("chosen"))?;
    let selected = case.path().join("chosen/profile");
    let chosen = inspect(&selected, &moved, &secrets, true)?;
    println!(
        "early recovery: fixed request refused markerless directory and preserved foreign bytes"
    );
    let restored = restore(&chosen, &moved, &secrets, true)?;
    assert!(
        matches!(restored, RestoreStatus::Ready { device, .. } if device == attempt.device_id())
    );
    assert!(!home.join(RESERVATION).exists() && !home.join("setup.json").exists());
    assert!(restore(&changed, &moved, &secrets, true).is_err());
    checked_idle_profile(&selected, &chosen, &attempt.device_id())?;
    let replay = restore(&chosen, &moved, &secrets, true)?;
    assert!(
        matches!(replay, RestoreStatus::Readback { device, .. } if device == attempt.device_id())
    );
    println!(
        "early recovery: relocated exact evidence, occupied refusal unchanged, original device ready and exact readback"
    );
    Ok(())
}

fn deny_directory_creation(path: &Path) -> Result<()> {
    use std::{os::windows::process::CommandExt, process::Command};

    // Restrict only create-subdirectory on this fixture, without inheritance.
    let output = Command::new("icacls.exe")
        .arg(path)
        .args(["/deny", "*S-1-1-0:(AD)"])
        .creation_flags(0x0800_0000)
        .output()?;
    ensure!(
        output.status.success(),
        "Fixture could not deny directory creation"
    );
    assert_eq!(
        fs::create_dir(path.join("unwritable-probe"))
            .expect_err("fixture ACL must deny directory creation")
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    Ok(())
}

#[test]
fn account_recovery_early_permission_denied_releases_only_before_workspace() -> Result<()> {
    let (case, files, secrets) = early_fixture()?;
    let blocked = case.path().join("blocked");
    fs::create_dir(&blocked)?;
    deny_directory_creation(&blocked)?;
    let home = blocked.join("profile");
    let plan = inspect(&home, &files, &secrets, true)?;
    for _ in 0..2 {
        let err = restore(&plan, &files, &secrets, true)
            .err()
            .context("unwritable parent accepted")?;
        assert!(err.is::<EarlyDestinationError>());
        assert!(err.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
        }));
        assert!(!home.exists());
    }
    let first =
        Journal::load(&plan.target, &plan.account, true)?.context("missing early reservation")?;
    assert!(first.phase == Phase::Allocating);
    // The old parent is now unavailable at the original path. This is safe
    // only because the journal never allowed a workspace there.
    fs::rename(&blocked, case.path().join("offline-parent"))?;
    let chosen = case.path().join("profile");
    let alternate = inspect(&chosen, &files, &secrets, true)?;
    let held = Journal::lock(&alternate.target, &alternate.account, true)?;
    assert!(restore(&alternate, &files, &secrets, true).is_err());
    assert!(!chosen.exists());
    drop(held);
    let interrupted = restore_inner(&alternate, &files, &secrets, true, |step| {
        ensure!(
            step != RestoreStep::MarkerWritten,
            "interrupted after owned marker"
        );
        Ok(())
    });
    assert!(
        interrupted
            .err()
            .context("missing interruption")?
            .chain()
            .any(|cause| cause.to_string() == "interrupted after owned marker")
    );
    let same = inspect(&chosen, &files, &secrets, true)?;
    let attempt =
        Journal::load(&same.target, &same.account, true)?.context("missing moved reservation")?;
    assert_ne!(attempt.claim, first.claim);
    assert_eq!(attempt.device_id(), first.device_id());
    assert_eq!(records::read(&chosen.join(RESERVATION), 32)?, attempt.claim);
    assert!(
        matches!(restore(&same, &files, &secrets, true)?, RestoreStatus::Ready { device, .. } if device == first.device_id())
    );
    checked_idle_profile(&chosen, &same, &first.device_id())?;
    println!(
        "early recovery: real PermissionDenied twice, no workspace or network, unreachable old parent handled under journal lease"
    );
    println!(
        "early recovery: owned marker interrupted, same device reopened, no competing issuance"
    );
    Ok(())
}

#[test]
fn account_recovery_early_legacy_reserved_requires_accessible_unpublished_target() -> Result<()> {
    let (case, files, secrets) = early_fixture()?;
    let old_parent = case.path().join("old");
    let old = old_parent.join("profile");
    fs::create_dir_all(&old)?;
    fs::write(old.join("foreign"), b"keep legacy contents")?;
    let initial = inspect(&old, &files, &secrets, true)?;
    let mut legacy = Attempt::new(&initial, None)?;
    legacy.mark_reserved(&initial);
    Journal::lock(&initial.target, &initial.account, true)?.store(&legacy)?;
    let relocated_parent = case.path().join("offline");
    let new = case.path().join("profile");
    fs::rename(&old_parent, &relocated_parent)?;
    assert!(inspect(&new, &files, &secrets, true).is_err());
    assert!(!new.exists());
    fs::rename(&relocated_parent, &old_parent)?;
    fs::create_dir(old.join(format!("account-{}", records::hex(&legacy.claim))))?;
    let uncertain = inspect(&new, &files, &secrets, true)?;
    assert!(!uncertain.changes_recovery_destination());
    assert!(restore(&uncertain, &files, &secrets, true).is_err());
    assert!(!new.exists());
    fs::rename(
        old.join(format!("account-{}", records::hex(&legacy.claim))),
        case.path().join("retained-test-workspace"),
    )?;
    let valid = inspect(&new, &files, &secrets, true)?;
    assert!(valid.changes_recovery_destination());
    assert!(
        matches!(restore(&valid, &files, &secrets, true)?, RestoreStatus::Ready { device, .. } if device == legacy.device_id())
    );
    assert_eq!(fs::read(old.join("foreign"))?, b"keep legacy contents");
    assert!(!old.join(RESERVATION).exists());
    println!(
        "early recovery: legacy unavailable and existing workspace refusal, verified empty stage can use chosen target"
    );
    Ok(())
}

#[test]
fn account_recovery_catalogue_reopens_before_network() -> Result<()> {
    use kilogram_state::{
        RecoveryCardState, RecoveryCatalogue, RecoveryContact, RecoveryPairAddress, RecoveryRoom,
        RecoveryRoomRole, StateDirectoryLock, indexed_dialog as db,
    };

    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let directory = tempfile::Builder::new()
        .prefix("gui-public-account-recovery-catalogue-")
        .tempdir_in(base)?;
    let home = directory.path().join("profile");
    let (root, phrase) = AccountRootState::create_recoverable(directory.path().join("original"))?;
    let device = DeviceIdentity::generate()?;
    let encryption = DeviceEncryptionIdentity::generate()?;
    let certificate = root.issue_device_certificate(
        device.device_id(),
        encryption.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    root.publish_device_list(std::slice::from_ref(&certificate))?;
    let scope = ScopedIdentityScope { purpose: ScopedPurpose::Direct, id: [37; 32], incarnation: [38; 32] };
    let scoped_nonce = ScopedAuthorityNonce::generate()?;
    let scoped_authority = root.scoped_authority_id(scope, &scoped_nonce)?;
    let catalogue = RecoveryCatalogue::new(
        vec![
            RecoveryContact {
                slot: 0,
                label: "Соседняя переписка".into(),
                state: RecoveryCardState::Active,
                legacy: Some(RecoveryPairAddress { card: [17; 32], wire: [[18; 32], [19; 32]] }),
                scoped: None,
                pending_scoped_card: None,
            },
            RecoveryContact {
                slot: 1,
                label: "Неотвеченное приглашение".into(),
                state: RecoveryCardState::Pending,
                legacy: None,
                scoped: None,
                pending_scoped_card: Some([27; 32]),
            },
            RecoveryContact {
                slot: 2,
                label: "Синтетический контакт".into(),
                state: RecoveryCardState::Blocked,
                legacy: Some(RecoveryPairAddress { card: [5; 32], wire: [[6; 32], [7; 32]] }),
                scoped: None,
                pending_scoped_card: None,
            },
            RecoveryContact {
                slot: 3,
                label: "Прежняя удалённая карточка".into(),
                state: RecoveryCardState::Removed,
                legacy: Some(RecoveryPairAddress { card: [47; 32], wire: [[48; 32], [49; 32]] }),
                scoped: Some(RecoveryPairAddress { card: [47; 32], wire: [[50; 32], [51; 32]] }),
                pending_scoped_card: None,
            },
        ],
        vec![
            RecoveryRoom {
                room: [61; 32], genesis_digest: [62; 32],
                head: kilogram_protocol::groups_v1::Head { id: [63; 32], epoch: 2 },
                title: "Старая группа".into(), channel: false, leaf: Some([64; 32]),
                role: Some(RecoveryRoomRole::Member), scoped: None, state: RecoveryCardState::Active,
            },
            RecoveryRoom {
                room: [65; 32], genesis_digest: [66; 32],
                head: kilogram_protocol::groups_v1::Head { id: [67; 32], epoch: 3 },
                title: "Прежний канал".into(), channel: true, leaf: Some([68; 32]),
                role: Some(RecoveryRoomRole::Reader), scoped: None, state: RecoveryCardState::Left,
            },
        ],
    )?;
    let metadata = ScopedRecoveryCompanion::new(1, vec![ScopedRecoveryDescriptor {
        scope, authority: *scoped_authority.as_bytes(), device_revision: 1, inactive: true,
        derivation_nonce: *scoped_nonce.protected_bytes(), peers: Vec::new(),
        wire: Some([[50; 32], [51; 32]]), transition: None,
    }])?.with_catalogue(catalogue.clone())?;
    let secrets = Secrets {
        words: Zeroizing::new(phrase.expose_secret().to_owned()),
        password: Zeroizing::new("synthetic disposable recovery password".into()),
    };
    let kit =
        ScopedRecoveryFiles::capture(&root, &certificate, &metadata, secrets.password.as_bytes())?;
    let files = Files {
        package: directory.path().join("package"),
        witness: directory.path().join("proof"),
        known: Vec::new(),
    };
    fs::write(&files.package, &kit.package)?;
    fs::write(&files.witness, &kit.independent_witnesses)?;
    let plan = inspect(&home, &files, &secrets, true)?;
    let preview = plan.catalogue.as_ref().context("missing exact recovered catalogue")?;
    let actual: Vec<_> = preview.contacts.iter().map(|entry| {
        (entry.slot, entry.label.as_str(), entry.status.as_str())
    }).collect();
    assert_eq!(actual, [
        (Some(0), "Соседняя переписка", "Ранее действовала, ждёт проверки"),
        (Some(1), "Неотвеченное приглашение", "Ожидала подтверждения"),
        (Some(2), "Синтетический контакт", "Заблокирована"),
        (Some(3), "Прежняя удалённая карточка", "Удалена"),
    ]);
    assert_eq!(preview.rooms.len(), 2);
    assert_eq!(preview.rooms[0].kind.as_deref(), Some("Группа, участник"));
    assert_eq!(preview.rooms[1].kind.as_deref(), Some("Канал, читатель"));
    assert_eq!(preview.rooms[1].status, "Участие завершено");
    assert!(!home.exists());
    assert!(restore_inner(&plan, &files, &secrets, true, |step| {
        ensure!(step != RestoreStep::Prepared, "synthetic interruption");
        Ok(())
    }).is_err());
    assert!(has_interrupted_recovery(&home)? && !home.join("setup.json").exists());
    restore(&plan, &files, &secrets, true)?;
    let profile = Profile::acquire(&home)?;
    assert_eq!(profile.header.version, 15);
    let fence = profile.header.recovery_continuity.as_ref().context("missing continuity profile fence")?;
    assert!(fence.ready);
    let public = profile.ready()?;
    let mut repo = db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&public.state_dir)?,
        db::ExpectedOwner {
            account: *public.account_id.as_bytes(),
            claim: kilogram_bootstrap_contract::parse_ordered2_id(&public.claim)?,
        },
        db::Config::default(),
    )?;
    assert!(repo.recovered_catalogue()? == Some((1, catalogue)));
    let durable = repo.recovery_continuity_layout()?.upgrade.context("missing continuity Vault fence")?;
    assert_eq!(durable.source_generation, fence.source_generation);
    assert_eq!(durable.source_digest, kilogram_bootstrap_contract::parse_ordered2_id(&fence.source_digest)?);
    assert_eq!(durable.token, kilogram_bootstrap_contract::parse_ordered2_id(&fence.token)?);
    let preferences = repo.recovery_settings()?;
    let blocked = db::RecoveryScope::Direct { slot: 2, pair: [5; 32], generation: 0 };
    assert!(!preferences.enabled && !preferences.permitted(blocked));
    let generation = repo.generation();
    assert!(matches!(repo.account_commit(generation, [11; 32], db::AccountOperation::RecoverySettings(db::RecoverySettingsUpdate {
        expected: preferences.generation,
        edit: db::RecoverySettingsEdit::Scope { scope: blocked, allowed: true },
    }), &mut || Ok(())), Err(db::Error::PolicyRejected(_))));
    assert_eq!(repo.generation(), generation);
    let invitation = [74; 32];
    let contexts = [[75; 32], [76; 32]];
    let unrelated = db::contacts::Relationship {
        id: db::contacts::relationship_id(invitation, contexts)?,
        invitation,
        contexts,
        peer: None,
        active: false,
        irreversible: false,
        retired: false,
        renewing: false,
    };
    assert!(matches!(repo.account_commit(generation, [77; 32], db::AccountOperation::Register {
        relationship: unrelated, metadata: Vec::new(),
    }, &mut || Ok(())), Err(db::Error::PolicyRejected("contact slot is reserved for recovery"))));
    assert_eq!(repo.generation(), generation);
    assert!(repo.recovered_catalogue()?.is_some_and(|(_, readback)| readback.contacts().len() == 4));
    assert!(repo.context_ids()?.is_empty());
    assert!(repo.registered_context_slots()?.is_empty());
    assert!(repo.group_records()?.is_empty());
    assert!(!home.join("account-connection").exists());
    drop(repo);
    drop(profile);
    assert!(matches!(restore(&plan, &files, &secrets, true)?, RestoreStatus::Readback { .. }));
    Ok(())
}

#[test]
fn account_recovery_protected_replacement_reopens_exact_attempt() -> Result<()> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let directory = tempfile::Builder::new()
        .prefix("gui-public-account-recovery-native-")
        .tempdir_in(base)?;
    let home = directory.path().join("profile");
    let original = directory.path().join("original");
    let (root, phrase) = AccountRootState::create_recoverable(&original)?;
    let first = DeviceIdentity::generate()?;
    let e = DeviceEncryptionIdentity::generate()?;
    let certificate = root.issue_device_certificate(
        first.device_id(),
        e.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    root.publish_device_list(std::slice::from_ref(&certificate))?;
    let previous = DeviceIdentity::generate()?;
    root.enroll_device(
        previous.device_id(),
        DeviceEncryptionIdentity::generate()?.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    root.revoke_and_publish_device_list(previous.device_id())?;
    let mut additional = Vec::new();
    for _ in 1..MAX_ACCOUNT_DEVICES {
        let id = DeviceIdentity::generate()?.device_id();
        root.enroll_device(
            id,
            DeviceEncryptionIdentity::generate()?.public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        additional.push(id);
    }
    assert_eq!(
        root.published_device_list()?.devices().len(),
        MAX_ACCOUNT_DEVICES
    );
    let initial_root = root.export_recovery()?.0.encode()?;
    let nonce = ScopedAuthorityNonce::generate()?;
    let scope = ScopedIdentityScope {
        purpose: ScopedPurpose::Direct,
        id: [4; 32],
        incarnation: [5; 32],
    };
    let fingerprint = root.scoped_authority_id(scope, &nonce)?;
    let metadata = ScopedRecoveryCompanion::new(
        37,
        vec![ScopedRecoveryDescriptor {
            scope,
            authority: *fingerprint.as_bytes(),
            device_revision: 1,
            inactive: false,
            derivation_nonce: *nonce.protected_bytes(),
            peers: Vec::new(),
            wire: Some([[6; 32], [7; 32]]),
            transition: None,
        }],
    )?;
    let secrets = Secrets {
        words: Zeroizing::new(phrase.expose_secret().to_owned()),
        password: Zeroizing::new("synthetic disposable recovery password".into()),
    };
    let kit =
        ScopedRecoveryFiles::capture(&root, &certificate, &metadata, secrets.password.as_bytes())?;
    compare_independent_proofs(
        directory.path(),
        &root,
        &phrase,
        &certificate,
        &metadata,
        secrets.password.as_bytes(),
        &kit,
    )?;
    let files = Files {
        package: directory.path().join("package"),
        witness: directory.path().join("proof"),
        known: vec![],
    };
    fs::write(&files.package, &kit.package)?;
    fs::write(&files.witness, &kit.independent_witnesses)?;
    let plan = inspect(&home, &files, &secrets, true)?;
    assert!(plan.verified_words && plan.verified_metadata);
    assert_eq!(plan.publication, 37);
    assert!(!home.exists());
    let malformed = Secrets {
        words: Default::default(),
        password: Zeroizing::new("wrong disposable password".into()),
    };
    assert!(inspect(&home, &files, &malformed, true).is_err());
    let held = Journal::lock(&plan.target, &plan.account, true)?;
    assert!(restore(&plan, &files, &secrets, true).is_err());
    drop(held);
    assert!(!home.exists());

    let after_preparing = restore_inner(&plan, &files, &secrets, true, |step| {
        ensure!(
            step != RestoreStep::Prepared,
            "synthetic interruption before publication"
        );
        Ok(())
    });
    assert!(
        after_preparing
            .err()
            .is_some_and(|e| e.to_string() == "synthetic interruption before publication")
    );
    assert!(has_interrupted_recovery(&home)? && !home.join("setup.json").exists());
    assert!(
        Profile::acquire(&home).is_err(),
        "ordinary writer acquired private setup"
    );
    let attempt =
        Journal::load(&plan.target, &plan.account, true)?.context("missing protected attempt")?;
    let device = attempt.device_id();
    assert!(attempt.phase == Phase::Prepared);
    assert!(!directory.path().join("account-connection").exists());

    let after_publication = restore_inner(&plan, &files, &secrets, true, |step| {
        ensure!(
            step != RestoreStep::Published,
            "synthetic lost publication answer"
        );
        Ok(())
    });
    assert!(
        after_publication
            .err()
            .is_some_and(|e| e.to_string() == "synthetic lost publication answer")
    );
    let setup = fs::read(home.join("setup.json"))?;
    assert!(has_interrupted_recovery(&home)?);
    let restored = restore(&plan, &files, &secrets, true)?;
    let RestoreStatus::Ready {
        account: ready_id,
        device: ready_device,
        fingerprints,
    } = restored
    else {
        anyhow::bail!("expected recovered profile");
    };
    assert_eq!(ready_id, plan.account);
    assert_eq!(ready_device, device);
    assert_eq!(fingerprints, vec![*fingerprint.as_bytes()]);
    assert!(!has_interrupted_recovery(&home)?);
    assert_eq!(fs::read(home.join("setup.json"))?, setup);
    let duplicate = restore(&plan, &files, &secrets, true)?;
    assert!(matches!(duplicate, RestoreStatus::Readback { device: again, .. } if again == device));

    let normal = Profile::acquire(&home)?;
    assert_eq!(normal.header.version, 14);
    let public = normal.ready()?;
    let rebuilt = AccountRootState::load(&public.account_root_dir)?;
    assert_eq!(rebuilt.account_id(), root.account_id());
    let list = rebuilt.published_device_list()?;
    assert_eq!(list.devices().len(), 1);
    assert_eq!(list.devices()[0].device_id().to_string(), device);
    let authority = rebuilt.authority_snapshot()?;
    assert!(
        authority
            .revocations()
            .iter()
            .any(|revoked| revoked.device_id() == first.device_id())
    );
    assert!(
        authority
            .revocations()
            .iter()
            .any(|revoked| revoked.device_id() == previous.device_id())
    );
    assert!(additional.iter().all(|id| {
        authority
            .revocations()
            .iter()
            .any(|entry| entry.device_id() == *id)
    }));
    assert_eq!(root.export_recovery()?.0.encode()?, initial_root);
    assert!(
        inspect(
            &directory.path().join("another").join("profile"),
            &files,
            &secrets,
            true
        )
        .is_err()
    );
    let next_role = directory.path().join("next");
    fs::create_dir(&next_role)?;
    assert!(inspect(&next_role.join("profile"), &files, &secrets, true).is_err());
    assert!(!next_role.join("profile").exists());
    println!(
        "recovery: protected resume, publication readback, preserved prior revocations, ordinary Profile14; no secret output"
    );
    Ok(())
}

fn compare_independent_proofs(
    directory: &Path,
    root: &AccountRootState,
    phrase: &AccountRecoveryPhrase,
    certificate: &kilogram_identity::DeviceCertificate,
    metadata: &ScopedRecoveryCompanion,
    password: &[u8],
    known: &ScopedRecoveryFiles,
) -> Result<()> {
    let earlier = KnownScopedRecovery {
        witnesses: &known.independent_witnesses,
        package: Some(&known.package),
    };
    let same_number = ScopedRecoveryFiles::capture(root, certificate, metadata, password)?;
    assert!(matches!(
        ScopedRecoveryFiles::inspect(
            &same_number.package,
            &same_number.independent_witnesses,
            &[earlier]
        ),
        Err(kilogram_state::ScopedRecoveryKitError::Conflict)
    ));
    let exported_again = ScopedRecoveryFiles::capture(
        root,
        certificate,
        &ScopedRecoveryCompanion::new(38, Vec::new())?,
        password,
    )?;
    let only_witness = KnownScopedRecovery {
        witnesses: &known.independent_witnesses,
        package: None,
    };
    ScopedRecoveryFiles::inspect(
        &exported_again.package,
        &exported_again.independent_witnesses,
        &[only_witness],
    )?;
    let (checkpoint, witness) = root.export_recovery()?;
    let comparison = AccountRootState::recover(
        directory.join("comparison-root"),
        phrase,
        &checkpoint,
        &witness,
    )?;
    let room = kilogram_identity::ConversationScopeId::from_bytes([27; 32]);
    comparison.create_conversation_membership(room, &[])?;
    let membership = ScopedRecoveryFiles::capture(
        &comparison,
        certificate,
        &ScopedRecoveryCompanion::new(38, Vec::new())?,
        password,
    )?;
    let older = || KnownScopedRecovery {
        witnesses: &known.independent_witnesses,
        package: Some(&known.package),
    };
    ScopedRecoveryFiles::inspect(
        &membership.package,
        &membership.independent_witnesses,
        &[older()],
    )?;
    let only_witness = KnownScopedRecovery {
        witnesses: &known.independent_witnesses,
        package: None,
    };
    assert!(matches!(
        ScopedRecoveryFiles::inspect(
            &membership.package,
            &membership.independent_witnesses,
            &[only_witness]
        ),
        Err(kilogram_state::ScopedRecoveryKitError::MissingSnapshot)
    ));

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Pair {
        root: Vec<u8>,
        scoped: Vec<u8>,
    }
    let marker: &[u8] = b"KILOGRAM-SCOPE-WITNESSES1\0";
    let mut mixed: Pair = postcard::from_bytes(
        known
            .independent_witnesses
            .strip_prefix(marker)
            .context("fixture witness")?,
    )?;
    let later: Pair = postcard::from_bytes(
        membership
            .independent_witnesses
            .strip_prefix(marker)
            .context("fixture witness")?,
    )?;
    mixed.root = later.root;
    let forged_association = [marker, &postcard::to_allocvec(&mixed)?].concat();
    assert!(
        ScopedRecoveryFiles::inspect(
            &membership.package,
            &membership.independent_witnesses,
            &[KnownScopedRecovery {
                witnesses: &forged_association,
                package: None
            }]
        )
        .is_err()
    );
    let missing_area = ScopedRecoveryFiles::capture(
        root,
        certificate,
        &ScopedRecoveryCompanion::new(39, Vec::new())?,
        password,
    )?;
    assert!(
        ScopedRecoveryFiles::inspect(
            &missing_area.package,
            &missing_area.independent_witnesses,
            &[KnownScopedRecovery {
                witnesses: &membership.independent_witnesses,
                package: Some(&membership.package)
            }]
        )
        .is_err()
    );
    println!(
        "recovery evidence: equal-number conflict, same-Root successor, membership successor, missing snapshot and mixed proof refusal"
    );
    Ok(())
}
