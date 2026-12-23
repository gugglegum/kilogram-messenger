use super::*;
use crate::ordered_dialog::runtime2::owner_scoped::LocalScopedDevice;
use kilogram_identity::DeviceCertificate;
use kilogram_state::StateDirectoryLock;

#[path = "scoped_runtime_advance_tests.rs"]
mod advance;
#[path = "scoped_runtime_room_preparation_tests.rs"]
mod room_preparation;
#[path = "scoped_runtime_recovery_gui_topology_tests.rs"]
mod recovery_gui_topology;
#[cfg(all(feature = "verification-scoped-fixture", debug_assertions))]
#[path = "scoped_runtime_counter_tests.rs"]
mod counters;
#[cfg(feature = "verification-scoped-fixture")]
#[path = "scoped_runtime_disclosure_tests.rs"]
mod disclosure;
#[cfg(feature = "verification-scoped-fixture")]
#[path = "scoped_runtime_reinvitation_tests.rs"]
mod reinvitation;
#[path = "scoped_runtime_reading_tests.rs"]
mod reading;
#[path = "scoped_runtime_progress_tests.rs"]
mod progress;
#[path = "scoped_runtime_notification_tests.rs"]
mod notifications;
#[path = "scoped_runtime_reply_tests.rs"]
mod replies;
#[path = "scoped_runtime_reaction_tests.rs"]
mod reactions;

pub(super) fn initialize_reaction_fixture(repository: &mut db::RuntimeRepository, index: u8) -> Result<()> {
    // The Legacy wire contexts remain installed. Only the account layout
    // advances through the prerequisite used by the desktop migration.
    initialize_scoped_layout(repository, 226 + index)?;
    reading::initialize(repository, 230 + index)?;
    replies::initialize(repository, 245 + index)?;
    reactions::initialize(repository, 251 + index)
}

struct TestRoot {
    root: AccountRootState,
    certificate: DeviceCertificate,
    owner: Owner2,
}

fn account(path: &std::path::Path, tag: u8, route: &transport::RouteConfig2) -> Result<TestRoot> {
    let root = AccountRootState::create(path.join("root"))?;
    account_with_root(path.join("data"), tag, route, root)
}

