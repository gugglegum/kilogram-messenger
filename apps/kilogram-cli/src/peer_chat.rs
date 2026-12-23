//! One-invitation product path; existing signed consent, runtime owner and durable
//! send/history APIs remain authoritative. The control channel carries PUBLIC
//! setup/locator artifacts, never chat plaintext, account keys or recovery words.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use kilogram_first_dialog::{
    artifact::{self, Artifact, Kind},
    connection, consent,
    consent_artifact::Envelope,
    helper,
    model::{self, Setup},
};
use kilogram_transport_iroh::RoutePolicy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::time::timeout;
use zeroize::Zeroizing;
#[path = "peer_chat/account.rs"]
mod account;
pub(crate) use account::recovery_contact_labels;
#[path = "peer_chat/account_network.rs"]
mod account_network;
#[path = "peer_chat/availability.rs"]
mod availability;
#[path = "peer_chat/continuity.rs"]
mod continuity;
#[path = "peer_chat/decision.rs"]
mod decision;
#[path = "peer_chat/desktop.rs"]
pub(crate) mod desktop;
#[path = "peer_chat/local_discovery.rs"]
mod local_discovery;
#[path = "peer_chat/presentation.rs"]
mod presentation;
#[path = "peer_chat/reader.rs"]
mod reader;
#[path = "peer_chat/terminal.rs"]
mod terminal;
use account_network::PeerNetwork;
const ALPN: &[u8] = b"kilogram/peer-setup/1";
const CAP: usize = 1024 * 1024;
fn cli_exe() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("kilogram-cli.exe"))
}
fn terminal_text(text: &str) -> String {
    text.chars().flat_map(|c|{
        if c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            c.escape_default().collect::<Vec<_>>()
        }else{vec![c]}
    }).collect()
}

