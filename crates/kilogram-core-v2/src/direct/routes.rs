//! Connection reachability, not human presence or delivery confirmation.
//! Subscribe only after mutual authentication. A weak observer cannot extend
//! a QUIC connection's lifetime. The owner handles loss of the last path.
use super::*;
use futures_core::Stream;
use iroh::endpoint::{PathEventStream, WeakConnectionHandle};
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
    // During migration a QUIC connection can outlive its selected path.
    // Keep "unknown" only if neither authenticated link knows a route.
    match outgoing {
        Some("unknown") | None => incoming().or(outgoing).unwrap_or("unavailable"),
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
        assert!(!consulted);
    }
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
        // Prefer the connection used for sends. The accepted connection can
        // stay alive independently, even when our last dial failed.
        let kind = preferred_path(self.outgoing.as_ref().and_then(Watch::current), || {
            self.incoming.as_ref().and_then(Watch::current)
        });
        self.change(scope, kind)
    }

    pub(super) fn received(&mut self, scope: Id, conn: &Connection, hello: bool) -> Option<Event> {
        if hello {
            self.outgoing = None;
        }
        Watch::attach(&mut self.incoming, conn);
        self.refresh(scope)
    }

    pub(super) fn sent(&mut self, scope: Id, conn: Option<&Connection>) -> Option<Event> {
        if let Some(conn) = conn {
            Watch::attach(&mut self.outgoing, conn);
        } else {
            self.outgoing = None;
        }
        self.refresh(scope)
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

impl Node {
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