fn account_with_root(
    store: std::path::PathBuf,
    tag: u8,
    route: &transport::RouteConfig2,
    root: AccountRootState,
) -> Result<TestRoot> {
    let device = DeviceIdentity::generate()?;
    let encryption = DeviceEncryptionIdentity::generate()?;
    let certificate = root.issue_device_certificate(
        device.device_id(),
        encryption.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    let authority = root.authority_snapshot()?;
    std::fs::create_dir(&store)?;
    let mut repository = db::RuntimeRepository::create_account(
        StateDirectoryLock::acquire(&store)?,
        db::AccountCreationClaim {
            account: *root.account_id().as_bytes(),
            claim: [tag; 32],
            signing_secret: Zeroizing::new(device.secret_bytes()),
            encryption_secret: Zeroizing::new(encryption.secret_bytes()),
        },
        db::RuntimeEnrollment {
            device: *device.device_id().as_bytes(),
            certificate: certificate.encode()?,
            authority: authority.encode()?,
            authority_revision: authority.revision(),
        },
        db::Config::default(),
    )?;
    initialize_test_revisions(&mut repository)?;
    initialize_scoped_layout(&mut repository, tag + 1)?;
    Ok(TestRoot {
        root,
        certificate,
        owner: Owner2::new(repository, route.clone().into(), Vec::new())?,
    })
}

fn initialize_scoped_layout(repository: &mut db::RuntimeRepository, marker: u8) -> Result<()> {
    let layout = repository.scoped_identity_layout()?;
    let token = [marker; 32];
    repository.account_commit(
        layout.generation,
        token,
        db::AccountOperation::InitializeScopedIdentity(db::groups::GroupsUpgrade {
            source_generation: layout.generation,
            source_digest: layout.digest,
            token,
        }),
        &mut || Ok(()),
    )?;
    Ok(())
}

fn install_pair(
    left: &mut TestRoot,
    right: &mut TestRoot,
    left_slot: u8,
    right_slot: u8,
    tag: u8,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let scope = wire::ScopedIdentityScope {
        purpose: wire::ScopedPurpose::Direct,
        id: [tag; 32],
        incarnation: [tag + 1; 32],
    };
    let left_party = LocalScopedDevice::issue(&left.root, &left.certificate, scope)?;
    let right_party = LocalScopedDevice::issue(&right.root, &right.certificate, scope)?;
    let wall = now()?;
    let offer = left_party.offer(
        wire::ScopedOfferTerms {
            request: [tag + 2; 16],
            scope,
            wire: [[tag + 3; 32], [tag + 4; 32]],
            kind: wire::ScopedOfferKind::Fresh,
            displayed_name: Some("Scoped peer".into()),
            expires: wall + 3600,
        },
        wall,
    )?;
    let received = wire::ScopedPairOffer::decode(&offer.encode()?)?;
    ensure!(
        received.digest()? == offer.digest()?
            && received.verify(wall)?.floor() == left_party.grant().floor()
            && received.verify(wall + 3600).is_err(),
        "Scoped offer binding or expiry changed"
    );
    let remote_grant = right_party.grant().encode()?;
    let remote_revocation = right_party.revoked_grant(&right.root, &right.certificate)?;
    let mut reply_terms = received.terms().clone();
    reply_terms.displayed_name = Some("Second scoped peer".into());
    let answer = right_party.offer(reply_terms, wall)?;
    let (intent, pair) = wire::ScopedPairIntent::capture([&received, &answer], wall)?;
    let mut changed_terms = answer.terms().clone();
    changed_terms.wire.swap(0, 1);
    let changed = right_party.offer(changed_terms, wall)?;
    ensure!(wire::ScopedPairIntent::capture([&received, &changed], wall).is_err(),
        "Changed lane order became an admissible answer");
    let mut sides = [(left, left_party, left_slot), (right, right_party, right_slot)];
    if sides[0].1.grant().floor().authority.as_bytes()
        > sides[1].1.grant().floor().authority.as_bytes()
    {
        sides.swap(0, 1);
    }
    let approvals = [
        sides[0].1.consent(intent.clone(), 0, &pair, wall)?,
        sides[1].1.consent(intent.clone(), 1, &pair, wall)?,
    ];
    let a = pair.credential(0)?;
    let b = pair.credential(1)?;
    let credentials = [a.raw().to_vec(), b.raw().to_vec()];
    let grants = [sides[0].1.grant().encode()?, sides[1].1.grant().encode()?];
    let mut specs = Vec::new();
    for (wire, c) in intent.wire.iter().enumerate() {
        let body = pair.consent_bytes(wire as u8, wall.saturating_sub(30), wall + 3600)?;
        let signature = |(account, side, _): &(&mut TestRoot, LocalScopedDevice, u8)| {
            side.sign_consent(&account.root, &account.certificate, &body)
        };
        let consent = pair.assemble_consent(
            wire as u8,
            wall.saturating_sub(30),
            wall + 3600,
            [signature(&sides[0])?, signature(&sides[1])?],
        )?;
        let (root, side, _) = &sides[0];
        let membership = side.membership(&root.root, &root.certificate, sides[1].1.grant(), *c)?;
        specs.push(db::RuntimeContextSpec {
            role: 0,
            accounts: [
                *a.certificate().account_id().as_bytes(),
                *b.certificate().account_id().as_bytes(),
            ],
            certs: [a.cert_ref(), b.cert_ref()],
            credentials: credentials.clone(),
            membership,
            consent: consent.raw().to_vec(),
            own_locator: None,
            peer_locator: None,
            own_locator_revision: 0,
            peer_locator_revision: 0,
        });
    }
    for (role, (account, side, slot)) in sides.into_iter().enumerate() {
        let card = [tag + 5; 32];
        let owner = &mut account.owner;
        let profile = owner.repository.account_profile()?;
        let prepare = db::ScopedPairPrepare {
            slot,
            card,
            local_role: role as u8,
            intent: intent.clone(),
            approvals: approvals.clone(),
            grants: grants.clone(),
            cutover: None,
        };
        let sealed = side.protect_owner_keys(profile.account, profile.claim, &prepare)?;
        owner
            .prepare_scoped_pair(
                prepare,
                &sealed,
                owner.repository.generation(),
                [tag + 6; 32],
            )
            .with_context(|| format!("Prepare scoped role {role}"))?;
        let mut lane_specs = [specs[0].clone(), specs[1].clone()];
        for value in &mut lane_specs {
            value.role = role as u8;
        }
        owner
            .install_scoped_pair(
                db::ScopedPairInstall {
                    slot,
                    card,
                    request: intent.request,
                    specs: lane_specs,
                },
                owner.repository.generation(),
                [tag + 7; 32],
            )
            .with_context(|| format!("Install scoped role {role}"))?;
        let probe = [tag + 8; 16];
        for lane in [slot * 2, slot * 2 + 1] {
            let scoped = db::scoped_context_at(lane).context("Scoped ordinal")?;
            assert_eq!(owner.repository.snapshot(scoped)?.head.phase, 0);
            assert!(owner.repository.request(scoped, probe)?.is_none());
            assert!(owner.repository.request_delivery(scoped, probe)?.is_none());
        }
    }
    Ok((remote_grant, remote_revocation))
}

#[test]
fn scoped_direct_three_accounts_exchange_equal_sequences_over_distinct_author_domains() -> Result<()>
{
    std::thread::Builder::new()
        .name("kilogram-scoped-direct-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(exchange_scoped_messages())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped Direct fixture panicked"))?
}

struct OnlineScoped {
    actors: Accounts,
    slots: Vec<Vec<u8>>,
    active: Vec<u8>,
    revoked: Vec<u8>,
    unrelated_revocation: Vec<u8>,
}

#[cfg(feature = "verification-scoped-fixture")]
#[path = "scoped_runtime_forwarding_tests.rs"]
mod forwarding;

#[cfg(feature = "verification-scoped-fixture")]
#[path = "scoped_runtime_image_tests.rs"]
mod image_preview;

