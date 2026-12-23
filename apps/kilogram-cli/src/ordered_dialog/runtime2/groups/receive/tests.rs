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
    conversation_files_original_before_copy(&mut creator, id, event, true)?;
    crate::peer_chat::desktop::assert_delayed_files_replies(
        db::reading::Target::Room(id), event, [43; 32],
        |work| continuing.conversation_files([43; 32], work),
    )?;
    conversation_files_original_before_copy(&mut continuing, id, event, false)?;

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

fn conversation_files_original_before_copy(owner: &mut Owner2, room: Id, event: Id, own: bool) -> Result<()> {
    use crate::ordered_dialog::runtime2::conversation_files::{Begin, Card, CopyState, Direction, Page, Progress, Step, Work};
    use db::reading::Target;
    let instance = [43; 32];
    let request = Begin { target: Target::Room(room), number: 10, selection: 2, query: "ORIGINAL.BIN".into() };
    let page: Page = serde_json::from_value(owner.conversation_files(instance, Work::Begin {
        request: request.clone(), instance,
    })?)?;
    assert_eq!(page.total, 1);
    assert_eq!(page.progress, Progress::Scanning);
    let step = Step { cursor: page.cursor, sequence: 1, advance: false, retry: false };
    owner.conversation_files_faults(true, false);
    let failed = owner.conversation_files(instance, Work::Step { request: step.clone() })?;
    let failed_page: Page = serde_json::from_value(failed.clone())?;
    assert_eq!((failed_page.progress, failed_page.scanned), (Progress::Unavailable, 0));
    owner.conversation_files_faults(false, false);
    assert_eq!(failed, owner.conversation_files(instance, Work::Step { request: step.clone() })?);
    let retry = Step { cursor: failed_page.cursor, sequence: 2, retry: true, ..step };
    let result = owner.conversation_files(instance, Work::Step { request: retry.clone() })?;
    assert_eq!(result, owner.conversation_files(instance, Work::Step { request: retry })?);
    assert_eq!(result, owner.conversation_files(instance, Work::Status { request, instance })?);
    let page: Page = serde_json::from_value(result)?;
    assert_eq!(page.progress, Progress::Complete);
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].event, hex(&event));
    assert_eq!(page.rows[0].direction, if own { Direction::Own } else { Direction::Incoming });
    let original = page.rows[0].reference();
    assert!(owner.conversation_files(instance, Work::Open {
        cursor: page.cursor.clone(), original: original.clone(), reading: Some(u64::MAX), refresh: false, export: None,
    }).is_err());
    let open = || Work::Open { cursor: page.cursor.clone(), original: original.clone(),
        reading: None, refresh: false, export: None };
    owner.conversation_files_faults(false, true);
    let unavailable: Card = serde_json::from_value(owner.conversation_files(instance, open())?)?;
    assert_eq!(unavailable.original, page.rows[0]);
    assert_eq!(unavailable.copy, CopyState::Unavailable);
    owner.conversation_files_faults(false, false);
    let card: Card = serde_json::from_value(owner.conversation_files(instance, open())?)?;
    assert_eq!(card.original, page.rows[0]);
    assert!(card.message.is_none());
    if own {
        assert!(matches!(card.copy, CopyState::Known { .. }));
    } else {
        assert!(matches!(card.copy, CopyState::Missing { .. }));
    }
    owner.conversation_files(instance, Work::Cancel { cursor: page.cursor })?;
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
            genesis: inviting.apply.record.opening()?.clone(),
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
    causal_gap_releases_or_closes(false)
}

#[test]
fn reading_room_boundary_causal_gap_releases_or_closes() -> Result<()> {
    causal_gap_releases_or_closes(true)
}

fn causal_gap_releases_or_closes(reading: bool) -> Result<()> {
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
        if reading {
            revision_layout(&mut continuing)?;
            reading_room_layout(&mut continuing)?;
        }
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
        if reading {
            let summary = reading_room_summary(&continuing, id)?;
            assert_eq!(summary.cut, 0);
            assert!(summary.exact.is_empty());
        }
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
        if reading {
            let summary = reading_room_summary(&continuing, id)?;
            if terminate {
                assert_eq!(summary.cut, 0);
                assert!(summary.exact.is_empty());
            } else {
                assert_eq!(summary.cut, 2);
                assert_eq!(summary.exact.iter().map(|(_, id)| *id).collect::<std::collections::BTreeSet<_>>(),
                           authored.iter().map(|(id, _, _)| *id).collect());
            }
            println!("READING_CAUSAL_GAP terminal={terminate} durable_waiting_unmarked=true exact_count={}", summary.exact_count);
        }
        println!("GROUP_CORRECTION_CAUSAL_GAP terminal={terminate} reopened=true");
    }
    Ok(())
}

fn channel_layout(owner: &mut Owner2) -> Result<()> {
    let layout = owner.repository.group_files_layout()?;
    owner.repository.account_commit(
        layout.generation,
        [153; 32],
        db::AccountOperation::InitializeGroupFiles(store::GroupsUpgrade {
            source_generation: layout.generation,
            source_digest: layout.digest,
            token: [153; 32],
        }),
        &mut || Ok(()),
    )?;
    let layout = owner.repository.channels_layout()?;
    owner.repository.account_commit(
        layout.generation,
        [154; 32],
        db::AccountOperation::InitializeChannels(store::GroupsUpgrade {
            source_generation: layout.generation,
            source_digest: layout.digest,
            token: [154; 32],
        }),
        &mut || Ok(()),
    )?;
    Ok(())
}

fn revision_layout(owner: &mut Owner2) -> Result<()> {
    channel_layout(owner)?;
    let layout = owner.repository.revisions_layout()?;
    owner.repository.account_commit(
        layout.generation, [156; 32],
        db::AccountOperation::InitializeRevisions(store::GroupsUpgrade {
            source_generation: layout.generation, source_digest: layout.digest, token: [156; 32],
        }), &mut || Ok(()),
    )?;
    Ok(())
}

fn reading_room_layout(owner: &mut Owner2) -> Result<()> {
    for (marker, layout, operation) in [
        (240, db::RuntimeRepository::scoped_identity_layout as fn(&db::RuntimeRepository) -> db::Result<store::Layout>,
            db::AccountOperation::InitializeScopedIdentity as fn(store::GroupsUpgrade) -> db::AccountOperation),
        (241, db::RuntimeRepository::reading_layout, db::AccountOperation::InitializeReading),
    ] {
        let before = layout(&owner.repository)?;
        let token = [marker; 32];
        owner.repository.account_commit(before.generation, token, operation(store::GroupsUpgrade {
            source_generation: before.generation, source_digest: before.digest, token,
        }), &mut || Ok(()))?;
    }
    Ok(())
}

fn reading_room_summary(owner: &Owner2, id: Id) -> Result<db::reading::Summary> {
    let target = db::reading::Target::Room(id);
    owner.repository.reading_summaries(&[target], Some(target))?.pop().flatten().context("room reading summary")
}

