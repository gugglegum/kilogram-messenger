//! Disposable real owner/IPC, production restore/decision dispatcher, and the
//! production control loop. Controlled I/O is labelled; no physical crash claim.
use super::*;
use std::collections::BTreeSet;

#[cfg(windows)]
#[path = "draft_startup_tests.rs"]
mod draft_startup_tests;

#[cfg(windows)]
#[path = "contact_flow_tests.rs"]
mod contact_flow_tests;

/// Production registration against an actual owner. A controlled unrelated
/// commit makes the original generation stale; reply loss is modeled only
/// AFTER the second actual commit. No fresh invitation/operation is substituted.
#[tokio::test]
async fn protected_draft_registration_known_stale_retry_and_unknown_reply_binding() -> Result<()> {
    let evidence = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE")
            .context("Explicit registration evidence")?,
    )
    .canonicalize()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(evidence.starts_with(root), "Own registration fixture only");
    let dir = tempfile::Builder::new()
        .prefix("registration-")
        .tempdir_in(&evidence)?
        .keep();
    let profile = create(&dir.join("A/profile")).await?;
    let mut f = Fixture::open(profile, false).await?;
    let result=async {
        let host=f.host.clone();let ep=iroh::SecretKey::from_bytes(&[12u8;32]).public();
        let before=host.catalogue()?;let original_generation=before["generation"].as_u64().context("Generation")?;
        let mut warm=pair_record(&host,&f.profile,false,ep)?;warm.label="Temporary generation advance".into();
        host.client.command(json!({"op":"register","operation":artifact::id()?,"expected_generation":original_generation,"pair":warm})).await?;
        let raw=host.client.pair_bytes(&warm.relationship).await?;
        host.client.command(json!({"op":"cancel","relationship":warm.relationship,"operation":artifact::id()?,"expected_hash":hash(&raw)})).await?;
        ensure!(host.catalogue()?["pairs"].as_array().is_some_and(|p|p.is_empty()),"Warmup not conclusively cancelled");
        let mut pair=pair_record(&host,&f.profile,false,ep)?;pair.label="Same original registration".into();
        let commands=Arc::new(Mutex::new(Vec::new()));let capture=commands.clone();let client=host.client.clone();
        display::register_pair_with(&host,&pair,original_generation,move|command|{
            if let Ok(mut log)=capture.lock(){log.push(command.clone());}
            let client=client.clone();async move{client.command(command).await?;anyhow::bail!("Controlled lost reply AFTER actual register commit")}
        }).await?;
        let submitted=commands.lock().map_err(|_|anyhow::anyhow!("Commands"))?.clone();
        ensure!(submitted.len()==2 && submitted[0]["operation"]==submitted[1]["operation"] && submitted[0]["pair"]==submitted[1]["pair"] && submitted[0]["expected_generation"]==original_generation && submitted[1]["expected_generation"].as_u64().is_some_and(|n|n>original_generation),"Registration replaced original during retry");
        let actual:PairRecord=serde_json::from_slice(&host.client.pair_bytes(&pair.relationship).await?)?;
        ensure!(actual==pair && !actual.approved && actual.record.consent.is_none(),"Registration implicitly approved/changed pair");
        let raw=host.client.pair_bytes(&pair.relationship).await?;
        host.client.command(json!({"op":"cancel","relationship":pair.relationship,"operation":artifact::id()?,"expected_hash":hash(&raw)})).await?;
        // Even the SAME words in an untyped transport error cannot authorize a
        // retry; only the authenticated explicit refusal is the no-commit proof.
        let mut unknown=pair_record(&host,&f.profile,false,ep)?;unknown.label="Unknown original".into();
        let calls=Arc::new(std::sync::atomic::AtomicUsize::new(0));let count=calls.clone();
        let generation=host.catalogue()?["generation"].as_u64().context("Generation")?;
        let refused=display::register_pair_with(&host,&unknown,generation,move|_|{count.fetch_add(1,Ordering::AcqRel);async{Err(anyhow::anyhow!("stale generation"))}}).await;
        ensure!(refused.is_err()&&calls.load(Ordering::Acquire)==1 && host.catalogue()?["pairs"].as_array().is_some_and(|p|p.is_empty()),"Unknown outcome was blindly retried");
        let mut proposed=pair_record(&host,&f.profile,false,ep)?;proposed.label="Expected full pair".into();
        let mut foreign=proposed.clone();foreign.label="Different full successor".into();
        let different=foreign.clone();let client=host.client.clone();
        let generation=host.catalogue()?["generation"].as_u64().context("Generation")?;
        let changed=display::register_pair_with(&host,&proposed,generation,move|mut command|{let client=client.clone();let foreign=different.clone();async move{command["pair"]=serde_json::to_value(foreign)?;client.command(command).await?;Err(anyhow::anyhow!("Controlled different committed successor"))}}).await;
        let preserved:PairRecord=serde_json::from_slice(&host.client.pair_bytes(&foreign.relationship).await?)?;
        ensure!(changed.is_err()&&preserved==foreign,"Different successor adopted/overwritten");
        // A newly pending unrelated invitation changes the user's precondition.
        // Known stale does not authorize creating another one beside it.
        let mut blocked=pair_record(&host,&f.profile,false,ep)?;blocked.label="Must remain absent".into();
        let generation=host.catalogue()?["generation"].as_u64().context("Generation")?;
        let pending_calls=Arc::new(std::sync::atomic::AtomicUsize::new(0));let count=pending_calls.clone();let client=host.client.clone();
        let blocked_result=display::register_pair_with(&host,&blocked,generation.checked_sub(1).context("Earlier generation")?,move|command|{count.fetch_add(1,Ordering::AcqRel);let client=client.clone();async move{client.command(command).await}}).await;
        ensure!(blocked_result.is_err()&&pending_calls.load(Ordering::Acquire)==1 && host.catalogue()?["pairs"].as_array().is_some_and(|p|p.len()==1&&p[0]["relationship"]==foreign.relationship),"Changed invitation precondition was bypassed");
        atomic(&evidence.join("actual-registration.json"),&serde_json::to_vec_pretty(&json!({"passed":true,"actual_owner":true,"original_generation":original_generation,"commands":submitted,"same_operation_pair_token_contexts":true,"lost_reply_after_actual_commit_modelled":true,"untyped_error_not_retried":true,"different_successor_preserved":true,"changed_pending_precondition_refused":true,"approval_unchanged_false":true}))?)?;
        Ok::<_,anyhow::Error>(())
    }.await;
    let cleanup = f.close().await;
    result?;
    cleanup
}