#[test]
fn scoped_direct_file_confirmed_replacement() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-scoped-file-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts(false).await?;
                    let target = slots[2][0];
                    let result = async {
                        actors.wait(2, target, 2).await?;
                        scoped_direct_file(&actors, slots[0][2], target).await
                    }.await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped file fixture panicked"))?
}

#[test]
fn scoped_rooms_use_scoped_members_and_confirmed_carriers() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-scoped-room-fixture".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts(true).await?;
            let result = exercise_scoped_rooms(&actors, &slots).await;
            let cleanup = actors.close().await;
            cleanup.and(result)
        }))?
        .join()
        .map_err(|_| anyhow::anyhow!("Scoped room fixture panicked"))?
}

#[test]
fn scoped_rooms_first_channel_welcome_uses_live_transport() -> Result<()> {
    std::thread::Builder::new()
        .name("kilogram-first-scoped-room".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let OnlineScoped { mut actors, slots, .. } = online_scoped_accounts(false).await?;
            let result = async {
                actors.wait(0, slots[0][0], 2).await?;
                let root = actors._dir.path().join("a/root");
                let room = actors.handles[0].call(move |owner| {
                    owner.create_scoped_room(&root, [186; 16], "Scoped first Welcome".into(), kilogram_protocol::channels_v1::Kind::Channel)
                }).await?;
                let reader = add_scoped_member(&actors, room, slots[0][0], 1, 1).await?;
                let event = actors.handles[0].call(move |owner| {
                    let view = owner.group_view()?;
                    let card = view["groups"].as_array().context("Scoped channel cards")?.iter()
                        .find(|card| card["id"] == hex(&room)).context("Scoped channel audience")?;
                    assert_eq!(serde_json::from_value::<kilogram_protocol::groups_v1::Head>(card["head"].clone())?, reader.head);
                    owner.publish_channel_text(room, serde_json::from_value(card["channel_audience"].clone())?,
                        [187; 16], [188; 32], "Same sealed channel original".into())
                }).await?;
                wait_room_message(&actors.handles[1], room, event).await
            }.await;
            let cleanup = actors.close().await;
            cleanup.and(result)
        }))?
        .join()
        .map_err(|_| anyhow::anyhow!("First scoped room fixture panicked"))?
}

async fn room_record(
    actor: &Handle2, room: Id, phase: db::groups::Phase, size: usize,
) -> Result<db::groups::Record> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(record) = actor.call(move |owner| Ok(owner.repository.group_record(room)?)).await?
            && record.phase == phase && record.roster.len() == size
        {
            return Ok(record);
        }
        ensure!(Instant::now() < deadline, "Scoped room {:?} with {size} leaves did not converge", phase);
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
}

async fn room_view_id(actor: &Handle2, room: Id, field: &'static str) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let value = actor.call(move |owner| {
            let view: crate::peer_app::GroupsView = serde_json::from_value(owner.group_view()?)?;
            let card = view.groups.into_iter().find(|card| card.id == hex(&room));
            let selected = card.and_then(|card| match field {
                "invitation" => card.invitation.map(|invitation| invitation.id),
                "scoped_binding" => card.scoped_binding.map(|binding| binding.request),
                "scoped_candidate" => card.scoped_candidate,
                _ => None,
            });
            Ok(selected)
        }).await?;
        if let Some(value) = value {
            return Ok(value);
        }
        ensure!(Instant::now() < deadline, "Scoped room {field} did not arrive");
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
}

async fn add_scoped_member(actors: &Accounts, room: Id, direct: u8, node: usize, previous: usize) -> Result<db::groups::Record> {
    let root = actors._dir.path().join(["a", "b", "c"][node]).join("root");
    add_scoped_member_using_root(actors, room, direct, node, previous, root).await
}

async fn add_scoped_member_using_root(
    actors: &Accounts, room: Id, direct: u8, node: usize, previous: usize, root: std::path::PathBuf,
) -> Result<db::groups::Record> {
    use db::groups::Phase;
    let record = room_record(&actors.handles[0], room, Phase::Active, previous).await?;
    let head = record.head;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if actors.handles[0].call(move |owner| {
            let record = owner.group_record_exact(room, head)?;
            Ok(owner.scoped_room_for(&record)?.context("Scoped room")?.pending().is_none())
        }).await? {
            break;
        }
        ensure!(Instant::now() < deadline, "Previous private Welcome receipt did not arrive");
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    actors.handles[0].call(move |owner| owner.invite_group(room, head, direct)).await?;
    let offered = room_record(&actors.handles[node], room, Phase::Invited, previous).await?;
    println!("SCOPED_ROOM_INVITE node={node} previous_members={previous}");
    assert_eq!(offered.head, head);
    let invitation = parse_id(&room_view_id(&actors.handles[node], room, "invitation").await?)?;
    assert_eq!(parse_id(&room_view_id(&actors.handles[0], room, "invitation").await?)?, invitation);
    actors.handles[node].call(move |owner| owner.join_room(&root, room, head, invitation, true)).await?;
    println!("SCOPED_ROOM_JOIN node={node} previous_members={previous}");
    let candidate = parse_id(&room_view_id(&actors.handles[0], room, "scoped_candidate").await?)?;
    actors.handles[0].call(move |owner| {
        ensure!(owner.accept_scoped_room_candidate(room, head, [0; 32]).is_err(), "Different room candidate was approved");
        owner.accept_scoped_room_candidate(room, head, candidate)
    }).await?;
    println!("SCOPED_ROOM_CANDIDATE_CONFIRMED node={node} previous_members={previous}");
    room_record(&actors.handles[node], room, Phase::Active, previous + 1).await
}

