//! One account owner and authenticated local catalogue, ready before networking.
use super::runtime::{Handle2, owner_thread, spawn_manual, start_transport};
use super::*;
use kilogram_first_dialog::account::PairRecord;
use kilogram_runtime_ipc::account3::{ContextRef3, Profile3Document};
use kilogram_runtime_ipc::{RuntimeIpcCommand, RuntimeIpcResponse, RuntimeIpcServer};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::{path::Path, sync::atomic::Ordering, time::Duration};
use tokio::sync::watch;

mod commands;
mod image_preview;
#[cfg(all(test, feature = "verification-scoped-fixture"))]
pub(super) struct ImagePreviewFixture(image_preview::Slot);
#[cfg(all(test, feature = "verification-scoped-fixture"))]
impl ImagePreviewFixture {
    pub(super) fn new(instance: Id) -> Self {
        Self(image_preview::Slot::new(instance))
    }
    pub(super) fn maintain(&mut self) {
        self.0.maintain();
    }
    pub(super) async fn dispatch(
        &mut self,
        handle: &Handle2,
        request: kilogram_runtime_ipc::account3::preview::Request,
    ) -> Result<Vec<u8>> {
        self.0.dispatch(handle, request).await
    }
}
#[cfg(test)]
pub(super) use commands::fixture_search_open;
pub use commands::migrate;

/// No file/header mutation. Acquire and release the actual old writer lease
/// before its public downgrade fence can be created by the retained Setup.
pub fn legacy_preflight(setup: &kilogram_first_dialog::model::Setup) -> Result<u64> {
    ensure!(
        !setup.pre_spawn_cleanup_unconfirmed(),
        "Legacy helper cleanup not confirmed"
    );
    let info = setup.ready()?;
    let profile = kilogram_first_dialog::connection::legacy_profile(setup)?;
    let defaults = db::Config::default();
    ensure!(
        profile.logical_quota == Some(defaults.logical_quota)
            && profile.physical_quota == Some(defaults.physical_quota),
        "Unsupported legacy capacity projection; preserve it"
    );
    ensure!(
        setup
            .record
            .connection
            .as_ref()
            .and_then(|s| s.last_outcome.as_deref())
            == Some("graceful-stop"),
        "Conclusive legacy runtime closure required"
    );
    let mut repo = db::RuntimeRepository::open(
        kilogram_state::StateDirectoryLock::acquire(&info.state_dir)?,
        db::ExpectedOwner {
            account: *info.account_id.as_bytes(),
            claim: parse_id(&info.claim)?,
        },
        defaults,
    )?;
    ensure!(
        !repo.is_contacts(),
        "Legacy preflight cannot adopt a converted layout"
    );
    let p = repo.profile()?;
    ensure!(
        p.account == *info.account_id.as_bytes()
            && p.enrollment.device == *info.device_id.as_bytes()
            && p.contexts
                == [
                    parse_id(&setup.record.contexts[0])?,
                    parse_id(&setup.record.contexts[1])?
                ],
        "Legacy account/context source binding"
    );
    let saved = setup
        .record
        .peer
        .as_ref()
        .context("Resolve the original legacy contact before adding another")?;
    let pin = p
        .peer
        .as_ref()
        .context("Uninstalled legacy contact cannot be converted as active")?;
    let credential = wire::ParsedCredentialBundle::parse(&kilogram_first_dialog::artifact::unhex(
        &saved.credential,
        16 * 1024,
    )?)?
    .verify_root()?;
    ensure!(
        pin.account == *saved.account.as_bytes() && pin.certificate == credential.cert_ref(),
        "Legacy peer source binding"
    );
    for c in 0..2 {
        let s = repo.snapshot(c)?;
        ensure!(
            wire::ParsedConsent2::parse(&s.spec.consent)?.origin() == &wire::Origin::Fresh,
            "Unsupported legacy context origin"
        );
        repo.frontiers(c)?;
    }
    let generation = repo.generation();
    // Runs the REAL native/key/scope restoration checks without any endpoint.
    let owner = owner::Owner2::new(
        repo,
        route(&Profile3Document {
            version: 3,
            profile_mode: kilogram_bootstrap_contract::ACCOUNT_BOOTSTRAP_MODE.into(),
            home: setup.home.clone(),
            public: kilogram_bootstrap_contract::AccountBootstrapPublic::from_pair(&info)?,
            ipc_file: setup.home.join("account-connection/ipc.json"),
            locator_directory: setup.home.join("account-connection/locators"),
            route: profile.route,
        })?,
        vec![0, 1],
    )?;
    drop(owner);
    Ok(generation)
}