fn image(name: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").context("Explicit candidate images")?,
    )
    .join(name))
}

/// Same actual Register-before-approve gap as the accepted approval recovery
/// fixture, retained for a subsequent ordinary background GUI reopening.
/// No control exchange, process crash or implicit human approval is claimed.
#[tokio::test]
async fn protected_draft_prepare_dormant_gui_fixture() -> Result<()> {
    let evidence = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit evidence")?,
    )
    .canonicalize()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(evidence.starts_with(&root), "Own fixture evidence");
    let label = evidence
        .parent()
        .and_then(Path::file_name)
        .context("Evidence name")?
        .to_string_lossy();
    let dir = root.join(format!("gui-public-{label}"));
    ensure!(!dir.exists(), "Fresh GUI fixture required");
    std::fs::create_dir(&dir)?;
    let mut profile = create(&dir.join("A/profile")).await?;
    let remote = create(&dir.join("B/profile")).await?;
    let info = profile.ready()?;
    let network = account_network::HostNetwork::fresh(
        &info,
        format!("https://{}/", iroh::defaults::prod::EU_RELAY_HOSTNAME),
        false,
    )?;
    network.save_new(&profile.home)?;
    let digest = hash(&model::read(
        &profile.home.join("peer-network.sealed"),
        16 * 1024,
    )?);
    profile.pin_network(digest)?;
    let mut fixture = Fixture::open(profile, false).await?;
    let result=async {
        let host=fixture.host.clone();let ep=SecretKey::generate().public();
        let record=pair_record(&host,&remote,true,ep)?;
        let catalogue=host.catalogue()?;let generation=catalogue["generation"].as_u64().context("Generation")?;
        let id=record.relationship.clone();
        let pair=display::persist_pair(&host,record,generation).await?;
        let raw=host.client.pair_bytes(&id).await?;
        let actual:PairRecord=serde_json::from_slice(&raw)?;
        ensure!(!actual.approved && actual.record.peer.is_some() && actual.record.consent.is_none(),"Unapproved gap not preserved");
        ensure!(host.client.command(json!({"op":"begin-install","relationship":id,"record_hash":hash(&serde_json::to_vec(&actual.record)?)})).await.is_err(),"Install before explicit approval");
        let catalogue=host.catalogue()?;composers::register(&host,&catalogue)?;
        let prompt=display::initial_prompt(&host)?.context("Fresh exact subject missing")?;
        ensure!(prompt.2.sender==actual.record.peer.clone().context("Peer")? && prompt.2.contexts==actual.record.contexts,"Restored subject mismatch");
        drop(prompt);drop(pair);
        Ok::<_,anyhow::Error>(json!({"v":1,"passed":true,"kind":"actual-durable-unapproved-register-gap","profile":fixture.profile.home,"account":host.doc.public.account_id.to_string(),"relationship":id,"contexts":actual.record.contexts,"approved":actual.approved,"consent":false,"record_hash":hash(&raw),"no_physical_crash":true,"native_outer_required":true}))
    }.await;
    let cleanup = fixture.close().await;
    let proof = result?;
    cleanup?;
    drop(fixture);
    drop(remote);
    atomic(
        &evidence.join("dormant-fixture.json"),
        &serde_json::to_vec_pretty(&proof)?,
    )?;
    Ok(())
}