#[test]
fn message_revisions_openmls_vault_reopens_gap_and_converges_edit_retract_siblings() -> Result<()> {
    use kilogram_protocol::{group_files_v1::LeafIdentity, revisions_v1 as rev};
    for (retract_first, close_gap) in [(false, false), (true, false), (false, true)] {
        let Base { dir, a, b, mut creator, mut continuing, id, head, d_leaf, .. } = Base::new()?;
        let own = peer(&a.credential()?);
        revision_layout(&mut creator)?;
        revision_layout(&mut continuing)?;
        let signer = record(&creator, id)?.local.context("author")?;
        let work = creator.group_protect(id)?;
        let text = Signed::new(&a.device, group::EVENT, group::Event {
            group:id, head, member:signer.data.id, request:[1; 16], sequence:1,
            previous:None, parents:Default::default(), text:"Оригинал 日本".into(),
        }, group::MAX_APPLICATION)?;
        let original_id = group::event_id(&text)?;
        let initial = creator.group_packet(id, head, [0;32], Payload::Text {
            event:original_id, ciphertext:group::Limited::new(work.encrypt(&signer, &text)?)?,
        })?;
        let tag = continuing.repository.revision_roster(id, head)?.context("signed roster")?;
        let subject = rev::Original { scope:rev::Scope::Group { id, head }, event:original_id,
            author:rev::Author::Member(LeafIdentity::from_leaf(&signer)?), audience:Some(tag.audience) };
        let mut previous = original_id;
        let mut authored = Vec::new();
        for (index, operation) in if retract_first {
            [rev::Operation::Retract, rev::Operation::Edit("Новая версия 👩‍💻".into())]
        } else {
            [rev::Operation::Edit("Новая версия 👩‍💻".into()), rev::Operation::Retract]
        }.into_iter().enumerate() {
            let signed = Signed::new(&a.device, rev::GROUP_EVENT, rev::Event {
                group:id, head, member:signer.data.id, sequence:index as u32 + 2, previous:Some(previous),
                parents:Default::default(), revision:rev::Revision {
                    original:subject, predecessor:original_id, version:1, request:[index as u8 + 2; 16],
                    edit_stamp:[index as u8 + 2; 32],
                    audience:Some(tag.audience), operation,
                },
            }, group::MAX_APPLICATION)?;
            previous = rev::Event::id(&signed)?;
            let packet = creator.group_packet(id, head, [0; 32], Payload::Revision {
                event:previous, ciphertext:group::Limited::new(work.encrypt_revision(&signer, &signed)?)?,
            })?;
            authored.push((previous, packet));
        }
        let (first, packet) = &authored[0];
        let stored = continuing.group_ingest_from(own, packet.clone())?.context("pending receipt")?;
        assert!(matches!(stored.data.payload, Payload::Receipt { delivery:Delivery::AwaitingParent, .. }));
        assert!(continuing.repository.group_event(id, *first)?.context("gap source")?.waiting);
        drop(continuing);
        let mut continuing = b.owner(&dir.path().join("b"), false)?;
        assert!(continuing.repository.group_event(id, *first)?.context("reopened gap source")?.waiting);
        if close_gap {
            let original_audit = continuing.group_revision_audit(id, *first)?;
            creator.exclude_group_member(id, head, d_leaf)?;
            deliver_control(&mut creator, &mut continuing, own, peer(&b.credential()?))?;
            let advanced = record(&creator, id)?.head;
            assert_ne!(advanced, head);
            assert_eq!(record(&continuing, id)?.head, advanced);
            drop(continuing);
            let mut continuing = b.owner(&dir.path().join("b"), false)?;
            let location = db::revisions::Location::Group(id);
            let audit = continuing.group_revision_audit(id, *first)?;
            assert_eq!(audit["event"], hex(first));
            assert_eq!(audit["source"], original_audit["source"]);
            assert_eq!(audit["dependency_unavailable"], true);
            assert_eq!(audit["waiting_for_history"], false);
            assert!(continuing.repository.revision_chain(location, original_id)?.is_none());
            let late = continuing.group_ingest_from(own, initial)?.context("Old epoch receipt")?;
            assert!(matches!(late.data.payload, Payload::Receipt { delivery: Delivery::EpochChanged, .. }));
            assert_eq!(continuing.group_revision_audit(id, *first)?, audit);
            assert!(continuing.repository.group_event(id, original_id)?.is_none());

            // Leave a second batch of ordinary history so the record is
            // accessible while we check the old roster key after reclamation.
            let current_signer = record(&creator, id)?.local.context("Current author leaf")?;
            let current_mls = creator.group_protect(id)?;
            let mut previous = None;
            for sequence in 1..=16 {
                let message = Signed::new(&a.device, group::EVENT, group::Event {
                    group: id, head: advanced, member: current_signer.data.id,
                    request: [0x50 + sequence as u8; 16], sequence, previous,
                    parents: Default::default(), text: format!("Следующая эпоха {sequence}"),
                }, group::MAX_APPLICATION)?;
                let event = group::event_id(&message)?;
                let ciphertext = group::Limited::new(current_mls.encrypt(&current_signer, &message)?)?;
                let packet = creator.group_packet(id, advanced, [0; 32], Payload::Text { event, ciphertext })?;
                let receipt = continuing.group_ingest_from(own, packet)?.context("Current epoch text receipt")?;
                assert!(matches!(receipt.data.payload, Payload::Receipt { delivery: Delivery::Stored, .. }));
                previous = Some(event);
            }
            let bob = peer(&b.credential()?);
            creator.leave_group(id, advanced)?;
            let close = next(&mut creator, bob)?;
            assert!(matches!(close.data.payload, Payload::Closed(_)));
            continuing.group_ingest_from(own, close)?;
            let closed = record(&continuing, id)?;
            assert_eq!(closed.phase, Phase::Closed);
            let transition = closed.transitions.iter().find(|row| row.0 == head)
                .context("Retained old transition")?.2;
            // Model a transition leaving the window while its signed audit
            // row still occupies a reserved history position.
            let mut trim = Change::edit(closed)?;
            trim.apply.record.transitions.retain(|row| row.2 != transition);
            trim.apply.retire_transition = Some(transition);
            continuing.save_group(trim)?;
            assert!(continuing.repository.revision_roster(id, head)?.is_some());
            let ready = record(&continuing, id)?;
            assert!(!continuing.archive_group(id, ready.head, Some(ready.revision))?);
            assert!(!continuing.archive_group(id, ready.head, None)?);
            assert_eq!(record(&continuing, id)?.phase, Phase::Retiring);
            assert!(continuing.repository.revision_roster(id, head)?.is_none());
            assert!(continuing.archive_group(id, ready.head, None)?);
            assert!(continuing.repository.group_retired(id)?);
            println!("MESSAGE_REVISIONS_EPOCH_TERMINAL signed_pending=true old_epoch_closed=true source_survives_reopen=true no_projection=true old_roster_reclaimed_by_archive=true");
            continue;
        }
        continuing.group_ingest_from(own, initial)?;
        let location = db::revisions::Location::Group(id);
        let first_view = continuing.repository.revision_chain(location, original_id)?.context("first version")?;
        assert_eq!(first_view.current(), *first);
        assert_eq!(first_view.tip().context("first tip")?.retracted, retract_first);
        let before_conflict = continuing.group_version_history(id, original_id, 0, None)?;
        assert_eq!(before_conflict["versions"][1]["event"], hex(first));
        let (second, packet) = &authored[1];
        continuing.group_ingest_from(own, packet.clone())?;
        let mut evidence = [*first, *second];
        evidence.sort_unstable();
        let conflict = continuing.repository.revision_chain(location, original_id)?.context("fork")?;
        assert_eq!(conflict.current(), original_id);
        assert_eq!(conflict.conflict.context("authentic siblings")?.evidence, evidence);
        let before = continuing.repository.generation();
        continuing.group_ingest_from(own, packet.clone())?;
        assert_eq!(before, continuing.repository.generation());
        drop(continuing);
        let continuing = b.owner(&dir.path().join("b"), false)?;
        assert_eq!(continuing.repository.revision_chain(location, original_id)?, Some(conflict));
        let page = continuing.group_version_history(id, original_id, 0, None)?;
        assert_eq!(page["versions"][0]["text"], "Оригинал 日本");
        assert_eq!(page["versions"][1]["event"], hex(first));
        let cursor = kilogram_runtime_ipc::ordered2::id(page["cursor"].as_str().context("Conflict page cursor")?)?;
        let more = continuing.group_version_history(id, original_id, 2, Some(cursor))?;
        assert_eq!(more["versions"][0]["event"], hex(second));
        assert!(more["next"].is_null());
        for (row, retracted) in [(&page["versions"][1], retract_first), (&more["versions"][0], !retract_first)] {
            assert_eq!(row["history_disposition"], "conflict_evidence");
            assert_eq!(row["version"], 1);
            assert_eq!(row["retracted"], retracted);
            if retracted { assert!(row["text"].is_null()); }
            else { assert_eq!(row["text"], "Новая версия 👩‍💻"); }
        }
        assert_eq!(continuing.group_version_projection(&record(&continuing, id)?, original_id, false)?["event"], hex(&original_id));
        println!("MESSAGE_REVISIONS_OPENMLS retract_first={retract_first} causal_gap_reopen=true authenticated_siblings=true duplicate_no_commit=true");
    }
    Ok(())
}

fn install_channel(
    owner: &mut Owner2,
    genesis: &Signed<group::Genesis>,
    head: Head,
    roster: &group::Roster,
    leaf: Signed<group::Leaf>,
    work: &WorkingMls,
) -> Result<()> {
    let mut record = fresh(genesis.clone(), head);
    record.roster = roster.clone();
    record.local = Some(leaf);
    record.phase = Phase::Active;
    let mut change = Change::new(record);
    change.channel.state = Some(channels::initial_channel(&change.apply.record)?);
    change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
    owner.save_group(change)
}

