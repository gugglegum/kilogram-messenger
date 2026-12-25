use super::*;
use discovery::{AdmissionPermit2, Discovery2, DiscoveryQuota2, LocatorPair2, same_pair};
use iroh::{Endpoint, EndpointAddr, endpoint::Connection};
use kilogram_identity::{AccountId, DeviceEncryptionIdentity, DeviceIdentity};
use kilogram_transport_iroh::{RoutePolicy, ordered2::FreshRoute2};
use native::Native2;
use serde::Serialize;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Production uses the exact path verifier. A real loopback Endpoint in unit
/// fixtures adapts the synthetic LAN advertisement; this is not NIC coverage.
pub(super) fn checked_lan_path(
    route: &FreshRoute2,
    connection: &Connection,
    own: &wire::ParsedRuntimeLocator2,
    peer: &wire::ParsedRuntimeLocator2,
    endpoint: Option<&Endpoint>,
    manual: bool,
) -> Result<Option<SocketAddr>> {
    #[cfg(test)]
    if let (Some(lan), Some(endpoint)) = (route.lan(), endpoint)
        && endpoint.addr().ip_addrs().any(|a| a.ip().is_loopback())
    {
        ensure!(
            route.effective()? == RoutePolicy::DirectOnly,
            "loopback fixture direct policy"
        );
        own.direct_lan_socket(lan.local())?;
        let peer_socket = peer.direct_lan_socket(lan.peer())?;
        ensure!(
            endpoint.id().as_bytes() == &own.fields().endpoint
                && connection.remote_id().as_bytes() == &peer.fields().endpoint,
            "loopback fixture endpoint binding"
        );
        ensure!(
            connection.paths().iter().any(|p| p.is_selected()
                && matches!(p.remote_addr(), iroh::TransportAddr::Ip(a) if a.ip().is_loopback())),
            "loopback fixture selected path"
        );
        return Ok(Some(peer_socket));
    }
    // Manual LAN waits for OS notifications while idle. Confirm the
    // physical prefix at use as well, even if a callback is still in flight.
    // Automatic discovery holds its own short-lived network observation.
    if manual && let Some(lan) = route.lan() {
        lan::verify_interface(lan)?;
    }
    route.check_lan_path(connection, own, peer, endpoint)
}

#[derive(Clone)]
pub(super) struct Lease2 {
    pub connection: Connection,
    pub binding: Id,
    pub generation: u64,
    pub policy: u64,
    pub deadline: Instant,
    pub wall_deadline: u64,
    pub own_locator: Id,
    pub peer_locator: Id,
    pub valid: Arc<AtomicBool>,
    pub pair: Vec<u8>,
    pub discovery_pair: Option<Arc<LocatorPair2>>,
}
impl Lease2 {
    pub fn check(
        &self,
        s: &db::RuntimeSnapshot,
        wall: u64,
        route: &FreshRoute2,
        lan_endpoint: Option<&Endpoint>,
        discovery_pair: Option<&Arc<LocatorPair2>>,
    ) -> Result<Option<SocketAddr>> {
        let _timing = timing::span(timing::Metric::LeaseCheck);
        same_pair(self.discovery_pair.as_ref(), discovery_pair)?;
        ensure!(
            self.valid.load(Ordering::Acquire)
                && self.connection.close_reason().is_none()
                && Instant::now() < self.deadline
                && wall < self.wall_deadline
                && self.policy == s.profile.policy_generation,
            "LeaseExpired/Closed"
        );
        let own = wire::ParsedRuntimeLocator2::parse(
            s.spec.own_locator.as_deref().context("own locator")?,
        )?;
        let peer = wire::ParsedRuntimeLocator2::parse(
            s.spec.peer_locator.as_deref().context("peer locator")?,
        )?;
        ensure!(
            own.id() == self.own_locator
                && peer.id() == self.peer_locator
                && self.connection.remote_id().as_bytes() == &peer.fields().endpoint,
            "lease locator binding"
        );
        if route.lan().is_some() {
            return checked_lan_path(route, &self.connection, &own, &peer, lan_endpoint, self.discovery_pair.is_none());
        }
        let paths = self.connection.paths();
        let path = paths
            .iter()
            .find(|p| p.is_selected())
            .context("no selected path")?;
        match route.connection_policy(&peer)? {
            RoutePolicy::DirectOnly => ensure!(path.is_ip(), "route changed"),
            RoutePolicy::RelayOnly => ensure!(path.is_relay(), "route changed"),
            RoutePolicy::Auto => ensure!(path.is_ip() || path.is_relay(), "unsupported route"),
        }
        Ok(None)
    }
    pub fn invalidate(&self) {
        self.valid.store(false, Ordering::Release);
        self.connection
            .close(0u32.into(), b"policy/locator changed");
    }
}
#[derive(Serialize)]
pub struct Stats2 {
    pub packet_attempts: u64,
    pub committed_encrypt: u64,
    pub committed_decrypt: u64,
    pub aborted_packet_calls: u64,
    pub ambiguous_packet_calls: u64,
    pub recovered_commits: u64,
    pub materialized: u64,
    pub readable: u64,
    pub max_native_bytes: usize,
    pub max_commit_app_bytes: u64,
    pub max_ram_refs: Vec<usize>,
    pub ram_refs: Vec<usize>,
    pub admissions: u64,
    pub reopens: u64,
    pub prefix_pages: Vec<u64>,
    pub prefix_head_pages: Vec<u64>,
    pub max_pending: Vec<u64>,
    pub head_repairs: Vec<u64>,
}
impl Default for Stats2 {
    fn default() -> Self {
        Self::with_contexts(2)
    }
}
impl Stats2 {
    fn with_contexts(n: usize) -> Self {
        Self {
            packet_attempts: 0,
            committed_encrypt: 0,
            committed_decrypt: 0,
            aborted_packet_calls: 0,
            ambiguous_packet_calls: 0,
            recovered_commits: 0,
            materialized: 0,
            readable: 0,
            max_native_bytes: 0,
            max_commit_app_bytes: 0,
            max_ram_refs: vec![0; n],
            ram_refs: vec![0; n],
            admissions: 0,
            reopens: 0,
            prefix_pages: vec![0; n],
            prefix_head_pages: vec![0; n],
            max_pending: vec![0; n],
            head_repairs: vec![0; n],
        }
    }
}
pub(super) struct RepositorySlot {
    inner: Option<db::RuntimeRepository>,
    failed_lock: Option<kilogram_state::StateDirectoryLock>,
}
// Only reopen temporarily takes inner. Failure terminates the owner loop while
// failed_lock retains the same directory lease. No caller can resume that owner.
#[expect(
    clippy::expect_used,
    reason = "single owner terminates on failed recovery before any repository access"
)]
impl std::ops::Deref for RepositorySlot {
    type Target = db::RuntimeRepository;
    fn deref(&self) -> &Self::Target {
        self.inner
            .as_ref()
            .expect("owner repository is available outside recovery")
    }
}
#[expect(
    clippy::expect_used,
    reason = "single owner terminates on failed recovery before any repository access"
)]
impl std::ops::DerefMut for RepositorySlot {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner
            .as_mut()
            .expect("owner repository is available outside recovery")
    }
}
impl RepositorySlot {
    fn reopen(&mut self) -> Result<()> {
        let repository = self.inner.take().context("repository already recovering")?;
        match repository.reopen() {
            Ok(repository) => {
                self.inner = Some(repository);
                Ok(())
            }
            Err(failure) => {
                self.failed_lock = Some(failure.lease);
                Err(failure.error.into())
            }
        }
    }
}
pub(super) enum Purpose2 {
    Import,
    RemoteAuthority(Box<AdmissionPermit2>),
    Local,
    Peer,
    DiscoveryLocator { expires: u64 },
    AutoLanPeerHint { deadline: Instant },
    RecoveryLocator { turn: super::recovery_readout::StreamTurn, expires: u64 },
}

#[derive(Clone, Copy)]
pub(super) enum ScopedTextTurn {
    Send(u8),
    Receive(u8),
}
impl ScopedTextTurn {
    pub(super) fn context(self) -> u8 {
        match self {
            Self::Send(context) | Self::Receive(context) => context,
        }
    }
}

