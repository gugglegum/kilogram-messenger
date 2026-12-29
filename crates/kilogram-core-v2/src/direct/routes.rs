//! Connection reachability, not human presence or delivery confirmation.
//! Subscribe only after mutual authentication. A weak observer cannot extend
//! a QUIC connection's lifetime. The owner handles loss of the last path.
use super::*;
use anyhow::Context as _;
use futures_core::Stream;
use iroh::endpoint::{PathEventStream, Side, WeakConnectionHandle};
use std::net::SocketAddr;
use std::task::{Context, Poll};

struct Watch {
    link: WeakConnectionHandle,
    changes: PathEventStream,
    idle_close: std::pin::Pin<Box<dyn Future<Output = bool> + Send>>,
}

impl Watch {
    fn attach(slot: &mut Option<Self>, conn: &Connection, scope: Id) {
        if slot
            .as_ref()
            .and_then(|w| w.link.upgrade())
            .is_some_and(|c| c.stable_id() == conn.stable_id())
        {
            return;
        }
        // Subscribe before taking the snapshot. Replacement also drops any
        // unconsumed events from the previous connection.
        // The receive task may drop the final strong reference before
        // the owner observes the close. Register for its reason now.
        let closed = conn.weak_handle().closed();
        *slot = Some(Self {
            link: conn.weak_handle(),
            changes: conn.path_events(),
            idle_close: Box::pin(async move {
                closed.await.is_some_and(|c| {
                    field::Trace::peer(&scope).closed(&c.reason);
                    pool::released(&c.reason)
                })
            }),
        });
    }

    fn current(&self) -> Option<&'static str> {
        let c = self.link.upgrade()?;
        c.close_reason().is_none().then(|| transport::selected(&c))
    }

    fn drain(slot: &mut Option<Self>, cx: &mut Context<'_>, retired: &mut bool) -> bool {
        let Some(watch) = slot else { return false };
        if let Poll::Ready(idle) = watch.idle_close.as_mut().poll(cx) {
            *retired |= idle;
            *slot = None;
            return true;
        }
        // Include Lagged. We always read the latest selection from Iroh.
        for n in 0..16 {
            match std::pin::Pin::new(&mut watch.changes).poll_next(cx) {
                Poll::Pending => return n > 0,
                Poll::Ready(None) => {
                    *slot = None;
                    return true;
                }
                Poll::Ready(Some(_)) => {}
            }
        }
        cx.waker().wake_by_ref();
        true
    }
}

#[derive(Default)]
pub(super) struct Routes {
    outgoing: Option<Watch>,
    incoming: Option<Watch>,
    // Two Hellos can reach us before the caller chooses its winning
    // stream. The most recent arrival need not be the winner. Keep one
    // weak, authenticated sibling for a replay, never a second reader.
    sibling: Option<(WeakConnectionHandle, Instant)>,
    shown: Option<&'static str>,
    recent: Option<Recent>,
    trial: Option<fresh::Trial>,
    order: Option<fresh::Preference>,
    retired: bool,
}

// Only a selected IP path of an authenticated contact can populate this
// slot. Never persist an address or take it from an invitation or a NAT
// announcement. Use it for one reconnect alongside the usual relays.
struct Recent {
    endpoint: Id,
    addr: SocketAddr,
    at: Instant,
}

impl Recent {
    fn observed(link: &Connection) -> Option<Self> {
        if link.close_reason().is_some() {
            return None;
        }
        let paths = link.paths();
        let path = paths.iter().find(|p| p.is_selected())?;
        let iroh::TransportAddr::Ip(addr) = path.remote_addr() else {
            return None;
        };
        Some(Self {
            endpoint: *link.remote_id().as_bytes(),
            addr: *addr,
            at: Instant::now(),
        })
    }

    fn usable(&self, network: Network, endpoint: Id, now: Instant) -> bool {
        if self.endpoint != endpoint
            || !network.uses_relay()
            || now.saturating_duration_since(self.at) >= Duration::from_secs(90)
            || self.addr.port() < 1024
        {
            return false;
        }
        let ip = self.addr.ip().to_canonical();
        #[cfg(all(test, feature = "direct-tests"))]
        if network.relay_port.is_some() {
            return ip.is_loopback();
        }
        if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            return false;
        }
        match ip {
            std::net::IpAddr::V4(v4) => {
                !v4.is_link_local() && v4.octets()[0] > 0 && v4.octets()[0] < 224
            }
            std::net::IpAddr::V6(v6) => !v6.is_unicast_link_local(),
        }
    }
}