#[test]
fn reply_room_revision_projects_authenticated_original_and_keeps_neighbors() -> Result<()> {
    use kilogram_protocol::{group_files_v1::LeafIdentity, replies_v1 as reply, revisions_v1 as rev};
    for kind in [Kind::Group, Kind::Channel] {
        let channel_room = kind == Kind::Channel;
        let dir = disposable()?;
        let a = Member::new(dir.path(), "reply-author", 83)?;
        let b = Member::new(dir.path(), "reply-reader", 84)?;
        let home = dir.path().join("reader");
        let mut sender = a.owner(&dir.path().join("author"), true)?;
        let mut reader = b.owner(&home, true)?;
        for owner in [&mut sender, &mut reader] {
            revision_layout(owner)?;
            reading_room_layout(owner)?;
            let layout = owner.repository.replies_layout()?;
            let token = [242; 32];
            owner.repository.account_commit(layout.generation, token, db::AccountOperation::InitializeReplies(store::GroupsUpgrade {
                source_generation: layout.generation, source_digest: layout.digest, token,
            }), &mut || Ok(()))?;
        }
        let alice = peer(&a.credential()?);
        let bob = peer(&b.credential()?);
        let id = [229; 32];
        let genesis = Signed::new(&a.device, if channel_room { channel::GENESIS } else { group::GENESIS },
            group::Genesis { group: id, title: "Typed reply history".into(), creator: alice }, 1024)?;
        let author = WorkingMls::empty(id);
        let member = WorkingMls::empty(id);
        let own = author.create_leaf_in(&a.device, alice, [1; 32], [0; 32], kind.leaf(true))?;
        let remote = member.create_leaf_in(&b.device, bob, [2; 32], [5; 32], kind.leaf(false))?;
        author.create(&own)?;
        let (head, _, welcome) = author.add(&own, &remote, &member.key_package(&remote)?)?;
        let roster = group::Roster::new(vec![own.clone(), remote.clone()])?;
        member.welcome(&welcome, alice, &remote, head, &roster)?;
        if channel_room {
            install_channel(&mut sender, &genesis, head, &roster, own.clone(), &author)?;
            install_channel(&mut reader, &genesis, head, &roster, remote, &member)?;
        } else {
            install(&mut sender, &genesis, head, own.clone(), roster.clone(), &author)?;
            install(&mut reader, &genesis, head, remote, roster, &member)?;
        }
        let audience = reader.repository.revision_roster(id, head)?.context("original roster")?.audience;
        let issued = now()?;
        let packet = |event: Application| -> Result<(Id, Packet)> {
            let event_id = event.id()?;
            let header = event.header();
            let (ciphertext, publication) = match &event {
                Application::Text(text) => (author.encrypt(&own, text)?, channel::PublicationKind::Text),
                Application::Reply(text) => (author.encrypt_reply(&own, text)?, channel::PublicationKind::Reply),
                Application::Revision(revision) => (author.encrypt_revision(&own, revision)?, channel::PublicationKind::Revision),
                Application::ReplyRevision(revision) => (author.encrypt_revision(&own, revision)?, channel::PublicationKind::ReplyRevision),
                Application::File(_) | Application::Reaction(_) => anyhow::bail!("Text history fixture"),
            };
            let ciphertext = group::Limited::new(ciphertext)?;
            let payload = if channel_room {
                Payload::ChannelPublication { header: Signed::new(&a.device, channel::HEADER, channel::PublicationHeader {
                    channel: id, head, publisher_leaf: own.data.id, audience, request: header.request,
                    kind: publication, sequence: header.sequence, previous: header.previous, event: event_id,
                    issued, expires: issued + group::DELIVERY_TTL,
                }, group::MAX_APPLICATION)?, ciphertext }
            } else {
                match publication {
                    channel::PublicationKind::Text => Payload::Text { event: event_id, ciphertext },
                    channel::PublicationKind::Reply => Payload::Reply { event: event_id, ciphertext },
                    channel::PublicationKind::Revision => Payload::Revision { event: event_id, ciphertext },
                    channel::PublicationKind::ReplyRevision => Payload::ReplyRevision { event: event_id, ciphertext },
                    _ => anyhow::bail!("Unexpected publication"),
                }
            };
            Ok((event_id, sender.group_packet(id, head, [0; 32], payload)?))
        };
        let plain = |sequence, previous, body: &str| Signed::new(&a.device,
            if channel_room { channel::PUBLICATION } else { group::EVENT },
            group::Event { group: id, head, member: own.data.id, request: [sequence as u8; 16],
                sequence, previous, parents: Default::default(), text: body.into() }, group::MAX_APPLICATION);
        let (original, initial) = packet(Application::Text(plain(1, None, "Original target")?))?;
        assert!(reader.group_ingest_from(alice, initial)?.is_some());
        let (neighbor, next) = packet(Application::Text(plain(2, Some(original), "Unrelated neighbor")?))?;
        assert!(reader.group_ingest_from(alice, next)?.is_some());
        let reference = reply::Reference { scope: reply::Scope::Room { head }, event: original, version: reply::Version::OriginalText };
        let request = [3; 16];
        let (answer, answer_packet) = packet(Application::Reply(Signed::new(&a.device,
            if channel_room { reply::CHANNEL_EVENT } else { reply::GROUP_EVENT },
            reply::Event { group: id, head, member: own.data.id, request, sequence: 3, previous: Some(neighbor),
                parents: Default::default(), text: reply::Text { target: reference, body: "Original reply".into() } },
            group::MAX_APPLICATION)?))?;
        let subject = rev::Original {
            scope: if channel_room { rev::Scope::Channel { id, head } } else { rev::Scope::Group { id, head } },
            event: answer, author: rev::Author::Member(LeafIdentity::from_leaf(&own)?), audience: Some(audience),
        };
        let derivative = |sequence: u32, previous, predecessor, version, operation, typed| {
            let domain = match (channel_room, typed) {
                (true, true) => reply::CHANNEL_REVISION,
                (false, true) => reply::GROUP_REVISION,
                (true, false) => rev::CHANNEL_EVENT,
                (false, false) => rev::GROUP_EVENT,
            };
            let signed = Signed::new(&a.device, domain, rev::Event {
                group: id, head, member: own.data.id, sequence, previous: Some(previous), parents: Default::default(),
                revision: rev::Revision { original: subject, predecessor, version, request: [sequence as u8; 16],
                    edit_stamp: [sequence as u8; 32], audience: Some(audience), operation },
            }, group::MAX_APPLICATION)?;
            packet(if typed { Application::ReplyRevision(signed) } else { Application::Revision(signed) })
        };
        let (edit, edit_packet) = derivative(4, answer, answer, 1, rev::Operation::Edit("Edited reply".into()), true)?;
        if !channel_room {
            let gap = reader.group_ingest_from(alice, edit_packet.clone())?.context("pending reply derivative")?;
            assert!(matches!(gap.data.payload, Payload::Receipt { delivery: Delivery::AwaitingParent, .. }));
            let audit = reader.group_revision_audit(id, edit)?;
            assert_eq!(audit["waiting_for_history"], true);
            assert_eq!(audit["reply_revision"], true);
            drop(reader);
            reader = b.owner(&home, false)?;
            assert_eq!(reader.group_revision_audit(id, edit)?, audit);
        }
        assert!(reader.group_ingest_from(alice, answer_packet)?.is_some());
        assert!(reader.group_ingest_from(alice, edit_packet)?.is_some());
        let check_page = |reader: &Owner2, expected: Id, text: Option<&str>, retracted: bool, conflict: bool| -> Result<()> {
            let page = reader.group_page(id, None)?;
            let rows = page["rows"].as_array().context("room rows")?;
            let row = rows.iter().find(|row| row["id"] == hex(&answer)).context("reply row")?;
            assert_eq!(row["request"], hex(&request));
            assert_eq!(row["version"]["event"], hex(&expected));
            assert_eq!(row["version"]["text"].as_str(), text);
            assert_eq!(row["version"]["retracted"], retracted);
            assert_eq!(row["version"]["conflict"], conflict);
            assert_eq!(row["reply"], !retracted && !conflict);
            assert!(rows.iter().any(|row| row["id"] == hex(&neighbor) && row["text"] == "Unrelated neighbor"));
            let stored = reader.repository.group_event(id, answer)?.context("original reply")?;
            assert!(matches!(stored.event, Application::Reply(signed) if signed.data.request == request && signed.data.text.target == reference));
            Ok(())
        };
        check_page(&reader, edit, Some("Edited reply"), false, false)?;
        println!("REPLY_ROOM_EDIT {kind:?} original={} edit={} request={}", hex(&answer), hex(&edit), hex(&request));
        assert!(reader.group_version_projection(&record(&reader, id)?, answer, false).is_err());
        let history = reader.group_version_history(id, answer, 0, None)?;
        assert_eq!(history["versions"][1]["text"], "Edited reply");
        let audit = reader.group_revision_audit(id, edit)?;
        assert_eq!(audit["source"]["data"]["revision"]["original"]["event"], serde_json::json!(answer));
        assert_eq!(audit["waiting_for_history"], false);
        let (retract, retract_packet) = derivative(5, edit, edit, 2, rev::Operation::Retract, true)?;
        assert!(reader.group_ingest_from(alice, retract_packet)?.is_some());
        check_page(&reader, retract, None, true, false)?;
        assert_eq!(reader.group_revision_audit(id, retract)?["reply_revision"], true);
        drop(reader);
        let mut reader = b.owner(&home, false)?;
        check_page(&reader, retract, None, true, false)?;
        assert_eq!(reader.group_version_history(id, answer, 0, None)?["versions"][1]["event"], hex(&edit));
        let (wrong, wrong_packet) = derivative(6, retract, edit, 2, rev::Operation::Edit("Wrong domain".into()), false)?;
        let generation = reader.repository.generation();
        assert!(reader.group_ingest_from(alice, wrong_packet).is_err());
        assert_eq!(reader.repository.generation(), generation);
        assert!(reader.repository.group_event(id, wrong)?.is_none());
        let (sibling, sibling_packet) = derivative(6, retract, edit, 2, rev::Operation::Edit("Authentic fork".into()), true)?;
        assert!(reader.group_ingest_from(alice, sibling_packet)?.is_some());
        check_page(&reader, edit, Some("Edited reply"), false, true)?;
        let proof = reader.group_version_history(id, answer, 0, None)?;
        let cursor = kilogram_runtime_ipc::ordered2::id(proof["cursor"].as_str().context("fork history cursor")?)?;
        let last = reader.group_version_history(id, answer, 2, Some(cursor))?;
        assert!(last["versions"].as_array().context("fork versions")?.iter()
            .any(|row| row["event"] == hex(&sibling) && row["history_disposition"] == "conflict_evidence"));
        println!("REPLY_ROOM_REOPEN {kind:?} reply={} edit={} retract={} sibling={} wrong_kind_atomic=true neighbor=true",
            hex(&answer), hex(&edit), hex(&retract), hex(&sibling));
    }
    Ok(())
}

#[test]
fn revision_history_pagination_mls_maximum_retained_conflict() -> Result<()> {
    mls_maximum_retained_conflict(false)
}

#[test]
fn local_search_room_and_channel_use_confirmed_version_and_fixed_slice() -> Result<()> {
    mls_maximum_retained_conflict(true)
}

#[path = "search_boundaries.rs"]
mod search_boundaries;