pub struct Owner2 {
    pub(super) diagnostics: Arc<super::diagnostics::Counters>,
    pub(super) repository: RepositorySlot,
    pub(super) device: DeviceIdentity,
    pub(super) encryption: DeviceEncryptionIdentity,
    scoped_devices: [Option<(DeviceIdentity, DeviceEncryptionIdentity)>; MAX_CONTEXTS],
    pub(super) local_scope_authorized: bool,
    pub(super) leases: [Option<Lease2>; MAX_CONTEXTS],
    pub(super) advertised: [Option<network::AckProgress2>; MAX_CONTEXTS],
    pub(super) group_file_claims: [Option<kilogram_protocol::attachments_v1::FeatureClaims>; MAX_CONTEXTS],
    pub(super) channel_claims: [Option<kilogram_protocol::attachments_v1::FeatureClaims>; MAX_CONTEXTS],
    pub(super) route: FreshRoute2,
    pub(super) lan_endpoint: Option<Endpoint>,
    #[cfg(test)]
    pub(super) test_lan_advertisement: Option<EndpointAddr>,
    #[cfg(test)]
    pub(super) test_revoke_lan_at_commit: bool,
    #[cfg(test)]
    pub(super) test_reaction_authority_read_failure: Option<(u8, &'static str)>,
    pub(super) discovery: Discovery2,
    pub(super) discovery_quota: DiscoveryQuota2,
    pub(super) publication_valid: Arc<AtomicBool>,
    pub(super) recovery_route_permits: std::collections::BTreeMap<
        super::account_rendezvous::RouteKey, kilogram_transport_iroh::recovery_discovery::RoutePermit,
    >,
    pub(super) recovery_network_unavailable: bool,
    #[cfg(test)]
    pub(super) recovery_hold_final_install: bool,
    #[cfg(test)]
    pub(super) recovery_hold_provisional_readout: bool,
    #[cfg(test)]
    pub(super) recovery_hold_ordinary_route_lookup: bool,
    #[cfg(test)]
    pub(super) recovery_drop_ordinary_route_reply: bool,
    pub(super) recovery_root_dir: Option<std::path::PathBuf>,
    pub(super) recovery_preparation_permits: [Option<(Id, Arc<AtomicBool>)>; db::contacts::MAX_RELATIONSHIPS],
    pub(super) recovery_preparation_until: u64,
    pub(super) room_preparation_permits: std::collections::BTreeMap<
        Id, super::groups::recovery_policy::RoomPreparationPermit,
    >,
    pub(super) legacy_conversion_receiving: Option<super::groups::legacy_conversion::seat_transfer::Receiving>,
    pub(super) legacy_prefix_receipts: std::collections::BTreeMap<Id, super::groups::legacy_conversion::PendingPrefixReceipt>,
    pub(super) lost_member_introductions: super::groups::lost_member_holder_pending::PendingLostMemberIntroductions,
    pub(super) recovery_proposal_permits: std::collections::BTreeMap<db::RecoveryScope, Arc<AtomicBool>>,
    pub(super) recovery_native_turns: std::collections::BTreeMap<db::RecoveryScope, super::recovery_readout::StreamTurn>,
    pub(super) enabled: Vec<u8>,
    pub(super) endpoint: Option<(Id, EndpointAddr)>,
    pub(super) stats: Stats2,
    pub(super) next_connection: u64,
    pub(super) admissions: Box<[Option<admission::Admission2>]>,
    pub(super) window: Arc<window::RefWindow2>,
    pub(super) resources: Arc<resources::Resources2>,
    pub(super) transport_changes: [tokio::sync::watch::Sender<()>; MAX_CONTEXTS],
    pub(super) direct_text_ready: [tokio::sync::watch::Sender<u64>; MAX_CONTEXTS],
    pub(super) catalogue_changes:tokio::sync::watch::Sender<()>,
    pub(super) account_network_requested:bool,
    pub(super) account_network_waiting:bool,
    pub(super) files: Option<attachments::Files>,
    pub(super) scoped_recovery: Option<scoped_recovery::Job>,
    pub(super) group_cursor: [usize; MAX_CONTEXTS],
    pub(super) scoped_room_cursor: [usize; MAX_CONTEXTS],
    pub(super) disclosure_cursor: [usize; MAX_CONTEXTS],
    pub(super) scoped_text_turn: Option<ScopedTextTurn>,
    // Set only by a commit with no possible file-pull or room work.
    pub(super) direct_only_change: Option<(u64, u64)>,
    standby_last_admitted: [Option<Instant>; MAX_CONTEXTS],
    standby_free_since: [Option<Instant>; db::contacts::MAX_RELATIONSHIPS],
    pub(super) group_chain_unavailable: std::collections::BTreeSet<(Id, Id)>,
    current_cache: Box<[Option<(Id, policy::Current2)>]>,
    selection_cache: Box<[Option<(Id, wire::StaticSelection2)>]>,
    native_cache: Box<[Option<(Id, Native2)>]>,
    pub(super) credential_cache: std::collections::VecDeque<(Id, wire::RootVerifiedCredential)>,
    pub(super) needs_reopen: bool,
    pub(super) search: super::search::SearchState,
    pub(super) notifications: super::notifications::Notifications,
    pub(super) conversation_files: super::conversation_files::FilesState,
    pub(super) reply_preview: Option<super::replies::Preview>,
    pub(super) reaction_captures: Vec<super::reactions::Capture>,
    pub(super) expired_reaction_retries: std::collections::VecDeque<([Id; 3], Id)>,
    pub(super) reaction_reclaim_cursor: Option<Id>,
    pub(super) reaction_reclaim_due: u64,
    pending_commit: Option<(Id, (u64, u64))>,
    pub(super) exported: [Option<Id>; MAX_CONTEXTS],
    used_faults: std::collections::BTreeSet<String>,
    pub(super) public_import: Option<public_import::PublicImport2>,
    pub(super) trial_view: Option<data::TrialView2>,
    pub(super) clock_high_water: Arc<AtomicU64>,
    pub(super) stop: Arc<AtomicBool>,
}
fn empty_context_slots<T>() -> Box<[Option<T>]> {
    (0..MAX_CONTEXTS).map(|_| None).collect()
}

impl Owner2 {
    // One turn can queue and materialize the same text. Only merge adjacent
    // known writes. Any gap forces the outer before/after comparison to fail.
    pub(super) fn extend_direct_change(
        previous: Option<(u64, u64)>, before: u64, after: u64,
    ) -> Option<(u64, u64)> {
        if before.checked_add(1) != Some(after) {
            return None;
        }
        let start = match previous {
            Some((start, end)) if end == before && start < end => start,
            _ => before,
        };
        Some((start, after))
    }

    pub fn new(
        mut repository: db::RuntimeRepository,
        route: FreshRoute2,
        enabled: Vec<u8>,
    ) -> Result<Self> {
        route.effective()?;
        let material = repository.device_material()?;
        let device = DeviceIdentity::from_secret_bytes(*material.signing);
        let encryption = DeviceEncryptionIdentity::from_secret_bytes(*material.encryption);
        ensure!(
            device.device_id().as_bytes() == &material.enrollment.device,
            "saved Device binding"
        );
        let cert = kilogram_identity::DeviceCertificate::decode_and_verify(
            &material.enrollment.certificate,
        )?;
        ensure!(
            cert.device_id() == device.device_id()
                && cert.encryption_public_key() == encryption.public_key()
                && cert.account_id().as_bytes() == &material.account,
            "saved certificate keys"
        );
        let authority = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(
            &material.enrollment.authority,
        )?;
        ensure!(
            authority.account_id() == cert.account_id()
                && authority.revision() == material.enrollment.authority_revision,
            "saved authority binding"
        );
        let local_scope_authorized = kilogram_identity::verify_device_authorization_with_snapshot(
            cert.account_id(), &cert, &authority, &kilogram_identity::DeviceCapability::MESSAGING,
        ).is_ok();
        if material.contacts {
            ensure!(
                enabled == repository.registered_context_slots()?,
                "account owner must retain all registered contexts"
            );
        }
        ensure!(
            (material.contacts || !enabled.is_empty())
                && enabled.len() <= if material.contacts { MAX_CONTEXTS } else { 2 }
                && enabled
                    .iter()
                    .all(|c| if material.contacts {
                        context_index(*c) < MAX_CONTEXTS
                    } else {
                        usize::from(*c) < material.contexts.len()
                    })
                && enabled
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == enabled.len(),
            "enabled set"
        );
        for c in &enabled {
            if !repository.installed(*c)? {
                continue;
            }
            let s = repository.snapshot(*c)?;
            ensure!(
                wire::ParsedConsent2::parse(&s.spec.consent)?.origin() == &wire::Origin::Fresh,
                "UnsupportedExistingRuntime"
            );
            if s.head.phase == 3 {
                policy::selected(&s)?;
                repository.frontiers(*c)?;
            }
        }
        let window = if material.contacts {
            window::RefWindow2::new_contacts()
        } else {
            window::RefWindow2::new(&enabled)
        };
        let clock_high_water = Arc::new(AtomicU64::new(material.wall_high_water));
        let mut scoped_devices = std::array::from_fn(|_| None);
        for &c in &enabled {
            if db::scoped_context_index(c).is_some() {
                let keys = repository.scoped_pair_keys(c)?;
                scoped_devices[context_index(c)] = Some((keys.signing(), keys.encryption()));
            }
        }
        let mut owner = Self {
            repository: RepositorySlot {
                inner: Some(repository),
                failed_lock: None,
            },
            device,
            encryption,
            scoped_devices,
            local_scope_authorized,
            leases: std::array::from_fn(|_| None),
            advertised: std::array::from_fn(|_| None),
            group_file_claims: [None; MAX_CONTEXTS],
            channel_claims: [None; MAX_CONTEXTS],
            route,
            lan_endpoint: None,
            enabled,
            endpoint: None,
            stats: Stats2::with_contexts(if material.contacts { MAX_CONTEXTS } else { 2 }),
            next_connection: 1,
            admissions: empty_context_slots(),
            group_cursor: [0; MAX_CONTEXTS],
            scoped_room_cursor: [0; MAX_CONTEXTS],
            disclosure_cursor: [0; MAX_CONTEXTS],
            scoped_text_turn: None,
            direct_only_change: None,
            standby_last_admitted: [None; MAX_CONTEXTS],
            standby_free_since: [None; db::contacts::MAX_RELATIONSHIPS],
            group_chain_unavailable: Default::default(),
            diagnostics: Arc::new(if material.contacts {
                super::diagnostics::Counters::contacts(false)
            } else {
                super::diagnostics::Counters::new(false)
            }),
            discovery: Discovery2::default(),
            discovery_quota: DiscoveryQuota2::default(),
            publication_valid: Arc::new(AtomicBool::new(true)),
            recovery_route_permits: Default::default(),
            recovery_network_unavailable: false,
            #[cfg(test)]
            recovery_hold_final_install: false,
            #[cfg(test)]
            recovery_hold_provisional_readout: false,
            #[cfg(test)]
            recovery_hold_ordinary_route_lookup: false,
            #[cfg(test)]
            recovery_drop_ordinary_route_reply: false,
            recovery_root_dir: None,
            recovery_preparation_permits: Default::default(),
            recovery_preparation_until: 0,
            room_preparation_permits: Default::default(),
            legacy_conversion_receiving: None,
            legacy_prefix_receipts: Default::default(),
            lost_member_introductions: Default::default(),
            recovery_proposal_permits: Default::default(),
            recovery_native_turns: Default::default(),
            #[cfg(test)]
            test_lan_advertisement: None,
            #[cfg(test)]
            test_revoke_lan_at_commit: false,
            #[cfg(test)]
            test_reaction_authority_read_failure: None,
            window,
            resources: Arc::new(if material.contacts {
                resources::Resources2::contacts()
            } else {
                resources::Resources2::default()
            }),
            transport_changes: std::array::from_fn(|_| tokio::sync::watch::channel(()).0),
            direct_text_ready: std::array::from_fn(|_| tokio::sync::watch::channel(0).0),
            catalogue_changes:tokio::sync::watch::channel(()).0,
            account_network_requested:false,
            files: None,
            scoped_recovery: None,
            account_network_waiting:false,
            current_cache: empty_context_slots(),
            selection_cache: empty_context_slots(),
            native_cache: empty_context_slots(),
            credential_cache: std::collections::VecDeque::new(),
            needs_reopen: false,
            search: Default::default(),
            notifications: Default::default(),
            conversation_files: Default::default(),
            reply_preview: None,
            reaction_captures: Vec::new(),
            expired_reaction_retries: Default::default(),
            reaction_reclaim_cursor: None,
            reaction_reclaim_due: 0,
            pending_commit: None,
            exported: std::array::from_fn(|_| None),
            used_faults: std::collections::BTreeSet::new(),
            public_import: None,
            trial_view: None,
            clock_high_water,
            stop: Arc::new(AtomicBool::new(false)),
        };
        for c in owner.enabled.clone() {
            if !owner.repository.installed(c)? {
                continue;
            }
            let s = owner.snapshot(c)?;
            owner.restore_controls(c, &s)?;
            owner.repository.native(c)?;
            if s.head.phase != 0 {
                owner.native(c, &s)?;
            }
        }
        owner.refresh_recovery_preparation_window()?;
        Ok(owner)
    }
    pub fn account(&mut self) -> Result<AccountId> {
        Ok(AccountId::from_bytes(self.repository.account_id()?))
    }
    pub fn device(&self) -> &DeviceIdentity {
        &self.device
    }
    pub(super) fn snapshot(&mut self, c: u8) -> Result<db::RuntimeSnapshot> {
        let _timing = timing::span(timing::Metric::Snapshot);
        ensure!(self.enabled.contains(&c), "context is paused");
        Ok(self.repository.snapshot(c)?)
    }

