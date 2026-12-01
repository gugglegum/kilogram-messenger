use super::super::consent::tests::{cli, pair_in, repository, run_isolated, selected};
use super::*;

#[test]
fn usable_peer_relay_diagnostic_selection_preserves_ordinary_modes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut nodes = pair_in(temp.path(), "relay-selection-")?;
    let setup = &mut nodes[0];
    let relay = "https://relay.example/";
    select_internet_relay_only_for_diagnostics(setup, relay)?;
    let strict = setup.record.connection.as_ref().context("state")?;
    strict.validate()?;
    ensure!(strict.diagnostic_relay_only && strict.internet_relay.as_deref() == Some(relay));
    let encoded = serde_json::to_value(strict)?;
    ensure!(encoded["diagnostic_relay_only"] == true);
    let profile = expected_profile(&setup.record, &setup.home.join("connection"))?;
    ensure!(profile.route.policy == ProfileRoutePolicy2::RelayOnly && profile.route.bind.is_none());
    let before = setup.record.clone();
    for bad in ["http://127.0.0.1/", "https://user@relay.example/", "not-a-url"] {
        ensure!(select_internet_relay_only_for_diagnostics(setup, bad).is_err());
        ensure!(setup.record == before, "invalid diagnostic selection mutated saved state");
    }
    select_internet(setup, relay)?;
    let ordinary = setup.record.connection.as_ref().context("state")?;
    ordinary.validate()?;
    ensure!(!ordinary.diagnostic_relay_only && serde_json::to_value(ordinary)?.get("diagnostic_relay_only").is_none());
    let old: State = serde_json::from_value(serde_json::to_value(ordinary)?)?;
    ensure!(!old.diagnostic_relay_only);
    let profile = expected_profile(&setup.record, &setup.home.join("connection"))?;
    ensure!(profile.route.policy == ProfileRoutePolicy2::Auto && profile.route.bind == Some("0.0.0.0:0".parse()?));
    select_internet_relay_only_for_diagnostics(setup, relay)?;
    select_route(setup, None)?;
    let local = setup.record.connection.as_ref().context("state")?;
    local.validate()?;
    ensure!(local.internet_relay.is_none() && !local.diagnostic_relay_only);
    let profile = expected_profile(&setup.record, &setup.home.join("connection"))?;
    ensure!(profile.route.policy == ProfileRoutePolicy2::DirectOnly && profile.route.bind == Some("127.0.0.1:0".parse()?));
    let mut bad = local.clone();
    bad.diagnostic_relay_only = true;
    ensure!(bad.validate().is_err());
    Ok(())
}