fn mls_maximum_retained_conflict(search: bool) -> Result<()> {
    use crate::ordered_dialog::runtime2::search::{SearchPage, SearchProgress};
    use crate::ordered_dialog::runtime2::revisions::pagination_tests as page;
    use kilogram_protocol::{group_files_v1::LeafIdentity, revisions_v1 as rev};
    for kind in [Kind::Group, Kind::Channel] {
        let is_channel = kind == Kind::Channel;
        let dir = disposable()?;
        let a = Member::new(dir.path(), "paging-a", 53)?;
        let b = Member::new(dir.path(), "paging-b", 54)?;
        let id = [229; 32];
        let home = dir.path().join("reader");
        let mut sender = a.owner(&dir.path().join("author"), true)?;
        let mut reader = b.owner(&home, true)?;
        revision_layout(&mut sender)?;
        revision_layout(&mut reader)?;
        if search {
            reading_room_layout(&mut reader)?;
        }
        let (alice, bob) = (peer(&a.credential()?), peer(&b.credential()?));
        let genesis = Signed::new(&a.device, if is_channel { channel::GENESIS } else { group::GENESIS },
            group::Genesis { group:id, title:"Version history boundary".into(), creator:alice }, 1024)?;
        let (author, member) = (WorkingMls::empty(id), WorkingMls::empty(id));
        let own = author.create_leaf_in(&a.device, alice, [1; 32], [0; 32], kind.leaf(true))?;
        let remote = member.create_leaf_in(&b.device, bob, [2; 32], [5; 32], kind.leaf(false))?;
        author.create(&own)?;
        let (head, _, welcome) = author.add(&own, &remote, &member.key_package(&remote)?)?;
        let roster = group::Roster::new(vec![own.clone(), remote.clone()])?;
        member.welcome(&welcome, alice, &remote, head, &roster)?;
        if is_channel {
            install_channel(&mut sender, &genesis, head, &roster, own.clone(), &author)?;
            install_channel(&mut reader, &genesis, head, &roster, remote, &member)?;
        } else {
            install(&mut sender, &genesis, head, own.clone(), roster.clone(), &author)?;
            install(&mut reader, &genesis, head, remote, roster, &member)?;
        }
        let audience = reader.repository.revision_roster(id, head)?.context("Authenticated roster")?.audience;
        let issued = now()?;
        let send = |reader: &mut Owner2, event: Application| -> Result<Id> {
            let event_id = event.id()?;
            let header = event.header();
            let (ciphertext, publication) = match &event {
                Application::Text(text) => (author.encrypt(&own, text)?, channel::PublicationKind::Text),
                Application::Revision(revision) => (author.encrypt_revision(&own, revision)?, channel::PublicationKind::Revision),
                Application::File(_) | Application::Reply(_) | Application::ReplyRevision(_)
                | Application::Reaction(_) => anyhow::bail!("Text history fixture"),
            };
            let ciphertext = group::Limited::new(ciphertext)?;
            let payload = if is_channel {
                Payload::ChannelPublication { header: Signed::new(&a.device, channel::HEADER, channel::PublicationHeader {
                    channel:id, head, publisher_leaf:own.data.id, audience, request:header.request,
                    kind:publication, sequence:header.sequence, previous:header.previous, event:event_id,
                    issued, expires:issued + group::DELIVERY_TTL,
                }, group::MAX_APPLICATION)?, ciphertext }
            } else if publication == channel::PublicationKind::Text {
                Payload::Text { event:event_id, ciphertext }
            } else {
                Payload::Revision { event:event_id, ciphertext }
            };
            let packet = sender.group_packet(id, head, [0; 32], payload)?;
            assert!(reader.group_ingest_from(alice, packet)?.is_some());
            Ok(event_id)
        };
        let text = |sequence, previous, body: &str| Signed::new(&a.device,
            if is_channel { channel::PUBLICATION } else { group::EVENT }, group::Event {
                group:id, head, member:own.data.id, request:[sequence as u8; 16], sequence, previous,
                parents:Default::default(), text:body.into(),
            }, group::MAX_APPLICATION);
        let original_id = send(&mut reader, Application::Text(text(1, None, "MLS original")?))?;
        let target = db::reading::Target::Room(id);
        let captured = if search {
            Some(serde_json::from_value::<SearchPage>(reader.search_begin(target, "MLS")?)?)
        } else {
            None
        };
        let other = send(&mut reader, Application::Text(text(2, Some(original_id), "MLS other original")?))?;
        if let Some(captured) = &captured {
            let result: SearchPage = serde_json::from_value(reader.search_step(&captured.token, 1, false)?)?;
            assert_eq!(result.progress, SearchProgress::Complete);
            assert_eq!((result.scanned, result.total, result.matches), (1, 1, 1));
            let (found, point, _) = reader.search_point(&result.token, result.page, original_id)?;
            assert_eq!(found, target);
            assert_eq!(point.event(), original_id);
            assert!(reader.search_point(&result.token, result.page, other).is_err());
        }
        let original = rev::Original {
            scope: if is_channel { rev::Scope::Channel { id, head } } else { rev::Scope::Group { id, head } },
            event:original_id, author:rev::Author::Member(LeafIdentity::from_leaf(&own)?), audience:Some(audience),
        };
        let bind = |sequence, previous, predecessor, version, request, operation| Signed::new(&a.device,
            if is_channel { rev::CHANNEL_EVENT } else { rev::GROUP_EVENT }, rev::Event {
                group:id, head, member:own.data.id, sequence, previous:Some(previous), parents:Default::default(),
                revision:rev::Revision { original, predecessor, version, request,
                    edit_stamp:[sequence as u8; 32], audience:Some(audience), operation },
            }, group::MAX_APPLICATION);
        let mut expected = vec![page::row(original_id, 0, Some("MLS original"), false, "applied")];
        let mut previous = other;
        let mut predecessor = original_id;
        for version in 1..=rev::MAX_EDITS {
            let text = format!("MLS edit {version}");
            let edit = bind(u32::from(version) + 2, previous, predecessor, version, [20 + version; 16], rev::Operation::Edit(text.clone()))?;
            predecessor = send(&mut reader, Application::Revision(edit))?;
            previous = predecessor;
            expected.push(page::row(predecessor, version, Some(&text), false, "applied"));
        }
        let edited = if let Some(captured) = &captured {
            assert!(reader.search_status(&captured.token).is_err());
            Some(serde_json::from_value::<SearchPage>(reader.search_begin(target, "MLS EDIT 8")?)?)
        } else {
            None
        };
        let stale = page::cursor(&reader.group_version_history(id, original_id, 0, None)?)?;
        let last = rev::MAX_EDITS + 1;
        let mut siblings = Vec::new();
        for index in 0..3u8 {
            let sequence = u32::from(last + index) + 2;
            let mut selected = None;
            // Both selected proofs must be extra rows beyond the retained branch.
            for marker in 1..=64 {
                let mut request = [197 + index; 16];
                request[0] = marker;
                let retract = bind(sequence, previous, predecessor, last, request, rev::Operation::Retract)?;
                if (rev::Event::id(&retract)?[0] >= 128) == (index == 0) {
                    selected = Some(retract);
                    break;
                }
            }
            previous = send(&mut reader, Application::Revision(selected.context("Bounded sibling ordering fixture")?))?;
            siblings.push(previous);
            if index == 0 && let Some(edited) = &edited {
                assert!(reader.search_status(&edited.token).is_err());
                let mut retracted: SearchPage = serde_json::from_value(reader.search_begin(target, "MLS EDIT 8")?)?;
                while retracted.progress == SearchProgress::Scanning {
                    retracted = serde_json::from_value(reader.search_step(&retracted.token, retracted.step + 1, false)?)?;
                }
                assert_eq!(retracted.progress, SearchProgress::Complete);
                assert_eq!(retracted.matches, 0);
            }
        }
        expected.push(page::row(siblings[0], last, None, true, "withdrawn_by_conflict"));
        siblings[1..].sort_unstable();
        for &event in &siblings[1..] { expected.push(page::row(event, last, None, true, "conflict_evidence")); }
        let chain = reader.repository.revision_chain(db::revisions::Location::Group(id), original_id)?.context("MLS conflict")?;
        assert_eq!(chain.conflict.context("MLS conflict evidence")?.evidence, siblings[1..]);
        if search {
            let captured: SearchPage = serde_json::from_value(reader.search_begin(target, "MLS edit 8")?)?;
            let generation = reader.repository.generation();
            let projection = reader.repository.projection_generation();
            let sequence = u32::from(last) + 5;
            let extra = (1..=64u8).find_map(|marker| {
                let mut request = [250; 16];
                request[0] = marker;
                let event = bind(sequence, previous, predecessor, last, request, rev::Operation::Retract).ok()?;
                (rev::Event::id(&event).ok()?[0] >= 128).then_some(event)
            }).context("Bounded non-retained sibling fixture")?;
            send(&mut reader, Application::Revision(extra))?;
            assert!(reader.repository.generation() > generation);
            assert_eq!(reader.repository.projection_generation(), projection);
            assert_eq!(reader.repository.revision_chain(db::revisions::Location::Group(id), original_id)?, Some(chain.clone()));
            reader.search_status(&captured.token)?;
            println!("LOCAL_SEARCH_NO_CHANGE {kind:?} authenticated_unretained_sibling=true current_session=true");
        }
        assert_eq!(reader.group_version_projection(&record(&reader, id)?, original_id, false)?["event"], hex(&predecessor));
        assert!(reader.group_version_history(id, original_id, 2, stale).is_err());
        let first = reader.group_version_history(id, original_id, 0, None)?;
        assert!(reader.group_version_history(id, other, 2, page::cursor(&first)?).is_err());
        let wrong_scope = reader.repository.revision_cursor(db::revisions::Location::Group([99; 32]), original_id, Some(&chain), 2)?;
        assert!(reader.group_version_history(id, original_id, 2, Some(wrong_scope)).is_err());
        let pages = page::pages(original_id, &expected, |offset, cursor| reader.group_version_history(id, original_id, offset, cursor))?;
        let location = db::revisions::Location::Group(id);
        let last_offset = expected.len() - 1;
        let last_cursor = reader.repository.revision_cursor(location, original_id, Some(&chain), last_offset)?;
        let one_row = reader.group_version_history(id, original_id, last_offset, Some(last_cursor))?;
        assert_eq!(one_row["versions"], serde_json::json!([pages[5]["versions"][1]]));
        assert!(one_row["next"].is_null() && one_row["cursor"].is_null());
        assert!(reader.repository.revision_cursor(location, other, Some(&chain), 2).is_err());
        assert!(reader.group_version_history(id, original_id, expected.len(), page::cursor(&pages[4])?).is_err());
        drop(reader);
        let mut reader = b.owner(&home, false)?;
        if let Some(edited) = &edited {
            assert!(reader.search_status(&edited.token).is_err());
            let before = reading_room_summary(&reader, id)?;
            let mut verified: SearchPage = serde_json::from_value(reader.search_begin(target, "mls edit 8")?)?;
            while verified.progress == SearchProgress::Scanning {
                verified = serde_json::from_value(reader.search_step(&verified.token, verified.step + 1, false)?)?;
            }
            assert_eq!(verified.progress, SearchProgress::Complete);
            assert_eq!(verified.matches, 1);
            assert_eq!(verified.hits[0].event, hex(&original_id));
            let (_, point, _) = reader.search_point(&verified.token, verified.page, original_id)?;
            assert_eq!(point.event(), original_id);
            assert_eq!(reading_room_summary(&reader, id)?, before);
            println!("LOCAL_SEARCH_ROOM {kind:?} original={} captured=1 conflict_uses_predecessor=true retract_hidden=true unread_unchanged=true reopen=true", hex(&original_id));
        }
        let again = page::pages(original_id, &expected, |offset, cursor| reader.group_version_history(id, original_id, offset, cursor))?;
        assert_eq!(again, pages);
        if is_channel && let Some(path) = std::env::var_os("KILOGRAM_REVISION_PAGE_FIXTURE_OUT") {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
            serde_json::to_writer(&mut file, &again)?;
            file.sync_all()?;
        }
        println!("REVISION_HISTORY_PAGINATION {kind:?} rows={} pages={} final_event={} reopen=true stale_wrong_scope_wrong_original_end_refused=true flanks=two_proofs",
            expected.len(), pages.len(), hex(&siblings[2]));
    }
    Ok(())
}

#[test]
fn message_revisions_channel_signed_skip_preserves_dependent_source() -> Result<()> {
    channel_signed_skip_preserves_dependent_source(false)
}

#[test]
fn reading_room_boundary_signed_skip_and_revision_are_not_originals() -> Result<()> {
    channel_signed_skip_preserves_dependent_source(true)
}

