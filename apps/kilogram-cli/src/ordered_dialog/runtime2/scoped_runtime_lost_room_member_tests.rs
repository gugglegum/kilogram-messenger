use super::*;
use db::groups::Phase;
use group::Delivery;

#[test]
fn scoped_group_returns_lost_member_through_living_holder() -> Result<()> {
    restored_ordinary_member(Kind::Group)
}

#[test]
fn scoped_channel_returns_lost_reader_without_a_publisher_grant() -> Result<()> {
    restored_ordinary_member(Kind::Channel)
}

fn restored_ordinary_member(kind: Kind) -> Result<()> {
    std::thread::Builder::new()
        .name("room-return-ordinary-member".into())
        .stack_size(12 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let disposable = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../.tmp/usable-peer-chat").canonicalize()?;
                    let dir = tempfile::Builder::new().prefix("gui-public-returned-ordinary-member-").tempdir_in(disposable)?;
                    let case = dir.path().canonicalize()?;
                    let a = case.join("a");
                    let b = case.join("b");
                    let c = case.join("c");
                    for home in [&a, &b, &c] { std::fs::create_dir(home)?; }
                    let route = transport::RouteConfig2 {
                        policy: kilogram_transport_iroh::RoutePolicy::DirectOnly,
                        bind: Some("127.0.0.1:0".parse()?), relay: None,
                    };
                    let workspace = c.join("account-fixture");
                    std::fs::create_dir(&workspace)?;
                    let root_dir = workspace.join("account-root");
                    let state = workspace.join("device");
                    let (root, phrase) = AccountRootState::create_recoverable(&root_dir)?;
                    let member = account_with_root(state.clone(), 13, &route, root)?;
                    let certificate = member.certificate.clone();
                    member.root.publish_device_list(std::slice::from_ref(&certificate))?;
                    let public = AccountBootstrapPublic {
                        account_id: member.root.account_id(), device_id: member.owner.device().device_id(),
                        claim: hex(&[13; 32]), account_root_dir: root_dir.clone(), state_dir: state,
                        credential_file: workspace.join("public/credential.bin"),
                        certificate_file: workspace.join("public/device-certificate.cert"),
                        authority_file: workspace.join("public/authority.snapshot"),
                        device_list_file: workspace.join("public/device-list.snapshot"),
                        receipt_file: workspace.join("bootstrap-ready.json"),
                        root_key_protection: member.root.key_protection().as_str().into(),
                        workspace_dir: workspace,
                    };
                    let original = Profile3Document {
                        version: 3, profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
                        ipc_file: c.join("account-connection/ipc.json"), locator_directory: c.join("account-connection/locators"),
                        home: c, public, route: ProfileRoute2 {
                            policy: ProfileRoutePolicy2::DirectOnly, bind: route.bind, relay: None, lan_peer_ipv4: None,
                        },
                    };
                    original.validate().context("Recoverable former member's original profile")?;
                    let secrets = Secrets { words: Zeroizing::new(phrase.expose_secret().to_owned()),
                        password: Zeroizing::new("disposable ordinary member fixture password".into()) };
                    let publisher = account(&a, 11, &route)?;
                    let holder = account(&b, 12, &route)?;
                    let (OnlineScoped { mut actors, slots, .. }, [issuer_dial, ..]) = online_scoped_fixture_with_accounts(
                        dir, route.clone(), [publisher, holder, member], false, true, true, true, true,
                        FixtureAdmission::ReserveForRecovery,
                    ).await?;
                    let result = prove_returned_member(&mut actors, &slots, &original, &certificate, &secrets,
                        &route, kind, [a.join("root"), b.join("root"), root_dir], &issuer_dial).await;
                    let cleanup = actors.close().await;
                    result.and(cleanup)
                })
        })?.join().map_err(|_| anyhow::anyhow!("Native ordinary returned-member fixture panicked"))?
}

#[derive(Clone, Copy)]
enum MemberChoice { Reserve, Stage, Confirm }

