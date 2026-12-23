//! Real creator-mediated preparation on ordinary scoped carriers. No peer
//! endpoints or direction material are set by this fixture.
use super::advance::recovery_commit::migrate;
use super::*;
use crate::ordered_dialog::runtime2::account_rendezvous;
use kilogram_protocol::{channels_v1::Kind, groups_v1 as group};
use kilogram_state::{RecoveryCardState, RecoveryRoom, RecoveryRoomRole};
use tokio::{sync::watch, task::JoinSet};

#[path = "scoped_runtime_room_direct_carriers_tests.rs"]
mod carriers;

async fn wait_for_pair(mut poll: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(110);
    while !poll().await? {
        ensure!(
            Instant::now() < deadline,
            "Actual addressed introduction did not produce both durable Ready proofs"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[test]
fn scoped_room_preparation_routes_two_readers_without_their_direct() -> Result<()> {
    std::thread::Builder::new()
        .name("room-recovery-preparation".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_accounts_features(false, true, true, true, true).await?;
                    let roots = ["a", "b", "c"].map(|name| actors._dir.path().join(name).join("root"));
                    let result =
                        prove_prepared_pair(&mut actors, &slots, Kind::Channel, roots).await;
                    let closed = actors.close().await;
                    result.and(closed)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Native room preparation panicked"))?
}

struct PreparedFixtureRoom {
    room: Id,
    head: group::Head,
    holder: Id,
    member: Id,
}

async fn prove_prepared_pair(
    actors: &mut Accounts,
    slots: &[Vec<u8>],
    kind: Kind,
    [root_dir, holder_root, member_root]: [std::path::PathBuf; 3],
) -> Result<PreparedFixtureRoom> {
    for (node, direct) in [
        (0, slots[0][0]),
        (0, slots[0][2]),
        (1, slots[1][0]),
        (2, slots[2][0]),
    ] {
        actors.wait(node, direct, 2).await?;
        ready("selected ordinary Direct carrier is active", async || {
            actors.handles[node]
                .call(move |owner| {
                    let snapshot = owner.snapshot(direct)?;
                    Ok(snapshot.head.active && snapshot.context_ref.is_some())
                })
                .await
        })
        .await?;
    }
    let room = actors.handles[0]
        .call(move |owner| {
            owner.create_scoped_room(
                &root_dir,
                [230; 16],
                "Synthetic continuity room".into(),
                kind,
            )
        })
        .await?;
    let first = add_scoped_member_using_root(actors, room, slots[0][0], 1, 1, holder_root).await?;
    let holder = first.local.context("Current holder")?.data.id;
    let second = add_scoped_member_using_root(actors, room, slots[0][2], 2, 2, member_root).await?;
    let reader = second.local.context("Current reader")?.data.id;
    let head = second.head;
    for (node, owner) in actors.handles.iter().enumerate() {
        let current = room_record(owner, room, db::groups::Phase::Active, 3).await?;
        ensure!(current.head == head);
        owner.call(migrate).await?;
        let expected = slots[node].clone();
        owner
            .call(move |owner| same_direct_slots(owner, &expected))
            .await?;
        kilogram_transport_iroh::ordered2::enable_account_recovery(
            &actors.endpoints[node],
            false,
            false,
            true,
            true,
            true,
            true,
            true,
        );
    }

    let (stop, shutting_down) = watch::channel(false);
    let mut workers = JoinSet::new();
    for node in 0..3 {
        let owner = actors.handles[node].clone();
        let instance = owner
            .call(|owner| Ok(owner.endpoint.as_ref().context("Current endpoint")?.0))
            .await?;
        let mode = owner.call(|owner| Ok(owner.route.clone())).await?;
        workers.spawn(account_rendezvous::run(
            owner,
            mode,
            actors.endpoints[node].clone(),
            instance,
            shutting_down.clone(),
        ));
    }

    let result = async {
        for actor in &actors.handles[1..3] {
            actor.call(move |owner| {
                let wall = now()?;
                let before = owner.repository.generation();
                ensure!(!owner.room_preparation_listener_needed(wall));
                let stale = group::Head { id: [27; 32], ..head };
                ensure!(owner.allow_room_preparation(room, stale, None, true, [28; 32]).is_err());
                owner.allow_room_preparation(room, head, None, true, [29; 32])?;
                ensure!(owner.allow_room_preparation(room, head, Some([28; 32]), false, [30; 32]).is_err());
                owner.allow_room_preparation(room, head, Some([29; 32]), false, [30; 32])?;
                ensure!(!owner.room_preparation_listener_needed(wall));
                owner.allow_room_preparation(room, head, None, true, [31; 32])?;
                ensure!(!owner.repository.recovery_settings()?.allows_network());
                ensure!(owner.repository.generation() == before);
                Ok(())
            }).await?;
        }
        actors.handles[0].call(move |owner| {
            owner.start_room_policy_preparation(room, head, holder, kind == Kind::Channel, shared_admin::random()?)
        }).await?;
        println!("ROOM_PREPARATION_POLICY proposed=true exact_prior_direct=true");
        for (index, leaf) in [(1, holder), (2, reader)] {
            ready("actual creator policy received on current carrier", async || {
                actors.handles[index].call(move |owner| {
                    Ok(owner.repository.room_policy_progress(room)?.is_some_and(|entry| entry.proposal.data.head == head))
                }).await
            }).await?;
            actors.handles[index].call(move |owner| {
                let progress = owner.repository.room_policy_progress(room)?.context("Displayed policy")?;
                ensure!(progress.proposal.data.members.iter().any(|row| row.leaf == leaf));
                let displayed = owner.room_recovery_policy_display(&progress.proposal)?;
                ensure!(owner.approve_observed_room_policy(room, [23; 32], shared_admin::random()?).is_err());
                owner.approve_observed_room_policy(room, displayed, shared_admin::random()?)
            }).await?;
            println!("ROOM_PREPARATION_POLICY approved_node={index}");
        }
        let completed = wait_for_pair(async || {
            let prepared = actors.handles[1].call(move |owner| {
                Ok(owner.repository.room_recovery_live_route(room, reader)?
                    .is_some_and(|route| route.confirmed.iter().all(Option::is_some)))
            }).await?;
            if !prepared {
                return Ok(false);
            }
            let creator_readback = actors.handles[0].call(move |owner| {
                let ready = owner.repository.room_recovery_live_route(room, holder)?
                    .is_some_and(|route| route.confirmed.iter().all(Option::is_some));
                Ok(ready && owner.repository.room_intro_plan_complete(room, &[holder, reader])?)
            }).await?;
            Ok(creator_readback)
        }).await;
        if completed.is_err() {
            for (node, actor) in actors.handles.iter().enumerate() {
                let state = actor.call(move |owner| {
                    let progress = owner.repository.room_policy_progress(room)?;
                    let policy = owner.repository.room_recovery_current_policy(room)?.is_some();
                    let introductions = owner.repository.room_introduction_pairs(room)?.len();
                    Ok((policy, progress.map(|entry| (entry.received.len(), entry.installed.len())), introductions))
                }).await;
                if let Ok((policy, votes, introductions)) = state {
                    println!("ROOM_PREPARATION_PENDING node={node} installed_policy={policy} votes_and_installs={votes:?} introductions={introductions}");
                }
            }
        }
        completed?;
        for (index, peer) in [(1, reader), (2, holder)] {
            let expected = slots[index].clone();
            actors.handles[index].call(move |owner| {
                owner.recover()?;
                let record = owner.repository.group_record(room)?.context("Existing room")?;
                let state = owner.scoped_room_for(&record)?.context("Existing scoped room")?;
                let descriptor = state.recovery_descriptor(&record)?;
                let saved = RecoveryRoom {
                    room, genesis_digest: record.genesis_digest()?,
                    head, title: record.title().to_owned(), channel: kind == Kind::Channel,
                    leaf: Some(state.local().data.id), role: Some(if kind == Kind::Channel { RecoveryRoomRole::Reader } else { RecoveryRoomRole::Member }),
                    scoped: Some(descriptor.scope), state: RecoveryCardState::Active,
                };
                let ready = owner.repository.exportable_room_preparation(&saved)?.context("Durable added room route")?;
                ensure!(ready.routes().iter().any(|route| route.peer().ok() == Some(peer)));
                ensure!(!owner.repository.recovery_settings()?.enabled);
                same_direct_slots(owner, &expected)
            }).await?;
        }
        actors.handles[0].call(move |owner| {
            ensure!(owner.repository.room_recovery_live_route(room, reader)?.is_none()
                && owner.repository.room_intro_plan_complete(room, &[holder, reader])?);
            Ok(())
        }).await?;
        println!("ROOM_PRIVATE_PREPARATION creator_carrier=true direction_exchange=true no_reader_pair_direct=true no_seed_at_creator=true product_readback=true");
        Ok::<_, anyhow::Error>(PreparedFixtureRoom { room, head, holder, member: reader })
    }.await;
    stop.send_replace(true);
    while let Some(join) = workers.join_next().await {
        join??;
    }
    result
}

fn same_direct_slots(owner: &Owner2, expected: &[u8]) -> Result<()> {
    ensure!(
        owner.repository.context_ids()?.is_empty(),
        "Unexpected Legacy Direct context"
    );
    ensure!(
        owner.repository.registered_context_slots()? == expected,
        "Ordinary scoped Direct slots changed"
    );
    Ok(())
}

use crate::account_recovery::{self, Files, RestoreStatus, Secrets};
use crate::peer_app::RoomReplacementChoice;
use kilogram_bootstrap_contract::{ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapPublic};
use kilogram_first_dialog::account::Profile;
use kilogram_runtime_ipc::{
    account3::Profile3Document,
    ordered2::{ProfileRoute2, ProfileRoutePolicy2},
};
use kilogram_state::ScopedRecoveryFiles;

#[test]
fn scoped_room_recovery_replaces_lost_creator_and_keeps_independent_member() -> Result<()> {
    restored_room(Kind::Group, false, false, false, false)
}

#[test]
fn scoped_channel_recovery_cuts_only_the_confirmed_reader_gap() -> Result<()> {
    restored_room(Kind::Channel, false, false, false, false)
}

#[test]
fn scoped_restored_group_sends_on_the_previous_direct_cards() -> Result<()> {
    restored_room(Kind::Group, true, false, false, false)
}

#[test]
fn scoped_restored_channel_publishes_to_the_continuing_reader() -> Result<()> {
    restored_room(Kind::Channel, true, false, false, false)
}

#[test]
fn scoped_restored_channel_continues_a_complete_epoch_without_cut() -> Result<()> {
    restored_room(Kind::Channel, true, true, false, false)
}

#[test]
fn scoped_restored_room_renews_exact_stage_after_natural_expiry() -> Result<()> {
    restored_room(Kind::Group, false, false, true, false)
}

#[test]
fn scoped_channel_reader_reenters_after_the_signed_window_retires() -> Result<()> {
    restored_room(Kind::Channel, true, false, false, true)
}

fn restored_room(kind: Kind, ordinary_delivery: bool, complete_prefix: bool, staged_renewal: bool, expired_window: bool) -> Result<()> {
    std::thread::Builder::new()
        .name("room-recovery-creator".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let disposable = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../.tmp/usable-peer-chat")
                        .canonicalize()?;
                    let dir = tempfile::Builder::new()
                        .prefix("gui-public-restored-room-")
                        .tempdir_in(disposable)?;
                    let home = dir.path().canonicalize()?.join("a");
                    let workspace = home.join("account-fixture");
                    std::fs::create_dir_all(&workspace)?;
                    let route = transport::RouteConfig2 {
                        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
                        bind: Some("127.0.0.1:0".parse()?),
                        relay: None,
                    };
                    let root_dir = workspace.join("account-root");
                    let (root, phrase) = AccountRootState::create_recoverable(&root_dir)?;
                    let mut original =
                        account_with_root(workspace.join("device"), 11, &route, root)?;
                    original.owner.recovery_root_dir = Some(root_dir.clone());
                    let certificate = original.certificate.clone();
                    original
                        .root
                        .publish_device_list(std::slice::from_ref(&certificate))?;
                    let public = AccountBootstrapPublic {
                        account_id: original.root.account_id(),
                        device_id: original.owner.device().device_id(),
                        claim: hex(&[11; 32]),
                        account_root_dir: root_dir,
                        state_dir: workspace.join("device"),
                        credential_file: workspace.join("public/credential.bin"),
                        certificate_file: workspace.join("public/device-certificate.cert"),
                        authority_file: workspace.join("public/authority.snapshot"),
                        device_list_file: workspace.join("public/device-list.snapshot"),
                        receipt_file: workspace.join("bootstrap-ready.json"),
                        root_key_protection: original.root.key_protection().as_str().into(),
                        workspace_dir: workspace,
                    };
                    let doc = Profile3Document {
                        version: 3,
                        profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
                        ipc_file: home.join("account-connection/ipc.json"),
                        locator_directory: home.join("account-connection/locators"),
                        home,
                        public,
                        route: ProfileRoute2 {
                            policy: ProfileRoutePolicy2::DirectOnly,
                            bind: route.bind,
                            relay: None,
                            lan_peer_ipv4: None,
                        },
                    };
                    doc.validate()?;
                    let secrets = Secrets {
                        words: Zeroizing::new(phrase.expose_secret().to_owned()),
                        password: Zeroizing::new(
                            "disposable local room recovery fixture password".into(),
                        ),
                    };
                    let OnlineScoped {
                        mut actors, slots, ..
                    } = online_scoped_fixture(
                        dir,
                        route.clone(),
                        original,
                        false,
                        true,
                        true,
                        true,
                        true,
                    )
                    .await?;
                    let result = prove_restored_creator(
                        &mut actors,
                        &slots,
                        &doc,
                        &certificate,
                        &secrets,
                        &route,
                        kind,
                        ordinary_delivery,
                        complete_prefix,
                        staged_renewal,
                        expired_window,
                    )
                    .await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Native restored creator fixture panicked"))?
}

async fn close_room_transport(actors: &mut Accounts, node: usize) -> Result<()> {
    actors.stops[node].send_replace(true);
    actors.endpoints[node].close().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(join) = actors.tasks[node].join_next().await {
            join?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(())
}

pub(super) async fn move_to_fresh_endpoint(
    actors: &mut Accounts,
    node: usize,
    route: &transport::RouteConfig2,
) -> Result<(Id, DialBudget)> {
    let before = actors.endpoints[node].id();
    let bound = fixture_loopback_route(route)?;
    let next = transport::bind_account_revisions(&bound, false, false, true, true).await?;
    ensure!(next.id() != before);
    let instance = shared_admin::random()?;
    let address = next.addr();
    actors.handles[node]
        .call(move |owner| {
            owner.account_network_requested = true;
            owner.route = bound;
            owner.endpoint = Some((instance, address));
            Ok(())
        })
        .await?;
    transport::enable_account_recovery(&next, false, false, true, true, true, true, true);
    let (stop, ending) = watch::channel(false);
    let local_dial = start_transport(
        &mut actors.tasks[node],
        &actors.handles[node],
        &next,
        None,
        &[],
        None,
        ending,
    );
    actors.stops[node] = stop;
    actors.endpoints[node] = next;
    Ok((instance, local_dial))
}

async fn restore_room_profile(
    actors: &mut Accounts,
    node: usize,
    original: &Profile3Document,
    certificate: &DeviceCertificate,
    secrets: &Secrets,
    route: &transport::RouteConfig2,
    room: Id,
) -> Result<()> {
    let case = actors._dir.path();
    let home = case.join("restored").join("profile");
    std::fs::create_dir(case.join("restored"))?;
    let files = Files {
        package: case.join("sealed-room-recovery"),
        witness: case.join("independent-room-witness"),
        known: Vec::new(),
    };
    let doc = original.clone();
    let metadata = actors.handles[node]
        .call(move |owner| owner.scoped_recovery_metadata(&doc))
        .await?;
    ensure!(metadata.catalogue().is_some_and(|known| {
        known
            .prepared_rooms()
            .iter()
            .any(|entry| entry.room() == room)
    }));
    let root = AccountRootState::load(&original.public.account_root_dir)?;
    let kit =
        ScopedRecoveryFiles::capture(&root, certificate, &metadata, secrets.password.as_bytes())?;
    std::fs::write(&files.package, &kit.package)?;
    std::fs::write(&files.witness, &kit.independent_witnesses)?;
    drop((root, metadata, kit));
    actors.handles[node].stop.store(true, Ordering::Release);
    close_room_transport(actors, node).await?;
    actors
        .threads
        .remove(node)
        .join()
        .map_err(|_| anyhow::anyhow!("Lost room Owner did not close"))?;
    let plan = account_recovery::inspect(&home, &files, secrets, true)?;
    ensure!(matches!(
        account_recovery::restore(&plan, &files, secrets, true)?,
        RestoreStatus::Ready { .. }
    ));
    let profile = Profile::acquire(&home)?;
    let public = profile.ready()?;
    ensure!(
        public.account_id == original.public.account_id
            && public.device_id != original.public.device_id
    );
    let repo = db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&public.state_dir)?,
        db::ExpectedOwner {
            account: *public.account_id.as_bytes(),
            claim: parse_id(&public.claim)?,
        },
        db::Config::default(),
    )?;
    ensure!(repo.group_record(room)?.is_none() && !repo.recovery_settings()?.enabled);
    let mut restored = Owner2::new(repo, fixture_loopback_route(route)?, Vec::new())?;
    restored.recovery_root_dir = Some(public.account_root_dir.clone());
    let (handle, thread) = owner_thread(restored)?;
    actors.handles[node] = handle;
    actors.resources[node] = actors.handles[node].resources.clone();
    actors.threads.insert(node, thread);
    Ok(())
}

fn enable_room_scope(owner: &mut Owner2, scope: db::RecoveryScope) -> Result<()> {
    let settings = owner.repository.recovery_settings()?;
    let view = owner.set_recovery_network(
        settings.generation,
        true,
        Some(scope),
        shared_admin::random()?,
    )?;
    owner.set_recovery_network(view.generation, true, None, shared_admin::random()?)?;
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum RoomChoice {
    Find,
    Stage,
    StageShort,
    Confirm,
    RenewHolder,
    RenewCreator,
    RequestCut(u32),
    EndorseCut(u32),
    ResumeReaderRequest(u32),
    ResumeHolderOffer(u32),
    ResumePublisherStage(u32),
    ResumeHolderConfirm(u32),
    ResumeReaderConfirm(u32),
}

impl RoomChoice {
    fn matches(self, choice: &RoomReplacementChoice) -> bool {
        match (self, choice) {
            (Self::Find, RoomReplacementChoice::ReserveCreator { .. })
            | (Self::Stage | Self::StageShort, RoomReplacementChoice::StageHolder { .. })
            | (Self::RenewHolder, RoomReplacementChoice::RenewHolder { .. })
            | (Self::RenewCreator, RoomReplacementChoice::RenewCreator { .. })
            | (Self::Confirm, RoomReplacementChoice::ApproveCreator { .. }) => true,
            (Self::RequestCut(height), RoomReplacementChoice::RequestCut { saved_through, .. })
            | (Self::EndorseCut(height), RoomReplacementChoice::ApproveCut { saved_through, .. }) =>
                *saved_through == Some(height),
            (Self::ResumeReaderRequest(height), RoomReplacementChoice::ResumeReaderRequest { saved_through, .. }) => *saved_through == Some(height),
            (Self::ResumeHolderOffer(height), RoomReplacementChoice::ResumeHolderOffer { saved_through, .. }) => *saved_through == Some(height),
            (Self::ResumePublisherStage(height), RoomReplacementChoice::ResumePublisherStage { saved_through, .. }) => *saved_through == Some(height),
            (Self::ResumeHolderConfirm(height), RoomReplacementChoice::ResumeHolderConfirm { saved_through, .. }) => *saved_through == Some(height),
            (Self::ResumeReaderConfirm(height), RoomReplacementChoice::ResumeReaderConfirm { saved_through, .. }) => *saved_through == Some(height),
            _ => false,
        }
    }
}

async fn take_room_choice(
    owner: &Handle2,
    scope: db::RecoveryScope,
    choice: RoomChoice,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(150);
    loop {
        if owner
            .call(move |owner| {
                let view = owner.discovery_settings_view()?;
                let selected = view
                    .room_replacements
                    .into_iter()
                    .filter(|row| row.scope == scope)
                    .filter_map(|row| row.choice)
                    .find(|value| choice.matches(value));
                let action = shared_admin::random()?;
                match (choice, selected) {
                    (
                        RoomChoice::Find,
                        Some(RoomReplacementChoice::ReserveCreator { displayed }),
                    ) => {
                        let turn =
                            crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded(
                            );
                        owner.reserve_room_candidate_keys(
                            scope,
                            view.generation,
                            parse_id(&displayed)?,
                            action,
                            &turn.0,
                        )?;
                    }
                    (RoomChoice::StageShort, Some(RoomReplacementChoice::StageHolder { displayed })) => {
                        owner.stage_room_for_actual_expiry(scope, view.generation, parse_id(&displayed)?, action)?;
                    }
                    (RoomChoice::RenewHolder, Some(RoomReplacementChoice::RenewHolder { displayed })) => {
                        owner.approve_holder_stage_renewal(scope, view.generation, parse_id(&displayed)?, action)?;
                    }
                    (RoomChoice::RenewCreator, Some(RoomReplacementChoice::RenewCreator { displayed })) => {
                        owner.approve_candidate_stage_renewal(scope, view.generation, parse_id(&displayed)?, action)?;
                    }
                    (RoomChoice::Stage, Some(RoomReplacementChoice::StageHolder { displayed })) => {
                        owner.approve_observed_room_creator_offer(
                            scope,
                            view.generation,
                            parse_id(&displayed)?,
                            action,
                        )?
                    }
                    (
                        RoomChoice::Confirm,
                        Some(RoomReplacementChoice::ApproveCreator { displayed }),
                    ) => owner.approve_observed_room_candidate_stage(
                        scope,
                        view.generation,
                        parse_id(&displayed)?,
                        action,
                    )?,
                    (RoomChoice::RequestCut(_), Some(RoomReplacementChoice::RequestCut { displayed, .. })) => {
                        let before = owner.repository.generation();
                        ensure!(owner.accept_room_reader_cut(scope, view.generation, [42; 32], action).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.accept_room_reader_cut(scope, view.generation, parse_id(&displayed)?, action)?;
                    }
                    (RoomChoice::EndorseCut(_), Some(RoomReplacementChoice::ApproveCut { displayed, .. })) => {
                        let before = owner.repository.generation();
                        ensure!(owner.endorse_room_reader_cut(scope, view.generation, [42; 32], action).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.endorse_room_reader_cut(scope, view.generation, parse_id(&displayed)?, action)?;
                    }
                    (RoomChoice::ResumeReaderRequest(_), Some(RoomReplacementChoice::ResumeReaderRequest { displayed, .. })) => {
                        let work = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                        let before = owner.repository.generation();
                        ensure!(owner.request_room_resume_reader(scope, view.generation, [42; 32], action, &work.0).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.request_room_resume_reader(scope, view.generation, parse_id(&displayed)?, action, &work.0)?;
                    }
                    (RoomChoice::ResumeHolderOffer(_), Some(RoomReplacementChoice::ResumeHolderOffer { displayed, .. })) => {
                        let work = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                        let before = owner.repository.generation();
                        ensure!(owner.approve_holder_resume_offer(scope, view.generation, [42; 32], action, &work.0).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.approve_holder_resume_offer(scope, view.generation, parse_id(&displayed)?, action, &work.0)?;
                    }
                    (RoomChoice::ResumePublisherStage(_), Some(RoomReplacementChoice::ResumePublisherStage { displayed, .. })) => {
                        let work = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                        let before = owner.repository.generation();
                        ensure!(owner.prepare_publisher_resume_stage(scope, view.generation, [42; 32], action, &work.0).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.prepare_publisher_resume_stage(scope, view.generation, parse_id(&displayed)?, action, &work.0)?;
                    }
                    (RoomChoice::ResumeHolderConfirm(_), Some(RoomReplacementChoice::ResumeHolderConfirm { displayed, .. })) => {
                        let work = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                        let before = owner.repository.generation();
                        ensure!(owner.approve_holder_resume_stage(scope, view.generation, [42; 32], action, &work.0).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.approve_holder_resume_stage(scope, view.generation, parse_id(&displayed)?, action, &work.0)?;
                    }
                    (RoomChoice::ResumeReaderConfirm(_), Some(RoomReplacementChoice::ResumeReaderConfirm { displayed, .. })) => {
                        let work = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                        let before = owner.repository.generation();
                        ensure!(owner.approve_reader_resume_stage(scope, view.generation, [42; 32], action, &work.0).is_err());
                        ensure!(owner.repository.generation() == before);
                        owner.approve_reader_resume_stage(scope, view.generation, parse_id(&displayed)?, action, &work.0)?;
                    }
                    _ => return Ok(false),
                }
                Ok(true)
            })
            .await?
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Actual Room choice {choice:?} did not become available"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn send_room_fixture_original(
    owner: &mut Owner2,
    kind: Kind,
    room: Id,
    head: group::Head,
    request: group::RequestId,
    stamp: Id,
    body: &str,
) -> Result<Id> {
    if kind == Kind::Group {
        return owner.send_group(room, head, request, body.into());
    }
    let view = owner.group_view()?;
    let card = view["groups"].as_array().context("Channel cards")?.iter()
        .find(|card| card["id"] == hex(&room)).context("Current channel audience")?;
    owner.publish_channel_text(room, serde_json::from_value(card["channel_audience"].clone())?, request, stamp, body.into())
}

async fn prove_restored_creator(
    actors: &mut Accounts,
    slots: &[Vec<u8>],
    original: &Profile3Document,
    certificate: &DeviceCertificate,
    secrets: &Secrets,
    route: &transport::RouteConfig2,
    kind: Kind,
    ordinary_delivery: bool,
    complete_prefix: bool,
    staged_renewal: bool,
    expired_window: bool,
) -> Result<()> {
    use kilogram_transport_iroh::recovery_discovery::Topology;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
    let case = actors._dir.path();
    let roots = [original.public.account_root_dir.clone(), case.join("b/root"), case.join("c/root")];
    prove_prepared_pair(actors, slots, kind, roots.clone()).await?;
    let previous_cards = if ordinary_delivery {
        Some(carriers::prepare_existing_room_contacts(actors, slots, roots).await?)
    } else { None };
    let (room, old_leaf, current) = actors.handles[0]
        .call(|owner| {
            let rows = owner.repository.group_records()?;
            let [record] = rows.as_slice() else {
                anyhow::bail!("Expected one prepared group")
            };
            let local = record.local.as_ref().context("Missing old Creator leaf")?;
            Ok((record.id(), local.data.id, record.head))
        })
        .await?;
    let mut scopes = Vec::new();
    for participant in &actors.handles {
        scopes.push(
            participant
                .call(move |owner| {
                    let record = owner
                        .repository
                        .group_record(room)?
                        .context("Missing prepared room")?;
                    let local = record.local.context("Missing prepared local leaf")?;
                    let pinned = owner
                        .repository
                        .room_recovery_current_policy(room)?
                        .context("Missing prepared policy")?;
                    Ok(db::RecoveryScope::Room {
                        room,
                        leaf: local.data.id,
                        revision: pinned.policy.data.revision,
                    })
                })
                .await?,
        );
    }
    let text = "Exact room original stored before the old creator stopped";
    let event = actors.handles[0]
        .call(move |owner| send_room_fixture_original(owner, kind, room, current, [236; 16], [238; 32], text))
        .await?;
    for node in [1, 2] {
        wait_room_message(&actors.handles[node], room, event).await?;
    }
    let complete_last = if complete_prefix {
        ensure!(kind == Kind::Channel);
        let mut last = event;
        for position in 2..=kilogram_protocol::channels_v1::EPOCH_PUBLICATIONS {
            let request = [position as u8; 16];
            let stamp = [position as u8; 32];
            let body = format!("Authentic prior publication {position}");
            last = actors.handles[0].call(move |owner| {
                send_room_fixture_original(owner, kind, room, current, request, stamp, &body)
            }).await?;
            for node in [1, 2] { wait_room_message(&actors.handles[node], room, last).await?; }
        }
        actors.handles[2].call(move |owner| {
            let epoch = owner.repository.channel_epoch(room, current)?;
            ensure!(epoch.positions.len() == kilogram_protocol::channels_v1::EPOCH_PUBLICATIONS);
            ensure!(epoch.positions.last().is_some_and(|row| row.event == last));
            ensure!(epoch.skipped.is_empty() && epoch.prefix.is_none() && epoch.waiting_decision.is_none());
            Ok(())
        }).await?;
        Some(last)
    } else { None };
    close_room_transport(actors, 2).await?;
    let missing = if kind == Kind::Channel && !complete_prefix {
        let event = actors.handles[0].call(move |owner| {
            send_room_fixture_original(owner, kind, room, current, [237; 16], [239; 32], "Synthetic suffix sent while the reader is offline")
        }).await?;
        wait_room_message(&actors.handles[1], room, event).await?;
        ensure!(actors.handles[2].call(move |owner| Ok(owner.repository.group_event(room, event)?.is_none())).await?);
        Some(event)
    } else {
        None
    };
    restore_room_profile(actors, 0, original, certificate, secrets, route, room).await?;
    close_room_transport(actors, 1).await?;

    let reserved = (0..5)
        .map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<std::io::Result<Vec<_>>>()?;
    let ports = reserved
        .iter()
        .map(|socket| match socket.local_addr()? {
            SocketAddr::V4(address) => Ok(address),
            _ => anyhow::bail!("Room DHT test requires IPv4"),
        })
        .collect::<Result<Vec<_>>>()?;
    drop(reserved);
    let bootstrap = (0..2)
        .map(|node| {
            mainline::Dht::builder()
                .isolated_loopback(ports[node], &[ports[1 - node]], &ports)
                .server_mode()
                .build()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let (done, stopping) = watch::channel(false);
    let mut workers = JoinSet::new();

    let result = async {
        let mut dials = [None, None, None];
        for node in [0, 1] {
            let (instance, dial) = move_to_fresh_endpoint(actors, node, route).await?;
            dials[node] = Some(dial);
            let owner = actors.handles[node].clone();
            let scope = scopes[node];
            let mode = owner.call(move |owner| { enable_room_scope(owner, scope)?; Ok(owner.route.clone()) }).await?;
            workers.spawn(account_rendezvous::run_isolated(owner, mode, actors.endpoints[node].clone(), instance,
                stopping.clone(), Topology::Isolated { bind: ports[node + 2], bootstrap: ports[..2].to_vec(), destinations: ports.clone() }));
        }
        take_room_choice(&actors.handles[0], scopes[0], RoomChoice::Find).await?;
        let earlier = if staged_renewal {
            take_room_choice(&actors.handles[1], scopes[1], RoomChoice::StageShort).await?;
            let (request, staged, expires) = actors.handles[1].call(move |owner| {
                let offer = owner.repository.observed_room_creator_offer(room)?.context("Exact original room offer")?;
                let stage = owner.repository.room_recovery_holder_stage(room, offer.selected.request)?.context("Exact original room stage")?;
                Ok((offer.selected.request, stage.stage.clone(), stage.expires))
            }).await?;
            // Advance real elapsed time within the short fixture consent, not
            // the Windows clock or the production clock guards.
            wait_for_pair(async || Ok(now()? >= expires)).await?;
            actors.handles[1].call({
                let stage = staged.clone();
                move |owner| {
                    owner.recover()?;
                    ensure!(owner.repository.group_record(room)?.context("Before renewal")?.head == current);
                    ensure!(owner.repository.latest_room_recovery_commit(room)?.is_none());
                    ensure!(owner.repository.room_recovery_holder_stage(room, request)?.context("Exact stage after expiry/reopen")?.stage == stage);
                    Ok(())
                }
            }).await?;
            take_room_choice(&actors.handles[1], scopes[1], RoomChoice::RenewHolder).await?;
            actors.handles[1].call(move |owner| {
                ensure!(owner.repository.latest_room_recovery_commit(room)?.is_none());
                ensure!(owner.repository.room_candidate_committed(room)?.is_none());
                ensure!(owner.repository.group_record(room)?.context("After holder-only renewal")?.head == current);
                ensure!(owner.repository.room_holder_choice(room)?.is_some());
                Ok(())
            }).await?;
            actors.handles[0].call(move |owner| {
                ensure!(owner.repository.room_candidate_committed(room)?.is_none());
                Ok(())
            }).await?;
            take_room_choice(&actors.handles[0], scopes[0], RoomChoice::RenewCreator).await?;
            Some((request, staged))
        } else {
            take_room_choice(&actors.handles[1], scopes[1], RoomChoice::Stage).await?;
            take_room_choice(&actors.handles[0], scopes[0], RoomChoice::Confirm).await?;
            None
        };
        wait_for_pair(async || actors.handles[0].call(move |owner| Ok(owner.repository.room_candidate_committed(room)?.is_some())).await).await?;
        let (child, successor, request) = actors.handles[1].call(move |owner| {
            owner.recover()?;
            let proof = owner.repository.latest_room_recovery_commit(room)?.context("Missing durable holder decision")?;
            let record = owner.repository.group_record(room)?.context("Missing continued room")?;
            let known = owner.repository.group_event(room, event)?.context("Old received room original lost")?;
            ensure!(!known.waiting && record.head != current && proof.intent.data.old_leaf == old_leaf);
            if let Some((request, stage)) = earlier {
                ensure!(proof.intent.data.request == request && proof.holder_stage == stage);
                println!("ROOM_RECOVERY_RENEWAL expired_original=true only_holder_not_enough=true same_stage=true exact_successor_readback=true");
            }
            Ok((record.head, proof.successor.leaf().data.id, proof.intent.data.request))
        }).await?;
        actors.handles[0].call(move |owner| {
            owner.recover()?;
            let exact = owner.repository.room_candidate_committed(room)?.context("Missing exact creator receipt after reopen")?;
            let record = owner.repository.group_record(room)?.context("Missing same logical room")?;
            ensure!(exact.intent.data.request == request && record.head == child && record.local.is_some_and(|row| row.data.id == successor));
            ensure!(owner.repository.group_event(room, event)?.is_none(), "Unexpected backup history imported");
            Ok(())
        }).await?;
        println!("ROOM_RECOVERY_CREATOR actual_v2_restore=true old_owner_joined=true new_endpoints=true exact_holder_commit=true creator_reopen=true");

        let window_head = if expired_window {
            ensure!(kind == Kind::Channel && missing.is_some());
            // Exercise the real retention ring without generating thousands
            // of chat texts. Signed empty MLS epoch transitions are delivered
            // directly to the real holder ingest path. Nothing is given to C.
            let mut head = child;
            for _ in 0..65 {
                let (publisher, next, packets) = actors.handles[0].call(move |owner| {
                    owner.fixture_rotate_empty_recovery_channel(room, head)
                }).await?;
                actors.handles[1].call(move |owner| {
                    owner.fixture_apply_empty_recovery_channel(room, head, next, publisher, packets)
                }).await?;
                head = next;
            }
            for node in [0, 1] {
                actors.handles[node].call(move |owner| {
                    owner.recover()?;
                    let record = owner.repository.group_record(room)?.context("Current channel window")?;
                    ensure!(record.head == head && record.transitions.len() == 64
                        && record.transitions.first().is_some_and(|row| row.0.epoch > child.epoch));
                    Ok(())
                }).await?;
            }
            println!("ROOM_RECOVERY_RESUME controlled_empty_rotations=65 verified_window=64 reader_disconnected=true");
            Some(head)
        } else { None };

        let (instance, dial) = move_to_fresh_endpoint(actors, 2, route).await?;
        dials[2] = Some(dial);
        let owner = actors.handles[2].clone();
        let scope = scopes[2];
        let mode = owner.call(move |owner| { owner.recover()?; enable_room_scope(owner, scope)?; Ok(owner.route.clone()) }).await?;
        workers.spawn(account_rendezvous::run_isolated(owner, mode, actors.endpoints[2].clone(), instance,
            stopping.clone(), Topology::Isolated { bind: ports[4], bootstrap: ports[..2].to_vec(), destinations: ports.clone() }));
        if let Some(parent) = window_head {
            let missing = missing.context("Missing old publication fixture")?;
            let root = actors._dir.path().join("c/root");
            let (old_reader, saved) = actors.handles[2].call(move |owner| {
                owner.recovery_root_dir.get_or_insert(root);
                let old = owner.repository.group_record(room)?.context("Retained room")?;
                let epoch = owner.repository.channel_epoch(room, current)?;
                let last = epoch.positions.last().context("Exact readable prefix")?;
                ensure!(old.head == current && last.event == event && epoch.skipped.is_empty());
                ensure!(owner.repository.group_event(room, missing)?.is_none());
                Ok((old.local.context("Continuing reader")?.data.id, last.sequence))
            }).await?;
            for (node, choice) in [(2, RoomChoice::ResumeReaderRequest(saved)), (1, RoomChoice::ResumeHolderOffer(saved)),
                (0, RoomChoice::ResumePublisherStage(saved)), (1, RoomChoice::ResumeHolderConfirm(saved)),
                (2, RoomChoice::ResumeReaderConfirm(saved))] {
                take_room_choice(&actors.handles[node], scopes[node], choice).await?;
            }
            wait_for_pair(async || actors.handles[2].call(move |owner| {
                Ok(owner.repository.resumed_reader_boundary(room)?.is_some())
            }).await).await?;
            let (receipt, new_leaf) = actors.handles[1].call(move |owner| {
                owner.recover()?;
                let known = owner.repository.room_resume_holder_receipt(room, old_reader)?.context("Exact holder result")?;
                let record = owner.repository.group_record(room)?.context("Holder channel after reopen")?;
                ensure!(known.envelope.checkpoints[0].data.parent == parent);
                ensure!(record.head == known.envelope.publisher_stage.data.head);
                let next_leaf = known.envelope.offer.successor.leaf().data.id;
                ensure!(record.roster.iter().any(|row| row.data.id == next_leaf)
                    && !record.roster.iter().any(|row| row.data.id == old_reader));
                Ok((known.receipt, next_leaf))
            }).await?;
            let selected = receipt.committed.data.request;
            let final_head = receipt.confirmations[0].data.head;
            let target = scopes[0];
            actors.handles[0].call(move |owner| {
                owner.recover()?;
                let work = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
                let version = owner.repository.recovery_settings()?.generation;
                let before = owner.repository.generation();
                ensure!(owner.read_publisher_resume_receipt(target, version, old_reader, selected, &work.0)? == receipt);
                ensure!(owner.repository.generation() == before);
                Ok(())
            }).await?;
            for node in [1, 2] {
                let expected = slots[node].clone();
                actors.handles[node].call(move |owner| {
                    owner.recover()?;
                    same_direct_slots(owner, &expected)?;
                    let unchanged = owner.repository.group_event(room, event)?.context("Old exact original after resume")?;
                    ensure!(!unchanged.waiting);
                    let record = owner.repository.group_record(room)?.context("Same ChannelId after resume")?;
                    ensure!(record.head == final_head && record.creator_history.transition_to(child).is_some());
                    if node == 2 {
                        let boundary = owner.repository.resumed_reader_boundary(room)?.context("Exact reader boundary")?;
                        let reader = record.local.as_ref().context("New reader leaf")?;
                        ensure!(boundary.request == selected && boundary.previous == current && boundary.child == final_head
                            && boundary.last_saved.is_some_and(|point| point.event == event)
                            && reader.data.id == new_leaf && reader.data.peer != record.creator());
                        ensure!(owner.repository.group_event(room, missing)?.is_none()
                            && owner.repository.channel_epoch(room, current)?.skipped.is_empty());
                    }
                    Ok(())
                }).await?;
            }
            println!("ROOM_RECOVERY_RESUME same_channel=true retired_old_window=true changed_reader_endpoint=true new_reader_leaf=true exact_durable_receipt=true old_original_retained=true no_fake_skip=true holder_reader_no_direct=true");
            let cards = previous_cards.context("Both exact prior Direct cards before expired-window return")?;
            for (index, direct) in cards.into_iter().enumerate() {
                let node = index + 1;
                let local = dials[0].as_ref().context("Own dial budget")?;
                let retained = dials[node].as_ref().context("Retained dial budget")?;
                carriers::continue_existing_direct(actors, [0, node], direct, [local, retained]).await?;
                carriers::bind_resumed_room_carrier(actors, room, final_head, [0, node], direct).await?;
                println!("ROOM_RECOVERY_RESUME_REBIND exact_previous_direct=true same_room=true node={node}");
            }
            carriers::verify_resumed_room_original(actors, room, final_head, kind, 0, [1, 2]).await?;
            for (node, expected) in slots.iter().cloned().enumerate() {
                actors.handles[node].call(move |owner| same_direct_slots(owner, &expected)).await?;
            }
            return Ok(());
        }
        if let Some(missing) = missing {
            wait_for_pair(async || actors.handles[2].call(move |owner| {
                Ok(owner.repository.room_observed_reader_decision(room)?.is_some())
            }).await).await?;
            let saved = actors.handles[2].call(move |owner| {
                ensure!(owner.repository.room_reader_boundary(room)?.is_none());
                ensure!(owner.repository.group_record(room)?.context("Old reader room")?.head == current);
                ensure!(owner.repository.group_event(room, missing)?.is_none());
                let epoch = owner.repository.channel_epoch(room, current)?;
                let last = epoch.positions.last().context("Exact readable prefix")?;
                ensure!(last.event == event && epoch.skipped.is_empty());
                Ok(last.sequence)
            }).await?;
            for (node, choice) in [(2, RoomChoice::RequestCut(saved)), (1, RoomChoice::EndorseCut(saved)), (0, RoomChoice::EndorseCut(saved))] {
                take_room_choice(&actors.handles[node], scopes[node], choice).await?;
            }
        }
        wait_for_pair(async || actors.handles[2].call(move |owner| Ok(owner.repository.room_reader_boundary(room)?.is_some_and(|value| value.child == child && value.request == request))).await).await?;
        for node in [1, 2] {
            let expected = slots[node].clone();
            actors.handles[node].call(move |owner| {
                owner.recover()?;
                same_direct_slots(owner, &expected)?;
                let record = owner.repository.group_record(room)?.context("Missing same room after reopen")?;
                ensure!(record.head == child && record.roster.iter().any(|row| row.data.id == successor));
                let sealed = owner.repository.group_secrets(room)?.context("Persisted room after a new repository open")?;
                crate::ordered_dialog::runtime2::groups_mls::WorkingMls::restore(room, &sealed)
                    .context("Ordinary MLS provider read after creator recovery")?;
                ensure!(owner.repository.group_event(room, event)?.is_some_and(|known| !known.waiting));
                Ok(())
            }).await?;
        }
        if let Some(missing) = missing {
            actors.handles[1].call(move |owner| {
                let revision = owner.repository.generation();
                ensure!(send_room_fixture_original(owner, kind, room, child, [240; 16], [241; 32], "Holder has no publisher right").is_err());
                ensure!(owner.repository.generation() == revision && owner.repository.group_request(room, [240; 16])?.is_none());
                Ok(())
            }).await?;
            actors.handles[2].call(move |owner| {
                let boundary = owner.repository.room_reader_boundary(room)?.context("Reader boundary after reopen")?;
                let gap = boundary.cut.context("Exact approved cut after reopen")?;
                ensure!(boundary.request == request && boundary.previous == current && boundary.child == child);
                ensure!(gap.own.data == gap.current && gap.holder.data == gap.current && gap.successor.data == gap.current);
                ensure!(gap.current.cursor.is_some_and(|point| point.event == event));
                let old = owner.repository.channel_epoch(room, current)?;
                ensure!(old.skipped.is_empty() && old.positions.last().is_some_and(|row| row.event == event));
                ensure!(owner.repository.group_event(room, missing)?.is_none());
                Ok(())
            }).await?;
            println!("ROOM_RECOVERY_CHANNEL_GAP held_on_old_head=true three_exact_votes=true retained_prefix=true no_fabricated_publication_or_skip=true reopened=true");
        }
        println!("ROOM_RECOVERY_CONTINUING_MEMBER kind={kind:?} initially_offline=true changed_endpoint=true same_room_and_exact_decision=true no_reader_pair_direct=true retained_original=true");
        if let Some(last) = complete_last {
            actors.handles[2].call(move |owner| {
                let receipt = owner.repository.room_reader_boundary(room)?.context("Complete reader prefix result")?;
                ensure!(receipt.previous == current && receipt.child == child && receipt.request == request && receipt.cut.is_none());
                let old = owner.repository.channel_epoch(room, current)?;
                ensure!(old.positions.len() == kilogram_protocol::channels_v1::EPOCH_PUBLICATIONS
                    && old.skipped.is_empty() && old.positions.last().is_some_and(|row| row.event == last));
                Ok(())
            }).await?;
            println!("ROOM_RECOVERY_CHANNEL_COMPLETE max_positions=64 complete_without_cut=true retained_last_original=true");
        }
        if let Some(cards) = previous_cards {
            for (index, direct) in cards.into_iter().enumerate() {
                let node = index + 1;
                let local = dials[0].as_ref().context("Own dial budget")?;
                let retained = dials[node].as_ref().context("Retained dial budget")?;
                carriers::continue_existing_direct(actors, [0, node], direct, [local, retained]).await?;
                carriers::bind_resumed_room_carrier(actors, room, child, [0, node], direct).await?;
                println!("ROOM_RECOVERY_REBIND exact_previous_direct=true same_room=true node={node}");
            }
            carriers::verify_resumed_room_original(actors, room, child, kind, 0, [1, 2]).await?;
            for (node, expected) in slots.iter().cloned().enumerate() {
                actors.handles[node].call(move |owner| same_direct_slots(owner, &expected)).await?;
            }
        }
        Ok::<(), anyhow::Error>(())
    }.await;
    done.send_replace(true);
    while let Some(join) = workers.join_next().await {
        join??;
    }
    drop(bootstrap);
    result
}

#[test]
fn scoped_recovery_listener_accepts_while_prior_lanes_need_admission() -> Result<()> {
    std::thread::Builder::new()
        .name("recovery-inbound-reservation".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let OnlineScoped { mut actors, slots, .. } =
                        online_scoped_accounts_features(false, false, true, true, true).await?;
                    let result = prove_recovery_inbound_reservation(&mut actors, &slots).await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Recovery admission fixture panicked"))?
}

async fn prove_recovery_inbound_reservation(actors: &mut Accounts, slots: &[Vec<u8>]) -> Result<()> {
    let first = slots[0][0];
    let role_a = actors.handles[0]
        .call(move |owner| Ok(owner.snapshot(first)?.head.role))
        .await?;
    ensure!(role_a <= 1);
    let dialer = usize::from(role_a);
    let retired = 1 - dialer;
    let lanes = slots[dialer].clone();
    ensure!(lanes.len() == 2);
    actors.handles[dialer]
        .call({
            let lanes = lanes.clone();
            move |owner| {
                for lane in lanes {
                    let snapshot = owner.snapshot(lane)?;
                    ensure!(snapshot.head.role == 0 && snapshot.spec.peer_locator.is_some());
                }
                Ok(())
            }
        })
        .await?;

    // Keep an independent loopback port silent. The closed Iroh endpoint
    // may still own its original socket until the account drops all clones.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").context("Reserve silent fixture socket")?;
    let retired_address = iroh::EndpointAddr::new(actors.endpoints[retired].id())
        .with_ip_addr(silent.local_addr()?);
    let retired_lanes = slots[retired].clone();
    let locators = actors.handles[retired].call(move |owner| {
        retired_lanes.into_iter().map(|lane| owner.rotate_locator(lane, [17; 32], &retired_address))
            .collect::<Result<Vec<_>>>()
    }).await?;
    close_room_transport(actors, retired).await?;
    close_room_transport(actors, dialer).await?;
    actors.handles[dialer].call({
        let lanes = lanes.clone();
        move |owner| {
            for (lane, locator) in lanes.into_iter().zip(locators) {
                owner.import_locator(lane, locator)?;
            }
            Ok(())
        }
    }).await?;
    let route = transport::RouteConfig2 {
        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
        bind: Some("127.0.0.1:0".parse()?),
        relay: None,
    };
    let (_, budget) = move_to_fresh_endpoint(actors, dialer, &route).await?;
    let budget = budget.reserve_incoming_handshake();
    for lane in lanes {
        crate::ordered_dialog::runtime2::runtime::spawn_manual(
            &mut actors.tasks[dialer],
            &actors.handles[dialer],
            &actors.endpoints[dialer],
            lane,
            &budget,
            actors.stops[dialer].subscribe(),
        );
    }
    let resources = &actors.resources[dialer];
    ready("Prior outgoing admission in progress", async || {
        Ok(resources.snapshot()["handshakes"] == 1)
    }).await?;
    let incoming = tokio::time::timeout(
        Duration::from_secs(3),
        actors.endpoints[2].connect(
            actors.endpoints[dialer].addr(),
            kilogram_protocol::recovery_direct_v1::ALPN,
        ),
    ).await??;
    ensure!(incoming.alpn() == kilogram_protocol::recovery_direct_v1::ALPN);
    ensure!(resources.snapshot()["handshake_limit"] == 2);
    ensure!(resources.snapshot()["connections"] == 2);
    incoming.close(0u32.into(), b"fixture closed before recovery admission");
    drop(incoming);
    ready("Recovery listener released its connection independently", async || {
        Ok(resources.snapshot()["connections"] == 1 && resources.snapshot()["handshakes"] == 1)
    }).await?;
    println!("RECOVERY_INBOUND_RESERVATION prior_lanes=2 stale_outgoing=true recovery_tls=true shared_handshake_limit=2");
    Ok(())
}

#[path = "scoped_runtime_lost_room_member_tests.rs"]
mod lost_ordinary;