    pub(super) fn context_device(&self, c: u8) -> Result<&DeviceIdentity> {
        if db::scoped_context_index(c).is_none() {
            return Ok(&self.device);
        }
        self.scoped_devices.get(context_index(c)).and_then(Option::as_ref)
            .map(|pair| &pair.0).context("Scoped signing device not ready")
    }

    pub(super) fn context_encryption(&self, c: u8) -> Result<&DeviceEncryptionIdentity> {
        if db::scoped_context_index(c).is_none() {
            return Ok(&self.encryption);
        }
        self.scoped_devices.get(context_index(c)).and_then(Option::as_ref)
            .map(|pair| &pair.1).context("Scoped encryption device not ready")
    }

    pub(super) fn refresh_registered_contexts(&mut self) -> Result<()> {
        let next = self.repository.registered_context_slots()?;
        for &c in &next {
            if db::scoped_context_index(c).is_some() && self.scoped_devices[context_index(c)].is_none() {
                let keys = self.repository.scoped_pair_keys(c)?;
                self.scoped_devices[context_index(c)] = Some((keys.signing(), keys.encryption()));
            }
        }
        for c in self.enabled.clone() {
            if !next.contains(&c) {
                self.invalidate_context(c);
                self.scoped_devices[context_index(c)] = None;
            }
        }
        // A newly activated scoped generation must be able to acquire the
        // same two connection permits the old generation was using.
        for &c in &next {
            if let Some(old) = db::scoped_context_index(c).and_then(|index| u8::try_from(index).ok())
                && !self.enabled.contains(&c) && self.enabled.contains(&old) {
                self.invalidate_context(old);
            }
        }
        self.enabled = next;
        Ok(())
    }

    pub(super) fn reload_scoped_device(&mut self, context: u8) -> Result<()> {
        let keys = self.repository.scoped_pair_keys(context)?;
        let index = context_index(context);
        self.invalidate_context(context);
        self.scoped_devices[index] = Some((keys.signing(), keys.encryption()));
        self.current_cache[index] = None;
        self.selection_cache[index] = None;
        self.native_cache[index] = None;
        self.group_file_claims[index] = None;
        self.channel_claims[index] = None;
        self.exported[index] = None;
        Ok(())
    }

    fn mixed_primary(&self, c: u8) -> Option<u8> {
        let legacy = u8::try_from(logical_context_index(c) / 2 * 2).ok()?;
        let scoped = db::scoped_context_at(legacy)?;
        (self.enabled.contains(&legacy) && self.enabled.contains(&scoped)).then_some(scoped)
    }

    pub(super) fn mixed_standby(&self, c: u8) -> bool {
        self.mixed_primary(c).is_some_and(|primary| primary != c)
    }

    pub(super) fn require_mixed_turn(&mut self, c: u8) -> Result<()> {
        const FIRST_CHOICE_WINDOW: Duration = Duration::from_secs(2);
        let Some(primary) = self.mixed_primary(c).filter(|primary| *primary != c) else { return Ok(()); };
        let card = logical_context_index(c) / 2;
        let now = Instant::now();
        let standbys = self.enabled.iter().copied().filter(|&other| {
            other != primary && logical_context_index(other) / 2 == card
        });
        for standby in standbys.clone() {
            let index = context_index(standby);
            let admitting = self.admissions[index].as_ref().is_some_and(|candidate| {
                now < candidate.deadline && candidate.connection.close_reason().is_none()
            });
            let leased = self.leases[index].as_ref().is_some_and(|lease| {
                now < lease.deadline && lease.valid.load(Ordering::Acquire) && lease.connection.close_reason().is_none()
            });
            ensure!(!admitting && !leased, "MixedCardStandbyTurnBusy");
        }
        // Give the least recently admitted context the first chance. Open
        // the slot to one more context every two seconds of this free window.
        let current_order = (self.standby_last_admitted[context_index(c)], c);
        let rank = standbys
            .filter(|&other| (self.standby_last_admitted[context_index(other)], other) < current_order)
            .count();
        let free_since = self.standby_free_since[card].get_or_insert(now);
        ensure!(
            now.saturating_duration_since(*free_since) >= FIRST_CHOICE_WINDOW * rank as u32,
            "MixedCardStandbyFirstChoice"
        );
        Ok(())
    }