struct OwnerLifetime {
    handle: Handle2,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl OwnerLifetime {
    fn finish(&mut self) -> Result<()> {
        self.handle.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("account owner join failed"))?;
        }
        Ok(())
    }
}
impl Drop for OwnerLifetime {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
struct NetworkLifetime(tokio::task::AbortHandle);
impl Drop for NetworkLifetime {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn route(
    doc: &Profile3Document,
) -> Result<kilogram_transport_iroh::ordered2::FreshRoute2> {
    use kilogram_runtime_ipc::ordered2::ProfileRoutePolicy2 as P;
    use kilogram_transport_iroh::{
        RoutePolicy,
        ordered2::{FreshRoute2, RouteConfig2},
    };
    if let Some(raw) = std::env::var_os("KILOGRAM_RECOVERY_TEST_DHT") {
        #[cfg(not(debug_assertions))]
        {
            drop(raw);
            anyhow::bail!("Recovery qualification requires the verification image");
        }
        #[cfg(debug_assertions)]
        {
            ensure!(std::env::var("KILOGRAM_GUI_QUALIFICATION").is_ok_and(|value| value == "1")
                && matches!(doc.route.policy, P::DirectOnly) && doc.route.relay.is_none(),
                "Isolated GUI recovery requires a direct loopback profile");
            crate::peer_chat::desktop::qualification_home(&doc.home)?;
            let route = FreshRoute2::isolated_loopback(doc.route.bind.context("Missing isolated bind")?)?;
            super::recovery_topology::isolated(&raw, &route)?;
            return Ok(route);
        }
    }
    FreshRoute2::new(
        RouteConfig2 {
            policy: match doc.route.policy {
                P::Auto => RoutePolicy::Auto,
                P::DirectOnly => RoutePolicy::DirectOnly,
                P::RelayOnly => RoutePolicy::RelayOnly,
            },
            bind: doc.route.bind,
            relay: doc.route.relay.clone(),
        },
        None,
    )
}
pub async fn run_file(path: &Path) -> Result<()> {
    let doc: Profile3Document =
        serde_json::from_slice(&shared_admin::read_public(path, 32 * 1024)?)?;
    run(doc).await
}
pub async fn run(doc: Profile3Document) -> Result<()> {
    let _diagnostic_report = timing::Report;
    doc.validate()?;
    kilogram_first_dialog::account::verify_receipt(&doc.public)?;
    let route = route(&doc)?;
    route.effective()?;
    let root = std::fs::canonicalize(&doc.public.state_dir)?;
    hooks::validate(&root)?;
    ensure!(
        std::fs::canonicalize(&doc.home)? == doc.home,
        "account home binding"
    );
    for path in [&doc.ipc_file, &doc.locator_directory] {
        ensure!(
            path.starts_with(&doc.home)
                && !path.starts_with(&root)
                && !path.starts_with(&doc.public.account_root_dir),
            "account IPC outside keys/state"
        );
    }
    let mut repo = db::RuntimeRepository::open(
        kilogram_state::StateDirectoryLock::acquire(&doc.public.state_dir)?,
        db::ExpectedOwner {
            account: *doc.public.account_id.as_bytes(),
            claim: parse_id(&doc.public.claim)?,
        },
        db::Config::default(),
    )?;
    ensure!(
        repo.is_contacts(),
        "Account runtime refuses legacy/unknown layout"
    );
    let material = repo.device_material()?;
    ensure!(
        material.enrollment.device == *doc.public.device_id.as_bytes(),
        "account Device pin"
    );
    let enabled = repo.registered_context_slots()?;
    let mut owner = owner::Owner2::new(repo, route, enabled)?;
    owner.recovery_root_dir = Some(doc.public.account_root_dir.clone());
    let account = doc.public.account_id;
    // Neither control nor data bind is a prerequisite for local authenticated IPC.
    let instance = shared_admin::random()?;
    let (ipc, mut work) =
        RuntimeIpcServer::start_ordered2(doc.ipc_file.clone(), account, owner.device()).await?;
    let (handle, thread) = owner_thread(owner)?;
    let mut lifetime = OwnerLifetime {
        handle: handle.clone(),
        thread: Some(thread),
    };
    let (stop, stopping) = watch::channel(false);
    let network_handle = handle.clone();
    let network_doc = doc.clone();
    let mut network =
        tokio::spawn(async move { network(network_doc, network_handle, instance, stopping).await });
    let _network_lifetime = NetworkLifetime(network.abort_handle());
    eprintln!(
        "account_local_ready pid={} instance={}",
        std::process::id(),
        hex(&instance)
    );
    let mut network_done = None;
    let mut primary = None;
    let mut image_preview = image_preview::Slot::new(instance);
    loop {
        tokio::select! {
            outcome=&mut network,if network_done.is_none()=>{
                network_done=Some(outcome);
                // A fatal transport/config/query failure is not an offline label.
                primary=Some(anyhow::anyhow!("account network task ended unexpectedly"));break;
            }
            request=work.recv()=>{
                let Some(work)=request else{break;};let (command,response)=work.into_parts();
                let shutdown=matches!(command,RuntimeIpcCommand::Shutdown);
                let result=match command{
                    RuntimeIpcCommand::Shutdown=>RuntimeIpcResponse::ShutdownAccepted,
                    RuntimeIpcCommand::OrderedDialog{request}=>{
                        let reply = match kilogram_runtime_ipc::account3::preview::decode_request(&request) {
                            Ok(Some(request)) => image_preview.dispatch(&handle, request).await,
                            Ok(None) => {
                                let context=doc.clone();
                                handle.call(move|owner|commands::frame(owner,&request,instance,&context)).await
                            }
                            Err(error) => Err(error),
                        };
                        match reply {
                            Ok(response)=>RuntimeIpcResponse::OrderedDialog{response},
                            Err(error)=>RuntimeIpcResponse::Error{message:format!("{error:#}")}
                        }
                    }
                    _=>RuntimeIpcResponse::Error{message:"Account IPC requires an explicit scoped command".into()}
                };
                let _=response.send(result);if shutdown{break;}
            }
            _ = image_preview.maintain_when_ready() => {}
            _ = handle.finished() => {
                primary = Some(anyhow::anyhow!("account owner stopped unexpectedly"));
                break;
            }
        }
    }
    drop(image_preview);
    stop.send_replace(true);
    let network_result = match network_done {
        Some(done) => done,
        None => network.await,
    }
    .context("account network join")
    .and_then(|v| v);
    let owner_result = lifetime.finish();
    let ipc_result = ipc.shutdown().await;
    let resources = handle.resources.snapshot();
    eprintln!(
        "account_final network_ok={} owner_ok={} ipc_ok={} resources={}",
        network_result.is_ok(),
        owner_result.is_ok(),
        ipc_result.is_ok(),
        resources
    );
    if let Some(error) = primary {
        return Err(error.context(format!(
            "cleanup network={network_result:?} owner={owner_result:?} ipc={ipc_result:?}"
        )));
    }
    network_result?;
    owner_result?;
    ipc_result?;
    ensure!(
        resources["connections"] == 0
            && resources["handshakes"] == 0
            && resources["peer_connections"] == 0
            && resources["mailbox"] == 0,
        "Account resources did not drain: {resources}"
    );
    Ok(())
}
fn retryable(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<iroh::endpoint::BindError>(),Some(iroh::endpoint::BindError::Sockets{source,..})
        if matches!(source.kind(),std::io::ErrorKind::AddrInUse|std::io::ErrorKind::AddrNotAvailable|std::io::ErrorKind::NetworkUnreachable|std::io::ErrorKind::NotConnected))
}
async fn network(
    doc: Profile3Document,
    handle: Handle2,
    instance: Id,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let route = route(&doc)?;
    let mut changed = handle.catalogue_changes.subscribe();
    // The local catalogue is already owned/authenticated. The frontend first
    // verifies its retained account network object and metadata, then enables
    // this ONE prevalidated endpoint, without a second writer or new config.
    loop {
        if handle
            .call(|owner| Ok(owner.account_network_requested))
            .await?
        {
            break;
        }
        tokio::select! {biased;_=stop.wait_for(|v|*v)=>return Ok(()),_=changed.changed()=>{}}
    }
    let mut last = None;
    let (files, group_files, channels, revisions, scoped, replies, reactions) = handle.call(|owner| {
        let files = owner.files.is_some();
        let group_files = files && owner.repository.group_files_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let channels = owner.repository.channels_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let revisions = owner.repository.revisions_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let scoped = owner.repository.scoped_identity_layout().is_ok_and(|layout| layout.upgrade.is_some());
        let replies = owner.repository.replies_layout()?.upgrade.is_some();
        let reactions = owner.repository.reactions_layout()?.upgrade.is_some();
        Ok((files, group_files, channels, revisions, scoped, replies, reactions))
    }).await?;
    let endpoint = loop {
        let bound = tokio::select! {biased;_=stop.wait_for(|v|*v)=>return Ok(()),bound=kilogram_transport_iroh::ordered2::bind_account_revisions(&route, files, group_files, channels, revisions)=>bound};
        match bound {
            Ok(endpoint) => break endpoint,
            Err(error) if retryable(&error) => {
                handle
                    .call(|owner| {
                        owner.account_network_waiting = true;
                        Ok(())
                    })
                    .await?;
                let message = format!("{error:#}");
                if last.as_ref() != Some(&message) {
                    eprintln!("account_data_wait {message}");
                    last = Some(message);
                }
                tokio::select! {_=stop.wait_for(|v|*v)=>return Ok(()),_=tokio::time::sleep(Duration::from_secs(1))=>{}}
            }
            Err(error) => return Err(error),
        }
    };
    let recovery_route_supported = scoped
        && route.lan().is_none()
        && route.effective()? != kilogram_transport_iroh::RoutePolicy::RelayOnly;
    let mut tasks = tokio::task::JoinSet::new();
    let budget = start_transport(
        &mut tasks,
        &handle,
        &endpoint,
        None,
        &[],
        None,
        stop.clone(),
    );
    let budget = if recovery_route_supported {
        budget.reserve_incoming_handshake()
    } else {
        budget
    };
    if scoped {
        kilogram_transport_iroh::ordered2::enable_scoped_identity(&endpoint, files, group_files, channels, revisions, replies, reactions);
    }
    let mut recovery_advertised = false;
    let (routes_stop, routes_stopping) = watch::channel(false);
    let mut recovery_worker = None;
    let mut started = [false; MAX_CONTEXTS];
    let result=async{
        use iroh::Watcher;
        let mut addresses = endpoint.watch_addr();
        let initial_address = addresses.get();
        handle.call(move|owner|{owner.endpoint=Some((instance,initial_address));owner.account_network_waiting=false;Ok(())}).await?;
        loop{
            drop(changed.borrow_and_update());
            let address = addresses.get();
            let (active, recovery, deadline)=handle.call(move|owner|{
                let mut active=Vec::new();
                let mut deadlines = Vec::new();
                for c in owner.enabled.clone(){
                    if !owner.repository.installed(c)?||!owner.repository.relationship_ready(c)?{continue;}
                    active.push(c);
                    // A blocked/expired pair does not suppress another pair's publication.
                    if owner.require(c,false).is_ok()&&owner.locator_needs_rotation(c,instance,&address)?{
                        owner.rotate_locator(c,instance,&address)?;
                    }
                    if let Some(at) = owner.publication_deadline(c)? {
                        deadlines.push(at);
                    }
                }
                active.sort_by_key(|&context| (owner.mixed_standby(context), context));
                let preparing_room = recovery_route_supported && now().is_ok_and(|wall| owner.room_preparation_listener_needed(wall));
                let recovery = recovery_route_supported && !owner.needs_reopen && (preparing_room
                    || owner.repository.recovery_settings().is_ok_and(|settings| settings.allows_network())
                    || now().is_ok_and(|wall| wall < owner.recovery_preparation_until)
                );
                if recovery {
                    deadlines.extend(owner.room_preparation_deadline());
                    deadlines.push(owner.recovery_preparation_until);
                }
                Ok((active, recovery, owner_idle::wall_deadline(deadlines, now()?)))
            }).await?;
            if recovery != recovery_advertised {
                kilogram_transport_iroh::ordered2::enable_account_recovery(
                    &endpoint, files, group_files, channels, revisions, replies, reactions, recovery,
                );
                recovery_advertised = recovery;
            }
            if recovery && recovery_worker.is_none() {
                recovery_worker = Some(tokio::spawn(super::account_rendezvous::run(
                    handle.clone(), route.clone(), endpoint.clone(), instance, routes_stopping.clone(),
                )));
            }
            for c in active{if !started[context_index(c)]{spawn_manual(&mut tasks,&handle,&endpoint,c,&budget,stop.clone());started[context_index(c)]=true;}}
            tokio::select!{biased;
                _=stop.wait_for(|v|*v)=>break,
                next=tasks.join_next(),if !tasks.is_empty()=>{if let Some(result)=next{result?;anyhow::bail!("account transport worker ended unexpectedly");}},
                change=changed.changed()=>{change.context("account context watch closed")?;},
                update=addresses.updated()=>{update.context("account endpoint stopped")?;},
                _=owner_idle::wait_until(deadline)=>{}
            }
        }Ok::<_,anyhow::Error>(())
    }.await;
    routes_stop.send_replace(true);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    let recovery_result = match recovery_worker {
        Some(worker) => worker.await.context("Recovery discovery worker join").and_then(|result| result),
        None => Ok(()),
    };
    endpoint.close().await;
    let reset = handle
        .call(|owner| {
            owner.invalidate();
            owner.endpoint = None;
            Ok(())
        })
        .await;
    result?;
    reset?;
    recovery_result?;
    Ok(())
}