async fn wait_room_message(actor: &Handle2, room: Id, event: Id) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(75);
    loop {
        if actor.call(move |owner| Ok(owner.repository.group_event(room, event)?.is_some_and(|row| !row.waiting))).await? {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "Scoped room message did not materialize");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn exercise_scoped_rooms(actors: &Accounts, slots: &[Vec<u8>]) -> Result<()> {
    use db::groups::Phase;
    use kilogram_protocol::channels_v1::Kind;
    for (node, c) in [(0, slots[0][0]), (0, slots[0][2]), (1, slots[1][2])] {
        actors.wait(node, c, 2).await?;
    }
    let root = actors._dir.path().join("a/root");
    let (group, channel) = actors.handles[0].call(move |owner| {
        let group = owner.create_scoped_room(&root, [181; 16], "Scoped group".into(), Kind::Group)?;
        let channel = owner.create_scoped_room(&root, [182; 16], "Scoped channel".into(), Kind::Channel)?;
        Ok((group, channel))
    }).await?;
    let b = add_scoped_member(actors, group, slots[0][0], 1, 1).await.context("Scoped group first member")?;
    let c = add_scoped_member(actors, group, slots[0][2], 2, 2).await.context("Scoped group additional member")?;
    let b_after = room_record(&actors.handles[1], group, Phase::Active, 3).await?;
    assert_eq!(b_after.head, c.head);
    let (head, member) = (c.head, c.local.context("C signed leaf")?.data.id);
    let link = slots[1][2];
    actors.handles[1].call(move |owner| {
        assert!(owner.send_group(group, head, [182; 16], "Unconfirmed route".into()).is_err());
        owner.propose_scoped_bind(group, head, member, link)
    }).await?;
    let reference = room_view_id(&actors.handles[2], group, "scoped_binding").await?;
    let request = u128::from_str_radix(&reference, 16)?.to_be_bytes();
    actors.handles[2].call(move |owner| {
        assert!(owner.confirm_scoped_bind(group, head, [0; 16]).is_err());
        owner.confirm_scoped_bind(group, head, request)
    }).await?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if actors.handles[1].call(move |owner| {
            let record = owner.group_record_exact(group, head)?;
            let identity = owner.scoped_room_for(&record)?.context("B scoped room")?;
            Ok(identity.carrier(identity.proof(member)?.leaf().data.peer.device).is_some())
        }).await? {
            break;
        }
        ensure!(Instant::now() < deadline, "Confirmed carrier did not arrive");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let event = actors.handles[1].call(move |owner| owner.send_group(group, head, [183; 16], "Group scope".into())).await?;
    wait_room_message(&actors.handles[0], group, event).await?;
    wait_room_message(&actors.handles[2], group, event).await?;
    reading::assert_room_marks(actors, group, event, 1, &[0, 2]).await?;
    let reader = add_scoped_member(actors, channel, slots[0][0], 1, 1).await.context("Scoped channel first reader")?;
    let other = add_scoped_member(actors, channel, slots[0][2], 2, 2).await.context("Scoped channel additional reader")?;
    let first = room_record(&actors.handles[1], channel, Phase::Active, 3).await?;
    assert_eq!(first.head, other.head);
    assert_ne!(reader.local.as_ref().context("Reader leaf")?.data.peer, b.local.context("Group leaf")?.data.peer);
    let event = actors.handles[0].call(move |owner| {
        let view = owner.group_view()?;
        let card = view["groups"].as_array().context("Scoped channel cards")?.iter()
            .find(|card| card["id"] == hex(&channel)).context("Scoped channel audience")?;
        let audience = serde_json::from_value(card["channel_audience"].clone())?;
        owner.publish_channel_text(channel, audience, [184; 16], [185; 32], "Publisher scope".into())
    }).await?;
    wait_room_message(&actors.handles[1], channel, event).await?;
    wait_room_message(&actors.handles[2], channel, event).await?;
    reading::assert_room_marks(actors, channel, event, 0, &[1, 2]).await?;
    actors.handles[0].call(move |owner| owner.exclude_group_member(group, head, member)).await?;
    let removed = room_record(&actors.handles[2], group, Phase::Removed, 3).await?;
    assert_eq!(removed.local.context("Old member retained")?.data.id, member);
    let rejoined = add_scoped_member(actors, group, slots[0][2], 2, 2).await.context("Scoped group rejoin")?;
    assert_ne!(rejoined.local.context("New incarnation")?.data.id, member);
    println!("SCOPED_ROOMS group_members=3 publisher_readers=2 dual_carrier_confirmation=true exact_originals=true rejoin=true");
    Ok(())
}

async fn online_scoped_accounts(mesh: bool) -> Result<OnlineScoped> {
    online_scoped_accounts_with(mesh, true).await
}

async fn online_scoped_accounts_with(mesh: bool, another_pair: bool) -> Result<OnlineScoped> {
    online_scoped_accounts_config(mesh, another_pair, false).await
}

async fn online_scoped_accounts_config(mesh: bool, another_pair: bool, reading: bool) -> Result<OnlineScoped> {
    online_scoped_accounts_features(mesh, another_pair, reading, false, false).await
}

async fn online_scoped_accounts_features(mesh: bool, another_pair: bool, reading: bool, replies: bool, reactions: bool) -> Result<OnlineScoped> {
    let dir = tempfile::tempdir()?;
    let route = kilogram_transport_iroh::ordered2::RouteConfig2 {
        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
        bind: Some("127.0.0.1:0".parse()?),
        relay: None,
    };
    let a = account(&dir.path().join("a"), 11, &route).context("Initialize A")?;
    online_scoped_fixture(dir, route, a, mesh, another_pair, reading, replies, reactions).await
}

async fn online_scoped_fixture(
    dir: tempfile::TempDir,
    route: transport::RouteConfig2,
    a: TestRoot,
    mesh: bool,
    another_pair: bool,
    reading: bool,
    replies: bool,
    reactions: bool,
) -> Result<OnlineScoped> {
    let b = account(&dir.path().join("b"), 21, &route).context("Initialize B")?;
    let c = account(&dir.path().join("c"), 31, &route).context("Initialize C")?;
    online_scoped_fixture_with_accounts(
        dir, route, [a, b, c], mesh, another_pair, reading, replies, reactions, FixtureAdmission::Ordinary,
    ).await.map(|(fixture, _)| fixture)
}

#[derive(Clone, Copy)]
enum FixtureAdmission {
    Ordinary,
    ReserveForRecovery,
}

async fn online_scoped_fixture_with_accounts(
    dir: tempfile::TempDir,
    route: transport::RouteConfig2,
    [mut a, mut b, mut c]: [TestRoot; 3],
    mesh: bool,
    another_pair: bool,
    reading: bool,
    replies: bool,
    reactions: bool,
    admission: FixtureAdmission,
) -> Result<(OnlineScoped, [DialBudget; 3])> {
    ensure!(!mesh || another_pair, "Mesh requires the other scoped pair");
    let bound = fixture_loopback_route(&route)?;
    let (active, revoked) =
        install_pair(&mut a, &mut b, 0, 0, 70).context("Install scoped pair A/B")?;
    let unrelated_revocation = if another_pair {
        install_pair(&mut a, &mut c, 1, 0, 90).context("Install scoped pair A/C")?.1
    } else { Vec::new() };
    if mesh {
        install_pair(&mut b, &mut c, 1, 1, 110).context("Install scoped pair B/C")?;
    }
    if reading {
        for (index, account) in [&mut a, &mut b, &mut c].into_iter().enumerate() {
            reading::initialize(&mut account.owner.repository, 230 + index as u8)?;
            if replies {
                self::replies::initialize(&mut account.owner.repository, 245 + index as u8)?;
            }
            if reactions {
                self::reactions::initialize(&mut account.owner.repository, 251 + index as u8)?;
            }
        }
    }
    let mut owners = Vec::new();
    let mut endpoints = Vec::new();
    let mut locators = Vec::new();
    let mut slots = Vec::new();
    for (node, account) in [a, b, c].into_iter().enumerate() {
        let mut owner = account.owner;
        owner.route = bound.clone();
        owner
            .recover()
            .with_context(|| format!("Reopen scoped Owner {node}"))?;
        let enabled = owner.enabled.clone();
        owner.diagnostics = Arc::new(diagnostics::Counters::contacts(true));
        owner.start_files(&dir.path().join(["a", "b", "c"][node]))?;
        owner.account_network_requested = true;
        let endpoint =
            transport::bind_account_revisions(&bound, false, false, true, true)
                .await?;
        transport::enable_scoped_identity(&endpoint, false, false, true, true, replies, reactions);
        let values = enabled
            .iter()
            .map(|&c| owner.rotate_locator(c, [120 + node as u8; 32], &endpoint.addr()))
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("Prepare scoped locators for Owner {node}"))?;
        owners.push(owner);
        endpoints.push(endpoint);
        locators.push(values);
        slots.push(enabled);
    }
    for node in 1..if another_pair { 3 } else { 2 } {
        for wire in 0..2 {
            owners[0]
                .import_locator(
                    slots[0][(node - 1) * 2 + wire],
                    locators[node][wire].clone(),
                )
                .with_context(|| format!("Import scoped locator of {node} lane {wire} into A"))?;
            owners[node]
                .import_locator(
                    slots[node][wire],
                    locators[0][(node - 1) * 2 + wire].clone(),
                )
                .with_context(|| format!("Import scoped locator of A lane {wire} into {node}"))?;
        }
    }
    if mesh {
        for wire in 2..4 {
            owners[1].import_locator(slots[1][wire], locators[2][wire].clone())?;
            owners[2].import_locator(slots[2][wire], locators[1][wire].clone())?;
        }
    }
    let mut actors = Accounts {
        handles: Vec::new(),
        threads: Vec::new(),
        tasks: Vec::new(),
        stops: Vec::new(),
        resources: Vec::new(),
        endpoints,
        _dir: dir,
    };
    let mut budgets = Vec::new();
    for (node, owner) in owners.into_iter().enumerate() {
        actors.resources.push(owner.resources.clone());
        let (handle, thread) = owner_thread(owner)?;
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let mut tasks = tokio::task::JoinSet::new();
        let initially_enabled: &[u8] = match admission {
            FixtureAdmission::Ordinary => &slots[node],
            FixtureAdmission::ReserveForRecovery => &[],
        };
        let budget = start_transport(
            &mut tasks,
            &handle,
            &actors.endpoints[node],
            None,
            initially_enabled,
            None,
            stopping.clone(),
        );
        let budget = match admission {
            FixtureAdmission::Ordinary => budget,
            FixtureAdmission::ReserveForRecovery => {
                // Match account startup so two stale ordinary lanes cannot
                // occupy both TLS permits before the recovery listener acts.
                let budget = budget.reserve_incoming_handshake();
                for &context in &slots[node] {
                    crate::ordered_dialog::runtime2::runtime::spawn_manual(
                        &mut tasks, &handle, &actors.endpoints[node], context, &budget, stopping.clone(),
                    );
                }
                budget
            }
        };
        budgets.push(budget);
        actors.handles.push(handle);
        actors.threads.push(thread);
        actors.tasks.push(tasks);
        actors.stops.push(stop);
    }
    let budgets = <[DialBudget; 3]>::try_from(budgets).map_err(|_| anyhow::anyhow!("Expected exactly three account budgets"))?;
    Ok((OnlineScoped { actors, slots, active, revoked, unrelated_revocation }, budgets))
}

