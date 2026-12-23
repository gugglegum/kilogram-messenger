//! One retained account owner. A Pair contains public/DPAPI-bound projections,
//! never another repository, child, profile lease or private identity.
use super::*;
use kilogram_first_dialog::account::{AccountMessenger, PairRecord, Profile, RuntimePairStore, ScopedDirectContact};
use kilogram_first_dialog::connection::account::AccountSession;
use kilogram_runtime_ipc::account3::{Client3, ContextRef3, Profile3Document};
use kilogram_runtime_ipc::ordered2::{ProfileRoute2, ProfileRoutePolicy2};
use std::collections::BTreeMap;

#[path = "account/composers.rs"]
mod composers;
#[path = "account/control.rs"]
mod control;
#[path = "account/control_budget.rs"]
mod control_budget;
#[cfg(test)]
#[path = "account/correction_tests.rs"]
mod correction_tests;
#[path = "account/desktop.rs"]
mod desktop;
#[path = "account/display.rs"]
mod display;
#[path = "account/following.rs"]
mod following;
#[path = "account/scoped_control.rs"]
mod scoped_control;
#[path = "account/scoped_ceremony.rs"]
mod scoped_ceremony;
#[path = "account/scoped_fresh.rs"]
mod scoped_fresh;
#[path = "account/scoped_advance.rs"]
mod scoped_advance;
#[path = "account/scoped_upgrade.rs"]
mod scoped_upgrade;
pub(super) use scoped_control::ScopedNotice;
pub(crate) use scoped_fresh::recovery_contact_labels;
fn trace(stage: &str) {
    if cfg!(debug_assertions)
        && std::env::var("KILOGRAM_TEST_ACCOUNT_STAGES").is_ok_and(|v| v == "1")
    {
        eprintln!("account_stage {stage}");
    }
}

struct Pair {
    label: String,
    invitation_digest: String,
    contexts: [String; 2],
    home: PathBuf,
    local: Arc<Mutex<Local>>,
    messenger: Mutex<Option<AccountMessenger>>,
    upgrade: Mutex<()>,
}
impl Pair {
    fn with_messenger<T>(
        &self,
        host: &Host,
        id: &str,
        apply: impl FnOnce(&mut AccountMessenger) -> Result<T>,
    ) -> Result<T> {
        let mut slot = self
            .messenger
            .lock()
            .map_err(|_| anyhow::anyhow!("Send state unavailable"))?;
        if slot.is_none() {
            let l = self
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
            let setup = l.setup.as_ref().context("Scoped Setup")?;
            ensure!(
                setup.record.peer.is_some(),
                "Peer identity is not yet selected"
            );
            *slot = Some(AccountMessenger::new(
                setup,
                id,
                &host.doc,
                host.client.clone(),
                host.composer()?,
            )?);
        }
        apply(slot.as_mut().context("Scoped messenger")?)
    }
}
struct ScopedMessenger {
    contact: ScopedDirectContact,
    messenger: AccountMessenger,
}
type ScopedMessengerSlot = Arc<Mutex<Option<ScopedMessenger>>>;

struct Host {
    doc: Profile3Document,
    client: Client3,
    ownership: model::SetupOwnership,
    pairs: Mutex<BTreeMap<String, Arc<Pair>>>,
    /// Serializes Root-only helpers, not ordinary data/history or UI selection.
    signer: Mutex<()>,
    changes: Arc<tokio::sync::Notify>,
    endpoint: Mutex<Option<Endpoint>>,
    permits: control_budget::ControlBudget,
    policy: RoutePolicy,
    ui: Ui,
    helper_failed: AtomicBool,
    scoped_enabled: AtomicBool,
    scoped_new: Mutex<()>,
    scoped_messengers: Mutex<BTreeMap<String, ScopedMessengerSlot>>,
    composers: Mutex<Option<kilogram_first_dialog::composer::Handle>>,
}
impl Host {
    fn check_control_peer(&self, address: &EndpointAddr) -> Result<()> {
        check_address(address, self.doc.route.relay.as_deref().context("Маршрут аккаунта")?)?;
        self.check_fixture_control_peer(address)
    }

    fn check_fixture_control_peer(&self, address: &EndpointAddr) -> Result<()> {
        if self.policy == RoutePolicy::DirectOnly {
            ensure!(!address.addrs.is_empty() && address.addrs.iter().all(|transport|
                matches!(transport, iroh::TransportAddr::Ip(std::net::SocketAddr::V4(ip))
                    if ip.ip().is_loopback() && ip.port() != 0)),
                "The isolated account rejects non-loopback control addresses");
        }
        Ok(())
    }

