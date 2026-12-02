//! Explicit recovery of existing permission; initial ceremony files are immutable.
use crate::renewal_wire::Packet;
use crate::{
    artifact, consent, helper,
    model::{self, Setup},
    renewal_wire::Body,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transaction {
    pub packet: Packet,
    pub baseline: [String; 2],
    pub approved: bool,
    pub installed: [bool; 2],
}
/// Exact locally displayed decision subject. Signed-leg additions do not change
/// it; replacement, local baseline/profile changes do. UI generation is separate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionSubject {
    home: std::path::PathBuf,
    local_id: String,
    body: Body,
    baseline: [String; 2],
}
pub fn decision_subject(setup: &Setup) -> Result<DecisionSubject> {
    let p = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .context("No proposal to decide")?;
    Ok(DecisionSubject {
        home: setup.home.clone(),
        local_id: setup.record.local_id.clone(),
        body: p.packet.body.clone(),
        baseline: p.baseline.clone(),
    })
}
fn check_decision(setup: &Setup, expected: &DecisionSubject) -> Result<()> {
    ensure!(
        &decision_subject(setup)? == expected,
        "Displayed renewal subject changed; fresh confirmation required"
    );
    consent::valid_interval(
        expected.body.not_before,
        expected.body.expires,
        consent::now()?,
    )?;
    ensure!(
        !setup
            .record
            .renewal
            .as_ref()
            .and_then(|s| s.pending.as_ref())
            .is_some_and(|p| p.approved),
        "Decision already recorded"
    );
    Ok(())
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub active: Option<Packet>,
    pub pending: Option<Transaction>,
    pub declined: Option<[String; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Packet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<String>,
    #[serde(default)]
    pub cleanup_blocked: bool,
}
impl State {
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(p) = &self.active {
            p.validate()?;
            anyhow::ensure!(p.complete(), "Active renewal incomplete");
        }
        if let Some(p) = &self.pending {
            p.packet.validate()?;
            for r in &p.baseline {
                artifact::canonical_id(r)?;
            }
            anyhow::ensure!(
                !p.installed.iter().any(|b| *b) || p.approved && p.packet.complete(),
                "Installed renewal lacks approval/finals"
            );
        }
        if let Some(p) = &self.refusal {
            p.validate()?;
            anyhow::ensure!(
                self.pending.is_none() && p.declines.iter().any(Option::is_some),
                "Refusal control state"
            );
        }
        if let Some(id) = &self.retired {
            artifact::canonical_id(id)?;
        }
        if let Some(refs) = &self.declined {
            for r in refs {
                crate::artifact::canonical_id(r)?;
            }
        }
        Ok(())
    }
}

