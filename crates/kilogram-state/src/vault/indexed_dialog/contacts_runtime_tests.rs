//! Actual encrypted DB/layout tests; opaque credentials test storage purposes,
//! not signature verification (which remains at the owner boundary).
use super::*;

#[test]
fn tracked_attachment_export_consent_and_recovery_follow_the_exact_operation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config::default();
    let expected = || ExpectedOwner { account: [1; 32], claim: [2; 32] };
    let mut repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim {
            account: [1; 32],
            claim: [2; 32],
            signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
        },
        enrollment(), config,
    )?;
    let relationship = relation(10)?;
    repo.account_commit(repo.generation(), [5; 32], AccountOperation::Register {
        relationship: relationship.clone(), metadata: vec![10],
    }, &mut || Ok(()))?;
    install(&mut repo, 0, &relationship, 10)?;
    let layout = repo.attachment_layout()?;
    repo.account_commit(layout.generation, [9; 32], AccountOperation::InitializeAttachments(AttachmentUpgrade {
        source_generation: layout.generation, source_digest: layout.digest, token: [9; 32],
    }), &mut || Ok(()))?;
    let apply = |repo: &mut RuntimeRepository, change| -> Result<()> {
        let generation = repo.generation();
        let id = *blake3::hash(&generation.to_le_bytes()).as_bytes();
        repo.account_commit(generation, id, AccountOperation::Attachments(change), &mut || Ok(()))?;
        Ok(())
    };
    let object = [70; 32];
    let other = [71; 32];
    for object in [object, other] {
        apply(&mut repo, AttachmentChange::SeedVerifiedCopy { context: 0, object })?;
    }
    let conflict = [72; 32];
    let id = [73; 32];
    let digest = *blake3::hash(b"").as_bytes();
    let content = |revision, digest| ExportContent {
        revision, size: 0, digest, owned_temporary: false,
    };
    apply(&mut repo, AttachmentChange::BeginTrackedExport {
        object, id: conflict, destination: "chosen.bin".into(), replace: false,
        conflict: None, content: content(1, digest),
    })?;
    apply(&mut repo, AttachmentChange::FinishExport { id: conflict, result: ExportResult::Conflict })?;
    let replace = |object, path: &str, content| AttachmentChange::BeginTrackedExport {
        object, id, destination: path.into(), replace: true, conflict: Some(conflict), content,
    };
    let generation = repo.generation();
    for changed in [
        replace(other, "chosen.bin", content(2, digest)),
        replace(object, "changed.bin", content(2, digest)),
        replace(object, "chosen.bin", content(1, digest)),
        replace(object, "chosen.bin", content(2, [0; 32])),
    ] {
        assert!(matches!(apply(&mut repo, changed), Err(Error::Conflict)));
        assert_eq!(repo.generation(), generation);
        assert_eq!(repo.export_result(id)?, None);
    }
    apply(&mut repo, replace(object, "chosen.bin", content(2, digest)))?;
    apply(&mut repo, AttachmentChange::ExportTemporaryCreated { id })?;
    drop(repo);
    let mut repo = RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, expected(), config)?;
    apply(&mut repo, AttachmentChange::RecoverExports)?;
    let operation = repo.export_operation(id)?.ok_or(Error::Conflict)?;
    assert_eq!(operation.destination, "chosen.bin");
    let ExportResult::Recovery { content, observation, .. } = operation.result else {
        panic!("Tracked export was not recovered");
    };
    assert!(content.owned_temporary);
    assert_eq!(content.digest, digest);
    assert_eq!(content.revision, 2);
    assert_eq!(observation, crate::local_save::ExportObservation::Unchecked);
    assert!(matches!(apply(&mut repo, AttachmentChange::Retire { object, revision: 3 }), Err(Error::Conflict)));
    apply(&mut repo, AttachmentChange::AcknowledgeExport { context: 0, id, manual: true })?;
    apply(&mut repo, AttachmentChange::Retire { object, revision: 3 })?;
    apply(&mut repo, AttachmentChange::Removed { object, revision: 4 })?;
    assert!(matches!(apply(&mut repo, replace(object, "chosen.bin", content.clone())), Err(Error::Conflict)));
    assert!(repo.attachment_copies()?.iter().all(|copy| copy.object != object));
    Ok(())
}

#[test]
fn runtime_contacts_shared_physical_budget_prepays_additional_protected_contexts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config {
        physical_quota: HEADROOM + 160 * 1024 * 1024,
        ..Config::default()
    };
    let mut repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim {
            account: [1; 32],
            claim: [2; 32],
            signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
        },
        enrollment(),
        config,
    )?;
    let first = relation(10)?;
    repo.account_commit(
        repo.generation(),
        [61; 32],
        AccountOperation::Register {
            relationship: first.clone(),
            metadata: vec![10],
        },
        &mut || Ok(()),
    )?;
    install(&mut repo, 0, &first, 10)?;
    let before = repo.generation();
    let old = repo.account_profile()?;
    let next = relation(40)?;
    let refusal = repo.account_commit(
        before,
        [62; 32],
        AccountOperation::Register {
            relationship: next,
            metadata: vec![40],
        },
        &mut || Ok(()),
    );
    assert!(
        matches!(refusal, Err(Error::ConfiguredCapacity { .. })),
        "new protected physical budget was not refused: {}",
        refusal.is_ok()
    );
    assert_eq!(repo.generation(), before);
    assert_eq!(repo.account_profile()?.directory, old.directory);
    drop(repo);
    let mut reopened = RuntimeRepository::open(
        StateDirectoryLock::acquire(dir.path())?,
        ExpectedOwner {
            account: [1; 32],
            claim: [2; 32],
        },
        config,
    )?;
    assert_eq!(reopened.account_profile()?.directory, old.directory);
    println!(
        "CONTACT_PHYSICAL_RESERVE refused_before_commit=true previous_relationship_preserved=true"
    );
    Ok(())
}