    fn scoped_messenger_slot(&self, relationship: &str) -> Result<ScopedMessengerSlot> {
        let mut slots = self.scoped_messengers.lock()
            .map_err(|_| anyhow::anyhow!("Scoped send state unavailable"))?;
        if let Some(slot) = slots.get(relationship) {
            return Ok(slot.clone());
        }
        ensure!(slots.len() < 4, "Scoped send state capacity");
        let slot = Arc::new(Mutex::new(None));
        slots.insert(relationship.to_owned(), slot.clone());
        Ok(slot)
    }

    fn scoped_messenger_for<'a>(
        &self, slot: &'a mut Option<ScopedMessenger>, contact: &ScopedDirectContact,
    ) -> Result<&'a mut AccountMessenger> {
        if let Some(previous) = slot.as_mut()
            && previous.contact != *contact
        {
            // A real credential change is rare. Read the Owner's current
            // binding before replacing the process-local coordinator.
            ensure!(display::scoped_contacts(&self.catalogue()?)?.contains(contact),
                "Контекстная переписка изменилась");
            previous.messenger.refresh();
            ensure!(!previous.messenger.projection().has_unsettled_original(),
                "Сначала проверьте исходную отправку");
            *slot = None;
        }
        if slot.is_none() {
            let messenger = AccountMessenger::scoped(
                contact, &self.doc, self.client.clone(), self.composer()?,
            )?;
            *slot = Some(ScopedMessenger { contact: contact.clone(), messenger });
        }
        Ok(&mut slot.as_mut().context("Scoped send state unavailable")?.messenger)
    }

    fn with_scoped_messenger<T>(
        &self, contact: &ScopedDirectContact, apply: impl FnOnce(&mut AccountMessenger) -> Result<T>,
    ) -> Result<T> {
        let slot = self.scoped_messenger_slot(&contact.relationship)?;
        let mut state = slot.lock().map_err(|_| anyhow::anyhow!("Scoped send state unavailable"))?;
        apply(self.scoped_messenger_for(&mut state, contact)?)
    }

    fn composer(&self) -> Result<kilogram_first_dialog::composer::Handle> {
        self.composers
            .lock()
            .map_err(|_| anyhow::anyhow!("Composer ownership unavailable"))?
            .clone()
            .context("Composer not opened")
    }
    fn snapshot(&self) -> Result<Vec<(String, Arc<Pair>)>> {
        Ok(self
            .pairs
            .lock()
            .map_err(|_| anyhow::anyhow!("Account catalogue unavailable"))?
            .iter()
            .map(|(id, p)| (id.clone(), p.clone()))
            .collect())
    }
    fn helper_outcome(&self, l: &Local) -> Result<()> {
        if l.setup.as_ref().is_some_and(|s| {
            s.pre_spawn_cleanup_unconfirmed()
                || s.record.consent.as_ref().is_some_and(|s| s.cleanup_blocked)
                || s.record.renewal.as_ref().is_some_and(|s| s.cleanup_blocked)
        }) {
            self.helper_failed.store(true, Ordering::Release);
            self.ui.stop.store(true, Ordering::Release);
            bail!("Account helper cleanup unconfirmed; preserve the account")
        }
        Ok(())
    }
    fn load_pair(&self, id: &str) -> Result<Arc<Pair>> {
        self.ui.check_open()?;
        let store = RuntimePairStore::new(self.client.clone(), self.doc.clone(), id.into())?;
        let pair = store.load()?;
        let state = account_network::open_pair(
            &self.doc.public,
            id,
            &pair.record.contexts,
            &pair.sealed_network,
        )?;
        ensure!(
            state.relay == self.doc.route.relay.as_deref().context("Account relay")?
                && state.diagnostic_relay_only == (self.policy == RoutePolicy::RelayOnly),
            "Contact route differs from account"
        );
        let mut setup = Setup::scoped(
            pair.home.clone(),
            pair.record,
            &self.ownership,
            store.clone(),
        )?;
        // The account-global unknown helper gate cannot be bypassed by selecting
        // another pair or reopening the same catalogue.
        ensure!(
            !setup.pre_spawn_cleanup_unconfirmed()
                && !setup
                    .record
                    .consent
                    .as_ref()
                    .is_some_and(|s| s.cleanup_blocked)
                && !setup
                    .record
                    .renewal
                    .as_ref()
                    .is_some_and(|s| s.cleanup_blocked),
            "Contact helper cleanup unconfirmed"
        );
        if state.diagnostic_relay_only {
            connection::select_internet_relay_only_for_diagnostics(&mut setup, &state.relay)?;
        } else {
            connection::select_internet(&mut setup, &state.relay)?;
        }
        let ready = setup.record.consent.as_ref().is_some_and(|s| {
            s.final_artifact.is_some()
                && s.slots
                    .iter()
                    .all(|s| s.importing == consent::Outcome::Accepted)
        });
        let envelope = setup
            .record
            .consent
            .as_ref()
            .and_then(|s| s.final_artifact.as_ref())
            .map(|r| {
                Envelope::decode(&model::read(
                    &pair.home.join("consent").join(&r.name),
                    artifact::FILE_CAP,
                )?)
            })
            .transpose()?;
        let (_, public) = setup.export_terminal().map_err(anyhow::Error::from)?;
        let invitation_digest = hash(&public.encode()?);
        let messenger = if setup.record.peer.is_some() {
            Some(AccountMessenger::new(
                &setup,
                id,
                &self.doc,
                self.client.clone(),
                self.composer()?,
            )?)
        } else {
            None
        };
        let peer_identity = setup.record.peer.clone();
        let renewal = kilogram_first_dialog::renewal::outgoing(&setup);
        ensure!(
            pair.approved || !ready,
            "Installed contact without durable approval"
        );
        let mut local = Local {
            _ownership: self.ownership.clone(),
            home: pair.home.clone(),
            setup: Some(setup),
            state,
            legacy_key: None,
            account_store: Some(store),
            account_approved: Some(pair.approved),
            public: Public {
                artifact: public,
                consent: envelope,
                locators: None,
                address: None,
                renewal,
                scoped: None,
            },
            changes: self.changes.clone(),
            ui: self.ui.clone(),
            ready,
            chat_started: false,
            incoming: None,
            peer_identity,
            approval: None,
            incoming_renewal: None,
            renew_requested: false,
        };
        local.restore_account_approval()?;
        Ok(Arc::new(Pair {
            label: pair.label,
            invitation_digest,
            contexts: local
                .setup
                .as_ref()
                .context("Scoped Setup")?
                .record
                .contexts
                .clone(),
            home: pair.home.clone(),
            messenger: Mutex::new(messenger),
            upgrade: Mutex::new(()),
            local: Arc::new(Mutex::new(local)),
        }))
    }
    fn catalogue(&self) -> Result<Value> {
        let mut value = self.client.blocking(json!({"op":"catalogue"}))?;
        if let Ok(handle) = self.composer()
            && let Some(s) = handle.snapshot()
        {
            value["composer"] = json!({"available":s.available,"drafts":s.slots.iter().filter(|s|!s.text.is_empty()).count(),"generation":s.generation});
        }
        Ok(value)
    }
    fn catalogue_for_display(&self) -> Result<Value> {
        let mut value = self.catalogue()?;
        if self.scoped_enabled.load(Ordering::Acquire) {
            value["scoped_available"] = json!(true);
            let link = match scoped_fresh::project(self, &mut value) {
                Ok(link) => { value["scoped_problem"] = Value::Null; link }
                Err(error) => { value["scoped_problem"] = json!(error.to_string()); None }
            };
            if let Some(port) = &self.ui.desktop {
                port.scoped_link(link);
            }
        }
        Ok(value)
    }
    fn target(&self, id: &str, slot: usize, pair: &Pair) -> Result<ContextRef3> {
        let context = pair
            .contexts
            .get(slot)
            .context("Conversation slot")?
            .clone();
        Ok(ContextRef3 {
            relationship: id.into(),
            context,
        })
    }
    fn update(&self, id: &str, pair: &Pair, peer: EndpointId, mut public: Public) -> Result<Public> {
        let notice = public.scoped.take();
        {
            let mut l = pair
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
            if l.ready || l.chat_started {
                // Refresh/renewal ingress has no Root signing. Established B
                // cannot wait behind C's separate, explicit Root ceremony.
                l.update(peer, public)?;
                self.helper_outcome(&l)?;
                let reply = l.public.clone();
                drop(l);
                if let Some(notice) = notice {
                    scoped_control::import(self, id, pair, notice)?;
                }
                return Ok(reply);
            }
        }
        ensure!(notice.is_none(), "Scoped cutover requires an established legacy contact");
        let _signer = self
            .signer
            .lock()
            .map_err(|_| anyhow::anyhow!("Account signer unavailable"))?;
        let mut l = pair
            .local
            .lock()
            .map_err(|_| anyhow::anyhow!("Contact unavailable"))?;
        let result = l.update(peer, public);
        self.helper_outcome(&l)?;
        result?;
        Ok(l.public.clone())
    }
}