fn preferred_path(
    outgoing: Option<&'static str>,
    incoming: impl FnOnce() -> Option<&'static str>,
) -> &'static str {
    match outgoing {
        Some("unknown") | None => incoming().or(outgoing).unwrap_or("unavailable"),
        Some("relay") if incoming() == Some("direct") => "direct",
        Some(path) => path,
    }
}

#[test]
fn direct_handover_prefers_a_selected_path() {
    for path in ["direct", "relay"] {
        assert_eq!(preferred_path(Some("unknown"), || Some(path)), path);
        assert_eq!(preferred_path(None, || Some(path)), path);
        let mut consulted = false;
        let chosen = preferred_path(Some(path), || {
            consulted = true;
            None
        });
        assert_eq!(chosen, path);
        assert_eq!(consulted, path == "relay");
    }
    assert_eq!(preferred_path(Some("relay"), || Some("direct")), "direct");
    assert_eq!(preferred_path(Some("direct"), || Some("relay")), "direct");
    assert_eq!(preferred_path(Some("unknown"), || None), "unknown");
    assert_eq!(
        preferred_path(Some("unknown"), || Some("unknown")),
        "unknown"
    );
    assert_eq!(preferred_path(None, || Some("unknown")), "unknown");
    assert_eq!(preferred_path(None, || None), "unavailable");
}

impl Routes {
    pub(super) fn attempting(&self) -> bool {
        self.trial.as_ref().is_some_and(fresh::Trial::pending)
    }

    // Count crossed connections separately. The fresh path only replaces
    // a relayed path. Its parent can become direct, cancelling the trial.
    pub(super) fn weight(&self) -> usize {
        [&self.incoming, &self.outgoing]
            .into_iter()
            .flatten()
            .filter(|w| w.current().is_some())
            .count()
            .max(1)
    }

    pub(super) fn retire(&mut self, scope: Id) -> Option<Event> {
        field::Trace::peer(&scope).mark("idle_release");
        for w in [&self.incoming, &self.outgoing].into_iter().flatten() {
            if let Some(c) = w.link.upgrade() {
                pool::release(&c);
            }
        }
        self.invalidate(scope, false, false)
    }

    // Both ends must choose the same authenticated parent on crossed dials.
    // Follow the same ordering as Peer::for_send.
    pub(super) fn arm_reciprocal(
        &mut self,
        ep: &Endpoint,
        network: Network,
        tasks: &mut JoinSet<()>,
        scope: Id,
        tx: &mpsc::Sender<RequestIn>,
    ) {
        if !network.uses_relay()
            || self.shown != Some("relay")
            || ep.addr().ip_addrs().next().is_none()
        {
            return;
        }
        let live = |slot: &Option<Watch>| {
            slot.as_ref()?
                .link
                .upgrade()
                .filter(|c| c.close_reason().is_none() && transport::selected(c) == "relay")
        };
        let (parent, crossed) = match (live(&self.outgoing), live(&self.incoming)) {
            (Some(a), Some(b)) => (if ep.id() < a.remote_id() { a } else { b }, true),
            (Some(c), None) | (None, Some(c)) => (c, false),
            _ => return,
        };
        if self
            .trial
            .as_ref()
            .and_then(fresh::Trial::parent)
            .is_some_and(|p| p.stable_id() == parent.stable_id())
        {
            return;
        }
        self.trial = Some(fresh::Trial::start(
            ep,
            &parent,
            network,
            crossed,
            tasks,
            (scope, tx),
            self.order.take(),
        ));
    }

    pub(super) fn fresh_for(&self, parent: &Connection) -> Option<Connection> {
        let trial = self.trial.as_ref()?;
        (trial.parent()?.stable_id() == parent.stable_id()).then(|| trial.selected())?
    }

    pub(super) fn take_recent(&mut self, network: Network, endpoint: Id) -> Option<SocketAddr> {
        self.recent
            .take()
            .filter(|r| r.usable(network, endpoint, Instant::now()))
            .map(|r| r.addr)
    }

