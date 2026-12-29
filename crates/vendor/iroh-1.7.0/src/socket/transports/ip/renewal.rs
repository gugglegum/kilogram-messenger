//! A single speculative IPv4 socket. The ordinary endpoint remains bound until
//! its own QUIC client has discovered an address on the replacement socket.
use super::*;
use crate::socket::remote_map::IpGate;
use std::{collections::BTreeSet, sync::Mutex, task::Waker};

#[derive(Clone, Debug)]
pub(crate) struct Binding(Arc<Mutex<State>>);

#[derive(Debug)]
struct State {
    primary: Arc<UdpSocket>,
    local: Watchable<SocketAddr>,
    epoch: u64,
    tried: bool,
    trial: Option<(Arc<UdpSocket>, BTreeSet<SocketAddr>)>,
    receiver: Option<Waker>,

    stun: Vec<PendingStun>,
    first_send: Option<(SocketAddr, tokio::sync::oneshot::Sender<()>)>,
}

#[derive(Clone, Debug)]
pub(crate) struct Renewal {
    pub(crate) binding: Binding,
    pub(crate) gate: IpGate,
}

#[derive(Clone, Debug)]
pub(crate) struct Route(Binding, u64);
pub(crate) struct Trial(pub(crate) Route, IpGate);

impl Binding {
    pub(super) fn new(socket: UdpSocket, local: Watchable<SocketAddr>) -> Self {
        Self(Arc::new(Mutex::new(State {
            primary: Arc::new(socket),
            local,
            epoch: 0,
            tried: false,
            trial: None,
            receiver: None,

            stun: Vec::new(),
            first_send: None,
        })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().expect("UDP binding")
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.state().epoch
    }

    pub(super) fn primary(&self) -> Arc<UdpSocket> {
        self.state().primary.clone()
    }

    // Both sockets may be used for sends during a QAD trial. Read the
    // live GSO limit, including any fallback since the last transmit.
    pub(super) fn max_transmit_segments(&self) -> NonZeroUsize {
        let s = self.state();
        let current = s.primary.max_gso_segments();
        s.trial
            .as_ref()
            .map_or(current, |(trial, _)| current.min(trial.max_gso_segments()))
    }

    #[cfg(feature = "unstable-net-report")]
    pub(crate) fn watch_send(
        &self,
        dest: SocketAddrV4,
    ) -> Option<tokio::sync::oneshot::Receiver<()>> {
        let mut s = self.state();
        if s.first_send.is_some() || s.trial.is_some() {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        s.first_send = Some((dest.into(), tx));
        Some(rx)
    }

    // Sample the watch under the existing socket-selection lock. Other
    // destinations, speculative sockets and failed writes cannot release it.
    pub(super) fn sender(&self, dest: SocketAddr) -> (Arc<UdpSocket>, Option<u64>) {
        let s = self.state();
        if let Some((trial, targets)) = &s.trial
            && targets.contains(&dest)
        {
            return (trial.clone(), None);
        }
        let watch = s
            .first_send
            .as_ref()
            .filter(|(addr, _)| *addr == dest)
            .map(|_| s.epoch);
        (s.primary.clone(), watch)
    }

    pub(super) fn sent(&self, epoch: u64, dest: SocketAddr) {
        let mut s = self.state();
        if s.epoch == epoch
            && s.first_send.as_ref().is_some_and(|(addr, _)| *addr == dest)
            && let Some((_, tx)) = s.first_send.take()
        {
            drop(s);
            let _ = tx.send(());
        }
    }

    pub(crate) fn invalidate(&self, major: bool) {
        let mut s = self.state();
        s.epoch += 1;
        s.trial = None;
        if major {
            s.tried = false;
        }

        s.stun.clear();
        s.first_send = None;
        let wake = s.receiver.take();
        drop(s);
        if let Some(w) = wake {
            w.wake();
        }
    }

    pub(super) fn recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut s = self.state();
        if !s.receiver.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
            s.receiver = Some(cx.waker().clone());
        }
        // Never propagate an error on the speculative socket to the main transport.
        let (from_trial, n) = if let Some((socket, _)) = &s.trial
            && let Poll::Ready(Ok(n)) = socket.poll_recv_noq(cx, bufs, metas)
        {
            (true, n)
        } else {
            (
                false,
                std::task::ready!(s.primary.poll_recv_noq(cx, bufs, metas))?,
            )
        };
        if s.trial.is_none() && s.stun.is_empty() {
            return Poll::Ready(Ok(n));
        }
        for (buf, meta) in bufs.iter_mut().zip(metas).take(n) {
            let from = IpSender::canonical_addr(meta.addr);
            if from_trial
                != s.trial
                    .as_ref()
                    .is_some_and(|(_, targets)| targets.contains(&from))
            {
                // NOQ ignores packets with the fixed bit clear. Respect GRO boundaries.
                for part in buf[..meta.len].chunks_mut(meta.stride.max(1)) {
                    part[0] = 0;
                }
                continue;
            }

            if !from_trial && !s.stun.is_empty() {
                for part in buf[..meta.len].chunks_mut(meta.stride.max(1)) {
                    if let Some(i) = s.stun.iter().position(|p| p.matches(from, part)) {
                        let p = s.stun.swap_remove(i);
                        let _ = p.tx.send(part.to_vec());
                        part[0] = 0;
                    }
                }
            }
        }
        Poll::Ready(Ok(n))
    }
}

impl Renewal {
    pub(crate) fn begin(&self, epoch: u64) -> Option<Trial> {
        let gate = self.gate.lock().ok()?;
        if Arc::strong_count(&gate) != 1 {
            return None;
        }
        let mut s = self.binding.state();
        if s.epoch != epoch || s.tried || s.trial.is_some() {
            return None;
        }
        s.tried = true;
        let socket = UdpSocket::bind_full(SocketAddr::new(s.local.get().ip(), 0)).ok()?;
        if socket.local_addr().ok()?.port() == s.local.get().port() {
            return None;
        }
        s.trial = Some((Arc::new(socket), BTreeSet::new()));
        let wake = s.receiver.take();
        drop(s);
        if let Some(w) = wake {
            w.wake();
        }
        Some(Trial(Route(self.binding.clone(), epoch), self.gate.clone()))
    }
}

impl Route {
    pub(crate) fn register(&self, dst: SocketAddr) -> bool {
        let mut s = self.0.state();
        if s.epoch != self.1 {
            return false;
        }
        if let Some((_, targets)) = s.trial.as_mut() {
            targets.insert(dst);
            return true;
        }
        false
    }
}

impl Trial {
    pub(crate) fn promote(self) -> bool {
        let gate = self.1.lock().expect("ip gate");
        if Arc::strong_count(&gate) != 1 {
            return false;
        }
        let Route(binding, epoch) = &self.0;
        let mut s = binding.state();
        if s.epoch != *epoch {
            return false;
        }
        let Some((socket, _)) = &s.trial else {
            return false;
        };
        let Ok(addr) = socket.local_addr() else {
            return false;
        };
        s.primary = socket.clone();
        s.trial = None;
        s.epoch += 1;

        s.stun.clear();
        s.first_send = None;
        s.local.set(addr).ok();
        let wake = s.receiver.take();
        drop(s);
        if let Some(w) = wake {
            w.wake();
        }
        true
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        let Route(binding, epoch) = &self.0;
        let mut s = binding.state();
        if s.epoch == *epoch {
            s.trial = None;
            let wake = s.receiver.take();
            drop(s);
            if let Some(w) = wake {
                w.wake();
            }
        }
    }
}

#[derive(Debug)]
struct PendingStun {
    server: SocketAddr,
    nonce: [u8; 12],
    tx: tokio::sync::oneshot::Sender<Vec<u8>>,
}

impl PendingStun {
    fn matches(&self, from: SocketAddr, packet: &[u8]) -> bool {
        self.server == from
            && (20..=1500).contains(&packet.len())
            && packet[..2] == [1, 1]
            && packet[4..8] == [0x21, 0x12, 0xa4, 0x42]
            && packet[8..20] == self.nonce
    }
}

impl Binding {
    pub(crate) async fn stun(
        &self,
        server: SocketAddrV4,
        nonce: [u8; 12],
        metrics: &crate::net_report::Metrics,
    ) -> Option<Vec<u8>> {
        if server.port() != 3478 {
            return None;
        }
        let server = SocketAddr::V4(server);
        let mut query = [0; 20];
        query[..8].copy_from_slice(&[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
        query[8..].copy_from_slice(&nonce);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (socket, epoch) = {
            let mut s = self.state();
            s.stun.retain(|p| !p.tx.is_closed());
            if s.trial.is_some() || s.stun.len() >= 2 || s.stun.iter().any(|p| p.nonce == nonce) {
                return None;
            }
            s.stun.push(PendingStun { server, nonce, tx });
            (s.primary.clone(), s.epoch)
        };
        let result = tokio::time::timeout(std::time::Duration::from_millis(1500), async {
            let sent = socket.send_to(&query, server).await.ok()?;
            metrics.stun4_sent_bytes.inc_by(sent as u64);
            rx.await.ok()
        })
        .await
        .ok()
        .flatten();
        let mut s = self.state();
        s.stun.retain(|p| p.nonce != nonce);
        (s.epoch == epoch).then_some(result).flatten()
    }
}
