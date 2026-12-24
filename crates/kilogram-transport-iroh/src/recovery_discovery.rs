//! Bounded rendezvous worker. The Owner separately checks the current network
//! mode and explicit permission for the exact direction before every use.
use anyhow::{Result, bail, ensure};
use futures_lite::StreamExt;
use kilogram_protocol::recovery_route_v1::{self as wire, Binding, Hint, ReadKey};
use mainline::{
    Dht, MutableItem, RequestFilter, RequestSpecific, ServerSettings, SigningKey,
    async_dht::AsyncDht,
};
use std::{
    future::{Future, poll_fn},
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, oneshot},
    task::JoinSet,
    time::{Instant, timeout},
};
use zeroize::Zeroizing;

use crate::{RoutePolicy, ordered2::FreshRoute2};

pub const OFFICIAL_BOOTSTRAP: [&str; 4] = mainline::DEFAULT_BOOTSTRAP_NODES;

const DISPLAY_DEADLINE: Duration = Duration::from_secs(10);
const DRAIN_DEADLINE: Duration = Duration::from_secs(30);

pub enum Topology {
    Public {
        bind: Ipv4Addr,
        bootstrap: Vec<SocketAddrV4>,
    },
    Isolated {
        bind: SocketAddrV4,
        bootstrap: Vec<SocketAddrV4>,
        destinations: Vec<SocketAddrV4>,
    },
}

#[derive(Clone, Debug)]
struct DenyServe;

impl RequestFilter for DenyServe {
    fn allow_request(&self, _: &RequestSpecific, _: SocketAddrV4) -> bool {
        false
    }
}

impl Topology {
    fn check_route(&self, route: &FreshRoute2) -> Result<()> {
        ensure!(
            route.lan().is_none() && route.effective()? != RoutePolicy::RelayOnly,
            "discovery prohibited by network mode"
        );
        match self {
            Self::Public { .. } => ensure!(
                route.is_internet(),
                "public discovery requires explicit Internet mode"
            ),
            Self::Isolated { .. } => ensure!(
                !route.is_internet()
                    && route.effective()? == RoutePolicy::DirectOnly
                    && route
                        .base()
                        .bind
                        .is_some_and(|bind| bind.ip().is_loopback()),
                "isolated discovery requires a loopback account"
            ),
        }
        Ok(())
    }

    fn node(&self) -> Result<Dht> {
        let mut builder = Dht::builder();
        builder.server_settings(ServerSettings {
            filter: Box::new(DenyServe),
            max_info_hashes: 1,
            max_peers_per_info_hash: 1,
            max_immutable_values: 1,
            max_mutable_values: 1,
        });
        match self {
            Self::Public { bind, bootstrap } => {
                ensure!(
                    (2..=16).contains(&bootstrap.len())
                        && bootstrap.iter().enumerate().all(|(i, addr)| {
                            addr.port() != 0
                                && !addr.ip().is_loopback()
                                && !addr.ip().is_unspecified()
                                && !addr.ip().is_multicast()
                                && !bootstrap[..i].contains(addr)
                        }),
                    "invalid explicit DHT bootstrap"
                );
                builder.bind_address(*bind).port(0).bootstrap(bootstrap);
            }
            Self::Isolated {
                bind,
                bootstrap,
                destinations,
            } => {
                builder.isolated_loopback(*bind, bootstrap, destinations);
            }
        }
        Ok(builder.build()?)
    }
}

/// A checked ceiling is part of admission. A record outside it cannot move a
/// local monotonic publication counter, even if it is signed by a route key.
pub struct Lookup {
    pub key: ReadKey,
    pub binding: Binding,
    pub floor: i64,
    pub ceiling: i64,
    pub wall: u64,
}

pub struct Publish {
    pub prior: Lookup,
    /// Allocated in the Owner's durable transaction before admission.
    pub reserved_sequence: i64,
    pub signing_seed: Zeroizing<[u8; 32]>,
    pub hint: Hint,
}

pub enum Work {
    Lookup(Lookup),
    Publish(Box<Publish>),
}