#[test]
fn usable_peer_owned_setup_never_releases_lock_during_transfer() -> Result<()> {
    let temp=tempfile::tempdir()?;
    let home=temp.path().join("profile");
    let setup=Setup::begin_terminal(&home).map_err(|e|anyhow::anyhow!("{e:?}"))?;
    let guard=setup.retain_ownership();
    let chat=crate::chat::Chat::from_owned_setup(setup,cli());
    ensure!(Setup::open_terminal(&home).is_err());
    ensure!(Setup::open(&home).is_err(),"legacy opener entered transferred profile");
    drop(chat);
    ensure!(matches!(Setup::open_terminal(&home),Err(model::SetupAccessError::Locked)));
    ensure!(Setup::open(&home).is_err(),"owner failure released frontend ownership");
    drop(guard);
    let _=Setup::open_terminal(&home).map_err(|e|anyhow::anyhow!("{e:?}"))?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn usable_peer_actual_locator_retention_valid_invalid_churn() -> Result<()> {
    use kilogram_protocol::ordered_dialog_v2::ParsedRuntimeLocator2;
    let root=tempfile::tempdir()?;
    let mut nodes=ready_pair_at(root.path(),"bounded-",false)?;
    let signal=Arc::new(AtomicBool::new(false));
    let signer={let mut repo=repository(&nodes[1])?;kilogram_identity::DeviceIdentity::from_secret_bytes(*repo.owner_material()?.signing)};
    let mut sessions=[Session::start(&mut nodes[0],&cli(),signal.clone(),false,&Cleanup::default())?,Session::start(&mut nodes[1],&cli(),signal.clone(),false,&Cleanup::default())?];
    let result=(||->Result<()> {
        let exported=sessions[1].export(&nodes[1],&signal)?;
        let original:serde_json::Value=serde_json::from_slice(&model::read(&exported,locator_artifact::CAP)?)?;
        for n in 1..=16u64 {
            let mut value=original.clone();
            for slot in 0..2 {
                let blob=artifact::unhex(value["locators"][slot].as_str().context("locator")?,8192)?;
                let mut fields=ParsedRuntimeLocator2::parse(&blob)?.fields().clone();
                fields.revision+=n;
                value["locators"][slot]=artifact::hex(ParsedRuntimeLocator2::sign(fields,&signer)?.raw()).into();
            }
            let mut stage=tempfile::NamedTempFile::new_in(directory(&nodes[0])?)?;
            std::io::Write::write_all(&mut stage,&serde_json::to_vec(&value)?)?;
            let report=sessions[0].locator(&mut nodes[0],LocatorCommand::ImportLatest(stage.path().into()),&signal,None).map_err(anyhow::Error::msg)?;
            ensure!(report.state==LocatorState::Imported,"valid churn not imported");
            drop(stage);
            let accepted=nodes[0].record.connection.clone();
            for bad in [format!("{{\"invalid\":{n}}}").into_bytes(),serde_json::to_vec(&{let mut v=value.clone();v["invitation"]="00".repeat(32).into();v})?] {
                let mut rejected=tempfile::NamedTempFile::new_in(directory(&nodes[0])?)?;
                std::io::Write::write_all(&mut rejected,&bad)?;
                ensure!(sessions[0].locator(&mut nodes[0],LocatorCommand::ImportLatest(rejected.path().into()),&signal,None).is_err());
                ensure!(nodes[0].record.connection==accepted,"invalid bundle changed accepted route");
            }
            let retained=fs::read_dir(directory(&nodes[0])?)?.filter_map(|e|e.ok()).filter(|e|e.file_name().to_string_lossy().starts_with("peer-")).count();
            ensure!(retained==1,"retained files grew: {retained}");
        }
        println!("USABLE_PEER_LOCATOR_CHURN_PASS valid=16 invalid=32 retained=1 rejected_route_preserved=true");
        Ok(())
    })();
    let stops=sessions.iter_mut().map(|s|s.finish(&Cleanup::default())).collect::<Vec<_>>();
    for stop in stops {ensure!(stop.graceful && stop.reaped && stop.eof && !stop.forced,"native churn cleanup failed");}
    result
}

fn ready_pair(name: &str, missing: bool) -> Result<[Setup; 2]> {
    let parent =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/clean-start-cs3-2b/fixtures");
    ready_pair_at(&parent, name, missing)
}
fn ready_pair_at(parent: &Path, name: &str, missing: bool) -> Result<[Setup; 2]> {
    let mut nodes = pair_in(parent, name)?;
    let proposer = consent::role(&nodes[0])?;
    let signer = 1 - proposer;
    run_isolated(&mut nodes, proposer, consent::Action::Propose)?;
    let proposal = selected(&nodes[proposer])?;
    consent::select(&mut nodes[signer], &proposal)?;
    run_isolated(&mut nodes, signer, consent::Action::Cosign)?;
    let final_file = selected(&nodes[signer])?;
    consent::select(&mut nodes[proposer], &final_file)?;
    if !missing {
        for who in 0..2 {
            run_isolated(&mut nodes, who, consent::Action::Import)?;
        }
    }
    Ok(nodes)
}

#[cfg(windows)]
fn await_preparation_failure(work: &mut Work) -> Result<(Setup, anyhow::Error)> {
    let deadline = Instant::now() + Duration::from_secs(160);
    loop {
        if let Some((setup, result)) = work.poll() {
            ensure!(!work.spawned(), "Runtime spawned after failed preparation");
            let error = result
                .err()
                .context("Failed preparation returned success")?;
            return Ok((setup, error));
        }
        ensure!(
            Instant::now() < deadline,
            "Preparation worker did not return"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
#[test]
fn t12d1_pre_spawn_helper_cleanup_keeps_exact_output_and_fences_owners() -> Result<()> {
    use crate::{
        chat::{Chat, Mode},
        helper::HelperError,
    };

    let fixture = tempfile::tempdir()?;
    let [mut left, right] = ready_pair_at(fixture.path(), "pre-spawn-", true)?;
    let exe = cli();
    let live = Arc::new(AtomicBool::new(false));
    let (reference, doc) = prepare_with(
        &mut left,
        &exe,
        live.clone(),
        false,
        PrepareHelpers {
            profile: |exe, args, cancel| {
                helper::public_command(exe, args, cancel)?;
                Err(HelperError::Failed("simulated lost profile acknowledgement after exit").into())
            },
            ..PrepareHelpers::default()
        },
    )?;
    let exact = model::read(&reference, kilogram_runtime_ipc::ordered2::PROFILE_CAP)?;
    let exact_digest = digest(&exact);
    ensure!(Profile2Document::decode(&exact)? == doc);
    ensure!(!left.pre_spawn_cleanup_unconfirmed());
    ensure!(
        left.record
            .connection
            .as_ref()
            .unwrap()
            .profile_digest
            .as_deref()
            == Some(exact_digest.as_str())
    );
    let home = left.home.clone();

    let mut cancelled = Work::start_with_cleanup(
        left,
        exe.clone(),
        true,
        None,
        Arc::new(Cleanup {
            prepare_helpers: Some(PrepareHelpers {
                profile: |exe, args, cancel| {
                    helper::public_command(exe, args, cancel)?;
                    Err(HelperError::Cancelled.into())
                },
                ..PrepareHelpers::default()
            }),
            ..Cleanup::default()
        }),
    )?;
    let (left, error) = await_preparation_failure(&mut cancelled)?;
    ensure!(error.downcast_ref::<HelperError>() == Some(&HelperError::Cancelled));
    ensure!(!left.pre_spawn_cleanup_unconfirmed());
    let state = left.record.connection.as_ref().context("Pending profile")?;
    let cancelled_profile = left
        .home
        .join("connection")
        .join(state.profile.as_ref().context("Profile")?);
    ensure!(
        state.profile_digest.is_none() && model::read(&cancelled_profile, exact.len())? == exact
    );
    ensure!(!doc.ipc_file.exists());
    drop(left);
    drop(cancelled);

    let mut chat = Chat::new(home.clone(), exe.clone());
    let status = chat.connect(Mode::Owner, None)?;
    ensure!(status.contexts == doc.contexts && !status.live_admitted);
    chat.disconnect()?;
    ensure!(!doc.ipc_file.exists());
    let left = Setup::open(&home)?;
    ensure!(
        left.record
            .connection
            .as_ref()
            .unwrap()
            .profile_digest
            .as_deref()
            == Some(exact_digest.as_str())
    );

    let mut lost_cleanup = Work::start_with_cleanup(
        left,
        exe.clone(),
        true,
        None,
        Arc::new(Cleanup {
            prepare_helpers: Some(PrepareHelpers {
                profile: |exe, args, cancel| {
                    helper::public_command(exe, args, cancel.clone())?;
                    // Unconfirmed cleanup takes precedence over simultaneous cancel.
                    cancel.store(true, Ordering::Release);
                    Err(HelperError::CleanupUnconfirmed).context("simulated unknown helper exit")
                },
                ..PrepareHelpers::default()
            }),
            ..Cleanup::default()
        }),
    )?;
    let (blocked, error) = await_preparation_failure(&mut lost_cleanup)?;
    ensure!(error.downcast_ref::<HelperError>() == Some(&HelperError::CleanupUnconfirmed));
    ensure!(blocked.pre_spawn_cleanup_unconfirmed());
    let state = blocked
        .record
        .connection
        .as_ref()
        .context("Pending profile")?;
    let unadopted = home
        .join("connection")
        .join(state.profile.as_ref().context("Profile")?);
    ensure!(state.profile_digest.is_none() && model::read(&unadopted, exact.len())? == exact);
    ensure!(model::read(&reference, exact.len())? == exact && !doc.ipc_file.exists());
    let before = fs::read(home.join("setup.json"))?;
    drop(lost_cleanup); // same Setup object returned to a common caller such as GUI
    let retry = Work::start(blocked, exe.clone(), false, None)
        .err()
        .context("Setup handoff lost fence")?;
    ensure!(retry.downcast_ref::<HelperError>() == Some(&HelperError::CleanupUnconfirmed));
    ensure!(fs::read(home.join("setup.json"))? == before && !doc.ipc_file.exists());

    let home = right.home.clone();
    let before = fs::read(home.join("setup.json"))?;
    let consent_cleanup = Work::start_with_cleanup(
        right,
        exe.clone(),
        false,
        None,
        Arc::new(Cleanup {
            prepare_helpers: Some(PrepareHelpers {
                import: |_, _, _, _| {
                    Err(HelperError::CleanupUnconfirmed)
                        .context("simulated consent helper cleanup error with write failure")
                },
                profile: |_, _, _| panic!("profile helper reached after uncertain consent cleanup"),
            }),
            ..Cleanup::default()
        }),
    )?;
    crate::chat::verify_pre_spawn_cleanup_handoff(home.clone(), exe, consent_cleanup)?;
    ensure!(fs::read(home.join("setup.json"))? == before && !home.join("connection").exists());
    println!(
        "T12D1_PASS exact_ack_recovery=true typed_cancel=true owned_start_stop=true profile_cleanup_blocks_work=true consent_cleanup_blocks_chat=true"
    );
    Ok(())
}

#[cfg(windows)]
#[path = "connection_message_tests.rs"]
mod messages;

#[cfg(windows)]
#[test]
fn t11a_terminal_fixture_and_observer_binding() -> Result<()> {
    use crate::chat::{Chat, Mode};
    let Some(root) = std::env::var_os("KILOGRAM_T11A_FIXTURE_ROOT").map(PathBuf::from) else {
        return Ok(());
    };
    fs::create_dir(&root)?;
    let mut nodes = ready_pair_at(&root, "first-dialog-", false)?;
    let [left, right] = &mut nodes;
    let cleanup = Cleanup::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut sessions = [
        Session::start(left, &cli(), cancel.clone(), false, &cleanup)?,
        Session::start(right, &cli(), cancel.clone(), false, &cleanup)?,
    ];
    exchange(&mut sessions, &mut nodes)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let a = sessions[0].poll(&cancel)?;
        let b = sessions[1].poll(&cancel)?;
        let time = Instant::now();
        let wall = consent::now()?;
        if a.current(time, wall) && b.current(time, wall) {
            break;
        }
        ensure!(time < deadline, "Fresh terminal fixture Active2 deadline");
        thread::sleep(Duration::from_millis(100));
    }
    for (slot, nonce, text) in [
        (0, 1, "first"),
        (0, 2, "Unicode: б\u{1b}"),
        (1, 3, "second dialog"),
    ] {
        SessionSend {
            session: &mut sessions[0],
            cancel: &cancel,
            control: None,
        }
        .send(slot, [nonce; 16], text)?;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut sender = SessionSend {
            session: &mut sessions[0],
            cancel: &cancel,
            control: None,
        };
        if sender.history(0, None, 4)?.items.len() == 2
            && sender.history(1, None, 4)?.items.len() == 1
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Fresh terminal fixture history deadline"
        );
        thread::sleep(Duration::from_millis(100));
    }

    let mut observer = Chat::new(nodes[0].home.clone(), cli());
    let wrong = artifact::hex(&[0; 32]);
    ensure!(
        observer.connect(Mode::Observer, Some(&wrong)).is_err(),
        "Foreign instance accepted"
    );
    let path = &sessions[0].doc.ipc_file;
    let original = model::read(path, 65536)?;
    let foreign = model::read(&sessions[1].doc.ipc_file, 65536)?;
    model::write(path, &foreign, true)?;
    let rejected = observer.connect(Mode::Observer, None).is_err();
    model::write(path, &original, true)?;
    ensure!(rejected, "Foreign descriptor identity accepted");
    let instance = observer.connect(Mode::Observer, None)?.runtime_instance;
    ensure!(
        sessions[0].instance.as_ref() == Some(&instance),
        "Observer attached to a different run"
    );
    let page = observer.history(0, None, 1)?;
    ensure!(
        !page.finished && page.items.len() == 1,
        "First page missing continuation"
    );
    ensure!(
        observer.history(1, Some(page.cursor.clone()), 1).is_err(),
        "Cross-context cursor accepted"
    );
    ensure!(
        observer.history(0, Some(page.cursor), 1)?.finished,
        "Continuation ended early"
    );

    for session in &mut sessions {
        let stopped = session.finish(&cleanup);
        ensure!(
            stopped.graceful && stopped.reaped && stopped.eof && stopped.exit == Some(0),
            "Fixture cleanup"
        );
    }
    ensure!(
        observer.status().is_err(),
        "Observer accepted a stopped descriptor"
    );
    observer.disconnect()?;
    let homes = nodes.map(|node| node.home);
    model::write(
        &root.join("fixture.json"),
        &serde_json::to_vec(&homes)?,
        false,
    )?;
    println!("T11A_FIXTURE_READY protected_ready_pair=true exact_observer_binding=true");
    Ok(())
}

#[test]
fn t13d_saved_auto_profile_and_owned_child_run_without_lan() -> Result<()> {
    let [mut setup, _peer] = ready_pair("t13d-offline-", false)?;
    let lan = LanSettings {
        local: "172.31.255.250".parse()?,
        peer: "172.31.255.249".parse()?,
    };
    // Scoped synthetic network IDs do not correspond to a live interface.
    let selection = LanDiscovery2::Auto {
        adapter_id: "13".repeat(16),
        network_id: "39".repeat(16),
        prefix: 24,
    };
    select_lan_discovery(&mut setup, Some(lan), selection.clone())?;
    let home = setup.home.clone();
    drop(setup);
    let mut setup = Setup::open(&home)?;
    ensure!(lan_settings(&setup) == Some(lan) && lan_discovery(&setup) == selection);
    let cancel = Arc::new(AtomicBool::new(false));
    let cleanup = Cleanup::default();
    let mut session = Session::start(&mut setup, &cli(), cancel.clone(), false, &cleanup)?;
    let outcome = (|| -> Result<()> {
        let view = session.poll(&cancel)?;
        ensure!(session.doc.lan_discovery == selection && view.running);
        ensure!(
            view.discovery == Some(DiscoveryStatus2::WaitingNetwork)
                && view.connected == [false; 2]
        );
        ensure!(matches!(
            session.locator(&mut setup, LocatorCommand::Retry, &cancel, None),
            Err("locator_requires_manual_profile")
        ));
        Ok(())
    })();
    let ipc = session.doc.ipc_file.clone();
    let closed = session.finish(&cleanup);
    outcome?;
    ensure!(closed.graceful && !closed.forced && closed.eof && closed.reaped && !ipc.exists());
    select_lan_discovery(&mut setup, Some(lan), LanDiscovery2::Manual {})?;
    let (file, doc) = prepare(&mut setup, &cli(), cancel, false)?;
    ensure!(
        doc.lan_discovery.is_manual()
            && Profile2Document::decode(&fs::read(file)?)?
                .lan_discovery
                .is_manual()
    );
    Ok(())
}

#[test]
fn cs41_lan_desktop_profile_socket_and_signed_pair() -> Result<()> {
    use kilogram_protocol::ordered_dialog_v2 as wire;

    let Ok(local) = std::env::var("KILOGRAM_CS41_LOCAL_IPV4") else {
        return Ok(());
    };
    let lan = LanSettings {
        local: local.parse()?,
        peer: std::env::var("KILOGRAM_CS41_PEER_IPV4")?.parse()?,
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/clean-start-cs4-1/fixtures");
    let [mut local, mut peer] = ready_pair_at(&root, "lan-listener-", false)?;
    let signal = Arc::new(AtomicBool::new(false));
    let (previous, _) = prepare(&mut local, &cli(), signal.clone(), false)?;
    let previous_raw = model::read(&previous, kilogram_runtime_ipc::ordered2::PROFILE_CAP)?;
    let home = local.home.clone();
    select_route(&mut local, Some(lan))?;
    drop(local);
    let mut local = Setup::open(&home)?;
    ensure!(lan_settings(&local) == Some(lan));
    select_route(
        &mut peer,
        Some(LanSettings {
            local: lan.peer,
            peer: lan.local,
        }),
    )?;
    let signer = {
        let mut repo = repository(&peer)?;
        kilogram_identity::DeviceIdentity::from_secret_bytes(*repo.owner_material()?.signing)
    };

    let mut session = Session::start(
        &mut local,
        &cli(),
        signal.clone(),
        false,
        &Cleanup::default(),
    )?;
    let view = session.poll(&signal)?;
    ensure!(view.running && !view.current(Instant::now(), consent::now()?));
    let path = session.export(&local, &signal)?;
    let raw = model::read(&path, locator_artifact::CAP)?;
    let original = locator_artifact::Envelope::decode(&raw)?.validate(&local, false)?;
    let status = session.last_status.as_ref().context("LAN status")?;
    let endpoint = status.endpoint.as_ref().context("LAN endpoint")?;
    ensure!(status.route.lan_peer_ipv4 == Some(lan.peer) && endpoint.relays.is_empty());
    for (slot, blob) in original.iter().enumerate() {
        let own = wire::ParsedRuntimeLocator2::parse(blob)?;
        let actual = own.direct_lan_socket(lan.local)?;
        ensure!(endpoint.ips == [actual] && actual.port() > 0);
        let row = status.installed(slot)?;
        ensure!(!row.live_admitted && row.selected_lan_peer.is_none());
    }
    let ipc: serde_json::Value =
        serde_json::from_slice(&model::read(&session.doc.ipc_file, 16 * 1024)?)?;
    let address: SocketAddr = ipc["content"]["address"]
        .as_str()
        .context("IPC address")?
        .parse()?;
    ensure!(address.ip().is_loopback() && address.port() > 0);
    let stop = session.finish(&Cleanup::default());
    ensure!(stop.graceful && stop.reaped && stop.eof && !stop.forced && stop.exit == Some(0));
    ensure!(!session.doc.ipc_file.exists());
    ensure!(model::read(&previous, kilogram_runtime_ipc::ordered2::PROFILE_CAP)? == previous_raw);

    let mut fixture = Vec::new();
    for blob in original {
        let mut f = wire::ParsedRuntimeLocator2::parse(&blob)?.fields().clone();
        std::mem::swap(&mut f.cert, &mut f.peer_cert);
        f.endpoint = [0x42; 32];
        f.ips = vec![SocketAddr::from((lan.peer, 39101))];
        fixture.push(f);
    }
    let pair = |fields: &[wire::RuntimeLocatorFields2]| -> Result<[Vec<u8>; 2]> {
        Ok([
            wire::ParsedRuntimeLocator2::sign(fields[0].clone(), &signer)?
                .raw()
                .to_vec(),
            wire::ParsedRuntimeLocator2::sign(fields[1].clone(), &signer)?
                .raw()
                .to_vec(),
        ])
    };
    let envelope = locator_artifact::Envelope::create(&peer, pair(&fixture)?)?;
    let correct = serde_json::to_value(&envelope)?;
    envelope.validate(&local, true)?;
    for case in 0..7 {
        let mut wrong = fixture.clone();
        match case {
            0 => wrong[1].ips = vec![SocketAddr::from((lan.peer, 39102))],
            1 => wrong[1].ips = vec!["127.0.0.1:39101".parse()?],
            2 => wrong[1].ips = vec!["0.0.0.0:39101".parse()?],
            3 => wrong[1].ips = vec!["[fe80::1]:39101".parse()?],
            4 => wrong[1].relay = Some("https://example.invalid/".into()),
            5 => wrong[1].endpoint = [0x13; 32],
            _ => wrong[1].c = wrong[0].c,
        }
        let mut changed = correct.clone();
        changed["locators"] = serde_json::to_value(pair(&wrong)?.map(|blob| artifact::hex(&blob)))?;
        let envelope = locator_artifact::Envelope::decode(&serde_json::to_vec(&changed)?)?;
        ensure!(
            envelope.validate(&local, true).is_err(),
            "LAN negative {case} passed"
        );
    }
    println!(
        "CS41_LAN_DESKTOP_PASS local_udp_snapshot=true tcp_ipc_loopback=true inactive_without_peer=true graceful_stop=true paired_signed_locator_negatives=7 prior_profile_preserved=true"
    );
    Ok(())
}

fn active_pair(sessions: &mut [Session; 2], nodes: &[Setup; 2]) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(90);
    let mut previous = String::new();
    loop {
        let mut views = Vec::new();
        let mut state = Vec::new();
        for (who, session) in sessions.iter_mut().enumerate() {
            let view = session.poll(&AtomicBool::new(false))?;
            let status = session.last_status.as_ref().context("Status")?;
            for slot in 0..2 {
                let c = status.installed(slot)?;
                state.push(format!(
                    "node{who}/slot{slot}:phase={} active={} lease={} policy_error={} rev={}/{}",
                    c.phase,
                    c.active,
                    c.live_admitted,
                    c.policy_error.is_some(),
                    c.own_locator_revision,
                    c.peer_locator_revision
                ));
            }
            views.push(view);
        }
        let summary = state.join("; ");
        if summary != previous {
            println!(
                "CS32B_ACTIVE_PROGRESS {summary}; oldest_request_ms={}",
                views
                    .iter()
                    .map(|v| v.request_started.elapsed().as_millis())
                    .max()
                    .unwrap_or(0)
            );
            previous = summary.clone();
        }
        if views
            .iter()
            .all(|v| v.current(Instant::now(), consent::now().unwrap_or(u64::MAX)))
        {
            return Ok(());
        }
        if Instant::now() >= end {
            for who in 0..2 {
                for (pipe, drain) in sessions[who].drains.iter().enumerate() {
                    let raw = drain
                        .buffer
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Trace lock"))?
                        .iter()
                        .copied()
                        .collect::<Vec<_>>();
                    model::write(
                        &nodes[who].home.join(format!("failed-runtime-{pipe}.log")),
                        &raw,
                        false,
                    )?;
                }
            }
            anyhow::bail!(
                "Actual live Active2 deadline: {summary}; status_request_ages_ms={:?}",
                views
                    .iter()
                    .map(|v| v.request_started.elapsed().as_millis())
                    .collect::<Vec<_>>()
            );
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn exchange(sessions: &mut [Session; 2], nodes: &mut [Setup; 2]) -> Result<[PathBuf; 2]> {
    let signal = AtomicBool::new(false);
    ensure!(
        prepare(
            &mut nodes[0],
            &cli(),
            Arc::new(AtomicBool::new(false)),
            false
        )
        .is_err(),
        "live store allowed offline recheck"
    );
    ensure!(
        sessions[0].child.try_wait()?.is_none(),
        "lock refusal stopped the owner"
    );
    let paths = [
        sessions[0].export(&nodes[0], &signal)?,
        sessions[1].export(&nodes[1], &signal)?,
    ];
    for who in 0..2 {
        sessions[who].import(&mut nodes[who], &paths[1 - who], &signal)?;
    }
    Ok(paths)
}
#[test]
fn cs32b_request_start_freshness_and_schema_negatives() -> Result<()> {
    let origin = Instant::now();
    let wall = 100;
    let mut view = View {
        generation: 0,
        request_started: origin,
        connected: [true; 2],
        lease_expires: [200; 2],
        consent_expires: 200,
        running: true,
        discovery: None,
        selected_routes: [None;2],
        text: String::new(),
        messages: Messages::default(),
    };
    ensure!(
        view.current(origin + Duration::from_millis(1999), wall),
        "fresh observation"
    );
    // A reply arriving at t=3s still carries the original request start.
    ensure!(
        !view.current(origin + Duration::from_secs(3), wall),
        "delayed reply revived badge"
    );
    ensure!(!view.current(origin, 200), "expiry revived badge");
    view.running = false;
    ensure!(!view.current(origin, wall), "old run revived badge");
    for bad in [
        br#"{"version":1}"#.as_slice(),
        br#"{"version":1,"version":1}"#.as_slice(),
        &vec![b'x'; locator_artifact::CAP + 1],
    ] {
        ensure!(
            locator_artifact::Envelope::decode(bad).is_err(),
            "bad locator shape"
        );
    }
    Ok(())
}

#[test]
fn cs32b_late_status_generation_is_discarded() -> Result<()> {
    let (actions, _action_rx) = mpsc::sync_channel(1);
    let (deliveries, _delivery_rx) = mpsc::sync_channel(1);
    let (views, view_rx) = mpsc::sync_channel(1);
    let (_done_tx, done) = mpsc::sync_channel(1);
    let mut work = Work {
        cancel: Arc::new(AtomicBool::new(false)),
        epoch: Arc::new(AtomicU64::new(2)),
        actions,
        deliveries,
        views: view_rx,
        done,
        completion: None,
        owned_scope: None,
        cleanup: Arc::new(Cleanup::default()),
        view: View::waiting("pending"),
    };
    let scope=DialogScope{instance:[1;32],contexts:[[2;32],[3;32]],own_role:0};
    let observed = View {
        generation: 1,
        request_started: Instant::now(),
        connected: [true; 2],
        lease_expires: [u64::MAX; 2],
        consent_expires: u64::MAX,
        running: true,
        discovery: None,
        selected_routes: [None;2],
        text: "old response".into(),
        messages: Messages{scope:Some(scope),..Messages::default()},
    };
    views.send(observed.clone())?;
    let _ = work.poll();
    ensure!(
        !work.view.current(Instant::now(), 0),
        "old action revived badge"
    );
    ensure!(work.owned_scope().is_none(),"late generation established an owned scope");
    let mut current = observed;
    current.generation = 2;
    views.send(current.clone())?;
    let _ = work.poll();
    ensure!(
        work.view.current(Instant::now(), 0),
        "current generation rejected"
    );
    work.action(Action::Export)?;
    ensure!(work.owned_scope()==Some(scope),"read/send scope waited for a presentation poll");
    ensure!(!work.view.current(Instant::now(),0),"scope cache revived a connection badge");
    let mut changed=current.clone();changed.generation=3;
    changed.messages.scope=Some(DialogScope{instance:[9;32],..scope});
    views.send(changed)?;let _=work.poll();
    ensure!(work.owned_scope().is_none() && work.cancel.load(Ordering::Acquire),"scope drift was adopted");
    work.cancel();
    views.send(current)?;
    let _ = work.poll();
    ensure!(
        !work.view.current(Instant::now(), 0),
        "cancelled response revived badge"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn t11d_fresh_terminal_setups() -> Result<()> {
    let Some(root) = std::env::var_os("KILOGRAM_T11D_FIXTURE_ROOT").map(PathBuf::from) else {
        return Ok(());
    };
    fs::create_dir(&root)?;
    let nodes = ready_pair_at(&root, "locator-", false)?;
    ensure!(nodes.iter().all(|node| node.record.connection.is_none()));
    let homes = nodes.map(|node| node.home);
    model::write(
        &root.join("fixture.json"),
        &serde_json::to_vec(&homes)?,
        false,
    )?;
    println!("T11D_FRESH_READY_PAIR no_runtime_or_locator_helpers=true");
    Ok(())
}

fn check_locator_retry_progress(
    session: &mut Session,
    setup: &mut Setup,
    file: &Path,
    signer: &kilogram_identity::DeviceIdentity,
    signal: &AtomicBool,
) -> Result<()> {
    use crate::operation::OperationKind;
    let op = || {
        OperationControl::new(
            OperationKind::Locator,
            Instant::now() + Duration::from_secs(20),
            None,
        )
    };
    let before = op();
    before.cancel(Instant::now());
    let old = setup.record.connection.clone();
    ensure!(
        session
            .import_file(setup, file, signal, Some(&before), |_| Ok(()))
            .is_err()
    );
    ensure!(before.finish(false).locator.is_none() && setup.record.connection == old);

    let after = op();
    let cancelled = session
        .import_file(setup, file, signal, Some(&after), |slot| {
            ensure!(slot == 0);
            after.cancel(Instant::now());
            Ok(())
        })
        .map_err(anyhow::Error::msg)?;
    let frozen = after
        .finish(false)
        .locator
        .context("Missing import cancellation report")?;
    ensure!(frozen == cancelled && cancelled.state == LocatorState::Partial);
    let slots = cancelled.import.context("Import progress")?.slots;
    ensure!(
        slots[0].attempt == LocatorAttempt::Confirmed
            && slots[1].attempt == LocatorAttempt::NotAttempted
            && slots.iter().all(|s| s.retained_confirmed)
    );

    let lost = session
        .import_file(setup, file, signal, None, |slot| {
            ensure!(slot == 0, "Controlled loss of second ACK");
            Ok(())
        })
        .map_err(anyhow::Error::msg)?;
    ensure!(lost.state == LocatorState::Partial);
    let slots = lost.import.context("Import progress")?.slots;
    ensure!(
        slots[0].attempt == LocatorAttempt::Confirmed
            && slots[1].attempt == LocatorAttempt::Unconfirmed
            && slots.iter().all(|s| s.retained_confirmed)
    );
    session.poll(signal)?;
    let generation = session
        .last_status
        .as_ref()
        .context("Current generation")?
        .root_generation;
    let restored = session
        .locator(setup, LocatorCommand::Retry, signal, None)
        .map_err(anyhow::Error::msg)?;
    ensure!(restored.state == LocatorState::Imported);
    session.poll(signal)?;
    ensure!(
        session
            .last_status
            .as_ref()
            .context("Restored generation")?
            .root_generation
            == generation
    );

    // Keep the first exact blob and change signed bytes at the same revision
    // in the second slot. The real runtime accepts the exact first repeat and
    // explicitly refuses the second, despite both signatures being valid.
    use kilogram_protocol::ordered_dialog_v2::ParsedRuntimeLocator2;
    let mut value: serde_json::Value =
        serde_json::from_slice(&model::read(file, locator_artifact::CAP)?)?;
    let blob = artifact::unhex(value["locators"][1].as_str().context("slot1")?, 8192)?;
    let mut fields = ParsedRuntimeLocator2::parse(&blob)?.fields().clone();
    fields.expires -= 1;
    let conflict = ParsedRuntimeLocator2::sign(fields, signer)?;
    value["locators"][1] = artifact::hex(conflict.raw()).into();
    let conflict_path = setup.home.join("same-revision-conflict.json");
    model::write(&conflict_path, &serde_json::to_vec(&value)?, false)?;
    let refused = session
        .locator(setup, LocatorCommand::Import(conflict_path), signal, None)
        .map_err(anyhow::Error::msg)?;
    ensure!(refused.state == LocatorState::Partial);
    let slots = refused.import.context("Conflict progress")?.slots;
    ensure!(
        slots[0].attempt == LocatorAttempt::Confirmed
            && slots[0].retained_confirmed
            && slots[1].attempt == LocatorAttempt::Unconfirmed
            && !slots[1].retained_confirmed
    );
    session.import(setup, file, signal)?;
    println!(
        "T11D_TYPED_LOCATOR_PROGRESS_PASS cancel_first_ack=true lost_second_ack=true historical_accepted_retained=true retry_generation_unchanged=true explicit_second_conflict=true"
    );
    Ok(())
}

#[test]
fn cs32b_actual_independent_connect_restart_and_failures() -> Result<()> {
    let mut nodes = ready_pair("cs32b-live-", true)?;
    let signal = Arc::new(AtomicBool::new(false));
    // Existing UI acknowledgements are deliberately not used as installation evidence.
    for node in &nodes {
        let mut repo = repository(node)?;
        ensure!(
            !repo.installed(0)? && !repo.installed(1)?,
            "fixture missing installation"
        );
    }
    let peer_signer = {
        let mut repository = repository(&nodes[1])?;
        kilogram_identity::DeviceIdentity::from_secret_bytes(*repository.owner_material()?.signing)
    };
    let mut sessions = [
        Session::start(
            &mut nodes[0],
            &cli(),
            signal.clone(),
            false,
            &Cleanup::default(),
        )?,
        Session::start(
            &mut nodes[1],
            &cli(),
            signal.clone(),
            false,
            &Cleanup::default(),
        )?,
    ];
    let paths = [
        sessions[0].export(&nodes[0], &signal)?,
        sessions[1].export(&nodes[1], &signal)?,
    ];
    let interrupted = sessions[0].import_with(&mut nodes[0], &paths[1], &signal, |slot| {
        ensure!(slot != 0, "controlled lost locator acknowledgement");
        Ok(())
    });
    ensure!(interrupted.is_err(), "interruption hook");
    ensure!(
        nodes[0]
            .record
            .connection
            .as_ref()
            .context("state")?
            .imports
            == [consent::Outcome::Started, consent::Outcome::NotStarted],
        "honest partial progress"
    );
    let _ = sessions[0].poll(&signal)?;
    let state = sessions[0].last_status.as_ref().context("status")?;
    ensure!(
        state.installed(0)?.peer_locator_revision > 0
            && state.installed(1)?.peer_locator_revision == 0,
        "real slot0 commit only"
    );
    let home = nodes[0].home.clone();
    let replacement = Setup::begin(&home.with_extension("closed-placeholder"), None)?;
    drop(std::mem::replace(&mut nodes[0], replacement));
    nodes[0] = Setup::open(&home)?;
    let generation = state.root_generation;
    sessions[0].import(&mut nodes[0], &paths[1], &signal)?;
    let _ = sessions[0].poll(&signal)?;
    ensure!(
        sessions[0]
            .last_status
            .as_ref()
            .context("status")?
            .root_generation
            == generation + 1,
        "retry wrote anything except missing slot1"
    );
    sessions[1].import(&mut nodes[1], &paths[0], &signal)?;
    active_pair(&mut sessions, &nodes)?;
    check_locator_retry_progress(
        &mut sessions[0],
        &mut nodes[0],
        &paths[1],
        &peer_signer,
        &signal,
    )?;
    let original_instances = [sessions[0].instance.clone(), sessions[1].instance.clone()];
    let original_profiles = [
        nodes[0]
            .record
            .connection
            .as_ref()
            .context("state")?
            .profile
            .clone(),
        nodes[1]
            .record
            .connection
            .as_ref()
            .context("state")?
            .profile
            .clone(),
    ];
    let consent_refs = [
        consent::connection_refs(&nodes[0])?,
        consent::connection_refs(&nodes[1])?,
    ];
    // Real rollback/invalid second slot is rejected before either import.
    let original = model::read(&paths[1], locator_artifact::CAP)?;
    let mut bad: serde_json::Value = serde_json::from_slice(&original)?;
    bad["locators"][1] = "00".into();
    let bad_path = nodes[0].home.join("invalid-locators.json");
    model::write(&bad_path, &serde_json::to_vec(&bad)?, false)?;
    let before = nodes[0].record.connection.clone();
    ensure!(
        sessions[0]
            .import(&mut nodes[0], &bad_path, &AtomicBool::new(false))
            .is_err(),
        "invalid locator accepted"
    );
    ensure!(
        nodes[0].record.connection == before,
        "negative changed progress"
    );
    for (field, value) in [
        ("invitation", serde_json::json!("aa".repeat(32))),
        (
            "recipient",
            serde_json::json!({"account":"aa".repeat(32),"device":"bb".repeat(32)}),
        ),
        (
            "contexts",
            serde_json::json!([nodes[0].record.contexts[1], nodes[0].record.contexts[0]]),
        ),
    ] {
        let mut v: serde_json::Value = serde_json::from_slice(&original)?;
        v[field] = value;
        let e = locator_artifact::Envelope::decode(&serde_json::to_vec(&v)?)?;
        ensure!(e.validate(&nodes[0], true).is_err(), "binding accepted");
    }
    for kind in 0..4 {
        let mut v: serde_json::Value = serde_json::from_slice(&original)?;
        for slot in 0..2 {
            let blob = artifact::unhex(v["locators"][slot].as_str().context("blob")?, 8192)?;
            let mut fields =
                kilogram_protocol::ordered_dialog_v2::ParsedRuntimeLocator2::parse(&blob)?
                    .fields()
                    .clone();
            let wall = consent::now()?;
            match kind {
                0 => {
                    fields.not_before = wall + 60;
                    fields.expires = wall + 3600;
                }
                1 => {
                    fields.not_before = wall - 100;
                    fields.expires = wall - 1;
                }
                2 => {
                    fields.ips = vec!["192.0.2.1:1234".parse()?];
                }
                _ => {
                    fields.relay = Some("https://example.invalid/".into());
                }
            }
            let loc = kilogram_protocol::ordered_dialog_v2::ParsedRuntimeLocator2::sign(
                fields,
                &peer_signer,
            )?;
            v["locators"][slot] = artifact::hex(loc.raw()).into();
        }
        let env = locator_artifact::Envelope::decode(&serde_json::to_vec(&v)?)?;
        ensure!(
            env.validate(&nodes[0], true).is_err(),
            "signed locator policy negative accepted"
        );
        if kind == 1 {
            let expired = nodes[0].home.join("signed-expired-locators.json");
            model::write(&expired, &serde_json::to_vec(&v)?, false)?;
            let saved = nodes[0].record.connection.clone();
            let result = sessions[0].locator(
                &mut nodes[0],
                LocatorCommand::Import(expired),
                &signal,
                None,
            );
            ensure!(
                result.err() == Some("invalid_locator_bundle")
                    && nodes[0].record.connection == saved
            );
            println!("T11D_SIGNED_EXPIRED_PREFLIGHT_PASS");
        }
    }
    let stops = [
        sessions[0].finish(&Cleanup::default()),
        sessions[1].finish(&Cleanup::default()),
    ];
    for stop in &stops {
        ensure!(
            stop.graceful && stop.reaped && stop.eof && !stop.forced && stop.exit == Some(0),
            "graceful stop"
        );
    }
    drop(sessions);
    for node in &nodes {
        let mut repo = repository(node)?;
        ensure!(
            repo.installed(0)? && repo.installed(1)?,
            "real missing-slot recovery"
        );
    }
    let mut sessions = [
        Session::start(
            &mut nodes[0],
            &cli(),
            signal.clone(),
            false,
            &Cleanup::default(),
        )?,
        Session::start(
            &mut nodes[1],
            &cli(),
            signal.clone(),
            false,
            &Cleanup::default(),
        )?,
    ];
    for who in 0..2 {
        ensure!(
            sessions[who].instance != original_instances[who],
            "runtime instance retained"
        );
        ensure!(
            nodes[who]
                .record
                .connection
                .as_ref()
                .context("state")?
                .profile
                == original_profiles[who]
                && consent::connection_refs(&nodes[who])? == consent_refs[who],
            "restart changed profile/consents"
        );
        let view = sessions[who].poll(&AtomicBool::new(false))?;
        ensure!(
            !view.current(Instant::now(), consent::now()?),
            "historical active mistaken for connection"
        );
    }
    let new_paths = exchange(&mut sessions, &mut nodes)?;
    active_pair(&mut sessions, &nodes)?;
    let before = nodes[0].record.connection.clone();
    ensure!(
        sessions[0]
            .import(&mut nodes[0], &paths[1], &signal)
            .is_err(),
        "stale revision accepted"
    );
    ensure!(
        nodes[0].record.connection == before,
        "stale input replaced selection"
    );
    for who in 0..2 {
        let old =
            locator_artifact::Envelope::decode(&model::read(&paths[who], locator_artifact::CAP)?)?
                .validate(&nodes[who], false)?;
        let new = locator_artifact::Envelope::decode(&model::read(
            &new_paths[who],
            locator_artifact::CAP,
        )?)?
        .validate(&nodes[who], false)?;
        for slot in 0..2 {
            ensure!(
                kilogram_protocol::ordered_dialog_v2::ParsedRuntimeLocator2::parse(&new[slot])?
                    .fields()
                    .revision
                    > kilogram_protocol::ordered_dialog_v2::ParsedRuntimeLocator2::parse(
                        &old[slot]
                    )?
                    .fields()
                    .revision,
                "locator revision not refreshed"
            );
        }
    }
    // Replacement does not redirect status/Shutdown to the other owned runtime.
    let replacement = sessions[1]
        .client
        .as_ref()
        .context("peer client")?
        .descriptor()
        .clone();
    fs::write(&sessions[0].doc.ipc_file, serde_json::to_vec(&replacement)?)?;
    ensure!(
        sessions[0].poll(&signal).is_err(),
        "replacement accepted as owned"
    );
    let stop = sessions[0].finish(&Cleanup::default());
    ensure!(
        !stop.graceful && stop.reaped && !stop.forced && stop.exit == Some(0),
        "replacement was hidden by graceful label"
    );
    ensure!(
        sessions[1].child.try_wait()?.is_none(),
        "replacement runtime was stopped"
    );
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let v = sessions[1].poll(&signal)?;
        if !v.current(Instant::now(), consent::now()?) {
            break;
        }
        ensure!(Instant::now() < end, "closed peer still connected");
        thread::sleep(Duration::from_millis(100));
    }
    ensure!(
        sessions[1].finish(&Cleanup::default()).graceful,
        "peer graceful stop"
    );
    // Keep the deliberately replaced public file as fault evidence.
    fs::rename(
        &sessions[0].doc.ipc_file,
        directory(&nodes[0])?.join("foreign-descriptor-retained.json"),
    )?;
    drop(sessions);
    let mut forced = Session::start(
        &mut nodes[0],
        &cli(),
        signal.clone(),
        false,
        &Cleanup::default(),
    )?;
    forced.client = None;
    let stop = forced.finish(&Cleanup::default());
    ensure!(
        stop.forced && stop.reaped && stop.eof && !stop.graceful,
        "failed shutdown falsely graceful"
    );
    drop(forced);
    // An existing malformed profile remains unchanged and explicit fresh-path retry works.
    let profile = nodes[0]
        .record
        .connection
        .as_ref()
        .context("state")?
        .profile
        .clone()
        .context("profile")?;
    let profile_path = directory(&nodes[0])?.join(profile);
    fs::write(&profile_path, b"")?;
    ensure!(
        prepare(&mut nodes[0], &cli(), signal.clone(), false).is_err()
            && fs::read(&profile_path)?.is_empty(),
        "partial profile overwritten"
    );
    prepare(
        &mut nodes[0],
        &cli(),
        signal,
        false, /* refuse recorded conflict */
    )
    .err()
    .context("expected profile conflict")?;
    prepare(
        &mut nodes[0],
        &cli(),
        Arc::new(AtomicBool::new(false)),
        true,
    )?;
    let final_path = nodes[0].home.join("consent/final.kilogram");
    let unavailable = nodes[0].home.join("consent/final-unavailable-retained.bin");
    fs::rename(&final_path, &unavailable)?;
    ensure!(
        prepare(
            &mut nodes[0],
            &cli(),
            Arc::new(AtomicBool::new(false)),
            false
        )
        .is_err(),
        "missing final allowed start"
    );
    fs::rename(&unavailable, &final_path)?;
    println!(
        "CS32B_LIVE_PASS independent_roots=true actual_missing_slots_recovered=4 live_active_slots=4 restart_same_pins=true refreshed_locators=true graceful_stops=3 descriptor_conflict_stop=true forced_stop_classified=true actual_partial_retry=true stale_active_rejected=true"
    );
    Ok(())
}
#[test]
fn cs32b_prepare_ui_fixture() -> Result<()> {
    if std::env::var_os("KILOGRAM_CS32B_UI_FIXTURE").is_none() {
        return Ok(());
    }
    let nodes = ready_pair("cs32b-ui-", false)?;
    let paths = nodes.iter().map(|n| n.home.clone()).collect::<Vec<_>>();
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/clean-start-cs3-2b");
    let out = ui_fixture_index(&base)?;
    model::write(
        &out,
        &serde_json::to_vec_pretty(&serde_json::json!({"homes":paths}))?,
        false,
    )?;
    Ok(())
}

fn ui_fixture_index(base: &Path) -> Result<PathBuf> {
    let Some(tag) = std::env::var_os("KILOGRAM_CS32B_UI_FIXTURE_TAG") else {
        return Ok(base.join("ui-fixture.json"));
    };
    let tag = tag.to_str().context("Fixture tag")?;
    ensure!(
        !tag.is_empty()
            && tag.len() <= 32
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Fixture tag"
    );
    Ok(base.join(format!("ui-fixture-{tag}.json")))
}

#[test]
fn cs32b_valid_conflicting_consent_blocks_start() -> Result<()> {
    let mut nodes = ready_pair("cs32b-conflict-", true)?;
    let proposer = consent::role(&nodes[0])?;
    let signer = 1 - proposer;
    let proposal = nodes[proposer].home.join("alternate-proposal.bin");
    let final_file = nodes[signer].home.join("alternate-final.bin");
    let (nb, end) = consent::period(&nodes[0])?;
    for (who, cosign, output) in [(proposer, false, &proposal), (signer, true, &final_file)] {
        let node = &nodes[who];
        let info = node.record.public.as_ref().context("Account")?;
        let peer = node.record.peer.as_ref().context("Peer")?;
        let mut args: Vec<std::ffi::OsString> = vec![
            "ordered".into(),
            if cosign {
                "context2-cosign"
            } else {
                "context2-propose"
            }
            .into(),
            "--account-dir".into(),
            info.account_root_dir.clone().into_os_string(),
            "--expect-account".into(),
            info.account_id.to_string().into(),
            "--expect-device".into(),
            info.device_id.to_string().into(),
            "--expect-peer-account".into(),
            peer.account.to_string().into(),
            "--expect-peer-device".into(),
            peer.device.to_string().into(),
            "--context".into(),
            node.record.contexts[0].clone().into(),
            "--output-file".into(),
            output.as_os_str().into(),
            "--credentials-file".into(),
        ];
        args.extend(
            ["own.credential", "peer.credential"]
                .map(|n| node.home.join("consent").join(n).into_os_string()),
        );
        args.push("--minimum-authority-file".into());
        args.extend(
            ["own.authority", "peer.authority"]
                .map(|n| node.home.join("consent").join(n).into_os_string()),
        );
        if cosign {
            args.extend(["--proposal-file".into(), proposal.clone().into_os_string()]);
        } else {
            args.extend([
                "--not-before".into(),
                nb.to_string().into(),
                "--valid-for-seconds".into(),
                (end - nb - 1).to_string().into(),
            ]);
        }
        helper::public_command(&cli(), &args, Arc::new(AtomicBool::new(false)))?;
    }
    let info = nodes[0].record.public.as_ref().context("Account")?;
    let args = vec![
        "ordered".into(),
        "context2-import".into(),
        "--state-dir".into(),
        info.state_dir.clone().into_os_string(),
        "--expect-account".into(),
        info.account_id.to_string().into(),
        "--expect-claim".into(),
        info.claim.clone().into(),
        "--invitation-file".into(),
        final_file.clone().into_os_string(),
    ];
    helper::public_command(&cli(), &args, Arc::new(AtomicBool::new(false)))?;
    let generation = repository(&nodes[0])?.generation();
    ensure!(
        prepare(
            &mut nodes[0],
            &cli(),
            Arc::new(AtomicBool::new(false)),
            false
        )
        .is_err(),
        "conflicting valid installed consent allowed start"
    );
    let mut repo = repository(&nodes[0])?;
    ensure!(
        repo.generation() == generation && repo.installed(0)? && !repo.installed(1)?,
        "conflict changed store"
    );
    ensure!(
        nodes[0].record.connection.is_none(),
        "profile created before exact recheck"
    );
    println!("CS32B_CONFLICT_PASS alternate_valid_consent_preserved=true start_blocked=true");
    Ok(())
}

#[test]
fn cs32b_owned_start_failure_and_cancel_preserve_setup() -> Result<()> {
    let [mut left, right] = ready_pair("cs32b-start-failure-", false)?;
    let (_, doc) = prepare(&mut left, &cli(), Arc::new(AtomicBool::new(false)), false)?;
    fs::create_dir_all(&doc.locator_directory)?;
    let publication = doc
        .locator_directory
        .join(format!("{}.locator", left.record.contexts[0]));
    model::write(&publication, b"corrupt own publication", false)?;
    let generation = repository(&left)?.generation();
    let error = Session::start(
        &mut left,
        &cli(),
        Arc::new(AtomicBool::new(false)),
        false,
        &Cleanup::default(),
    )
    .err()
    .context("corrupt locator startup must fail")?;
    ensure!(
        error.to_string().contains("exited during startup"),
        "actual spawned child failure was not observed"
    );
    ensure!(
        left.record
            .connection
            .as_ref()
            .and_then(|s| s.last_outcome.as_deref())
            == Some("start-failed")
            && !doc.ipc_file.exists(),
        "failed child reported ready"
    );
    ensure!(
        model::read(&publication, 8192)? == b"corrupt own publication",
        "corrupt publication silently removed"
    );
    let mut reopened = repository(&left)?;
    ensure!(
        reopened.generation() == generation && reopened.installed(0)? && reopened.installed(1)?,
        "startup failure changed store or kept its lock"
    );
    drop(reopened);

    // Hold back the exit observation in the actual failed-start worker, even
    // though the corrupt publication makes the child exit on its own.
    let reveal_exit = Arc::new(AtomicBool::new(false));
    let home = left.home.clone();
    let saved = left.record.clone();
    let mut pending = Work::start_with_cleanup(
        left,
        cli(),
        false,
        None,
        Arc::new(Cleanup {
            reveal_exit: Some(reveal_exit.clone()),
            ..Cleanup::default()
        }),
    )?;
    let held = (|| -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(35);
        loop {
            ensure!(
                pending.poll().is_none(),
                "Setup returned before exit observation"
            );
            if pending.view.text.contains("cleanup unconfirmed") {
                break;
            }
            ensure!(Instant::now() < deadline, "Missing blocked startup view");
            thread::sleep(Duration::from_millis(20));
        }
        let error = Setup::open(&home)
            .err()
            .context("Setup lock was released")?;
        ensure!(
            error.to_string().contains("already open"),
            "Unexpected setup error"
        );
        ensure!(
            pending.action(Action::Export).is_err(),
            "Action accepted during cleanup"
        );
        pending.cancel();
        ensure!(
            pending.poll().is_none()
                && pending.view.text.contains("cleanup unconfirmed")
                && !pending.view.current(Instant::now(), consent::now()?),
            "Cancel cleared blocked ownership or confirmed a connection"
        );
        Ok(())
    })();
    reveal_exit.store(true, Ordering::Release);
    held?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some((returned, outcome)) = pending.poll() {
            let error = outcome
                .err()
                .context("Unconfirmed cleanup reported success")?;
            ensure!(
                error.to_string().contains("forced cleanup was unconfirmed")
                    && error
                        .root_cause()
                        .to_string()
                        .contains("exited during startup"),
                "Lost original start failure or cleanup classification"
            );
            ensure!(
                returned.record.local_id == saved.local_id
                    && returned.record.public == saved.public
                    && returned.record.contexts == saved.contexts
                    && returned
                        .record
                        .connection
                        .as_ref()
                        .and_then(|state| state.last_outcome.as_deref())
                        == Some("start-failed"),
                "Failure changed Setup or lost persisted start outcome"
            );
            let mut repo = repository(&returned)?;
            ensure!(
                repo.generation() == generation && repo.installed(0)? && repo.installed(1)?,
                "Startup cleanup changed durable consent state"
            );
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Setup did not return after exit observation"
        );
        thread::sleep(Duration::from_millis(20));
    }
    println!(
        "CS32B_UNCONFIRMED_START_CLEANUP_PASS setup_lock_held=true actions_blocked=true error_retained=true"
    );

    let saved = right.record.clone();
    let mut work = Work::start(right, cli(), false, None)?;
    work.cancel();
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some((returned, outcome)) = work.poll() {
            ensure!(
                outcome.is_err() || outcome.is_ok_and(|stop| stop.reaped && stop.graceful),
                "cancel lost owned cleanup"
            );
            ensure!(
                returned.record.local_id == saved.local_id
                    && returned.record.public == saved.public
                    && returned.record.contexts == saved.contexts,
                "cancel replaced account"
            );
            let _ = repository(&returned)?;
            ensure!(
                !work.view.current(Instant::now(), consent::now()?),
                "cancel retained a badge"
            );
            break;
        }
        ensure!(Instant::now() < end, "cancelled startup failed to return");
        thread::sleep(Duration::from_millis(20));
    }
    println!(
        "CS32B_START_FAILURE_PASS actual_child_exited=true source_store_preserved=true cancelled_start_clean=true"
    );
    Ok(())
}

/// Separate read-only native observation during the real GUI walkthrough.
#[test]
fn cs32b_observe_current_ui_runtimes() -> Result<()> {
    let Some(name) = std::env::var_os("KILOGRAM_CS32B_UI_OBSERVATION") else {
        return Ok(());
    };
    let name = name.to_str().context("Observation name")?;
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Observation name"
    );
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/clean-start-cs3-2b");
    let fixture: serde_json::Value =
        serde_json::from_slice(&model::read(&ui_fixture_index(&base)?, 4096)?)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut observations = Vec::new();
    for home in fixture["homes"].as_array().context("homes")? {
        let home = Path::new(home.as_str().context("home")?);
        let record: super::super::model::Record =
            serde_json::from_slice(&model::read(&home.join("setup.json"), 128 * 1024)?)?;
        let public = record.public.as_ref().context("Public account")?;
        let name = record
            .connection
            .as_ref()
            .and_then(|s| s.profile.as_ref())
            .context("Profile")?;
        let profile = Profile2Document::decode(&model::read(
            &home.join("connection").join(name),
            16 * 1024,
        )?)?;
        let descriptor = RuntimeIpcDescriptor::load(&profile.ipc_file)?;
        let client = Client2::new(
            descriptor,
            public.account_id,
            public.device_id,
            [
                kilogram_runtime_ipc::ordered2::id(&record.contexts[0])?,
                kilogram_runtime_ipc::ordered2::id(&record.contexts[1])?,
            ],
        )?;
        let start = Instant::now();
        let status = rt.block_on(client.status())?;
        ensure!(
            start.elapsed() < Duration::from_secs(2),
            "UI runtime observation already stale"
        );
        let mut contexts = Vec::new();
        for slot in 0..2 {
            let c = status.installed(slot)?;
            ensure!(
                c.phase == 3
                    && c.active
                    && c.live_admitted
                    && c.blocked.is_none()
                    && c.policy_error.is_none()
                    && c.lease_expires
                        .is_some_and(|end| end > consent::now().unwrap_or(u64::MAX)),
                "UI runtime not currently live Active2"
            );
            contexts.push(serde_json::json!({"slot":c.slot,"context":c.context,"active":c.active,"phase":c.phase,"live_admitted":c.live_admitted,"lease_expires":c.lease_expires,"current_consent":c.details.current_consent,"own_locator_revision":c.own_locator_revision,"peer_locator_revision":c.peer_locator_revision}));
        }
        observations.push(serde_json::json!({"home":home,"runtime_pid":status.runtime_pid,"runtime_instance":status.runtime_instance,"root_generation":status.root_generation,"descriptor_identity_verified":true,"contexts":contexts}));
    }
    ensure!(observations.len() == 2, "two UI runtimes");
    let directory = base.join("observations");
    fs::create_dir_all(&directory)?;
    model::write(
        &directory.join(format!("{name}.json")),
        &serde_json::to_vec_pretty(&observations)?,
        false,
    )?;
    println!(
        "CS32B_UI_OBSERVATION_PASS runtimes=2 live_active_contexts=4 same_descriptor_identity=true"
    );
    Ok(())
}
