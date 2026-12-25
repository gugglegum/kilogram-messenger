use super::*;
use kilogram_identity::{AccountAuthoritySnapshot, DeviceCertificate};

// Own only the bounded public inputs used for verification. A hit is an
// exact comparison on the current snapshot, without serializing and hashing
// the same credential bundles on every admission, send and final gate.
// Do not retain native session material or cache live authorization here.
struct Pins {
    ordinal: u8,
    reference: Option<db::contacts::ContextRef>,
    directory_peer: Option<db::contacts::Peer>,
    context: Id,
    role: u8,
}
impl Pins {
    fn new(s: &db::RuntimeSnapshot) -> Self {
        Self {
            ordinal: s.context_ordinal,
            reference: s.context_ref,
            directory_peer: s.directory_peer.clone(),
            context: s.head.context,
            role: s.head.role,
        }
    }

    fn matches(&self, s: &db::RuntimeSnapshot) -> bool {
        self.ordinal == s.context_ordinal
            && self.reference == s.context_ref
            && self.directory_peer == s.directory_peer
            && self.context == s.head.context
            && self.role == s.head.role
    }
}

pub(super) struct CurrentInputs {
    pins: Pins,
    generation: u64,
    enrollment: db::RuntimeEnrollment,
    peer: Option<db::RuntimePeerPin>,
    spec: db::RuntimeContextSpec,
}
impl CurrentInputs {
    pub(super) fn new(s: &db::RuntimeSnapshot) -> Self {
        Self {
            pins: Pins::new(s),
            generation: s.profile.policy_generation,
            enrollment: s.profile.enrollment.clone(),
            peer: s.profile.peer.clone(),
            spec: s.spec.clone(),
        }
    }

    pub(super) fn matches(&self, s: &db::RuntimeSnapshot) -> bool {
        self.pins.matches(s)
            && self.generation == s.profile.policy_generation
            && self.enrollment == s.profile.enrollment
            && self.peer == s.profile.peer
            && self.spec == s.spec
    }
}

pub(super) struct SelectionInputs {
    pins: Pins,
    selection: db::RuntimeSelection,
    certs: [Id; 2],
    credentials: [Vec<u8>; 2],
    membership: Vec<u8>,
    dialog: Option<Id>,
    epoch: Option<Id>,
    sid: Option<String>,
    mode: Option<Id>,
}
impl SelectionInputs {
    pub(super) fn new(s: &db::RuntimeSnapshot) -> Self {
        Self {
            pins: Pins::new(s),
            selection: s.selection.clone(),
            certs: s.spec.certs,
            credentials: s.spec.credentials.clone(),
            membership: s.spec.membership.clone(),
            dialog: s.head.dialog,
            epoch: s.head.epoch,
            sid: s.head.sid.clone(),
            mode: s.head.mode_ref,
        }
    }

    pub(super) fn matches(&self, s: &db::RuntimeSnapshot) -> bool {
        self.pins.matches(s)
            && self.selection == s.selection
            && self.certs == s.spec.certs
            && self.credentials == s.spec.credentials
            && self.membership == s.spec.membership
            && self.dialog == s.head.dialog
            && self.epoch == s.head.epoch
            && self.sid == s.head.sid
            && self.mode == s.head.mode_ref
    }
}