pub enum Outcome {
    Found {
        sequence: i64,
        hint: Hint,
    },
    NoVerifiedHint,
    /// No write was dispatched. A later reservation must exceed this value.
    ObservedSequence(i64),
    Published {
        sequence: i64,
        stored_at: u32,
    },
}

pub struct ResultTicket {
    generation: u64,
    deadline: Instant,
    receiver: oneshot::Receiver<Result<Outcome>>,
    gate: Arc<Gate>,
}

impl ResultTicket {
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

struct Completion(Arc<tokio::sync::Notify>);

impl Drop for Completion {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl Drop for ResultTicket {
    fn drop(&mut self) {
        self.gate.stop();
    }
}

/// Keep one slot for the lifetime of an Owner, including stop and restart.
/// A retired socket blocks a second actor until its address is released.
#[derive(Default)]
pub struct Discovery {
    completed: Arc<tokio::sync::Notify>,
    generation: u64,
    active: Option<Running>,
    retired: Option<SocketAddrV4>,
}

struct Running {
    address: SocketAddrV4,
    node: AsyncDht,
    current: Arc<Gate>,
    tasks: JoinSet<()>,
    requests: Arc<Semaphore>,
    writes: Arc<Semaphore>,
}

/// Stop and dispatch share the same short critical section. No socket I/O,
/// await, or result processing may keep this lock held.
struct Gate(Mutex<bool>);

/// Authorization issued and revoked by the serial account Owner. Revocation
/// and the first, synchronous SDK dispatch share the gate. A previously
/// dispatched request is still drained by the worker.
#[derive(Clone)]
pub struct RoutePermit {
    gate: Arc<Gate>,
    stopping: Arc<AtomicBool>,
}

impl RoutePermit {
    pub fn new(stopping: Arc<AtomicBool>) -> Self {
        Self {
            gate: Arc::new(Gate(Mutex::new(true))),
            stopping,
        }
    }

    pub fn revoke(&self) {
        self.gate.stop();
    }

    fn admit<T>(&self, action: impl FnOnce() -> T) -> Result<T> {
        self.gate.admit(|| {
            ensure!(
                !self.stopping.load(Ordering::Acquire),
                "recovery owner stopped"
            );
            Ok(action())
        })?
    }
}

struct WorkGate<'a> {
    node: &'a Gate,
    request: &'a Gate,
    owner: Option<&'a RoutePermit>,
}

impl WorkGate<'_> {
    fn admit<T>(&self, action: impl FnOnce() -> T) -> Result<T> {
        self.node.admit(|| {
            self.request.admit(|| {
                if let Some(owner) = self.owner {
                    owner.admit(action)
                } else {
                    Ok(action())
                }
            })
        })??
    }
}

impl Gate {
    fn admit<T>(&self, action: impl FnOnce() -> T) -> Result<T> {
        let current = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("discovery gate unavailable"))?;
        ensure!(*current, "discovery access revoked");
        Ok(action())
    }

    fn stop(&self) {
        if let Ok(mut current) = self.0.lock() {
            *current = false;
        }
    }
}

impl Discovery {
    /// Coalesced wake only. poll() still enforces the generation, gate and deadline.
    pub async fn completed(&self) {
        self.completed.notified().await;
    }

    pub fn start(&mut self, topology: &Topology, route: &FreshRoute2) -> Result<()> {
        topology.check_route(route)?;
        self.maintain();
        ensure!(self.active.is_none(), "discovery already started");
        if let Some(address) = self.retired {
            let released = UdpSocket::bind(address)
                .map_err(|_| anyhow::anyhow!("previous discovery socket not released"))?;
            drop(released);
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("discovery generation exhausted"))?;
        let node = topology.node()?;
        // Record the bound socket before returning control to the caller.
        // Cancelling an asynchronous start between these steps could lose
        // the address needed to prove that the retired actor stopped.
        #[allow(deprecated)]
        let address = node.info().local_addr();
        self.active = Some(Running {
            address,
            node: node.as_async(),
            current: Arc::new(Gate(Mutex::new(true))),
            tasks: JoinSet::new(),
            requests: Arc::new(Semaphore::new(2)),
            writes: Arc::new(Semaphore::new(1)),
        });
        self.retired = None;
        self.generation = generation;
        Ok(())
    }