    fn change(&mut self, scope: Id, kind: &'static str) -> Option<Event> {
        if self.shown == Some(kind) {
            return None;
        }
        self.shown = Some(kind);
        let label = match kind {
            "direct" => "route_direct",
            "relay" => "route_relay",
            "connecting" => "route_connecting",
            "unavailable" => "route_unavailable",
            _ => "route_unknown",
        };
        phase(label);
        let trace = field::Trace::peer(&scope);
        trace.mark(label);
        if field::enabled() && matches!(kind, "relay" | "direct") {
            let selected = self
                .trial
                .as_ref()
                .and_then(fresh::Trial::selected)
                .or_else(|| {
                    [&self.outgoing, &self.incoming]
                        .into_iter()
                        .flatten()
                        .filter(|w| w.current() == Some(kind))
                        .find_map(|w| w.link.upgrade())
                });
            if let Some(link) = selected {
                trace.connection(&link);
            }
        }
        let scope = encode(&scope);
        Some(match kind {
            "connecting" => Event::Connecting { scope },
            "unavailable" => Event::Unavailable { scope },
            _ => Event::Path { scope, kind },
        })
    }

    pub(super) fn forget_order(&mut self) {
        self.order = None;
    }

    pub(super) fn invalidate(
        &mut self,
        scope: Id,
        disconnected: bool,
        redial: bool,
    ) -> Option<Event> {
        self.recent = None;
        self.sibling = None;
        self.trial = None;
        if disconnected {
            // Give established QUIC connections the whole outage grace period
            // to notify the other side. Neither close nor timeouts imply ACK.
            for watch in [&self.incoming, &self.outgoing].into_iter().flatten() {
                if let Some(conn) = watch.link.upgrade() {
                    conn.close(0u32.into(), b"offline");
                }
            }
        }
        self.outgoing = None;
        self.incoming = None;
        // A genuine live-to-live switch restarts selected work. Never
        // insert a false offline transition between two attempts.
        self.change(scope, if redial { "connecting" } else { "unavailable" })
    }

    pub(super) fn reachable(&self) -> bool {
        matches!(self.shown, Some("direct" | "relay"))
    }

    pub(super) fn announced(&self) -> bool {
        self.shown.is_some()
    }

    pub(super) fn starting(&mut self, scope: Id) -> Option<Event> {
        if matches!(self.shown, None | Some("unavailable")) {
            self.change(scope, "connecting")
        } else {
            None
        }
    }

    fn refresh(&mut self, scope: Id) -> Option<Event> {
        // A direct path on either authenticated connection can carry sends.
        let kind = preferred_path(self.outgoing.as_ref().and_then(Watch::current), || {
            self.incoming.as_ref().and_then(Watch::current)
        });
        if let Some(trial) = &self.trial {
            let current = trial.parent().is_some_and(|p| {
                [&self.incoming, &self.outgoing]
                    .into_iter()
                    .flatten()
                    .filter_map(|w| w.link.upgrade())
                    .any(|c| c.stable_id() == p.stable_id())
            });
            if !current || kind != "relay" {
                self.trial = None;
            } else if trial.selected().is_some() {
                self.order = trial.preference();
                return self.change(scope, "direct");
            }
        }
        self.change(scope, kind)
    }

    pub(super) fn received(&mut self, scope: Id, conn: &Connection) -> Option<Event> {
        if let Some(recent) = Recent::observed(conn) {
            self.remember(recent);
        }
        if conn.side() == Side::Server {
            if let Some(old) = self.accepted()
                && old.stable_id() != conn.stable_id()
                && old.remote_id() == conn.remote_id()
                && old.close_reason().is_none()
            {
                self.sibling = Some((old.weak_handle(), Instant::now()));
            }
            Watch::attach(&mut self.incoming, conn, scope);
        } else {
            Watch::attach(&mut self.outgoing, conn, scope);
        }
        self.refresh(scope)
    }

    fn remember(&mut self, recent: Recent) {
        if self.shown != Some("direct")
            || self.recent.as_ref().is_none_or(|r| r.addr != recent.addr)
        {
            mapping::trace_path("remote_", recent.addr);
            phase(if recent.addr.is_ipv4() {
                "selected_ipv4"
            } else {
                "selected_ipv6"
            });
        }
        self.recent = Some(recent);
    }

    pub(super) fn sent(&mut self, scope: Id, conn: &Connection) -> Option<Event> {
        if conn.side() == Side::Server {
            self.outgoing = None;
        }
        self.received(scope, conn)
    }

    pub(super) fn failed(&mut self, scope: Id, last: Option<usize>) -> Option<Event> {
        self.outgoing = None;
        if self.accepted().is_some_and(|c| Some(c.stable_id()) == last) {
            self.incoming = None;
        }
        self.refresh(scope)
    }