fn channel_signed_skip_preserves_dependent_source(reading: bool) -> Result<()> {
    use kilogram_protocol::{group_files_v1::LeafIdentity, revisions_v1 as rev};
    let dir = disposable()?;
    let a = Member::new(dir.path(), "skip-a-root", 51)?;
    let b = Member::new(dir.path(), "skip-b-root", 52)?;
    let id = [229; 32];
    let mut publisher = a.owner(&dir.path().join("a"), true)?;
    let home = dir.path().join("b");
    let mut reader = b.owner(&home, true)?;
    revision_layout(&mut publisher)?;
    revision_layout(&mut reader)?;
    if reading { reading_room_layout(&mut reader)?; }
    let (alice, bob) = (peer(&a.credential()?), peer(&b.credential()?));
    let genesis = Signed::new(&a.device, channel::GENESIS,
        group::Genesis { group: id, title: "Skip and exact dependency".into(), creator: alice }, 1024)?;
    let (aw, bw) = (WorkingMls::empty(id), WorkingMls::empty(id));
    let al = aw.create_leaf_in(&a.device, alice, [1; 32], [0; 32], channel::PUBLISHER)?;
    let bl = bw.create_leaf_in(&b.device, bob, [2; 32], [5; 32], channel::READER)?;
    aw.create(&al)?;
    let (head, _, welcome) = aw.add(&al, &bl, &bw.key_package(&bl)?)?;
    let roster = group::Roster::new(vec![al.clone(), bl.clone()])?;
    bw.welcome(&welcome, alice, &bl, head, &roster)?;
    install_channel(&mut publisher, &genesis, head, &roster, al.clone(), &aw)?;
    install_channel(&mut reader, &genesis, head, &roster, bl, &bw)?;
    let audience = publisher.channel_audience(&record(&publisher, id)?)?;
    let wall = now()?;
    let make = |application: Application, ciphertext: Vec<u8>, kind: channel::PublicationKind,
                expires: u64| -> Result<_> {
        let body = application.header();
        let event = application.id()?;
        let header = Signed::new(&a.device, channel::HEADER, channel::PublicationHeader {
            channel:id, head, publisher_leaf:al.data.id, audience, request:body.request, kind,
            sequence:body.sequence, previous:body.previous, event,
            issued:expires - group::DELIVERY_TTL, expires,
        }, group::MAX_APPLICATION)?;
        let packet = publisher.group_packet(id, head, [0; 32], Payload::ChannelPublication {
            header:header.clone(), ciphertext:group::Limited::new(ciphertext)?,
        })?;
        let position = channel::PublicationHeader::position(&header, group::frame_id(&packet)?)?;
        Ok((position, packet))
    };
    let text = |sequence, previous, body: &str| Signed::new(&a.device, channel::PUBLICATION, group::Event {
        group:id, head, member:al.data.id, request:[sequence as u8; 16], sequence, previous,
        parents:Default::default(), text:body.into(),
    }, group::MAX_APPLICATION);
    let original = text(1, None, "Expired original")?;
    let (skipped, original_packet) = make(Application::Text(original.clone()), aw.encrypt(&al, &original)?,
        channel::PublicationKind::Text, wall - 1)?;
    let skip = Signed::new(&a.device, channel::POSITION, channel::Skip {
        channel:id, parent:head, position:skipped
    }, channel::PREFIX_LIMIT)?;
    let skip = publisher.group_packet(id, head, bob.device, Payload::ChannelSkip(skip))?;
    let before_skip = reader.repository.group_secrets(id)?.context("Reader before Skip")?;
    reader.group_ingest_from(alice, skip)?;
    assert!(reader.repository.group_secrets(id)?.context("Reader skipped without decrypt")?.as_slice() == before_skip.as_slice());
    assert_eq!(&reader.repository.channel_epoch(id, head)?.positions[..], &[skipped]);
    assert!(reader.repository.group_event(id, skipped.event)?.is_none());

    if reading {
        assert_eq!(reading_room_summary(&reader, id)?.cut, 0);
    }

    let revision = Signed::new(&a.device, rev::CHANNEL_EVENT, rev::Event {
        group:id, head, member:al.data.id, sequence:2, previous:Some(skipped.event),
        parents:Default::default(), revision:rev::Revision {
            original:rev::Original { scope:rev::Scope::Channel { id, head }, event:skipped.event,
                author:rev::Author::Member(LeafIdentity::from_leaf(&al)?), audience:Some(audience) },
            predecessor:skipped.event, version:1, request:[7; 16], edit_stamp:[8; 32],
            audience:Some(audience), operation:rev::Operation::Edit("Never projected after Skip".into()),
        },
    }, group::MAX_APPLICATION)?;
    let (dependent, packet) = make(Application::Revision(revision.clone()), aw.encrypt_revision(&al, &revision)?,
        channel::PublicationKind::Revision, wall + group::DELIVERY_TTL)?;
    #[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
    {
        reader.repository.verification_revision_quota(true)?;
        let generation = reader.repository.generation();
        let refusal = reader.group_ingest_from(alice, packet.clone()).expect_err("Dependent revision exceeded shared quota");
        assert!(matches!(refusal.downcast_ref::<db::Error>(), Some(db::Error::Quota)), "{refusal:#}");
        assert_eq!(reader.repository.generation(), generation);
        assert_eq!(&reader.repository.channel_epoch(id, head)?.positions[..], &[skipped]);
        assert!(reader.repository.group_event(id, dependent.event)?.is_none());
        assert!(reader.group_revision_request(id, &revision.data.revision)?.is_none());
        assert!(reader.repository.group_secrets(id)?.context("Quota did not change Native")?.as_slice() == before_skip.as_slice());
        drop(reader);
        reader = b.owner(&home, false)?;
        assert_eq!(reader.repository.generation(), generation);
        assert!(reader.group_revision_request(id, &revision.data.revision)?.is_none());
        reader.repository.verification_revision_quota(false)?;
        println!("MESSAGE_REVISIONS_MLS_QUOTA rollback=true no_source_prefix_or_receipt=true unchanged_mls=true reopen_retry_same_packet=true");
    }
    assert!(reader.group_ingest_from(alice, packet.clone())?.is_some());
    drop(reader);
    let mut reader = b.owner(&home, false)?;
    let epoch = reader.repository.channel_epoch(id, head)?;
    assert_eq!(&epoch.positions[..], &[skipped, dependent]);
    assert_eq!(&epoch.skipped[..], &[1]);
    let audit = reader.group_revision_audit(id, dependent.event)?;
    assert_eq!(audit["dependency_unavailable"], true);
    assert_eq!(audit["source"], serde_json::to_value(revision)?);
    assert!(reader.repository.revision_chain(db::revisions::Location::Group(id), skipped.event)?.is_none());
    assert!(reader.repository.group_event(id, skipped.event)?.is_none());
    if reading {
        assert_eq!(reading_room_summary(&reader, id)?.cut, 0);
    }
    let generation = reader.repository.generation();
    let native = reader.repository.group_secrets(id)?.context("Reader after revision")?;
    assert!(reader.group_ingest_from(alice, packet)?.is_some());
    assert_eq!(reader.repository.generation(), generation);
    assert!(reader.repository.group_secrets(id)?.context("Reader exact duplicate")?.as_slice() == native.as_slice());
    let old = reader.group_ingest_from(alice, original_packet)?.context("Skip receipt")?;
    assert!(matches!(old.data.payload, Payload::Receipt { delivery: Delivery::Expired, .. }));

    let later = text(3, Some(dependent.event), "Later publication")?;
    let (next, packet) = make(Application::Text(later.clone()), aw.encrypt(&al, &later)?,
        channel::PublicationKind::Text, wall + group::DELIVERY_TTL)?;
    assert!(reader.group_ingest_from(alice, packet)?.is_some());
    assert_eq!(&reader.repository.channel_epoch(id, head)?.positions[..], &[skipped, dependent, next]);
    assert!(reader.repository.group_event(id, next.event)?.is_some());
    let page = reader.group_page(id, None)?;
    assert!(page["rows"].as_array().context("Publication history")?.iter()
        .any(|row| row["id"] == hex(&next.event)));
    assert!(!page["rows"].as_array().context("Publication history")?.iter()
        .any(|row| row["id"] == hex(&skipped.event) || row["id"] == hex(&dependent.event)));
    if reading {
        let summary = reading_room_summary(&reader, id)?;
        assert_eq!(summary.exact, vec![(1, next.event)]);
        assert_eq!(summary.cut, 1);
        println!("READING_SIGNED_SKIP no_skip_or_revision_mark=true reopen=true next={}", hex(&next.event));
    }
    println!("MESSAGE_REVISIONS_SIGNED_SKIP exact_position=true unavailable_audit=true duplicate_no_commit=true reopen_prefix=true later_publication=true");
    Ok(())
}