/// Explicit opt-in post-public-run fixture. The profile was created by the
/// actual GUI, is reopened in place (never cloned), and belongs to this task.
#[tokio::test]
async fn desktop_send_durable_ambiguous_reply_uses_original_request_after_inquiry_refusal()
-> Result<()> {
    use super::super::decision::selection::Target;
    use super::super::desktop::{Port, SendPresentation, SendState};
    let Some(home) = std::env::var_os("KILOGRAM_GUI_SEND_RECOVERY_PROFILE") else {
        println!(
            "NOT_EXERCISED actual durable send fixture requires explicit completed GUI profile"
        );
        return Ok(());
    };
    let home = PathBuf::from(home).canonicalize()?;
    let allowed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let relative = home.strip_prefix(allowed)?;
    ensure!(
        relative
            .components()
            .next()
            .is_some_and(|p| p.as_os_str().to_string_lossy().starts_with("gui-public-"))
            && home.file_name().is_some_and(|p| p == "profile"),
        "Own disposable GUI account required"
    );
    let profile = Profile::acquire(&home)?;
    let mut f = Fixture::open(profile, false).await?;
    let result=async {
        let catalogue=f.host.client.command(json!({"op":"catalogue"})).await?;
        let known=display::choices(&catalogue)?;
        let binding=known.values().next().context("Installed GUI contact")?.clone();
        let target=Arc::new(Target{binding:binding.clone(),generation:1});
        let relationship=artifact::hex(&binding.context.relationship);
        let context=artifact::hex(&binding.context.context);
        let pair=f.host.pairs.lock().map_err(|_|anyhow::anyhow!("Pairs"))?.get(&relationship).cloned().context("Pair")?;
        let slot=pair.contexts.iter().position(|c|c==&context).context("Slot")?;
        let port=Port::fixture();
        let request:[u8;16]=kilogram_runtime_ipc::ordered2::id(&artifact::id()?)?[..16].try_into()?;
        let body=format!("actual durable ambiguous reply {}",artifact::hex(&request));
        let input=decision::Input{text:body.clone(),ticket:None,target:Some(target.clone()),selection:None,intent:decision::Intent::Message{request},action:None};
        let target_doc=ContextRef3{relationship:relationship.clone(),context:context.clone()};
        let ready_by=tokio::time::Instant::now()+Duration::from_secs(30);
        loop {
            let status=f.host.client.command(json!({"op":"context-status","target":target_doc})).await?;
            if status["installed"]==true && status["active"]==true && status["phase"]==3 && status["permission_current"]==true {break}
            ensure!(tokio::time::Instant::now()<ready_by,"Native fixture context not send-ready: {status}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let reference=port.fixture_admit(&f.ingress,input,17)?;
        let action=take(&f.host)?;
        let resolved=desktop::bound_action(&f.host,&port,&action,&known,&BTreeSet::new()).context("New message bound")?;
        ensure!(resolved.0==relationship && resolved.2==slot);
        let mut shown=SendPresentation::new(reference.clone(),SendState::Checking);
        // ACTUAL durable owner/IPC send. This fixture has no desktop Port on
        // host.ui: deliberately withhold its successful reply from our presenter.
        // There is no process crash or loss of the runtime's durable commit.
        display::send_message(&f.host,relationship.clone(),pair,slot,&body,Some(request),None,Some(reference.action_id())).await?;
        let mut durable=None;
        for _ in 0..100 {
            let found=f.host.client.command(json!({"op":"request","target":target_doc,"request":artifact::hex(&request)})).await?;
            if found["accepted"]==true && found["event_id"].is_string(){durable=Some(found);break}
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let durable=durable.context("Actual durable materialization")?;
        let history=f.host.client.command(json!({"op":"history","target":target_doc,"limit":8})).await?;
        // The new row may be after the first page. Request lookup is exact;
        // enumerate verified pages independently to establish same-ID history.
        let mut page=history;let mut rows=Vec::new();
        loop {
            rows.extend(page["items"].as_array().context("History")?.iter().cloned());
            if page["finished"]==true{break}
            page=f.host.client.command(json!({"op":"history","target":target_doc,"limit":8,"cursor":page["cursor"]})).await?;
            ensure!(rows.len()<256,"Bounded disposable history");
        }
        ensure!(rows.iter().filter(|r|r["request_id"]==artifact::hex(&request) && r["text"]==body && r["event_id"]==durable["event_id"]).count()==1,"Original row not unique");
        port.send_problem(Some(reference.action_id()),false,"modelled withheld presenter reply after actual durable commit".into());
        let ambiguous=port.fixture_view().receipts[0].send.clone().context("Ambiguous result")?;
        ensure!(shown.observe(&ambiguous).is_none() && shown.state().blocks_new_message());
        for (retry,busy) in [(false,true),(true,false)] {
            let input=decision::Input{text:String::new(),ticket:None,target:Some(target.clone()),selection:None,intent:decision::Intent::Request{request,retry},action:None};
            let inquiry=port.fixture_admit(&f.ingress,input,17)?;let input=take(&f.host)?;
            let busy_set=if busy{BTreeSet::from([relationship.clone()])}else{BTreeSet::new()};
            let catalogue=if busy{known.clone()}else{BTreeMap::new()};
            ensure!(desktop::bound_action(&f.host,&port,&input,&catalogue,&busy_set).is_none());
            let reply=port.fixture_view().receipts.into_iter().find(|r|r.id==inquiry.action_id()).context("Inquiry reply")?;
            ensure!(reply.completed && reply.send.is_none() && reply.problem.is_some(),"Rejected inquiry reclassified original");
            ensure!(shown.state().blocks_new_message());
            let input=decision::Input{text:body.clone(),ticket:None,target:Some(target.clone()),selection:None,intent:decision::Intent::Message{request:[0x42;16]},action:None};
            ensure!(port.fixture_admit(&f.ingress,input,18).is_err(),"Duplicate admitted after failed inquiry");
        }
        // An actual same-ID lookup now supplies authoritative recovery evidence.
        for retry in [false, true] {
            let input=decision::Input{text:String::new(),ticket:None,target:Some(target.clone()),selection:None,intent:decision::Intent::Request{request,retry},action:None};
            let inquiry=port.fixture_admit(&f.ingress,input,17)?;let input=take(&f.host)?;
            let (rel,pair,slot)=desktop::bound_action(&f.host,&port,&input,&known,&BTreeSet::new()).context("Valid inquiry")?;
            display::send_message(&f.host,rel,pair,slot,"",Some(request),Some(if retry{kilogram_first_dialog::send_recovery::RequestOperation::Retry}else{kilogram_first_dialog::send_recovery::RequestOperation::Status}),Some(inquiry.action_id())).await?;
        }
        let status=f.host.client.command(json!({"op":"request","target":target_doc,"request":artifact::hex(&request)})).await?;
        ensure!(status["event_id"]==durable["event_id"] && status["queue_sequence"]==durable["queue_sequence"]);
        let state=if status["delivery"]==2{"delivered"}else{"materialized"};
        port.emit(&f.host.ui,"result","actual request lookup",json!({"request_id":artifact::hex(&request),"relationship":relationship,"context":context,"state":state,"event_id":status["event_id"],"protected":true}));
        let recovered=port.fixture_view().receipts.into_iter().find(|r|r.id==reference.action_id()).and_then(|r|r.send).context("Recovered original")?;
        ensure!(shown.observe(&recovered)==Some(17) && !shown.state().blocks_new_message());
        println!("DURABLE_SEND_AMBIGUITY_PASS actual_owner_IPC=true actual_unique_history=true request={} event={} reply_loss=modelled_presenter_only busy_and_stale_inquiry_refused=true original_not_replaced=true",artifact::hex(&request),status["event_id"]);
        Ok::<_,anyhow::Error>(())
    }.await;
    let cleanup = f.close().await;
    result?;
    cleanup
}
fn create_blocking(home: &Path) -> Result<Profile> {
    let mut profile = Profile::acquire(home)?;
    let output = helper::run_account(
        &image("kilogram-bootstrap.exe")?,
        &profile.header.workspace,
        &profile.header.local_id,
        Arc::new(AtomicBool::new(false)),
    )?;
    profile.accept(output)?;
    profile.acknowledge()?;
    Ok(profile)
}
async fn create(home: &Path) -> Result<Profile> {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || create_blocking(&home)).await?
}
async fn scoped_store(host: &Host, id: &str) -> Result<Arc<RuntimePairStore>> {
    let (client, doc, id) = (host.client.clone(), host.doc.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || RuntimePairStore::new(client, doc, id)).await?
}
struct Fixture {
    profile: Profile,
    host: Arc<Host>,
    session: Option<AccountSession>,
    ingress: decision::Ingress,
    composer_service: Option<kilogram_first_dialog::composer::Service>,
}
impl Fixture {
    async fn open(profile: Profile, legacy_budget: bool) -> Result<Self> {
        let relay = if let Some(digest) = &profile.header.network_digest {
            account_network::HostNetwork::load(&profile.home, &profile.ready()?, digest)?
                .relay
                .clone()
        } else {
            "https://relay.example/".into()
        };
        let doc = route(&profile.home, profile.ready()?, &relay, false);
        let start = doc.clone();
        let session = tokio::task::spawn_blocking(move || {
            AccountSession::start(
                start,
                &image("kilogram-cli.exe")?,
                Arc::new(AtomicBool::new(false)),
            )
        })
        .await??;
        let (ui, ingress) = Ui::channel(true);
        let host = Arc::new(Host {
            doc,
            client: session.client.clone().context("IPC")?,
            ownership: profile.ownership.clone(),
            pairs: Mutex::new(BTreeMap::new()),
            signer: Mutex::new(()),
            changes: Arc::new(tokio::sync::Notify::new()),
            endpoint: Mutex::new(None),
            permits: if legacy_budget {
                control_budget::ControlBudget::legacy()
            } else {
                control_budget::ControlBudget::new()
            },
            policy: RoutePolicy::Auto,
            ui,
            helper_failed: AtomicBool::new(false),
            scoped_enabled: AtomicBool::new(false),
            scoped_new: Mutex::new(()),
            scoped_messengers: Mutex::new(BTreeMap::new()),
            composers: Mutex::new(None),
        });
        let mut fixture = Self {
            profile,
            host,
            session: Some(session),
            ingress,
            composer_service: None,
        };
        let catalogue = fixture.host.catalogue()?;
        fixture.composer_service = Some(composers::start(
            &fixture.host,
            &mut fixture.profile,
            &catalogue,
        )?);
        let work = fixture.host.clone();
        let loaded = tokio::task::spawn_blocking(move || -> Result<()> {
            for entry in work.catalogue()?["pairs"].as_array().context("Catalogue")? {
                let id = entry["relationship"].as_str().context("Relationship")?;
                let pair = work.load_pair(id)?;
                work.pairs
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Pairs"))?
                    .insert(id.into(), pair);
            }
            Ok(())
        })
        .await
        .context("Fixture catalogue join")
        .and_then(|v| v);
        if let Err(primary) = loaded {
            let cleanup = fixture.close().await;
            return Err(primary.context(format!("Fixture startup cleanup: {cleanup:?}")));
        }
        Ok(fixture)
    }
    async fn close(&mut self) -> Result<()> {
        self.host.ui.stop.store(true, Ordering::Release);
        let composer = if let Some(service) = &mut self.composer_service {
            service.finish()
        } else {
            Ok(())
        };
        if let Some(mut session) = self.session.take() {
            let stop = tokio::task::spawn_blocking(move || {
                let stop = session.finish();
                drop(session);
                stop
            })
            .await?;
            ensure!(
                stop.graceful && !stop.forced && stop.reaped && stop.eof,
                "Fixture ordinary closure {stop:?}"
            );
        }
        composer
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = std::thread::spawn(move || {
                let stop = session.finish();
                eprintln!("FIXTURE_FALLBACK_CLOSE {stop:?}");
                drop(session);
            })
            .join();
        }
    }
}
fn identity(profile: &Profile) -> Result<artifact::Identity> {
    let info = profile.ready()?;
    artifact::Identity::new(
        &model::read(&info.credential_file, 16 * 1024)?,
        &model::read(&info.authority_file, 16 * 1024)?,
    )
}
fn pair_record(
    host: &Host,
    remote: &Profile,
    joined: bool,
    endpoint: EndpointId,
) -> Result<PairRecord> {
    let invitation = artifact::id()?;
    let contexts = [artifact::id()?, artifact::id()?];
    let relationship = kilogram_first_dialog::account::relationship(&invitation, &contexts)?;
    let state = PeerNetwork {
        version: 2,
        initiator: joined,
        token: artifact::id()?,
        relay: host.doc.route.relay.clone().context("Relay")?,
        peer: joined.then(|| endpoint.to_string()),
        peer_address: None,
        diagnostic_relay_only: false,
    };
    Ok(PairRecord {
        version: 1,
        relationship: relationship.clone(),
        label: "Pending".into(),
        home: host.doc.home.join("contacts").join(&relationship),
        record: model::Record {
            version: 1,
            local_id: host.doc.public.claim.clone(),
            invitation,
            contexts: contexts.clone(),
            workspace: host.doc.public.workspace_dir.clone(),
            peer: if joined {
                Some(identity(remote)?)
            } else {
                None
            },
            joined,
            acknowledged: true,
            public: Some(host.doc.public.pair(contexts.clone())?),
            consent: None,
            renewal: None,
            connection: None,
        },
        approved: false,
        sealed_network: account_network::seal_pair(
            &host.doc.public,
            &relationship,
            &contexts,
            &state,
        )?,
    })
}
fn take(host: &Host) -> Result<decision::Input> {
    host.ui
        .input
        .lock()
        .map_err(|_| anyhow::anyhow!("Input"))?
        .try_recv()
        .map_err(Into::into)
}
fn desktop_initial_input(fixture: &Fixture, intent: decision::Intent) -> Result<decision::Input> {
    let prompts = &fixture.host.ui.prompts;
    let ticket = prompts.offer().context("Displayed initial offer")?;
    // Same typed capture/submit boundary as AppHandle::decide; the actual GUI
    // presentation/receipt wrapper is separately exercised by session tests.
    let input = prompts.captured(&ticket, intent, None, 0)?;
    fixture.ingress.submit(input)?;
    take(&fixture.host)
}

#[tokio::test]
async fn desktop_cancel_real_owner_requires_exact_pending_metadata_before_cas() -> Result<()> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-gui-cancel-binding");
    std::fs::create_dir_all(&base)?;
    let dir = tempfile::Builder::new()
        .prefix("cancel-")
        .tempdir_in(&base)?;
    let own = create(&dir.path().join("A")).await?;
    let remote = create(&dir.path().join("B")).await?;
    let mut fixture = Fixture::open(own, false).await?;
    let result=async {
        let h=fixture.host.clone();
        let record=pair_record(&h,&remote,false,SecretKey::generate().public())?;
        let id=record.relationship.clone();
        let generation=h.client.command(json!({"op":"catalogue"})).await?["generation"].as_u64().context("Generation")?;
        let pair=display::persist_pair(&h,record,generation).await?;
        let old=tokio::task::spawn_blocking({let h=h.clone();let id=id.clone();move||h.client.blocking_pair(&id).map(|raw|hash(&raw))}).await??;
        {
            let mut l=pair.local.lock().map_err(|_|anyhow::anyhow!("Local"))?;
            l.state.token=artifact::id()?;
            l.save_network()?;
        }
        let refused=tokio::task::spawn_blocking({let h=h.clone();let pair=pair.clone();let id=id.clone();move||display::cancel_bound(&h,&pair,&id,&old,&artifact::id()?)}).await?;
        ensure!(refused.is_err(),"Old displayed cancellation deleted replacement metadata");
        let saved=h.client.command(json!({"op":"catalogue"})).await?;
        ensure!(saved["pairs"].as_array().context("Pairs")?.iter().any(|p|p["relationship"]==id && p["approved"]==false),"Refusal changed pending pair");
        let current=tokio::task::spawn_blocking({let h=h.clone();let id=id.clone();move||h.client.blocking_pair(&id).map(|raw|hash(&raw))}).await??;
        tokio::task::spawn_blocking({let h=h.clone();let pair=pair.clone();let id=id.clone();move||display::cancel_bound(&h,&pair,&id,&current,&artifact::id()?)}).await??;
        ensure!(h.client.command(json!({"op":"catalogue"})).await?["pairs"].as_array().context("Pairs")?.is_empty(),"Exact pending cancellation not committed");
        ensure!(h.snapshot()?.is_empty(),"Cancelled pair remained in Host");
        println!("GUI_CANCEL_CAS_PASS actual_owner=true replacement_refused=true exact_pending_cancelled=true no_signature_or_history_deleted=true");
        Ok::<_,anyhow::Error>(())
    }.await;
    let cleanup = fixture.close().await;
    result?;
    cleanup
}