    pub(super) fn note_mixed_lease(&mut self, c: u8) {
        if self.mixed_standby(c) {
            self.standby_last_admitted[context_index(c)] = Some(Instant::now());
            self.standby_free_since[logical_context_index(c) / 2] = None;
        }
    }
    pub(super) fn invalidate(&mut self) {
        self.legacy_conversion_receiving = None;
        self.legacy_prefix_receipts.clear();
        self.clear_room_preparation();
        self.revoke_recovery_dispatches();
        let mask = self
            .leases
            .iter()
            .enumerate()
            .filter(|(_, lease)| lease.is_some())
            .fold(0, |mask, (c, _)| mask | (1 << c));
        timing::event(timing::Event::InvalidateAll, 255, mask);
        for c in self.enabled.clone() {
            self.invalidate_context(c);
        }
    }
    pub(super) fn invalidate_context(&mut self, c: u8) {
        // A superseded Hello must release its socket/slot immediately. Its
        // transcript is already invalid; retaining it blocks a fresh attempt
        // until the obsolete admission's original network deadline.
        if let Some(old) = self.admissions[context_index(c)].take() {
            timing::event(timing::Event::AdmissionCancelled, c, old.generation);
            old.connection.close(0u32.into(), b"policy/locator changed");
        }
        if let Some(old) = self.leases[context_index(c)].take() {
            timing::event(timing::Event::InvalidateContext, c, old.generation);
            old.invalidate();
        }
        // A wake hint, never permission: the next attempt re-reads all current
        // signed bindings. Also cancels TLS that has not reached begin_admission.
        self.transport_changes[context_index(c)].send_replace(());
    }
    pub(super) fn current(
        &mut self,
        s: &db::RuntimeSnapshot,
        wall: u64,
    ) -> Result<policy::Current2> {
        let _timing = timing::span(timing::Metric::Current);
        ensure!(
            !hooks::load()?.authority_read_failure,
            "AuthorityReadFailure: verification provider unavailable"
        );
        if db::scoped_context_index(s.context_ordinal).is_some() {
            ensure!(self.local_scope_authorized, "LocalAccountDeviceNotAuthorized");
            ensure!(!s.scoped_authority_changed, "ScopedAuthorityChanged");
            ensure!(wall >= self.clock_high_water.load(Ordering::Acquire), "ClockBlocked");
        }
        let c = context_index(s.context_ordinal);
        let raw = postcard::to_allocvec(&(
            s.context_ordinal,
            s.context_ref,
            s.head.context,
            s.head.role,
            s.profile.policy_generation,
            &s.profile.enrollment,
            &s.profile.peer,
            &s.directory_peer,
            &s.spec,
        ))?;
        let key = wire::hash(b"kg:od2:current-crypto-cache\0", &raw);
        if self.current_cache[c]
            .as_ref()
            .is_none_or(|(old, _)| *old != key)
        {
            self.current_cache[c] = Some((key, policy::current(s, wall)?));
        }
        let current = self.current_cache[c]
            .as_ref()
            .context("current cache")?
            .1
            .clone();
        current.check_time(s, wall)?;
        Ok(current)
    }
    pub(super) fn selected(&mut self, s: &db::RuntimeSnapshot) -> Result<wire::StaticSelection2> {
        let _timing = timing::span(timing::Metric::Selected);
        let c = context_index(s.context_ordinal);
        let key = Self::selection_key(s)?;
        if self.selection_cache[c].as_ref().is_none_or(|(old, _)| *old != key) {
            self.selection_cache[c] = Some((key, policy::selected(s)?));
        }
        Ok(self.selection_cache[c].as_ref().context("selected cache")?.1.clone())
    }

    // Restoration can reuse a previously checked static proof. On a miss
    // it must still be possible to validate a historical (offline) pair.
    pub(super) fn known_selection(&self, s: &db::RuntimeSnapshot) -> Result<Option<wire::StaticSelection2>> {
        let key = Self::selection_key(s)?;
        Ok(self.selection_cache[context_index(s.context_ordinal)]
            .as_ref()
            .filter(|(old, _)| *old == key)
            .map(|(_, selection)| selection.clone()))
    }

    fn selection_key(s: &db::RuntimeSnapshot) -> Result<Id> {
        let raw = postcard::to_allocvec(&(
            s.context_ordinal,
            s.context_ref,
            s.head.role,
            &s.directory_peer,
            &s.selection,
            &s.spec.certs,
            &s.spec.credentials,
            &s.spec.membership,
            s.head.context,
            s.head.dialog,
            s.head.epoch,
            &s.head.sid,
            s.head.mode_ref,
        ))?;
        Ok(wire::hash(b"kg:od2:selected-crypto-cache\0", &raw))
    }
    pub(super) fn commit(
        &mut self,
        s: &db::RuntimeSnapshot,
        op: db::RuntimeOperation,
        purpose: Purpose2,
        calls: (u64, u64),
    ) -> Result<db::CommitReport> {
        self.commit_local_or_runtime(s, op, purpose, calls, None)
    }

    pub(super) fn commit_forward_direct(
        &mut self,
        s: &db::RuntimeSnapshot,
        op: db::RuntimeOperation,
        revision: u64,
        expires: u64,
    ) -> Result<db::CommitReport> {
        self.commit_local_or_runtime(s, op, Purpose2::Local, (0, 0), Some((revision, expires)))
    }