async fn choose_member(owner: &Handle2, scope: db::RecoveryScope, choice: MemberChoice) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(150);
    loop {
        if owner.call(move |owner| {
            let view = owner.discovery_settings_view()?;
            let Some(displayed) = view.room_replacements.into_iter().filter(|row| row.scope == scope)
                .find_map(|row| match (choice, row.choice) {
                    (MemberChoice::Reserve, Some(RoomReplacementChoice::ReserveMember { displayed }))
                    | (MemberChoice::Stage, Some(RoomReplacementChoice::StageMemberIssuer { displayed, .. }))
                    | (MemberChoice::Confirm, Some(RoomReplacementChoice::ConfirmReturnedMember { displayed })) => Some(displayed),
                    _ => None,
                }) else { return Ok(false); };
            let displayed = parse_id(&displayed)?;
            let action = shared_admin::random()?;
            let turn = crate::ordered_dialog::runtime2::recovery_readout::StreamTurn::bounded();
            match choice {
                MemberChoice::Reserve => owner.reserve_lost_member_keys(scope, view.generation, displayed, action, &turn.0)?,
                MemberChoice::Stage => owner.approve_observed_lost_member(scope, view.generation, displayed, action, &turn.0)?,
                MemberChoice::Confirm => owner.approve_observed_lost_member_welcome(scope, view.generation, displayed, action, &turn.0)?,
            };
            Ok(true)
        }).await? { return Ok(()); }
        ensure!(Instant::now() < deadline, "Expected exact displayed ordinary member choice");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn prove_returned_member(
    actors: &mut Accounts, slots: &[Vec<u8>], original: &Profile3Document,
    certificate: &DeviceCertificate, secrets: &Secrets, route: &transport::RouteConfig2,
    kind: Kind, roots: [std::path::PathBuf; 3], issuer_dial: &DialBudget,
) -> Result<()> {
    use kilogram_transport_iroh::recovery_discovery::Topology;
    use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

    let PreparedFixtureRoom { room, head, holder, member } =
        prove_prepared_pair(actors, slots, kind, roots.clone()).await
            .context("Prepare the existing room through the ordinary invitations and migration")?;
    let prior = carriers::prepare_existing_room_contacts(actors, slots, roots).await
        .context("Prepare the previous Direct cards")?;
    let mut scopes = Vec::new();
    for (node, owner) in actors.handles.iter().enumerate() {
        scopes.push(owner.call(move |owner| {
            let row = owner.repository.group_record(room)?.context("Current room")?;
            let leaf = row.local.context("Current local leaf")?.data.id;
            ensure!([leaf == holder, leaf == member] == [node == 1, node == 2]);
            let policy = owner.repository.room_recovery_current_policy(room)?.context("Current room policy")?;
            Ok(db::RecoveryScope::Room { room, leaf, revision: policy.policy.data.revision })
        }).await?);
    }
    let old_text = "Ordinary member return keeps this original on the surviving room";
    let old_event = actors.handles[0].call(move |owner| {
        send_room_fixture_original(owner, kind, room, head, [215; 16], [215; 32], old_text)
    }).await?;
    wait_room_message(&actors.handles[1], room, old_event).await?;
    wait_room_message(&actors.handles[2], room, old_event).await?;
    let (old_file, holder_copy) = if kind == Kind::Group {
        let (event, object) = retained_file_before_member_loss(actors, room, head).await
            .context("Retain the original room file at the continuing holder")?;
        (Some(event), Some(object))
    } else {
        (None, None)
    };
    restore_room_profile(actors, 2, original, certificate, secrets, route, room).await
        .context("Restore the former ordinary participant into a clean profile")?;

    let reservations = (0..5).map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)))
        .collect::<std::io::Result<Vec<_>>>()?;
    let ports = reservations.iter().map(|socket| match socket.local_addr()? {
        SocketAddr::V4(address) => Ok(address),
        _ => anyhow::bail!("Room DHT fixture requires IPv4"),
    }).collect::<Result<Vec<_>>>()?;
    drop(reservations);
    let bootstrap = (0..2).map(|node| mainline::Dht::builder()
        .isolated_loopback(ports[node], &[ports[1 - node]], &ports).server_mode().build())
        .collect::<std::io::Result<Vec<_>>>()?;
    let (fresh, member_dial) = move_to_fresh_endpoint(actors, 2, route).await?;
    let member_dial = member_dial.reserve_incoming_handshake();
    let (done, stopping) = watch::channel(false);
    let mut workers = JoinSet::new();

    let result = async {
        for (node, scope) in scopes.iter().copied().enumerate() {
            let owner = actors.handles[node].clone();
            let (mode, endpoint) = owner.call(move |owner| {
                enable_room_scope(owner, scope)?;
                Ok((owner.route.clone(), owner.endpoint.as_ref().context("Own endpoint")?.0))
            }).await?;
            ensure!(node != 2 || endpoint == fresh);
            workers.spawn(account_rendezvous::run_isolated(owner, mode, actors.endpoints[node].clone(), endpoint,
                stopping.clone(), Topology::Isolated { bind: ports[node + 2], bootstrap: ports[..2].to_vec(), destinations: ports.clone() }));
        }
        let scope = scopes[2];
        actors.handles[2].call(move |owner| {
            ensure!(owner.repository.group_record(room)?.is_none() && owner.repository.group_event(room, old_event)?.is_none());
            ensure!(owner.repository.restored_room_member(scope)?.is_some() && owner.enabled.is_empty());
            Ok(())
        }).await?;
        choose_member(&actors.handles[2], scopes[2], MemberChoice::Reserve).await
            .context("Reserve the replacement leaf on the restored profile")?;
        choose_member(&actors.handles[0], scopes[0], MemberChoice::Stage).await
            .context("Approve the replacement at the living issuer")?;
        let withheld = if kind == Kind::Group {
            Some(crate::ordered_dialog::runtime2::room_member_result_stream::hold_member_result(room)?)
        } else {
            None
        };
        choose_member(&actors.handles[2], scopes[2], MemberChoice::Confirm).await
            .context("Confirm the exact replacement on the restored profile")?;
        let committed_head = if let Some(withheld) = withheld {
            let mut initial_result = None;
            wait_for_pair(async || {
                initial_result = actors.handles[0].call(move |owner| {
                    let current = owner.repository.group_record(room)?.context("Issuer room")?;
                    Ok((current.head != head).then_some(current.head))
                }).await?;
                Ok(initial_result.is_some())
            }).await.context("Commit at the issuer while the exact successful reply is withheld")?;
            actors.handles[2].call(move |owner| {
                owner.recover()?;
                ensure!(owner.repository.group_record(room)?.is_none()
                    && owner.repository.room_lost_member_confirmation(scope)?.is_some()
                    && owner.repository.room_lost_member_active_result(scope)?.is_none());
                Ok(())
            }).await?;
            println!("RETURNED_ROOM_MEMBER issuer_committed=true result_withheld=true candidate_repository_reopened=true");
            drop(withheld);
            initial_result
        } else {
            None
        };
        wait_for_pair(async || actors.handles[2].call(move |owner| {
            Ok(owner.repository.room_lost_member_active_result(scope)?.is_some_and(|row| row.acknowledged))
        }).await).await.context("Read back and acknowledge the exact returned-member activation")?;
        let (new_head, new_leaf) = actors.handles[2].call(move |owner| {
            owner.recover()?;
            let result = owner.repository.room_lost_member_active_result(scope)?.context("Exact installed receipt after reopen")?;
            let current = owner.repository.group_record(room)?.context("Same room")?;
            let own = current.local.as_ref().context("New scoped leaf")?;
            ensure!(current.phase == Phase::Active && current.head != head && current.roster.len() == 3
                && own.data.id != member && own.data.peer != current.creator() && current.roster.contains(own)
                && result.receipt.data.successor == own.data.id && result.acknowledged);
            ensure!(owner.repository.group_event(room, old_event)?.is_none());
            if let Some(old_file) = old_file {
                ensure!(owner.repository.group_file(room, old_file)?.is_none());
                ensure!(owner.download_group_file(room, current.head, old_file, None, false).is_err());
                ensure!(owner.repository.group_file_copies()?.iter().all(|copy| copy.scope.group != room));
            }
            if kind == Kind::Channel {
                ensure!(send_room_fixture_original(owner, kind, room, current.head, [216; 16], [216; 32], "Unauthorized reader publication").is_err());
            }
            Ok((current.head, own.data.id))
        }).await?;
        ensure!(committed_head.is_none_or(|head| head == new_head));
        wait_for_pair(async || actors.handles[1].call(move |owner| {
            let retained = owner.repository.group_record(room)?.context("Same retained room")?;
            Ok(retained.phase == Phase::Active && retained.head == new_head
                && retained.roster.iter().any(|row| row.data.id == new_leaf))
        }).await).await.context("Install the new member Head at the continuing holder")?;
        wait_room_message(&actors.handles[1], room, old_event).await?;
        if let Some((old_file, holder_copy)) = old_file.zip(holder_copy) {
            actors.handles[1].call(move |owner| {
                let file = owner.repository.group_file(room, old_file)?.context("Retained old file original")?;
                let known = owner.group_copy(room, holder_copy)?;
                ensure!(file.audience.iter().any(|leaf| leaf.member == member)
                    && file.audience.iter().all(|leaf| leaf.member != new_leaf)
                    && matches!(known.state, db::group_attachments::State::Verified { event, .. } if event == old_file));
                Ok(())
            }).await?;
        }
        println!("RETURNED_ROOM_MEMBER kind={kind:?} old_owner_joined=true exact_member_receipt=true old_original_only_at_survivors=true");

        carriers::continue_existing_direct(actors, [2, 0], [prior[1][1], prior[1][0]], [&member_dial, issuer_dial])
            .await.context("Reopen the previous Direct cards")?;
        carriers::bind_resumed_room_carrier(actors, room, new_head, [0, 2], prior[1])
            .await.context("Confirm the exact current room carrier on both previous Direct cards")?;
        // The surviving creator has authorized carriers to both remote seats.
        // The returning member has no assumed Direct link to the holder.
        let original = actors.handles[0].call(move |owner| {
            send_room_fixture_original(owner, kind, room, new_head, [217; 16], [217; 32], "New exact restored-room original")
        }).await?;
        wait_room_message(&actors.handles[1], room, original).await?;
        wait_room_message(&actors.handles[2], room, original).await?;
        wait_for_pair(async || actors.handles[0].call(move |owner| {
            let state = owner.repository.group_record(room)?.context("Committed sender room")?;
            let row = owner.repository.group_event(room, original)?.context("Exact new sender original")?;
            Ok(!row.deliveries.is_empty() && row.deliveries.iter().all(|(_, result)| *result == Delivery::Stored)
                && !state.debts.iter().any(|debt| debt.event == Some(original)))
        }).await).await.context("Read durable ordinary sender receipts on the new Head")?;
        println!("RETURNED_ROOM_MEMBER new_original={} actual_sender_ack=true original_debt=0", hex(&original));
        Ok(())
    }.await;
    done.send_replace(true);
    while let Some(join) = workers.join_next().await { join??; }
    drop(bootstrap);
    result
}