#[tokio::test]
async fn desktop_initial_worker_retains_exact_pair_across_local_contention() -> Result<()> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-gui-approval-contention");
    std::fs::create_dir_all(&base)?;
    let dir = tempfile::Builder::new()
        .prefix("worker-")
        .tempdir_in(&base)?;
    let profile = create(&dir.path().join("A")).await?;
    let remote = create(&dir.path().join("B")).await?;
    let mut fixture = Fixture::open(profile, false).await?;
    let result = async {
        let record = pair_record(&fixture.host, &remote, true, SecretKey::generate().public())?;
        let id = record.relationship.clone();
        let generation = fixture.host.client.command(json!({"op":"catalogue"})).await?["generation"].as_u64().context("Generation")?;
        let pair = display::persist_pair(&fixture.host, record, generation).await?;
        let h = fixture.host.clone();
        // Production ingress and resolver run before the asynchronous worker.
        display::show_initial(&h)?;
        let old = desktop_initial_input(&fixture, decision::Intent::Accept)?;
        let resolved = display::initial_for_input(&h, &old)?.context("Displayed pair")?.0;
        {
            let _held = pair.local.lock().map_err(|_| anyhow::anyhow!("Local"))?;
            // The previous GUI worker did a second try_lock catalogue search.
            ensure!(display::approve(&h, &old).is_err(), "Original contention refusal not reproduced");
        }
        // Controlled replacement of that same pending subject, with the old
        // typed action already captured. No extra unresolved relationship is
        // introduced merely to test this worker boundary.
        {
            let mut l=pair.local.lock().map_err(|_|anyhow::anyhow!("Local"))?;
            let (_,artifact)=l.approval.clone().context("Pending")?;
            l.approval=Some((SecretKey::generate().public(),artifact));
        }
        let refused=tokio::task::spawn_blocking({let h=h.clone();let pair=resolved.clone();move||desktop::apply_initial(&h,&pair,&old)}).await?;
        ensure!(refused.is_err(),"Replaced subject inherited the old action");
        let store=scoped_store(&h,&id).await?;
        let before=tokio::task::spawn_blocking(move||store.load()).await??;
        ensure!(!before.approved && before.record.consent.is_none(),"Replacement was approved or signed");
        // Separate explicit action: never retry a consumed/uncertain decision.
        h.ui.prompts.clear();
        display::show_initial(&h)?;
        let fresh = desktop_initial_input(&fixture, decision::Intent::Accept)?;
        let (started, waiting) = std::sync::mpsc::sync_channel(1);
        let (done, completed) = std::sync::mpsc::sync_channel(1);
        let held = pair.local.lock().map_err(|_| anyhow::anyhow!("Local"))?;
        let work = std::thread::spawn({ let h=h.clone(); let pair=resolved.clone(); move || {
            let _ = started.send(());
            let result = desktop::apply_initial(&h, &pair, &fresh);
            let _ = done.send(result);
        }});
        waiting.recv_timeout(Duration::from_secs(2))?;
        let waited=matches!(completed.recv_timeout(Duration::from_millis(100)),Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        drop(held);
        let outcome = completed.recv_timeout(Duration::from_secs(30));
        ensure!(work.join().is_ok(), "Approval worker panic");
        ensure!(waited,"Worker did not wait for the resolved Local");
        outcome??;
        let store = scoped_store(&h, &id).await?;
        let actual = tokio::task::spawn_blocking(move || store.load()).await??;
        ensure!(actual.approved && actual.record.peer == Some(identity(&remote)?), "Exact durable approval not committed");

        println!("DESKTOP_APPROVAL_CONTENTION_PASS original_worker_refuses=true corrected_waits=true actual_owner_CAS=true replacement_refused=true exact_fresh_approval=true");
        Ok::<_,anyhow::Error>(())
    }.await;
    let cleanup = fixture.close().await;
    result?;
    cleanup
}