#[test]
fn closed_channel_large_account_commit_keeps_512_kib_boundary_and_can_close() -> Result<()> {
    let dir = disposable()?;
    let a = Member::new(dir.path(), "large-a-root", 56)?;
    let b = Member::new(dir.path(), "large-b-root", 57)?;
    let home = dir.path().join("large-a");
    let mut publisher = a.owner(&home, true)?;
    channel_layout(&mut publisher)?;
    let (alice, bob) = (peer(&a.credential()?), peer(&b.credential()?));
    let id = [212; 32];
    let genesis = Signed::new(
        &a.device, channel::GENESIS, group::Genesis { group: id, title: "Заполненный канал".into(), creator: alice }, 1024,
    )?;
    let (work, reader) = (WorkingMls::empty(id), WorkingMls::empty(id));
    let leaf = work.create_leaf_in(&a.device, alice, [1; 32], [0; 32], channel::PUBLISHER)?;
    let remote = reader.create_leaf_in(&b.device, bob, [2; 32], [5; 32], channel::READER)?;
    work.create(&leaf)?;
    let (first, _, _) = work.add(&leaf, &remote, &reader.key_package(&remote)?)?;
    let roster = group::Roster::new(vec![leaf.clone(), remote])?;
    install_channel(&mut publisher, &genesis, first, &roster, leaf.clone(), &work)?;
    let issued = now()?;
    // Controlled retained-history fixture. Every signed position goes through
    // Vault's one-position append rule; the old deliveries are already settled.
    for epoch_index in 0..64u64 {
        let parent = record(&publisher, id)?.head;
        let mut epoch = store::ChannelEpoch::new(parent);
        for sequence in 1..=channel::EPOCH_PUBLICATIONS as u32 {
            let mut change = Change::edit(record(&publisher, id)?)?;
            let audience = publisher.channel_audience(&change.apply.record)?;
            let previous = epoch.positions.last().map(|position| position.event);
            let count = epoch_index * 64 + u64::from(sequence);
            let mut request = [0; 16];
            request[..8].copy_from_slice(&count.to_le_bytes());
            let post = Signed::new(&a.device, channel::PUBLICATION, group::Event {
                group: id, head: parent, member: leaf.data.id, request, sequence,
                previous, parents: Default::default(), text: format!("Публикация {count}"),
            }, group::MAX_APPLICATION)?;
            let event = group::event_id(&post)?;
            let header = Signed::new(&a.device, channel::HEADER, channel::PublicationHeader {
                channel: id, head: parent, publisher_leaf: leaf.data.id, audience, request,
                kind: channel::PublicationKind::Text, sequence, previous, event, issued,
                expires: issued + group::DELIVERY_TTL,
            }, group::MAX_APPLICATION)?;
            let packet = publisher.group_packet(id, parent, [0; 32], Payload::ChannelPublication {
                header: header.clone(),
                ciphertext: group::Limited::new(work.encrypt(&leaf, &post)?)?,
            })?;
            let wire_id = group::frame_id(&packet)?;
            epoch.positions.push(channel::PublicationHeader::position(&header, wire_id)?)?;
            store_event(&mut change, event, Application::Text(post), Some(sequence),
                group::Limited::new(vec![(bob, Delivery::Stored)])?)?;
            if count <= store::RECEIPT_LIMIT as u64 {
                change.apply.record.seen.push(Seen { wire_id, event: Some(event), delivery: Delivery::Stored })?;
            }
            change.channel.epochs.push(epoch.clone())?;
            publisher.save_group(change).with_context(|| format!("Fixture position {count}"))?;
        }
        if epoch_index == 63 {
            break;
        }
        let (head, control) = work.rotate(&leaf, parent, &roster)?;
        let advance = Signed::new(&a.device, channel::ADVANCE, group::Transition {
            group: id, parent, head, commit: group::Limited::new(control)?,
            previous_roster: roster.clone(), roster: roster.clone(), change: group::Change::ChannelRotate,
        }, group::MAX_CONTROL)?;
        let mut change = Change::edit(record(&publisher, id)?)?;
        publisher.seal_channel_epoch(&mut change, &group::Decision::Commit(advance.clone()))?;
        publisher.install_group_epoch(&mut change, &advance.data)?;
        publisher.retain_group_transition(&mut change, advance)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        publisher.save_group(change).with_context(|| format!("Fixture epoch {epoch_index}"))?;
    }

    let before = record(&publisher, id)?;
    assert_eq!(before.events.len(), store::HISTORY_LIMIT);
    assert_eq!(before.seen.len(), store::RECEIPT_LIMIT);
    let current_epoch = publisher.repository.channel_epoch(id, before.head)?;
    assert_eq!(current_epoch.positions.len(), channel::EPOCH_PUBLICATIONS);
    let old_secrets = publisher.repository.group_secrets(id)?.context("Retained MLS state")?;
    let generation = publisher.repository.generation();
    let (next, control) = work.rotate(&leaf, before.head, &roster)?;
    let advance = Signed::new(&a.device, channel::ADVANCE, group::Transition {
        group: id, parent: before.head, head: next, commit: group::Limited::new(control)?,
        previous_roster: roster.clone(), roster, change: group::Change::ChannelRotate,
    }, group::MAX_CONTROL)?;
    let mut change = Change::edit(before.clone())?;
    publisher.seal_channel_epoch(&mut change, &group::Decision::Commit(advance.clone()))?;
    publisher.install_group_epoch(&mut change, &advance.data)?;
    publisher.retain_group_transition(&mut change, advance)?;
    change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
    let operation = db::AccountOperation::Channel {
        group: Box::new(change.apply),
        channel: Box::new(change.channel),
        file: None,
    };
    let mut invalid = operation.clone();
    if let db::AccountOperation::Channel { group, .. } = &mut invalid {
        group.secrets = SecretChange::Replace(vec![1; store::OPERATION_LIMIT]);
    }
    let operation_bytes = postcard::to_allocvec(&(generation, &operation))?.len();
    let refused_bytes = postcard::to_allocvec(&(generation, &invalid))?.len();
    assert!((192 * 1024 + 1..=512 * 1024).contains(&operation_bytes), "{operation_bytes}");
    assert!(refused_bytes > 512 * 1024);
    assert!(matches!(publisher.repository.account_commit(generation, [79; 32], invalid,
        &mut || panic!("oversized operation reached the durable-write gate")),
        Err(db::Error::Bound("account operation"))));
    assert_eq!(publisher.repository.generation(), generation);
    assert_eq!(record(&publisher, id)?.revision, before.revision);
    assert_eq!(publisher.repository.channel_epoch(id, before.head)?, current_epoch);
    assert_eq!(publisher.repository.group_secrets(id)?.context("MLS state after bound")?.as_slice(), old_secrets.as_slice());
    publisher.repository.account_commit(generation, [80; 32], operation, &mut || Ok(()))?;
    assert_eq!(record(&publisher, id)?.revision, before.revision + 1);
    assert_eq!(record(&publisher, id)?.head, next);
    publisher.leave_group(id, next)?;
    drop(publisher);
    let publisher = a.owner(&home, false)?;
    let closed = record(&publisher, id)?;
    assert_eq!(closed.phase, Phase::Closed);
    assert_eq!(closed.events.len(), before.events.len());
    assert_eq!(closed.seen.len(), before.seen.len());
    assert!(publisher.repository.group_secrets(id)?.is_none());
    assert!(publisher.repository.channel_epoch(id, before.head)?.prefix.is_some());
    println!("CHANNEL_CAP accepted={operation_bytes} refused={refused_bytes} history={} receipts={}",
        closed.events.len(), closed.seen.len());
    Ok(())
}

#[test]
fn closed_channel_exhausted_reader_reopens_and_leaves_through_dispatch() -> Result<()> {
    let dir = disposable()?;
    let a = Member::new(dir.path(), "window-a-root", 53)?;
    let b = Member::new(dir.path(), "window-b-root", 54)?;
    let c = Member::new(dir.path(), "window-c-root", 55)?;
    let a_home = dir.path().join("window-a");
    let b_home = dir.path().join("window-b");
    let mut publisher = a.owner(&a_home, true)?;
    let mut reader = b.owner(&b_home, true)?;
    let mut sibling = c.owner(&dir.path().join("window-c"), true)?;
    for owner in [&mut publisher, &mut reader, &mut sibling] {
        channel_layout(owner)?;
    }
    let (alice, bob, carol) = (peer(&a.credential()?), peer(&b.credential()?), peer(&c.credential()?));
    let id = [211; 32];
    let genesis = Signed::new(
        &a.device, channel::GENESIS, group::Genesis { group: id, title: "Задержка канала".into(), creator: alice }, 1024,
    )?;
    let (aw, bw, cw) = (WorkingMls::empty(id), WorkingMls::empty(id), WorkingMls::empty(id));
    let al = aw.create_leaf_in(&a.device, alice, [1; 32], [0; 32], channel::PUBLISHER)?;
    let bl = bw.create_leaf_in(&b.device, bob, [2; 32], [5; 32], channel::READER)?;
    let cl = cw.create_leaf_in(&c.device, carol, [3; 32], [6; 32], channel::READER)?;
    aw.create(&al)?;
    let (parent, _, welcome) = aw.add(&al, &bl, &bw.key_package(&bl)?)?;
    let pair = group::Roster::new(vec![al.clone(), bl.clone()])?;
    bw.welcome(&welcome, alice, &bl, parent, &pair)?;
    let (origin, commit, welcome) = aw.add(&al, &cl, &cw.key_package(&cl)?)?;
    let roster = group::Roster::new(vec![al.clone(), bl.clone(), cl.clone()])?;
    bw.advance(alice, &group::Transition {
        group: id, parent, head: origin, commit: group::Limited::new(commit)?,
        previous_roster: pair, roster: roster.clone(),
        change: group::Change::Add { invitation: [6; 32], member: cl.data.id },
    })?;
    cw.welcome(&welcome, alice, &cl, origin, &roster)?;
    install_channel(&mut publisher, &genesis, origin, &roster, al.clone(), &aw)?;
    install_channel(&mut reader, &genesis, origin, &roster, bl.clone(), &bw)?;
    install_channel(&mut sibling, &genesis, origin, &roster, cl.clone(), &cw)?;
    let old_cursor = reader.channel_outgoing_for(&record(&reader, id)?, alice, now()?, None)?
        .context("Reader cursor")?;
    publisher.group_ingest_from(bob, old_cursor.clone())?;
    drop(reader);
    for step in 1..=65 {
        let prior = record(&publisher, id)?;
        let parent = prior.head;
        let cursor = sibling.channel_outgoing_for(&record(&sibling, id)?, alice, now()?, None)?
            .context("Continuing reader cursor")?;
        publisher.group_ingest_from(carol, cursor)?;
        let (head, commit) = aw.rotate(&al, parent, &roster)?;
        let advance = Signed::new(&a.device, channel::ADVANCE, group::Transition {
            group: id, parent, head, commit: group::Limited::new(commit)?,
            previous_roster: roster.clone(), roster: roster.clone(), change: group::Change::ChannelRotate,
        }, group::MAX_CONTROL)?;
        let mut change = Change::edit(record(&publisher, id)?)?;
        publisher.seal_channel_epoch(&mut change, &group::Decision::Commit(advance.clone()))?;
        publisher.install_group_epoch(&mut change, &advance.data)?;
        publisher.retain_group_transition(&mut change, advance)?;
        change.apply.secrets = SecretChange::Replace(aw.snapshot()?.to_vec());
        publisher.save_group(change)?;
        for expected_prefix in [true, false] {
            let frame = publisher.channel_outgoing_for(&record(&publisher, id)?, carol, now()?, None)?
                .context("Continuing reader turn")?;
            assert_eq!(matches!(frame.data.payload, Payload::ChannelPrefix(_)), expected_prefix);
            sibling.group_ingest_from(alice, frame)?;
            let cursor = sibling.channel_outgoing_for(&record(&sibling, id)?, alice, now()?, None)?
                .context("Continuing reader progress")?;
            publisher.group_ingest_from(carol, cursor)?;
        }
        assert_eq!(record(&sibling, id)?.head, head);
        if step == 64 {
            assert!(publisher.repository.channel_windows(id)?.is_empty());
            assert!(matches!(publisher.channel_outgoing_for(&record(&publisher, id)?, bob, now()?, None)?
                .context("Boundary still recoverable")?.data.payload, Payload::ChannelPrefix(_)));
        }
    }
    let exhausted = publisher.repository.channel_windows(id)?;
    assert_eq!(exhausted.len(), 1);
    let window = exhausted[0];
    assert_eq!(window.reader_leaf, bl.data.id);
    assert_eq!(window.requested, origin);
    assert_eq!(window.earliest.epoch, origin.epoch + 1);
    assert_eq!(record(&publisher, id)?.transitions.len(), 64);
    drop(publisher);
    let mut publisher = a.owner(&a_home, false)?;
    let mut reader = b.owner(&b_home, false)?;
    let publisher_before = publisher.repository.generation();
    assert!(publisher.group_ingest_from(bob, old_cursor)?.is_none());
    assert_eq!(publisher.repository.generation(), publisher_before);
    let notice = publisher.channel_outgoing_for(&record(&publisher, id)?, bob, now()?, None)?
        .context("Publisher reopened window notice")?;
    assert_eq!(notice.data.payload, Payload::ChannelWindowExhausted(window));
    let forged = reader.group_packet(id, origin, bob.device, Payload::ChannelWindowExhausted(window))?;
    assert!(reader.group_ingest_from(bob, forged).is_err());
    assert!(reader.repository.channel_windows(id)?.is_empty());
    assert!(reader.group_ingest_from(alice, notice.clone())?.is_none());
    let reader_generation = reader.repository.generation();
    assert!(reader.group_ingest_from(alice, notice.clone())?.is_none());
    assert_eq!(reader.repository.generation(), reader_generation);
    drop(reader);
    let mut reader = b.owner(&b_home, false)?;
    let card = reader.group_view()?;
    assert_eq!(card["groups"][0]["channel_window_exhausted"], true);
    assert_eq!(record(&reader, id)?.phase, Phase::Active);
    assert!(reader.channel_outgoing_for(&record(&reader, id)?, alice, now()?, None)?.is_none());
    let same_head = record(&publisher, id)?.head;
    assert_eq!(record(&sibling, id)?.head, same_head);
    assert!(sibling.repository.channel_windows(id)?.is_empty());
    reader.leave_group(id, origin)?;
    let leave = reader.channel_outgoing_for(&record(&reader, id)?, alice, now()?, None)?.context("Explicit leave")?;
    let receipt = publisher.group_ingest_from(bob, leave)?.context("Leave receipt")?;
    reader.group_ingest_from(alice, receipt)?;
    let removed = publisher.channel_outgoing_for(&record(&publisher, id)?, bob, now()?, None)?
        .context("Removal after explicit leave")?;
    reader.group_ingest_from(alice, removed)?;
    assert_eq!(record(&reader, id)?.phase, Phase::Removed);
    assert!(publisher.repository.channel_windows(id)?.is_empty());
    let current = record(&publisher, id)?;
    let offer = Signed::new(&a.device, channel::INVITE, group::Invitation {
        genesis, id: [17; 32], head: current.head, target: bob,
        audience: group::Limited::new(vec![alice, bob, carol])?, expires: now()? + 60,
    }, group::MAX_CONTROL)?;
    let offer = publisher.group_packet(id, current.head, bob.device, Payload::Invite(offer))?;
    reader.group_ingest_from(alice, offer)?;
    assert!(reader.group_ingest_from(alice, notice)?.is_none());
    assert!(reader.repository.channel_windows(id)?.is_empty());
    assert_eq!(record(&reader, id)?.phase, Phase::Invited);
    println!("CHANNEL_WINDOW origin={} earliest={} sibling={} transitions=64", origin.epoch, window.earliest.epoch, same_head.epoch);
    Ok(())
}