// The same Setup lock survives graceful old runtime closure, the public fence,
// the sole conversion commit and startup of the new account owner.
pub(super) async fn convert(setup: Setup, state: PeerNetwork) -> Result<Profile> {
    tokio::task::spawn_blocking(move || {
        let generation = crate::ordered_dialog::runtime2::account::legacy_preflight(&setup)?;
        let info = kilogram_bootstrap_contract::AccountBootstrapPublic::from_pair(&setup.ready()?)?;
        let relationship = kilogram_first_dialog::account::relationship(
            &setup.record.invitation,
            &setup.record.contexts,
        )?;
        let pair = PairRecord {
            version: 1,
            relationship: relationship.clone(),
            label: "Прежний собеседник".into(),
            home: setup.home.clone(),
            record: setup.record.clone(),
            approved: true,
            sealed_network: account_network::seal_pair(
                &info,
                &relationship,
                &setup.record.contexts,
                &state,
            )?,
        };
        let digest = hash(&model::read(
            &setup.home.join("peer-network.sealed"),
            16 * 1024,
        )?);
        let mut profile = Profile::from_legacy(setup, digest, pair, generation)?;
        crate::ordered_dialog::runtime2::account::migrate(&mut profile)?;
        Ok(profile)
    })
    .await?
}

fn route(
    home: &Path,
    info: kilogram_bootstrap_contract::AccountBootstrapPublic,
    relay: &str,
    diagnostic: bool,
) -> Profile3Document {
    Profile3Document {
        version: 3,
        profile_mode: kilogram_bootstrap_contract::ACCOUNT_BOOTSTRAP_MODE.into(),
        home: home.into(),
        public: info,
        ipc_file: home.join("account-connection/ipc.json"),
        locator_directory: home.join("account-connection/locators"),
        route: ProfileRoute2 {
            policy: if diagnostic {
                ProfileRoutePolicy2::RelayOnly
            } else {
                ProfileRoutePolicy2::Auto
            },
            bind: if diagnostic {
                None
            } else {
                Some(std::net::SocketAddr::from(([0, 0, 0, 0], 0)))
            },
            relay: Some(relay.into()),
            lan_peer_ipv4: None,
        },
    }
}