fn enrollment() -> RuntimeEnrollment {
    RuntimeEnrollment {
        device: [7; 32],
        certificate: vec![8; 32],
        authority: vec![9; 32],
        authority_revision: 1,
    }
}

#[test]
fn attachment_layout_conversion_pins_the_exact_predecessor_and_reopens() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config::default();
    let mut repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim { account: [1; 32], claim: [2; 32], signing_secret: Zeroizing::new([3; 32]), encryption_secret: Zeroizing::new([4; 32]) },
        enrollment(),
        config,
    )?;
    let profile = repo.account_profile()?;
    let layout = repo.attachment_layout()?;
    assert!(layout.upgrade.is_none());
    let upgrade = AttachmentUpgrade { source_generation: layout.generation, source_digest: layout.digest, token: [9; 32] };
    let mut wrong = upgrade.clone();
    wrong.source_digest[0] ^= 1;
    assert!(matches!(repo.account_commit(layout.generation, wrong.token, AccountOperation::InitializeAttachments(wrong), &mut || Ok(())), Err(Error::Conflict)));
    assert_eq!(repo.generation(), layout.generation);
    repo.account_commit(layout.generation, upgrade.token, AccountOperation::InitializeAttachments(upgrade.clone()), &mut || Ok(()))?;
    assert_eq!(repo.attachment_layout()?.upgrade, Some(upgrade.clone()));
    assert!(repo.attachment_copies()?.is_empty());
    drop(repo);
    let mut repo = RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, ExpectedOwner { account: [1; 32], claim: [2; 32] }, config)?;
    let reopened = repo.account_profile()?;
    assert_eq!(reopened.incarnation, profile.incarnation);
    assert_eq!(reopened.next_author_sequence, profile.next_author_sequence);
    assert_eq!(reopened.directory, profile.directory);
    assert_eq!(repo.attachment_layout()?.upgrade, Some(upgrade));
    Ok(())
}