#[test]
fn closed_channel_prefix_early_decision_and_lost_reply_survive_reopen() -> Result<()> {
    channel_prefix_replay(false)
}

#[test]
fn message_reactions_channel_prior_head_receipt_and_absence() -> Result<()> {
    channel_prefix_replay(true)
}

fn channel_prefix_replay(reactions: bool) -> Result<()> {
    use channel::{Audience, ContentIntent, PublicationHeader, PublicationIntent, PublicationKind};
    let dir = disposable()?;
    let a = Member::new(dir.path(), "channel-a-root", 51)?;
    let b = Member::new(dir.path(), "channel-b-root", 52)?;
    let a_home = dir.path().join("channel-a");
    let b_home = dir.path().join("channel-b");
    let mut publisher = a.owner(&a_home, true)?;
    let mut reader = b.owner(&b_home, true)?;
    for owner in [&mut publisher, &mut reader] {
        if reactions {
            revision_layout(owner)?;
            reading_room_layout(owner)?;
            let layout = owner.repository.replies_layout()?;
            let token = [242; 32];
            owner.repository.account_commit(layout.generation, token, db::AccountOperation::InitializeReplies(store::GroupsUpgrade {
                source_generation: layout.generation, source_digest: layout.digest, token,
            }), &mut || Ok(()))?;
            let layout = owner.repository.reactions_layout()?;
            let token = [243; 32];
            owner.repository.account_commit(layout.generation, token, db::AccountOperation::InitializeReactions(store::GroupsUpgrade {
                source_generation: layout.generation, source_digest: layout.digest, token,
            }), &mut || Ok(()))?;
        } else {
            channel_layout(owner)?;
        }
    }
    let id = [210; 32];
    let alice = peer(&a.credential()?);
    let bob = peer(&b.credential()?);
    let genesis = Signed::new(
        &a.device,
        channel::GENESIS,
        group::Genesis {
            group: id,
            title: "Disposable replay".into(),
            creator: alice,
        },
        1024,
    )?;
    let aw = WorkingMls::empty(id);
    let bw = WorkingMls::empty(id);
    let al = aw.create_leaf_in(&a.device, alice, [1; 32], [0; 32], channel::PUBLISHER)?;
    let bl = bw.create_leaf_in(&b.device, bob, [2; 32], [5; 32], channel::READER)?;
    aw.create(&al)?;
    let (parent, _, welcome) = aw.add(&al, &bl, &bw.key_package(&bl)?)?;
    let roster = group::Roster::new(vec![al.clone(), bl.clone()])?;
    bw.welcome(&welcome, alice, &bl, parent, &roster)?;
    // Carrier membership and turn order are fixtures. The application receive,
    // prefix, durable commits, receipts, and reopen use the production path.
    for (owner, leaf, work) in [
        (&mut publisher, al.clone(), &aw),
        (&mut reader, bl.clone(), &bw),
    ] {
        install_channel(owner, &genesis, parent, &roster, leaf, work)?;
    }
    let prior = record(&publisher, id)?;
    let state = publisher.channel_state(&prior)?;
    let audience = Audience::new(state.membership, &roster)?;
    let request = [6; 16];
    let text = "Exact offline publication";
    let intent = PublicationIntent {
        channel: id,
        publisher_leaf: al.data.id,
        audience,
        request,
        content: ContentIntent::Text {
            draft_stamp: [7; 32],
            body_digest: group::digest(channel::PUBLICATION, text.as_bytes()),
        },
    };
    let generation = publisher.repository.generation();
    publisher.repository.account_commit(
        generation,
        [155; 32],
        db::AccountOperation::ChannelIntent {
            intent: intent.clone(),
            file: None,
            cancel: false,
        },
        &mut || Ok(()),
    )?;
    let signed = Signed::new(
        &a.device,
        channel::PUBLICATION,
        group::Event {
            group: id,
            head: parent,
            member: al.data.id,
            request,
            sequence: 1,
            previous: None,
            parents: Default::default(),
            text: text.into(),
        },
        group::MAX_APPLICATION,
    )?;
    let event = group::event_id(&signed)?;
    let ciphertext = group::Limited::new(aw.encrypt(&al, &signed)?)?;
    let denied = Signed::new(
        &b.device,
        channel::PUBLICATION,
        group::Event {
            group: id,
            head: parent,
            member: bl.data.id,
            request: [98; 16],
            sequence: 1,
            previous: None,
            parents: Default::default(),
            text: "Subscriber attempted publication".into(),
        },
        group::MAX_APPLICATION,
    )?;
    let issued = now()?;
    let denied_header = Signed::new(
        &b.device,
        channel::HEADER,
        PublicationHeader {
            channel: id,
            head: parent,
            publisher_leaf: bl.data.id,
            audience,
            request: denied.data.request,
            kind: PublicationKind::Text,
            sequence: 1,
            previous: None,
            event: group::event_id(&denied)?,
            issued,
            expires: issued + group::DELIVERY_TTL,
        },
        group::MAX_APPLICATION,
    )?;
    let denied = reader.group_packet(
        id,
        parent,
        alice.device,
        Payload::ChannelPublication {
            header: denied_header,
            ciphertext: group::Limited::new(bw.encrypt(&bl, &denied)?)?,
        },
    )?;
    let before_denial = publisher
        .repository
        .group_secrets(id)?
        .context("Publisher before denied frame")?;
    let generation = publisher.repository.generation();
    assert!(publisher.group_ingest_from(bob, denied).is_err());
    assert_eq!(publisher.repository.generation(), generation);
    assert_eq!(
        publisher
            .repository
            .group_secrets(id)?
            .context("Publisher after denied frame")?
            .as_slice(),
        before_denial.as_slice()
    );
    let header = Signed::new(
        &a.device,
        channel::HEADER,
        PublicationHeader {
            channel: id,
            head: parent,
            publisher_leaf: al.data.id,
            audience,
            request,
            kind: PublicationKind::Text,
            sequence: 1,
            previous: None,
            event,
            issued,
            expires: issued + group::DELIVERY_TTL,
        },
        group::MAX_APPLICATION,
    )?;
    let packet = publisher.group_packet(
        id,
        parent,
        [0; 32],
        Payload::ChannelPublication {
            header: header.clone(),
            ciphertext,
        },
    )?;
    let wire = group::frame_id(&packet)?;
    let mut change = Change::edit(prior)?;
    let mut epoch = store::ChannelEpoch::new(parent);
    epoch
        .positions
        .push(PublicationHeader::position(&header, wire)?)?;
    change.channel.epochs.push(epoch)?;
    store_event(
        &mut change,
        event,
        Application::Text(signed),
        Some(1),
        group::Limited::new(vec![(bob, Delivery::Queued)])?,
    )?;
    change.apply.request = Some(RequestReceipt {
        id: request,
        intent: intent.digest()?,
        event,
    });
    change.apply.secrets = SecretChange::Replace(aw.snapshot()?.to_vec());
    change.queue(packet.clone(), &[bob], Some(event), false)?;
    change.publication_gate = Some(PublicationGate {
        generation,
        not_before: issued,
        expires: issued + 60,
    });
    publisher.stop.store(true, std::sync::atomic::Ordering::Release);
    let refusal = publisher.save_group(change.clone()).expect_err("Stopped Owner published");
    publisher.stop.store(false, std::sync::atomic::Ordering::Release);
    assert!(matches!(refusal.downcast_ref::<db::Error>(), Some(db::Error::PolicyRejected("OwnerStopped"))));
    assert_eq!(publisher.repository.generation(), generation);
    assert_eq!(record(&publisher, id)?.head, parent);
    assert!(record(&publisher, id)?.debts.is_empty());
    assert!(publisher.repository.channel_epoch(id, parent)?.positions.is_empty());
    assert!(publisher.repository.group_request(id, request)?.is_none());
    assert!(publisher.repository.channel_original_intent(id, request)?.is_none());
    assert!(publisher.repository.group_event(id, event)?.is_none());
    assert!(publisher.repository.group_packet(id, wire).is_err());
    assert_eq!(publisher.repository.group_secrets(id)?.context("MLS state after stopped gate")?.as_slice(),
        before_denial.as_slice());
    publisher.save_group(change)?;

    let (head, commit) = aw.rotate(&al, parent, &roster)?;
    let rollover = Signed::new(
        &a.device,
        channel::ADVANCE,
        group::Transition {
            group: id,
            parent,
            head,
            commit: group::Limited::new(commit)?,
            previous_roster: roster.clone(),
            roster: roster.clone(),
            change: group::Change::ChannelRotate,
        },
        group::MAX_CONTROL,
    )?;
    let mut change = Change::edit(record(&publisher, id)?)?;
    publisher.seal_channel_epoch(&mut change, &group::Decision::Commit(rollover.clone()))?;
    publisher.install_group_epoch(&mut change, &rollover.data)?;
    publisher.retain_group_transition(&mut change, rollover.clone())?;
    change.apply.secrets = SecretChange::Replace(aw.snapshot()?.to_vec());
    publisher.save_group(change)?;
    let advance = publisher.group_packet(id, parent, [0; 32], Payload::Advance(rollover))?;
    assert!(reader.group_ingest_from(alice, advance.clone())?.is_none());
    assert_eq!(record(&reader, id)?.head, parent);
    assert!(
        reader
            .repository
            .channel_epoch(id, parent)?
            .waiting_decision
            .is_some()
    );
    drop(publisher);
    drop(reader);
    let mut publisher = a.owner(&a_home, false)?;
    let mut reader = b.owner(&b_home, false)?;
    assert_eq!(publisher.repository.group_packet(id, wire)?, packet);
    assert_eq!(
        publisher.repository.channel_original_intent(id, request)?,
        Some(intent)
    );
    assert_eq!(
        publisher.channel_text_request(id, audience, request, [7; 32], text)?,
        Some(event)
    );
    assert!(
        publisher
            .channel_text_request(id, audience, request, [8; 32], text)
            .is_err()
    );
    let cursor = reader
        .channel_outgoing_for(&record(&reader, id)?, alice, now()?, None)?
        .context("No cursor")?;
    publisher.group_ingest_from(bob, cursor)?;
    let prefix = publisher
        .channel_outgoing_for(&record(&publisher, id)?, bob, now()?, None)?
        .context("No prefix")?;
    assert!(matches!(prefix.data.payload, Payload::ChannelPrefix(_)));
    reader.group_ingest_from(alice, prefix)?;
    assert!(reader.group_ingest_from(alice, advance.clone())?.is_none());
    assert_eq!(record(&reader, id)?.head, parent);
    assert!(reader.group_ingest_from(alice, packet.clone())?.is_some());
    let snapshot = reader
        .repository
        .group_secrets(id)?
        .context("Reader snapshot after publication")?;
    drop(reader);
    let mut reader = b.owner(&b_home, false)?;
    let reply = reader
        .group_ingest_from(alice, packet.clone())?
        .context("Lost receipt readback")?;
    assert_eq!(
        reader
            .repository
            .group_secrets(id)?
            .context("Reader snapshot")?
            .as_slice(),
        snapshot.as_slice()
    );
    publisher.group_ingest_from(bob, reply)?;
    assert!(reader.group_ingest_from(alice, advance.clone())?.is_some());
    assert_eq!(record(&reader, id)?.head, head);
    assert_eq!(record(&reader, id)?.events.len(), 1);
    let stored = reader
        .group_ingest_from(alice, packet)?
        .context("Durable old receipt after merge")?;
    assert!(
        matches!(stored.data.payload, Payload::Receipt { wire_id, delivery: Delivery::Stored } if wire_id == wire)
    );
    if reactions {
        prior_head_reader_reactions(&mut publisher, &mut reader, id, parent, event, alice, bob)?;
        drop(publisher);
        drop(reader);
        println!("REACTION_CHANNEL_LOCAL_OWNERS_DROPPED");
        return Ok(());
    }
    let before_skip = reader
        .repository
        .group_secrets(id)?
        .context("Reader snapshot before deadline skip")?;
    let future = channel::Skip {
        channel: id,
        parent: head,
        position: channel::Position {
            sequence: 1,
            previous: None,
            event: [211; 32],
            wire: [212; 32],
            expires: now()? + 60,
            header: [213; 32],
        },
    };
    let frame = publisher.group_packet(
        id,
        head,
        bob.device,
        Payload::ChannelSkip(Signed::new(
            &a.device,
            channel::POSITION,
            future,
            channel::PREFIX_LIMIT,
        )?),
    )?;
    assert!(reader.group_ingest_from(alice, frame).is_err());
    let expired = channel::Skip {
        position: channel::Position {
            expires: now()?.saturating_sub(1),
            ..future.position
        },
        ..future
    };
    let frame = publisher.group_packet(
        id,
        head,
        bob.device,
        Payload::ChannelSkip(Signed::new(
            &a.device,
            channel::POSITION,
            expired,
            channel::PREFIX_LIMIT,
        )?),
    )?;
    assert!(reader.group_ingest_from(alice, frame)?.is_none());
    assert_eq!(reader.channel_state(&record(&reader, id)?)?.skipped, 1);
    assert_eq!(
        reader
            .repository
            .group_secrets(id)?
            .context("Reader snapshot after deadline skip")?
            .as_slice(),
        before_skip.as_slice()
    );
    assert!(
        reader
            .repository
            .group_event(id, expired.position.event)?
            .is_none()
    );
    println!(
        "CHANNEL_PREFIX_REPLAY event={} wire={} old_epoch={} current_epoch={}",
        hex(&event),
        hex(&wire),
        parent.epoch,
        head.epoch
    );
    Ok(())
}