#[tokio::test]
async fn multi_contact_correction_approval_gaps_restore_fresh_exact_decision() -> Result<()> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-approval-correction");
    std::fs::create_dir_all(&base)?;
    for joined in [true, false] {
        let dir = tempfile::Builder::new().prefix("gap-").tempdir_in(&base)?;
        let a = create(&dir.path().join("A")).await?;
        let remote = create(&dir.path().join("B")).await?;
        let home = a.home.clone();
        let mut fixture = Fixture::open(a, false).await?;
        let result=async{
            let endpoint=SecretKey::generate().public();
            let record=pair_record(&fixture.host,&remote,joined,endpoint)?;let id=record.relationship.clone();
            let generation=fixture.host.client.command(json!({"op":"catalogue"})).await?["generation"].as_u64().context("Generation")?;
            let pair=display::persist_pair(&fixture.host,record,generation).await?;
            if !joined{
                let remote=identity(&remote)?;let own=&fixture.host.doc.public;
                let mut local=pair.local.lock().map_err(|_|anyhow::anyhow!("Local"))?;
                let setup=local.setup.as_ref().context("Setup")?;
                let candidate=Artifact{version:1,kind:Kind::Reply,mode:"ordered-dialog-v2".into(),invitation:setup.record.invitation.clone(),contexts:setup.record.contexts.clone(),sender:remote,
                    recipient:Some(artifact::Recipient{account:own.account_id,device:own.device_id})};
                local.request_approval(endpoint,&candidate)?;
            }
            display::show_initial(&fixture.host)?;fixture.ingress.line("/accept".into())?;let old=take(&fixture.host)?;
            fixture.ingress.line("/accept".into())?;let stale=take(&fixture.host)?;
            if !joined{
                let h=fixture.host.clone();
                let interrupted=tokio::task::spawn_blocking(move||display::approve_action(&h,&old,||bail!("controlled interruption after actual peer/network CAS"))).await?;
                ensure!(interrupted.is_err(),"Gap not exercised");
            }
            let store=scoped_store(&fixture.host,&id).await?;
            let h=fixture.host.clone();let s=store.clone();
            let before=tokio::task::spawn_blocking(move||->Result<_>{
                let before=s.load()?;ensure!(!before.approved&&before.record.peer.is_some(),"Real unapproved gap missing");
                ensure!(before.record.consent.is_none(),"Signing before approval");
                let record_hash=hash(&serde_json::to_vec(&before.record)?);
                ensure!(h.client.blocking(json!({"op":"begin-install","relationship":before.relationship,"record_hash":record_hash})).is_err(),"Install before approval");Ok(before)
            }).await??;
            drop(pair);drop(store);
            // Close the actual writer and release every retained Setup object.
            fixture.close().await?;drop(fixture);
            let profile=Profile::acquire(&home)?;let mut reopened=Fixture::open(profile,false).await?;
            let h=reopened.host.clone();let restored=display::initial_prompt(&h)?.context("Fresh restored decision missing")?;
            ensure!(restored.1==endpoint&&restored.2.sender==before.record.peer.clone().context("Peer")?&&restored.2.contexts==before.record.contexts,"Restored subject changed");
            let pair=restored.0;drop(restored.2);
            let s=scoped_store(&h,&id).await?;
            let current=tokio::task::spawn_blocking({let s=s.clone();move||s.load()}).await??;
            ensure!(!current.approved&&current.record.invitation==before.record.invitation&&current.sealed_network==before.sealed_network,"Reopen altered durable subject");
            display::show_initial(&h)?;
            let reached=Arc::new(AtomicBool::new(false));let marker=reached.clone();
            let rejected=tokio::task::spawn_blocking({let h=h.clone();move||display::approve_action(&h,&stale,||{marker.store(true,Ordering::Release);Ok(())})}).await?;
            ensure!(rejected.is_err()&&!reached.load(Ordering::Acquire),"Old UI decision reached a durable transition after reopen");
            display::show_initial(&h)?;reopened.ingress.line("/accept".into())?;let fresh=take(&h)?;
            tokio::task::spawn_blocking({let h=h.clone();move||display::approve_action(&h,&fresh,||Ok(()))}).await??;
            let actual=tokio::task::spawn_blocking(move||s.load()).await??;
            ensure!(actual.approved&&actual.record.peer==before.record.peer&&actual.record.contexts==before.record.contexts,"Exact approval not committed");
            ensure!(pair.local.lock().map_err(|_|anyhow::anyhow!("Local"))?.account_approved==Some(true),"Durable approval not cached");
            drop(pair);drop(h);reopened.close().await?;
            println!("APPROVAL_GAP_PASS joined={joined} real_owner_CAS=true real_writer_reopen=true exact_fresh_dispatch=true no_implicit_sign_or_install=true");
            Ok::<_,anyhow::Error>(())
        }.await;
        result?;
    }
    Ok(())
}