#[derive(Clone)]
pub(super) struct Current2 {
    pub peers: [wire::RootVerifiedCredential; 2],
    pub consent: wire::ParsedConsent2,
}
impl Current2 {
    pub fn check_time(&self, s: &db::RuntimeSnapshot, wall: u64) -> Result<()> {
        ensure!(wall >= s.profile.wall_high_water, "ClockBlocked");
        let (nb, expires) = self.consent.interval();
        ensure!(nb <= wall && wall < expires, "ConsentExpired/NotYetValid");
        Ok(())
    }
}
fn directory_binding(
    s: &db::RuntimeSnapshot,
    peers: &[wire::RootVerifiedCredential; 2],
) -> Result<()> {
    if let Some(reference) = s.context_ref {
        ensure!(reference.context == s.head.context, "directory context pin");
        if db::scoped_context_index(s.context_ordinal).is_some() {
            // Scoped directory addresses are authenticated independently of
            // the old contact; current() checks the separate scoped pins.
            ensure!(
                peers.iter().all(|credential| credential.scoped_grant().is_some()),
                "Scoped directory credential mode"
            );
            return Ok(());
        }
        let pin = s
            .directory_peer
            .as_ref()
            .context("directory peer missing")?;
        let peer = &peers[usize::from(1 - s.head.role)];
        ensure!(
            pin.account == *peer.certificate().account_id().as_bytes()
                && pin.device == *peer.certificate().device_id().as_bytes()
                && pin.certificate == peer.cert_ref(),
            "directory peer/certificate pin"
        );
    }
    Ok(())
}
pub(super) fn current(s: &db::RuntimeSnapshot, wall: u64) -> Result<Current2> {
    ensure!(wall >= s.profile.wall_high_water, "ClockBlocked");
    let own = usize::from(s.head.role);
    let peer = 1 - own;
    let mut credentials = Vec::with_capacity(2);
    for (i, raw) in s.spec.credentials.iter().enumerate() {
        let parsed = wire::ParsedCredentialBundle::parse(raw)?;
        ensure!(parsed.cert_ref() == s.spec.certs[i], "certificate pin");
        credentials.push(parsed);
    }
    let pin = s.profile.peer.as_ref().context("peer pin")?;
    ensure!(
        pin.account == s.spec.accounts[peer] && pin.certificate == s.spec.certs[peer],
        "peer policy pin"
    );
    let snapshots = if own == 0 {
        [&s.profile.enrollment.authority, &pin.authority]
    } else {
        [&pin.authority, &s.profile.enrollment.authority]
    };
    let mut peers = Vec::with_capacity(2);
    for (i, parsed) in credentials.into_iter().enumerate() {
        if db::scoped_context_index(s.context_ordinal).is_some() {
            let credential = parsed.verify_root()?;
            ensure!(
                credential.scoped_grant().is_some() && credential.authority().encode()? == *snapshots[i],
                "Scoped grant and pinned authority must match"
            );
            peers.push(credential);
        } else {
            peers.push(wire::RootVerifiedCredential::from_parts(
                DeviceCertificate::decode_and_verify(parsed.certificate_raw())?,
                AccountAuthoritySnapshot::decode_and_verify(snapshots[i])?,
            )?);
        }
    }
    let peers: [wire::RootVerifiedCredential; 2] = peers
        .try_into()
        .map_err(|_| anyhow::anyhow!("peer count"))?;
    directory_binding(s, &peers)?;
    for (i, peer) in peers.iter().enumerate() {
        ensure!(
            peer.certificate().account_id().as_bytes() == &s.spec.accounts[i],
            "signed account pin"
        );
    }
    wire::verify_membership(s.head.context, &peers, &s.spec.membership)?;
    let consent = wire::ParsedConsent2::parse(&s.spec.consent)?;
    ensure!(
        consent.c() == s.head.context && consent.origin() == &wire::Origin::Fresh,
        "UnsupportedExistingRuntime"
    );
    consent.verify(&peers)?;
    let (nb, expires) = consent.interval();
    ensure!(nb <= wall && wall < expires, "ConsentExpired/NotYetValid");
    Ok(Current2 { peers, consent })
}
pub(super) fn selected(s: &db::RuntimeSnapshot) -> Result<wire::StaticSelection2> {
    let peers = handshake::pair_credentials(&s.selection)?;
    directory_binding(s, &peers)?;
    ensure!(
        peers.iter().map(|p| p.cert_ref()).collect::<Vec<_>>() == s.spec.certs,
        "selected certificate pins"
    );
    let proof = wire::ParsedModeProof2::parse(&s.selection.proof)?;
    ensure!(
        proof.origin() == &wire::Origin::Fresh,
        "UnsupportedExistingRuntime"
    );
    let proof = proof.verify(&wire::SelectionEvidence2 {
        peers,
        membership: s.spec.membership.clone(),
        initial_pair: Some(s.selection.initial_pair.clone()),
        previous: None,
    })?;
    ensure!(s.head.mode_ref == Some(proof.q()), "selected Q Head");
    Ok(wire::StaticSelection2::new(proof, s.head.sid.clone())?)
}