    pub fn maintain(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        while let Some(joined) = active.tasks.try_join_next() {
            if joined.is_err() {
                active.current.stop();
            }
        }
        if active.current.admit(|| ()).is_err() {
            self.stop();
        }
    }

    pub fn running(&mut self) -> bool {
        self.maintain();
        self.active.is_some()
    }

    #[cfg(test)]
    pub(crate) fn outstanding(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |node| 2 - node.requests.available_permits())
    }

    pub fn stop(&mut self) {
        if let Some(mut active) = self.active.take() {
            active.current.stop();
            self.retired = Some(active.address);
            active.tasks.abort_all();
        }
    }

    pub async fn wait_stopped(&mut self) -> Result<()> {
        self.stop();
        let Some(address) = self.retired else {
            return Ok(());
        };
        timeout(DRAIN_DEADLINE, async {
            loop {
                if UdpSocket::bind(address).is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("discovery socket did not close"))?;
        self.retired = None;
        Ok(())
    }

    #[cfg(test)]
    pub fn submit(&mut self, work: Work) -> Result<ResultTicket> {
        self.submit_inner(work, None)
    }

    pub fn can_submit(&mut self, publishing: bool) -> bool {
        self.maintain();
        self.active.as_ref().is_some_and(|active| {
            active.requests.available_permits() != 0
                && (!publishing || active.writes.available_permits() != 0)
        })
    }

    pub fn submit_guarded(&mut self, work: Work, owner: RoutePermit) -> Result<ResultTicket> {
        self.submit_inner(work, Some(owner))
    }

    fn submit_inner(&mut self, work: Work, owner: Option<RoutePermit>) -> Result<ResultTicket> {
        self.maintain();
        let Some(active) = &mut self.active else {
            bail!("discovery not running");
        };
        let request = active.requests.clone().try_acquire_owned()?;
        let write = match &work {
            Work::Publish(_) => Some(active.writes.clone().try_acquire_owned()?),
            Work::Lookup(_) => None,
        };
        let (sender, receiver) = oneshot::channel();
        let node = active.node.clone();
        let current = active.current.clone();
        let gate = Arc::new(Gate(Mutex::new(true)));
        let job_gate = gate.clone();
        let deadline = Instant::now() + DISPLAY_DEADLINE;
        let completed = self.completed.clone();
        active.tasks.spawn(async move {
            // Publish the wake after the result (or sender drop) and permits.
            let _completion = Completion(completed);
            let sender = sender;
            // Both permits remain held even after the display deadline or
            // cancellation. Retrying early would leave work in the SDK actor.
            let (_request, _write) = (request, write);
            let permission = WorkGate {
                node: &current,
                request: &job_gate,
                owner: owner.as_ref(),
            };
            if permission.admit(|| ()).is_err() {
                return;
            }
            let outcome = timeout(DRAIN_DEADLINE, run(&node, &permission, deadline, work)).await;
            match outcome {
                Ok(result) if permission.admit(|| ()).is_ok() && Instant::now() < deadline => {
                    let _ = sender.send(result);
                }
                Ok(_) => {}
                Err(_) => current.stop(),
            }
        });
        Ok(ResultTicket {
            generation: self.generation,
            deadline,
            receiver,
            gate,
        })
    }

    pub fn poll(&mut self, ticket: &mut ResultTicket) -> Result<Option<Outcome>> {
        self.maintain();
        ensure!(
            ticket.generation == self.generation && self.active.is_some(),
            "discovery access revoked"
        );
        ensure!(Instant::now() < ticket.deadline, "discovery result expired");
        match ticket.receiver.try_recv() {
            Ok(result) => result.map(Some),
            Err(oneshot::error::TryRecvError::Empty) => Ok(None),
            Err(oneshot::error::TryRecvError::Closed) => bail!("discovery stopped before result"),
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Latest {
    sequence: i64,
    bytes: Vec<u8>,
    hint: Hint,
    conflict: bool,
}

async fn lookup(node: &AsyncDht, gate: &WorkGate<'_>, request: &Lookup) -> Result<Option<Latest>> {
    ensure!(
        request.floor >= 0 && request.ceiling > request.floor,
        "invalid publication range"
    );
    let response =
        gate.admit(|| node.get_mutable_detailed(request.key.record_key(), None, None))?;
    let mut items = response.items;
    let mut latest: Option<Latest> = None;
    while let Some(item) = items.next().await {
        let sequence = item.seq();
        if item.key() != request.key.record_key()
            || item.salt().is_some()
            || sequence < request.floor
            || sequence > request.ceiling
            || latest
                .as_ref()
                .is_some_and(|known| sequence < known.sequence)
        {
            continue;
        }
        let Ok(hint) = wire::authenticate(&request.key, request.binding, sequence, item.value())
        else {
            continue;
        };
        if hint.issued > request.wall {
            continue;
        }
        if let Some(known) = latest.as_mut().filter(|known| sequence == known.sequence) {
            known.conflict |= known.bytes != item.value();
            continue;
        }
        latest = Some(Latest {
            sequence,
            bytes: item.value().to_vec(),
            hint,
            conflict: false,
        });
    }
    response.outcome.recv().await;
    ensure!(
        !latest.as_ref().is_some_and(|candidate| candidate.conflict),
        "conflicting discovery records"
    );
    Ok(latest)
}

async fn run(
    node: &AsyncDht,
    current: &WorkGate<'_>,
    deadline: Instant,
    work: Work,
) -> Result<Outcome> {
    match work {
        Work::Lookup(query) => match lookup(node, current, &query).await? {
            Some(Latest { sequence, hint, .. }) if query.wall < hint.expires => {
                Ok(Outcome::Found { sequence, hint })
            }
            _ => Ok(Outcome::NoVerifiedHint),
        },
        Work::Publish(request) => {
            let Publish {
                prior,
                reserved_sequence,
                hint,
                signing_seed,
            } = *request;
            let signing = SigningKey::from_bytes(&signing_seed);
            ensure!(
                &signing.verifying_key().to_bytes() == prior.key.record_key()
                    && hint.binding == prior.binding,
                "publication direction changed"
            );
            ensure!(
                reserved_sequence > prior.floor && reserved_sequence <= prior.ceiling,
                "publication sequence was not reserved in range"
            );
            let latest = lookup(node, current, &prior)
                .await?
                .map(|item| item.sequence);
            if let Some(sequence) = latest.filter(|sequence| *sequence >= reserved_sequence) {
                return Ok(Outcome::ObservedSequence(sequence));
            }
            let sequence = reserved_sequence;
            let bytes = wire::seal(&prior.key, &hint, sequence, prior.wall)?;
            let item = MutableItem::new(signing, &bytes, sequence, None);
            let put = node.put_mutable(item, latest);
            tokio::pin!(put);
            // In Mainline 8.0.1, the first poll sends the actor message and
            // then polls its reply. Subsequent polls only observe that reply.
            let mut first = true;
            let written = poll_fn(|cx| {
                if std::mem::take(&mut first) {
                    current
                        .admit(|| {
                            if Instant::now() >= deadline {
                                return std::task::Poll::Ready(Err(anyhow::anyhow!(
                                    "discovery publication expired"
                                )));
                            }
                            put.as_mut().poll(cx).map(|result| {
                                result.map_err(|_| anyhow::anyhow!("discovery write not confirmed"))
                            })
                        })
                        .unwrap_or_else(|error| std::task::Poll::Ready(Err(error)))
                } else {
                    put.as_mut().poll(cx).map(|result| {
                        result.map_err(|_| anyhow::anyhow!("discovery write not confirmed"))
                    })
                }
            })
            .await?;
            ensure!(written.stored_at > 0, "no discovery store acknowledgement");
            Ok(Outcome::Published {
                sequence,
                stored_at: written.stored_at,
            })
        }
    }
}
