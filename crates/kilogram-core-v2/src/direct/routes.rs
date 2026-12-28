//! Connection reachability, not human presence or delivery confirmation.
//! Subscribe only after mutual authentication. A weak observer cannot extend
//! a QUIC connection's lifetime. The owner handles loss of the last path.
use super::*;
use anyhow::Context as _;
use futures_core::Stream;
use iroh::endpoint::{PathEventStream, Side, WeakConnectionHandle};
use std::task::{Context, Poll};

struct Watch {
    link: WeakConnectionHandle,
    changes: PathEventStream,
}

impl Watch {
    fn attach(slot: &mut Option<Self>, conn: &Connection) {
        if slot
            .as_ref()
            .and_then(|w| w.link.upgrade())
            .is_some_and(|c| c.stable_id() == conn.stable_id())
        {
            return;
        }
        // Subscribe before taking the snapshot. Replacement also drops any
        // unconsumed events from the previous connection.
        *slot = Some(Self {
            link: conn.weak_handle(),
            changes: conn.path_events(),
        });
    }

    fn current(&self) -> Option<&'static str> {
        let c = self.link.upgrade()?;
        c.close_reason().is_none().then(|| transport::selected(&c))
    }

    fn drain(slot: &mut Option<Self>, cx: &mut Context<'_>) -> bool {
        let Some(watch) = slot else { return false };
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
    shown: Option<&'static str>,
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
    fn change(&mut self, scope: Id, kind: &'static str) -> Option<Event> {
        if self.shown == Some(kind) {
            return None;
        }
        self.shown = Some(kind);
        phase(match kind {
            "direct" => "route_direct",
            "relay" => "route_relay",
            "connecting" => "route_connecting",
            "unavailable" => "route_unavailable",
            _ => "route_unknown",
        });
        let scope = encode(&scope);
        Some(match kind {
            "connecting" => Event::Connecting { scope },
            "unavailable" => Event::Unavailable { scope },
            _ => Event::Path { scope, kind },
        })
    }

    pub(super) fn invalidate(
        &mut self,
        scope: Id,
        disconnected: bool,
        redial: bool,
    ) -> Option<Event> {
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
        self.change(scope, kind)
    }

    pub(super) fn received(&mut self, scope: Id, conn: &Connection) -> Option<Event> {
        if conn.side() == Side::Server {
            Watch::attach(&mut self.incoming, conn);
        } else {
            Watch::attach(&mut self.outgoing, conn);
        }
        self.refresh(scope)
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

    fn poll(&mut self, scope: Id, cx: &mut Context<'_>) -> Option<Event> {
        let changed = Watch::drain(&mut self.outgoing, cx);
        if Watch::drain(&mut self.incoming, cx) || changed {
            self.refresh(scope)
        } else {
            None
        }
    }
}

// Dropping the owner slot cancels the accept loop, including a pending read.
// The driver's JoinSet reaps it and joins every reader on rebind and shutdown.
pub(super) struct Reverse {
    id: usize,
    cancel: tokio::sync::oneshot::Sender<()>,
}

impl Peer {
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

    pub(super) async fn route_change(&mut self) -> Event {
        std::future::poll_fn(|cx| {
            for (&scope, peer) in &mut self.peers {
                if let Some(rx) = &mut peer.stalled
                    && let Poll::Ready(result) = std::pin::Pin::new(rx).poll(cx)
                {
                    peer.stalled = None;
                    if result.is_ok()
                        && peer.active
                        && let Some(event) = peer.routes.invalidate(scope, false, true)
                    {
                        return Poll::Ready(event);
                    }
                }
                if let Some(event) = peer.routes.poll(scope, cx) {
                    if matches!(event, Event::Unavailable { .. })
                        && self.network.uses_relay()
                        && self.online
                        && self.selected.is_some_and(|(id, _)| id == scope)
                    {
                        peer.last_path_lost();
                    }
                    return Poll::Ready(event);
                }
            }
            Poll::Pending
        })
        .await
    }
}
