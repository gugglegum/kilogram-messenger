//! Event-driven Direct owner for isolated Windows profiles. The same typed
//! commands/events can be used without the JSON-lines executable.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use iroh::{Endpoint, endpoint::Connection};
use sqlcipher::{Rows, WindowsProfile};
use std::{collections::BTreeMap, path::Path};
use storage::CardReader;
use tokio::{sync::mpsc, task::JoinSet};
use transport::{Action, Outcome, Packet, Reply, RequestIn, Response};

mod connectivity;
use connectivity::{Change, Monitor};
mod control;
mod delivery;
mod desktop;
mod device;
pub use device::ProfileInUse;
mod field;
pub use field::with_diagnostics;
pub(crate) mod files;
pub use files::{FILE_LIMIT, attachment_label};
pub const FILE_PART: usize = sqlcipher::PART;
mod fresh;
mod mapping;
pub use mapping::{PortAdapter, PortMethod};
#[cfg(feature = "direct-diagnostics")]
pub mod diagnostics;
use std::net::Ipv4Addr;
#[cfg(all(test, feature = "direct-tests"))]
mod nat_lab;
mod pair;
mod pool;
mod presentation;
pub use presentation::Presentation;
mod reciprocal;
#[cfg(all(test, feature = "direct-tests"))]
mod relay_tests;
mod routes;
mod sockets;
#[cfg(debug_assertions)]
mod wire_trace;

// Test operators can correlate handover phases on one monotonic clock.
// No file, network sink, identifiers, packet data or per-contact labels.
fn trace_start() -> Option<Instant> {
    use std::sync::OnceLock;
    static START: OnceLock<Option<Instant>> = OnceLock::new();
    *START.get_or_init(|| {
        (std::env::var_os("KILOGRAM_TRACE_HANDOVER").as_deref() == Some(std::ffi::OsStr::new("1")))
            .then(Instant::now)
    })
}

fn phase(label: &str) {
    field::system(label);
    use std::io::Write;
    if let Some(start) = trace_start() {
        let _ = writeln!(
            std::io::stderr(),
            "handover {} {label}",
            start.elapsed().as_millis()
        );
    }
}
mod transport;

fn encode(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}
fn unpack(s: &str) -> Result<Vec<u8>> {
    Ok(BASE64.decode(s)?)
}
fn parse<const N: usize>(s: &str) -> Result<[u8; N]> {
    unpack(s)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("wrong identifier length"))
}