pub(super) async fn run(
    home: PathBuf,
    join: Option<String>,
    relay: Option<String>,
    diagnostic: bool,
    ui: Ui,
    upgraded: Option<(Profile, String)>,
) -> Result<()> {
    let (mut profile, first_command) = if let Some((profile, command)) = upgraded {
        (profile, Some(command))
    } else {
        (Profile::acquire(&home)?, None)
    };
    if profile.header.migration.is_some() {
        profile = tokio::task::spawn_blocking(move || -> Result<Profile> {
            crate::ordered_dialog::runtime2::account::migrate(&mut profile)?;
            Ok(profile)
        })
        .await??;
    }
    if profile.header.public.is_none() {
        let path = profile.header.workspace.clone();
        let claim = profile.header.local_id.clone();
        let cancel = ui.stop.clone();
        let bootstrap = ui.bootstrap_exe()?;
        if path.try_exists()? {
            profile.reconcile_created()?;
        } else {
            ui.emit("notice", "Создаётся ваш защищённый аккаунт…", Value::Null);
            let output = tokio::task::spawn_blocking(move || {
                helper::run_account(&bootstrap, &path, &claim, cancel)
            })
            .await??;
            profile.accept(output)?;
        }
    }
    if !profile.header.acknowledged {
        if let Some(words) = &profile.phrase {
            ui.emit("recovery", words.as_str(), Value::Null);
        } else {
            ui.emit("notice","Аккаунт уже создан. Слова не показываются повторно; продолжите только если сохранили их при создании.",Value::Null);
        }
        let prompt = ui.clone();
        tokio::task::spawn_blocking(move || {
            prompt.confirm(
                "Сохраните recovery words. Это один аккаунт для всех собеседников.",
                "/saved",
            )
        })
        .await??;
        profile.acknowledge()?;
    }
    let info = profile.ready()?;
    let requested = relay
        .as_deref()
        .map(str::to_owned)
        .or_else(|| {
            join.as_deref()
                .and_then(|s| Invitation::decode(s).ok())
                .map(|i| i.relay)
        })
        .unwrap_or_else(|| format!("https://{}/", iroh::defaults::prod::EU_RELAY_HOSTNAME));
    let host_network = if let Some(digest) = &profile.header.network_digest {
        let host = account_network::HostNetwork::load(&profile.home, &info, digest)?;
        ensure!(
            host.diagnostic_relay_only == diagnostic,
            "Saved diagnostic route differs"
        );
        if let Some(relay) = &relay {
            ensure!(
                relay.parse::<iroh::RelayUrl>()?.as_str() == host.relay,
                "Saved relay differs"
            );
        }
        host
    } else {
        let host = account_network::HostNetwork::fresh(
            &info,
            requested.parse::<iroh::RelayUrl>()?.to_string(),
            diagnostic,
        )?;
        if profile.home.join("peer-network.sealed").try_exists()? {
            let digest = hash(&model::read(
                &profile.home.join("peer-network.sealed"),
                16 * 1024,
            )?);
            account_network::HostNetwork::load(&profile.home, &info, &digest)?
        } else {
            host
        }
    };
    let mut doc = route(&profile.home, info, &host_network.relay, diagnostic);
    // Same application-local exclusive-socket fixture as control bind. This
    // affects only this disposable JSONL invocation; no route is persisted and
    // neither ordinary Auto nor strict RelayOnly can silently enter it.
    if let Some(raw) = std::env::var_os("KILOGRAM_TEST_PEER_DATA_BIND_ADDRESS") {
        ensure!(
            ui.diagnostic_input() && !diagnostic,
            "Data bind fixture requires JSONL or qualified disposable GUI, and Auto"
        );
        let address: std::net::SocketAddr =
            raw.to_str().context("Test data bind encoding")?.parse()?;
        ensure!(
            address.ip().is_loopback() && address.port() != 0,
            "Test data bind must be loopback/nonzero"
        );
        doc.route.bind = Some(address);
    }
    doc.validate()?;
    let mut start_doc = doc.clone();
    let isolated = std::env::var_os("KILOGRAM_RECOVERY_TEST_DHT").is_some();
    if isolated {
        let qualified = {
            #[cfg(debug_assertions)]
            { ui.qualification }
            #[cfg(not(debug_assertions))]
            { false }
        };
        ensure!(qualified && !diagnostic && relay.is_none(),
            "Loopback recovery requires the disposable qualified desktop");
        start_doc.route = ProfileRoute2 {
            policy: ProfileRoutePolicy2::DirectOnly,
            bind: Some(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            relay: None,
            lan_peer_ipv4: None,
        };
    }
    let cancel = ui.stop.clone();
    let runtime_cli = ui.cli_exe()?;
    let mut session =
        tokio::task::spawn_blocking(move || AccountSession::start(start_doc, &runtime_cli, cancel))
            .await??;
    let host = Arc::new(Host {
        doc,
        client: session.client.clone().context("Account IPC readiness")?,
        ownership: profile.ownership.clone(),
        pairs: Mutex::new(BTreeMap::new()),
        signer: Mutex::new(()),
        changes: Arc::new(tokio::sync::Notify::new()),
        endpoint: Mutex::new(None),
        permits: control_budget::ControlBudget::new(),
        policy: if isolated {
            RoutePolicy::DirectOnly
        } else if diagnostic {
            RoutePolicy::RelayOnly
        } else {
            RoutePolicy::Auto
        },
        ui: ui.clone(),
        helper_failed: AtomicBool::new(false),
        scoped_enabled: AtomicBool::new(false),
        scoped_new: Mutex::new(()),
        scoped_messengers: Mutex::new(BTreeMap::new()),
        composers: Mutex::new(None),
    });
    let mut composer_service = None;
    let initialized = (|| -> Result<Value> {
        ui.check_open()?;
        let catalogue = host.catalogue()?;
        if profile.header.network_digest.is_none() {
            ensure!(
                catalogue["pairs"].as_array().is_some_and(|p| p.is_empty()),
                "Existing contacts without a pinned account endpoint; preserve the profile"
            );
            if !profile.home.join("peer-network.sealed").try_exists()? {
                host_network.save_new(&profile.home)?;
            }
            let digest = hash(&model::read(
                &profile.home.join("peer-network.sealed"),
                16 * 1024,
            )?);
            profile.pin_network(digest)?;
        }
        composer_service = Some(composers::start(&host, &mut profile, &catalogue)?);
        Ok(catalogue)
    })();
    let result = async {
        let catalogue = initialized?;
        let composer = host.composer()?;
        let snapshot = composer.snapshot();
        let composer_available = snapshot.as_ref().is_some_and(|snapshot| snapshot.available);
        let replies_ready = profile.header.replies.as_ref().is_some_and(|reply| reply.ready);
        // An open failure has no document generation and the worker retains its
        // error until the next process start. A readable or still-loading store
        // must continue to verify its revision-draft token before normal startup.
        let history_only = replies_ready && snapshot.as_ref().is_some_and(|snapshot| {
            !snapshot.loading && !snapshot.available && snapshot.generation == 0
        });
        prepare_attachments(&host.client, &mut profile, composer_available).await?;
        prepare_groups(&host.client, &mut profile, composer.clone(), composer_available).await?;
        if profile.header.groups.as_ref().is_some_and(|group| group.ready) {
            prepare_group_files(&host.client, &mut profile).await?;
            prepare_channels(&host.client, &mut profile).await?;
            prepare_revisions(&host.client, &mut profile, composer, history_only).await?;
            if composer_available || profile.header.scoped_identity.is_some() {
                prepare_scoped_identity(&host.client, &mut profile).await?;
                prepare_reading(&host.client, &mut profile).await?;
                if composer_available || replies_ready {
                    prepare_replies(&host.client, &mut profile).await?;
                    if composer_available || profile.header.reactions.is_some() {
                        prepare_reactions(&host.client, &mut profile).await?;
                        prepare_forwarding(&host.client, &mut profile).await?;
                        prepare_notifications(&host.client, &mut profile).await?;
                        prepare_recovery_continuity(&host.client, &mut profile).await?;
                    }
                } else {
                    ensure!(profile.header.replies.is_none(), "Replies initialization requires available protected composer");
                }
                host.scoped_enabled.store(true, Ordering::Release);
            }
        }
        let loading = host.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            for item in catalogue["pairs"].as_array().context("Account catalogue")? {
                loading.ui.check_open()?;
                let id = item["relationship"]
                    .as_str()
                    .context("Contact identifier")?;
                let pair = loading.load_pair(id)?;
                loading
                    .pairs
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Catalogue"))?
                    .insert(id.into(), pair);
            }
            Ok(())
        })
        .await??;
        host.client.command(json!({"op":"network-start"})).await?;
        let network = tokio::spawn(control::run(host.clone(), host_network));
        let follower = tokio::task::spawn_blocking({
            let host = host.clone();
            move || following::run(host)
        });
        let foreground = if ui.desktop.is_some() {
            Box::pin(desktop::run(host.clone())).await
        } else {
            Box::pin(display::run(host.clone(), join, first_command)).await
        };
        ui.stop.store(true, Ordering::Release);
        let network = network.await.context("Account control task")?;
        let follower = follower.await.context("Account history reader")?;
        foreground.and(network).and(follower)
    }
    .await;
    ui.stop.store(true, Ordering::Release);
    ui.prompts.selection.close();
    ui.prompts.clear();
    let abandoned_drafts = ui
        .desktop
        .as_ref()
        .is_some_and(|p| p.abandons_unsaved_drafts());
    let composer_stop = composer_service.as_mut().map_or(Ok(()), |s| {
        if abandoned_drafts {
            s.abandon_unsaved_drafts_and_finish()
        } else {
            s.finish()
        }
    });
    let composer_joined = composer_service.as_ref().is_none_or(|s| s.joined);
    let stop = tokio::task::spawn_blocking(move || {
        let stop = session.finish();
        drop(session);
        stop
    })
    .await?;
    ui.emit("account_closed","Аккаунт закрыт.",json!({"graceful":stop.graceful,"forced":stop.forced,"reaped":stop.reaped,"exit":stop.exit,"eof":stop.eof,"helper_cleanup_confirmed":!host.helper_failed.load(Ordering::Acquire),"composer_joined":composer_joined,"composer_drafts_abandoned":abandoned_drafts,"composer_flush_confirmed":!abandoned_drafts&&composer_stop.is_ok()}));
    let cleanup = if !stop.graceful {
        Err(anyhow::anyhow!("Account shutdown unconfirmed: {stop:?}"))
    } else if host.helper_failed.load(Ordering::Acquire) {
        Err(anyhow::anyhow!("Account helper cleanup unconfirmed"))
    } else {
        composer_stop
    };
    match (result, cleanup) {
        (Err(primary), Err(cleanup)) => {
            Err(primary.context(format!("Separate cleanup failure: {cleanup:#}")))
        }
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), cleanup) => cleanup,
    }
}

