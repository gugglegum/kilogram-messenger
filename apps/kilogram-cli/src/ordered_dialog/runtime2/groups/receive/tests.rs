//! Real Owner2/Vault and OpenMLS. The driver models the order of already
//! authenticated carrier turns; the desktop test covers live carrier admission.
use super::*;
use kilogram_identity::{
    AccountRootState, DeviceCapability, DeviceEncryptionIdentity, DeviceIdentity,
};
use std::path::Path;

struct Member {
    root: AccountRootState,
    device: DeviceIdentity,
    certificate: kilogram_identity::DeviceCertificate,
    encryption: [u8; 32],
    claim: Id,
}

impl Member {
    fn new(base: &Path, name: &str, marker: u8) -> Result<Self> {
        let root = AccountRootState::create(base.join(name))?;
        let device = DeviceIdentity::generate()?;
        let encryption = [marker; 32];
        let certificate = root.issue_device_certificate(
            device.device_id(),
            DeviceEncryptionIdentity::from_secret_bytes(encryption).public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        Ok(Self {
            root,
            device,
            certificate,
            encryption,
            claim: [marker + 50; 32],
        })
    }

    fn credential(&self) -> Result<wire::RootVerifiedCredential> {
        Ok(wire::RootVerifiedCredential::from_parts(
            self.certificate.clone(),
            self.root.authority_snapshot()?,
        )?)
    }

    fn enrollment(&self) -> Result<db::RuntimeEnrollment> {
        let authority = self.root.authority_snapshot()?;
        Ok(db::RuntimeEnrollment {
            device: *self.device.device_id().as_bytes(),
            certificate: self.certificate.encode()?,
            authority: authority.encode()?,
            authority_revision: authority.revision(),
        })
    }

    fn owner(&self, path: &Path, new: bool) -> Result<Owner2> {
        let lock = kilogram_state::StateDirectoryLock::acquire(path)?;
        let account = *self.certificate.account_id().as_bytes();
        let cfg = db::Config::default();
        let mut repository = if new {
            db::RuntimeRepository::create_account(
                lock,
                db::AccountCreationClaim {
                    account,
                    claim: self.claim,
                    signing_secret: zeroize::Zeroizing::new(self.device.secret_bytes()),
                    encryption_secret: zeroize::Zeroizing::new(self.encryption),
                },
                self.enrollment()?,
                cfg,
            )?
        } else {
            db::RuntimeRepository::open(
                lock,
                db::ExpectedOwner {
                    account,
                    claim: self.claim,
                },
                cfg,
            )?
        };
        if new {
            let layout = repository.attachment_layout()?;
            repository.account_commit(
                layout.generation,
                [151; 32],
                db::AccountOperation::InitializeAttachments(db::AttachmentUpgrade {
                    source_generation: layout.generation,
                    source_digest: layout.digest,
                    token: [151; 32],
                }),
                &mut || Ok(()),
            )?;
            let layout = repository.groups_layout()?;
            repository.account_commit(
                layout.generation,
                [152; 32],
                db::AccountOperation::InitializeGroups(store::GroupsUpgrade {
                    source_generation: layout.generation,
                    source_digest: layout.digest,
                    token: [152; 32],
                }),
                &mut || Ok(()),
            )?;
        }
        Owner2::new(
            repository,
            kilogram_transport_iroh::ordered2::RouteConfig2 {
                policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
                bind: Some("127.0.0.1:0".parse()?),
                relay: None,
            }
            .into(),
            vec![],
        )
    }
}

fn disposable() -> Result<tempfile::TempDir> {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .context("Workspace fixture directory")?
        .join(".tmp/usable-peer-chat/native-group-corrections");
    std::fs::create_dir_all(&parent)?;
    Ok(tempfile::Builder::new()
        .prefix("groups-")
        .tempdir_in(parent)?)
}

fn record(owner: &Owner2, id: Id) -> Result<Record> {
    owner
        .repository
        .group_record(id)?
        .context("group fixture record")
}

fn install(
    owner: &mut Owner2,
    genesis: &Signed<group::Genesis>,
    head: Head,
    local: Signed<group::Leaf>,
    roster: group::Roster,
    work: &WorkingMls,
) -> Result<()> {
    let mut record = fresh(genesis.clone(), head);
    record.phase = Phase::Active;
    record.local = Some(local);
    record.roster = roster;
    let mut change = Change::new(record);
    change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
    owner.save_group(change)
}

#[test]
fn group_file_durable_original_and_partial_copy_survive_reopen() -> Result<()> {
    use db::group_attachments::{Change as FileChange, Copy, FileRecord, Intent, State};
    use kilogram_protocol::group_files_v1::{self as file, GroupFileBinding, GroupFileDescriptor, GroupFileScope};
    use db::attachment_store::{AttachmentStore, ImportSource};

    let Base { dir, a, b, mut creator, mut continuing, id, head, .. } = Base::new()?;
    for owner in [&mut creator, &mut continuing] {
        let layout = owner.repository.group_files_layout()?;
        owner.repository.account_commit(layout.generation, [153; 32],
            db::AccountOperation::InitializeGroupFiles(store::GroupsUpgrade {
                source_generation: layout.generation, source_digest: layout.digest, token: [153; 32],
            }), &mut || Ok(()))?;
    }

    let roster = record(&creator, id)?;
    let own = roster.local.as_ref().context("Author leaf")?;
    let (scope, audience) = GroupFileScope::from_roster(head, own, &roster.roster)?;
    let source = dir.path().join("original.bin");
    let bytes = (0..256 * 1024 + 73).map(|index| (index % 251) as u8).collect::<Vec<_>>();
    std::fs::write(&source, &bytes)?;
    let author_home = dir.path().join("a");
    let store = AttachmentStore::under_profile(&author_home)?;
    let object = [166; 32];
    let attachment = [167; 32];
    let request = [168; 16];
    let intent = Intent { group: id, head, request, object, revision: 2 };
    creator.change_group_file(FileChange::Reserve(Copy {
        object, attachment, scope, revision: 1, state: State::Importing, size: bytes.len() as u64,
    }))?;
    store.reserve_object(object)?;
    let descriptor = store.import(object, GroupFileBinding::new(attachment, scope, bytes.len() as u64)?,
        ImportSource::open(&source)?, || false)?;
    creator.change_group_file(FileChange::Ready { object, revision: 1, file: FileRecord::new(audience, &descriptor)? })?;
    creator.change_group_file(FileChange::Remember(intent))?;
    std::fs::write(&source, b"changed after Ready")?;
    drop(creator);
    let mut creator = a.owner(&author_home, false)?;
    assert!(creator.group_file_request(intent)?.is_none());
    assert_eq!(creator.repository.group_file_intent(object)?, Some(intent));
    assert!(record(&creator, id)?.events.is_empty());
    let durable_work = creator.group_protect(id)?;
    let signed = file::FileEvent { scope, request, sequence: 1, previous: None, parents: Default::default(),
        descriptor: descriptor.digest()? }.sign(&a.device)?;
    let event = file::event_id(&signed)?;
    let ciphertext = group::Limited::new(durable_work.encrypt_file(own, &signed, &descriptor)?)?;
    let packet = creator.group_packet(id, head, [0; 32], Payload::File { event, ciphertext: ciphertext.clone() })?;
    let wire_id = group::frame_id(&packet)?;
    let recipient = peer(&b.credential()?);
    let mut next = Change::edit(roster)?;
    store_event(&mut next, event, Application::File(signed), Some(1),
        group::Limited::new(vec![(recipient, Delivery::Queued)])?)?;
    next.apply.request = Some(RequestReceipt { id: request, intent: intent.digest()?, event });
    next.apply.secrets = SecretChange::Replace(durable_work.snapshot()?.to_vec());
    next.queue(packet.clone(), &[recipient], Some(event), false)?;
    next.file = Some(FileChange::Publish { intent, event });
    creator.save_group(next)?;

    // Drop the reply. The recovered author finds the original before B returns.
    drop(creator);
    let mut creator = a.owner(&author_home, false)?;
    assert_eq!(creator.group_file_request(intent)?, Some(event));
    assert!(creator.group_file_request(Intent { revision: 3, ..intent }).is_err());
    let conflict = creator.send_group(id, head, request, "different message type".into()).unwrap_err();
    assert!(conflict.to_string().contains("другим сообщением"));
    assert_eq!(creator.repository.group_packet(id, wire_id)?, packet);
    assert_eq!(creator.repository.group_file_copies()?.len(), 1);
    assert!(continuing.repository.group_event(id, event)?.is_none());
    let author = peer(&a.credential()?);
    // The test orders an authenticated carrier turn without a socket.
    continuing.group_ingest_from(author, packet.clone())?.context("File receipt")?;
    continuing.group_ingest_from(author, packet)?.context("Repeated receipt")?;
    assert_eq!(record(&continuing, id)?.events.len(), 1);
    assert!(continuing.repository.group_file_copies()?.is_empty());

    let receiver = [169; 32];
    continuing.change_group_file(FileChange::Download { group: id, event, object: receiver })?;
    let receiver_home = dir.path().join("b");
    let destination = AttachmentStore::under_profile(&receiver_home)?;
    destination.reserve_object(receiver)?;
    let (_, received) = continuing.group_file_descriptor(id, event)?;
    assert_eq!(received.digest()?, descriptor.digest()?);
    let manifest_bytes = store.read_manifest(object, &descriptor)?;
    let mut wrong_manifest = manifest_bytes.clone();
    wrong_manifest[0] ^= 1;
    assert!(destination.store_uncommitted_manifest(receiver, &received, &wrong_manifest).is_err());
    destination.store_uncommitted_manifest(receiver, &received, &manifest_bytes)?;
    continuing.change_group_file(FileChange::Part { object: receiver, revision: 1, index: None })?;
    let manifest = destination.read_open_manifest(receiver, &received)?;
    destination.store_uncommitted_chunk(receiver, &received, &manifest, 0, &store.read_chunk(object, &manifest, 0)?)?;
    continuing.change_group_file(FileChange::Part { object: receiver, revision: 2, index: Some(0) })?;
    let last = store.read_chunk(object, &manifest, 1)?;
    assert!(destination.store_uncommitted_chunk(receiver, &received, &manifest, 0, &last).is_err());
    let partial = receiver_home.join("attachments-v1").join(hex(&receiver)).join("001");
    std::fs::write(&partial, &last[..12])?;
    drop(continuing);
    let mut continuing = b.owner(&receiver_home, false)?;
    let copy = continuing.group_copy(id, receiver)?;
    assert!(matches!(copy.state, State::Download(row) if row.manifest && row.has(0) && !row.has(1)));
    assert_eq!(std::fs::read(&partial)?, last[..12]);
    destination.store_uncommitted_chunk(receiver, &received, &manifest, 1, &last)?;
    assert_eq!(std::fs::read(&partial)?, last);
    continuing.change_group_file(FileChange::Part { object: receiver, revision: 3, index: Some(1) })?;
    destination.verify(receiver, &received, || false)?;
    continuing.change_group_file(FileChange::Verified { object: receiver, revision: 4, deadline: now()? + 60 })?;
    let selected = continuing.group_copy(id, receiver)?;
    continuing.change_group_file(FileChange::Reported { object: receiver, revision: selected.revision, head })?;
    assert_eq!(continuing.group_copy(id, receiver)?.revision, selected.revision);
    let saved = dir.path().join("saved.bin");
    continuing.start_files(&receiver_home)?;
    let export = [170; 32];
    continuing.export_group_file(id, event, receiver, selected.revision, export, saved.to_string_lossy().into(), None)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while continuing.group_export_status(id, export)?.0 == "writing" {
        ensure!(std::time::Instant::now() < deadline, "Group export completion deadline");
        continuing.poll_file_io();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(continuing.group_export_status(id, export)?.0, "saved");
    continuing.finish_files();
    assert_eq!(std::fs::read(&saved)?, bytes);
    let wrong = GroupFileDescriptor::new(attachment, file::GroupFileScope { audience: [0; 32], ..scope },
        received.metadata.clone(), received.plaintext_digest, received.manifest_digest,
        zeroize::Zeroizing::new(*received.key()));
    assert!(destination.verify(receiver, &wrong, || false).is_err());
    let wrong_key = GroupFileDescriptor::new(attachment, scope, received.metadata.clone(),
        received.plaintext_digest, received.manifest_digest, zeroize::Zeroizing::new([173; 32]));
    assert!(destination.verify(receiver, &wrong_key, || false).is_err());

    // Reserve the ordinary export without running its job to model loss of
    // the local result. Reopen must expose Unknown and keep both copies.
    let ambiguous = [171; 32];
    let unchanged = dir.path().join("unchanged.bin");
    std::fs::write(&unchanged, b"prior contents")?;
    continuing.change_file(db::AttachmentChange::BeginExport {
        object: receiver, revision: continuing.group_copy(id, receiver)?.revision,
        id: ambiguous, destination: unchanged.to_string_lossy().into(), replace: false,
    })?;
    drop(continuing);
    let mut continuing = b.owner(&receiver_home, false)?;
    continuing.start_files(&receiver_home)?;
    assert_eq!(continuing.group_export_status(id, ambiguous)?, ("unknown", false));
    assert!(!continuing.repository.can_archive_group_files(id)?);
    let selected = continuing.group_copy(id, receiver)?;
    let other_path = dir.path().join("unexecuted.bin");
    assert!(continuing.export_group_file(id, event, receiver, selected.revision, [172; 32],
        other_path.to_string_lossy().into(), None).is_err());
    assert!(continuing.retire_group_file(id, receiver, selected.revision).is_err());
    assert!(!other_path.exists());
    assert_eq!(std::fs::read(&unchanged)?, b"prior contents");
    continuing.change_file(db::AttachmentChange::AcknowledgeGroupExport {
        group: id, id: ambiguous, manual: true,
    })?;
    assert_eq!(continuing.group_export_status(id, ambiguous)?, ("absent", false));
    assert!(continuing.repository.can_archive_group_files(id)?);
    continuing.finish_files();
    println!("GROUP_FILE_ORIGINAL event={} wire={} verified={}", hex(&event), hex(&wire_id), hex(&received.plaintext_digest));
    Ok(())
}

struct Base {
    dir: tempfile::TempDir,
    a: Member,
    b: Member,
    c: Member,
    d: Member,
    creator: Owner2,
    alternate: Owner2,
    continuing: Owner2,
    id: Id,
    head: Head,
    c_leaf: Id,
    d_leaf: Id,
}

impl Base {
    fn new() -> Result<Self> {
        let dir = disposable()?;
        let path = dir.path();
        let a = Member::new(path, "a-root", 11)?;
        let b = Member::new(path, "b-root", 12)?;
        let c = Member::new(path, "c-root", 13)?;
        let d = Member::new(path, "d-root", 14)?;
        let mut creator = a.owner(&path.join("a"), true)?;
        let mut alternate = a.owner(&path.join("a-fork"), true)?;
        let mut continuing = b.owner(&path.join("b"), true)?;
        let id = [121; 32];
        let signer = peer(&a.credential()?);
        let genesis = Signed::new(
            &a.device,
            group::GENESIS,
            group::Genesis {
                group: id,
                title: "Shared disposable group".into(),
                creator: signer,
            },
            1024,
        )?;
        let aw = WorkingMls::empty(id);
        let bw = WorkingMls::empty(id);
        let al = aw.create_leaf(&a.device, signer, [1; 32], [0; 32])?;
        let bl = bw.create_leaf(&b.device, peer(&b.credential()?), [2; 32], [102; 32])?;
        aw.create(&al)?;
        let (mut head, _, welcome) = aw.add(&al, &bl, &bw.key_package(&bl)?)?;
        let mut roster = group::Roster::new(vec![al.clone(), bl.clone()])?;
        bw.welcome(&welcome, signer, &bl, head, &roster)?;
        for (marker, member) in [(3u8, &c), (4u8, &d)] {
            let invited = WorkingMls::empty(id);
            let leaf = invited.create_leaf(
                &member.device,
                peer(&member.credential()?),
                [marker; 32],
                [100 + marker; 32],
            )?;
            let (next, commit, _) = aw.add(&al, &leaf, &invited.key_package(&leaf)?)?;
            let previous_roster = roster.clone();
            roster.push(leaf.clone())?;
            bw.advance(
                signer,
                &group::Transition {
                    group: id,
                    parent: head,
                    head: next,
                    previous_roster,
                    roster: roster.clone(),
                    commit: group::Limited::new(commit)?,
                    change: group::Change::Add {
                        invitation: leaf.data.invitation,
                        member: leaf.data.id,
                    },
                },
            )?;
            head = next;
        }
        let c_leaf = roster[2].data.id;
        let d_leaf = roster[3].data.id;
        install(
            &mut creator,
            &genesis,
            head,
            al.clone(),
            roster.clone(),
            &aw,
        )?;
        install(&mut alternate, &genesis, head, al, roster.clone(), &aw)?;
        install(&mut continuing, &genesis, head, bl, roster, &bw)?;
        Ok(Self {
            dir,
            a,
            b,
            c,
            d,
            creator,
            alternate,
            continuing,
            id,
            head,
            c_leaf,
            d_leaf,
        })
    }
}

fn next(owner: &mut Owner2, target: Peer) -> Result<Packet> {
    for _ in 0..8 {
        if let Some(packet) = owner.group_outgoing_for(0, target)? {
            return Ok(packet);
        }
    }
    anyhow::bail!("group packet missing")
}

// Set retry deadlines on real persisted debts without changing time or forging
// a recipient acknowledgement. Production maintenance resolves the outcomes.
fn set_fixture_deadlines(owner: &mut Owner2, id: Id, expires: u64) -> Result<()> {
    let mut change = Change::edit(record(owner, id)?)?;
    assert!(!change.apply.record.debts.is_empty());
    for debt in change.apply.record.debts.iter_mut() {
        debt.expires = expires;
    }
    owner.save_group(change)
}

fn deliver_control(sender: &mut Owner2, receiver: &mut Owner2, from: Peer, to: Peer) -> Result<()> {
    let advance = next(sender, to)?;
    assert!(matches!(advance.data.payload, Payload::Advance(_)));
    let receipt = receiver
        .group_ingest_from(from, advance)?
        .context("transition receipt")?;
    assert!(matches!(
        receipt.data.payload,
        Payload::Receipt {
            delivery: Delivery::Stored,
            ..
        }
    ));
    sender.group_ingest_from(to, receipt)?;
    Ok(())
}

#[test]
fn groups_correction_advanced_forks_find_the_retained_ancestor() -> Result<()> {
    for both_advanced in [false, true] {
        let Base {
            dir,
            a,
            b,
            mut creator,
            mut alternate,
            mut continuing,
            id,
            head,
            c_leaf,
            d_leaf,
            ..
        } = Base::new()?;
        let alice = peer(&a.credential()?);
        let bob = peer(&b.credential()?);
        let unchanged = record(&creator, id)?;
        assert!(
            creator
                .group_ingest_from(bob, next(&mut continuing, alice)?)?
                .is_none()
        );
        assert_eq!(record(&creator, id)?, unchanged);
        creator.exclude_group_member(id, head, c_leaf)?;
        alternate.exclude_group_member(id, head, d_leaf)?;
        deliver_control(&mut alternate, &mut continuing, alice, bob)?;
        let a_first = record(&creator, id)?.head;
        let b_first = record(&continuing, id)?.head;
        assert_ne!(a_first, b_first);
        creator.exclude_group_member(id, a_first, d_leaf)?;
        if both_advanced {
            alternate.exclude_group_member(id, b_first, c_leaf)?;
            deliver_control(&mut alternate, &mut continuing, alice, bob)?;
        }
        let ah = record(&creator, id)?.head;
        let bh = record(&continuing, id)?.head;
        assert!(ah.epoch > head.epoch + 1);
        assert_eq!(ah.epoch == bh.epoch, both_advanced);
        for owner in [&mut creator, &mut alternate] {
            set_fixture_deadlines(owner, id, now()? - 1)?;
            owner.group_view()?;
            assert!(record(owner, id)?.debts.is_empty());
        }
        assert!(record(&continuing, id)?.debts.is_empty());
        assert!(creator.leases.iter().all(Option::is_none));
        assert!(continuing.leases.iter().all(Option::is_none));

        let hint = next(&mut continuing, alice)?;
        assert!(
            matches!(&hint.data.payload, Payload::HeadHint { ancestors } if ancestors.contains(&head))
        );
        let a_proof = creator
            .group_ingest_from(bob, hint)?
            .context("proof from common parent")?;
        assert!(
            matches!(&a_proof.data.payload, Payload::DecisionEvidence(decision)
            if decision.parent() == head && decision_head(decision)? == a_first)
        );
        let b_proof = continuing
            .group_ingest_from(alice, a_proof)?
            .context("reciprocal proof")?;
        assert!(
            matches!(&b_proof.data.payload, Payload::DecisionEvidence(decision)
            if decision.parent() == head && decision_head(decision)? == b_first)
        );
        if both_advanced {
            // Model a lost final reply. An ordinary hint from the other
            // branch still elicits the retained fork proof after restart.
            drop(continuing);
            continuing = b.owner(&dir.path().join("b"), false)?;
            let retry = next(&mut creator, bob)?;
            assert!(matches!(retry.data.payload, Payload::HeadHint { .. }));
            let answer = continuing
                .group_ingest_from(alice, retry)?
                .context("persisted conflict proof")?;
            assert!(
                matches!(&answer.data.payload, Payload::DecisionEvidence(decision)
                if decision.parent() == head && decision_head(decision)? == b_first)
            );
            creator.group_ingest_from(bob, answer)?;
        } else {
            creator.group_ingest_from(bob, b_proof)?;
        }
        let ac = record(&creator, id)?;
        let bc = record(&continuing, id)?;
        assert_eq!((ac.phase, bc.phase), (Phase::Conflict, Phase::Conflict));
        assert_eq!((ac.head, bc.head), (ah, bh));
        assert_eq!(ac.conflict, continuing.group_child(&bc, head)?);
        assert_eq!(bc.conflict, creator.group_child(&ac, head)?);
        drop(creator);
        drop(continuing);
        let mut creator = a.owner(&dir.path().join("a"), false)?;
        let mut continuing = b.owner(&dir.path().join("b"), false)?;
        assert_eq!(record(&creator, id)?, ac);
        assert_eq!(record(&continuing, id)?, bc);
        assert!(creator.send_group(id, ah, [47; 16], "held".into()).is_err());
        assert!(
            continuing
                .send_group(id, bh, [48; 16], "held".into())
                .is_err()
        );
        assert!(creator.group_outgoing_for(0, bob)?.is_none());
        assert!(continuing.group_outgoing_for(0, alice)?.is_none());
        println!(
            "GROUP_CORRECTION_ANCESTOR both_advanced={both_advanced} epochs={}/{} rooted={} reopened=true",
            ah.epoch, bh.epoch, head.epoch
        );
    }
    Ok(())
}

#[test]
fn groups_correction_retained_locator_walks_a_linear_chain() -> Result<()> {
    let Base {
        a,
        b,
        mut creator,
        mut continuing,
        id,
        head,
        c_leaf,
        d_leaf,
        dir: _dir,
        ..
    } = Base::new()?;
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    creator.exclude_group_member(id, head, c_leaf)?;
    let first = record(&creator, id)?.head;
    creator.exclude_group_member(id, first, d_leaf)?;
    let second = record(&creator, id)?.head;
    creator.leave_group(id, second)?;
    let terminal = record(&creator, id)?.head;
    set_fixture_deadlines(&mut creator, id, now()? - 1)?;
    creator.group_view()?;
    for (parent, child) in [(head, first), (first, second), (second, terminal)] {
        let proof = creator
            .group_ingest_from(bob, next(&mut continuing, alice)?)?
            .context("next retained decision")?;
        assert!(
            matches!(&proof.data.payload, Payload::DecisionEvidence(decision)
            if decision.parent() == parent && decision_head(decision)? == child)
        );
        continuing.group_ingest_from(alice, proof)?;
        let actual = record(&continuing, id)?;
        assert_eq!(actual.head, child);
        assert!(actual.conflict.is_none());
    }
    assert_eq!(record(&continuing, id)?.phase, Phase::Closed);
    assert!(continuing.repository.group_secrets(id)?.is_none());
    println!(
        "GROUP_CORRECTION_LINEAR first={} second={} terminal={}",
        first.epoch, second.epoch, terminal.epoch
    );
    Ok(())
}

#[test]
fn groups_correction_window_exhaustion_is_a_notice_without_quarantine() -> Result<()> {
    let Base {
        a,
        b,
        mut creator,
        mut alternate,
        mut continuing,
        id,
        head,
        c_leaf,
        d_leaf,
        dir: _dir,
        ..
    } = Base::new()?;
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    creator.exclude_group_member(id, head, c_leaf)?;
    alternate.exclude_group_member(id, head, d_leaf)?;
    deliver_control(&mut alternate, &mut continuing, alice, bob)?;
    // Model the retained-window boundary by removing the common predecessor
    // from one real Vault index using the normal bounded retirement operation.
    let mut trimmed = Change::edit(record(&creator, id)?)?;
    let row = *trimmed
        .apply
        .record
        .transitions
        .first()
        .context("shared ancestor entry")?;
    assert_eq!(row.0, head);
    trimmed
        .apply
        .record
        .transitions
        .retain(|entry| *entry != row);
    trimmed.apply.retire_transition = Some(row.2);
    creator.save_group(trimmed)?;
    let retained = record(&creator, id)?;
    assert!(
        creator
            .group_ingest_from(bob, next(&mut continuing, alice)?)?
            .is_none()
    );
    assert!(
        creator.group_view()?["groups"][0]["members"]
            .as_array()
            .context("member view")?
            .iter()
            .any(|member| member["peer"]["device"] == hex(&bob.device)
                && member["route"] == "ChainUnavailable")
    );
    assert_eq!(record(&creator, id)?, retained);
    assert_eq!(retained.phase, Phase::Active);
    println!(
        "GROUP_CORRECTION_WINDOW trimmed_evidence=true signed_locator_notice=true no_quarantine=true"
    );
    Ok(())
}

#[test]
fn groups_correction_verified_forks_follow_normal_head_hints() -> Result<()> {
    for terminal in [false, true] {
        let Base {
            dir,
            a,
            b,
            mut creator,
            mut alternate,
            mut continuing,
            id,
            head,
            c_leaf,
            d_leaf,
            ..
        } = Base::new()?;
        let alice = peer(&a.credential()?);
        let bob = peer(&b.credential()?);
        if terminal {
            creator.leave_group(id, head)?;
        } else {
            creator.exclude_group_member(id, head, c_leaf)?;
        }
        alternate.exclude_group_member(id, head, d_leaf)?;
        // Establish Bob's genuine other branch via its pending Commit.
        let packet = next(&mut alternate, bob)?;
        let receipt = continuing
            .group_ingest_from(alice, packet)?
            .context("parent receipt")?;
        alternate.group_ingest_from(bob, receipt)?;
        let ah = record(&creator, id)?.head;
        let bh = record(&continuing, id)?.head;
        assert_eq!(ah.epoch, bh.epoch);
        assert_ne!(ah.id, bh.id);
        let unchanged = record(&creator, id)?;
        for advertised in [
            ah,
            Head {
                epoch: ah.epoch + 1,
                id: [7; 32],
            },
            Head {
                epoch: ah.epoch,
                id: [8; 32],
            },
        ] {
            let hint = continuing.group_packet(
                id,
                advertised,
                alice.device,
                Payload::HeadHint {
                    ancestors: Default::default(),
                },
            )?;
            let _ = creator.group_ingest_from(bob, hint)?;
            assert_eq!(record(&creator, id)?, unchanged);
        }
        let hint = next(&mut continuing, alice)?;
        assert!(matches!(hint.data.payload, Payload::HeadHint { .. }));
        let proof = creator
            .group_ingest_from(bob, hint)?
            .context("same epoch proof")?;
        assert!(matches!(proof.data.payload, Payload::DecisionEvidence(_)));
        let answer = continuing
            .group_ingest_from(alice, proof)?
            .context("reciprocal proof")?;
        assert!(matches!(answer.data.payload, Payload::DecisionEvidence(_)));
        creator.group_ingest_from(bob, answer)?;
        let ac = record(&creator, id)?;
        let bc = record(&continuing, id)?;
        assert_eq!((ac.phase, bc.phase), (Phase::Conflict, Phase::Conflict));
        assert_eq!(
            ac.conflict.as_ref(),
            continuing.group_child(&bc, head)?.as_ref()
        );
        assert_eq!(
            bc.conflict.as_ref(),
            creator.group_child(&ac, head)?.as_ref()
        );
        assert!(creator.group_outgoing_for(0, bob)?.is_none());
        drop(creator);
        drop(continuing);
        let mut creator = a.owner(&dir.path().join("a"), false)?;
        let continuing = b.owner(&dir.path().join("b"), false)?;
        assert_eq!(record(&creator, id)?, ac);
        assert_eq!(record(&continuing, id)?, bc);
        assert!(creator.send_group(id, ah, [47; 16], "held".into()).is_err());
        println!(
            "GROUP_CORRECTION_FORK terminal={terminal} epoch={} reciprocal=true reopened=true",
            ah.epoch
        );
    }
    Ok(())
}

#[test]
fn groups_correction_close_keeps_preceding_commit_across_reopen() -> Result<()> {
    let Base {
        dir,
        a,
        b,
        mut creator,
        continuing,
        id,
        head,
        d_leaf,
        ..
    } = Base::new()?;
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    creator.exclude_group_member(id, head, d_leaf)?;
    let intermediate = record(&creator, id)?.head;
    creator.leave_group(id, intermediate)?;
    let closed = record(&creator, id)?.head;
    drop(creator);
    drop(continuing);
    let mut creator = a.owner(&dir.path().join("a"), false)?;
    let mut continuing = b.owner(&dir.path().join("b"), false)?;
    assert_eq!(record(&continuing, id)?.head, head);
    let hint = next(&mut continuing, alice)?;
    let catch_up = creator
        .group_ingest_from(bob, hint)?
        .context("closed creator catch-up")?;
    assert!(matches!(catch_up.data.payload,
        Payload::DecisionEvidence(group::Decision::Commit(commit)) if
            commit.data.parent == head && commit.data.head == intermediate));
    for expect_terminal in [false, true] {
        let packet = next(&mut creator, bob)?;
        assert_eq!(
            matches!(packet.data.payload, Payload::Closed(_)),
            expect_terminal
        );
        let ack = continuing
            .group_ingest_from(alice, packet)?
            .context("control receipt")?;
        creator.group_ingest_from(bob, ack)?;
        assert_eq!(
            record(&continuing, id)?.head,
            if expect_terminal {
                closed
            } else {
                intermediate
            }
        );
    }
    assert_eq!(record(&continuing, id)?.phase, Phase::Closed);
    assert!(continuing.repository.group_secrets(id)?.is_none());
    println!(
        "GROUP_CORRECTION_CLOSE missing_parent={} terminal={} kept_control_order=true closed_head_hint_served=true",
        head.epoch, closed.epoch
    );
    Ok(())
}

#[test]
fn groups_correction_leave_binds_the_origin_member_after_commit() -> Result<()> {
    for advance_first in [false, true] {
        let Base {
            dir: _dir,
            a,
            b,
            c,
            d,
            mut creator,
            mut continuing,
            id,
            head,
            d_leaf,
            ..
        } = Base::new()?;
        let bob = peer(&b.credential()?);
        let alice = peer(&a.credential()?);
        let member = record(&continuing, id)?
            .local
            .context("old Bob leaf")?
            .data
            .id;
        continuing.leave_group(id, head)?;
        assert!(continuing.repository.group_secrets(id)?.is_none());
        let leave = next(&mut continuing, alice)?;
        assert!(matches!(leave.data.payload, Payload::Leave { member: old } if old == member));
        if advance_first {
            creator.exclude_group_member(id, head, d_leaf)?;
        }
        let valid = creator
            .group_ingest_from(bob, leave)?
            .context("stale Leave receipt")?;
        continuing.group_ingest_from(alice, valid)?;
        if !advance_first {
            creator.exclude_group_member(id, record(&creator, id)?.head, d_leaf)?;
        }
        let current = record(&creator, id)?;
        assert_eq!(current.head.epoch, head.epoch + 2);
        assert!(current.roster.iter().all(|leaf| leaf.data.id != member));
        let carol = peer(&c.credential()?);
        let dan = peer(&d.credential()?);
        assert!(current.roster.iter().any(|leaf| leaf.data.peer == carol));
        assert!(current.roster.iter().all(|leaf| leaf.data.peer != dan));
        let another =
            continuing.group_packet(id, head, alice.device, Payload::Leave { member: d_leaf })?;
        assert!(creator.group_ingest_from(bob, another).is_err());
        for _ in 0..2 {
            if record(&continuing, id)?.phase == Phase::Removed {
                break;
            }
            let packet = next(&mut creator, bob)?;
            let ack = continuing
                .group_ingest_from(alice, packet)?
                .context("leave convergence receipt")?;
            creator.group_ingest_from(bob, ack)?;
        }
        assert_eq!(record(&continuing, id)?.phase, Phase::Removed);
        assert!(continuing.repository.group_secrets(id)?.is_none());
        println!("GROUP_CORRECTION_LEAVE advance_first={advance_first} removed_exact_member=true");
    }
    Ok(())
}

#[test]
fn groups_correction_history_preserving_retirement_and_stale_request() -> Result<()> {
    let dir = disposable()?;
    let a = Member::new(dir.path(), "a-root", 44)?;
    let path = dir.path().join("a");
    let mut owner = a.owner(&path, true)?;
    let active = owner.create_group([30; 16], "Unrelated group".into())?;
    for index in 1..=3 {
        let id = owner.create_group([index; 16], format!("Disposable archive {index}"))?;
        owner.leave_group(id, record(&owner, id)?.head)?;
    }
    let quota = owner
        .create_group([88; 16], "Full table".into())
        .unwrap_err();
    assert!(quota.to_string().contains("Удалите завершённый архив"));
    for index in 1..=7 {
        let title = format!("Disposable archive {index}");
        let request = [index; 16];
        let id = owner.create_group(request, title.clone())?;
        if index > 3 {
            owner.leave_group(id, record(&owner, id)?.head)?;
        }
        let closed = record(&owner, id)?;
        assert!(!owner.archive_group(id, closed.head, Some(closed.revision))?);
        drop(owner);
        owner = a.owner(&path, false)?;
        let retiring = record(&owner, id)?;
        assert_eq!(retiring.phase, Phase::Retiring);
        assert!(owner.archive_group(id, closed.head, None)?);
        assert!(owner.repository.group_record(id)?.is_none());
        assert!(owner.create_group(request, title).is_err());
        assert!(
            owner
                .group_request(id, closed.head, [8; 16], "stale")
                .is_err()
        );
        assert_eq!(record(&owner, active)?.phase, Phase::Active);
    }
    println!(
        "GROUP_CORRECTION_ARCHIVE full_catalogue_refusal=true retired=7 reopened_each=true stale_requests_refused=true"
    );
    Ok(())
}

fn queue_original(
    creator: &mut Owner2,
    recipient: Peer,
    id: Id,
    request: group::RequestId,
    body: &str,
) -> Result<(Id, Packet)> {
    let mut change = Change::edit(record(creator, id)?)?;
    let head = change.apply.record.head;
    let original = change.apply.record.local.clone().context("local leaf")?;
    let event = Signed::new(
        &creator.device,
        group::EVENT,
        group::Event {
            group: id,
            head,
            member: original.data.id,
            request,
            sequence: 1,
            previous: None,
            parents: Default::default(),
            text: body.into(),
        },
        group::MAX_APPLICATION,
    )?;
    let event_id = group::event_id(&event)?;
    let work = creator.group_protect(id)?;
    let frame = creator.group_packet(
        id,
        head,
        [0; 32],
        Payload::Text {
            event: event_id,
            ciphertext: group::Limited::new(work.encrypt(&original, &event)?)?,
        },
    )?;
    store_event(
        &mut change,
        event_id,
        event.into(),
        Some(1),
        group::Limited::new(vec![(recipient, Delivery::Queued)])?,
    )?;
    change.apply.request = Some(RequestReceipt {
        id: request,
        intent: send_intent_digest(head, body),
        event: event_id,
    });
    change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
    change.queue(frame.clone(), &[recipient], Some(event_id), false)?;
    creator.save_group(change)?;
    Ok((event_id, frame))
}

fn fixture_invite(
    creator: &mut Owner2,
    receiver: &mut Owner2,
    alice: Peer,
    bob: Peer,
) -> Result<(Id, Head, Packet)> {
    let id = creator.create_group([51; 16], "Independent invitation".into())?;
    let mut inviting = Change::edit(record(creator, id)?)?;
    let head = inviting.apply.record.head;
    let offer_id = [56; 32];
    let offer = Signed::new(
        &creator.device,
        group::INVITE,
        group::Invitation {
            id: offer_id,
            genesis: inviting.apply.record.genesis.clone(),
            head,
            target: bob,
            audience: group::Limited::new(vec![alice, bob])?,
            expires: now()? + group::INVITATION_TTL / 2,
        },
        group::MAX_CONTROL,
    )?;
    inviting.apply.record.pending = Some(Pending {
        offer: offer.clone(),
        ready: Default::default(),
        join: None,
    });
    creator.save_group(inviting)?;
    let invite = creator.group_packet(id, head, bob.device, Payload::Invite(offer))?;
    receiver.group_ingest_from(alice, invite.clone())?;
    receiver.join_group(id, head, offer_id, false)?;
    Ok((id, head, invite))
}

#[test]
fn groups_correction_retirement_preserves_unknown_and_refuses_old_signed_invite() -> Result<()> {
    let Base {
        dir: _dir,
        a,
        b,
        mut creator,
        mut continuing,
        id,
        head,
        ..
    } = Base::new()?;
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    let request = [49; 16];
    let (event_id, frame) = queue_original(&mut creator, bob, id, request, "Persistent unknown")?;
    assert_eq!(next(&mut creator, bob)?, frame);
    creator.leave_group(id, head)?;
    set_fixture_deadlines(&mut creator, id, now()? - 1)?;
    creator.group_view()?;
    let closed = record(&creator, id)?;
    assert!(closed.debts.is_empty());
    let delivery = creator
        .repository
        .group_event(id, event_id)?
        .context("held history")?;
    assert_eq!(&*delivery.deliveries, &[(bob, Delivery::Unknown)]);
    assert!(!closed.can_archive());
    assert!(
        creator
            .archive_group(id, closed.head, Some(closed.revision))
            .is_err()
    );
    assert_eq!(
        creator.group_request(id, head, request, "Persistent unknown")?,
        Some(event_id)
    );

    let (fresh_id, fresh_head, invite) = fixture_invite(&mut creator, &mut continuing, alice, bob)?;
    let unsettled = record(&continuing, fresh_id)?;
    assert!(!unsettled.can_archive());
    assert!(
        continuing
            .archive_group(fresh_id, fresh_head, Some(unsettled.revision))
            .is_err()
    );
    let debt = unsettled.debts.first().context("decline debt")?;
    let decline = continuing.repository.group_packet(fresh_id, debt.wire_id)?;
    let receipt = creator
        .group_ingest_from(bob, decline)?
        .context("decline receipt")?;
    continuing.group_ingest_from(alice, receipt)?;
    let archive = record(&continuing, fresh_id)?;
    assert!(archive.can_archive());
    continuing.archive_group(fresh_id, fresh_head, Some(archive.revision))?;
    assert!(continuing.archive_group(fresh_id, fresh_head, None)?);
    assert!(continuing.group_ingest_from(alice, invite)?.is_none());
    assert!(continuing.repository.group_record(fresh_id)?.is_none());
    assert_eq!(record(&continuing, id)?.phase, Phase::Active);
    println!(
        "GROUP_CORRECTION_RETIREMENT unknown_preserved=true unresolved_decline_blocked=true signed_invite_replay_ignored=true"
    );
    Ok(())
}

#[test]
fn groups_correction_archive_reconciles_deadlines_without_live_carriers() -> Result<()> {
    for declined in [true, false] {
        let Base {
            dir,
            a,
            b,
            mut creator,
            mut continuing,
            id,
            head,
            ..
        } = Base::new()?;
        let alice = peer(&a.credential()?);
        let bob = peer(&b.credential()?);
        if !declined {
            creator.leave_group(id, head)?;
        }
        let (archive, replay) = if declined {
            let (archive, _, invite) = fixture_invite(&mut creator, &mut continuing, alice, bob)?;
            (archive, Some(invite))
        } else {
            (id, None)
        };
        let owner = if declined {
            &mut continuing
        } else {
            &mut creator
        };
        let (profile, folder, recipient) = if declined {
            (&b, "b", alice)
        } else {
            (&a, "a", bob)
        };
        let unrelated = if declined {
            id
        } else {
            owner.create_group([27; 16], "Protected neighbor".into())?
        };
        let body = "Unrelated original is retained";
        let request = [31; 16];
        let (event, _) = queue_original(owner, recipient, unrelated, request, body)?;
        let unrelated_before = record(owner, unrelated)?;
        let before = record(owner, archive)?;
        assert_eq!(before.phase, Phase::Closed);
        assert!(owner.leases.iter().all(Option::is_none));
        assert!(!before.debts.is_empty());
        assert!(
            owner
                .archive_group(archive, before.head, Some(before.revision))
                .is_err()
        );
        assert_eq!(record(owner, archive)?, before);
        assert_eq!(owner.repository.group_records()?.len(), 2);
        set_fixture_deadlines(owner, archive, now()? - 1)?;
        let expired = record(owner, archive)?;
        drop(creator);
        drop(continuing);
        let mut reopened = profile.owner(&dir.path().join(folder), false)?;
        assert!(reopened.leases.iter().all(Option::is_none));
        assert_eq!(record(&reopened, archive)?, expired);
        let shown = if declined {
            let view = reopened.group_view()?;
            let cards = view["groups"].as_array().context("archive cards")?;
            assert!(
                cards
                    .iter()
                    .any(|card| card["id"] == hex(&archive) && card["can_archive"] == true)
            );
            let ready = record(&reopened, archive)?;
            assert!(ready.debts.is_empty());
            ready
        } else {
            expired
        };
        assert!(!reopened.archive_group(archive, shown.head, Some(shown.revision))?);
        assert!(reopened.archive_group(archive, shown.head, None)?);
        assert!(reopened.repository.group_retired(archive)?);
        assert_eq!(reopened.repository.group_records()?.len(), 1);
        if let Some(replay) = replay {
            assert!(reopened.group_ingest_from(alice, replay)?.is_none());
            assert!(reopened.repository.group_record(archive)?.is_none());
        }
        assert_eq!(record(&reopened, unrelated)?, unrelated_before);
        assert_eq!(
            reopened.group_request(unrelated, unrelated_before.head, request, body)?,
            Some(event)
        );
        println!(
            "GROUP_CORRECTION_OFFLINE_EXPIRY declined={declined} before_blocked=true reopened=true reclaimed=true"
        );
    }
    Ok(())
}

#[test]
fn groups_correction_delayed_leave_cannot_remove_a_rejoined_device() -> Result<()> {
    let Base {
        dir: _dir,
        a,
        b,
        mut creator,
        mut continuing,
        id,
        head,
        ..
    } = Base::new()?;
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    let previous_member = record(&continuing, id)?
        .local
        .context("old member")?
        .data
        .id;
    continuing.leave_group(id, head)?;
    let delayed = next(&mut continuing, alice)?;
    creator.exclude_group_member(id, head, previous_member)?;
    let mut change = Change::edit(record(&creator, id)?)?;
    let before = change.apply.record.clone();
    let local = before.local.as_ref().context("creator signing leaf")?;
    let work = creator.group_protect(id)?;
    let joining = WorkingMls::empty(id);
    let new_leaf = joining.create_leaf(&b.device, bob, [25; 32], [26; 32])?;
    let (fresh_head, commit, _) = work.add(local, &new_leaf, &joining.key_package(&new_leaf)?)?;
    let mut roster = before.roster.clone();
    roster.push(new_leaf.clone())?;
    let transition = Signed::new(
        &a.device,
        group::TRANSITION,
        group::Transition {
            group: id,
            parent: before.head,
            head: fresh_head,
            previous_roster: before.roster,
            roster,
            commit: group::Limited::new(commit)?,
            change: group::Change::Add {
                member: new_leaf.data.id,
                invitation: new_leaf.data.invitation,
            },
        },
        group::MAX_CONTROL,
    )?;
    creator.install_group_epoch(&mut change, &transition.data)?;
    creator.retain_group_transition(&mut change, transition)?;
    change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
    creator.save_group(change)?;
    assert!(creator.group_ingest_from(bob, delayed).is_err());
    let current = record(&creator, id)?;
    assert_eq!(current.head, fresh_head);
    assert!(current.roster.contains(&new_leaf));
    assert!(
        !current
            .roster
            .iter()
            .any(|leaf| leaf.data.id == previous_member)
    );
    println!(
        "GROUP_CORRECTION_LEAVE_REPLAY differing_member_id=true old_signature_valid=true refused=true"
    );
    Ok(())
}

#[test]
fn groups_correction_known_own_revocation_blocks_admission_and_preserves_readback() -> Result<()> {
    let Base {
        dir: _dir,
        a,
        b,
        creator: mut owner,
        id,
        ..
    } = Base::new()?;
    let original = [9; 16];
    let body = "Original from before revocation";
    let (event, _) = queue_original(&mut owner, peer(&b.credential()?), id, original, body)?;
    let before = record(&owner, id)?;
    let snapshot = owner
        .repository
        .group_secrets(id)?
        .context("existing MLS snapshot")?;
    let order = std::sync::atomic::Ordering::Release;
    owner.clock_high_water.store(now()? + 120, order);
    let e = owner
        .send_group(id, before.head, [5; 16], "Clock held".into())
        .unwrap_err();
    assert!(e.to_string().contains("ClockBlocked"));
    owner.clock_high_water.store(0, order);
    a.root.revoke_device(a.device.device_id())?;
    let update = a.enrollment()?;
    let policy = owner.repository.account_profile()?.policy_generation;
    let generation = owner.repository.generation();
    owner.repository.account_commit(
        generation,
        [191; 32],
        db::AccountOperation::PinOwnAuthority {
            revision: update.authority_revision,
            raw: update.authority,
            expected_policy: policy,
        },
        &mut || Ok(()),
    )?;
    assert!(owner.group_self().is_err());
    assert_eq!(
        owner.group_request(id, before.head, original, body)?,
        Some(event)
    );
    assert_eq!(
        owner.send_group(id, before.head, original, body.into())?,
        event
    );
    assert!(
        owner
            .send_group(id, before.head, [5; 16], "Refused".into())
            .is_err()
    );
    assert!(owner.create_group([6; 16], "Refused".into()).is_err());
    assert!(owner.leave_group(id, before.head).is_err());
    assert_eq!(record(&owner, id)?, before);
    assert_eq!(
        owner
            .repository
            .group_secrets(id)?
            .context("unchanged MLS snapshot")?
            .as_slice(),
        snapshot.as_slice()
    );
    assert!(
        owner
            .group_request(id, before.head, [3; 16], "retained lookup")?
            .is_none()
    );
    assert_eq!(owner.group_view()?["groups"][0]["id"], hex(&id));
    println!(
        "GROUP_CORRECTION_AUTHORITY revoked=true modeled_high_water=true exact_readback=true group_read_only=true MLS_unchanged=true"
    );
    Ok(())
}

#[test]
fn groups_correction_control_reserve_survives_ordinary_queue_saturation() -> Result<()> {
    let Base {
        dir: _dir,
        b,
        creator,
        id,
        head,
        ..
    } = Base::new()?;
    let bob = peer(&b.credential()?);
    let mut change = Change::edit(record(&creator, id)?)?;
    let ordinary_limit = store::DEBT_LIMIT - store::DEBT_TERMINAL_RESERVE;
    for index in 0..=store::DEBT_LIMIT {
        let expected = index < store::DEBT_LIMIT;
        if index == ordinary_limit {
            let ordinary = creator.group_packet(
                id,
                head,
                bob.device,
                Payload::HeadHint {
                    ancestors: Default::default(),
                },
            )?;
            assert!(change.queue(ordinary, &[bob], None, true).is_err());
            assert_eq!(change.apply.record.debts.len(), ordinary_limit);
        }
        let distinct = Head {
            epoch: head.epoch,
            id: group::digest(
                b"disposable-queue-slot",
                &u64::try_from(index)?.to_be_bytes(),
            ),
        };
        let payload = if index < ordinary_limit {
            Payload::HeadHint {
                ancestors: Default::default(),
            }
        } else {
            Payload::Leave { member: [17; 32] }
        };
        let packet = creator.group_packet(id, distinct, bob.device, payload)?;
        assert_eq!(change.queue(packet, &[bob], None, true).is_ok(), expected);
    }
    assert_eq!(change.apply.record.debts.len(), store::DEBT_LIMIT);
    println!(
        "GROUP_CORRECTION_CONTROL_RESERVE ordinary={ordinary_limit} terminal={}",
        store::DEBT_TERMINAL_RESERVE
    );
    Ok(())
}

#[test]
fn groups_correction_causal_gap_releases_or_closes_atomically() -> Result<()> {
    for terminate in [false, true] {
        let Base {
            dir,
            a,
            b,
            mut creator,
            mut continuing,
            id,
            head,
            ..
        } = Base::new()?;
        let alice = peer(&a.credential()?);
        let bob = peer(&b.credential()?);
        let signer = record(&creator, id)?.local.context("creator leaf")?;
        let mut previous = None;
        let mut authored = Vec::new();
        let work = creator.group_protect(id)?;
        for sequence in 1..=2 {
            let event = Signed::new(
                &a.device,
                group::EVENT,
                group::Event {
                    group: id,
                    head,
                    member: signer.data.id,
                    request: [u8::try_from(sequence)?; 16],
                    sequence,
                    previous,
                    parents: Default::default(),
                    text: format!("Causal {sequence}"),
                },
                group::MAX_APPLICATION,
            )?;
            let digest = group::event_id(&event)?;
            let ciphertext = group::Limited::new(work.encrypt(&signer, &event)?)?;
            let packet = creator.group_packet(
                id,
                head,
                [0; 32],
                Payload::Text {
                    event: digest,
                    ciphertext,
                },
            )?;
            authored.push((digest, packet, event));
            previous = Some(digest);
        }
        let (digest, child, event) = &authored[1];
        let receipt = continuing
            .group_ingest_from(alice, child.clone())?
            .context("child receipt")?;
        assert!(matches!(
            receipt.data.payload,
            Payload::Receipt {
                delivery: Delivery::AwaitingParent,
                ..
            }
        ));
        assert!(record(&continuing, id)?.gaps.contains(digest));
        assert!(
            continuing
                .repository
                .group_event(id, *digest)?
                .context("durable gap")?
                .waiting
        );
        assert_eq!(
            continuing.repository.group_sequence(&event.data)?,
            Some(*digest)
        );
        drop(continuing);
        let mut continuing = b.owner(&dir.path().join("b"), false)?;
        assert!(record(&continuing, id)?.gaps.contains(digest));
        if terminate {
            creator.leave_group(id, head)?;
            continuing.group_ingest_from(alice, next(&mut creator, bob)?)?;
            assert!(continuing.repository.group_event(id, *digest)?.is_none());
            assert!(continuing.repository.group_sequence(&event.data)?.is_none());
            let late = continuing
                .group_ingest_from(alice, child.clone())?
                .context("old epoch receipt")?;
            assert!(matches!(
                late.data.payload,
                Payload::Receipt {
                    delivery: Delivery::EpochChanged,
                    ..
                }
            ));
        } else {
            continuing.group_ingest_from(alice, authored[0].1.clone())?;
            let released = continuing
                .repository
                .group_event(id, *digest)?
                .context("released child")?;
            assert!(!released.waiting);
            assert_eq!(released.height, 2);
            let late = continuing
                .group_ingest_from(alice, child.clone())?
                .context("completed receipt")?;
            assert!(matches!(
                late.data.payload,
                Payload::Receipt {
                    delivery: Delivery::Stored,
                    ..
                }
            ));
        }
        assert!(record(&continuing, id)?.gaps.is_empty());
        println!("GROUP_CORRECTION_CAUSAL_GAP terminal={terminate} reopened=true");
    }
    Ok(())
}
