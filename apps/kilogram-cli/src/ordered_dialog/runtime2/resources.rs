//! Measurements follow actual permits. Limits are acquired before TLS/task/frame work.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
#[derive(Default)]
pub(super) struct Resources2 {
    active: AtomicUsize,
    peak: AtomicUsize,
    refused: AtomicU64,
    mailbox: Mutex<Option<[tokio::sync::mpsc::WeakSender<super::runtime::Job2>; 2]>>,
    max_queued: AtomicUsize,
    contacts: bool,
    handshakes: AtomicUsize,
    peak_handshakes: AtomicUsize,
    group_turns: AtomicUsize,
    peak_group_turns: AtomicUsize,
    group_failures: AtomicU64,
    #[cfg(test)]
    pub(super) room_timeouts: AtomicUsize,
    peers: Mutex<std::collections::BTreeMap<super::Id, usize>>,
}
pub(super) struct ConnectionCount2(Arc<Resources2>);
pub(super) struct HandshakeCount2(Arc<Resources2>);
pub(super) struct PeerCount2(Arc<Resources2>, super::Id);
pub(super) struct GroupCount2(Arc<Resources2>);
impl Resources2 {
    pub fn contacts() -> Self {
        Self {
            contacts: true,
            ..Self::default()
        }
    }
    pub fn connection_limit(&self) -> usize {
        if self.contacts { 8 } else { 2 }
    }
    pub fn handshake_started(self: &Arc<Self>) -> HandshakeCount2 {
        let n = self.handshakes.fetch_add(1, Ordering::AcqRel) + 1;
        debug_assert!(n <= 2);
        self.peak_handshakes.fetch_max(n, Ordering::Relaxed);
        HandshakeCount2(self.clone())
    }
    pub fn peer(self: &Arc<Self>, id: super::Id) -> super::Result<Option<PeerCount2>> {
        if !self.contacts {
            return Ok(None);
        }
        let mut peers = self
            .peers
            .lock()
            .map_err(|_| anyhow::anyhow!("connection budget unavailable"))?;
        let current = peers.get(&id).copied().unwrap_or(0);
        anyhow::ensure!(
            current < 2 && (peers.contains_key(&id) || peers.len() < 8),
            "PeerConnectionBudgetBusy"
        );
        peers.insert(id, current + 1);
        Ok(Some(PeerCount2(self.clone(), id)))
    }
    pub fn acquired(self: &Arc<Self>) -> ConnectionCount2 {
        let n = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        debug_assert!(n <= self.connection_limit());
        self.peak.fetch_max(n, Ordering::Relaxed);
        ConnectionCount2(self.clone())
    }
    pub fn refused(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }
    pub fn group_started(self: &Arc<Self>) -> GroupCount2 {
        let count = self.group_turns.fetch_add(1, Ordering::AcqRel) + 1;
        debug_assert!(count <= 1);
        self.peak_group_turns.fetch_max(count, Ordering::Relaxed);
        GroupCount2(self.clone())
    }
    pub fn group_failed(&self) {
        self.group_failures.fetch_add(1, Ordering::Relaxed);
    }
    pub fn bind_mailbox(&self, senders: [&tokio::sync::mpsc::Sender<super::runtime::Job2>; 2]) {
        *self
            .mailbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(senders.map(|sender| sender.downgrade()));
    }
    pub fn observed_mailbox(&self, count: usize) {
        self.max_queued.fetch_max(count, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> serde_json::Value {
        let queued: usize = self
            .mailbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .into_iter()
            .flatten()
            .filter_map(|sender| sender.upgrade())
            .map(|sender| sender.max_capacity() - sender.capacity())
            .sum();
        let mut value = serde_json::json!({"connections":self.active.load(Ordering::Acquire),"peak_connections":self.peak.load(Ordering::Acquire),"refused_before_spawn":self.refused.load(Ordering::Acquire),"mailbox":queued,"peak_mailbox":self.max_queued.load(Ordering::Acquire),"connection_limit":self.connection_limit(),"mailbox_limit":16,"frame_limit":1024*1024,"bidi_limit":4,"uni_limit":0});
        if self.contacts {
            value["handshakes"] = self.handshakes.load(Ordering::Acquire).into();
            value["peak_handshakes"] = self.peak_handshakes.load(Ordering::Acquire).into();
            value["handshake_limit"] = 2.into();
            value["per_peer_connection_limit"] = 2.into();
            value["group_turns"] = self.group_turns.load(Ordering::Acquire).into();
            value["peak_group_turns"] = self.peak_group_turns.load(Ordering::Acquire).into();
            value["group_turn_limit"] = 1.into();
            value["group_failed_frames"] = self.group_failures.load(Ordering::Acquire).into();
            value["peer_budget_available"] = self.peers.lock().is_ok().into();
            if let Ok(peers) = self.peers.lock() {
                value["peer_connections"] = peers.values().sum::<usize>().into();
            }
        }
        value
    }
}
impl Drop for GroupCount2 {
    fn drop(&mut self) {
        self.0.group_turns.fetch_sub(1, Ordering::AcqRel);
    }
}
impl Drop for HandshakeCount2 {
    fn drop(&mut self) {
        self.0.handshakes.fetch_sub(1, Ordering::AcqRel);
    }
}
impl Drop for PeerCount2 {
    fn drop(&mut self) {
        if let Ok(mut peers) = self.0.peers.lock() {
            if let Some(count) = peers.get_mut(&self.1) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    peers.remove(&self.1);
                }
            }
        }
    }
}
impl Drop for ConnectionCount2 {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}