#[tokio::test]
async fn multi_contact_correction_production_control_loop_reserves_incoming_progress() -> Result<()>
{
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat/native-control-correction");
    std::fs::create_dir_all(&base)?;
    for legacy in [true, false] {
        let dir = tempfile::Builder::new()
            .prefix("control-")
            .tempdir_in(&base)?;
        let profile = create(&dir.path().join("A")).await?;
        let mut fixture = Fixture::open(profile, legacy).await?;
        let mut endpoints = Vec::new();
        let mut slow = tokio::task::JoinSet::new();
        let (release, released) = tokio::sync::watch::channel(false);
        let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut token = None;
        for n in 0..2 {
            let endpoint =
                kilogram_transport_iroh::endpoint_builder_with_relay(RoutePolicy::DirectOnly, None)
                    .alpns(vec![ALPN.to_vec()])
                    .bind()
                    .await?;
            let state = PeerNetwork {
                version: 2,
                initiator: false,
                token: artifact::id()?,
                relay: "https://relay.example/".into(),
                peer: Some(endpoint.id().to_string()),
                peer_address: Some(endpoint.addr()),
                diagnostic_relay_only: false,
            };
            if n == 0 {
                token = Some(state.token.clone());
            }
            // These key-free pair projections isolate ONLY control I/O, not
            // storage or consent acceptance. The public triangle test supplies
            // real installed two-contact accounts separately.
            let contexts = [artifact::id()?, artifact::id()?];
            let invitation = artifact::id()?;
            let artifact = Artifact {
                version: 1,
                kind: Kind::Invite,
                mode: "ordered-dialog-v2".into(),
                invitation,
                contexts: contexts.clone(),
                sender: identity(&fixture.profile)?,
                recipient: None,
            };
            let id = hash(&artifact.encode()?);
            let local = Local {
                _ownership: fixture.profile.ownership.clone(),
                home: fixture.profile.home.clone(),
                setup: None,
                state,
                legacy_key: None,
                account_store: None,
                account_approved: None,
                public: Public {
                    artifact,
                    consent: None,
                    locators: None,
                    address: None,
                    renewal: None,
                    scoped: None,
                },
                changes: fixture.host.changes.clone(),
                ui: fixture.host.ui.clone(),
                ready: false,
                chat_started: false,
                incoming: None,
                peer_identity: None,
                approval: None,
                incoming_renewal: None,
                renew_requested: false,
            };
            fixture
                .host
                .pairs
                .lock()
                .map_err(|_| anyhow::anyhow!("Pairs"))?
                .insert(
                    id.clone(),
                    Arc::new(Pair {
                        label: format!("slow{n}"),
                        invitation_digest: id,
                        contexts,
                        home: fixture.profile.home.clone(),
                        local: Arc::new(Mutex::new(local)),
                        messenger: Mutex::new(None),
                        upgrade: Mutex::new(()),
                    }),
                );
            let server = endpoint.clone();
            let seen = held.clone();
            let mut stop = released.clone();
            slow.spawn(async move {
                let incoming=tokio::select!{_=stop.wait_for(|v|*v)=>return Ok::<_,anyhow::Error>(()),incoming=server.accept()=>incoming.context("Slow server closed")?};
                let connection=timeout(Duration::from_secs(5),incoming).await??;
                let (_send,mut recv)=timeout(Duration::from_secs(5),connection.accept_bi()).await??;
                let _:Request=serde_json::from_slice(&receive(&mut recv).await?)?;
                seen.fetch_add(1,Ordering::AcqRel);
                tokio::select!{_=stop.wait_for(|v|*v)=>{},_=connection.closed()=>{}};
                connection.close(0u32.into(),b"controlled slow IO finished");Ok(())
            });
            endpoints.push(endpoint);
        }
        let network = account_network::HostNetwork::fresh(
            &fixture.host.doc.public,
            "https://relay.example/".into(),
            false,
        )?;
        let task = tokio::spawn(control::run(fixture.host.clone(), network));
        let result=async {
            let goal=if legacy{2}else{1};let until=std::time::Instant::now()+Duration::from_secs(8);
            while held.load(Ordering::Acquire)<goal {ensure!(std::time::Instant::now()<until,"Outgoing fixture did not become held");tokio::time::sleep(Duration::from_millis(10)).await;}
            ensure!(fixture.host.permits.active()==goal,"Unexpected control work count");
            let target=fixture.host.endpoint.lock().map_err(|_|anyhow::anyhow!("Endpoint"))?.as_ref().context("Own endpoint")?.addr();
            let began=std::time::Instant::now();
            let incoming=timeout(Duration::from_millis(1500),exchange(&endpoints[0],target,token.context("Token")?,None,RoutePolicy::Auto,&fixture.host.ui)).await;
            if legacy{ensure!(incoming.is_err(),"Legacy all-outgoing gate unexpectedly serviced incoming");}
            else{incoming.context("Incoming starved by held outgoing")??;ensure!(began.elapsed()<Duration::from_millis(1500),"Incoming needed original10s deadline");}
            ensure!(fixture.host.permits.active()<=2,"Total quota increased");
            println!("CONTROL_ADMISSION_PASS legacy={legacy} held_outgoing={goal} eligible_incoming_replied={} observation_ms={} original_network_deadline_s=10 total_limit=2",!legacy,began.elapsed().as_millis());
            Ok::<_,anyhow::Error>(())
        }.await;
        fixture.host.ui.stop.store(true, Ordering::Release);
        release.send_replace(true);
        let joined = task.await.context("Production control join")?;
        for endpoint in &endpoints {
            endpoint.close().await;
        }
        let mut slow_error = None;
        while let Some(done) = slow.join_next().await {
            if let Err(error) = done.context("Slow peer join").and_then(|v| v) {
                slow_error = Some(error);
            }
        }
        let closed = fixture.close().await;
        result?;
        joined?;
        if let Some(error) = slow_error {
            return Err(error);
        }
        closed?;
    }
    Ok(())
}

