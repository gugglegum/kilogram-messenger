//! Three actual signed accounts, one A repository/owner and real production
//! TLS/admission/fresh/data loops. This is native component evidence, not the
//! public terminal or physical LAN outcome.
use super::*;
use kilogram_identity::{
    AccountRootState, DeviceCapability, DeviceEncryptionIdentity, DeviceIdentity,
};
use std::path::PathBuf;

struct Identity {
    root: AccountRootState,
    path: PathBuf,
    device: DeviceIdentity,
    encryption: DeviceEncryptionIdentity,
    credential: wire::RootVerifiedCredential,
}
impl Identity {
    fn new(path: PathBuf) -> Result<Self> {
        let root = AccountRootState::create(&path)?;
        Self::with_root(path, root)
    }

    fn with_root(path: PathBuf, root: AccountRootState) -> Result<Self> {
        let device = DeviceIdentity::generate()?;
        let encryption = DeviceEncryptionIdentity::generate()?;
        let certificate = root.issue_device_certificate(
            device.device_id(),
            encryption.public_key(),
            &DeviceCapability::MESSAGING,
        )?;
        let credential =
            wire::RootVerifiedCredential::from_parts(certificate, root.authority_snapshot()?)?;
        Ok(Self {
            root,
            path,
            device,
            encryption,
            credential,
        })
    }
    fn enrollment(&self) -> Result<db::RuntimeEnrollment> {
        Ok(db::RuntimeEnrollment {
            device: *self.device.device_id().as_bytes(),
            certificate: self.credential.certificate().encode()?,
            authority: self.credential.authority().encode()?,
            authority_revision: self.credential.authority().revision(),
        })
    }
}
fn fixture_loopback_route(route: &transport::RouteConfig2) -> Result<transport::FreshRoute2> {
    ensure!(route.policy == kilogram_transport_iroh::RoutePolicy::DirectOnly && route.relay.is_none(),
        "Native fixture requires an explicit direct loopback route");
    transport::FreshRoute2::isolated_loopback(route.bind.context("Fixture loopback socket is absent")?)
}