#[test]
fn groups_migration_and_send_publish_only_with_the_atomic_vault_commit() -> Result<()> {
    use kilogram_protocol::groups_v1 as group;
    let (dir, mut repo) = account_fixture()?;
    let attachment_layout = repo.attachment_layout()?;
    let attachment = AttachmentUpgrade {
        source_generation: attachment_layout.generation, source_digest: attachment_layout.digest, token: [8; 32],
    };
    repo.account_commit(attachment_layout.generation, attachment.token,
        AccountOperation::InitializeAttachments(attachment.clone()), &mut || Ok(()))?;
    let before = repo.account_profile()?;
    let layout = repo.groups_layout()?;
    let upgrade = groups::GroupsUpgrade { source_generation: layout.generation, source_digest: layout.digest, token: [9; 32] };
    let refused = repo.account_commit(layout.generation, upgrade.token, AccountOperation::InitializeGroups(upgrade.clone()),
        &mut || Err(Error::PolicyRejected("cancel staged group layout")));
    assert!(matches!(refused, Err(Error::PolicyRejected(_))), "{refused:?}");
    assert_eq!(repo.groups_layout()?, layout);
    repo.account_commit(layout.generation, upgrade.token, AccountOperation::InitializeGroups(upgrade.clone()), &mut || Ok(()))?;

    fn signed<T: serde::Serialize>(identity: &kilogram_identity::DeviceIdentity, label: &[u8], data: T) -> Result<group::Signed<T>> {
        group::Signed::new(identity, label, data, group::MAX_CONTROL).map_err(|_| Error::Integrity("group fixture signature"))
    }

    let identity = kilogram_identity::DeviceIdentity::generate().map_err(|_| Error::Integrity("group fixture random"))?;
    let own = group::Peer { account: [1; 32], certificate: [3; 32], device: *identity.device_id().as_bytes() };
    let other = group::Peer { account: [4; 32], certificate: [5; 32], device: [6; 32] };
    let id = [10; 32];
    let head = group::Head { epoch: 1, id: [11; 32] };
    let leaf = signed(&identity, group::LEAF,
        group::Leaf { group:id, id:[12; 32], peer:own, signature_key:[13; 32], invitation:[0; 32] })?;
    let genesis = signed(&identity, group::GENESIS, group::Genesis { group:id, title:"Closed group".into(), creator:own })?;
    let event = signed(&identity, group::EVENT, group::Event {
        group:id, head, member:leaf.data.id, request:[1; 16], sequence:1, previous:None,
        parents: Default::default(), text:"Retained group message".into(),
    })?;
    let event_id = group::event_id(&event).map_err(|_| Error::Integrity("group fixture event"))?;
    let packet = signed(&identity, group::FRAME, group::Message {
        group:id, head, target:[0; 32], payload:group::Payload::Text {
            event:event_id, ciphertext:group::Limited::new(vec![21; 100]).unwrap(),
        },
    })?;
    let wire_id = group::frame_id(&packet).unwrap();
    let record = groups::Record {
        creator_history: Default::default(),
        origin: groups::RoomOrigin::Original(genesis), revision:1, head, phase:groups::Phase::Active,
        roster:group::Limited::new(vec![leaf.clone()]).unwrap(), local:Some(leaf), pending:None,
        frontier:group::Limited::new(vec![groups::Frontier { member:event.data.member, sequence:1, event:event_id }]).unwrap(),
        events:group::Limited::new(vec![groups::Position { epoch:1, height:1, event:event_id }]).unwrap(),
        gaps:Default::default(), debts:group::Limited::new(vec![groups::Debt {
            wire_id, target:other, head, event:Some(event_id), expires:1, membership:false, awaiting_parent:false,
        }]).unwrap(), seen:Default::default(), transitions:Default::default(), closure:None, conflict:None, unconfirmed:0,
    };
    let receipt = groups::RequestReceipt { id:event.data.request, intent:[19;32], event:event_id };
    let operation = AccountOperation::Groups(Box::new(groups::Apply {
        before:None, record, secrets:groups::SecretChange::Replace(vec![42; 256]),
        history:vec![groups::History { event:event.clone().into(), height:1, waiting:false,
            deliveries:group::Limited::new(vec![(other,group::Delivery::Queued)]).unwrap() }],
        abandoned:vec![], request:Some(receipt), delivery:vec![],
        enqueue:vec![packet.clone()], discard:vec![], retain_transition:None, retire_transition:None,
    }));
    let generation = repo.generation();
    let refused = repo.account_commit(generation, [33;32], operation.clone(), &mut || Err(Error::PolicyRejected("cancel staged group send")));
    assert!(matches!(refused, Err(Error::PolicyRejected(_))), "{refused:?}");
    assert!(repo.group_record(id)?.is_none() && repo.group_event(id, event_id)?.is_none()
        && repo.group_request(id, receipt.id)?.is_none() && repo.group_secrets(id)?.is_none()
        && repo.group_sequence(&event.data)?.is_none() && repo.group_packet(id, wire_id).is_err());
    // Discard the return value to model losing the reply after durable apply.
    let _lost_reply = repo.account_commit(generation, [33;32], operation, &mut || Ok(()))?;
    drop(repo);
    let mut repo = RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?,
        ExpectedOwner { account:[1;32], claim:[2;32] }, Config::default())?;
    assert_eq!(repo.groups_layout()?.upgrade, Some(upgrade));
    assert_eq!(repo.attachment_layout()?.upgrade, Some(attachment));
    assert_eq!(repo.account_profile()?.incarnation, before.incarnation);
    assert_eq!(repo.group_request(id, receipt.id)?, Some(receipt));
    assert_eq!(repo.group_secrets(id)?.as_deref().map(Vec::as_slice), Some([42;256].as_slice()));
    assert_eq!(repo.group_sequence(&event.data)?, Some(event_id));
    assert_eq!(repo.group_event(id, event_id)?.unwrap().event, groups::Application::Text(event.clone()));
    assert_eq!(repo.group_packet(id, wire_id)?, packet);

    let mut conflicting = event.data.clone();
    conflicting.request = [5; 16];
    conflicting.text = "A second signed event at the same author sequence".into();
    let conflicting = signed(&identity, group::EVENT, conflicting)?;
    let conflicting_id = group::event_id(&conflicting).unwrap();
    let mut record = repo.group_record(id)?.unwrap();
    let before = record.revision;
    record.revision += 1;
    let position = groups::Position { epoch: 1, height: 1, event: conflicting_id };
    let insert = record.events.binary_search(&position).unwrap_err();
    record.events.insert(insert, position).unwrap();
    let operation = AccountOperation::Groups(Box::new(groups::Apply {
        before: Some(before), record, secrets: groups::SecretChange::Keep,
        history: vec![groups::History { event: conflicting.into(), height: 1, waiting: false, deliveries: Default::default() }],
        abandoned: vec![], request: None, delivery: vec![], enqueue: vec![], discard: vec![],
        retain_transition: None, retire_transition: None,
    }));
    let generation = repo.generation();
    assert!(matches!(repo.account_commit(generation, [34;32], operation, &mut || Ok(())), Err(Error::Conflict)));
    assert_eq!(repo.generation(), generation);
    assert_eq!(repo.group_sequence(&event.data)?, Some(event_id));
    assert!(repo.group_event(id, conflicting_id)?.is_none());
    Ok(())
}