    fn commit_local_or_runtime(
        &mut self,
        s: &db::RuntimeSnapshot,
        op: db::RuntimeOperation,
        purpose: Purpose2,
        calls: (u64, u64),
        forward: Option<(u64, u64)>,
    ) -> Result<db::CommitReport> {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("dispatch");
        let _timing = timing::span(timing::Metric::ClosedCommit);
        ensure!(
            matches!(&op, db::RuntimeOperation::AutoLanPeerHint { .. })
                == matches!(&purpose, Purpose2::AutoLanPeerHint { .. }),
            "Auto LAN peer hint requires its closed source purpose"
        );
        if matches!(&purpose, Purpose2::AutoLanPeerHint { .. }) {
            ensure!(
                self.auto_discovery(),
                "Auto LAN peer hint requires Auto mode"
            );
        }
        // Leases are indexed by immutable context slots, never by elected role.
        let c = context_index(s.context_ordinal);
        let discovery_pair = if matches!(purpose, Purpose2::Peer) && self.auto_discovery() {
            self.pair_for(s, now()?)?.cloned()
        } else {
            None
        };
        let remote = match &purpose {
            Purpose2::RemoteAuthority(permit) => Some(permit.as_ref()),
            _ => None,
        };
        let freshness = if let Some(permit) = remote {
            permit.check()?;
            Some(permit.network.clone())
        } else if self.auto_discovery()
            && matches!(
                purpose,
                Purpose2::Peer
                    | Purpose2::DiscoveryLocator { .. }
                    | Purpose2::AutoLanPeerHint { .. }
            )
        {
            let token = self
                .network_freshness()
                .context("LAN network unavailable")?;
            ensure!(token.is_current(), "LAN network observation expired");
            Some(token.clone())
        } else {
            None
        };
        let lease = if matches!(purpose, Purpose2::Peer) {
            Some(self.leases[c].clone().context("NeedAdmission")?)
        } else {
            None
        };
        let route = self.route.clone();
        let lan_endpoint = self.lan_endpoint.clone();
        let is_import = matches!(purpose, Purpose2::Import | Purpose2::RemoteAuthority(_));
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("prepare");
        let verified = if is_import {
            None
        } else {
            Some(self.current(s, now()?)?)
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("current");
        let reply_operation = match &op {
            db::RuntimeOperation::QueueReply { .. } | db::RuntimeOperation::QueueReplyRevision { .. } => true,
            db::RuntimeOperation::Materialize { rows, .. } | db::RuntimeOperation::Drain { rows, .. } => {
                let mut uses_reply = false;
                for row in rows {
                    if row.reply.is_some() || (row.revision.is_some() && wire::ParsedEvent2::parse(&row.source)?.core().kind
                        == kilogram_protocol::replies_v1::DIRECT_REVISION_KIND)
                    {
                        uses_reply = true;
                        break;
                    }
                }
                uses_reply
            }
            _ => false,
        };
        let reply_deadline = if reply_operation {
            Some(self.current_reply_support(s, verified.as_ref().context("Current reply policy")?)?)
        } else {
            None
        };
        let reaction_operation = match &op {
            db::RuntimeOperation::QueueReaction { .. } => true,
            db::RuntimeOperation::Materialize { rows, .. } | db::RuntimeOperation::Drain { rows, .. } => {
                rows.iter().any(|row| row.reaction.is_some())
            }
            _ => false,
        };
        let reaction_deadline = if reaction_operation {
            Some(self.current_reaction_support(s, verified.as_ref().context("Current reaction policy")?)?)
        } else {
            None
        };
        let direct_only = forward.is_none() && matches!(&op,
            db::RuntimeOperation::Queue { .. } | db::RuntimeOperation::AcceptPending { .. }
            | db::RuntimeOperation::PeerHead { .. } | db::RuntimeOperation::AckProgress { .. }
            | db::RuntimeOperation::Acknowledge { .. } | db::RuntimeOperation::Repair { .. }
            | db::RuntimeOperation::Materialize { .. } | db::RuntimeOperation::Drain { .. }
            | db::RuntimeOperation::ReceiveText { .. } | db::RuntimeOperation::SendText { .. });
        let name = match &op {
            db::RuntimeOperation::InstallContext { .. } => "InstallContext",
            db::RuntimeOperation::PinAuthority { .. } => "PinAuthority",
            db::RuntimeOperation::RenewConsent { .. } => "RenewConsent",
            db::RuntimeOperation::Locator { .. } => "Locator",
            db::RuntimeOperation::AutoLanPeerHint { .. } => "AutoLanPeerHint",
            db::RuntimeOperation::PrepareOffer { .. } => "PrepareOffer",
            db::RuntimeOperation::ReserveGrant { .. } => "ReserveGrant",
            db::RuntimeOperation::HistoricalConsent { .. } => "HistoricalConsent",
            db::RuntimeOperation::Genesis { .. } => "Genesis",
            db::RuntimeOperation::Ready { .. } => "Ready",
            db::RuntimeOperation::Queue { .. } => "Queue",
            db::RuntimeOperation::QueueFile { .. } => "QueueFile",
            db::RuntimeOperation::QueueRevision { .. } => "QueueRevision",
            db::RuntimeOperation::RetireRevision { .. } => "RetireRevision",
            db::RuntimeOperation::QueueReply { .. } => "QueueReply",
            db::RuntimeOperation::QueueReplyRevision { .. } => "QueueReplyRevision",
            db::RuntimeOperation::RetireReply { .. } => "RetireReply",
            db::RuntimeOperation::QueueReaction { .. } => "QueueReaction",
            db::RuntimeOperation::RetireReaction { .. } => "RetireReaction",
            db::RuntimeOperation::Materialize { .. } => "Materialize",
            db::RuntimeOperation::AcceptPending { .. } => "AcceptPending",
            db::RuntimeOperation::Drain { .. } => "Drain",
            db::RuntimeOperation::ReceiveText { .. } => "ReceiveText",
            db::RuntimeOperation::SendText { .. } => "SendText",
            db::RuntimeOperation::Acknowledge { .. } => "Acknowledge",
            db::RuntimeOperation::Repair { .. } => "Repair",
            db::RuntimeOperation::AckProgress { .. } => "AckProgress",
            db::RuntimeOperation::PeerHead { .. } => "PeerHead",
            db::RuntimeOperation::Block { .. } => "Block",
        };
        let invalidates_publication = matches!(
            &op,
            db::RuntimeOperation::PinAuthority { .. }
                | db::RuntimeOperation::RenewConsent { .. }
                | db::RuntimeOperation::Locator { own: true, .. }
        );
        let publication = self.publication_valid.clone();
        let target = invalidates_publication
            .then(|| self.discovery_target())
            .flatten();
        let mut closed_pair = false;
        let committed_wall = op.captured_wall().unwrap_or(s.profile.wall_high_water);
        let local_currentness_gate = forward.is_some() || reaction_operation || (db::scoped_context_index(s.context_ordinal).is_some()
            && !is_import) || match &op {
            db::RuntimeOperation::QueueRevision { .. } | db::RuntimeOperation::RetireRevision { .. }
                | db::RuntimeOperation::QueueReply { .. } | db::RuntimeOperation::QueueReplyRevision { .. }
                | db::RuntimeOperation::RetireReply { .. } | db::RuntimeOperation::QueueReaction { .. } | db::RuntimeOperation::RetireReaction { .. } => true,
            db::RuntimeOperation::Materialize { rows, .. } | db::RuntimeOperation::Drain { rows, .. } => {
                rows.iter().any(|row| row.revision.is_some() || row.reply.is_some())
            }
            _ => false,
        };
        #[cfg(test)]
        let revoke_at_gate = std::mem::take(&mut self.test_revoke_lan_at_commit);
        let mut gate = || -> db::Result<()> {
            hooks::checkpoint(&format!("{name}.staged"),Some(c as u8),serde_json::json!({"root_generation":s.root_generation,"native_hash":s.head.native_hash.map(|id|hex(&id)),"native_generation":s.head.native_generation,"active":s.head.active}))
                .map_err(|_|db::Error::PolicyRejected("verification gate controller"))?;
            if local_currentness_gate {
                if self.stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                #[cfg(test)]
                if self.test_reaction_authority_read_failure == Some((s.context_ordinal, name)) {
                    return Err(db::Error::PolicyRejected("AuthorityReadFailure"));
                }
                if hooks::load().map_or(true, |schedule| schedule.authority_read_failure) {
                    return Err(db::Error::PolicyRejected("AuthorityReadFailure"));
                }
                let wall = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                if wall < self.clock_high_water.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("ClockBlocked"));
                }
                if forward.is_some_and(|(_, expires)| wall >= expires) {
                    return Err(db::Error::PolicyRejected("Forward preview expired"));
                }
            }
            #[cfg(test)]
            if revoke_at_gate && let Some(token) = &freshness {
                token.revoke();
            }
            if freshness
                .as_ref()
                .is_some_and(|network| !network.is_current())
            {
                return Err(db::Error::PolicyRejected("LAN network observation expired"));
            }
            if let Some(permit) = remote {
                permit.check().map_err(|_| {
                    db::Error::PolicyRejected("LAN remote authority permission expired")
                })?;
            }
            if !is_import {
                let wall = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                verified
                    .as_ref()
                    .ok_or(db::Error::PolicyRejected("current verification"))?
                    .check_time(s, wall)
                    .map_err(|_| db::Error::PolicyRejected("current policy/time"))?;
                if reply_deadline.is_some_and(|expires| wall >= expires) {
                    return Err(db::Error::PolicyRejected("Reply permission expired"));
                }
                if reaction_deadline.is_some_and(|expires| wall >= expires) {
                    return Err(db::Error::PolicyRejected("Reaction permission expired"));
                }
                if let Purpose2::DiscoveryLocator { expires } = purpose
                    && wall >= expires
                {
                    return Err(db::Error::PolicyRejected("LAN discovery import expired"));
                }
                if let Purpose2::RecoveryLocator { turn, expires } = &purpose
                    && (wall >= *expires || turn.check().is_err()) {
                    return Err(db::Error::PolicyRejected("Recovery locator receipt expired"));
                }
                if let Purpose2::AutoLanPeerHint { deadline } = purpose
                    && Instant::now() >= deadline
                {
                    return Err(db::Error::PolicyRejected(
                        "Auto LAN hint receipt budget expired",
                    ));
                }
                if let Some(lease) = &lease {
                    if discovery_pair
                        .as_ref()
                        .is_some_and(|pair| !pair.valid_at(wall))
                    {
                        return Err(db::Error::PolicyRejected("LAN discovery pair expired"));
                    }
                    lease
                        .check(
                            s,
                            wall,
                            &route,
                            lan_endpoint.as_ref(),
                            discovery_pair.as_ref(),
                        )
                        .map_err(|_| db::Error::PolicyRejected("actual lease"))?;
                }
            }
            if invalidates_publication {
                publication.store(false, Ordering::Release);
                if let Some(targets) = &target {
                    for target in targets {
                        closed_pair |= target.send_replace(None).is_some();
                    }
                }
            }
            Ok(())
        };
        let started = Instant::now();
        #[cfg(debug_assertions)]
        {
            let schedule = hooks::load()?;
            if schedule.applies(c as u8)
                && schedule.io_operation.as_deref() == Some(name)
                && let (Some(point), Some(token)) = (schedule.io_fault, schedule.io_token)
                && !self.used_faults.contains(&token)
            {
                ensure!(
                    self.used_faults.len() < 16,
                    "verification fault token bound"
                );
                self.repository
                    .verification_io_fault(&point, schedule.io_after)?;
                self.used_faults.insert(token);
            }
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("purpose");
        let line = format!(
            "od2_commit_begin operation={name} context={c} generation={} native_calls={}\n",
            s.root_generation,
            calls.0 + calls.1
        );
        eprint!("{line}");
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("log");
        let commit_id = shared_admin::random()?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("random");
        let result = if let Some((revision, _)) = forward {
            self.repository.commit_forward(s.root_generation, commit_id,
                db::forwarding::Commit::Direct { revision, operation: Box::new(op) }, &mut gate)
        } else {
            self.repository.commit(s.root_generation, commit_id, op, &mut gate)
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("result");
        let line = format!(
            "od2_commit_end operation={name} context={c} generation={} ok={} micros={}\n",
            self.repository.generation(),
            result.is_ok(),
            started.elapsed().as_micros()
        );
        eprint!("{line}");
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("log_end");
        match &result {
            Ok(report) => {
                self.stats.max_commit_app_bytes = self
                    .stats
                    .max_commit_app_bytes
                    .max(report.app_buffer_bound_bytes);
                self.stats.committed_encrypt += calls.0;
                self.stats.committed_decrypt += calls.1;
                if calls.0 + calls.1 > 0 {
                    let line = format!(
                        "od2_native_commit pid={} context={c} last_attempt={} calls={} encrypt={} decrypt={}\n",
                        std::process::id(),
                        self.stats.packet_attempts,
                        calls.0 + calls.1,
                        calls.0,
                        calls.1
                    );
                    eprint!("{line}");
                }
            }
            Err(_) => {
                if self.repository.requires_reopen() {
                    self.pending_commit = Some((commit_id, calls));
                    self.stats.ambiguous_packet_calls += calls.0 + calls.1;
                } else {
                    self.stats.aborted_packet_calls += calls.0 + calls.1;
                }
            }
        }
        if closed_pair {
            self.close_discovery_pair();
        }
        if self.repository.requires_reopen() {
            self.publication_valid.store(false, Ordering::Release);
            self.invalidate();
            self.close_discovery_pair();
            self.needs_reopen = true;
        }
        if result.as_ref().is_ok_and(|report| !report.duplicate) {
            self.clock_high_water
                .fetch_max(committed_wall, Ordering::AcqRel);
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("before_hooks");
        if result.is_ok() {
            hooks::checkpoint(
                &format!("{name}.committed"),
                Some(c as u8),
                serde_json::json!({"generation":self.repository.generation()}),
            )?;
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::mark("after_hooks");
        if let Ok(report) = &result {
            if direct_only && !report.duplicate {
                self.direct_only_change = Self::extend_direct_change(
                    self.direct_only_change, s.root_generation, self.repository.generation(),
                );
            }
            self.notification_effects(report.incoming, Some(s));
        }
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        db::direct_probe::phase("post");
        Ok(result?)
    }
    pub(super) fn recover(&mut self) -> Result<()> {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        timing::phase("recover", 255);
        self.notifications = Default::default();
        self.advertised.fill_with(|| None);
        self.search.invalidate();
        self.reply_preview = None;
        self.reaction_captures.clear();
        self.expired_reaction_retries.clear();
        self.reaction_reclaim_cursor = None;
        self.reaction_reclaim_due = 0;
        self.publication_valid.store(false, Ordering::Release);
        self.invalidate();
        self.close_discovery_pair();
        for pending in &mut self.admissions {
            if let Some(p) = pending.take() {
                p.connection.close(0u32.into(), b"repository recovery");
            }
        }
        self.native_cache.iter_mut().for_each(|slot| *slot = None);
        // Only public verification results can survive a repository reopen.
        // current() always checks the live authority, clock and consent interval.
        // Both keys bind the newly read directory, credentials and lane.
        self.credential_cache.clear();
        self.repository.reopen()?;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        timing::phase("reopened", 255);
        if self.repository.is_contacts(){
            let material = self.repository.device_material()?;
            let certificate = kilogram_identity::DeviceCertificate::decode_and_verify(
                &material.enrollment.certificate,
            )?;
            let authority = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(
                &material.enrollment.authority,
            )?;
            self.local_scope_authorized =
                kilogram_identity::verify_device_authorization_with_snapshot(
                    certificate.account_id(), &certificate, &authority,
                    &kilogram_identity::DeviceCapability::MESSAGING,
                ).is_ok();
            self.scoped_devices.iter_mut().for_each(|slot| *slot = None);
            self.refresh_registered_contexts()?;
            self.refresh_recovery_preparation_window()?;
            self.catalogue_changes.send_replace(());
        }
        self.clock_high_water
            .fetch_max(self.repository.clock_high_water()?, Ordering::AcqRel);
        for c in self.enabled.clone() {
            if !self.repository.installed(c)? {
                continue;
            }
            let s = self.snapshot(c)?;
            self.restore_controls(c, &s)?;
            if s.head.phase != 0 {
                self.native(c, &s)?;
            }
        }
        if let Some((id, calls)) = self.pending_commit.take() {
            let committed = self.repository.last_commit()? == id;
            self.stats.ambiguous_packet_calls = self
                .stats
                .ambiguous_packet_calls
                .saturating_sub(calls.0 + calls.1);
            if committed {
                self.stats.recovered_commits += 1;
                self.stats.committed_encrypt += calls.0;
                self.stats.committed_decrypt += calls.1;
                if calls.0 + calls.1 > 0 {
                    eprintln!(
                        "od2_native_commit pid={} calls={} encrypt={} decrypt={} recovered=true",
                        std::process::id(),
                        calls.0 + calls.1,
                        calls.0,
                        calls.1
                    );
                }
            }
            eprintln!(
                "od2_recovered_outcome committed={committed} packet_calls={}",
                calls.0 + calls.1
            );
        }
        self.needs_reopen = false;
        self.stats.reopens += 1;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        timing::phase("recovered", 255);
        eprintln!(
            "od2_recovered generation={} same_directory_lock=true",
            self.repository.generation()
        );
        Ok(())
    }
    pub(super) fn native(&mut self, c: u8, s: &db::RuntimeSnapshot) -> Result<Native2> {
        let _timing = timing::span(timing::Metric::NativeOpen);
        let cache_key = Self::native_cache_key(s)?;
        if let Some((key, native)) = &self.native_cache[context_index(c)]
            && *key == cache_key
        {
            return Ok(native.fork());
        }
        let persisted_native = self.repository.native(c)?.context("native missing")?;
        let native = Native2::open(
            &s.profile,
            &s.head,
            self.context_encryption(c)?,
            &persisted_native,
        )?;
        let offer = wire::ParsedControl2::parse(&s.selection.offer)?;
        let curve = if s.head.role == 0 {
            offer.body().fields(8)?[5].fixed::<32>()?
        } else {
            wire::ParsedControl2::parse(&s.selection.grant)?
                .body()
                .fields(8)?[4]
                .fixed::<32>()?
        };
        ensure!(
            native.account.curve_key() == curve,
            "native Account selected curve"
        );
        if s.head.phase == 3 {
            let genesis = self
                .repository
                .source(c, 0, 0)?
                .context("Native missing A0")?;
            let event = wire::ParsedEvent2::parse(&genesis.raw)?;
            ensure!(
                native.session.as_ref().context("Native session")?.keys()
                    == event.packet().header()?.prekey_keys.context("A0 keys")?,
                "Native session selected keys"
            );
            let frontiers = self.repository.frontiers(c)?;
            let guard = native.guard()?;
            for (role, lane) in [(s.head.role, guard.own()), (1 - s.head.role, guard.peer())] {
                let index = usize::from(role);
                let expected = if frontiers.tails[index].is_some() {
                    frontiers.next[index]
                } else {
                    0
                };
                ensure!(
                    lane.next == expected && lane.last == frontiers.tails[index],
                    "Native/history lane frontier"
                );
                if expected > 0 {
                    let source = self
                        .repository
                        .source(c, role, expected - 1)?
                        .context("Native lane source")?;
                    let meta = wire::ParsedEvent2::parse(&source.raw)?.meta();
                    ensure!(
                        lane.g == meta.expected.g
                            && lane.key == Some(meta.key)
                            && lane.index == meta.index
                            && lane.sequence == Some(meta.sequence)
                            && lane.parent == meta.expected.parent,
                        "Native lane source binding"
                    );
                    let first = self
                        .repository
                        .seen(c, role, meta.key)?
                        .context("Native lane Seen")?;
                    ensure!(
                        first.generation == lane.g && Some(first.first_event) == lane.first,
                        "Native lane first cause"
                    );
                }
            }
        }
        let trial = native.fork();
        self.native_cache[context_index(c)] = Some((cache_key, native));
        Ok(trial)
    }
    fn native_cache_key(s: &db::RuntimeSnapshot) -> Result<Id> {
        let h = &s.head;
        Ok(wire::hash(
            b"kg:od2:accepted-native-cache\0",
            &postcard::to_allocvec(&(
                s.profile.incarnation,
                s.profile.claim,
                &s.profile.enrollment.certificate,
                h.context,
                h.role,
                h.phase,
                h.native_generation,
                h.offer,
                h.grant,
                h.dialog,
                h.epoch,
                &h.sid,
                h.mode_ref,
                h.native_hash,
            ))?,
        ))
    }
    pub(super) fn cache_native(&mut self, c: u8, hash: Id, native: Native2) -> Result<()> {
        let s = self.snapshot(c)?;
        ensure!(
            s.head.native_hash == Some(hash),
            "accepted Native cache hash"
        );
        self.native_cache[context_index(c)] = Some((Self::native_cache_key(&s)?, native));
        Ok(())
    }
    pub(super) fn seen(
        &mut self,
        c: u8,
        snapshot: &db::RuntimeSnapshot,
        event: &kilogram_ratchet::ordered_v2::EventMeta,
    ) -> Result<kilogram_ratchet::ordered_v2::SeenObservation> {
        let _timing = timing::span(timing::Metric::Seen);
        use kilogram_ratchet::ordered_v2::{Seen, SeenObservation};
        if let Some(view) = &self.trial_view {
            ensure!(view.context == c, "trial context scope");
            if let Some(seen) = view.seen.get(&(event.role, event.key)) {
                return Ok(SeenObservation::Present(*seen));
            }
        }
        ensure!(
            snapshot.context_ordinal == c && snapshot.root_generation == self.repository.generation(),
            "stale trial snapshot"
        );
        if snapshot.head.phase < 3 {
            return Ok(SeenObservation::Absent);
        }
        Ok(self
            .repository
            .seen(c, event.role, event.key)?
            .map_or(SeenObservation::Absent, |s| {
                SeenObservation::Present(Seen {
                    generation: s.generation,
                    first: s.first_event,
                })
            }))
    }
    pub(super) fn require(
        &mut self,
        c: u8,
        peer: bool,
    ) -> Result<(db::RuntimeSnapshot, policy::Current2)> {
        let _timing = timing::span(timing::Metric::Require);
        let result = (|| {
            ensure!(self.enabled.contains(&c), "context is paused");
            let s = self.repository.ready_snapshot(c)?.context("RelationshipNotActive")?;
            let current = self.current(&s, now()?)?;
            if peer {
                self.live_lease(c, &s)?;
            }
            Ok((s, current))
        })();
        if result.is_err()
            && context_index(c) < MAX_CONTEXTS
            && let Some(lease) = self.leases[context_index(c)].take()
        {
            lease.invalidate();
        }
        result
    }
    pub(super) fn live_lease(
        &mut self,
        c: u8,
        s: &db::RuntimeSnapshot,
    ) -> Result<(u64, Option<SocketAddr>)> {
        let lease = self.leases[context_index(c)]
            .as_ref()
            .context("NeedAdmission")?;
        let result = (|| {
            let wall = now()?;
            ensure!(!self.repository.revisions_required(db::revisions::Location::Contact(c), [0; 32])?
                || super::group_transfer::supports_revisions(&lease.connection),
                "Нужна новая версия собеседника");
            lease.check(
                s,
                wall,
                &self.route,
                self.lan_endpoint.as_ref(),
                self.pair_for(s, wall)?,
            )
        })();
        if result.is_err() {
            lease.invalidate();
        }
        Ok((lease.wall_deadline, result?))
    }
    pub(super) fn observe_lan_interface(&mut self, endpoint: Option<Endpoint>) {
        if self.auto_discovery()
            && self.endpoint.as_ref().is_some_and(|(_, registered)| {
                endpoint
                    .as_ref()
                    .and_then(|e| self.route.advertisement(e).ok())
                    .as_ref()
                    != Some(registered)
            })
        {
            self.withdraw_lan_discovery();
        }
        if endpoint.is_none() && self.lan_endpoint.is_some() {
            self.invalidate();
        }
        self.lan_endpoint = endpoint;
    }
    pub(super) fn check_lan_advertisement(&self, addr: &EndpointAddr) -> Result<()> {
        if self.route.lan().is_some() {
            #[cfg(test)]
            if let Some(verified) = &self.test_lan_advertisement {
                ensure!(verified == addr, "LAN advertisement changed");
                return Ok(());
            }
            let endpoint = self
                .lan_endpoint
                .as_ref()
                .context("LAN interface not currently verified")?;
            ensure!(
                self.route.advertisement(endpoint)? == *addr,
                "LAN advertisement changed"
            );
        }
        Ok(())
    }
    pub fn rotate_locator(&mut self, c: u8, instance: Id, addr: &EndpointAddr) -> Result<Vec<u8>> {
        self.check_lan_advertisement(addr)?;
        let (s, current) = self.require(c, false)?;
        let wall = now()?;
        let policy = self.route.effective()?;
        let relay = if policy == RoutePolicy::DirectOnly {
            None
        } else {
            self.route.base().relay.clone()
        };
        ensure!(
            addr.relay_urls()
                .all(|url| Some(url.as_str()) == relay.as_deref()),
            "actual relay snapshot"
        );
        let ips = if policy == RoutePolicy::RelayOnly {
            ensure!(addr.ip_addrs().next().is_none(), "RelayOnly advertised IP");
            vec![]
        } else {
            addr.ip_addrs().copied().collect()
        };
        let fields = wire::RuntimeLocatorFields2 {
            c: s.head.context,
            cert: s.spec.certs[usize::from(s.head.role)],
            peer_cert: s.spec.certs[usize::from(1 - s.head.role)],
            endpoint: *addr.id.as_bytes(),
            ips,
            relay,
            revision: s
                .spec
                .own_locator_revision
                .checked_add(1)
                .context("LocatorBlocked")?,
            not_before: wall,
            expires: wall.checked_add(3600).context("locator expiry")?,
        };
        let locator = wire::ParsedRuntimeLocator2::sign(fields, self.context_device(c)?)?;
        locator.verify(
            s.head.context,
            &current.peers[usize::from(s.head.role)],
            &current.peers[usize::from(1 - s.head.role)],
        )?;
        if self.auto_discovery() {
            if self
                .endpoint
                .as_ref()
                .is_some_and(|(old_instance, old_addr)| {
                    *old_instance != instance || old_addr != addr
                })
            {
                self.withdraw_lan_discovery();
            } else {
                self.close_discovery_pair();
            }
        }
        self.commit(
            &s,
            db::RuntimeOperation::Locator {
                context: c,
                fence: s.fence(wall),
                own: true,
                raw: locator.raw().to_vec(),
            },
            if self.auto_discovery() {
                Purpose2::DiscoveryLocator {
                    expires: locator.fields().expires,
                }
            } else {
                Purpose2::Local
            },
            (0, 0),
        )?;
        hooks::checkpoint(
            "locator_committed",
            Some(c),
            serde_json::json!({"revision":locator.fields().revision,"endpoint":hex(&locator.fields().endpoint),"ips":locator.fields().ips,"relay":locator.fields().relay}),
        )?;
        // A manual locator is scoped to c. Address discovery/refresh must not
        // close the other context's independently authenticated live lease.
        // Shared endpoint incarnation and Auto-LAN pair changes remain global.
        timing::event(timing::Event::OwnLocator, c, locator.fields().revision);
        if self.auto_discovery()
            || self
                .endpoint
                .as_ref()
                .is_none_or(|(old, endpoint)| *old != instance || endpoint.id != addr.id)
        {
            self.invalidate();
        } else {
            self.invalidate_context(c);
        }
        self.endpoint = Some((instance, addr.clone()));
        self.exported[context_index(c)] = None;
        Ok(locator.raw().to_vec())
    }
    pub(super) fn publication_deadline(&mut self, c: u8) -> Result<Option<u64>> {
        let s = self.snapshot(c)?;
        let (start, end) = wire::ParsedConsent2::parse(&s.spec.consent)?.interval();
        let wall = now()?;
        if wall < start {
            return Ok(Some(start));
        }
        if wall >= end {
            return Ok(None);
        }
        let expires = s.spec.own_locator.as_deref()
            .map(wire::ParsedRuntimeLocator2::parse).transpose()?
            .map(|locator| locator.fields().expires);
        Ok(Some(expires.filter(|at| *at > wall).unwrap_or(end).min(end)))
    }

    pub(super) fn locator_needs_rotation(
        &mut self,
        c: u8,
        instance: Id,
        addr: &EndpointAddr,
    ) -> Result<bool> {
        let (s, _) = self.require(c, false)?;
        let Some(raw) = s.spec.own_locator else {
            return Ok(true);
        };
        let own = wire::ParsedRuntimeLocator2::parse(&raw)?;
        let f = own.fields();
        let mut actual = addr.ip_addrs().copied().collect::<Vec<_>>();
        let mut signed = f.ips.clone();
        actual.sort();
        signed.sort();
        Ok(f.endpoint != *addr.id.as_bytes()
            || actual != signed
            || now()? < f.not_before
            || now()? >= f.expires
            || self
                .endpoint
                .as_ref()
                .is_none_or(|(old, _)| *old != instance))
    }
    pub(super) fn mark_exported(&mut self, c: u8, raw: &[u8]) -> Result<()> {
        let s = self.snapshot(c)?;
        ensure!(
            s.spec.own_locator.as_deref() == Some(raw),
            "stale locator export completion"
        );
        self.exported[context_index(c)] = Some(wire::hash(wire::DESCRIPTOR, raw));
        Ok(())
    }
    pub fn export_locator(&mut self, c: u8, instance: Id, addr: &EndpointAddr) -> Result<Vec<u8>> {
        ensure!(
            !self.auto_discovery()
                || self
                    .network_freshness()
                    .is_some_and(|token| token.is_current()),
            "LAN network unavailable"
        );
        self.check_lan_advertisement(addr)?;
        let (s, current) = self.require(c, false)?;
        ensure!(
            self.endpoint
                .as_ref()
                .is_some_and(|(i, a)| *i == instance && a == addr),
            "LocatorUnavailable"
        );
        let raw = s.spec.own_locator.context("LocatorUnavailable")?;
        let loc = wire::ParsedRuntimeLocator2::parse(&raw)?;
        let f = loc.fields();
        ensure!(
            f.endpoint == *addr.id.as_bytes() && f.not_before <= now()? && now()? < f.expires,
            "LocatorUnavailable"
        );
        loc.verify(
            s.head.context,
            &current.peers[usize::from(s.head.role)],
            &current.peers[usize::from(1 - s.head.role)],
        )?;
        let mut actual = addr.ip_addrs().copied().collect::<Vec<_>>();
        let mut signed = f.ips.clone();
        actual.sort();
        signed.sort();
        ensure!(actual == signed, "locator addresses changed");
        Ok(raw)
    }
    pub(super) fn validate_peer_locator(&mut self, c: u8, raw: &[u8]) -> Result<(db::RuntimeSnapshot, wire::ParsedRuntimeLocator2, u64)> {
        ensure!(
            !self.auto_discovery(),
            "Single locator import requires the manual profile"
        );
        let (s, current) = self.require(c, false)?;
        let loc = wire::ParsedRuntimeLocator2::parse(raw)?;
        loc.verify(
            s.head.context,
            &current.peers[usize::from(1 - s.head.role)],
            &current.peers[usize::from(s.head.role)],
        )?;
        self.route.remote(&loc)?;
        let f = loc.fields();
        let wall = now()?;
        ensure!(f.not_before <= wall && wall < f.expires, "locator time");
        Self::check_peer_locator_revision(&s, &loc)?;
        Ok((s, loc, wall))
    }
    pub fn import_locator(&mut self, c: u8, raw: Vec<u8>) -> Result<()> {
        let (s, loc, wall) = self.validate_peer_locator(c, &raw)?;
        if s.spec.peer_locator.as_ref() == Some(&raw) {
            return Ok(());
        }
        let revision = loc.fields().revision;
        self.commit_peer_locator(&s, c, raw, wall, Purpose2::Local)?;
        timing::event(timing::Event::PeerLocator, c, revision);
        // The current permission/policy and the other signed context locator
        // are unchanged. Its exact old binding/deadline is still authoritative.
        self.invalidate_context(c);
        Ok(())
    }
    pub(super) fn check_peer_locator_revision(
        s: &db::RuntimeSnapshot,
        loc: &wire::ParsedRuntimeLocator2,
    ) -> Result<()> {
        let revision = loc.fields().revision;
        ensure!(
            revision >= s.spec.peer_locator_revision
                && (revision != s.spec.peer_locator_revision
                    || s.spec.peer_locator.as_deref() == Some(loc.raw())),
            "locator rollback/conflict"
        );
        Ok(())
    }
    pub(super) fn commit_peer_locator(
        &mut self,
        s: &db::RuntimeSnapshot,
        c: u8,
        raw: Vec<u8>,
        wall: u64,
        purpose: Purpose2,
    ) -> Result<()> {
        let op = if matches!(purpose, Purpose2::AutoLanPeerHint { .. }) {
            db::RuntimeOperation::AutoLanPeerHint {
                context: c,
                fence: s.fence(wall),
                raw,
            }
        } else {
            db::RuntimeOperation::Locator {
                context: c,
                fence: s.fence(wall),
                own: false,
                raw,
            }
        };
        self.commit(s, op, purpose, (0, 0))?;
        Ok(())
    }
    pub fn import_authority(&mut self, raw: Vec<u8>) -> Result<()> {
        self.import_authority_with(raw, None)
    }

    pub(super) fn import_scoped_authority(&mut self, target: db::contacts::ContextRef, raw: Vec<u8>) -> Result<()> {
        let c = self.repository.resolve_context(target)?.ordinal();
        ensure!(db::scoped_context_index(c).is_some(), "Scoped authority requires a scoped contact");
        let generation = self.repository.generation();
        let stop = self.stop.clone();
        let outcome = self.repository.account_commit(
            generation,
            shared_admin::random()?,
            db::AccountOperation::PinScopedAuthority { target, raw },
            &mut || {
                if stop.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("OwnerStopped"));
                }
                Ok(())
            },
        );
        if self.repository.requires_reopen() {
            self.needs_reopen = true;
            self.invalidate();
        }
        if !outcome?.duplicate {
            self.invalidate_context(c & !1);
            self.invalidate_context(c | 1);
            self.catalogue_changes.send_replace(());
        }
        Ok(())
    }
    pub(super) fn import_observed_authority(
        &mut self,
        raw: Vec<u8>,
        c: u8,
        permit: Option<AdmissionPermit2>,
    ) -> Result<()> {
        ensure!(
            self.auto_discovery() == permit.is_some(),
            "remote authority origin does not match admission mode"
        );
        if let Some(permit) = &permit {
            permit.check_context(c)?;
        }
        self.import_authority_with(raw, permit.map(|permit| (c, permit)))
    }
    fn import_authority_with(
        &mut self,
        raw: Vec<u8>,
        origin: Option<(u8, AdmissionPermit2)>,
    ) -> Result<()> {
        if self.repository.is_contacts() {
            return self.import_contacts_authority(raw, origin);
        }
        ensure!(raw.len() <= 16 * 1024, "authority cap");
        let snapshot = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(&raw)?;
        ensure!(snapshot.encode()? == raw, "exact authority bytes");
        let p = self.repository.profile()?;
        let account = *snapshot.account_id().as_bytes();
        let (revision, old) = if account == p.account {
            (p.enrollment.authority_revision, &p.enrollment.authority)
        } else {
            let pin = p
                .peer
                .as_ref()
                .filter(|pin| pin.account == account)
                .context("authority account pin")?;
            (pin.revision, &pin.authority)
        };
        ensure!(
            snapshot.revision() >= revision && (snapshot.revision() != revision || old == &raw),
            "authority rollback/conflict"
        );
        let previous = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(old)?;
        for revoked in previous.revocations() {
            ensure!(
                snapshot
                    .revocations()
                    .iter()
                    .any(|next| next.device_id() == revoked.device_id()
                        && next.authority_sequence() >= revoked.authority_sequence()),
                "known revocation cannot be removed"
            );
        }
        if *old == raw {
            return Ok(());
        }
        let mut installed = None;
        for c in self.enabled.clone() {
            if self.repository.installed(c)? {
                installed = Some(c);
                break;
            }
        }
        let (slot, purpose) = match origin {
            Some((c, permit)) => (Some(c), Purpose2::RemoteAuthority(Box::new(permit))),
            None => (installed, Purpose2::Import),
        };
        if let Some(c) = slot {
            let s = self.snapshot(c)?;
            self.commit(
                &s,
                db::RuntimeOperation::PinAuthority {
                    account,
                    revision: snapshot.revision(),
                    raw,
                    expected_policy: p.policy_generation,
                },
                purpose,
                (0, 0),
            )?;
        } else {
            self.publication_valid.store(false, Ordering::Release);
            let generation = self.repository.generation();
            self.repository.commit(
                generation,
                shared_admin::random()?,
                db::RuntimeOperation::PinAuthority {
                    account,
                    revision: snapshot.revision(),
                    raw,
                    expected_policy: p.policy_generation,
                },
                &mut || Ok(()),
            )?;
        }
        self.invalidate();
        self.close_discovery_pair();
        Ok(())
    }
    fn import_contacts_authority(
        &mut self,
        raw: Vec<u8>,
        origin: Option<(u8, AdmissionPermit2)>,
    ) -> Result<()> {
        ensure!(raw.len() <= 16 * 1024, "authority cap");
        let next = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(&raw)?;
        ensure!(next.encode()? == raw, "exact authority bytes");
        let account = *next.account_id().as_bytes();
        let profile = self.repository.account_profile()?;
        let own = account == profile.account;
        let pair = if own {
            None
        } else {
            Some(
                profile
                    .directory
                    .relationships
                    .iter()
                    .position(|r| r.peer.as_ref().is_some_and(|p| p.account == account))
                    .context("authority account pin")?,
            )
        };
        if let Some((c, permit)) = &origin {
            permit.check_context(*c)?;
            if let Some(pair) = pair {
                ensure!(logical_context_index(*c) / 2 == pair, "authority relationship scope");
            }
        }
        let (revision, old) = if own {
            (
                profile.enrollment.authority_revision,
                profile.enrollment.authority.clone(),
            )
        } else {
            let pair = pair.context("authority relationship")?;
            let pin = profile.relationships[pair]
                .peer
                .as_ref()
                .context("peer authority not installed")?;
            (pin.revision, pin.authority.clone())
        };
        ensure!(
            next.revision() >= revision && (next.revision() != revision || old == raw),
            "authority rollback/conflict"
        );
        let previous = kilogram_identity::AccountAuthoritySnapshot::decode_and_verify(&old)?;
        ensure!(
            previous.account_id() == next.account_id() && previous.revision() == revision,
            "authority floor binding"
        );
        for revoked in previous.revocations() {
            ensure!(
                next.revocations()
                    .iter()
                    .any(|r| r.device_id() == revoked.device_id()
                        && r.authority_sequence() >= revoked.authority_sequence()),
                "known revocation cannot be removed"
            );
        }
        if old == raw {
            return Ok(());
        }
        if own {
            let cert = kilogram_identity::DeviceCertificate::decode_and_verify(
                &profile.enrollment.certificate,
            )?;
            let authorized = kilogram_identity::verify_device_authorization_with_snapshot(
                cert.account_id(), &cert, &next, &kilogram_identity::DeviceCapability::MESSAGING,
            ).is_ok();
            let stopped = self.clock_high_water.clone();
            let mut gate = || {
                if let Some((_, permit)) = &origin {
                    permit.check().map_err(|_| {
                        db::Error::PolicyRejected("remote authority permit expired")
                    })?;
                }
                let wall = now().map_err(|_| db::Error::PolicyRejected("ClockBlocked"))?;
                if wall < stopped.load(Ordering::Acquire) {
                    return Err(db::Error::PolicyRejected("ClockBlocked"));
                }
                Ok(())
            };
            let generation = self.repository.generation();
            self.repository.account_commit(
                generation,
                shared_admin::random()?,
                db::AccountOperation::PinOwnAuthority {
                    revision: next.revision(),
                    raw,
                    expected_policy: profile.policy_generation,
                },
                &mut gate,
            )?;
            self.local_scope_authorized = authorized;
            self.invalidate();
        } else {
            let pair = pair.context("authority relationship")?;
            let c = origin.as_ref().map_or((pair * 2) as u8, |(c, _)| *c);
            let snapshot = self.snapshot(c)?;
            let purpose = origin.map_or(Purpose2::Import, |(_, permit)| {
                Purpose2::RemoteAuthority(Box::new(permit))
            });
            self.commit(
                &snapshot,
                db::RuntimeOperation::PinAuthority {
                    account,
                    revision: next.revision(),
                    raw,
                    expected_policy: snapshot.profile.policy_generation,
                },
                purpose,
                (0, 0),
            )?;
            self.invalidate_context((pair * 2) as u8);
            self.invalidate_context((pair * 2 + 1) as u8);
        }
        self.close_discovery_pair();
        Ok(())
    }
    pub fn import_consent(
        &mut self,
        c: u8,
        raw: Vec<u8>,
        expected: Id,
        historical: bool,
    ) -> Result<()> {
        let s = self.snapshot(c)?;
        let peers = s
            .spec
            .credentials
            .iter()
            .map(|v| wire::ParsedCredentialBundle::parse(v)?.verify_root())
            .collect::<wire::Result<Vec<_>>>()?
            .try_into()
            .map_err(|_| anyhow::anyhow!("peer pair"))?;
        let consent = wire::ParsedConsent2::parse(&raw)?;
        consent.verify(&peers)?;
        ensure!(
            consent.c() == s.head.context && consent.origin() == &wire::Origin::Fresh,
            "consent scope/origin"
        );
        let op = if historical {
            db::RuntimeOperation::HistoricalConsent {
                context: c,
                fence: s.fence(now()?),
                raw,
            }
        } else {
            db::RuntimeOperation::RenewConsent {
                context: c,
                fence: s.fence(now()?),
                expected_ref: expected,
                raw,
            }
        };
        self.commit(&s, op, Purpose2::Import, (0, 0))?;
        if !historical {
            if self.repository.is_contacts() {
                self.invalidate_context(c / 2 * 2);
                self.invalidate_context(c / 2 * 2 + 1);
            } else {
                self.invalidate();
            }
            self.close_discovery_pair();
        }
        Ok(())
    }
}