#[derive(Clone)]
struct Ui {
    jsonl: bool,
    input: Arc<Mutex<mpsc::Receiver<decision::Input>>>,
    stop: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    prompts: Arc<decision::Prompts>,
    progress: Arc<Mutex<presentation::Progress>>,
    upgrade: Arc<Mutex<Option<String>>>,
    account_status: Arc<Mutex<Option<Value>>>,
    tools: Option<crate::peer_app::ToolPaths>,
    desktop: Option<Arc<desktop::Port>>,
    #[cfg(debug_assertions)]
    qualification: bool,
}
#[derive(Debug)]
struct UserClosed;
impl std::fmt::Display for UserClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Closed by user")
    }
}
impl std::error::Error for UserClosed {}
fn user_result(result: Result<()>) -> Result<()> {
    match result {
        Err(error)
            if error.is::<UserClosed>()
                || error.downcast_ref::<helper::HelperError>()
                    == Some(&helper::HelperError::Cancelled) =>
        {
            Ok(())
        }
        other => other,
    }
}
impl Ui {
    fn diagnostic_input(&self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.jsonl || self.qualification
        }
        #[cfg(not(debug_assertions))]
        {
            self.jsonl
        }
    }
    fn cli_exe(&self) -> Result<PathBuf> {
        self.tools
            .as_ref()
            .map(|t| Ok(t.cli.clone()))
            .unwrap_or_else(cli_exe)
    }
    fn bootstrap_exe(&self) -> Result<PathBuf> {
        self.tools
            .as_ref()
            .map(|t| Ok(t.bootstrap.clone()))
            .unwrap_or_else(
                || Ok(std::env::current_exe()?.with_file_name("kilogram-bootstrap.exe")),
            )
    }
    fn new(jsonl: bool) -> Self {
        let (ui, ingress) = Self::channel(jsonl);
        std::thread::spawn(move || {
            let stdin = io::stdin();
            let mut input = stdin.lock();
            ingress.read_lines(&mut input);
        });
        ui
    }
    fn emit(&self, kind: &str, text: &str, value: Value) {
        self.report_rejected();
        self.emitted(kind, text, value);
    }
    fn report_rejected(&self) {
        let count = self.prompts.take_rejected();
        if count != 0 {
            self.emitted("operation_error","Ввод не принят: очередь занята. Текст не отправлен и не сохранён; повторите после отображения нужной переписки.",json!({"code":"input_queue_full","accepted":false,"queue_admission":false,"count":count}));
        }
    }
    fn emitted(&self, kind: &str, text: &str, value: Value) -> bool {
        if let Some(port) = &self.desktop {
            return port.emit(self, kind, text, value);
        }
        let stdout = io::stdout();
        let mut out = stdout.lock();
        let result = if self.jsonl {
            writeln!(out, "{}", json!({"type":kind,"text":text,"value":value}))
        } else {
            writeln!(
                out,
                "{}",
                terminal_text(presentation::normal_notice(kind, text, &value))
            )
        };
        let written = result.and_then(|()| out.flush()).is_ok();
        if !written {
            self.stop.store(true, Ordering::Release);
        }
        written
    }
    fn confirm(&self, text: &str, command: &str) -> Result<()> {
        if let Some(port) = &self.desktop {
            return port.confirm(self, text, command);
        }
        let input = self
            .input
            .lock()
            .map_err(|_| anyhow::anyhow!("Input unavailable"))?;
        self.check_open()?;
        let _scope = decision::Scope::new(self.prompts.clone());
        let _waiting = self.human_wait(command)?;
        let subject = hash(&serde_json::to_vec(&(command, text))?);
        self.prompts.publish_confirmation(command, &subject, || {
            self.emitted(
                "confirm",
                &format!("{text} Введите {command} для подтверждения или /quit."),
                json!({"command":command}),
            )
        })?;
        loop {
            self.check_open()?;
            match input.recv_timeout(Duration::from_millis(100)) {
                Ok(line) if line.as_str() == command => {
                    self.check_open()?;
                    if self.prompts.apply_confirmation(&line,command,&subject,&self.stop,||Ok(())).is_ok(){return Ok(());}
                    self.emit("notice",&format!("Предыдущее подтверждение устарело или введено до показа запроса. Для текущего решения введите {command}; /quit — выход."),Value::Null);
                }
                Ok(line) if line.as_str() == "/quit" => {
                    self.stop.store(true, Ordering::Release);
                    bail!(UserClosed)
                }
                Ok(_) => self.emit("notice", &format!("Для решения введите {command}; /help — подсказка, /quit — выход. Этот ввод ничего не подтвердил."), Value::Null),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => {
                    self.stop.store(true, Ordering::Release);
                    bail!(UserClosed)
                }
            }
        }
    }
    fn check_open(&self) -> Result<()> {
        self.report_rejected();
        if self.stop.load(Ordering::Acquire) || self.shutdown.load(Ordering::Acquire) {
            bail!(UserClosed)
        }
        Ok(())
    }
    async fn network<T>(&self, future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            result=future=>result,
            _=async {while !self.stop.load(Ordering::Acquire) && !self.shutdown.load(Ordering::Acquire){tokio::time::sleep(Duration::from_millis(50)).await;}}=>bail!(UserClosed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_contact_frontend_future_boundaries_fit_the_ordinary_windows_stack() {
        let (ui, _) = Ui::channel(true);
        let inner = run_inner(PathBuf::from("unused"), None, None, true);
        let account = account::run(PathBuf::from("unused"), None, None, false, ui, None);
        let sizes = [
            (
                "entry",
                std::mem::size_of_val(&run(PathBuf::from("unused"), None, None, true)),
            ),
            ("inner", std::mem::size_of_val(&inner)),
            ("account", std::mem::size_of_val(&account)),
        ];
        println!("ACCOUNT_FUTURE_SIZES {sizes:?}");
        for (name, size) in sizes {
            assert!(
                size < 64 * 1024,
                "{name} inline future consumes {size} bytes"
            );
        }
    }
    #[test]
    fn usable_peer_relay_diagnostic_is_explicit_and_backward_compatible() -> Result<()> {
        ensure!(!diagnostic_mode(None, true)? && !diagnostic_mode(None, false)?);
        ensure!(diagnostic_mode(Some("relay-only".into()), true)?);
        for value in ["", "auto", "direct-only", "relay-only "] {
            ensure!(diagnostic_mode(Some(value.into()), true).is_err());
        }
        ensure!(diagnostic_mode(Some("relay-only".into()), false).is_err());
        let old = json!({"version":2,"initiator":false,"key":"12".repeat(32),"token":"34".repeat(32),"relay":"https://relay.example/","peer":null,"peer_address":null});
        let mut state: NetworkState = serde_json::from_value(old.clone())?;
        ensure!(!state.diagnostic_relay_only && serde_json::to_value(&state)? == old);
        state.diagnostic_relay_only = true;
        let encoded = serde_json::to_vec(&state)?;
        ensure!(serde_json::from_slice::<NetworkState>(&encoded)?.diagnostic_relay_only);
        Ok(())
    }
    #[test]
    fn usable_peer_invitation_is_bounded_and_exact() -> Result<()> {
        let invitation = Invitation {
            version: 1,
            address: EndpointAddr::new(SecretKey::from_bytes(&[7; 32]).public()),
            token: "aa".repeat(32),
            digest: "bb".repeat(32),
            relay: "https://relay.example/".into(),
        };
        let encoded = invitation.encode()?;
        let decoded = Invitation::decode(&encoded)?;
        ensure!(
            decoded.address == invitation.address
                && decoded.token == invitation.token
                && decoded.digest == invitation.digest
        );
        for bad in [
            "not-an-invitation".to_owned(),
            encoded.clone() + " ",
            "x".repeat(16385),
        ] {
            ensure!(Invitation::decode(&bad).is_err());
        }
        for field in ["version", "token", "relay", "unknown"] {
            let mut value = serde_json::to_value(&invitation)?;
            match field {
                "version" => value[field] = 2.into(),
                "token" => value[field] = "0".into(),
                "relay" => value[field] = "http://127.0.0.1/".into(),
                _ => value[field] = true.into(),
            }
            let raw = format!(
                "kilogram://peer/{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value)?)
            );
            ensure!(Invitation::decode(&raw).is_err(), "accepted {field}");
        }
        Ok(())
    }
    #[test]
    fn usable_peer_capability_and_cancellation() -> Result<()> {
        ensure!(same_token(&"a".repeat(64), &"a".repeat(64)));
        for bad in [
            "a".repeat(63),
            "b".repeat(64),
            format!("{}b", "a".repeat(63)),
        ] {
            ensure!(!same_token(&"a".repeat(64), &bad));
        }
        let (ui, ingress) = Ui::channel(true);
        ingress.line("/quit".to_owned())?;
        ensure!(
            ui.confirm("Fixture consent", "/accept").is_err() && ui.stop.load(Ordering::Acquire)
        );
        Ok(())
    }
    #[test]
    fn usable_peer_confirmation_eof_and_stop_refuse_late_acceptance() -> Result<()> {
        for stopped in [false, true] {
            let (ui, ingress) = Ui::channel(true);
            if stopped {
                ingress.line("/accept".into())?;
                ingress.close();
            }
            drop(ingress);
            ensure!(ui.confirm("Fixture waiting", "/accept").is_err());
            ensure!(ui.stop.load(Ordering::Acquire));
        }
        Ok(())
    }
    #[tokio::test]
    async fn usable_peer_user_close_cancels_pending_network_without_late_action() -> Result<()> {
        let (ui, _ingress) = Ui::channel(true);
        let stop = ui.stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            stop.store(true, Ordering::Release);
        });
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            ui.network(std::future::pending::<Result<()>>()),
        )
        .await?;
        ensure!(result.as_ref().err().is_some_and(|e| e.is::<UserClosed>()));
        user_result(result)?;
        ensure!(user_result(Err(anyhow::anyhow!("real failure"))).is_err());
        ensure!(user_result(Err(helper::HelperError::CleanupUnconfirmed.into())).is_err());
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn usable_peer_transport_secret_uses_current_user_dpapi() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let state = NetworkState {
            version: 2,
            initiator: false,
            key: "12".repeat(32),
            token: "34".repeat(32),
            relay: "https://relay.example/".into(),
            peer: None,
            peer_address: None,
            diagnostic_relay_only: false,
        };
        state.save(temp.path())?;
        let raw = std::fs::read(temp.path().join("peer-network.sealed"))?;
        ensure!(
            !raw.windows(32)
                .any(|s| s == state.key.as_bytes().get(..32).unwrap_or_default())
        );
        let opened = NetworkState::load(temp.path())?;
        ensure!(opened.key == state.key && opened.token == state.token);
        let mut bad = raw;
        bad[0] ^= 1;
        std::fs::write(temp.path().join("peer-network.sealed"), bad)?;
        ensure!(NetworkState::load(temp.path()).is_err());
        Ok(())
    }
}
fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut out = tempfile::NamedTempFile::new_in(path.parent().context("Profile parent")?)?;
    out.write_all(bytes)?;
    out.as_file().sync_all()?;
    out.persist(path)?;
    Ok(())
}
fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
fn check_address(address: &EndpointAddr, relay: &str) -> Result<()> {
    ensure!(address.addrs.len() <= 16, "Peer address cap");
    for transport in &address.addrs {
        match transport {
            iroh::TransportAddr::Relay(url) => ensure!(
                url.as_str() == relay,
                "Peer relay differs from the explicitly selected relay"
            ),
            iroh::TransportAddr::Ip(ip) => ensure!(
                ip.port() != 0 && !ip.ip().is_unspecified() && !ip.ip().is_multicast(),
                "Invalid peer IP address"
            ),
            _ => bail!("Unsupported peer transport"),
        }
    }
    Ok(())
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkState {
    version: u8,
    initiator: bool,
    key: String,
    token: String,
    relay: String,
    peer: Option<String>,
    peer_address: Option<EndpointAddr>,
    #[serde(default, skip_serializing_if = "not_diagnostic")]
    diagnostic_relay_only: bool,
}
fn not_diagnostic(value: &bool) -> bool {
    !*value
}
fn diagnostic_mode(raw: Option<std::ffi::OsString>, jsonl: bool) -> Result<bool> {
    match raw {
        None => Ok(false),
        Some(value) => {
            ensure!(
                jsonl && value == "relay-only",
                "KILOGRAM_TEST_PEER_ROUTE requires JSONL and exact relay-only; use disposable profiles"
            );
            Ok(true)
        }
    }
}
impl Drop for NetworkState {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
        self.token.zeroize();
    }
}
impl NetworkState {
    fn save(&self, home: &Path) -> Result<()> {
        let raw = Zeroizing::new(serde_json::to_vec(self)?);
        #[cfg(windows)]
        let bytes = stellar_agent_windows_identity::dpapi_protect(&raw)?;
        #[cfg(not(windows))]
        let bytes = raw.to_vec();
        atomic(&home.join("peer-network.sealed"), &bytes)
    }
    fn load(home: &Path) -> Result<Self> {
        let bytes = model::read(&home.join("peer-network.sealed"), 16 * 1024)?;
        #[cfg(windows)]
        let raw = Zeroizing::new(stellar_agent_windows_identity::dpapi_unprotect(&bytes)?);
        #[cfg(not(windows))]
        let raw = Zeroizing::new(bytes);
        let state: Self = serde_json::from_slice(&raw)?;
        ensure!(
            state.version == 2,
            "Unsupported peer network state; preserve the profile"
        );
        kilogram_runtime_ipc::ordered2::id(&state.key)?;
        kilogram_runtime_ipc::ordered2::id(&state.token)?;
        if let Some(peer) = &state.peer {
            let _: EndpointId = peer.parse()?;
        }
        if let Some(address) = &state.peer_address {
            check_address(address, &state.relay)?;
        }
        ensure!(
            state
                .peer_address
                .as_ref()
                .is_none_or(|a| state.peer.as_deref() == Some(a.id.to_string().as_str())
                    && a.addrs.len() <= 16),
            "Saved peer address binding"
        );
        kilogram_protocol::ordered_dialog_v2::canonical_runtime_relay(&state.relay)?;
        Ok(state)
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invitation {
    version: u8,
    address: EndpointAddr,
    token: String,
    digest: String,
    relay: String,
}
impl Invitation {
    fn decode(text: &str) -> Result<Self> {
        ensure!(text.len() < 16 * 1024, "Invitation too large");
        let raw = URL_SAFE_NO_PAD.decode(
            text.strip_prefix("kilogram://peer/")
                .context("Expected kilogram invitation")?,
        )?;
        let invite: Self = serde_json::from_slice(&raw)?;
        ensure!(
            invite.version == 1 && invite.address.addrs.len() <= 16,
            "Invitation version/addresses"
        );
        kilogram_runtime_ipc::ordered2::id(&invite.token)?;
        kilogram_runtime_ipc::ordered2::id(&invite.digest)?;
        kilogram_protocol::ordered_dialog_v2::canonical_runtime_relay(&invite.relay)?;
        ensure!(
            invite.relay.starts_with("https://"),
            "Invitation relay requires HTTPS"
        );
        check_address(&invite.address, &invite.relay)?;
        Ok(invite)
    }
    fn encode(&self) -> Result<String> {
        Ok(format!(
            "kilogram://peer/{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?)
        ))
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Public {
    artifact: Artifact,
    consent: Option<Envelope>,
    locators: Option<String>,
    address: Option<EndpointAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renewal: Option<kilogram_first_dialog::renewal_wire::Packet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scoped: Option<account::ScopedNotice>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    token: String,
    public: Option<Public>,
}
struct Local {
    _ownership: model::SetupOwnership,
    home: PathBuf,
    setup: Option<Setup>,
    state: PeerNetwork,
    legacy_key: Option<Zeroizing<String>>,
    account_store: Option<Arc<kilogram_first_dialog::account::RuntimePairStore>>,
    /// None is the unchanged legacy path; account consent is never inferred
    /// from a known TLS endpoint, joined flag or an uncommitted UI ticket.
    account_approved: Option<bool>,
    public: Public,
    changes: Arc<tokio::sync::Notify>,
    ui: Ui,
    ready: bool,
    chat_started: bool,
    incoming: Option<String>,
    peer_identity: Option<kilogram_first_dialog::artifact::Identity>,
    approval: Option<(EndpointId, Artifact)>,
    incoming_renewal: Option<kilogram_first_dialog::renewal_wire::Packet>,
    renew_requested: bool,
}
fn wire_peer(
    identity: &kilogram_first_dialog::artifact::Identity,
) -> Result<kilogram_protocol::ordered_dialog_v2::RootVerifiedCredential> {
    Ok(
        kilogram_protocol::ordered_dialog_v2::ParsedCredentialBundle::parse(
            &kilogram_first_dialog::renewal_wire::public_payload(&identity.credential)?,
        )?
        .verify_root()?,
    )
}
fn create_account(
    home: &Path,
    selected: Option<Setup>,
    invite: Option<Artifact>,
    ui: &Ui,
) -> Result<Setup> {
    ui.check_open()?;
    let mut setup = if let Some(setup) = selected {
        Ok(setup)
    } else if let Some(invite) = invite {
        Setup::join_terminal(home, invite)
    } else {
        Setup::begin_terminal(home)
    }
    .map_err(|e| anyhow::anyhow!("Account unavailable: {e:?}; preserve existing profile"))?;
    if setup.incomplete {
        ui.phase_silent(presentation::Phase::Preparing);
        ui.emit(
            "notice",
            "Создаётся защищённый локальный аккаунт…",
            Value::Null,
        );
        let generation = setup.record.local_id.clone();
        let output = helper::run(
            &ui.bootstrap_exe()?,
            &setup.record.workspace,
            &setup.record.contexts,
            ui.stop.clone(),
        )?;
        setup.accept(output, &generation)?;
    }
    if !setup.record.acknowledged {
        if let Some(words) = &setup.phrase {
            ui.emit("recovery", words.as_str(), Value::Null);
        }
        ui.confirm(
            "Сохраните recovery words в безопасном месте. Они нужны для восстановления аккаунта.",
            "/saved",
        )?;
        ui.check_open()?;
        setup.acknowledge(true)?;
    }
    Ok(setup)
}
impl Local {
    fn restore_account_approval(&mut self) -> Result<()> {
        if self.account_approved != Some(false) {
            return Ok(());
        }
        let setup = self.setup.as_ref().context("Scoped Setup")?;
        let (Some(peer), Some(sender)) = (&self.state.peer, &setup.record.peer) else {
            return Ok(());
        };
        let own = setup.record.public.as_ref().context("Own identity")?;
        let candidate = Artifact {
            version: 1,
            mode: "ordered-dialog-v2".into(),
            kind: if setup.record.joined {
                Kind::Invite
            } else {
                Kind::Reply
            },
            invitation: setup.record.invitation.clone(),
            contexts: setup.record.contexts.clone(),
            sender: sender.clone(),
            recipient: (!setup.record.joined).then_some(artifact::Recipient {
                account: own.account_id,
                device: own.device_id,
            }),
        };
        candidate.validate()?;
        let endpoint = peer.parse()?;
        self.request_approval(endpoint, &candidate)
    }
    fn save_network(&self) -> Result<()> {
        if let Some(store) = &self.account_store {
            let setup = self.setup.as_ref().context("Scoped account Setup")?;
            store.save_network(
                &setup.record,
                account_network::seal_pair(
                    &store.profile.public,
                    &store.relationship,
                    &setup.record.contexts,
                    &self.state,
                )?,
            )
        } else {
            account_network::save_legacy(
                &self.home,
                self.legacy_key.as_ref().context("Legacy endpoint key")?,
                &self.state,
            )
        }
    }
    fn request_approval(&mut self, peer: EndpointId, artifact: &Artifact) -> Result<()> {
        if let Some((selected, candidate)) = &self.approval {
            ensure!(
                *selected == peer && candidate == artifact,
                "Another peer confirmation is pending"
            );
        } else {
            self.approval = Some((peer, artifact.clone()));
        }
        Ok(())
    }
    fn approve(&mut self, peer: EndpointId, candidate: &Artifact) -> Result<()> {
        self.approve_after_save(peer, candidate, || Ok(()))
    }
    fn approve_after_save(
        &mut self,
        peer: EndpointId,
        candidate: &Artifact,
        after_save: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        ensure!(!self.ui.stop.load(Ordering::Acquire), "Closing");
        ensure!(
            self.approval
                .as_ref()
                .is_some_and(|(p, a)| *p == peer && a == candidate),
            "Peer confirmation changed"
        );
        if !self.ready && !self.chat_started {
            let setup = self.setup.as_mut().context("Account setup unavailable")?;
            if !setup.record.joined {
                setup.select_reply(candidate.clone(), true)?;
            }
        }
        self.state.peer = Some(peer.to_string());
        self.save_network()?;
        after_save()?;
        if let Some(store) = &self.account_store {
            store.approve(
                &self
                    .setup
                    .as_ref()
                    .context("Scoped Setup unavailable")?
                    .record,
            )?;
            self.account_approved = Some(true);
        }
        self.approval = None;
        Ok(())
    }
    fn update(&mut self, peer: EndpointId, public: Public) -> Result<()> {
        ensure!(!self.ui.stop.load(Ordering::Acquire), "Closing");
        ensure!(public.scoped.is_none(), "Unrouted scoped control notice");
        ensure!(
            self.state
                .peer
                .as_deref()
                .is_none_or(|id| id == peer.to_string()),
            "Unexpected peer endpoint"
        );
        if let Some(address) = &public.address {
            ensure!(
                address.id == peer && address.addrs.len() <= 16,
                "Peer transport address binding"
            );
            check_address(address, &self.state.relay)?;
        }
        if self.account_approved == Some(false) {
            let setup = self.setup.as_ref().context("Scoped Setup")?;
            public.artifact.validate()?;
            if setup.record.joined {
                ensure!(
                    public.artifact.kind == Kind::Invite
                        && public.artifact.invitation == setup.record.invitation
                        && public.artifact.contexts == setup.record.contexts
                        && Some(&public.artifact.sender) == setup.record.peer.as_ref(),
                    "Unapproved invitation changed"
                );
            } else {
                setup.check_reply(&public.artifact)?;
            }
            self.request_approval(peer, &public.artifact)?;
            return Ok(());
        }
        if self.chat_started || self.ready {
            ensure!(
                self.public.artifact.invitation == public.artifact.invitation
                    && self.public.artifact.contexts == public.artifact.contexts
                    && self.peer_identity.as_ref() == Some(&public.artifact.sender),
                "Peer identity/context changed"
            );
            if self.state.peer.is_none() {
                self.request_approval(peer, &public.artifact)?;
                return Ok(());
            }
            if public.address.is_some() && self.state.peer_address != public.address {
                self.state.peer_address = public.address.clone();
                self.save_network()?;
            }
            if let Some(packet) = public.renewal {
                let mut peers = [
                    wire_peer(&self.public.artifact.sender)?,
                    wire_peer(self.peer_identity.as_ref().context("Saved peer")?)?,
                ];
                peers.sort_by_key(|p| *p.certificate().device_id().as_bytes());
                packet.verify(&peers, None)?;
                ensure!(
                    packet.body.invitation == self.public.artifact.invitation
                        && packet.body.contexts == self.public.artifact.contexts,
                    "Renewal conversation binding"
                );
                self.incoming_renewal = Some(packet);
            }
            self.incoming = public.locators;
            return Ok(());
        }
        let setup = self.setup.as_ref().context("Account setup unavailable")?;
        public.artifact.validate()?;
        if !setup.record.joined {
            setup.check_reply(&public.artifact)?;
            if self.state.peer.is_none() {
                self.request_approval(peer, &public.artifact)?;
                return Ok(());
            }
        } else {
            ensure!(
                public.artifact.kind == Kind::Invite
                    && public.artifact.invitation == setup.record.invitation
                    && Some(&public.artifact.sender) == setup.record.peer.as_ref(),
                "Invitation identity changed"
            );
        }
        if self.state.peer.is_none() {
            self.state.peer = Some(peer.to_string());
            self.save_network()?;
        }
        self.peer_identity = setup.record.peer.clone();
        if public.address.is_some() && self.state.peer_address != public.address {
            self.state.peer_address = public.address.clone();
            self.save_network()?;
        }
        if let Some(envelope) = public.consent {
            let setup = self.setup.as_mut().context("Account setup unavailable")?;
            consent::preview(setup, &envelope)?;
            consent::select(setup, &envelope)?;
        }
        let setup = self.setup.as_mut().context("Account setup unavailable")?;
        if consent::role(setup)? == 0
            && setup
                .record
                .consent
                .as_ref()
                .is_none_or(|s| s.slots.iter().any(|s| s.output.is_none()))
        {
            consent::execute(
                setup,
                &self.ui.cli_exe()?,
                consent::Action::Propose,
                self.ui.stop.clone(),
            )?;
        }
        if consent::role(setup)? == 1
            && setup
                .record
                .consent
                .as_ref()
                .is_some_and(|s| s.proposal.is_some() && s.final_artifact.is_none())
        {
            consent::execute(
                setup,
                &self.ui.cli_exe()?,
                consent::Action::Cosign,
                self.ui.stop.clone(),
            )?;
        }
        if setup
            .record
            .consent
            .as_ref()
            .is_some_and(|s| s.final_artifact.is_some())
        {
            consent::execute(
                setup,
                &self.ui.cli_exe()?,
                consent::Action::Import,
                self.ui.stop.clone(),
            )?;
            self.ready = true;
        }
        let envelope = if let Some(reference) = setup
            .record
            .consent
            .as_ref()
            .and_then(|s| s.final_artifact.as_ref())
        {
            Some(Envelope::decode(&model::read(
                &setup.home.join("consent").join(&reference.name),
                artifact::FILE_CAP,
            )?)?)
        } else if setup.record.consent.as_ref().is_some_and(|s| {
            consent::role(setup).ok() == Some(0) && s.slots.iter().all(|s| s.output.is_some())
        }) {
            Some(Envelope::decode(&model::read(
                &consent::export(setup)?,
                artifact::FILE_CAP,
            )?)?)
        } else {
            None
        };
        self.public.consent = envelope;
        self.incoming = public.locators;
        Ok(())
    }
}
fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |v, (a, b)| v | (a ^ b)) == 0
}
async fn receive(stream: &mut iroh::endpoint::RecvStream) -> Result<Vec<u8>> {
    Ok(timeout(Duration::from_secs(120), stream.read_to_end(CAP)).await??)
}
async fn respond(stream: &mut iroh::endpoint::SendStream, value: &Public) -> Result<()> {
    let raw = serde_json::to_vec(value)?;
    ensure!(raw.len() <= CAP, "Public exchange bound");
    stream.write_all(&raw).await?;
    stream.finish()?;
    Ok(())
}
struct ControlConnection(iroh::endpoint::Connection);
impl Drop for ControlConnection {
    fn drop(&mut self) {
        self.0.close(0u32.into(), b"bounded control exchange ended");
    }
}
async fn control_route(
    connection: &iroh::endpoint::Connection,
    policy: RoutePolicy,
    ui: &Ui,
    direction: &str,
) -> Result<()> {
    if policy == RoutePolicy::RelayOnly {
        let path = kilogram_transport_iroh::await_route_policy(
            connection,
            policy,
            Duration::from_secs(15),
        )
        .await?;
        ui.emit(
            "control_route",
            "Диагностика: setup/control через relay.",
            json!({"policy":"relay-only","selected":path.kind.as_str(),"direction":direction}),
        );
    }
    Ok(())
}
async fn serve(endpoint: Endpoint, local: Arc<Mutex<Local>>, ui: Ui, policy: RoutePolicy) {
    // A stalled/failed TLS attempt must not head-of-line block its successful
    // alternative path. At most two bounded exchanges; Local still serializes
    // account changes and admits only the selected peer/capability.
    let mut active = tokio::task::JoinSet::new();
    let last_notice = Arc::new(Mutex::new(None::<std::time::Instant>));
    while !ui.stop.load(Ordering::Acquire) {
        let available = active.len() < 2;
        let incoming = tokio::select! {v=endpoint.accept(),if available=>v,_=active.join_next(),if !active.is_empty()=>continue,_=tokio::time::sleep(Duration::from_millis(100))=>continue};
        let Some(incoming) = incoming else { break };
        let Some(incoming) = kilogram_transport_iroh::retry_unvalidated_incoming(incoming) else {
            continue;
        };
        let endpoint = endpoint.clone();
        let local = local.clone();
        let ui = ui.clone();
        let last_notice = last_notice.clone();
        active.spawn(async move {
            let operation = async {
                let connection = timeout(Duration::from_secs(10), incoming).await??;
                let _close = ControlConnection(connection.clone());
                control_route(&connection,policy,&ui,"server").await?;
                let peer = connection.remote_id();
                let (mut send, mut recv) =
                    timeout(Duration::from_secs(10), connection.accept_bi()).await??;
                let raw = receive(&mut recv).await?;
                let request: Request = serde_json::from_slice(&raw)?;
                let address = endpoint.addr();
                let response = tokio::task::spawn_blocking({
                    let local = local.clone();
                    move || -> Result<Public> {
                        let mut local = local
                            .try_lock()
                            .map_err(|_| anyhow::anyhow!("Peer state unavailable"))?;
                        ensure!(!local.ui.stop.load(Ordering::Acquire), "Closing");
                        ensure!(
                            request.version == 1 && same_token(&request.token, &local.state.token),
                            "Invalid invitation capability"
                        );
                        local.public.address = Some(address);
                        if let Some(public) = request.public {
                            local.update(peer, public)?;
                        } else {
                            ensure!(
                                local
                                    .state
                                    .peer
                                    .as_deref()
                                    .is_none_or(|id| id == peer.to_string()),
                                "Invitation already used"
                            );
                        }
                        Ok(local.public.clone())
                    }
                })
                .await??;
                timeout(Duration::from_secs(10), respond(&mut send, &response)).await??;
                let _ = timeout(Duration::from_secs(5), send.stopped()).await;
                connection.close(0u32.into(), b"exchange-complete");
                Ok::<_, anyhow::Error>(())
            };
            // Human confirmation is owned by the UI, never by this request.
            // Transport awaits have their own bounds; accepted account work
            // is joined, not detached by a timeout around spawn_blocking.
            if let Err(error) = operation.await {
                if std::env::var("KILOGRAM_TEST_OD2_TIMINGS").is_ok_and(|s| s == "1") {
                    eprintln!("peer_control_attempt_failed {error}");
                }
                let notify = last_notice.lock().is_ok_and(|mut last| {
                    if last.is_none_or(|at| at.elapsed() > Duration::from_secs(30)) {
                        *last = Some(std::time::Instant::now());
                        true
                    } else {
                        false
                    }
                });
                if notify && !ui.stop.load(Ordering::Acquire) {
                    // This is the public setup/locator exchange, not an
                    // authenticated data-runtime observation. A failed refresh
                    // must not announce that an already active chat is offline.
                    let text = local.try_lock().ok().map_or(
                        "Не удалось обновить сведения о подключении; повторяю автоматически. /quit — выход.",
                        |l| if l.chat_started {
                            "Не удалось обновить сведения о подключении; повторяю автоматически. Состояние переписки: /status."
                        } else {
                            "Подключение ещё не завершено; повторяю автоматически. /quit — выход."
                        },
                    );
                    ui.emit(
                        "network_notice",
                        text,
                        Value::Null,
                    );
                }
            }
        });
    }
}
async fn exchange(
    endpoint: &Endpoint,
    address: EndpointAddr,
    token: String,
    public: Option<Public>,
    policy: RoutePolicy,
    ui: &Ui,
) -> Result<Public> {
    let connection = timeout(Duration::from_secs(15), endpoint.connect(address, ALPN)).await??;
    let _close = ControlConnection(connection.clone());
    control_route(&connection, policy, ui, "client").await?;
    let (mut send, mut recv) = timeout(Duration::from_secs(10), connection.open_bi()).await??;
    let raw = serde_json::to_vec(&Request {
        version: 1,
        token,
        public,
    })?;
    ensure!(raw.len() <= CAP, "Public request bound");
    timeout(Duration::from_secs(10), send.write_all(&raw)).await??;
    send.finish()?;
    let reply: Public = serde_json::from_slice(&receive(&mut recv).await?)?;
    // The stream's EOF is required before interpreting the bounded response.
    Ok(reply)
}

pub async fn run(
    home: PathBuf,
    join: Option<String>,
    relay: Option<String>,
    jsonl: bool,
) -> Result<()> {
    let result = run_scoped(home, join, relay, jsonl).await;
    if jsonl {
        result
    } else {
        result.map_err(presentation::human_failure)
    }
}
async fn run_scoped(
    home: PathBuf,
    join: Option<String>,
    relay: Option<String>,
    jsonl: bool,
) -> Result<()> {
    #[cfg(windows)]
    let job = {
        let mut info = win32job::ExtendedLimitInfo::new();
        info.limit_kill_on_job_close();
        let job = win32job::Job::create_with_limit_info(&info)?;
        job.assign_current_process()?;
        job
    };
    let result = Box::pin(run_inner(home, join, relay, jsonl)).await;
    #[cfg(windows)]
    {
        let until = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let children: Vec<_> = job
                .query_process_id_list()?
                .into_iter()
                .filter(|pid| *pid != std::process::id() as usize)
                .collect();
            if children.is_empty() {
                break;
            }
            if std::time::Instant::now() >= until {
                if jsonl {
                    eprintln!(
                        "peer_cleanup_unconfirmed owned_descendants={children:?}; own Job closes with process"
                    );
                } else {
                    eprintln!(
                        "Завершение дочерних процессов не подтверждено. Дождитесь закрытия окна; не удаляйте профиль."
                    );
                }
                bail!("Owned peer descendants remain; normal cleanup was not confirmed");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        job.set_extended_limit_info(&win32job::ExtendedLimitInfo::new())?;
    }
    user_result(result)
}
async fn run_inner(
    home: PathBuf,
    join: Option<String>,
    relay: Option<String>,
    jsonl: bool,
) -> Result<()> {
    let ui = Ui::new(jsonl);
    ui.phase(presentation::Phase::Opening);
    let diagnostic = diagnostic_mode(std::env::var_os("KILOGRAM_TEST_PEER_ROUTE"), jsonl)?;
    ensure!(
        cfg!(windows),
        "This account implementation currently requires ordinary Windows user context"
    );
    let interrupt_ui = ui.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            interrupt_ui.stop.store(true, Ordering::Release);
            interrupt_ui.phase(presentation::Phase::Closing);
        }
    });
    let home = if home.is_absolute() {
        home
    } else {
        std::env::current_dir()?.join(home)
    };
    let existing = home.join("setup.json").exists();
    if !existing
        || matches!(serde_json::from_slice::<Value>(&model::read(&home.join("setup.json"), 256 * 1024)?)?["version"].as_u64(),Some(2|3))
    {
        return Box::pin(account::run(home, join, relay, diagnostic, ui, None)).await;
    }
    let mut selected = if existing {
        // Refuse locked/reparse/conflicting personal profiles before opening a
        // technical endpoint or reading its separate protected network state.
        let selected = Setup::open_terminal(&home).map_err(|e| {
            let fact = if matches!(e, model::SetupAccessError::Locked) {
                presentation::PublicError::Locked
            } else {
                presentation::PublicError::Opening
            };
            anyhow::anyhow!("Close the existing account window first; profile preserved: {e:?}")
                .context(fact)
        })?;
        Some(selected)
    } else {
        None
    };
    // Keep the same file object locked throughout existing-profile network/UI
    // work, and beyond a failed/closed chat-owner handoff too.
    let mut ownership = selected.as_ref().map(Setup::retain_ownership);
    let saved_network = home.join("peer-network.sealed").exists();
    ensure!(
        !diagnostic || !existing || saved_network,
        "Relay diagnostic requires a fresh disposable profile; existing profile preserved"
    );
    let join = if (!existing || !saved_network) && join.is_none() {
        ui.phase_silent(presentation::Phase::Choice);
        ui.emit("welcome",if existing {"Существующий аккаунт сохранён. Enter — создать ссылку для прежнего собеседника; или вставьте его приглашение."}else{"Kilogram. Нажмите Enter, чтобы создать приглашение, или вставьте приглашение собеседника."},Value::Null);
        let line = {
            let input = ui.input.lock().map_err(|_| anyhow::anyhow!("Input"))?;
            loop {
                if ui.stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                match input.recv_timeout(Duration::from_millis(100)) {
                    Ok(line) => break line.text,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => return Ok(()),
                }
            }
        };
        if line == "/quit" {
            return Ok(());
        } else if line.is_empty() {
            None
        } else {
            Some(line)
        }
    } else {
        join
    };
    let invitation = join
        .as_deref()
        .map(Invitation::decode)
        .transpose()
        .context(presentation::PublicError::Invitation)?;
    let mut state = if saved_network {
        NetworkState::load(&home)?
    } else {
        NetworkState {
            version: 2,
            initiator: invitation.is_some(),
            key: artifact::id()?,
            token: invitation
                .as_ref()
                .map_or_else(artifact::id, |i| Ok(i.token.clone()))?,
            relay: relay
                .clone()
                .or_else(|| invitation.as_ref().map(|i| i.relay.clone()))
                .unwrap_or_else(|| format!("https://{}/", iroh::defaults::prod::EU_RELAY_HOSTNAME)),
            peer: invitation.as_ref().map(|i| i.address.id.to_string()),
            peer_address: invitation.as_ref().map(|i| i.address.clone()),
            diagnostic_relay_only: diagnostic,
        }
    };
    ensure!(
        state.diagnostic_relay_only == diagnostic,
        "Diagnostic route differs from saved profile; preserve it and use the exact diagnostic selection"
    );
    if let Some(invite) = &invitation {
        ensure!(
            same_token(&state.token, &invite.token)
                && state
                    .peer
                    .as_deref()
                    .is_none_or(|id| id == invite.address.id.to_string()),
            "Saved peer differs from invitation; preserve account"
        );
        state.peer = Some(invite.address.id.to_string());
        state.peer_address = Some(invite.address.clone());
    }
    state.relay = state.relay.parse::<iroh::RelayUrl>()?.to_string();
    if let Some(selected) = relay {
        ensure!(
            selected.parse::<iroh::RelayUrl>()?.as_str() == state.relay,
            "Relay differs from saved selection; profile preserved"
        );
    }
    if let Some(invite) = &invitation {
        ensure!(
            invite.relay == state.relay,
            "Invitation relay differs from selected relay"
        );
    }
    kilogram_protocol::ordered_dialog_v2::canonical_runtime_relay(&state.relay)?;
    ensure!(
        state.relay.starts_with("https://"),
        "Peer rendezvous/relay requires HTTPS"
    );
    ui.check_open()?;
    ui.arm_progress();
    ui.phase(if invitation.is_some() {
        presentation::Phase::CheckingInvitation
    } else if existing {
        presentation::Phase::Opening
    } else {
        presentation::Phase::PreparingLink
    });
    let policy = if diagnostic {
        RoutePolicy::RelayOnly
    } else {
        RoutePolicy::Auto
    };
    let endpoint = availability::bind(&state, policy, jsonl, &mut selected, &ui).await?;
    if diagnostic {
        ui.network(async {
            timeout(Duration::from_secs(30), endpoint.online())
                .await
                .context("Diagnostic relay did not become online")?;
            Ok(())
        })
        .await?;
        let addr = endpoint.addr();
        ensure!(
            addr.ip_addrs().next().is_none()
                && addr.relay_urls().any(|url| url.as_str() == state.relay),
            "Strict relay endpoint advertised direct IP or lacked pinned relay"
        );
        ui.emit(
            "diagnostic_route",
            "Диагностика: IP-транспорты отключены.",
            json!({"policy":"relay-only","advertised_ips":0,"relay":state.relay}),
        );
    }
    let existing_record = selected.as_ref().map(|s| &s.record);
    let invite_artifact = if let Some(invite) = &invitation {
        let public = ui
            .network(exchange(
                &endpoint,
                invite.address.clone(),
                invite.token.clone(),
                None,
                policy,
                &ui,
            ))
            .await
            .context(presentation::PublicError::InvitationExchange)?;
        ensure!(
            hash(&public.artifact.encode()?) == invite.digest,
            "Invitation fingerprint mismatch"
        );
        if let Some(record) = existing_record {
            ensure!(
                record.peer.as_ref() == Some(&public.artifact.sender)
                    && record.contexts == public.artifact.contexts
                    && record.invitation == public.artifact.invitation,
                "This invitation is not from the saved peer; account preserved"
            );
        } else {
            ensure!(
                public.artifact.kind == Kind::Invite,
                "An existing conversation link requires its original account; no account was replaced"
            );
        }
        ui.confirm(&format!("Приглашение аккаунта {}. Получите ссылку по доверенному каналу; она не удостоверяет имя человека. Принять?",public.artifact.sender.account),"/accept")?;
        Some(public.artifact)
    } else {
        None
    };
    let home_copy = home.clone();
    let account_ui = ui.clone();
    let mut setup = tokio::task::spawn_blocking(move || {
        create_account(&home_copy, selected, invite_artifact, &account_ui)
    })
    .await??;
    ui.check_open()?;
    if ownership.is_none() {
        ownership = Some(setup.retain_ownership());
    }
    state.save(&home)?;
    let (_, artifact) = setup.export_terminal().map_err(anyhow::Error::from)?;
    let ready = setup.record.consent.as_ref().is_some_and(|s| {
        s.final_artifact.is_some()
            && s.slots
                .iter()
                .all(|s| s.importing == consent::Outcome::Accepted)
    });
    let final_envelope = setup
        .record
        .consent
        .as_ref()
        .and_then(|s| s.final_artifact.as_ref())
        .map(|r| {
            Envelope::decode(&model::read(
                &home.join("consent").join(&r.name),
                artifact::FILE_CAP,
            )?)
        })
        .transpose()?;
    if diagnostic {
        connection::select_internet_relay_only_for_diagnostics(&mut setup, &state.relay)?;
    } else {
        connection::select_internet(&mut setup, &state.relay)?;
    }
    let peer_identity = setup.record.peer.clone();
    let changes = Arc::new(tokio::sync::Notify::new());
    let renewal = kilogram_first_dialog::renewal::outgoing(&setup);
    let local_key = Zeroizing::new(std::mem::take(&mut state.key));
    let peer_network = PeerNetwork::from_legacy(&state);
    let local = Arc::new(Mutex::new(Local {
        _ownership: ownership.context("Profile ownership unavailable")?,
        home: home.clone(),
        setup: Some(setup),
        state: peer_network,
        legacy_key: Some(local_key),
        account_store: None,
        account_approved: None,
        public: Public {
            artifact,
            consent: final_envelope,
            locators: None,
            address: Some(endpoint.addr()),
            renewal,
            scoped: None,
        },
        ui: ui.clone(),
        changes: changes.clone(),
        ready,
        chat_started: false,
        incoming: None,
        peer_identity,
        approval: None,
        incoming_renewal: None,
        renew_requested: false,
    }));
    let discovery = if policy == RoutePolicy::Auto {
        let expected = local
            .lock()
            .map_err(|_| anyhow::anyhow!("State"))?
            .state
            .peer
            .as_ref()
            .map(|p| p.parse())
            .transpose()?;
        match local_discovery::Discovery::start(
            endpoint.clone(),
            expected,
            ui.clone(),
            changes.clone(),
        ) {
            Ok(service) => Some(service),
            Err(error) => {
                ui.emit(
                    "local_discovery_status",
                    "Локальный поиск не запущен. Продолжаю обычные попытки связи.",
                    json!({"socket_ready":false,"primary_error":format!("{error:#}")}),
                );
                None
            }
        }
    } else {
        None
    };
    let discovery_shared = discovery.as_ref().map(|d| d.shared.clone());
    let server = tokio::spawn(serve(endpoint.clone(), local.clone(), ui.clone(), policy));
    if local
        .lock()
        .map_err(|_| anyhow::anyhow!("State"))?
        .state
        .peer
        .is_none()
    {
        ui.phase(presentation::Phase::PreparingLink);
        ui.network(async {
            let _ = timeout(Duration::from_secs(15), endpoint.online()).await;
            Ok(())
        })
        .await?;
        let link = {
            let l = local.lock().map_err(|_| anyhow::anyhow!("State"))?;
            Invitation {
                version: 1,
                address: endpoint.addr(),
                token: l.state.token.clone(),
                digest: hash(&l.public.artifact.encode()?),
                relay: l.state.relay.clone(),
            }
            .encode()?
        };
        ui.emit(
            "notice",
            "Передайте собеседнику одно приглашение:",
            Value::Null,
        );
        ui.emit("invitation", &link, json!({"invitation":link}));
        ui.phase(presentation::Phase::WaitingPeer);
        ui.emit("notice", "Ожидаю подключение…", Value::Null);
    }
    let client = tokio::spawn({
        let local = local.clone();
        let endpoint = endpoint.clone();
        let ui = ui.clone();
        let changes = changes.clone();
        async move {
            let mut publication_pending = false;
            while !ui.stop.load(Ordering::Acquire) {
                let outgoing = local.try_lock().ok().and_then(|mut l| {
                    if let Some(discovery) = &discovery_shared {
                        discovery.expect(l.state.peer.as_ref().and_then(|p| p.parse().ok()));
                    }
                    if !l.state.initiator && !publication_pending {
                        return None;
                    }
                    l.public.address = Some(endpoint.addr());
                    l.state.peer.clone().map(|peer| {
                        (
                            peer,
                            l.state.token.clone(),
                            l.public.clone(),
                            l.state.peer_address.clone(),
                            l.state.relay.clone(),
                        )
                    })
                });
                if let Some((peer, token, public, saved_address, relay)) = outgoing {
                    let result = async {
                        let id: EndpointId = peer.parse()?;
                        let address = discovery_shared
                            .as_ref()
                            .and_then(|d| d.address(id))
                            .or(saved_address)
                            .unwrap_or(EndpointAddr::new(id))
                            .with_relay_url(relay.parse()?);
                        let public =
                            exchange(&endpoint, address, token, Some(public), policy, &ui).await?;
                        tokio::task::spawn_blocking({
                            let local = local.clone();
                            move || {
                                local
                                    .try_lock()
                                    .map_err(|_| anyhow::anyhow!("State"))?
                                    .update(id, public)
                            }
                        })
                        .await??;
                        Ok::<_, anyhow::Error>(())
                    }
                    .await;
                    if result.is_ok() {
                        publication_pending = false;
                    }
                }
                // Changes coalesce to one pending wake. Only the original
                // initiator polls; either saved peer may push its fresh export.
                // Failed pushes retain the normal one-second retry, not a spin.
                tokio::select! {
                    _ = changes.notified() => publication_pending = true,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
        }
    });
    let result = terminal::run(home.clone(), &local, &ui).await;
    let upgrade = ui
        .upgrade
        .lock()
        .map_err(|_| anyhow::anyhow!("Account handoff"))?
        .take();
    ui.stop.store(true, Ordering::Release);
    let discovery_closed = if let Some(discovery) = discovery {
        discovery.close().await
    } else {
        Ok(())
    };
    if let Err(error) = &discovery_closed {
        ui.emit(
            "diagnostic",
            &format!("Local discovery shutdown unconfirmed: {error:#}"),
            Value::Null,
        );
    }
    endpoint.close().await;
    client.abort();
    server.abort();
    let _ = client.await;
    let _ = server.await;
    drop(endpoint);
    user_result(result).and(discovery_closed)?;
    if let Some(command) = upgrade {
        let mut l = local
            .lock()
            .map_err(|_| anyhow::anyhow!("Account handoff"))?;
        let setup = l.setup.take().context("Clean legacy Setup handoff")?;
        let state = l.state.clone();
        l.legacy_key = None;
        drop(l);
        let profile = account::convert(setup, state).await?;
        drop(local);
        ui.stop.store(false, Ordering::Release);
        Box::pin(account::run(
            home,
            None,
            None,
            diagnostic,
            ui,
            Some((profile, command)),
        ))
        .await?;
    }
    Ok(())
}