#[test]
fn attachment_export_receipts_stay_bounded_and_preserve_unresolved_results() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config::default();
    let mut repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim {
            account: [1; 32], claim: [2; 32], signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
        },
        enrollment(), config,
    )?;
    for (pair, n) in [10, 40].into_iter().enumerate() {
        let relationship = relation(n)?;
        repo.account_commit(repo.generation(), [n + 20; 32], AccountOperation::Register {
            relationship: relationship.clone(), metadata: vec![n],
        }, &mut || Ok(()))?;
        install(&mut repo, pair, &relationship, n)?;
    }
    let layout = repo.attachment_layout()?;
    repo.account_commit(layout.generation, [9; 32], AccountOperation::InitializeAttachments(AttachmentUpgrade {
        source_generation: layout.generation, source_digest: layout.digest, token: [9; 32],
    }), &mut || Ok(()))?;

    let apply = |repo: &mut RuntimeRepository, change| -> Result<()> {
        let generation = repo.generation();
        let id = *blake3::hash(&generation.to_le_bytes()).as_bytes();
        repo.account_commit(generation, id, AccountOperation::Attachments(change), &mut || Ok(()))?;
        Ok(())
    };
    let begin = |repo: &mut RuntimeRepository, object, id, destination: &str| -> Result<()> {
        let revision = repo.attachment_copies()?.into_iter().find(|copy| copy.object == object).ok_or(Error::Conflict)?.revision;
        apply(repo, AttachmentChange::BeginExport { object, revision, id, destination: destination.into(), replace: false })
    };
    let pending = [90; 32];
    let ambiguous = [91; 32];
    let cleanup = [92; 32];
    let old_terminal = [93; 32];
    for (context, object) in [(0, pending), (2, ambiguous), (2, cleanup), (0, old_terminal), (0, [94; 32]), (2, [95; 32])] {
        apply(&mut repo, AttachmentChange::SeedVerifiedCopy { context, object })?;
    }
    let interrupted_destination = dir.path().join("pending.bin");
    std::fs::write(&interrupted_destination, b"pre-existing destination")?;
    let interrupted_path = interrupted_destination.to_str().ok_or(Error::Conflict)?;
    begin(&mut repo, pending, pending, interrupted_path)?;
    begin(&mut repo, ambiguous, ambiguous, "unknown.bin")?;
    begin(&mut repo, cleanup, cleanup, "cleanup.bin")?;
    begin(&mut repo, old_terminal, old_terminal, "legacy.bin")?;
    let unknown_cleanup = ExportResult::WithCleanup { primary: ExportIssue::Unknown, temporary_name: Some(".tmp-owned".into()), os_error: Some(5) };
    let refused_cleanup = ExportResult::WithCleanup { primary: ExportIssue::Refused, temporary_name: Some(".tmp-refused".into()), os_error: Some(5) };
    for (id, result) in [(ambiguous, unknown_cleanup.clone()), (cleanup, refused_cleanup.clone()), (old_terminal, ExportResult::Saved)] {
        apply(&mut repo, AttachmentChange::FinishExport { id, result })?;
    }
    let ack = |context, id, manual| AttachmentChange::AcknowledgeExport { context, id, manual };
    assert!(matches!(apply(&mut repo, ack(0, pending, false)), Err(Error::Conflict)));
    assert!(matches!(apply(&mut repo, ack(2, ambiguous, false)), Err(Error::Conflict)));
    assert!(matches!(apply(&mut repo, ack(0, ambiguous, true)), Err(Error::Conflict)));
    assert!(matches!(begin(&mut repo, [94; 32], [97; 32], "unknown.bin"), Err(Error::PolicyRejected(_))));

    for i in 1..=96u8 {
        if i == 49 {
            drop(repo);
            repo = RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, ExpectedOwner {
                account: [1; 32], claim: [2; 32],
            }, config)?;
            assert_eq!(repo.export_result(pending)?, Some(ExportResult::Pending));
            assert_eq!(repo.export_result(old_terminal)?, Some(ExportResult::Saved));
            assert!(repo.export_recovery_needed()?);
            apply(&mut repo, AttachmentChange::RecoverExports)?;
            assert_eq!(repo.export_result(pending)?, Some(ExportResult::Unknown));
            assert_eq!(repo.export_result(old_terminal)?, None);
            assert_eq!(repo.unresolved_exports(0)?[0].destination, interrupted_path);
            assert_eq!(std::fs::read(&interrupted_destination)?, b"pre-existing destination");
            assert!(!repo.export_recovery_needed()?);
        }
        let context = if i % 2 == 0 { 0 } else { 2 };
        let object = if context == 0 { [94; 32] } else { [95; 32] };
        let id = *blake3::hash(&[i]).as_bytes();
        let outcome = [ExportResult::Saved, ExportResult::Conflict, ExportResult::Refused, ExportResult::Cancelled][usize::from(i % 4)].clone();
        begin(&mut repo, object, id, "save-as.bin")?;
        assert_eq!(repo.export_result(id)?, Some(ExportResult::Pending));
        assert!(matches!(apply(&mut repo, ack(context, id, false)), Err(Error::Conflict)));
        apply(&mut repo, AttachmentChange::FinishExport { id, result: outcome.clone() })?;
        assert_eq!(repo.export_result(id)?, Some(outcome));
        assert!(matches!(apply(&mut repo, ack(2 - context, id, false)), Err(Error::Conflict)));
        apply(&mut repo, ack(context, id, false))?;
        apply(&mut repo, ack(context, id, false))?;
        assert_eq!(repo.export_result(id)?, None);
        assert!(matches!(apply(&mut repo, AttachmentChange::FinishExport { id, result: ExportResult::Saved }), Err(Error::Conflict)));
        assert_eq!(repo.export_result(ambiguous)?, Some(unknown_cleanup.clone()));
        assert_eq!(repo.export_result(cleanup)?, Some(refused_cleanup.clone()));
    }
    assert_eq!(repo.unresolved_exports(2)?.len(), 2);
    assert_eq!(repo.unresolved_exports(0)?.len(), 1);
    // Model an older catalogue after a copy was removed while its outcome was unknown.
    apply(&mut repo, AttachmentChange::DetachLegacyCopy { object: ambiguous })?;
    assert!(repo.unresolved_exports(0)?.iter().any(|export| export.id == ambiguous && export.orphaned));
    assert!(matches!(apply(&mut repo, ack(0, ambiguous, false)), Err(Error::Conflict)));
    apply(&mut repo, ack(0, ambiguous, true))?;
    assert_eq!(repo.export_result(ambiguous)?, None);
    assert_eq!(repo.attachment_copies()?.len(), 5);
    Ok(())
}
fn relation(n: u8) -> Result<contacts::Relationship> {
    let contexts = [[n; 32], [n + 1; 32]];
    let invitation = [n + 2; 32];
    Ok(contacts::Relationship {
        id: contacts::relationship_id(invitation, contexts)?,
        invitation,
        contexts,
        peer: Some(contacts::Peer {
            account: [n + 3; 32],
            device: [n + 4; 32],
            certificate: *blake3::hash(&[n + 5; 32]).as_bytes(),
        }),
        active: false,
        irreversible: false,
        retired: false,
        renewing:false,
    })
}
fn credential(cert: &[u8], authority: &[u8]) -> Vec<u8> {
    let mut raw = vec![0x83, 1, 0x58, cert.len() as u8];
    raw.extend(cert);
    raw.extend([0x58, authority.len() as u8]);
    raw.extend(authority);
    raw
}
fn install(
    repo: &mut RuntimeRepository,
    pair: usize,
    r: &contacts::Relationship,
    n: u8,
) -> Result<()> {
    if repo.is_contacts() {
        let p = repo.account_profile()?;
        let metadata = p.relationships[pair].metadata.clone();
        repo.account_commit(
            repo.generation(),
            [n + 12; 32],
            AccountOperation::SaveRelationship {
                relationship: r.id,
                expected_metadata: *blake3::hash(&metadata).as_bytes(),
                metadata,
                transition: RelationshipTransition::StartInstall,
            },
            &mut || Ok(()),
        )?;
    }
    for local in 0..2 {
        let enrollment = enrollment();
        let spec = RuntimeContextSpec {
            role: 0,
            accounts: [[1; 32], [n + 3; 32]],
            certs: [
                *blake3::hash(&enrollment.certificate).as_bytes(),
                *blake3::hash(&[n + 5; 32]).as_bytes(),
            ],
            credentials: [
                credential(&enrollment.certificate, &enrollment.authority),
                credential(&[n + 5; 32], &[n + 6; 32]),
            ],
            membership: vec![14],
            consent: vec![15],
            own_locator: None,
            peer_locator: None,
            own_locator_revision: 0,
            peer_locator_revision: 0,
        };
        repo.commit(
            repo.generation(),
            [(n + local) as u8; 32],
            RuntimeOperation::InstallContext {
                context: (pair * 2 + local as usize) as u8,
                spec,
                peer_revision: 1,
            },
            &mut || Ok(()),
        )?;
        let reference = contacts::ContextRef {
            relationship: r.id,
            context: r.contexts[local as usize],
        };
        let snapshot = if repo.is_contacts() {
            repo.contact_snapshot(reference)?
        } else {
            repo.snapshot((pair * 2 + local as usize) as u8)?
        };
        assert_eq!(snapshot.head.context, reference.context);
    }
    Ok(())
}
#[test]
fn contacts_empty_account_is_durable_without_fake_context_or_second_writer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config::default();
    let owner = ExpectedOwner {
        account: [1; 32],
        claim: [2; 32],
    };
    let mut repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim {
            account: owner.account,
            claim: owner.claim,
            signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
        },
        enrollment(),
        config,
    )?;
    let p = repo.account_profile()?;
    assert!(p.directory.relationships.is_empty());
    assert_eq!(repo.store.root.contexts, [[0; 32]; 2]);
    assert!(repo.credits()?.used.is_empty());
    assert!(repo.profile().is_err());
    assert!(repo.snapshot(0).is_err());
    assert!(
        repo.store
            .get(Key::hash(0, Namespace::Event, [0; 32])?)
            .is_err()
    );
    assert!(StateDirectoryLock::acquire(dir.path()).is_err());
    assert_eq!(&repo.store.root.encode()[..11], b"\x08KGOD2AC\0\x00\x01");
    assert!(Root::decode(&repo.store.root.encode()).is_ok());
    let incarnation = p.incarnation;
    drop(repo);
    assert!(
        IndexedDialogVault::open(StateDirectoryLock::acquire(dir.path())?, owner, config).is_err()
    );
    let mut repo =
        RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, owner, config)?;
    assert_eq!(repo.account_profile()?.incarnation, incarnation);
    assert_eq!(*repo.account_material()?.signing, [3; 32]);
    assert!(repo.account_profile()?.directory.relationships.is_empty());
    Ok(())
}
#[test]
fn contacts_four_pair_install_reopen_preserves_separate_authenticated_scopes_and_bounds()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config::default();
    let owner = ExpectedOwner {
        account: [1; 32],
        claim: [2; 32],
    };
    let mut repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim {
            account: owner.account,
            claim: owner.claim,
            signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
        },
        enrollment(),
        config,
    )?;
    let mut pairs = Vec::new();
    for (i, n) in [20, 40, 60, 80].into_iter().enumerate() {
        let r = relation(n)?;
        let before = repo.store.root.encode();
        let operation = AccountOperation::Register {
            relationship: r.clone(),
            metadata: vec![n],
        };
        let mut calls = 0;
        assert!(matches!(
            repo.account_commit(
                repo.generation(),
                [n + 10; 32],
                operation.clone(),
                &mut || {
                    calls += 1;
                    Err(Error::PolicyRejected("cancelled"))
                }
            ),
            Err(Error::PolicyRejected(_))
        ));
        assert_eq!(calls, 1);
        assert_eq!(repo.store.root.encode(), before);
        repo.account_commit(repo.generation(), [n + 10; 32], operation, &mut || Ok(()))?;
        let wrong = AccountOperation::Register {
            relationship: relation(n + 10)?,
            metadata: vec![],
        };
        assert!(
            repo.account_commit(repo.generation(), [n + 11; 32], wrong, &mut || Ok(()))
                .is_err()
        );
        install(&mut repo, i, &r, n)?;
        assert!(repo.account_profile()?.directory.relationships[i].active);
        pairs.push(r);
    }
    let before = repo.store.root.encode();
    assert!(
        repo.account_commit(
            repo.generation(),
            [119; 32],
            AccountOperation::Register {
                relationship: relation(100)?,
                metadata: vec![]
            },
            &mut || Ok(())
        )
        .is_err()
    );
    assert_eq!(repo.store.root.encode(), before);
    let original = repo.account_profile()?;
    assert_eq!(repo.credits()?.used.len(), 8);
    assert!(repo.store.root.encode().len() + 73 < 32 * 1024);
    let oldkeys = repo.store.crypto.keys.clone();
    let mut forged = repo.store.root.clone();
    forged.roots[64 + 21].used[0] = 1;
    assert!(forged.check().is_err());
    let mut bad_scope = pairs[0].clone();
    bad_scope.contexts[0] = pairs[1].contexts[0];
    assert!(
        repo.resolve_context(contacts::ContextRef {
            relationship: bad_scope.id,
            context: bad_scope.contexts[0]
        })
        .is_err()
    );
    drop(repo);
    drop(oldkeys);
    let mut repo =
        RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, owner, config)?;
    assert_eq!(repo.account_profile()?.directory, original.directory);
    for (pair, r) in pairs.iter().enumerate() {
        for (local, context) in r.contexts.iter().enumerate() {
            let s = repo.contact_snapshot(contacts::ContextRef {
                relationship: r.id,
                context: *context,
            })?;
            assert_eq!(s.head.context, *context);
            assert_eq!(s.profile.contexts, r.contexts);
            assert_eq!(
                s.profile.peer.as_ref().map(|p| p.account),
                r.peer.as_ref().map(|p| p.account)
            );
            assert_eq!(
                repo.resolve_context(contacts::ContextRef {
                    relationship: r.id,
                    context: *context
                })?
                .ordinal(),
                (pair * 2 + local) as u8
            );
        }
    }
    Ok(())
}