fn prior_head_reader_reactions(
    publisher: &mut Owner2,
    reader: &mut Owner2,
    id: Id,
    original_head: Head,
    original: Id,
    alice: Peer,
    bob: Peer,
) -> Result<()> {
    use db::reactions::{self as state, ChannelChange, OwnSlot, RequestState, SetDesired};
    use kilogram_protocol::{reactions_v1 as react, replies_v1 as reply};
    let target = reply::Reference { scope: reply::Scope::Room { head: original_head },
        event: original, version: reply::Version::OriginalText };
    for (number, received) in [(1, true), (2, false)] {
        let reader_record = record(reader, id)?;
        let head = reader_record.head;
        let current = reader.repository.revision_roster(id, head)?.context("Channel membership tag")?;
        let domain = state::room_domain(&reader_record, &current)?;
        let reader_leaf = reader_record.local.as_ref().context("Current reader leaf")?;
        let publisher_leaf = reader_record.roster.iter().find(|leaf| leaf.data.peer == alice)
            .context("Current publisher leaf")?;
        let slot = OwnSlot { domain, actor: state::room_actor(reader_leaf)?, target };
        let request = [239 + number; 16];
        let intent = react::Intent { target, position: react::Position::Channel { sequence: 1 },
            audience: domain.audience()?, choice: Some(if received { react::Choice::Heart } else { react::Choice::Like }) };
        let command = SetDesired { slot, request, intent,
            expected: reader.repository.reaction_desired(slot)?.map_or(0, |row| row.revision) };
        let generation = reader.repository.generation();
        reader.repository.account_commit(generation, [235 + number; 32],
            db::AccountOperation::ReactionIntent(command), &mut || Ok(()))?;
        let step = reader.repository.reaction_next_step(domain, slot.actor)?;
        let signed = Signed::new(&reader.group_signer(id)?, react::CHANNEL_EVENT,
            react::ChannelEvent { channel: id, head, reader: reader_leaf.data.id,
                publisher: publisher_leaf.data.id, request, body: react::Body { step, intent } },
            react::MAX_APPLICATION)?;
        let event = react::ChannelEvent::id(&signed)?;
        let work = reader.group_protect(id)?;
        let ciphertext = work.encrypt_reaction(reader_leaf, head, &signed)?;
        let packet = reader.group_packet(id, head, alice.device, Payload::ChannelReaction { event, step, ciphertext })?;
        let wire_id = group::frame_id(&packet)?;
        let mut change = Change::edit(reader_record)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        change.channel.reaction = Some(ChannelChange::Enqueue { event: signed, wire_id });
        change.queue(packet.clone(), &[alice], None, false)?;
        reader.save_group(change)?;
        assert_eq!(reader.repository.reaction_request(request)?.context("Reader original")?.state,
            RequestState::Materialized(event));
        if received {
            let lost = publisher.group_ingest_from(bob, packet)?.context("Lost exact receipt")?;
            assert!(matches!(lost.data.payload, Payload::ReactionReceipt(receipt)
                if receipt.event == event && receipt.request == request && receipt.wire_id == wire_id
                    && receipt.effect == Some(react::Effect::Applied)));
        }
        let old = record(publisher, id)?;
        assert_eq!(old.head, head);
        let work = publisher.group_protect(id)?;
        let local = old.local.as_ref().context("Rollover publisher leaf")?;
        let (next, commit) = work.rotate(local, head, &old.roster)?;
        let rollover = Signed::new(&publisher.group_signer(id)?, channel::ADVANCE,
            group::Transition { group: id, parent: head, head: next, previous_roster: old.roster.clone(),
                roster: old.roster.clone(), commit: group::Limited::new(commit)?, change: group::Change::ChannelRotate },
            group::MAX_CONTROL)?;
        let mut change = Change::edit(old)?;
        publisher.seal_channel_epoch(&mut change, &group::Decision::Commit(rollover.clone()))?;
        publisher.install_group_epoch(&mut change, &rollover.data)?;
        publisher.retain_group_transition(&mut change, rollover.clone())?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        publisher.save_group(change)?;
        let prefix = publisher.repository.channel_epoch(id, head)?.prefix.context("Published prefix")?;
        reader.group_ingest_from(alice, publisher.group_packet(id, head, bob.device, Payload::ChannelPrefix(prefix))?)?;
        reader.group_ingest_from(alice, publisher.group_packet(id, head, [0; 32], Payload::Advance(rollover))?)?;
        assert_eq!(record(reader, id)?.head, next);
        publisher.recover()?;
        reader.recover()?;
        let before = publisher.repository.group_secrets(id)?.context("Rollover state before exact readback")?;
        let status = reader.group_packet(id, head, alice.device, Payload::ChannelReactionStatus { event, wire_id, request })?;
        let answer = publisher.group_ingest_from(bob, status)?.context("Prior Head receipt or absence")?;
        assert!(matches!(answer.data.payload, Payload::ReactionReceipt(receipt)
            if receipt.event == event && receipt.wire_id == wire_id && receipt.request == request
                && if received { receipt.delivery == Delivery::Stored && receipt.effect == Some(react::Effect::Applied) }
                   else { receipt.delivery == Delivery::EpochChanged && receipt.effect.is_none() }));
        assert_eq!(publisher.repository.group_secrets(id)?.context("Rollover state after exact readback")?.as_slice(),
            before.as_slice());
        reader.group_ingest_from(alice, answer)?;
        let outcome = reader.repository.reaction_request(request)?.context("Exact old reaction result")?;
        assert_eq!(outcome.state, if received { RequestState::Delivered(event) } else { RequestState::RetiredOriginal(event) });
        println!("REACTION_CHANNEL_PRIOR_HEAD original={} reaction={} wire={} received={received} step={step} exact_readback=true",
            hex(&original), hex(&event), hex(&wire_id));
    }
    Ok(())
}

mod legacy_conversion_tests;
