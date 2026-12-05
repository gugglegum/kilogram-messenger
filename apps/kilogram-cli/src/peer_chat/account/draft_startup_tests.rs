//! Actual account entry/retained owner and DPAPI. The interrupted states and
//! filesystem denials are controlled fixtures, not a power-loss simulation.
use super::*;
use kilogram_first_dialog::composer::{Descriptor, Source};
use std::{fs, os::windows::fs::OpenOptionsExt};

fn token() -> Result<[u8; 16]> {
    let bytes = kilogram_runtime_ipc::ordered2::id(&artifact::id()?)?;
    Ok(bytes[..16].try_into()?)
}

fn files(home: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![home.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            ensure!(!meta.file_type().is_symlink(), "Fixture plain files");
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                found.insert(
                    entry.path().strip_prefix(home)?.into(),
                    hash(&fs::read(entry.path())?),
                );
            }
        }
    }
    Ok(found)
}

struct Seed {
    profile: Profile,
    pair: PairRecord,
    catalogue: Value,
    source: PathBuf,
    source_bytes: Vec<u8>,
    request: [u8; 16],
}

async fn seed(home: &Path, remote: &Profile) -> Result<Seed> {
    let mut profile = create(home).await?;
    let public = profile.ready()?;
    let network =
        account_network::HostNetwork::fresh(&public, "https://relay.example/".into(), false)?;
    network.save_new(&profile.home)?;
    profile.pin_network(hash(&fs::read(profile.home.join("peer-network.sealed"))?))?;
    let doc = route(&profile.home, public.clone(), &network.relay, false);
    let start = doc.clone();
    let mut session = tokio::task::spawn_blocking(move || {
        AccountSession::start(
            start,
            &image("kilogram-cli.exe")?,
            Arc::new(AtomicBool::new(false)),
        )
    })
    .await??;
    let result = async {
        let client = session.client.clone().context("IPC")?;
        let (ui, _) = Ui::channel(true);
        let host = Host {
            doc, client, ownership: profile.ownership.clone(), pairs: Mutex::new(BTreeMap::new()),
            signer: Mutex::new(()), changes: Arc::new(tokio::sync::Notify::new()),
            endpoint: Mutex::new(None), permits: control_budget::ControlBudget::new(),
            policy: RoutePolicy::Auto, ui, helper_failed: AtomicBool::new(false), scoped_enabled: AtomicBool::new(false),
            scoped_new: Mutex::new(()), scoped_messengers: Mutex::new(BTreeMap::new()), composers: Mutex::new(None),
        };
        let pair = pair_record(&host, remote, true, SecretKey::generate().public())?;
        let catalogue = host.catalogue()?;
        host.client.command(json!({"op":"register","operation":artifact::id()?,"expected_generation":catalogue["generation"],"pair":pair})).await?;
        let catalogue = host.catalogue()?;
        let source = pair.home.join("pending-send/intent.dpapi");
        fs::create_dir_all(source.parent().context("Legacy directory")?)?;
        let request = token()?;
        let peer = pair.record.peer.as_ref().context("Peer")?;
        // A legacy Prepared FORMAT fixture, protected by actual current-user
        // DPAPI and validated by the production converter; no queue ACK claim.
        let original = json!({"kind":"kilogram-cs3.3-send","version":1,
            "binding":{"setup":pair.record.local_id,"invitation":pair.record.invitation,
            "account":public.account_id.to_string(),"device":public.device_id.to_string(),"claim":public.claim,
            "peer_account":peer.account.to_string(),"peer_device":peer.device.to_string(),"contexts":pair.record.contexts},
            "slot":0,"context":kilogram_runtime_ipc::ordered2::id(&pair.record.contexts[0])?,
            "request":request,"phase":"prepared","text":"startup-original-preserved"});
        let raw = Zeroizing::new(serde_json::to_vec(&original)?);
        let source_bytes = stellar_agent_windows_identity::dpapi_protect(&raw)?;
        fs::write(&source, &source_bytes)?;
        Ok::<_, anyhow::Error>((pair, catalogue, source, source_bytes, request))
    }.await;
    let stop = tokio::task::spawn_blocking(move || session.finish()).await?;
    ensure!(
        stop.graceful && !stop.forced && stop.reaped && stop.eof,
        "Seed cleanup: {stop:?}"
    );
    let (pair, catalogue, source, source_bytes, request) = result?;
    Ok(Seed {
        profile,
        pair,
        catalogue,
        source,
        source_bytes,
        request,
    })
}