#[test]
fn contacts_runtime6_conversion_is_one_atomic_transaction_preserves_old_rows_and_replay()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = Config::default();
    let owner = ExpectedOwner {
        account: [1; 32],
        claim: [2; 32],
    };
    let mut relation = relation(20)?;
    let mut repo = RuntimeRepository::create(
        StateDirectoryLock::acquire(dir.path())?,
        CreationClaim {
            account: owner.account,
            claim: owner.claim,
            signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
            contexts: relation.contexts,
        },
        enrollment(),
        config,
    )?;
    install(&mut repo, 0, &relation, 20)?;
    relation.active = true;
    relation.irreversible = true;
    let before = repo.store.root.encode();
    let old_roots = repo.store.root.roots.clone();
    let before_credits = repo.credits()?;
    let oldkeys = repo.store.crypto.keys.clone();
    let original_master = fs::read(dir.path().join(STATE_VAULT_KEY_FILE))?;
    let original_rows = {
        let tx = repo.store.vault.database.begin_read().map_err(db)?;
        let mut rows = Vec::new();
        for (kind, name) in [(0, NODES), (1, VALUES)] {
            let table = tx.open_table(name).map_err(db)?;
            for row in table.iter().map_err(db)? {
                let (key, value) = row.map_err(db)?;
                rows.push((kind, key.value().to_vec(), value.value().to_vec()));
            }
        }
        rows
    };
    let operation = AccountOperation::ConvertRuntime6 {
        relationship: relation.clone(),
        metadata: b"original-pair".to_vec(),
    };
    let expected = repo.generation();
    assert!(matches!(
        repo.account_commit(expected, [99; 32], operation.clone(), &mut || Err(
            Error::PolicyRejected("cancel conversion after staging")
        )),
        Err(Error::PolicyRejected(_))
    ));
    assert_eq!(repo.store.root.encode(), before);
    assert!(!repo.is_contacts());
    repo.account_commit(expected, [99; 32], operation.clone(), &mut || Ok(()))?;
    assert!(repo.is_contacts());
    assert!(std::sync::Arc::ptr_eq(&oldkeys, &repo.store.crypto.keys));
    for (slot, old) in old_roots[..types::LEGACY_ROOTS].iter().enumerate() {
        if slot == 58 {
            assert_eq!(*old, Summary::default());
            assert_eq!(repo.store.root.roots[slot].count, 1);
        } else {
            assert_eq!(repo.store.root.roots[slot], *old, "old root {slot}");
        }
    }
    assert_eq!(repo.credits()?.used, before_credits.used);
    for (c, before) in before_credits.reserved.iter().enumerate() {
        assert_eq!(repo.credits()?.reserved[c], before + 6 * 512);
    }
    assert_eq!(repo.profile()?.contexts, relation.contexts);
    let replay = repo.account_commit(expected, [99; 32], operation, &mut || {
        Err(Error::PolicyRejected("duplicate must not stage"))
    })?;
    assert!(replay.duplicate);
    let tx = repo.store.vault.database.begin_read().map_err(db)?;
    for (kind, key, raw) in original_rows {
        let table = tx
            .open_table(if kind == 0 { NODES } else { VALUES })
            .map_err(db)?;
        assert_eq!(
            table
                .get(key.as_slice())
                .map_err(db)?
                .ok_or(Error::Integrity("lost old row"))?
                .value(),
            raw
        );
    }
    drop(tx);
    assert_eq!(
        fs::read(dir.path().join(STATE_VAULT_KEY_FILE))?,
        original_master
    );
    let profile = repo.account_profile()?;
    drop(repo);
    let mut repo =
        RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?, owner, config)?;
    assert_eq!(repo.account_profile()?.incarnation, profile.incarnation);
    assert_eq!(
        repo.account_profile()?.relationships[0].metadata,
        b"original-pair"
    );
    for c in 0..2 {
        assert_eq!(
            repo.snapshot(c)?.head.context,
            relation.contexts[c as usize]
        );
    }
    let before = repo.credits()?;
    for (revision, id) in [(2, 101), (3, 102)] {
        let p = repo.profile()?;
        repo.commit(
            repo.generation(),
            [id; 32],
            RuntimeOperation::PinAuthority {
                account: owner.account,
                revision,
                raw: vec![revision as u8; 32],
                expected_policy: p.policy_generation,
            },
            &mut || Ok(()),
        )?;
    }
    let extension = repo
        .store
        .root
        .contacts
        .as_ref()
        .ok_or(Error::Integrity("extension"))?;
    assert_eq!(extension.upgrade_reserve, [5 * 512; 2]);
    let after = repo.credits()?;
    for c in 0..2 {
        assert_eq!(
            before.used[c] + before.reserved[c],
            after.used[c] + after.reserved[c]
        );
    }
    Ok(())
}