async fn retained_file_before_member_loss(actors: &Accounts, room: Id, head: group::Head) -> Result<(Id, Id)> {
    // Profile validation uses canonical paths. The ordinary file picker
    // contract accepts a drive path instead of a Windows verbatim prefix.
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2)
        .context("Disposable workspace")?;
    let case = workspace.join(".tmp/usable-peer-chat").join(
        actors._dir.path().file_name().context("Disposable room case")?,
    );
    ensure!(case.canonicalize()? == actors._dir.path(), "Different disposable room case");
    let path = case.join("retained-room-file.bin");
    std::fs::write(&path, b"Disjoint original for the exact prior room audience")?;
    db::attachment_store::ImportSource::open(&path).context("Ordinary room file picker path")?;
    let object = actors.handles[0].call(move |owner| owner.import_group_file(room, head, path)).await?;
    wait_for_pair(async || actors.handles[0].call(move |owner| {
        ensure!(!matches!(owner.file_outcome(object), Some("failed" | "cancelled")),
            "The original room file import stopped before Ready");
        Ok(owner.repository.group_file_copies()?.iter().any(|copy| copy.object == object
            && copy.state == db::group_attachments::State::Ready))
    }).await).await.context("Prepare the old room file on the original sender")?;
    let event = actors.handles[0].call(move |owner| {
        let copy = owner.group_copy(room, object)?;
        owner.send_group_file(db::group_attachments::Intent {
            group: room, head, request: [218; 16], object, revision: copy.revision,
        })
    }).await?;
    wait_room_message(&actors.handles[1], room, event).await?;
    wait_room_message(&actors.handles[2], room, event).await?;
    actors.handles[1].call(move |owner| owner.download_group_file(room, head, event, None, false)).await?;
    println!("RETURNED_ROOM_MEMBER original_file_committed=true both_prior_readers=true holder_download_requested=true");
    let mut verified = None;
    wait_for_pair(async || {
        verified = actors.handles[1].call(move |owner| {
            Ok(owner.repository.group_file_copies()?.into_iter().find(|copy| copy.scope.group == room
                && matches!(copy.state, db::group_attachments::State::Verified { event: saved, .. } if saved == event))
                .map(|copy| copy.object))
        }).await?;
        Ok(verified.is_some())
    }).await.context("Verify the continuing holder's exact file copy before loss")?;
    Ok((event, verified.context("The continuing holder's exact file copy")?))
}
