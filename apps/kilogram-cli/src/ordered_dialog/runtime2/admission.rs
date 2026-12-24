use super::*;
use discovery::{AdmissionPermit2, LocatorPair2};
use iroh::endpoint::Connection;
use owner::{Lease2, Owner2};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

pub(super) struct Admission2 {
    pub connection: Connection,
    pub binding: Id,
    pub generation: u64,
    pub policy: u64,
    pub deadline: Instant,
    pub hellos: [Option<wire::ParsedFrame2>; 2],
    pub proofs: [Option<wire::ParsedFrame2>; 2],
    pub transcript: Option<Id>,
    pub discovery_pair: Option<Arc<LocatorPair2>>,
}
#[derive(Clone)]
pub(super) struct Link2 {
    pub c: u8,
    pub binding: Id,
    pub generation: u64,
    pub valid: Arc<AtomicBool>,
    pub deadline: Instant,
}
impl Owner2 {
    fn check_lan_admission(
        &self,
        s: &db::RuntimeSnapshot,
        connection: &Connection,
        expected: Option<&Arc<LocatorPair2>>,
    ) -> Result<()> {
        self.check_pair_attempt(s, expected)?;
        self.check_pair_remote(s, *connection.remote_id().as_bytes())?;
        if self.route.lan().is_none() {
            return Ok(());
        }
        let own = wire::ParsedRuntimeLocator2::parse(
            s.spec.own_locator.as_deref().context("own locator")?,
        )?;
        let peer = wire::ParsedRuntimeLocator2::parse(
            s.spec.peer_locator.as_deref().context("peer locator")?,
        )?;
        let wall = now()?;
        for (locator, role) in [(&own, s.head.role), (&peer, 1 - s.head.role)] {
            let f = locator.fields();
            ensure!(
                f.c == s.head.context
                    && f.cert == s.spec.certs[usize::from(role)]
                    && f.peer_cert == s.spec.certs[usize::from(1 - role)]
                    && (expected.is_some() && role != s.head.role
                        || f.not_before <= wall && wall < f.expires),
                "LAN admission locator scope or interval"
            );
        }
        owner::checked_lan_path(
            &self.route,
            connection,
            &own,
            &peer,
            self.lan_endpoint.as_ref(),
            expected.is_none(),
        )?;
        Ok(())
    }