async fn exchange_scoped_messages() -> Result<()> {
    let OnlineScoped { mut actors, slots, active, revoked, unrelated_revocation } = online_scoped_accounts(false).await?;
    let result = async {
        for &c in &slots[0] {
            actors.wait(0, c, 2).await?;
        }
        let [first, _, distinct, _] = slots[0].as_slice() else {
            anyhow::bail!("Expected two two-context pairs");
        };
        let (first, distinct) = (*first, *distinct);
        actors.handles[0].call(move |owner| {
            let certificate = |owner: &mut Owner2, context| -> Result<_> {
                Ok(owner.snapshot(context)?.profile.peer.context("Scoped peer")?.certificate)
            };
            let expected = certificate(owner, first)?;
            let unrelated = certificate(owner, distinct)?;
            assert_ne!(expected, unrelated);
            let generation = owner.repository.generation();
            let request = [79; 16];
            let error = owner.queue_with_binding(first, request, "Stale peer action".into(), Some(unrelated))
                .expect_err("Cross-scope captured peer was admitted");
            assert!(error.to_string().contains("ScopedCapturedPeerChanged"));
            assert_eq!(owner.repository.generation(), generation);
            assert!(owner.repository.request(first, request)?.is_none());
            Ok(())
        }).await?;
        for (index, &c) in slots[0].iter().enumerate() {
            let id = [41 + index as u8; 16];
            actors.handles[0]
                .call(move |owner| {
                    let peer = owner.snapshot(c)?.profile.peer.context("Scoped peer")?.certificate;
                    owner.queue_with_binding(c, id, format!("scoped wire {index}"), Some(peer))
                })
                .await?;
        }
        let mut own_sequences = Vec::new();
        for (index, &c) in slots[0].iter().enumerate() {
            actors.wait(0, c, 3).await?;
            let node = 1 + index / 2;
            let remote = slots[node][index % 2];
            actors.wait(node, remote, 3).await?;
            ensure!(
                actors.history(0, c).await? == actors.history(node, remote).await?,
                "scoped history differs"
            );
            own_sequences.push(
                actors.handles[0]
                    .call(move |owner| {
                        let page = owner.repository.history(c, None, 4)?;
                        let item = page.items.first().context("Scoped history item")?;
                        let role = owner.repository.snapshot(c)?.head.role;
                        let author = owner
                            .repository
                            .scoped_author_evidence(c, role, item.sequence)?
                            .context("Scoped author evidence")?;
                        ensure!(
                            author.event == item.id,
                            "Scoped author lookup read a different original"
                        );
                        Ok(item.sequence)
                    })
                    .await?,
            );
        }
        ensure!(
            own_sequences == vec![1; 4],
            "scoped author counters: {own_sequences:?}"
        );
        let target = slots[0][1];
        actors.handles[0]
            .call(move |owner| {
                let before = owner.repository.generation();
                ensure!(
                    owner
                        .queue(target, [41; 16], "scoped wire 0".into())
                        .is_err(),
                    "cross-scope request reused"
                );
                ensure!(
                    owner.repository.generation() == before,
                    "cross-scope request changed storage"
                );
                Ok(())
            })
            .await?;
        exercise_private_disclosure(&actors, [slots[0][0], slots[0][2]], slots[1][0], slots[2][0]).await?;
        let unaffected = slots[0][2];
        let revoked_contexts = [slots[0][0], slots[0][1]];
        actors.handles[0]
            .call(move |owner| {
                let first = owner.repository.snapshot(revoked_contexts[0])?;
                let reference = first.context_ref.context("Scoped contact reference")?;
                let before = owner.repository.generation();
                ensure!(
                    owner
                        .import_scoped_authority(reference, unrelated_revocation)
                        .is_err(),
                    "Unrelated scoped authority admitted"
                );
                ensure!(
                    owner.repository.generation() == before,
                    "Wrong scope changed the Vault"
                );
                owner.import_scoped_authority(reference, revoked.clone())?;
                let generation = owner.repository.generation();
                owner.import_scoped_authority(reference, revoked)?;
                ensure!(
                    owner.import_scoped_authority(reference, active).is_err(),
                    "Scoped floor rolled back"
                );
                ensure!(
                    owner.repository.generation() == generation,
                    "Floor retry/rollback changed the Vault"
                );
                for c in revoked_contexts {
                    ensure!(
                        owner.require(c, false).is_err(),
                        "Revoked scoped lane remained current"
                    );
                    ensure!(
                        owner.queue(c, [61; 16], "do not admit".into()).is_err(),
                        "New scoped send used a revoked grant"
                    );
                }
                let original =
                    owner.queue(revoked_contexts[0], [41; 16], "scoped wire 0".into())?;
                ensure!(
                    original.event.is_some(),
                    "Original readback disappeared after revocation"
                );
                ensure!(
                    owner.repository.generation() == generation,
                    "Expired original readback mutated storage"
                );
                owner.queue(unaffected, [62; 16], "unaffected scope".into())?;
                Ok(())
            })
            .await?;
        actors.wait(2, slots[2][0], 4).await?;
        scoped_direct_file(&actors, unaffected, slots[2][0]).await?;
        scoped_direct_revision(&actors, unaffected, slots[2][0]).await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let closed = actors.close().await;
    result.and(closed)
}

async fn send_private_disclosure(actors: &Accounts, lanes: [u8; 2]) -> Result<Id> {
    use super::scoped_disclosure::Selector;
    actors.handles[0].call(move |owner| {
        let [first, second] = lanes.map(|c| owner.repository.snapshot(c)
            .and_then(|snapshot| snapshot.context_ref.ok_or(db::Error::OwnerMismatch)));
        let choices = [Selector::Direct { target: first? }, Selector::Direct { target: second? }];
        let captured = owner
            .capture_disclosure(lanes[0], &choices, [229; 16])
            .with_context(|| format!("Disclosure capture c={}", lanes[0]))?;
        assert_ne!(captured.disclosed[0].authority, captured.disclosed[1].authority);
        assert_ne!(captured.recipient.authority, captured.disclosed[1].authority);
        let before = owner.repository.generation();
        assert!(owner.send_disclosure(lanes[1], &choices, captured.clone()).is_err());
        let mut expired = captured.clone();
        expired.expires = now()?;
        assert!(owner.send_disclosure(lanes[0], &choices, expired).is_err());
        assert_eq!(owner.repository.generation(), before);
        owner
            .send_disclosure(lanes[0], &choices, captured)
            .with_context(|| format!("Disclosure send c={}", lanes[0]))
    }).await
}

async fn exercise_private_disclosure(actors: &Accounts, lanes: [u8; 2], recipient: u8, unrelated: u8) -> Result<()> {
    let subject = send_private_disclosure(actors, lanes).await?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if actors.handles[1].call(move |owner| {
            let reference = owner.repository.snapshot(recipient)?.context_ref.context("Disclosure recipient")?;
            Ok(owner.disclosure_view(reference)?["received"]["id"] == hex(&subject))
        }).await? { break; }
        ensure!(Instant::now() < deadline, "Scoped disclosure offer not delivered");
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    actors.handles[2].call(move |owner| {
        let reference = owner.repository.snapshot(unrelated)?.context_ref.context("Unrelated context")?;
        assert!(owner.disclosure_view(reference)?["received"].is_null());
        assert!(owner.confirm_disclosure(unrelated, subject).is_err());
        Ok(())
    }).await?;
    actors.handles[1].call(move |owner| {
        let before = owner.repository.generation();
        assert!(owner.confirm_disclosure(recipient, [0; 32]).is_err());
        assert_eq!(owner.repository.generation(), before);
        owner.confirm_disclosure(recipient, subject)
    }).await?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if actors.handles[0].call(move |owner| {
            let reference = owner.repository.snapshot(lanes[0])?.context_ref.context("Disclosure sender")?;
            let view = owner.disclosure_view(reference)?;
            Ok(view["sent"]["id"] == hex(&subject) && view["sent"]["confirmed"] == true)
        }).await? { break; }
        ensure!(Instant::now() < deadline, "Scoped disclosure signed receipt not delivered");
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    println!("SCOPED_DISCLOSURE exact_recipient=true two_scope_proofs=true wrong_receipt_refused=true");
    Ok(())
}

async fn ready(check: &'static str, mut poll: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !poll().await? {
        ensure!(Instant::now() < deadline, "{check}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

async fn scoped_direct_file(actors: &Accounts, source: u8, target: u8) -> Result<()> {
    let sender = &actors.handles[0];
    let receiver = &actors.handles[2];
    ready("Scoped file negotiation", async || {
        sender
            .call(move |owner| Ok(owner.file_view(source)?["supported"] == true))
            .await
    })
    .await?;
    let original = actors._dir.path().join("scoped-source.bin");
    let bytes = (0..96 * 1024).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    std::fs::write(&original, &bytes)?;
    let object = sender
        .call(move |owner| owner.import_file(source, original))
        .await?;
    ready("Scoped immutable file was not prepared", async || {
        sender
            .call(move |owner| Ok(owner.file_outcome(object) == Some("ready")))
            .await
    })
    .await?;
    let revision = sender
        .call(move |owner| {
            let view = owner.file_view(source)?;
            view["records"]
                .as_array()
                .context("Scoped file rows")?
                .iter()
                .find(|row| row["object"] == hex(&object) && row["state"] == "ready")
                .and_then(|row| row["revision"].as_u64())
                .context("Scoped Ready revision")
        })
        .await?;
    let before = receiver
        .call(move |owner| Ok(owner.repository.counts(target)?.sources))
        .await?;
    sender
        .call(move |owner| owner.queue_file(source, object, revision, [63; 16]))
        .await?;
    actors.wait(2, target, before + 1).await?;
    let event = sender
        .call(move |owner| {
            owner
                .repository
                .request_body(source, [63; 16])?
                .and_then(|(outcome, _)| outcome.event)
                .context("Scoped file original")
        })
        .await?;
    receiver
        .call(move |owner| {
            ensure!(
                owner.download_file(target ^ 1, event, false).is_err(),
                "File target moved across contexts"
            );
            Ok(())
        })
        .await?;
    receiver
        .call(move |owner| owner.download_file(target, event, false))
        .await?;
    // The verification receipt can advance the receiver's copy revision.
    // Wait for it before capturing replacement consent for that revision.
    ready("Scoped file verification receipt did not settle", async || {
        receiver
            .call(move |owner| {
                let view = owner.file_view(target)?;
                Ok(view["records"]
                    .as_array()
                    .context("Scoped file rows")?
                    .iter()
                    .any(|row| {
                        row["event"] == hex(&event)
                            && row["state"] == "verified"
                            && row["verification_reported"] == true
                    }))
            })
            .await
    })
    .await?;

    let destination = actors._dir.path().join("scoped-save.bin");
    let sentinel = b"existing save";
    let conflict_id = [64; 32];
    for (id, conflict, status) in [
        ([63; 32], None, "saved"),
        (conflict_id, None, "conflict"),
        ([65; 32], Some(conflict_id), "saved"),
    ] {
        if status == "conflict" {
            std::fs::write(&destination, sentinel)?;
        }
        let path = destination
            .to_str()
            .context("Unicode test destination")?
            .to_owned();
        receiver
            .call(move |owner| {
                owner.export_file(target, id, event, path, conflict.is_some(), conflict)
            })
            .await?;
        ready("Scoped save did not reach expected outcome", async || {
            receiver
                .call(move |owner| Ok(owner.file_export_status(target, id)?.0 == status))
                .await
        })
        .await?;
        let expected = if status == "saved" {
            bytes.as_slice()
        } else {
            sentinel.as_slice()
        };
        ensure!(
            std::fs::read(&destination)? == expected,
            "Scoped saved bytes differ"
        );
        println!(
            "SCOPED_FILE_EXPORT event={} operation={} confirmed_conflict={} status={status} exact_bytes={}",
            hex(&event),
            hex(&id),
            conflict.as_ref().map(|id| hex(id)).unwrap_or_else(|| "none".into()),
            expected.len()
        );
    }
    Ok(())
}

async fn scoped_direct_revision(actors: &Accounts, source: u8, target: u8) -> Result<()> {
    use kilogram_protocol::revisions_v1 as rev;
    let sender = &actors.handles[0];
    let receiver = &actors.handles[2];
    ready("Scoped revision negotiation", async || {
        sender
            .call(move |owner| Ok(owner.repository.revision_feature(source)?.is_some()))
            .await
    })
    .await?;
    let original = sender
        .call(move |owner| {
            let event = owner
                .repository
                .request_body(source, [43; 16])?
                .and_then(|(outcome, _)| outcome.event)
                .context("Scoped text original")?;
            let original = owner
                .repository
                .direct_revision_original(source, event)?
                .context("Scoped typed revision target")?;
            owner.queue_direct_revision(
                source,
                rev::Revision {
                    original,
                    predecessor: event,
                    version: 1,
                    request: [64; 16],
                    edit_stamp: [66; 32],
                    audience: None,
                    operation: rev::Operation::Edit("Scoped edit".into()),
                },
            )?;
            Ok(event)
        })
        .await?;
    actors.wait(2, target, 6).await?;
    receiver
        .call(move |owner| {
            let page = owner.direct_version_history(target, original, 0, None)?;
            let rows = page["versions"].as_array().context("Scoped version rows")?;
            ensure!(
                rows.len() == 2
                    && rows[0]["text"] == "scoped wire 2"
                    && rows[1]["text"] == "Scoped edit",
                "Scoped version history differs"
            );
            Ok(())
        })
        .await
}