async fn prepare_attachments(client: &Client3, profile: &mut Profile, composer_available: bool) -> Result<()> {
    let layout = client.command(json!({"op":"attachment-layout"})).await?;
    let pending = match profile.header.attachments.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing attachment profile fence");
            if !composer_available {
                return Ok(());
            }
            profile.begin_attachments(
                layout["generation"].as_u64().context("Attachment predecessor generation")?,
                layout["digest"].as_str().context("Attachment predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,
        "source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Attachment profile/DB fence mismatch");
        return Ok(());
    }
    ensure!(composer_available, "Attachment initialization requires the existing composer");
    let completed = client.command(json!({"op":"initialize-attachments","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Attachment initialization readback mismatch");
    profile.finish_attachments(&pending)
}

async fn prepare_groups(client: &Client3, profile: &mut Profile,
    composer: kilogram_first_dialog::composer::Handle, composer_available: bool,
) -> Result<()> {
    let layout = client.command(json!({"op":"groups-layout"})).await?;
    let pending = match profile.header.groups.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing groups profile fence");
            if !composer_available || profile.header.version < 4 {
                return Ok(());
            }
            profile.begin_groups(
                layout["generation"].as_u64().context("Groups predecessor generation")?,
                layout["digest"].as_str().context("Groups predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,
        "source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Groups profile/DB fence mismatch");
        if composer_available {
            let token = pending.token.clone();
            tokio::task::spawn_blocking(move || composer.initialize_groups(token)).await??;
        }
        return Ok(());
    }
    ensure!(composer_available, "Groups initialization requires the existing composer");
    let token = pending.token.clone();
    tokio::task::spawn_blocking(move || composer.initialize_groups(token)).await??;
    let completed = client.command(json!({"op":"initialize-groups","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Groups initialization readback mismatch");
    profile.finish_groups(&pending)
}

async fn prepare_group_files(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"group-files-layout"})).await?;
    let pending = match profile.header.group_files.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing group files profile fence");
            profile.begin_group_files(
                layout["generation"].as_u64().context("Group files predecessor generation")?,
                layout["digest"].as_str().context("Group files predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,
        "source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Group files profile/DB fence mismatch");
        return Ok(());
    }
    let completed = client.command(json!({"op":"initialize-group-files","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Group files initialization readback mismatch");
    profile.finish_group_files(&pending)
}

async fn prepare_channels(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"channels-layout"})).await?;
    let pending = match profile.header.channels.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing channel profile fence");
            profile.begin_channels(
                layout["generation"].as_u64().context("Channel predecessor generation")?,
                layout["digest"].as_str().context("Channel predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,
        "source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Channel profile/DB fence mismatch");
        return Ok(());
    }
    let completed = client.command(json!({"op":"initialize-channels","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Channel initialization readback mismatch");
    profile.finish_channels(&pending)
}

async fn prepare_revisions(client: &Client3, profile: &mut Profile,
    composer: kilogram_first_dialog::composer::Handle, history_only: bool,
) -> Result<()> {
    let layout = client.command(json!({"op":"revisions-layout"})).await?;
    let pending = match profile.header.revisions.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing message revisions profile fence");
            profile.begin_revisions(
                layout["generation"].as_u64().context("Message revisions predecessor generation")?,
                layout["digest"].as_str().context("Message revisions predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Message revisions profile/DB fence mismatch");
        if !history_only {
            let token = pending.token.clone();
            tokio::task::spawn_blocking(move || composer.initialize_revisions(token)).await??;
        }
        return Ok(());
    }
    ensure!(!history_only, "Pending message revisions require the protected composer");
    let completed = client.command(json!({"op":"initialize-revisions","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Message revisions initialization readback mismatch");
    let token = pending.token.clone();
    tokio::task::spawn_blocking(move || composer.initialize_revisions(token)).await??;
    profile.finish_revisions(&pending)
}

async fn prepare_scoped_identity(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"scoped-identity-layout"})).await?;
    let pending = match profile.header.scoped_identity.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing scoped identity profile fence");
            profile.begin_scoped_identity(
                layout["generation"].as_u64().context("Scoped identity predecessor generation")?,
                layout["digest"].as_str().context("Scoped identity predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Scoped identity profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_SCOPED_INIT_STOP", "scoped", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-scoped-identity","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Scoped identity initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_SCOPED_INIT_STOP", "scoped", "vault-written")?;
    profile.finish_scoped_identity(&pending)
}

async fn prepare_reading(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"reading-layout"})).await?;
    let pending = match profile.header.reading.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing reading profile fence");
            profile.begin_reading(
                layout["generation"].as_u64().context("Reading predecessor generation")?,
                layout["digest"].as_str().context("Reading predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Reading profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_READING_INIT_STOP", "reading", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-reading","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Reading initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_READING_INIT_STOP", "reading", "vault-written")?;
    profile.finish_reading(&pending)
}

async fn prepare_replies(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"replies-layout"})).await?;
    let pending = match profile.header.replies.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing replies profile fence");
            profile.begin_replies(
                layout["generation"].as_u64().context("Replies predecessor generation")?,
                layout["digest"].as_str().context("Replies predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Replies profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_REPLIES_INIT_STOP", "replies", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-replies","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Replies initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_REPLIES_INIT_STOP", "replies", "vault-written")?;
    profile.finish_replies(&pending)
}

async fn prepare_reactions(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"reactions-layout"})).await?;
    let pending = match profile.header.reactions.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing reactions profile fence");
            profile.begin_reactions(
                layout["generation"].as_u64().context("Reactions predecessor generation")?,
                layout["digest"].as_str().context("Reactions predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Reactions profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_REACTIONS_INIT_STOP", "reactions", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-reactions","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Reactions initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_REACTIONS_INIT_STOP", "reactions", "vault-written")?;
    profile.finish_reactions(&pending)
}

async fn prepare_forwarding(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"forwarding-layout"})).await?;
    let pending = match profile.header.forwarding.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing forwarding profile fence");
            profile.begin_forwarding(
                layout["generation"].as_u64().context("Forwarding predecessor generation")?,
                layout["digest"].as_str().context("Forwarding predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Forwarding profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_FORWARDING_INIT_STOP", "forwarding", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-forwarding","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Forwarding initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_FORWARDING_INIT_STOP", "forwarding", "vault-written")?;
    profile.finish_forwarding(&pending)
}

async fn prepare_notifications(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"notifications-layout"})).await?;
    let pending = match profile.header.notifications.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing notifications profile fence");
            profile.begin_notifications(
                layout["generation"].as_u64().context("Notifications predecessor generation")?,
                layout["digest"].as_str().context("Notifications predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Notifications profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_NOTIFICATIONS_INIT_STOP", "notifications", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-notifications","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Notifications initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_NOTIFICATIONS_INIT_STOP", "notifications", "vault-written")?;
    profile.finish_notifications(&pending)
}

async fn prepare_recovery_continuity(client: &Client3, profile: &mut Profile) -> Result<()> {
    let layout = client.command(json!({"op":"recovery-continuity-layout"})).await?;
    let pending = match profile.header.recovery_continuity.clone() {
        Some(header) => header,
        None => {
            ensure!(layout["upgrade"].is_null(), "Missing recovery continuity profile fence");
            profile.begin_recovery_continuity(
                layout["generation"].as_u64().context("Recovery continuity predecessor generation")?,
                layout["digest"].as_str().context("Recovery continuity predecessor digest")?.to_owned(),
            )?
        }
    };
    let expected = json!({"source_generation":pending.source_generation,"source_digest":pending.source_digest,"token":pending.token});
    if pending.ready {
        ensure!(layout["upgrade"] == expected, "Recovery continuity profile/DB fence mismatch");
        return Ok(());
    }
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_RECOVERY_CONTINUITY_INIT_STOP", "recovery-continuity", "profile-written")?;
    let completed = client.command(json!({"op":"initialize-recovery-continuity","token":pending.token})).await?;
    ensure!(completed["upgrade"] == expected, "Recovery continuity initialization readback mismatch");
    #[cfg(debug_assertions)]
    interrupt_account_upgrade(profile, "KILOGRAM_TEST_RECOVERY_CONTINUITY_INIT_STOP", "recovery-continuity", "vault-written")?;
    profile.finish_recovery_continuity(&pending)
}

#[cfg(debug_assertions)]
fn interrupt_account_upgrade(profile: &Profile, variable: &str, exercise: &str, boundary: &str) -> Result<()> {
    if !std::env::var(variable).is_ok_and(|value| value == boundary)
        || !std::env::var("KILOGRAM_GUI_QUALIFICATION").is_ok_and(|value| value == "1")
    {
        return Ok(());
    }
    let allowed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    let home = profile.home.canonicalize()?;
    let relative = home.strip_prefix(allowed).context("Disposable scoped setup fixture required")?;
    ensure!(home.file_name().is_some_and(|name| name == "profile")
        && relative.components().next().is_some_and(|part|
            part.as_os_str().to_string_lossy().starts_with("gui-public-")),
        "Disposable scoped setup fixture required");
    anyhow::bail!("Controlled {exercise} initialization interruption: {boundary}");
}