    fn accepted(&self) -> Option<Connection> {
        self.incoming.as_ref()?.link.upgrade()
    }

    pub(super) fn poll(&mut self, scope: Id, cx: &mut Context<'_>) -> Option<Event> {
        self.retired = false;
        let out = Watch::drain(&mut self.outgoing, cx, &mut self.retired);
        let incoming = Watch::drain(&mut self.incoming, cx, &mut self.retired);
        let trial = self.trial.as_mut().is_some_and(|t| t.poll(cx));
        if out || incoming || trial {
            // A relay connection can migrate to IP after the authenticated
            // reply. Do not refresh the lifetime on unrelated path events.
            let mut observed = None;
            for (changed, slot) in [(out, &self.outgoing), (incoming, &self.incoming)] {
                if !changed {
                    continue;
                }
                let Some(watch) = slot else {
                    continue;
                };
                if let Some(c) = watch.link.upgrade()
                    && let Some(recent) = Recent::observed(&c)
                    && (self.shown != Some("direct")
                        || self.recent.as_ref().is_none_or(|r| r.addr != recent.addr))
                {
                    observed = Some(recent);
                    break;
                }
            }
            if let Some(recent) = observed {
                self.remember(recent);
            }
            self.refresh(scope)
        } else {
            None
        }
    }
}

#[test]
fn direct_recent_is_scoped_and_expires() -> Result<()> {
    let net = Network::internet();
    let endpoint = [4; 32];
    let now = Instant::now();
    let addr = "192.168.9.9:40404".parse()?;
    let hint = || Recent {
        endpoint,
        addr,
        at: now,
    };
    assert!(hint().usable(net, endpoint, now + Duration::from_secs(89)));
    assert!(!hint().usable(net, endpoint, now + Duration::from_secs(90)));
    assert!(!hint().usable(net, [5; 32], now));
    assert!(!hint().usable(Network::local(), endpoint, now));
    for bad in [
        "127.0.0.1:8080",
        "[::1]:8080",
        "192.168.9.9:53",
        "[fe80::1]:9999",
        "[::ffff:127.0.0.1]:8080",
        "0.0.0.0:9999",
        "224.1.1.1:4433",
    ] {
        assert!(
            !Recent {
                addr: bad.parse()?,
                ..hint()
            }
            .usable(net, endpoint, now)
        );
    }
    let mut r = Routes {
        recent: Some(hint()),
        ..Default::default()
    };
    assert_eq!(r.take_recent(net, endpoint), Some(hint().addr));
    assert_eq!(r.take_recent(net, endpoint), None);
    for online in [false, true] {
        r.recent = Some(hint());
        r.invalidate([1; 32], !online, online);
        assert_eq!(r.take_recent(net, endpoint), None);
    }
    Ok(())
}

// Dropping the owner slot cancels the accept loop, including a pending read.
// The driver's JoinSet reaps it and joins every reader on rebind and shutdown.
pub(super) struct Reverse {
    id: usize,
    cancel: tokio::sync::oneshot::Sender<()>,
}

impl Peer {
    // Only a live, authenticated incoming chat can rescue an outgoing
    // stream. A raw QUIC handshake or an invitation must never qualify.
    pub(super) fn return_path(&self, network: Network) -> Option<Connection> {
        if !self.active || self.verified.is_none() || self.greeting.is_some() {
            return None;
        }
        let current = self.link.as_ref()?;
        let remote = self.contact.remote;
        let eligible = |c: &Connection| {
            c.stable_id() != current.stable_id()
                && c.close_reason().is_none()
                && c.remote_id().as_bytes() == &remote.endpoint
                && transport::matches_route(network, c, remote)
        };
        self.routes.accepted().filter(eligible).or_else(|| {
            let (link, saved) = self.routes.sibling.as_ref()?;
            if saved.elapsed() >= transport::WAIT {
                return None;
            }
            link.upgrade().filter(eligible)
        })
    }