struct Accounts {
    handles: Vec<Handle2>,
    endpoints: Vec<Endpoint>,
    threads: Vec<std::thread::JoinHandle<()>>,
    tasks: Vec<tokio::task::JoinSet<()>>,
    stops: Vec<tokio::sync::watch::Sender<bool>>,
    resources: Vec<std::sync::Arc<resources::Resources2>>,
    _dir: tempfile::TempDir,
}
impl Drop for Accounts {
    fn drop(&mut self) {
        for handle in &self.handles {
            handle.stop.store(true, Ordering::Release);
        }
        for stop in &self.stops {
            stop.send_replace(true);
        }
        for tasks in &mut self.tasks {
            tasks.abort_all();
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
impl Accounts {
    async fn new() -> Result<Self> {
        Self::with_revisions(false).await
    }

    async fn with_revisions(revisions: bool) -> Result<Self> {
        Self::with_applications(revisions, false).await
    }

    async fn with_applications(revisions: bool, reactions: bool) -> Result<Self> {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp/usable-peer-chat/native-accounts");
        std::fs::create_dir_all(&base)?;
        let dir = tempfile::Builder::new().prefix("three-").tempdir_in(base)?;
        let identities = [
            Identity::new(dir.path().join("root-a"))?,
            Identity::new(dir.path().join("root-b"))?,
            Identity::new(dir.path().join("root-c"))?,
        ];
        let state_a = dir.path().join("state-a");
        Self::with_legacy_fixture(dir, identities, state_a, revisions, reactions).await
    }

    async fn with_legacy_fixture(dir: tempfile::TempDir, identities: [Identity; 3], state_a: PathBuf,
        revisions: bool, reactions: bool) -> Result<Self> {
        let mut contexts = Vec::new();
        for pair in 0..2 {
            contexts.push(std::array::from_fn::<_, 2, _>(|slot| {
                wire::hash(
                    b"native-contact",
                    format!("{}-{pair}-{slot}", dir.path().to_string_lossy()).as_bytes(),
                )
            }));
        }
        let a = &identities[0];
        let mut repositories = vec![db::RuntimeRepository::create_account(
            kilogram_state::StateDirectoryLock::acquire(&state_a)?,
            db::AccountCreationClaim {
                account: *a.root.account_id().as_bytes(),
                claim: [61; 32],
                signing_secret: Zeroizing::new(a.device.secret_bytes()),
                encryption_secret: Zeroizing::new(a.encryption.secret_bytes()),
            },
            a.enrollment()?,
            db::Config::default(),
        )?];
        for peer in 1..3 {
            let identity = &identities[peer];
            let lock = kilogram_state::StateDirectoryLock::acquire(dir.path().join(format!("state-{peer}")))?;
            if revisions {
                repositories.push(db::RuntimeRepository::create_account(lock, db::AccountCreationClaim {
                    account: *identity.root.account_id().as_bytes(),
                    claim: [61 + peer as u8; 32],
                    signing_secret: Zeroizing::new(identity.device.secret_bytes()),
                    encryption_secret: Zeroizing::new(identity.encryption.secret_bytes()),
                }, identity.enrollment()?, db::Config::default())?);
                continue;
            }
            repositories.push(db::RuntimeRepository::create(
                lock,
                db::CreationClaim {
                    account: *identity.root.account_id().as_bytes(),
                    claim: [61 + peer as u8; 32],
                    signing_secret: Zeroizing::new(identity.device.secret_bytes()),
                    encryption_secret: Zeroizing::new(identity.encryption.secret_bytes()),
                    contexts: contexts[peer - 1],
                },
                identity.enrollment()?,
                db::Config::default(),
            )?);
        }
        let wall = now()?;
        for pair in 0..2 {
            let peer = &identities[pair + 1];
            let ids = contexts[pair];
            let invitation = wire::hash(b"native invitation", &ids.concat());
            let mut relation = db::contacts::Relationship {
                id: db::contacts::relationship_id(invitation, ids)?,
                invitation,
                contexts: ids,
                peer: Some(db::contacts::Peer {
                    account: *peer.root.account_id().as_bytes(),
                    device: *peer.device.device_id().as_bytes(),
                    certificate: peer.credential.cert_ref(),
                }),
                active: false,
                irreversible: false,
                retired: false,
                renewing: false,
            };
            register_test_relationship(&mut repositories[0], &relation, pair as u8)?;
            if revisions {
                relation.peer = Some(db::contacts::Peer {
                    account: *a.root.account_id().as_bytes(),
                    device: *a.device.device_id().as_bytes(),
                    certificate: a.credential.cert_ref(),
                });
                register_test_relationship(&mut repositories[pair + 1], &relation, pair as u8)?;
            }
            let mut roles = [a, peer];
            roles.sort_by_key(|i| i.device.device_id());
            for context in ids {
                let credentials = roles.map(|i| i.credential.raw());
                let floors = roles
                    .iter()
                    .map(|i| Ok(i.credential.authority().encode()?))
                    .collect::<Result<Vec<_>>>()?;
                let input = |role: usize| admin::fresh_consent::Inputs {
                    credentials,
                    minimum_authorities: [floors[0].as_slice(), floors[1].as_slice()],
                    context,
                    account: roles[role].root.account_id(),
                    peer: roles[1 - role].root.account_id(),
                    device: roles[role].device.device_id(),
                    peer_device: roles[1 - role].device.device_id(),
                };
                let proposal = admin::fresh_consent::propose(
                    input(0),
                    &roles[0].path,
                    wall.saturating_sub(30),
                    3600,
                    wall,
                )?;
                let final_artifact =
                    admin::fresh_consent::cosign(input(1), &proposal, &roles[1].path, wall)?;
                admin::install(&mut repositories[0], &final_artifact)?;
                admin::install(&mut repositories[pair + 1], &final_artifact)?;
            }
        }
        if revisions {
            for (index, repository) in repositories.iter_mut().enumerate() {
                initialize_test_revisions(repository)?;
                #[cfg(windows)]
                if reactions {
                    scoped_runtime_tests::initialize_reaction_fixture(repository, index as u8)?;
                }
                #[cfg(not(windows))]
                let _ = index;
            }
        }
        let route = kilogram_transport_iroh::ordered2::RouteConfig2 {
            policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
            bind: Some("127.0.0.1:0".parse()?),
            relay: None,
        };
        let mut owners = Vec::new();
        let mut endpoints = Vec::new();
        let mut own_locators = Vec::new();
        for (node, repo) in repositories.into_iter().enumerate() {
            let enabled = if node == 0 {
                vec![0, 1, 2, 3]
            } else {
                vec![0, 1]
            };
            let bound = if revisions { fixture_loopback_route(&route)? } else { route.clone().into() };
            let mut owner = Owner2::new(repo, bound.clone(), enabled.clone())?;
            if revisions {
                let state = if node == 0 { state_a.clone() } else { dir.path().join(format!("state-{node}")) };
                owner.start_files(&state)?;
                owner.account_network_requested = true;
            }
            // Same account lock/verified owner exists before the UDP bind.
            let endpoint = if revisions {
                transport::bind_account_revisions(&bound, false, false, true, true).await?
            } else {
                transport::bind(&route).await?
            };
            if reactions {
                transport::enable_scoped_identity(&endpoint, false, false, true, true, true, true);
            }
            let mut locators = Vec::new();
            for c in enabled {
                locators.push(owner.rotate_locator(c, [90 + node as u8; 32], &endpoint.addr())?);
            }
            owners.push(owner);
            endpoints.push(endpoint);
            own_locators.push(locators);
        }
        for pair in 0..2 {
            for local in 0..2 {
                owners[0].import_locator(
                    (pair * 2 + local) as u8,
                    own_locators[pair + 1][local].clone(),
                )?;
                owners[pair + 1]
                    .import_locator(local as u8, own_locators[0][pair * 2 + local].clone())?;
            }
        }
        let mut handles = Vec::new();
        let mut threads = Vec::new();
        let mut tasks = Vec::new();
        let mut stops = Vec::new();
        let mut resources = Vec::new();
        for (node, owner) in owners.into_iter().enumerate() {
            let enabled = owner.enabled.clone();
            resources.push(owner.resources.clone());
            let (handle, thread) = owner_thread(owner)?;
            let (stop, stopping) = tokio::sync::watch::channel(false);
            let mut group = tokio::task::JoinSet::new();
            start_transport(
                &mut group,
                &handle,
                &endpoints[node],
                None,
                &enabled,
                None,
                stopping,
            );
            handles.push(handle);
            threads.push(thread);
            tasks.push(group);
            stops.push(stop);
        }
        Ok(Self {
            handles,
            endpoints,
            threads,
            tasks,
            stops,
            resources,
            _dir: dir,
        })
    }
    async fn wait(&self, node: usize, c: u8, count: u64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let actual = self.handles[node]
                .call(move |owner| Ok(owner.repository.counts(c)?.sources))
                .await?;
            if actual == count {
                return Ok(());
            }
            ensure!(
                actual < count && Instant::now() < deadline,
                "source convergence node={node} c={c}: {actual}/{count}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn history(&self, node: usize, c: u8) -> Result<Vec<(Id, u8, String)>> {
        self.handles[node]
            .call(move |owner| {
                let page = owner.repository.history(c, None, 16)?;
                Ok(page
                    .items
                    .into_iter()
                    .map(|row| (row.id, row.role, row.text))
                    .collect())
            })
            .await
    }
    async fn close(&mut self) -> Result<()> {
        for handle in &self.handles {
            handle.stop.store(true, Ordering::Release);
        }
        for stop in &self.stops {
            stop.send_replace(true);
        }
        for endpoint in &self.endpoints {
            endpoint.close().await;
        }
        for tasks in &mut self.tasks {
            tokio::time::timeout(Duration::from_secs(10), async {
                while let Some(result) = tasks.join_next().await {
                    result?;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await??;
        }
        for thread in self.threads.drain(..) {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("account owner panic"))?;
        }
        for resource in &self.resources {
            let snapshot = resource.snapshot();
            ensure!(
                snapshot["connections"] == 0
                    && snapshot["handshakes"].as_u64().unwrap_or(0) == 0
                    && snapshot["peer_connections"].as_u64().unwrap_or(0) == 0,
                "owned transport resources did not close: {snapshot}"
            );
        }
        println!("MULTI_CONTACT_NATIVE_CLEAN nodes={} connections=0 handshakes=0 peers=0", self.resources.len());
        Ok(())
    }
}

fn register_test_relationship(repo: &mut db::RuntimeRepository, relation: &db::contacts::Relationship, pair: u8) -> Result<()> {
    repo.account_commit(repo.generation(), [70 + pair; 32], db::AccountOperation::Register {
        relationship: relation.clone(), metadata: vec![pair],
    }, &mut || Ok(()))?;
    repo.account_commit(repo.generation(), [72 + pair; 32], db::AccountOperation::SaveRelationship {
        relationship: relation.id, expected_metadata: *blake3::hash(&[pair]).as_bytes(),
        metadata: vec![pair], transition: db::RelationshipTransition::StartInstall,
    }, &mut || Ok(()))?;
    Ok(())
}

fn initialize_test_revisions(repo: &mut db::RuntimeRepository) -> Result<()> {
    let layout = repo.attachment_layout()?;
    let capability = db::AttachmentUpgrade { source_generation: layout.generation, source_digest: layout.digest, token: [153; 32] };
    repo.account_commit(layout.generation, capability.token, db::AccountOperation::InitializeAttachments(capability), &mut || Ok(()))?;
    use db::{AccountOperation as Op, groups::GroupsUpgrade};
    for (marker, layout, operation) in [
        (154, db::RuntimeRepository::groups_layout as fn(&db::RuntimeRepository) -> db::Result<db::groups::Layout>, Op::InitializeGroups as fn(GroupsUpgrade) -> Op),
        (155, db::RuntimeRepository::group_files_layout, Op::InitializeGroupFiles),
        (156, db::RuntimeRepository::channels_layout, Op::InitializeChannels),
        (157, db::RuntimeRepository::revisions_layout, Op::InitializeRevisions),
    ] {
        let layout = layout(repo)?;
        let upgrade = GroupsUpgrade { source_generation: layout.generation, source_digest: layout.digest, token: [marker; 32] };
        repo.account_commit(layout.generation, upgrade.token, operation(upgrade), &mut || Ok(()))?;
    }
    Ok(())
}

#[tokio::test]
async fn revision_history_pagination_direct_maximum_retained_conflict() -> Result<()> {
    use crate::ordered_dialog::runtime2::revisions::pagination_tests as page;
    use kilogram_protocol::revisions_v1 as rev;
    let mut actors = Accounts::with_revisions(true).await?;
    let result = async {
        actors.wait(0, 0, 2).await?;
        actors.wait(1, 0, 2).await?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !actors.handles[0].call(|owner| Ok(owner.repository.revision_feature(0)?.is_some())).await? {
            ensure!(Instant::now() < deadline, "Revision feature negotiation did not complete");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        for (marker, text) in [(170, "Direct other original"), (171, "Direct original")] {
            actors.handles[0].call(move |owner| owner.queue(0, [marker; 16], text.into())).await?;
        }
        actors.wait(1, 0, 4).await?;
        let (original, other) = actors.handles[0].call(|owner| {
            let rows = owner.repository.history(0, None, 2)?.items;
            let original = rows.iter().find(|row| row.text == "Direct original").context("Original row")?.id;
            let other = rows.iter().find(|row| row.text == "Direct other original").context("Other original")?.id;
            Ok((owner.repository.direct_revision_original(0, original)?.context("Typed original")?, other))
        }).await?;
        let mut predecessor = original.event;
        let mut expected = vec![page::row(original.event, 0, Some("Direct original"), false, "applied")];
        for version in 1..=rev::MAX_EDITS {
            let text = format!("Direct edit {version}");
            let intent = rev::Revision { original, predecessor, version, request:[172 + version; 16],
                edit_stamp:[172 + version; 32], audience:None, operation:rev::Operation::Edit(text.clone()) };
            let request = intent.request;
            actors.handles[0].call(move |owner| owner.queue_direct_revision(0, intent)).await?;
            actors.wait(1, 0, 4 + u64::from(version)).await?;
            predecessor = actors.handles[0].call(move |owner| {
                owner.repository.request_body(0, request)?.and_then(|(outcome, _)| outcome.event).context("Applied edit")
            }).await?;
            expected.push(page::row(predecessor, version, Some(&text), false, "applied"));
        }
        let stale = actors.handles[1].call(move |owner| page::cursor(&owner.direct_version_history(0, original.event, 0, None)?)).await?;
        let tail = actors.handles[0].call(move |owner| {
            Ok(owner.trial_pagination_retractions(0, original, predecessor)?.into_iter()
                .map(|event| (event.id(), event.raw().to_vec())).collect::<Vec<_>>())
        }).await?;
        let last = rev::MAX_EDITS + 1;
        expected.push(page::row(tail[0].0, last, None, true, "withdrawn_by_conflict"));
        let mut evidence = [tail[1].0, tail[2].0];
        evidence.sort_unstable();
        for event in evidence { expected.push(page::row(event, last, None, true, "conflict_evidence")); }
        actors.handles[1].call(move |owner| {
            for (event, raw) in tail {
                assert_eq!(owner.ingest(0, raw, &Default::default(), false, None)?, event);
                assert!(owner.drain(0)?);
            }
            let location = db::revisions::Location::Contact(0);
            let chain = owner.repository.revision_chain(location, original.event)?.context("Direct conflict")?;
            assert_eq!(chain.current(), predecessor);
            assert_eq!(chain.conflict.context("Direct conflict evidence")?.evidence, evidence);
            assert_eq!(owner.direct_version_projection(0, original.event)?["event"], hex(&predecessor));
            assert!(owner.direct_version_history(0, original.event, 2, stale).is_err());
            let first = owner.direct_version_history(0, original.event, 0, None)?;
            assert!(owner.direct_version_history(0, other, 2, page::cursor(&first)?).is_err());
            let wrong_scope = owner.repository.revision_cursor(db::revisions::Location::Contact(1), original.event, Some(&chain), 2)?;
            assert!(owner.direct_version_history(0, original.event, 2, Some(wrong_scope)).is_err());
            let pages = page::pages(original.event, &expected, |offset, cursor| owner.direct_version_history(0, original.event, offset, cursor))?;
            let last_offset = expected.len() - 1;
            let last_cursor = owner.repository.revision_cursor(location, original.event, Some(&chain), last_offset)?;
            let one_row = owner.direct_version_history(0, original.event, last_offset, Some(last_cursor))?;
            assert_eq!(one_row["versions"], serde_json::json!([pages[5]["versions"][1]]));
            assert!(one_row["next"].is_null() && one_row["cursor"].is_null());
            assert!(owner.repository.revision_cursor(location, other, Some(&chain), 2).is_err());
            assert!(owner.direct_version_history(0, original.event, expected.len(), page::cursor(&pages[4])?).is_err());
            owner.recover()?;
            assert_eq!(page::pages(original.event, &expected, |offset, cursor| owner.direct_version_history(0, original.event, offset, cursor))?, pages);
            println!("REVISION_HISTORY_PAGINATION direct rows={} pages={} final_event={} reopen=true stale_wrong_scope_wrong_original_end_refused=true flanks=two_proofs",
                expected.len(), pages.len(), hex(&evidence[1]));
            Ok(())
        }).await
    }.await;
    let closed = actors.close().await;
    result.and(closed)
}

#[cfg(all(feature = "verification-revision-fixture", debug_assertions))]
#[tokio::test]
async fn message_revisions_direct_terminal_releases_queue_without_spending_an_ordinal() -> Result<()> {
    use kilogram_protocol::revisions_v1 as rev;
    let mut actors = Accounts::with_revisions(true).await?;
    let result = async {
        actors.wait(0, 0, 2).await?;
        actors.wait(1, 0, 2).await?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !actors.handles[0].call(|owner| Ok(owner.repository.revision_feature(0)?.is_some())).await? {
            ensure!(Instant::now() < deadline, "Revision feature negotiation did not complete");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        actors.handles[0].call(|owner| owner.queue(0, [180; 16], "Direct original".into())).await?;
        actors.wait(0, 0, 3).await?;
        actors.wait(1, 0, 3).await?;
        let (original, normal_ordinal, role) = actors.handles[0].call(|owner| {
            let c = 0;
            let snapshot = owner.snapshot(c)?;
            let role = snapshot.head.role;
            let epoch = snapshot.head.epoch.context("Active epoch")?;
            let native = owner.repository.native(c)?.context("Initialized Native")?;
            let mut original_page = owner.repository.history(c, None, 1)?;
            let original_row = original_page.items.pop().context("Own original")?;
            let original = owner.repository.direct_revision_original(c, original_row.id)?.context("Typed original")?;
            let intent = rev::Revision { original, predecessor: original.event, version: 1, request: [181; 16],
                edit_stamp: [183; 32], audience: None, operation: rev::Operation::Edit("Queued exact revision".into()) };
            let frontier = owner.repository.frontiers(c)?;
            let clean = owner.repository.credits()?.reserved[0];
            owner.repository.verification_revision_quota(true)?;
            let at_quota = owner.repository.generation();
            let refusal = owner.queue_direct_revision(c, intent.clone()).expect_err("Direct admission exceeded shared revision quota");
            assert!(matches!(refusal.downcast_ref::<db::Error>(), Some(db::Error::Quota)), "{refusal:#}");
            assert_eq!(owner.repository.generation(), at_quota);
            assert_eq!(owner.repository.counts(c)?.queued, 0);
            assert_eq!(owner.repository.credits()?.reserved[0], clean);
            assert!(owner.repository.verification_revision_reservation(c, original.event)?.is_none());
            assert_eq!(owner.direct_revision_status(c, &intent)?["state"], "absent");
            assert!(owner.repository.native(c)?.context("Quota Native")? == native);
            owner.recover()?;
            assert_eq!(owner.direct_revision_status(c, &intent)?["state"], "absent");
            owner.repository.verification_revision_quota(false)?;
            let queued = owner.queue_direct_revision(c, intent.clone())?;
            assert_eq!(queued["state"], "queued");
            assert!(queued["event"].is_null());
            let tickets = owner.repository.queue(c, 0, 1)?;
            assert_eq!(tickets[0].request, intent.request);
            assert_eq!(queued["queue_sequence"], tickets[0].sequence);
            assert_eq!(owner.repository.verification_revision_reservation(c, original.event)?.as_deref(), Some(intent.request.as_slice()));
            assert_eq!(owner.repository.credits()?.reserved[0], clean + db::FRAME_CREDIT);

            let before = owner.repository.generation();
            let watermark = owner.clock_high_water.swap(now()? + 300, Ordering::AcqRel);
            let transient = owner.materialize(c);
            owner.clock_high_water.store(watermark, Ordering::Release);
            assert!(transient.is_err());
            assert_eq!(owner.repository.generation(), before);
            assert_eq!(owner.direct_revision_status(c, &intent)?, queued);

            // One controlled change to the selected scope, inside the same
            // owner turn. No parallel writer can touch the fixture or Native.
            let stale_epoch = wire::hash(b"revision fixture epoch", &epoch);
            owner.repository.verification_revision_epoch(c, epoch, stale_epoch)?;
            let retired = owner.materialize(c);
            owner.repository.verification_revision_epoch(c, stale_epoch, epoch)?;
            ensure!(retired?, "RetireRevision did not run");
            let terminal = owner.direct_revision_status(c, &intent)?;
            assert_eq!(terminal["state"], "terminal");
            assert_eq!(terminal["queue_sequence"], queued["queue_sequence"]);
            assert!(terminal["event"].is_null());
            assert_eq!(owner.repository.counts(c)?.queued, 0);
            assert!(owner.repository.verification_revision_reservation(c, original.event)?.is_none());
            assert_eq!(owner.repository.credits()?.reserved[0], clean);
            assert_eq!(owner.repository.frontiers(c)?.next, frontier.next);
            assert_eq!(owner.repository.frontiers(c)?.tails, frontier.tails);
            assert!(owner.repository.native(c)?.context("Retirement Native")? == native);

            owner.recover()?;
            assert_eq!(owner.direct_revision_status(c, &intent)?, terminal);
            assert_eq!(owner.queue_direct_revision(c, intent.clone())?, terminal);
            let mut other = intent;
            other.operation = rev::Operation::Edit("Other typed intent".into());
            assert!(owner.direct_revision_status(c, &other).is_err());
            assert_eq!(owner.repository.history(c, None, 1)?.items[0].id, original.event);
            let continuation = owner.repository.history(c, Some(&original_page.cursor), 1)?;
            assert!(continuation.items.is_empty());
            assert_eq!(continuation.frontiers, original_page.frontiers);
            assert!(owner.direct_version_projection(c, original.event)?.is_null());

            owner.queue(c, [182; 16], "Ordinary send after retirement".into())?;
            Ok((original.event, frontier.next[usize::from(role)], role))
        }).await?;
        actors.wait(0, 0, 4).await?;
        actors.wait(1, 0, 4).await?;
        actors.handles[1].call(move |owner| {
            let page = owner.repository.history(0, None, 6)?;
            assert_eq!(page.items.len(), 2);
            assert!(page.items.iter().any(|row| row.id == original && row.text == "Direct original"));
            assert_eq!(owner.repository.source(0, role, normal_ordinal)?.context("Next ordinal")?.id,
                page.items.iter().find(|row| row.text == "Ordinary send after retirement").context("Later delivery")?.id);
            Ok(())
        }).await?;
        println!("MESSAGE_REVISIONS_DIRECT_RETIRE transient_queued=true terminal_exact_reopen=true frame_credit_restored=true reservation_removed=true no_ordinal_spent=true cursor_valid=true quota_rollback=true later_text_delivered=true");
        Ok::<(), anyhow::Error>(())
    }.await;
    let closed = actors.close().await;
    result.and(closed)
}

#[tokio::test]
async fn multi_contact_signed_three_account_transport_keeps_history_requests_and_native_scopes_separate()
-> Result<()> {
    let mut actors = Accounts::new().await?;
    let result=async {
        for c in 0..4 {actors.wait(0,c,2).await?;}
        for node in 1..3 {for c in 0..2 {actors.wait(node,c,2).await?;}}
        let before=actors.handles[0].call(|owner|Ok((owner.account()?,owner.device.device_id(),owner.repository.generation()))).await?;
        for (c,id,text) in [(0,111,"A to B"),(2,112,"A to C")] {
            actors.handles[0].call(move|owner|owner.queue(c,[id;16],text.into())).await?;
        }
        actors.handles[1].call(|owner|owner.queue(1,[113;16],"B secondary to A".into())).await?;
        actors.handles[2].call(|owner|owner.queue(1,[114;16],"C secondary to A".into())).await?;
        for c in 0..4 {actors.wait(0,c,3).await?;}
        for node in 1..3 {for c in 0..2 {actors.wait(node,c,3).await?;}}
        for pair in 0..2 {for slot in 0..2 {
            let a=actors.history(0,(pair*2+slot) as u8).await?;
            let peer=actors.history(pair+1,slot as u8).await?;
            let expected = match (pair,slot) {(0,0)=>"A to B",(0,1)=>"B secondary to A",(1,0)=>"A to C",_=>"C secondary to A"};
            ensure!(a==peer && a.len()==1 && a[0].2==expected,"exact per-contact histories pair={pair} slot={slot}: A={a:?} peer={peer:?}");
        }}
        let refused=actors.handles[0].call(|owner| {
            let before=(owner.repository.generation(),owner.stats.packet_attempts);
            ensure!(owner.queue(2,[111;16],"A to B".into()).is_err(),"cross-contact request replay accepted");
            ensure!(before==(owner.repository.generation(),owner.stats.packet_attempts),"refused replay mutated/encrypted");
            Ok(())
        }).await;
        refused?;
        actors.handles[0].call(|owner|{
            let before=owner.repository.generation();
            let cursor=owner.repository.history(0,None,1)?.cursor;
            ensure!(owner.repository.history(2,Some(&cursor),8).is_err(),"B cursor accepted in C");
            let own_sequences=(0..4).map(|c|->Result<Vec<u64>>{
                let role=owner.snapshot(c)?.head.role;
                Ok(owner.repository.history(c,None,8)?.items.into_iter().filter(|r|r.role==role).map(|r|r.sequence).collect())
            }).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect::<Vec<_>>();
            ensure!(own_sequences.len()==2 && own_sequences[0]!=own_sequences[1],"Own author sequence reused across contacts");
            ensure!(owner.repository.generation()==before,"Refused cursor mutated owner");
            Ok(())
        }).await?;
        // Hold one real production scheduling turn for C, as if its IO was
        // stalled. Its secondary context cannot consume the other turn, while
        // B still crosses the actual encrypted/TLS path and reaches A.
        let stalled_c=actors.handles[0].call(|owner|owner.window.reserve(2,64)).await?;
        actors.handles[0].call(|owner|{
            for _ in 0..64 {ensure!(owner.window.reserve(3,1).is_err(),"C consumed B's remaining account turn");}
            Ok(())
        }).await?;
        actors.handles[1].call(|owner|owner.queue(0,[115;16],"B progresses during stalled C".into())).await?;
        actors.wait(0,0,4).await?;actors.wait(1,0,4).await?;
        ensure!(actors.history(0,0).await?==actors.history(1,0).await?,"B progress lost during stalled C");
        drop(stalled_c);
        let after=actors.handles[0].call(|owner|Ok((owner.account()?,owner.device.device_id(),owner.resources.snapshot(),owner.window.account_snapshot()))).await?;
        ensure!(before.0==after.0 && before.1==after.1,"A identity changed between contacts");
        ensure!(after.2["connection_limit"]==8 && after.2["peak_connections"].as_u64().unwrap_or(u64::MAX)<=8
            && after.2["peak_handshakes"].as_u64().unwrap_or(u64::MAX)<=2,"account transport bounds");
        println!("MULTI_CONTACT_NATIVE accounts=3 A_repository=1 contexts=4 histories=exact request_cross_scope=refused_before_native B_progress_with_stalled_C=true C_extra_turns_refused=64");
        Ok::<_,anyhow::Error>(())
    }.await;
    let closed = actors.close().await;
    if let Err(error) = &closed {
        eprintln!("MULTI_CONTACT_NATIVE_CLEANUP_FAILED {error:#}");
    }
    result.and(closed)
}

#[cfg(windows)]
#[path = "scoped_runtime_tests.rs"]
mod scoped_runtime_tests;

fn empty_account_doc(
    home: &std::path::Path,
    bind: std::net::SocketAddr,
) -> Result<kilogram_runtime_ipc::account3::Profile3Document> {
    use kilogram_bootstrap_contract::{
        ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapPublic, ORDERED2_RECOVERY_SCOPE,
    };
    let workspace = home.join("account-fixture");
    std::fs::create_dir(&workspace)?;
    let identity = Identity::new(workspace.join("account-root"))?;
    let public = workspace.join("public");
    std::fs::create_dir(&public)?;
    let info = AccountBootstrapPublic {
        account_id: identity.root.account_id(),
        device_id: identity.device.device_id(),
        claim: hex(&[87; 32]),
        workspace_dir: workspace.clone(),
        account_root_dir: workspace.join("account-root"),
        state_dir: workspace.join("device"),
        credential_file: public.join("credential.bin"),
        certificate_file: public.join("device-certificate.cert"),
        authority_file: public.join("authority.snapshot"),
        device_list_file: public.join("device-list.snapshot"),
        receipt_file: workspace.join("bootstrap-ready.json"),
        root_key_protection: identity.root.key_protection().as_str().into(),
    };
    let repo = db::RuntimeRepository::create_account(
        kilogram_state::StateDirectoryLock::acquire(&info.state_dir)?,
        db::AccountCreationClaim {
            account: *info.account_id.as_bytes(),
            claim: [87; 32],
            signing_secret: Zeroizing::new(identity.device.secret_bytes()),
            encryption_secret: Zeroizing::new(identity.encryption.secret_bytes()),
        },
        identity.enrollment()?,
        db::Config::default(),
    )?;
    drop(repo);
    std::fs::write(&info.credential_file, identity.credential.raw())?;
    std::fs::write(
        &info.certificate_file,
        identity.credential.certificate().encode()?,
    )?;
    std::fs::write(
        &info.authority_file,
        identity.credential.authority().encode()?,
    )?;
    std::fs::write(
        &info.device_list_file,
        identity
            .root
            .publish_device_list(std::slice::from_ref(identity.credential.certificate()))?
            .encode()?,
    )?;
    for (name, status) in [
        ("bootstrap-ready.json", "ready-account8"),
        (
            "bootstrap-candidate.json",
            "candidate-validated-before-commit",
        ),
    ] {
        std::fs::write(
            workspace.join(name),
            serde_json::to_vec(
                &serde_json::json!({"version":1,"profile_mode":ACCOUNT_BOOTSTRAP_MODE,"public":info,"status":status,"recovery_scope":ORDERED2_RECOVERY_SCOPE}),
            )?,
        )?;
    }
    Ok(kilogram_runtime_ipc::account3::Profile3Document {
        version: 3,
        profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
        home: home.to_owned(),
        public: info,
        ipc_file: home.join("account-connection/ipc.json"),
        locator_directory: home.join("account-connection/locators"),
        route: kilogram_runtime_ipc::ordered2::ProfileRoute2 {
            policy: kilogram_runtime_ipc::ordered2::ProfileRoutePolicy2::DirectOnly,
            bind: Some(bind),
            relay: None,
            lan_peer_ipv4: None,
        },
    })
}

#[test]
fn multi_contact_legacy_protected_request_cannot_be_reused_in_new_contact() -> Result<()> {
    let Some(path) = std::env::var_os("KILOGRAM_MULTI_CONTACT_LEGACY_FIXTURE") else {
        println!("LEGACY_REQUEST_NOT_EXERCISED requires explicit disposable public fixture");
        return Ok(());
    };
    let root =
        std::fs::canonicalize(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
    let expected =
        root.join(".tmp/usable-peer-chat/multi-contact-legacy-prepare-01/case/A/profile");
    let path = std::fs::canonicalize(path)?;
    ensure!(
        path == std::fs::canonicalize(expected)?,
        "Only the prepared disposable fixture is allowed"
    );
    let profile = kilogram_first_dialog::account::Profile::acquire(&path)?;
    ensure!(
        profile.header.migration.is_none(),
        "Conversion not conclusively finished"
    );
    let doc: kilogram_runtime_ipc::account3::Profile3Document = serde_json::from_slice(
        &std::fs::read(path.join("account-connection/profile.json"))?,
    )?;
    ensure!(
        profile.ready()? == doc.public,
        "Original account identity binding"
    );
    let case = path
        .parent()
        .and_then(|p| p.parent())
        .context("Fixture case")?;
    let proof: serde_json::Value = serde_json::from_slice(&std::fs::read(
        case.parent()
            .context("Fixture proof")?
            .join("intent-public-proof.json"),
    )?)?;
    let request = kilogram_first_dialog::artifact::unhex(
        proof["request_id"].as_str().context("Original request")?,
        16,
    )?;
    let request: [u8; 16] = request
        .try_into()
        .map_err(|_| anyhow::anyhow!("Original request length"))?;
    let old_context = parse_id(proof["context"].as_str().context("Original context")?)?;
    let repo = db::RuntimeRepository::open(
        kilogram_state::StateDirectoryLock::acquire(&doc.public.state_dir)?,
        db::ExpectedOwner {
            account: *doc.public.account_id.as_bytes(),
            claim: parse_id(&doc.public.claim)?,
        },
        db::Config::default(),
    )?;
    let ids = repo.context_ids()?;
    ensure!(
        ids.len() == 4 && ids[1] == old_context,
        "Legacy secondary/new contact scopes"
    );
    let mut owner = Owner2::new(
        repo,
        crate::ordered_dialog::runtime2::account::route(&doc)?,
        vec![0, 1, 2, 3],
    )?;
    let (original, text) = owner
        .repository
        .request(1, request)?
        .context("Original accepted request lost")?;
    let before = (
        owner.repository.generation(),
        owner.stats.packet_attempts,
        owner.repository.snapshot(2)?.head.native_hash,
    );
    let error = match owner.queue(2, request, text.clone()) {
        Err(error) => error,
        Ok(_) => anyhow::bail!("Legacy request admitted into C"),
    };
    ensure!(
        matches!(error.downcast_ref::<db::Error>(), Some(db::Error::Conflict)),
        "Wrong refusal: {error:#}"
    );
    ensure!(
        before
            == (
                owner.repository.generation(),
                owner.stats.packet_attempts,
                owner.repository.snapshot(2)?.head.native_hash
            ),
        "Refusal changed DB/native state"
    );
    let (again, again_text) = owner
        .repository
        .request(1, request)?
        .context("Original request disappeared")?;
    ensure!(
        again.event == original.event
            && again.queue_sequence == original.queue_sequence
            && again_text == text,
        "Legacy request changed"
    );
    println!(
        "LEGACY_REQUEST_CURRENT_PASS old_secondary_request={} new_contact_refused_before_commit_and_native=true original_event={} queue_sequence={}",
        hex(&request),
        original.event.map(|id| hex(&id)).unwrap_or_default(),
        original.queue_sequence
    );
    Ok(())
}
#[tokio::test]
async fn fresh_account_catalogue_is_available_before_recovery_migration() -> Result<()> {
    use kilogram_runtime_ipc::{RuntimeIpcDescriptor, account3::Client3};

    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-accounts");
    std::fs::create_dir_all(&base)?;
    let dir = tempfile::Builder::new().prefix("pre-recovery-catalogue-").tempdir_in(&base)?;
    let home = std::fs::canonicalize(dir.path())?;
    let doc = empty_account_doc(&home, "127.0.0.1:0".parse()?)?;
    std::fs::create_dir_all(home.join("account-connection"))?;
    let mut runtime = tokio::spawn(crate::ordered_dialog::runtime2::account::run(doc.clone()));
    let mut retained = None;
    let check = async {
        let descriptor = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(descriptor) = RuntimeIpcDescriptor::load(&doc.ipc_file) { break descriptor; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.context("Fresh account did not publish its local IPC")?;
        let client = Client3::new(descriptor, doc.public.account_id, doc.public.device_id)?;
        retained = Some(client.clone());
        for _ in 0..2 {
            let view = client.command(serde_json::json!({"op":"catalogue"})).await
                .context("Fresh account catalogue before storage migrations")?;
            ensure!(!view["instance"].as_str().context("Owner instance")?.is_empty());
            ensure!(view["pairs"] == serde_json::json!([]) && view["scoped_pairs"] == serde_json::json!([]));
            ensure!(view["network_ready"] == false && view["network_requested"] == false);
            let recovery = &view["recovery_discovery"];
            ensure!(recovery["unavailable"] == true && recovery["enabled"] == false);
            for name in ["contacts", "preparations", "rooms", "room_replacements"] {
                ensure!(recovery[name] == serde_json::json!([]), "Pre-migration collection {name}");
            }
        }
        Ok::<(), anyhow::Error>(())
    }.await;
    let shutdown = if let Some(client) = retained { client.shutdown().await.map(|_| ()) } else { Ok(()) };
    let completed = match tokio::time::timeout(Duration::from_secs(10), &mut runtime).await {
        Ok(joined) => joined.context("Fresh account runtime join")?,
        Err(_) => {
            runtime.abort();
            let _ = runtime.await;
            anyhow::bail!("Fresh catalogue cleanup timeout: primary={check:?}");
        }
    };
    check?;
    shutdown?;
    completed?;
    let lock = kilogram_state::StateDirectoryLock::acquire(&doc.public.state_dir)?;
    drop(lock);
    println!("RECOVERY_FRESH_CATALOGUE normal_owner=true empty_catalogue=true discovery_unavailable=true no_network_requested=true normal_close=true");
    Ok(())
}

#[tokio::test]
async fn multi_contact_account_ipc_precedes_failed_data_bind_and_recovers_same_empty_owner()
-> Result<()> {
    use kilogram_runtime_ipc::{RuntimeIpcDescriptor, account3::Client3};
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-accounts");
    std::fs::create_dir_all(&base)?;
    for recover in [true, false] {
        let dir = tempfile::Builder::new()
            .prefix("ipc-bind-")
            .tempdir_in(&base)?;
        let home = std::fs::canonicalize(dir.path())?;
        let socket = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        socket.set_reuse_address(false)?;
        socket.bind(&"127.0.0.1:0".parse::<std::net::SocketAddr>()?.into())?;
        let address = socket.local_addr()?.as_socket().context("Own UDP socket")?;
        let doc = empty_account_doc(&home, address)?;
        std::fs::create_dir_all(home.join("account-connection"))?;
        let mut runtime = tokio::spawn(crate::ordered_dialog::runtime2::account::run(doc.clone()));
        let mut retained = None;
        let result=async{
            let deadline=Instant::now()+Duration::from_secs(10);
            let descriptor=loop{if let Ok(d)=RuntimeIpcDescriptor::load(&doc.ipc_file){break d;}ensure!(Instant::now()<deadline,"Account IPC unavailable during bind failure");tokio::time::sleep(Duration::from_millis(20)).await;};
            let client=Client3::new(descriptor,doc.public.account_id,doc.public.device_id)?;
            retained=Some(client.clone());
            let before=client.command(serde_json::json!({"op":"catalogue"})).await?;
            ensure!(before["pairs"]==serde_json::json!([])&&before["network_ready"]==false,"Real empty owner before data bind");
            ensure!(kilogram_state::StateDirectoryLock::acquire(&doc.public.state_dir).is_err(),"Second state writer acquired lock");
            ensure!(client.command(serde_json::json!({"op":"context-status","target":{"relationship":hex(&[1;32]),"context":hex(&[2;32])}})).await.is_err(),"Unknown context accepted");
            client.command(serde_json::json!({"op":"network-start"})).await?;
            loop {
                let waiting=client.command(serde_json::json!({"op":"catalogue"})).await?;
                ensure!(waiting["network_ready"]==false,"Occupied own bind became ready");
                if waiting["network_waiting"]==true{break}
                ensure!(Instant::now()<deadline,"Typed data-bind failure not observed");tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if recover{
                drop(socket);
                let after=loop{let status=client.command(serde_json::json!({"op":"catalogue"})).await?;
                    if status["network_ready"]==true{break status;}ensure!(Instant::now()<deadline,"Data bind did not recover");tokio::time::sleep(Duration::from_millis(30)).await;};
                for field in ["account","incarnation","claim","device","instance","pid"]{ensure!(before[field]==after[field],"Owner replaced on recovery: {field}");}
            }
            Ok::<_,anyhow::Error>(())
        }.await;
        // The retained fixture runtime is always joined; failed verdict stays primary.
        if let Some(client) = retained {
            let shutdown = client.shutdown().await;
            if let Err(error) = &shutdown {
                eprintln!("ACCOUNT_FIXTURE_SHUTDOWN_ERROR {error:#}");
            }
        }
        let joined = match tokio::time::timeout(Duration::from_secs(10), &mut runtime).await {
            Ok(joined) => joined.context("Account fixture join")?,
            Err(error) => {
                runtime.abort();
                let _ = runtime.await;
                return Err(anyhow::anyhow!(
                    "Account fixture cleanup timeout: primary={result:?} cleanup={error}"
                ));
            }
        };
        result?;
        joined?;
        let lock = kilogram_state::StateDirectoryLock::acquire(&doc.public.state_dir)?;
        drop(lock);
    }
    println!(
        "MULTI_CONTACT_ACCOUNT_IPC bind_failure=typed local_ready=true fake_contexts=0 same_owner_recovery=true cancellation_during_retry=clean"
    );
    Ok(())
}