#[test]
fn contacts_legacy_fence_bytes_are_unchanged_and_account_policy_is_explicit() -> Result<()> {
    #[derive(serde::Serialize)]
    struct LegacyFence {
        context_generation: u64,
        policy_generation: u64,
        native_hash: Option<Id>,
        own_sequence: u64,
        wall: u64,
    }
    let old = LegacyFence {
        context_generation: 1,
        policy_generation: 2,
        native_hash: Some([3; 32]),
        own_sequence: 4,
        wall: 5,
    };
    let mut new = RuntimeFence {
        context_generation: 1,
        policy_generation: 2,
        native_hash: Some([3; 32]),
        own_sequence: 4,
        wall: 5,
        account_policy_generation: None,
    };
    assert_eq!(
        postcard::to_allocvec(&old).map_err(|_| Error::Bound("fixture"))?,
        postcard::to_allocvec(&new).map_err(|_| Error::Bound("fixture"))?
    );
    new.account_policy_generation = Some(1);
    assert_ne!(
        postcard::to_allocvec(&old).map_err(|_| Error::Bound("fixture"))?,
        postcard::to_allocvec(&new).map_err(|_| Error::Bound("fixture"))?
    );
    Ok(())
}

fn account_fixture() -> Result<(tempfile::TempDir, RuntimeRepository)> {
    let dir = tempfile::tempdir()?;
    let repo = RuntimeRepository::create_account(
        StateDirectoryLock::acquire(dir.path())?,
        AccountCreationClaim {
            account: [1; 32],
            claim: [2; 32],
            signing_secret: Zeroizing::new([3; 32]),
            encryption_secret: Zeroizing::new([4; 32]),
        },
        enrollment(),
        Config::default(),
    )?;
    Ok((dir, repo))
}
#[test]
fn contacts_partial_renewal_stays_inactive_across_reopen_without_resetting_other_pair()->Result<()> {
    let (dir,mut repo)=account_fixture()?;
    let mut selected=None;
    for (i,n) in [20,40].into_iter().enumerate(){
        let r=relation(n)?;
        repo.account_commit(repo.generation(),[n+10;32],AccountOperation::Register{relationship:r.clone(),metadata:vec![n]},&mut ||Ok(()))?;
        install(&mut repo,i,&r,n)?;if i==1{selected=Some(r);}
    }
    let c=selected.ok_or(Error::Integrity("fixture relationship"))?;
    let change=|transition|AccountOperation::SaveRelationship{relationship:c.id,expected_metadata:*blake3::hash(&[40]).as_bytes(),metadata:vec![40],transition};
    let b=repo.snapshot(0)?;
    repo.account_commit(repo.generation(),[110;32],change(RelationshipTransition::BeginRenewal),&mut ||Ok(()))?;
    assert!(!repo.relationship_ready(2)?);assert!(repo.relationship_ready(0)?);
    let policy=repo.snapshot(2)?.profile.policy_generation;
    repo.account_commit(repo.generation(),[111;32],change(RelationshipTransition::BeginRenewal),&mut ||Ok(()))?;
    assert_eq!(repo.snapshot(2)?.profile.policy_generation,policy);
    let s=repo.snapshot(2)?;
    repo.commit(repo.generation(),[112;32],RuntimeOperation::RenewConsent{context:2,fence:s.fence(5),
        expected_ref:history_types::hash_parts(b"kg:od2:consent\0",&[&s.spec.consent]),raw:vec![18]},&mut ||Ok(()))?;
    assert!(!repo.relationship_ready(2)?);assert!(repo.relationship_ready(0)?);
    drop(repo);
    let mut repo=RuntimeRepository::open(StateDirectoryLock::acquire(dir.path())?,ExpectedOwner{account:[1;32],claim:[2;32]},Config::default())?;
    assert!(!repo.relationship_ready(2)?);assert!(repo.relationship_ready(0)?);
    let before=repo.generation();
    assert!(repo.account_commit(before,[113;32],change(RelationshipTransition::FinishRenewal{consents:[[9;32];2]}),&mut ||Ok(())).is_err());
    assert_eq!(repo.generation(),before);assert!(!repo.relationship_ready(2)?);
    let s=repo.snapshot(3)?;
    repo.commit(repo.generation(),[114;32],RuntimeOperation::RenewConsent{context:3,fence:s.fence(5),
        expected_ref:history_types::hash_parts(b"kg:od2:consent\0",&[&s.spec.consent]),raw:vec![19]},&mut ||Ok(()))?;
    let consents=[*blake3::hash(&repo.snapshot(2)?.spec.consent).as_bytes(),*blake3::hash(&repo.snapshot(3)?.spec.consent).as_bytes()];
    repo.account_commit(repo.generation(),[115;32],change(RelationshipTransition::FinishRenewal{consents}),&mut ||Ok(()))?;
    assert!(repo.relationship_ready(2)?);assert!(repo.relationship_ready(0)?);
    assert_eq!(repo.snapshot(0)?.head.generation,b.head.generation);
    assert_eq!(repo.snapshot(0)?.profile.policy_generation,b.profile.policy_generation);
    println!("PARTIAL_RENEWAL pair_paused_across_reopen=true other_pair_unchanged=true wrong_finish_refused=true exact_finish=true");
    Ok(())
}
#[test]
fn contacts_pair_policy_isolation_and_shared_authority_fence_are_distinct() -> Result<()> {
    let (_dir, mut repo) = account_fixture()?;
    for (i, n) in [20, 40].into_iter().enumerate() {
        let r = relation(n)?;
        repo.account_commit(
            repo.generation(),
            [n + 10; 32],
            AccountOperation::Register {
                relationship: r.clone(),
                metadata: vec![n],
            },
            &mut || Ok(()),
        )?;
        install(&mut repo, i, &r, n)?;
    }
    let b = repo.snapshot(0)?;
    let c = repo.snapshot(2)?;
    let old_account = c.account_policy_generation;
    repo.commit(
        repo.generation(),
        [110; 32],
        RuntimeOperation::RenewConsent {
            context: 2,
            fence: c.fence(5),
            expected_ref: history_types::hash_parts(b"kg:od2:consent\0", &[&c.spec.consent]),
            raw: vec![18],
        },
        &mut || Ok(()),
    )?;
    let b_after = repo.snapshot(0)?;
    let c_after = repo.snapshot(2)?;
    assert_eq!(
        b_after.profile.policy_generation,
        b.profile.policy_generation
    );
    assert_eq!(b_after.head.generation, b.head.generation);
    assert_eq!(
        c_after.profile.policy_generation,
        c.profile.policy_generation + 1
    );
    assert_eq!(c_after.account_policy_generation, old_account);
    let c_pin = c_after
        .profile
        .peer
        .as_ref()
        .ok_or(Error::Integrity("fixture peer"))?;
    repo.commit(
        repo.generation(),
        [111; 32],
        RuntimeOperation::PinAuthority {
            account: c_pin.account,
            revision: c_pin.revision + 1,
            raw: vec![19; 32],
            expected_policy: c_after.profile.policy_generation,
        },
        &mut || Ok(()),
    )?;
    assert_eq!(repo.snapshot(0)?.head.generation, b.head.generation);
    assert_eq!(
        repo.snapshot(0)?.profile.policy_generation,
        b.profile.policy_generation
    );
    let own = repo.profile()?;
    repo.commit(
        repo.generation(),
        [112; 32],
        RuntimeOperation::PinAuthority {
            account: own.account,
            revision: own.enrollment.authority_revision + 1,
            raw: vec![20; 32],
            expected_policy: own.policy_generation,
        },
        &mut || Ok(()),
    )?;
    let own_after = repo.account_profile()?;
    assert_eq!(
        Some(own_after.policy_generation),
        old_account.map(|g| g + 1)
    );
    assert!(repo.snapshot(0)?.profile.policy_generation > b.profile.policy_generation);
    assert!(repo.snapshot(2)?.profile.policy_generation > c_after.profile.policy_generation);
    let before = repo.store.root.encode();
    let mut staged = false;
    assert!(matches!(
        repo.commit(
            repo.generation(),
            [113; 32],
            RuntimeOperation::RenewConsent {
                context: 0,
                fence: b.fence(5),
                expected_ref: history_types::hash_parts(b"kg:od2:consent\0", &[&b.spec.consent]),
                raw: vec![21]
            },
            &mut || {
                staged = true;
                Ok(())
            }
        ),
        Err(Error::StaleGeneration)
    ));
    assert!(!staged);
    assert_eq!(repo.store.root.encode(), before);
    Ok(())
}
#[test]
fn contacts_pending_cancel_and_irreversible_retirement_preserve_capacity_provenance() -> Result<()>
{
    let (_dir, mut repo) = account_fixture()?;
    let mut r = relation(20)?;
    r.peer = None;
    repo.account_commit(
        repo.generation(),
        [90; 32],
        AccountOperation::Register {
            relationship: r.clone(),
            metadata: vec![1],
        },
        &mut || Ok(()),
    )?;
    let cancel = AccountOperation::SaveRelationship {
        relationship: r.id,
        expected_metadata: *blake3::hash(&[1]).as_bytes(),
        metadata: vec![],
        transition: RelationshipTransition::CancelPending,
    };
    let expected = repo.generation();
    repo.account_commit(expected, [91; 32], cancel.clone(), &mut || Ok(()))?;
    assert!(repo.account_profile()?.directory.relationships.is_empty());
    assert!(repo.context_ids()?.is_empty());
    assert!(
        repo.account_commit(expected, [91; 32], cancel, &mut || Err(
            Error::PolicyRejected("replay")
        ))?
        .duplicate
    );
    let r = relation(40)?;
    repo.account_commit(
        repo.generation(),
        [92; 32],
        AccountOperation::Register {
            relationship: r.clone(),
            metadata: vec![2],
        },
        &mut || Ok(()),
    )?;
    let change = |transition| AccountOperation::SaveRelationship {
        relationship: r.id,
        expected_metadata: *blake3::hash(&[2]).as_bytes(),
        metadata: vec![2],
        transition,
    };
    repo.account_commit(
        repo.generation(),
        [93; 32],
        change(RelationshipTransition::StartInstall),
        &mut || Ok(()),
    )?;
    assert!(
        repo.account_commit(
            repo.generation(),
            [94; 32],
            change(RelationshipTransition::CancelPending),
            &mut || Ok(())
        )
        .is_err()
    );
    repo.account_commit(
        repo.generation(),
        [95; 32],
        change(RelationshipTransition::RetireFailed),
        &mut || Ok(()),
    )?;
    let retained = repo.account_profile()?;
    assert!(retained.directory.relationships[0].retired);
    assert!(retained.directory.relationships[0].irreversible);
    assert_eq!(retained.directory.relationships[0].contexts, r.contexts);
    let next = relation(60)?;
    repo.account_commit(
        repo.generation(),
        [96; 32],
        AccountOperation::Register {
            relationship: next,
            metadata: vec![3],
        },
        &mut || Ok(()),
    )?;
    assert_eq!(repo.account_profile()?.directory.relationships.len(), 2);
    Ok(())
}