/// Prepare real partial writer commits for a separate, source-bound PUBLIC PE
/// reopen check. This fixture never edits a DB or clones keys. Each profile is
/// created once; failure injection is at the same actual dispatcher boundary.
#[tokio::test]
async fn multi_contact_prepare_public_approval_gap_profiles() -> Result<()> {
    let Some(output) = std::env::var_os("KILOGRAM_MULTI_CONTACT_GAP_OUT") else {
        println!("PUBLIC_APPROVAL_GAPS NOT_EXERCISED explicit fresh fixture output required");
        return Ok(());
    };
    let output = PathBuf::from(output);
    let out = output
        .parent()
        .context("Output parent")?
        .canonicalize()?
        .join(output.file_name().context("Output name")?);
    let seed = PathBuf::from(
        std::env::var_os("KILOGRAM_MULTI_CONTACT_GAP_SEED")
            .context("Explicit public seed profiles")?,
    );
    let seed = seed.canonicalize()?;
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(
        out.is_absolute()
            && out.starts_with(&base)
            && !out.try_exists()?
            && seed.starts_with(&base),
        "Fresh disposable profiles only"
    );
    let baseline: Value =
        serde_json::from_slice(&model::read(&seed.join("approval-seed.json"), 256 * 1024)?)?;
    std::fs::create_dir(&out)?;
    let mut proof = Vec::new();
    for joined in [true, false] {
        let case = out.join(if joined { "joined" } else { "inviter" });
        std::fs::create_dir(&case)?;
        let name = if joined { "joined" } else { "inviter" };
        let mut a = Profile::acquire(&seed.join(name).join("A/profile"))?;
        ensure!(
            serde_json::to_value(a.ready()?)? == baseline[name]["A_public"],
            "Seed account identity drift"
        );
        let mut b = create(&case.join("C/profile")).await?;
        let relay = account_network::HostNetwork::load(
            &a.home,
            &a.ready()?,
            a.header
                .network_digest
                .as_ref()
                .context("Original endpoint")?,
        )?
        .relay
        .clone();
        let mut endpoints = Vec::new();
        for profile in [&mut a, &mut b] {
            let existing = profile.header.network_digest.clone();
            let network = if let Some(digest) = existing.as_ref() {
                account_network::HostNetwork::load(&profile.home, &profile.ready()?, digest)?
            } else {
                account_network::HostNetwork::fresh(&profile.ready()?, relay.clone(), false)?
            };
            let raw: [u8; 32] = kilogram_runtime_ipc::ordered2::id(&network.key)?;
            endpoints.push(SecretKey::from_bytes(&raw).public());
            if existing.is_none() {
                network.save_new(&profile.home)?;
                profile.pin_network(hash(&model::read(
                    &profile.home.join("peer-network.sealed"),
                    16 * 1024,
                )?))?;
            }
        }
        let mut af = Fixture::open(a, false).await?;
        let mut bf = Fixture::open(b, false).await?;
        let result=async {
            let ar=pair_record(&af.host,&bf.profile,joined,endpoints[1])?;
            let mut br=pair_record(&bf.host,&af.profile,!joined,endpoints[0])?;
            br.relationship=ar.relationship.clone();br.home=bf.profile.home.join("contacts").join(&ar.relationship);
            br.record.invitation=ar.record.invitation.clone();br.record.contexts=ar.record.contexts.clone();br.record.public=Some(bf.profile.ready()?.pair(ar.record.contexts.clone())?);
            // Both are valid captured post-exchange peers; B is deliberately
            // left unapproved too, so no remote signatures precede the UI.
            br.record.peer=Some(identity(&af.profile)?);
            let bs=account_network::open_pair(&bf.profile.ready()?,&kilogram_first_dialog::account::relationship(&br.record.invitation,&br.record.contexts)?,&br.record.contexts,&ar.sealed_network);
            // A's seal MUST NOT open for B; construct B's own exact binding.
            ensure!(bs.is_err(),"Cross-account seal accepted");
            let as_=account_network::open_pair(&af.profile.ready()?,&ar.relationship,&ar.record.contexts,&ar.sealed_network)?;
            let state=PeerNetwork{version:2,initiator:!joined,token:as_.token.clone(),relay:as_.relay.clone(),peer:Some(endpoints[0].to_string()),peer_address:None,diagnostic_relay_only:false};
            br.sealed_network=account_network::seal_pair(&bf.profile.ready()?,&br.relationship,&br.record.contexts,&state)?;
            let ga=af.host.client.command(json!({"op":"catalogue"})).await?["generation"].as_u64().context("Generation A")?;
            let gb=bf.host.client.command(json!({"op":"catalogue"})).await?["generation"].as_u64().context("Generation B")?;
            let ap=display::persist_pair(&af.host,ar.clone(),ga).await?;
            display::persist_pair(&bf.host,br,gb).await?;
            if !joined {
                let mut l=ap.local.lock().map_err(|_|anyhow::anyhow!("Local"))?;
                let candidate=Artifact{version:1,kind:Kind::Reply,mode:"ordered-dialog-v2".into(),invitation:ar.record.invitation.clone(),contexts:ar.record.contexts.clone(),sender:identity(&bf.profile)?,recipient:Some(artifact::Recipient{account:af.host.doc.public.account_id,device:af.host.doc.public.device_id})};
                l.request_approval(endpoints[1],&candidate)?;drop(l);
                display::show_initial(&af.host)?;af.ingress.line("/accept".into())?;let action=take(&af.host)?;let h=af.host.clone();
                ensure!(tokio::task::spawn_blocking(move||display::approve_action(&h,&action,||bail!("controlled interruption after actual network CAS"))).await?.is_err(),"Gap not reached");
            }
            let store=scoped_store(&af.host,&ar.relationship).await?;
            let pending=tokio::task::spawn_blocking(move||store.load()).await??;
            ensure!(!pending.approved&&pending.record.peer.is_some()&&pending.record.consent.is_none(),"Not exact unsigned pending subject");
            proof.push(json!({"gap":if joined{"joined"}else{"inviter"},"A":af.profile.home,"B":bf.profile.home,"A_public":af.profile.ready()?,"B_public":bf.profile.ready()?,"pending":pending,"real_owner_CAS":true,"modelled_IO_interruption":true}));
            Ok::<_,anyhow::Error>(())
        }.await;
        let ac = af.close().await;
        let bc = bf.close().await;
        result?;
        ac?;
        bc?;
    }
    atomic(
        &out.join("fixtures.json"),
        &serde_json::to_vec_pretty(&proof)?,
    )?;
    println!(
        "PUBLIC_APPROVAL_GAPS_PREPARED exact_profiles={} actual_CAS=true ordinary_closed=true",
        out.display()
    );
    Ok(())
}