    pub(super) fn for_send(&self, local: Id, network: Network) -> Option<Connection> {
        let route = self.contact.remote;
        let usable = |c: &Connection| {
            c.close_reason().is_none()
                && c.remote_id().as_bytes() == &route.endpoint
                && transport::matches_route(network, c, route)
        };
        let current = self.link.clone().filter(usable);
        if !self.active || self.verified.is_none() || self.greeting.is_some() {
            return current;
        }
        let Some(inbound) = self.routes.accepted().filter(usable) else {
            return current;
        };
        // A peer may have changed networks while our old relay still looks
        // live. Replay its read boundary on the just-authenticated session.
        // Keep a working direct path and the normal tie break for other work.
        if matches!(self.flight, Some(Flight::Read))
            && self.read.replay_on == Some(inbound.stable_id())
            && current.as_ref().is_some_and(|c| {
                c.stable_id() != inbound.stable_id() && transport::selected(c) == "relay"
            })
        {
            phase("read_on_fresh_link");
            return Some(inbound);
        }
        // Crossed dials must converge on the same initiator at both ends.
        // Path quality takes precedence over that deterministic tie break.
        if let Some(c) = current {
            let a = transport::selected(&c);
            let b = transport::selected(&inbound);
            if c.side() == Side::Client
                && (a == "direct" && b != "direct" || a == b && local < route.endpoint)
            {
                return Some(c);
            }
        }
        Some(inbound)
    }
}

impl Node {
    pub(super) fn dispatch(
        &mut self,
        link: &Connection,
        packet: Packet,
        events: &mut Vec<Event>,
    ) -> Result<Response> {
        if link.side() == Side::Client
            && let Packet::Chat { scope, .. } = &packet
        {
            let peer = self.peers.get(scope).context("missing contact")?;
            ensure!(
                self.online
                    && peer.active
                    && peer.verified.is_some()
                    && peer
                        .reverse
                        .as_ref()
                        .is_some_and(|r| r.id == link.stable_id() && !r.cancel.is_closed())
                    && transport::matches_route(self.network, link, peer.contact.remote),
                "expired reverse stream"
            );
        }
        self.handle(link, packet, events)
    }

    pub(super) fn complete_and_listen(
        &mut self,
        outcome: Outcome,
        events: &mut Vec<Event>,
        readers: &mut JoinSet<()>,
        tx: &mpsc::Sender<RequestIn>,
    ) -> Result<()> {
        let Some(id) = self.complete(outcome, events)? else {
            return Ok(());
        };
        let peer = self.peers.get_mut(&id).context("authenticated peer")?;
        let c = peer.link.as_ref().context("authenticated connection")?;
        if c.side() != Side::Client
            || c.close_reason().is_some()
            || !self.online
            || peer
                .reverse
                .as_ref()
                .is_some_and(|r| r.id == c.stable_id() && !r.cancel.is_closed())
        {
            return Ok(());
        }
        let (cancel, stopped) = tokio::sync::oneshot::channel();
        peer.reverse = Some(Reverse {
            id: c.stable_id(),
            cancel,
        });
        let (client, network, tx) = (c.clone(), self.network, tx.clone());
        readers.spawn(async move {
            tokio::select! {
                biased;
                _ = stopped => {},
                _ = transport::serve(client, network, tx) => {},
            }
        });
        Ok(())
    }

    pub(super) async fn route_change(&mut self) -> (Id, Event) {
        std::future::poll_fn(|cx| {
            for (&scope, peer) in &mut self.peers {
                if let Some(rx) = &mut peer.stalled
                    && let Poll::Ready(result) = std::pin::Pin::new(rx).poll(cx)
                {
                    peer.stalled = None;
                    if let Ok(reused) = result
                        && peer.active
                    {
                        // The failed IP and a verified return path may coexist
                        // after the other device changes networks. Only retire
                        // the old sender. Never erase a newer incoming route.
                        let event = if let Some(inbound) = peer.return_path(self.network) {
                            peer.reverse = None;
                            if reused == Some(inbound.stable_id()) {
                                peer.link = Some(inbound.clone());
                                peer.routes.sent(scope, &inbound)
                            } else {
                                peer.routes.failed(scope, None)
                            }
                        } else {
                            peer.routes.invalidate(scope, false, true)
                        };
                        if let Some(event) = event {
                            return Poll::Ready((scope, event));
                        }
                    }
                }
                if let Some(event) = peer.routes.poll(scope, cx) {
                    if matches!(event, Event::Unavailable { .. })
                        && !peer.routes.retired
                        && self.network.uses_relay()
                        && self.online
                        && self.selected.is_some_and(|(id, _)| id == scope)
                    {
                        peer.last_path_lost();
                    }
                    return Poll::Ready((scope, event));
                }
            }
            Poll::Pending
        })
        .await
    }
}