    pub(super) fn route_for_remote(
        &mut self,
        remote: Id,
        expected: Option<&Arc<LocatorPair2>>,
    ) -> Result<kilogram_transport_iroh::RoutePolicy> {
        if self.auto_discovery() {
            let (s, _) = self.require(0, false)?;
            self.check_pair_attempt(&s, expected)?;
            self.check_pair_remote(&s, remote)?;
        }
        let mut policy = None;
        for c in self.enabled.clone() {
            if !self.repository.installed(c)? {
                continue;
            }
            let s = self.snapshot(c)?;
            if let Some(raw) = s.spec.peer_locator {
                let locator = wire::ParsedRuntimeLocator2::parse(&raw)?;
                if locator.fields().endpoint == remote {
                    let current = self.route.connection_policy(&locator)?;
                    ensure!(
                        policy.is_none_or(|old| old == current),
                        "inconsistent peer route policies"
                    );
                    policy = Some(current);
                }
            }
        }
        policy.context("actual TLS endpoint is absent from current locators")
    }
    pub(super) fn begin_admission(
        &mut self,
        c: u8,
        connection: Connection,
        binding: Id,
        deadline: Instant,
        request: Option<[u8; 16]>,
        expected: Option<&Arc<LocatorPair2>>,
    ) -> Result<(u64, wire::ParsedFrame2, Option<AdmissionPermit2>)> {
        let (s, current) = self.require(c, false)?;
        ensure!(!self.repository.revisions_required(db::revisions::Location::Contact(c), [0; 32])?
            || super::group_transfer::supports_revisions(&connection), "Нужна новая версия собеседника");
        self.check_lan_admission(&s, &connection, expected)?;
        ensure!(
            Instant::now() < deadline && connection.close_reason().is_none(),
            "admission deadline/connection"
        );
        ensure!(self.endpoint.is_some(), "LocatorUnavailable");
        let own = wire::ParsedRuntimeLocator2::parse(
            s.spec.own_locator.as_deref().context("own locator")?,
        )?;
        let peer = wire::ParsedRuntimeLocator2::parse(
            s.spec.peer_locator.as_deref().context("peer locator")?,
        )?;
        let wall = now()?;
        for (locator, role) in [(&own, s.head.role), (&peer, 1 - s.head.role)] {
            locator.verify(
                s.head.context,
                &current.peers[usize::from(role)],
                &current.peers[usize::from(1 - role)],
            )?;
            ensure!(
                expected.is_some() && role != s.head.role
                    || locator.fields().not_before <= wall && wall < locator.fields().expires,
                "locator interval"
            );
        }
        ensure!(
            self.endpoint
                .as_ref()
                .is_some_and(|(_, addr)| addr.id.as_bytes() == &own.fields().endpoint)
                && connection.remote_id().as_bytes() == &peer.fields().endpoint,
            "actual TLS locator endpoint"
        );
        self.require_mixed_turn(c)?;
        if let Some(old) = &self.admissions[context_index(c)] {
            ensure!(
                old.connection.close_reason().is_some() || Instant::now() >= old.deadline,
                "context authenticating"
            );
        }
        if let Some(old) = &self.leases[context_index(c)] {
            ensure!(
                old.connection.close_reason().is_some() || Instant::now() >= old.deadline,
                "context already admitted"
            );
        }
        if let Some(old) = self.leases[context_index(c)].take() {
            old.invalidate();
        }
        let generation = self.next_connection;
        self.next_connection = self
            .next_connection
            .checked_add(1)
            .context("connection generation")?;
        let body = wire::FrameBody2::parse(
            wire::FrameKind::Hello,
            &wire::encode(
                &a([
                    b(s.head.context),
                    u(u64::from(s.head.role)),
                    b(own.fields().endpoint),
                    b(peer.fields().endpoint),
                    b(shared_admin::random::<32>()?),
                    a([u(1)]),
                    a([u(2)]),
                    b(current.peers[usize::from(s.head.role)].raw()),
                    b(&s.spec.membership),
                    b(current.consent.reference()),
                    b(own.id()),
                    wire::Origin::Fresh.value(),
                ]),
                96 * 1024,
            )?,
        )?;
        let hello = wire::ParsedFrame2::sign(
            body,
            binding,
            request.unwrap_or(shared_admin::random()?),
            self.context_device(c)?,
        )?;
        let permit = self.admission_permit(c, expected, deadline, &connection)?;
        let deadline = permit.as_ref().map_or(deadline, AdmissionPermit2::deadline);
        let mut hellos = [None, None];
        hellos[usize::from(s.head.role)] = Some(hello.clone());
        self.admissions[context_index(c)] = Some(Admission2 {
            connection,
            binding,
            generation,
            policy: s.profile.policy_generation,
            deadline,
            hellos,
            proofs: [None, None],
            transcript: None,
            discovery_pair: expected.cloned(),
        });
        Ok((generation, hello, permit))
    }
    fn admission(&self, c: u8, generation: u64) -> Result<&Admission2> {
        let pending = self.admissions[context_index(c)]
            .as_ref()
            .context("admission missing")?;
        ensure!(
            pending.generation == generation
                && Instant::now() < pending.deadline
                && pending.connection.close_reason().is_none(),
            "admission stale/deadline"
        );
        Ok(pending)
    }
    pub(super) fn accept_hello(
        &mut self,
        c: u8,
        generation: u64,
        frame: wire::ParsedFrame2,
    ) -> Result<()> {
        let admission = self.admission(c, generation)?;
        let binding = admission.binding;
        let connection = admission.connection.clone();
        let expected = admission.discovery_pair.clone();
        let deadline = admission.deadline;
        self.observe_hello_authority(c, &connection, binding, &frame, expected.as_ref(), deadline)?;
        let (s, current) = self.require(c, false)?;
        let p = self.admission(c, generation)?;
        ensure!(
            p.policy == s.profile.policy_generation,
            "admission policy changed"
        );
        ensure!(frame.body().kind() == wire::FrameKind::Hello, "Hello first");
        let f = frame.body().value().fields(12)?;
        let credential = wire::ParsedCredentialBundle::parse(f[7].bytes()?)?.verify_root()?;
        frame
            .clone()
            .verify(p.binding, credential.certificate().device_id())?;
        let own = wire::ParsedRuntimeLocator2::parse(
            s.spec.own_locator.as_deref().context("own locator")?,
        )?;
        let peer = wire::ParsedRuntimeLocator2::parse(
            s.spec.peer_locator.as_deref().context("peer locator")?,
        )?;
        ensure!(
            f[0].fixed::<32>()? == s.head.context
                && f[1].uint()? == u64::from(1 - s.head.role)
                && f[2].fixed::<32>()? == peer.fields().endpoint
                && f[3].fixed::<32>()? == own.fields().endpoint
                && f[8].bytes()? == s.spec.membership
                && f[9].fixed::<32>()? == current.consent.reference()
                && f[10].fixed::<32>()? == peer.id()
                && wire::Origin::parse(&f[11])? == wire::Origin::Fresh
                && credential.raw() == current.peers[usize::from(1 - s.head.role)].raw(),
            "Hello scope/pins/current permission"
        );
        ensure!(
            p.hellos[usize::from(1 - s.head.role)].is_none(),
            "duplicate Hello round"
        );
        let p = self.admissions[context_index(c)]
            .as_mut()
            .context("admission")?;
        p.hellos[usize::from(1 - s.head.role)] = Some(frame);
        let t = wire::initial_transcript2(
            p.binding,
            p.hellos[0].as_ref().context("A Hello")?.raw(),
            p.hellos[1].as_ref().context("B Hello")?.raw(),
        )?;
        p.transcript = Some(t);
        Ok(())
    }
    pub(super) fn observe_hello_authority(
        &mut self,
        c: u8,
        connection: &Connection,
        binding: Id,
        frame: &wire::ParsedFrame2,
        expected: Option<&Arc<LocatorPair2>>,
        deadline: Instant,
    ) -> Result<()> {
        let s = self.snapshot(c)?;
        self.check_lan_admission(&s, connection, expected)?;
        let permit = self.admission_permit(c, expected, deadline, connection)?;
        ensure!(frame.body().kind() == wire::FrameKind::Hello, "Hello first");
        let f = frame.body().value().fields(12)?;
        let peer = usize::from(1 - s.head.role);
        ensure!(
            f[0].fixed::<32>()? == s.head.context
                && f[1].uint()? == u64::from(1 - s.head.role),
            "Hello context/role pin"
        );
        let raw = f[7].bytes()?;
        if db::scoped_context_index(c).is_some() {
            let credential = wire::ParsedCredentialBundle::parse(raw)?.verify_root()?;
            ensure!(credential.scoped_grant().is_some() && raw == s.spec.credentials[peer],
                "Scoped Hello requires the exact installed grant");
            frame.clone().verify(binding, credential.certificate().device_id())?;
            if let Some(permit) = permit {
                permit.check()?;
            }
            return Ok(());
        }
        let credential = super::super::handshake::Credentials::decode(raw)?;
        ensure!(credential.cert_ref()? == s.spec.certs[peer], "Hello certificate pin");
        frame.clone().verify(binding, credential.cert.device_id())?;
        // Retain a valid newer Root revocation even if this context is busy or blocked.
        self.import_observed_authority(credential.authority.encode()?, c, permit)?;
        Ok(())
    }
    fn admission_current(
        &self,
        c: u8,
        generation: u64,
        s: &db::RuntimeSnapshot,
    ) -> Result<&Admission2> {
        let p = self.admission(c, generation)?;
        self.check_lan_admission(s, &p.connection, p.discovery_pair.as_ref())?;
        ensure!(
            p.policy == s.profile.policy_generation,
            "admission policy changed"
        );
        for role in 0..2 {
            if let Some(hello) = &p.hellos[role] {
                let raw = if role == usize::from(s.head.role) {
                    s.spec.own_locator.as_deref()
                } else {
                    s.spec.peer_locator.as_deref()
                };
                let locator =
                    wire::ParsedRuntimeLocator2::parse(raw.context("admission locator missing")?)?;
                ensure!(
                    hello.body().value().fields(12)?[10].fixed::<32>()? == locator.id(),
                    "admission locator changed"
                );
            }
        }
        Ok(p)
    }
    pub(super) fn admission_proof(&mut self, c: u8, generation: u64) -> Result<wire::ParsedFrame2> {
        let (s, _) = self.require(c, false)?;
        let p = self.admission_current(c, generation, &s)?;
        if let Some(proof) = &p.proofs[usize::from(s.head.role)] {
            return Ok(proof.clone());
        }
        let request = if s.head.role == 1 {
            p.proofs[0].as_ref().context("A Proof")?.request()
        } else {
            shared_admin::random()?
        };
        let frame = wire::ParsedFrame2::sign(
            wire::FrameBody2::proof(
                p.transcript.context("transcript")?,
                s.head.context,
                s.spec.certs,
            )?,
            p.binding,
            request,
            self.context_device(c)?,
        )?;
        self.admissions[context_index(c)]
            .as_mut()
            .context("admission")?
            .proofs[usize::from(s.head.role)] = Some(frame.clone());
        Ok(frame)
    }
    pub(super) fn accept_proof(
        &mut self,
        c: u8,
        generation: u64,
        frame: wire::ParsedFrame2,
    ) -> Result<()> {
        let (s, current) = self.require(c, false)?;
        let p = self.admission_current(c, generation, &s)?;
        frame.clone().verify(
            p.binding,
            current.peers[usize::from(1 - s.head.role)]
                .certificate()
                .device_id(),
        )?;
        ensure!(
            frame.body().kind() == wire::FrameKind::Proof
                && frame.body().value()
                    == &wire::FrameBody2::proof(
                        p.transcript.context("transcript")?,
                        s.head.context,
                        s.spec.certs
                    )?
                    .value()
                    .clone(),
            "Proof transcript/certificates"
        );
        self.admissions[context_index(c)]
            .as_mut()
            .context("admission")?
            .proofs[usize::from(1 - s.head.role)] = Some(frame);
        Ok(())
    }
    pub(super) fn admitted_frame(
        &mut self,
        c: u8,
        generation: u64,
        request: Option<[u8; 16]>,
    ) -> Result<wire::ParsedFrame2> {
        let (s, _) = self.require(c, false)?;
        let p = self.admission_current(c, generation, &s)?;
        ensure!(p.proofs.iter().all(Option::is_some), "both proofs required");
        let body = wire::FrameBody2::parse(
            wire::FrameKind::Admitted,
            &wire::encode(
                &a([
                    b(p.transcript.context("transcript")?),
                    b(s.head.context),
                    u(1),
                    u(2),
                ]),
                256,
            )?,
        )?;
        Ok(wire::ParsedFrame2::sign(
            body,
            p.binding,
            request.unwrap_or(shared_admin::random()?),
            self.context_device(c)?,
        )?)
    }
    pub(super) fn accept_admitted(
        &mut self,
        c: u8,
        generation: u64,
        frame: wire::ParsedFrame2,
    ) -> Result<Link2> {
        let (s, current) = self.require(c, false)?;
        let p = self.admission_current(c, generation, &s)?;
        frame.clone().verify(
            p.binding,
            current.peers[usize::from(1 - s.head.role)]
                .certificate()
                .device_id(),
        )?;
        let t = p.transcript.context("transcript")?;
        ensure!(
            frame.body().kind() == wire::FrameKind::Admitted
                && frame.body().value() == &a([b(t), b(s.head.context), u(1), u(2)])
                && p.proofs.iter().all(Option::is_some),
            "Admitted transcript"
        );
        let own = wire::ParsedRuntimeLocator2::parse(
            s.spec.own_locator.as_deref().context("own locator")?,
        )?;
        let peer = wire::ParsedRuntimeLocator2::parse(
            s.spec.peer_locator.as_deref().context("peer locator")?,
        )?;
        let wall = now()?;
        let lifetime = hooks::load()?.lease_seconds.unwrap_or(300);
        let lifetime = if self.mixed_standby(c) { lifetime.min(12) } else { lifetime };
        let mut expires = wall
            .checked_add(lifetime)
            .context("lease expiry")?
            .min(current.consent.interval().1)
            .min(own.fields().expires);
        if p.discovery_pair.is_none() {
            expires = expires.min(peer.fields().expires);
        }
        if let Some(pair) = &p.discovery_pair {
            expires = expires.min(pair.expires());
        }
        ensure!(wall < expires, "lease interval");
        let pair = wire::encode(
            &a([
                u(2),
                b(t),
                b(p.hellos[0].as_ref().context("A Hello")?.raw()),
                b(p.hellos[1].as_ref().context("B Hello")?.raw()),
                b(p.proofs[0].as_ref().context("A Proof")?.raw()),
                b(p.proofs[1].as_ref().context("B Proof")?.raw()),
            ]),
            192 * 1024,
        )?;
        let lease = Lease2 {
            connection: p.connection.clone(),
            binding: p.binding,
            generation,
            policy: s.profile.policy_generation,
            deadline: Instant::now() + Duration::from_secs(expires - wall),
            wall_deadline: expires,
            own_locator: own.id(),
            peer_locator: peer.id(),
            valid: Arc::new(AtomicBool::new(true)),
            pair,
            discovery_pair: p.discovery_pair.clone(),
        };
        lease.check(
            &s,
            wall,
            &self.route,
            self.lan_endpoint.as_ref(),
            self.pair_for(&s, wall)?,
        )?;
        let link = Link2 {
            c,
            binding: lease.binding,
            generation,
            valid: lease.valid.clone(),
            deadline: lease.deadline,
        };
        // Path classification is numerical-only debug evidence at admission:
        // 0 unavailable, 1 relay, 2 loopback, 3 private IPv4, 4 other direct.
        let paths = lease.connection.paths();
        let path_kind = paths.iter().find(|p| p.is_selected()).map_or(0, |p| {
            if p.is_relay() { 1 } else { match p.remote_addr() {
                iroh::TransportAddr::Ip(a) if a.ip().is_loopback() => 2,
                iroh::TransportAddr::Ip(a) if matches!(a.ip(), std::net::IpAddr::V4(ip) if ip.is_private()) => 3,
                _ => 4,
            }}
        });
        timing::event(timing::Event::Admitted, c, generation);
        timing::event(timing::Event::SelectedPath, c, path_kind);
        self.admissions[context_index(c)] = None;
        self.leases[context_index(c)] = Some(lease);
        self.note_mixed_lease(c);
        self.stats.admissions += 1;
        eprintln!(
            "od2_admitted context={} binding={} generation={generation}",
            hex(&s.head.context),
            hex(&link.binding)
        );
        Ok(link)
    }
}