fn change(setup: &mut Setup, f: impl FnOnce(&mut State)) -> Result<()> {
    setup.update(|r| f(r.renewal.get_or_insert_with(State::default)))
}
pub fn active(setup: &Setup) -> Result<Option<Packet>> {
    let active = setup.record.renewal.as_ref().and_then(|s| s.active.clone());
    if let Some(p) = &active {
        ensure!(
            p.body.invitation == setup.record.invitation
                && p.body.contexts == setup.record.contexts
                && p.complete(),
            "Renewal saved lineage"
        );
        p.verify(&consent::saved_peers(setup)?, None)?;
    }
    Ok(active)
}
pub fn historical_refs(setup: &Setup) -> Result<[String; 2]> {
    if let Some(p) = active(setup)? {
        return p.references();
    }
    consent::review(setup, false)?;
    let r = setup
        .record
        .consent
        .as_ref()
        .and_then(|s| s.final_artifact.as_ref())
        .context("Initial final permission missing")?;
    let raw = model::read(
        &setup.home.join("consent").join(&r.name),
        artifact::FILE_CAP,
    )?;
    ensure!(
        artifact::hex(blake3::hash(&raw).as_bytes()) == r.digest,
        "Initial permission changed"
    );
    let e = crate::consent_artifact::Envelope::decode(&raw)?;
    let blobs = e.payloads()?;
    let mut out = [String::new(), String::new()];
    for i in 0..2 {
        let v = kilogram_protocol::ordered_dialog_v2::decode(
            &blobs[i],
            crate::consent_artifact::BLOB_CAP,
        )?;
        out[i] = artifact::hex(
            &kilogram_protocol::ordered_dialog_v2::ParsedConsent2::parse(v.fields(6)?[5].bytes()?)?
                .reference(),
        );
    }
    Ok(out)
}
fn query(
    setup: &mut Setup,
    exe: &Path,
    action: &str,
    packet: Option<&Packet>,
    extra: Vec<OsString>,
    cancel: Arc<AtomicBool>,
) -> Result<Value> {
    ensure!(
        !setup.pre_spawn_cleanup_unconfirmed()
            && !setup
                .record
                .renewal
                .as_ref()
                .is_some_and(|s| s.cleanup_blocked)
            && !cancel.load(Ordering::Acquire),
        "Local maintenance unavailable/closing"
    );
    if let Some(store)=setup.account_store(){return store.continuity(&setup.record,action,packet,&extra);}
    let info = setup.record.public.as_ref().context("Saved account")?;
    let mut args: Vec<OsString> = vec![
        "ordered".into(),
        "peer-continuity".into(),
        "--state-dir".into(),
        info.state_dir.clone().into_os_string(),
        "--expect-account".into(),
        info.account_id.to_string().into(),
        "--expect-claim".into(),
        info.claim.clone().into(),
        "--expect-device".into(),
        info.device_id.to_string().into(),
        "--action".into(),
        action.into(),
    ];
    let mut file = None;
    if let Some(packet) = packet {
        let mut f = tempfile::Builder::new()
            .prefix(".renewal-control-")
            .tempfile_in(&setup.home)?;
        use std::io::Write;
        f.write_all(&packet.encode()?)?;
        f.as_file().sync_all()?;
        args.extend(["--packet-file".into(), f.path().as_os_str().to_owned()]);
        file = Some(f);
    }
    args.extend(extra);
    let result = helper::public_query(exe, &args, cancel);
    if result.as_ref().err().is_some_and(|e| {
        e.downcast_ref::<helper::HelperError>() == Some(&helper::HelperError::CleanupUnconfirmed)
    }) {
        setup.pre_spawn_cleanup_unconfirmed = true;
        change(setup, |s| s.cleanup_blocked = true)?;
        if let Some(f) = file.take() {
            let _ = f.keep();
        }
    }
    let raw = result?;
    let value = serde_json::from_slice(&raw)?;
    if let Some(f) = file {
        f.close()?;
    }
    Ok(value)
}
fn status(setup: &mut Setup, exe: &Path, cancel: Arc<AtomicBool>) -> Result<[String; 2]> {
    Ok(serde_json::from_value(
        query(setup, exe, "status", None, vec![], cancel)?["references"].clone(),
    )?)
}
pub fn history(
    setup: &mut Setup,
    exe: &Path,
    slot: u8,
    cursor: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> Result<Value> {
    consent::review(setup, false)?;
    let mut args = vec!["--slot".into(), slot.to_string().into()];
    if let Some(c) = cursor {
        args.extend(["--cursor".into(), c.into()]);
    }
    query(setup, exe, "history", None, args, cancel)
}
pub fn propose(setup: &mut Setup, exe: &Path, cancel: Arc<AtomicBool>) -> Result<()> {
    if setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .is_some_and(|p| p.packet.body.expires > consent::now().unwrap_or(u64::MAX))
    {
        return Ok(());
    }
    let refs = status(setup, exe, cancel)?;
    let previous = historical_refs(setup)?;
    if refs != previous {
        let pending = setup
            .record
            .renewal
            .as_ref()
            .and_then(|s| s.pending.as_ref())
            .context("Actual permission differs from saved transaction")?;
        let target = pending.packet.references()?;
        ensure!(
            (0..2).all(|i| refs[i] == pending.baseline[i] || refs[i] == target[i]),
            "Unknown current permission conflict"
        );
    }
    let body = Body::new(
        setup.record.invitation.clone(),
        setup.record.contexts.clone(),
        &consent::saved_peers(setup)?,
        consent::now()?,
        consent::requested_ttl()?,
    )?;
    change(setup, |s| {
        if let Some(old) = s.pending.take() {
            s.retired = Some(old.packet.body.id);
        }
        s.pending = Some(Transaction {
            packet: Packet::draft(body),
            baseline: refs,
            approved: false,
            installed: [false; 2],
        });
        s.declined = None;
        s.refusal = None;
    })
}
pub fn receive(
    setup: &mut Setup,
    exe: &Path,
    packet: Packet,
    cancel: Arc<AtomicBool>,
) -> Result<bool> {
    ensure!(
        packet.body.invitation == setup.record.invitation
            && packet.body.contexts == setup.record.contexts,
        "Renewal selected conversation"
    );
    packet.verify(&consent::saved_peers(setup)?, None)?;
    if active(setup)?.is_some_and(|p| p.body == packet.body) {
        return Ok(false);
    }
    let role = consent::role(setup)?;
    let state = setup.record.renewal.clone().unwrap_or_default();
    if state.retired.as_ref() == Some(&packet.body.id) {
        return Ok(false);
    }
    if state
        .refusal
        .as_ref()
        .is_some_and(|p| p.body == packet.body)
    {
        return Ok(false);
    }
    if packet.declines.iter().all(Option::is_none) {
        consent::valid_interval(packet.body.not_before, packet.body.expires, consent::now()?)?;
    }
    ensure!(
        state.declined.is_none(),
        "Renewal declined for this permission generation"
    );
    let mut retired = None;
    let pending = if let Some(mut pending) = state.pending {
        if pending.packet.body != packet.body {
            // Honest offline proposers may both have approved different
            // requests. Choose the same canonical ID only while this local
            // request has no peer approval/finals/install. The losing local
            // approval is NEVER transferred to the winning request.
            let collision = pending.packet.approvals[1 - role].is_none()
                && pending.packet.declines.iter().all(Option::is_none)
                && pending.packet.finals.is_none()
                && pending.installed.iter().all(|installed| !*installed)
                && packet.body.id < pending.packet.body.id;
            ensure!(
                pending.packet.body.expires <= consent::now()? || collision,
                "Another renewal is already pending"
            );
            ensure!(
                packet.approvals[role].is_none()
                    && packet.approvals[1 - role].is_some()
                    && packet.declines.iter().all(Option::is_none),
                "Replacement requires a fresh saved-peer proposal without local approval"
            );
            let actual = status(setup, exe, cancel.clone())?;
            let target = if pending.packet.finals.is_some() {
                Some(pending.packet.references()?)
            } else {
                None
            };
            ensure!(
                (0..2).all(|i| actual[i] == pending.baseline[i]
                    || target.as_ref().is_some_and(|t| t[i] == actual[i])),
                "Replaced transaction has unknown actual state"
            );
            retired = Some(pending.packet.body.id);
            Transaction {
                packet,
                baseline: actual,
                approved: false,
                installed: [false; 2],
            }
        } else {
            ensure!(
                packet.approvals[role]
                    .as_ref()
                    .is_none_or(|sig| pending.approved
                        && pending.packet.approvals[role].as_ref() == Some(sig)),
                "Remote bytes cannot supply local approval"
            );
            if !pending.packet.merge(&packet)? {
                return Ok(false);
            }
            pending
        }
    } else {
        ensure!(
            packet.approvals[role].is_none()
                && (packet.approvals[1 - role].is_some() || packet.declines[1 - role].is_some()),
            "Incoming renewal requires saved peer decision"
        );
        let actual = status(setup, exe, cancel)?;
        ensure!(
            actual == historical_refs(setup)?,
            "Renewal actual predecessor mismatch"
        );
        Transaction {
            packet,
            baseline: actual,
            approved: false,
            installed: [false; 2],
        }
    };
    if pending.packet.declines.iter().any(Option::is_some) {
        change(setup, |s| {
            if retired.is_some() {
                s.retired = retired;
            }
            s.declined = Some(pending.baseline);
            s.refusal = Some(pending.packet);
            s.pending = None;
        })?;
    } else {
        change(setup, |s| {
            if retired.is_some() {
                s.retired = retired;
            }
            s.pending = Some(pending);
        })?;
    }
    Ok(true)
}
pub fn approve(setup: &mut Setup, expected: &DecisionSubject) -> Result<()> {
    check_decision(setup, expected)?;
    let pending = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .context("No proposal to approve")?;
    consent::valid_interval(
        pending.packet.body.not_before,
        pending.packet.body.expires,
        consent::now()?,
    )?;
    change(setup, |s| {
        if let Some(p) = s.pending.as_mut() {
            p.approved = true;
        }
    })
}
pub fn decline(
    setup: &mut Setup,
    exe: &Path,
    expected: &DecisionSubject,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    check_decision(setup, expected)?;
    let pending = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.as_ref())
        .cloned()
        .context("No proposal to decline")?;
    let packet = pending.packet;
    ensure!(
        !setup
            .record
            .renewal
            .as_ref()
            .and_then(|s| s.pending.as_ref())
            .is_some_and(|p| p.approved),
        "Approval already persisted; exit is not revocation"
    );
    let result = query(
        setup,
        exe,
        "decline",
        Some(&packet),
        expected_args(&pending.baseline),
        cancel,
    )?;
    let refused: Packet = serde_json::from_value(result["packet"].clone())?;
    refused.verify(&consent::saved_peers(setup)?, None)?;
    ensure!(refused.body == packet.body, "Decline transaction changed");
    change(setup, |s| {
        s.pending = None;
        s.declined = Some(pending.baseline);
        s.refusal = Some(refused);
    })
}
pub fn reconsider(setup: &mut Setup) -> Result<()> {
    change(setup, |s| {
        if let Some(old) = s.refusal.take() {
            s.retired = Some(old.body.id);
        }
        s.declined = None;
    })
}
pub fn progress(setup: &mut Setup, exe: &Path, cancel: Arc<AtomicBool>) -> Result<bool> {
    let result = progress_inner(setup, exe, cancel);
    if result.as_ref().err().is_some_and(|e| {
        e.downcast_ref::<helper::HelperError>() == Some(&helper::HelperError::CleanupUnconfirmed)
    }) {
        setup.pre_spawn_cleanup_unconfirmed = true;
        change(setup, |s| s.cleanup_blocked = true)?;
    }
    result
}
fn expected_args(refs: &[String; 2]) -> Vec<OsString> {
    vec![
        "--expected-current".into(),
        refs[0].clone().into(),
        refs[1].clone().into(),
    ]
}
fn progress_inner(setup: &mut Setup, exe: &Path, cancel: Arc<AtomicBool>) -> Result<bool> {
    ensure!(
        !setup.pre_spawn_cleanup_unconfirmed()
            && !setup
                .record
                .renewal
                .as_ref()
                .is_some_and(|s| s.cleanup_blocked),
        "Previous helper cleanup is unconfirmed; preserve state"
    );
    let Some(mut pending) = setup
        .record
        .renewal
        .as_ref()
        .and_then(|s| s.pending.clone())
    else {
        return Ok(false);
    };
    if !pending.approved {
        return Ok(false);
    }
    let role = consent::role(setup)?;
    let mut changed = false;
    if pending.packet.approvals[role].is_none() {
        let result = query(
            setup,
            exe,
            "sign",
            Some(&pending.packet),
            expected_args(&pending.baseline),
            cancel.clone(),
        )?;
        let signed: Packet = serde_json::from_value(result["packet"].clone())?;
        pending.packet.merge(&signed)?;
        changed = true;
        change(setup, |s| s.pending = Some(pending.clone()))?;
    }
    ensure!(
        pending.packet.approvals[role]
            .as_ref()
            .is_some_and(|d| d.previous == pending.baseline),
        "Local approval predecessor binding"
    );
    if role == 0 && pending.packet.proposals.is_none() {
        pending.packet.proposals = Some(consent::renewal_parts(
            setup,
            exe,
            pending.packet.body.not_before,
            pending.packet.body.expires - pending.packet.body.not_before,
            None,
            cancel.clone(),
        )?);
        changed = true;
    }
    if role == 1
        && pending.packet.approvals[0].is_some()
        && pending.packet.proposals.is_some()
        && pending.packet.finals.is_none()
    {
        pending.packet.finals = Some(consent::renewal_parts(
            setup,
            exe,
            pending.packet.body.not_before,
            pending.packet.body.expires - pending.packet.body.not_before,
            pending.packet.proposals.as_ref(),
            cancel.clone(),
        )?);
        changed = true;
    }
    pending
        .packet
        .verify(&consent::saved_peers(setup)?, Some(consent::now()?))?;
    change(setup, |s| s.pending = Some(pending.clone()))?; // accepted bytes BEFORE either slot commit
    if pending.packet.complete() {
        let actual = status(setup, exe, cancel.clone())?;
        let target = pending.packet.references()?;
        ensure!(
            (0..2).all(|i| actual[i] == pending.baseline[i] || actual[i] == target[i]),
            "Pending renewal actual state conflicts"
        );
        pending.installed = std::array::from_fn(|i| actual[i] == target[i]);
        change(setup, |s| s.pending = Some(pending.clone()))?;
        let result = query(setup, exe, "install", Some(&pending.packet), vec![], cancel)?;
        ensure!(
            result["references"] == json!(pending.packet.references()?)
                && result["installed"] == json!([true, true]),
            "Both actual installs required"
        );
        change(setup, |s| {
            s.active = Some(pending.packet);
            s.pending = None;
            s.declined = None;
            s.refusal = None;
        })?;
        return Ok(true);
    }
    Ok(changed)
}
pub fn ensure_active(setup: &mut Setup, exe: &Path, cancel: Arc<AtomicBool>) -> Result<()> {
    let packet = active(setup)?.context("No active renewal")?;
    let result = query(setup, exe, "install", Some(&packet), vec![], cancel)?;
    ensure!(
        result["references"] == json!(packet.references()?)
            && result["installed"] == json!([true, true]),
        "Current permissions not installed"
    );
    Ok(())
}
pub fn outgoing(setup: &Setup) -> Option<Packet> {
    let state = setup.record.renewal.as_ref()?;
    state
        .pending
        .as_ref()
        .filter(|p| p.packet.approvals.iter().any(Option::is_some))
        .map(|p| p.packet.clone())
        .or_else(|| state.refusal.clone())
        .or_else(|| state.active.clone())
}