mod connect;
pub use connect::Network;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Route {
    pub ip: Ipv4Addr,
    pub device: DeviceId,
    pub endpoint: Id,
    pub port: u16,
}
impl Route {
    fn check(&self, local: DeviceId) -> Result<()> {
        ensure!(self.device != local && self.port != 0, "invalid route");
        iroh::EndpointId::from_bytes(&self.endpoint)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Contact {
    pub scope: Id,
    pub remote: Route,
    pub transcript: Id,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Typing {
        scope: String,
        view: u64,
        active: bool,
    },
    QuickReply {
        scope: String,
        request: String,
        text: String,
    },
    SendFile {
        scope: String,
        view: u64,
        request: String,
        path: String,
    },
    // Never accepted over the serialized UI command port.
    #[serde(skip)]
    MediaBlock {
        scope: String,
        token: String,
        outgoing: bool,
        part: u32,
        answer: std::sync::mpsc::Sender<Vec<u8>>,
    },
    GetFile {
        #[serde(default)]
        inspect: bool,
        #[serde(default)]
        destination: Option<String>,
        scope: String,
        view: u64,
        outgoing: bool,
        number: u64,
    },
    GetProfile,
    SetProfile {
        name: String,
        #[serde(default)]
        about: String,
        #[serde(default)]
        avatar: String,
    },
    PortAdapters,
    /// Local, explicit consent for one short UDP lease on a trusted network.
    MapUdp {
        method: PortMethod,
        trusted: bool,
        adapter: Option<String>,
    },
    Ui {
        serial: u64,
        body: Box<Command>,
    },
    Cards {
        more: bool,
    },
    Page {
        scope: String,
        view: u64,
        start: u64,
        limit: usize,
        query: Option<String>,
    },
    Pin {
        scope: String,
        pinned: bool,
    },
    SaveContact {
        scope: String,
        name: String,
    },
    RemoveContact {
        scope: String,
    },
    /// Explicit local erasure. Removing a saved alias alone never implies this.
    DeleteChat {
        scope: String,
    },
    Park {
        scope: String,
        view: u64,
        anchor: Option<(u64, String, f32)>,
        draft: String,
    },
    Seen {
        scope: String,
        view: u64,
        number: u64,
        event_id: String,
    },
    Invite,
    ConnectBack {
        response: String,
    },
    Join {
        ticket: String,
    },
    Cancel,
    Confirm {
        code: String,
        #[serde(default)]
        name: String,
    },
    Waiting,
    ForgetPending {
        scope: String,
    },
    List,
    More,
    Select {
        scope: String,
    },
    LeaveView {
        view: u64,
    },
    History {
        scope: String,
        view: u64,
        outgoing: bool,
        before: Option<u64>,
        limit: usize,
        query: Option<String>,
    },
    Draft {
        scope: String,
        view: u64,
        text: String,
    },
    Read {
        scope: String,
        view: u64,
        number: u64,
        event_id: String,
    },
    Send {
        scope: String,
        view: u64,
        request: String,
        text: String,
    },
    Status {
        scope: String,
        request: String,
    },
    Flush {
        scope: String,
    },
    /// Save locally and attempt bounded delivery of final storage receipts.
    Finish,
    /// Save locally only (also used for EOF).
    Stop,
    Invalid,
}

#[derive(Serialize)]
pub struct Item {
    pub number: u64,
    pub request: String,
    pub event_id: String,
    pub text: String,
}

impl Item {
    fn new((row, id): (Row, Id)) -> Self {
        Self {
            number: row.number,
            request: encode(&row.request),
            event_id: encode(&id),
            text: row.text,
        }
    }
}

#[derive(Serialize)]
pub struct Summary {
    pub scope: String,
    pub peer: String,
    pub incoming: u64,
    pub outgoing: u64,
    pub unread: u64,
    pub debt: usize,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Typing {
        scope: String,
        active: bool,
    },
    Transfer {
        scope: String,
        received: usize,
        total: usize,
    },
    FileHandle {
        scope: String,
        token: String,
        name: String,
        len: usize,
        outgoing: bool,
    },
    FileCached {
        scope: String,
        token: String,
    },
    FileSaved {
        scope: String,
    },
    FilePaused {
        scope: String,
    },
    FileReady {
        scope: String,
        name: String,
        data: String,
    },
    FileFailed {
        scope: String,
    },
    Profile {
        #[serde(flatten)]
        profile: Presentation,
    },
    PortAdapters {
        adapters: Vec<PortAdapter>,
    },
    PortMapping {
        state: &'static str,
    },
    Result {
        serial: u64,
        response: Box<Event>,
    },
    Cards {
        rows: Vec<serde_json::Value>,
    },
    Page {
        scope: String,
        view: u64,
        total: u64,
        start: u64,
        rows: Vec<serde_json::Value>,
    },
    Connecting {
        scope: String,
    },
    Path {
        scope: String,
        kind: &'static str,
    },
    Opened {
        mode: &'static str,
        peer_ip: Ipv4Addr,
        ip: Ipv4Addr,
        device: String,
        endpoint: String,
        port: u16,
    },
    Invitation {
        ticket: String,
        expires: u64,
    },
    Joining {
        response: Option<String>,
    },
    JoinFailed,
    Compare {
        peer: String,
        code: String,
        expires: u64,
        profile: Presentation,
    },
    Cancelled,
    Expired,
    Confirmed {
        scope: String,
    },
    Paired {
        scope: String,
        peer: String,
    },
    Unavailable {
        scope: String,
    },
    Waiting {
        pending: Vec<(String, String)>,
    },
    Chats {
        chats: Vec<Summary>,
    },
    Selected {
        scope: String,
        view: u64,
        draft: String,
        buffered: Vec<Item>,
    },
    History {
        scope: String,
        view: u64,
        outgoing: bool,
        items: Vec<Item>,
        before: Option<u64>,
    },
    Incoming {
        scope: String,
        item: Item,
    },
    Persisted {
        scope: String,
        through: u64,
    },
    Sent {
        scope: String,
        request: String,
        number: u64,
        event_id: String,
        delivered: bool,
    },
    PeerRead {
        scope: String,
        through: u64,
        observed: i64,
    },
    Buffered {
        scope: String,
        number: u64,
        observed: i64,
    },
    Delivered {
        scope: String,
        first: u64,
        last: u64,
        observed: i64,
    },
    Updated,
    Error {
        reason: String,
    },
    /// Local changes are durable. Final receipts and transport close can still be pending.
    ClosingConnections,
    Stopped,
}

enum Pairing {
    Idle,
    Offering(pair::Invitation),
    Joining(
        u64,
        pair::Joining,
        Option<tokio::sync::oneshot::Sender<Connection>>,
    ),
    Checking(pair::Review),
}

struct Node {
    network: Network,
    online: bool,
    network_epoch: u64,
    database: WindowsProfile,
    local: Route,
    signer: DeviceIdentity,
    peers: BTreeMap<Id, Peer>,
    pool: pool::Pool,
    pairing: Pairing,
    connect_back: Option<(Route, Id)>,
    selected: Option<(Id, u64)>,
    exposed: Option<(u64, String)>,
    // Exact incoming identities from recent non-search pages in this view.
    shown: std::collections::VecDeque<(u64, String)>,
    cards: Option<sqlcipher::Cards>,
    serial: u64,
    // Drop after all profile state, including SQLite and the per-folder lock.
    _device_lease: single_instance::SingleInstance,
}

struct Peer {
    typing: Option<(bool, Instant)>,
    download: Option<files::Download>,
    check_files: bool,
    contact: Contact,
    active: bool,
    owner: Option<Dialog<Rows>>,
    signature: Vec<u8>,
    verified: Option<Vec<u8>>,
    hello: bool,
    probe: Option<delivery::BoundedRetry>,
    last_path_recovery: Option<Instant>,
    handover: Option<Instant>,
    stalled: Option<tokio::sync::oneshot::Receiver<Option<usize>>>,
    flight: Option<Flight>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    link: Option<Connection>,
    reverse: Option<routes::Reverse>,
    // Only active contacts may pipeline work after their greeting.
    expedite: Option<tokio::sync::watch::Sender<transport::Greeting>>,
    // At most one authenticated incoming path can rescue a handover probe.
    crossed: Option<tokio::sync::oneshot::Sender<Connection>>,
    greeting: Option<iroh::endpoint::RecvStream>,
    routes: routes::Routes,
    retry: Option<Instant>,
    backoff: u32,
    // Speculative delivery progress belongs to this process only.
    skip: u64,
    retry_buffer: Option<Instant>,
    saved: Option<(u64, u64)>,
    receipt_retry: delivery::BoundedRetry,
    seen: Option<u64>,
    read: delivery::ReadProgress,
}

#[derive(Clone, Copy)]
enum Flight {
    Typing,
    Fetch,
    Superseded,
    Probe(delivery::BoundedRetry),
    Hello,
    Push(u64),
    Saved(u64, u64),
    Read,
}

impl Node {
    fn serial(&mut self) -> Result<u64> {
        self.serial = self
            .serial
            .checked_add(1)
            .context("operation counter exhausted")?;
        Ok(self.serial)
    }
}

/// Drive the owner on a single thread. Event handlers must not block waiting
/// for another command. Closing the command stream requests a clean shutdown.
pub async fn run(
    path: &Path,
    create: bool,
    network: Network,
    commands: mpsc::Receiver<Command>,
    emit: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    run_watched(
        path,
        create,
        network,
        commands,
        emit,
        Monitor::start(network).await,
    )
    .await
}

async fn run_watched(
    path: &Path,
    create: bool,
    network: Network,
    mut commands: mpsc::Receiver<Command>,
    mut emit: impl FnMut(Event) -> Result<()>,
    mut monitor: Option<Monitor>,
) -> Result<()> {
    let online = monitor.as_ref().is_none_or(|m| m.initial);
    #[cfg(debug_assertions)]
    wire_trace::start();
    phase(if online {
        "start_online"
    } else {
        "start_offline"
    });
    let (mut node, mut sockets) = device::open(path, create, network, online).await?;
    let mut serving = JoinSet::new();
    let mut readers = JoinSet::new();
    let mut callbacks = JoinSet::new();
    let mut outbound = JoinSet::new();
    let (tx, mut incoming) = mpsc::channel(32);
    let (links, mut connections) = mpsc::channel::<Connection>(32);
    let mut finish = false;
    let mut mapping = mapping::Manager::default();
    let result = async {
        emit(Event::Opened {
            mode: network.name(),
            ip: network.local_ip(),
            peer_ip:network.peer,
            device: node.local.device.to_string(),
            endpoint: encode(&node.local.endpoint),
            port: node.local.port,
        })?;
        loop {
            let mut events = vec![];
            let endpoint = sockets.endpoint().filter(|_| node.online).cloned();
            let next = node.schedule(endpoint.as_ref(), &mut outbound, &mut events)?;
            for event in events {
                emit(event)?;
            }
            let mut events = vec![];
            tokio::select! {
                cmd=commands.recv()=>{
                    let Some(command)=cmd else {break;};
                    if let Command::MediaBlock{scope,token,outgoing,part,answer}=command{
                        if let (Ok(scope),Ok(token))=(parse(&scope),parse(&token))
                            && let Ok(true)=node.database.contains_file(scope,token,outgoing)
                            && let Ok(Some(bytes))=node.database.file_part(scope,token,outgoing,part){
                            let _=answer.send(bytes);
                        }
                        continue;
                    }
                    if matches!(command,Command::Stop|Command::Finish){finish=matches!(command,Command::Finish);break;}
                    let (serial,body)=match command {
                        Command::Ui{serial,body}=>(Some(serial),*body),
                        body=>(None,body)
                    };
                    let cancelling=matches!(body,Command::Cancel);
                    let selecting=matches!(body,Command::Select{..});
                    let parking=matches!(body,Command::Park{..});
                    if parking {phase("park_begin");}
                    let can_map=monitor.is_some() && network.uses_relay() && endpoint.is_some();
                    let answer=if matches!(body,Command::PortAdapters) {
                        mapping.adapters(can_map).await
                    } else if let Command::MapUdp{method,trusted,adapter} = body {
                        let allowed=trusted && can_map && (serial.is_none() || adapter.is_some());
                        mapping.request_on(method, allowed, endpoint.as_ref(), adapter).await
                    } else if matches!(body,Command::ConnectBack{..}) && !callbacks.is_empty() {
                        Event::Error { reason:"busy".into() }
                    } else {
                        node.control(body,serial.is_some(),endpoint.as_ref(),&mut outbound,&mut events)
                            .unwrap_or_else(|err|Event::Error{reason:err.to_string()})
                    };
                    if selecting && matches!(answer,Event::Selected{..})
                        && let Some((id,_))=node.selected {
                        node.try_direct(id,endpoint.as_ref(),&mut readers,&tx);
                    }
                    if let Some((route,challenge))=node.connect_back.take() {
                        let call=transport::connect_back(endpoint.context("network unavailable")?,route,network,tx.clone());
                        callbacks.spawn(async move { let _=call.await; challenge });
                    }
                    if cancelling && matches!(answer,Event::Cancelled) {
                        callbacks.abort_all();
                    }
                    if parking {phase("park_done");}
                    emit(match serial {
                        Some(serial)=>Event::Result{serial,response:Box::new(answer)},
                        None=>answer,
                    })?;
                }
                Some(result)=callbacks.join_next(), if !callbacks.is_empty()=>{
                    match result {
                        Ok(id) if matches!(&node.pairing,Pairing::Offering(i) if i.awaiting(id))=>{
                            node.pairing=Pairing::Idle;
                            events.push(Event::JoinFailed);
                        }
                        Err(e) if !e.is_cancelled()=>return Err(e.into()),
                        _=>{}
                    }
                }
                request=sockets::accept(endpoint.as_ref()), if serving.len()<32=>{
                    let request=request.context("endpoint stopped")?;
                    serving.spawn(transport::accept(request,network,tx.clone(),links.clone()));
                }
                Some(conn)=connections.recv()=>{
                    if let Pairing::Joining(_,join,slot)=&mut node.pairing
                        && join.matches_reverse(network, &conn)
                        && let Some(sender)=slot.take(){
                        let _=sender.send(conn);
                    }
                }
                done=serving.join_next(), if !serving.is_empty()=>{
                    if let Some(done)=done {let _=done?;}
                }
                Some(done)=readers.join_next(), if !readers.is_empty()=>{done?;}
                update=mapping.next()=>{
                    let state=mapping.apply(update).await;
                    if matches!(state,Event::PortMapping{state:"active"}){node.wake_selected()?;}
                    events.push(state);
                }
                change=Monitor::next(&mut monitor)=>{
                    if change != Change::CheckMapping && let Some(ep) = endpoint.as_ref() {
                        field::Trace::default().network(ep);
                    }
                    if change==Change::CheckMapping {
                        if let Some(event) = mapping.revalidate().await { events.push(event); }
                    } else if mapping.cancel(false).await {
                        events.push(mapping::status("network_changed"));
                    }
                    match change {
                        Change::CheckMapping => (),
                        Change::Profile | Change::Gateway => node.refine_network()?,
                        other => {
                            let online = other != Change::Down;
                            sockets.changed(online);
                            if other == Change::Moved {
                                sockets.discard_old_path();
                            }
                            node.network_changed(online,&mut events)?;
                        }
                    }
                }
                ready=sockets.step(node.online)=>{
                    if let sockets::Step::Retiring = ready? {
                        // Only Internet mode has a network monitor. Stop all
                        // owners of old handles before the next bind. A stale
                        // request must not reattach the invalidated route.
                        #[cfg(all(test, feature = "direct-tests"))]
                        if let Some(notify) = monitor.as_mut().and_then(|m| m.retiring.take()) {
                            let _ = notify.send(());
                        }
                        outbound.shutdown().await;
                        callbacks.shutdown().await;
                        serving.shutdown().await;
                        readers.shutdown().await;
                        while incoming.try_recv().is_ok() {}
                        while connections.try_recv().is_ok() {}
                        if matches!(node.pairing,Pairing::Joining(..)) {
                            node.pairing=Pairing::Idle;
                            events.push(Event::JoinFailed);
                        }
                    }
                }
                (scope,event)=node.route_change()=>{
                    if let Some(ep) = endpoint.as_ref() {
                        field::Trace::peer(&scope).network(ep);
                    }
                    // A previously direct path can fall back to a live relay
                    // without a new chat stream (for instance after roaming).
                    node.try_direct(scope,endpoint.as_ref(),&mut readers,&tx);
                    events.push(event);
                }
                Some(request)=incoming.recv()=>{
                    let RequestIn{link,packet,response,fresh}=request;
                    let chat = match &packet {
                        Packet::Chat {scope,..} => Some(*scope),
                        Packet::Join(_) => None,
                    };
                    if let Some(id)=fresh
                        && !chat.and_then(|scope|node.peers.get(&scope))
                            .filter(|p|p.active && p.verified.is_some())
                            .and_then(|p|p.routes.fresh_for(&link))
                            .is_some_and(|c|c.stable_id()==id) {
                        continue;
                    }
                    let reply=match node.dispatch(&link,packet,&mut events) {
                        Ok(reply)=>reply,
                        Err(err)=>{
                            if err.is::<CommitError>() || err.is::<rusqlite::Error>(){
                                events.push(Event::Error{reason:err.to_string()});
                            }
                            Response::Refused
                        }
                    };
                    let accepted = matches!(reply,Response::Chat{..});
                    if response.send(reply).is_ok() && accepted
                        && let Some(scope) = chat
                    {
                        node.try_direct(scope,endpoint.as_ref(),&mut readers,&tx);
                    }
                }
                Some(done)=outbound.join_next(), if !outbound.is_empty()=>{
                    let outcome=done?;
                    let scope=outcome.scope;
                    node.complete_and_listen(outcome,&mut events,&mut readers,&tx)?;
                    if let Some(scope)=scope {
                        node.try_direct(scope,endpoint.as_ref(),&mut readers,&tx);
                    }
                }
                ()=async{
                    if let Some(deadline)=next{tokio::time::sleep_until(deadline.into()).await;}
                    else{std::future::pending::<()>().await;}
                }=>{}
            }
            for event in events {
                if let Event::Incoming { scope, item } = &event {
                    node.expose(scope, item);
                }
                emit(event)?;
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    phase("close_begin");
    if let Some(ep) = sockets.endpoint() {
        field::Trace::default().network(ep);
    }
    outbound.shutdown().await;
    callbacks.shutdown().await;
    if finish && node.online {
        // The server task may hold the only strong handle. Keep the chosen
        // connection alive for the final Saved/Read streams during close.
        for peer in node.peers.values_mut() {
            peer.link = peer.for_send(node.local.endpoint, network);
        }
    }
    serving.shutdown().await;
    readers.shutdown().await;
    phase("close_local_begin");
    let flush = node
        .shutdown_with_progress(sockets.endpoint(), finish, || {
            emit(Event::ClosingConnections)
        })
        .await;
    phase("close_mapping_begin");
    if mapping.cancel(true).await {
        phase("mapping_stopped");
    }
    phase("close_endpoint_begin");
    let close = sockets.close().await;
    phase("close_endpoint_done");
    drop(node);
    phase("close_profile_done");
    result?;
    flush?;
    close?;
    emit(Event::Stopped)
}