#[tokio::test]
async fn protected_draft_account_entry_incomplete_conversion_stops_before_normal_work() -> Result<()>
{
    let evidence = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit startup evidence")?,
    )
    .canonicalize()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(
        evidence.starts_with(&root),
        "Own disposable startup fixture only"
    );
    let dir = tempfile::Builder::new()
        .prefix("startup-")
        .tempdir_in(&evidence)?
        .keep();
    let remote = create(&dir.join("remote/profile")).await?;
    let mut reports = Vec::new();
    for (index, phase) in ["fence-before-final", "final-before-ready"]
        .into_iter()
        .enumerate()
    {
        let Seed {
            mut profile,
            pair,
            catalogue,
            source,
            source_bytes,
            request,
        } = seed(&dir.join(format!("case-{index}/profile")), &remote).await?;
        let home = profile.home.clone();
        let identity = profile.ready()?;
        let pair_before = files(&pair.home)?;
        let final_path = home.join("composer/state.dpapi");
        let blocker = home.join("composer/controlled-startup-blocker");
        let mut header_guard = None;
        if index == 0 {
            // The real entry writes its fence, performs DPAPI, then refuses an
            // exact test-owned unknown entry BEFORE final publication.
            fs::create_dir(home.join("composer"))?;
            fs::write(&blocker, b"controlled-before-final")?;
        } else {
            // Persist an exact Initializing fence, then deny ONLY header
            // replacement. prepare_composer publishes/reads a real DPAPI final
            // but cannot confirm Ready. The denial stays held during entry.
            let descriptor = Descriptor {
                format: 1,
                epoch: token()?,
                ready: false,
                sources: vec![Source {
                    relationship: pair.relationship.clone(),
                    path: source.clone(),
                    digest: Some(hash(&source_bytes)),
                }],
            };
            let mut fence = profile.header.clone();
            fence.version = 3;
            fence.composer = Some(descriptor.clone());
            profile.persist(fence)?;
            header_guard = Some(
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(home.join("setup.json"))?,
            );
            ensure!(
                profile
                    .prepare_composer(
                        catalogue["incarnation"]
                            .as_str()
                            .context("Incarnation")?
                            .into(),
                        &[pair.clone()]
                    )
                    .is_err()
                    && final_path.is_file()
                    && profile.header.composer.as_ref() == Some(&descriptor),
                "Controlled final-before-Ready not established"
            );
        }
        let final_before = final_path
            .is_file()
            .then(|| fs::read(&final_path))
            .transpose()?;
        let (mut ui, ingress) = Ui::channel(true);
        let port = Arc::new(super::super::super::desktop::Port::fixture());
        ui.desktop = Some(port.clone());
        ui.tools = Some(crate::peer_app::ToolPaths::from_directory(
            image("kilogram-cli.exe")?.parent().context("Tools")?,
        )?);
        // These are actual queued normal mutations/decision attempts. They
        // MUST remain untouched, not merely be refused later by a draft guard.
        for command in ["/cancel-add Pending", "/accept"] {
            ingress.line(command.into())?;
        }
        let input = ui.input.clone();
        let stop = ui.stop.clone();
        let timed_out = Arc::new(AtomicBool::new(false));
        let timeout_observation = timed_out.clone();
        let timeout = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            timeout_observation.store(true, Ordering::Release);
            stop.store(true, Ordering::Release);
        });
        println!("DRAFT_STARTUP_CASE_BEGIN phase={phase}");
        let outcome = Box::pin(run(
            home.clone(),
            None,
            None,
            false,
            ui,
            Some((profile, String::new())),
        ))
        .await;
        timeout.abort();
        let _joined_timeout = timeout.await;
        let primary = outcome
            .err()
            .context("Incomplete conversion admitted normal startup")?;
        let view = port.fixture_view();
        let close = view.close.context("Actual owned runtime close receipt")?;
        ensure!(
            close.graceful
                && !close.forced
                && close.reaped
                && close.eof
                && close.helper_cleanup_confirmed,
            "Incomplete initialization cleanup separate from primary: graceful={} forced={} reaped={} eof={}",
            close.graceful,
            close.forced,
            close.reaped,
            close.eof
        );
        ensure!(
            !timed_out.load(Ordering::Acquire)
                && format!("{primary:#}").contains("Composer initialization did not reach Ready"),
            "Initialization barrier not propagated: {primary:#}"
        );
        ensure!(
            view.contacts.is_empty() && view.composers.is_none() && !view.control_network_ready,
            "Normal contact/composer/control projection entered before Ready"
        );
        let queued = input.lock().map_err(|_| anyhow::anyhow!("Queued inputs"))?;
        for command in ["/cancel-add Pending", "/accept"] {
            ensure!(
                queued.try_recv()?.as_str() == command,
                "Normal dispatcher consumed pre-Ready input"
            );
        }
        ensure!(queued.try_recv().is_err(), "Unexpected input");
        drop(queued);
        ensure!(
            files(&pair.home)? == pair_before && fs::read(&source)? == source_bytes,
            "Messenger/sign/source mutation before Ready"
        );
        ensure!(
            final_path.is_file() == (index == 1),
            "Wrong failed publication boundary"
        );
        let reopened = Profile::acquire(&home)?;
        ensure!(
            reopened.ready()? == identity && reopened.header.version == 3,
            "Account identity changed or lease not released"
        );
        let descriptor = reopened
            .header
            .composer
            .clone()
            .context("Initializing descriptor")?;
        ensure!(
            !descriptor.ready
                && descriptor.sources
                    == vec![Source {
                        relationship: pair.relationship.clone(),
                        path: source.clone(),
                        digest: Some(hash(&source_bytes))
                    }],
            "Initialization source manifest changed"
        );
        if let Some(bytes) = final_before {
            ensure!(
                fs::read(&final_path)? == bytes,
                "Valid initializing final changed"
            );
        }
        // Inspect the canonical DB BEFORE allowing the normal messenger load
        // that is permitted to persist connection progress after Ready.
        let inspection_doc = route(&home, identity.clone(), "https://relay.example/", false);
        let mut inspection = tokio::task::spawn_blocking(move || {
            AccountSession::start(
                inspection_doc,
                &image("kilogram-cli.exe")?,
                Arc::new(AtomicBool::new(false)),
            )
        })
        .await??;
        let observed = async {
            let client = inspection.client.as_ref().context("Inspection IPC")?;
            let current = client.command(json!({"op":"catalogue"})).await?;
            let current_pair: PairRecord =
                serde_json::from_slice(&client.pair_bytes(&pair.relationship).await?)?;
            ensure!(
                current["generation"] == catalogue["generation"]
                    && current["incarnation"] == catalogue["incarnation"]
                    && current["pairs"].as_array().is_some_and(|p| p.len() == 1)
                    && current_pair == pair,
                "Canonical source set mutated during failed startup"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let inspection_stop = tokio::task::spawn_blocking(move || inspection.finish()).await?;
        ensure!(
            inspection_stop.graceful
                && !inspection_stop.forced
                && inspection_stop.reaped
                && inspection_stop.eof,
            "Read-only inspection cleanup: {inspection_stop:?}"
        );
        observed?;
        drop(header_guard);
        if index == 0 {
            ensure!(
                fs::read(&blocker)? == b"controlled-before-final",
                "Unknown actor changed blocker"
            );
            fs::remove_file(&blocker)?;
        }
        // The SAME production initializer now succeeds; actual owner, epoch,
        // source and original survive. No new account/invitation or send.
        let mut restored = Fixture::open(reopened, false).await?;
        let checked = (|| -> Result<Value> {
            let ready = restored
                .profile
                .header
                .composer
                .as_ref()
                .context("Ready descriptor")?;
            ensure!(
                ready.ready
                    && ready.epoch == descriptor.epoch
                    && ready.sources == descriptor.sources,
                "Completion replaced conversion scope"
            );
            ensure!(
                restored.profile.ready()? == identity,
                "Completion changed identity"
            );
            let actual: PairRecord =
                serde_json::from_slice(&restored.host.client.blocking_pair(&pair.relationship)?)?;
            let mut expected = pair.clone();
            expected.record.connection = actual.record.connection.clone();
            ensure!(
                actual == expected && fs::read(&source)? == source_bytes,
                "Canonical pair or legacy source changed"
            );
            let scoped = restored
                .host
                .pairs
                .lock()
                .map_err(|_| anyhow::anyhow!("Pairs"))?
                .get(&pair.relationship)
                .cloned()
                .context("Reopened pair")?;
            let original = scoped
                .with_messenger(&restored.host, &pair.relationship, |m| Ok(m.projection()))?
                .item
                .context("Imported original missing")?;
            ensure!(
                original.request == request
                    && original.text.as_str() == "startup-original-preserved"
                    && original.capture.is_none(),
                "Original substituted or auto-sent"
            );
            let snapshot = restored
                .host
                .composer()?
                .snapshot()
                .context("Composer snapshot")?;
            ensure!(snapshot.available, "Completed composer unavailable");
            let protected = Zeroizing::new(stellar_agent_windows_identity::dpapi_unprotect(
                &fs::read(&final_path)?,
            )?);
            let document: Value = serde_json::from_slice(&protected)?;
            ensure!(
                document["originals"][&pair.relationship]["request"] == json!(request)
                    && document["originals"][&pair.relationship]["phase"] == "prepared",
                "Imported original auto-sent or replaced"
            );
            Ok(
                json!({"phase":phase,"passed":true,"fault":"controlled filesystem denial/collision","actual_entry":true,"actual_retained_owner":true,"actual_DPAPI":true,
                "primary":format!("{primary:#}"),"runtime_cleanup":{"graceful":close.graceful,"forced":close.forced,"reaped":close.reaped,"eof":close.eof},
                "normal_inputs_untouched":true,"no_messenger_or_sign_mutation":true,"no_control_projection":true,
                "same_epoch":artifact::hex(&descriptor.epoch),"same_sources":true,"same_original":artifact::hex(&request),"source_ciphertext_unchanged":true}),
            )
        })();
        let cleanup = restored.close().await;
        let report = checked?;
        cleanup?;
        reports.push(report);
        println!(
            "DRAFT_STARTUP_CASE_PASS phase={phase} normal_dispatch=false same_epoch_source_original=true ordinary_closed=true"
        );
    }
    atomic(
        &evidence.join("actual-account-startup.json"),
        &serde_json::to_vec_pretty(&reports)?,
    )?;
    Ok(())
}
