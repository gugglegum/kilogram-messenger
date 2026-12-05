//! Production stdin ingress, displayed prompts and locked state dispatcher, with
//! actual saved profiles, peer signatures, repositories and signing helpers.
use super::*;
use kilogram_first_dialog::{
    consent_artifact,
    renewal_wire::{Body, Packet},
};
use kilogram_identity::DeviceIdentity;
use kilogram_state::{StateDirectoryLock, indexed_dialog as db};
use std::fs;

#[test]
fn contact_flow_initial_retirement_cannot_consume_a_real_renewal_subject() -> Result<()> {
    let [own, _peer] = pair()?;
    let (ui, ingress) = Ui::channel(true);
    let local = local(own, &ui)?;
    let (packet, baseline) = {
        let locked = local.lock().map_err(|_| anyhow::anyhow!("Fixture"))?;
        let setup = locked.setup.as_ref().context("Setup")?;
        (draft(setup, "81", 600)?, actual(setup)?)
    };
    seed(&local, packet.clone(), baseline.0.clone())?;
    display(&local, &ui)?;
    let ticket = ui.prompts.offer().context("Actual renewal subject")?;
    ensure!(matches!(&ticket.subject, decision::Subject::Renewal(_)));
    for _ in 0..3 {
        ensure!(!ui.prompts.retire_initial(&ticket)?);
        ensure!(ui.prompts.offer().as_ref().is_some_and(|t| Arc::ptr_eq(t,&ticket)));
    }
    ingress.line("/help".into())?;
    ingress.line("/status".into())?;
    ensure!(ui.input.lock().map_err(|_|anyhow::anyhow!("Input"))?.try_recv().is_err());
    unapproved(&local, &packet.body.id, &baseline)?;
    println!("CONTACT_FLOW_RENEWAL_PRESERVED actual_saved_profile_signatures=true no_approval_or_install=true readonly_inputs=true");
    Ok(())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn image(name: &str) -> PathBuf {
    std::env::var_os("KILOGRAM_CS_TEST_IMAGE_ROOT").map(PathBuf::from)
        .unwrap_or_else(||root().join(".tmp/usable-peer-chat/manual-kit-pc/app")).join(name)
}
fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}
fn repository(setup: &Setup) -> Result<db::RuntimeRepository> {
    let info = setup.record.public.as_ref().context("Fixture ready")?;
    Ok(db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&info.state_dir)?,
        db::ExpectedOwner {
            account: *info.account_id.as_bytes(),
            claim: kilogram_bootstrap_contract::parse_ordered2_id(&info.claim)?,
        },
        db::Config::default(),
    )?)
}
fn actual(setup: &Setup) -> Result<([String; 2], u64)> {
    let mut repo = repository(setup)?;
    let refs = [0, 1].map(|slot| -> Result<String> {
        Ok(kilogram_protocol::ordered_dialog_v2::ParsedConsent2::parse(
            &repo.snapshot(slot)?.spec.consent,
        )?
        .reference()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
    });
    let [a, b] = refs;
    Ok(([a?, b?], repo.generation()))
}
fn envelope(setup: &Setup) -> Result<consent_artifact::Envelope> {
    consent_artifact::Envelope::decode(&model::read(&consent::export(setup)?, artifact::FILE_CAP)?)
}
fn bootstrap(setup: &mut Setup) -> Result<()> {
    let out = helper::run(
        &image("kilogram-bootstrap.exe"),
        &setup.record.workspace,
        &setup.record.contexts,
        cancel(),
    )?;
    setup.accept(out, &setup.record.local_id.clone())?;
    setup.acknowledge(true)
}
fn pair() -> Result<[Setup; 2]> {
    let parent = root().join(".tmp/usable-peer-chat/everyday-decision-fixtures");
    fs::create_dir_all(&parent)?;
    let base = tempfile::Builder::new()
        .prefix("ingress-")
        .tempdir_in(parent)?
        .keep();
    let mut a = Setup::begin(&base.join("A"), None)?;
    bootstrap(&mut a)?;
    let invite = Artifact::decode(&model::read(&a.export()?, artifact::FILE_CAP)?)?;
    let mut b = Setup::begin(&base.join("B"), Some(invite))?;
    bootstrap(&mut b)?;
    a.select_reply(
        Artifact::decode(&model::read(&b.export()?, artifact::FILE_CAP)?)?,
        true,
    )?;
    let mut nodes = [a, b];
    let proposer = consent::role(&nodes[0])?;
    let signer = 1 - proposer;
    consent::execute(
        &mut nodes[proposer],
        &image("kilogram-peer.exe"),
        consent::Action::Propose,
        cancel(),
    )?;
    let proposal = envelope(&nodes[proposer])?;
    consent::select(&mut nodes[signer], &proposal)?;
    consent::execute(
        &mut nodes[signer],
        &image("kilogram-peer.exe"),
        consent::Action::Cosign,
        cancel(),
    )?;
    let final_packet = envelope(&nodes[signer])?;
    consent::select(&mut nodes[proposer], &final_packet)?;
    for node in &mut nodes {
        consent::execute(
            node,
            &image("kilogram-peer.exe"),
            consent::Action::Import,
            cancel(),
        )?;
    }
    Ok(nodes)
}
fn local(setup: Setup, ui: &Ui) -> Result<Arc<Mutex<Local>>> {
    let public = Artifact::decode(&model::read(&setup.export()?, artifact::FILE_CAP)?)?;
    Ok(Arc::new(Mutex::new(Local {
        _ownership: setup.retain_ownership(),
        home: setup.home.clone(),
        setup: Some(setup),
        state: PeerNetwork {
            version: 2,
            initiator: false,
            token: "34".repeat(32),
            relay: "https://relay.example/".into(),
            peer: None,
            peer_address: None,
            diagnostic_relay_only: false,
        },
        legacy_key:Some(Zeroizing::new("12".repeat(32))),
        account_store:None,
        account_approved:None,
        public: Public {
            artifact: public,
            consent: None,
            locators: None,
            address: None,
            renewal: None,
            scoped: None,
        },
        changes: Arc::new(tokio::sync::Notify::new()),
        ui: ui.clone(),
        ready: true,
        chat_started: false,
        incoming: None,
        peer_identity: None,
        approval: None,
        incoming_renewal: None,
        renew_requested: false,
    })))
}
// Only fixture construction writes synthetic UNAPPROVED local control state.
// It uses real identities/baselines and keeps record+disk equal. All decisions,
// incoming transitions and signatures below go through the production path.
fn seed(l: &Arc<Mutex<Local>>, packet: Packet, baseline: [String; 2]) -> Result<()> {
    let mut l = l
        .lock()
        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
    let s = l.setup.as_mut().context("Fixture state")?;
    ensure!(
        serde_json::from_slice::<model::Record>(&fs::read(s.home.join("setup.json"))?)? == s.record
    );
    let mut next = s.record.clone();
    next.renewal = Some(renewal::State {
        pending: Some(renewal::Transaction {
            packet,
            baseline,
            approved: false,
            installed: [false; 2],
        }),
        ..Default::default()
    });
    fs::write(s.home.join("setup.json"), serde_json::to_vec_pretty(&next)?)?;
    s.record = next;
    l.incoming_renewal = None;
    l.public.renewal = None;
    Ok(())
}
fn dispatch(l: &Arc<Mutex<Local>>, ui: &Ui, input: Option<&decision::Input>) -> Result<Report> {
    let mut state = l
        .lock()
        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
    step_locked(&mut state, ui, input, false, &image("kilogram-peer.exe"))
}
fn display(l: &Arc<Mutex<Local>>, ui: &Ui) -> Result<()> {
    let report = dispatch(l, ui, None)?;
    show_prompt(
        l,
        ui,
        report.prompt.as_ref().context("Fixture pending prompt")?,
        &mut String::new(),
    )
}
fn take(ui: &Ui) -> Result<decision::Input> {
    ui.input
        .lock()
        .map_err(|_| anyhow::anyhow!("Fixture input lock poisoned"))?
        .try_recv()
        .context("Queued production input")
}
fn unapproved(l: &Arc<Mutex<Local>>, id: &str, baseline: &([String; 2], u64)) -> Result<()> {
    let l = l
        .lock()
        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
    let s = l.setup.as_ref().context("Fixture state")?;
    let p = s
        .record
        .renewal
        .as_ref()
        .context("Fixture state")?
        .pending
        .as_ref()
        .context("Pending remains")?;
    let role = consent::role(s)?;
    ensure!(
        p.packet.body.id == id
            && !p.approved
            && p.packet.approvals[role].is_none()
            && p.packet.declines[role].is_none()
            && p.packet.proposals.is_none()
            && p.packet.finals.is_none()
            && p.installed == [false; 2],
        "Old decision must not authorize replacement"
    );
    ensure!(
        &actual(s)? == baseline,
        "No permission/repository commit before fresh decision"
    );
    Ok(())
}
fn draft(setup: &Setup, id: &str, ttl: u64) -> Result<Packet> {
    let mut body = Body::new(
        setup.record.invitation.clone(),
        setup.record.contexts.clone(),
        &consent::saved_peers(setup)?,
        consent::now()?,
        ttl,
    )?;
    body.id = id.repeat(32);
    Ok(Packet::draft(body))
}

#[test]
fn continuity_decision_ingress_dispatcher_replacements_require_fresh_action() -> Result<()> {
    let [own, peer] = pair()?;
    let (ui, ingress) = Ui::channel(true);
    let l = local(own, &ui)?;
    let mut repo = repository(&peer)?;
    let peer_identity = DeviceIdentity::from_secret_bytes(*repo.owner_material()?.signing);
    drop(repo);
    for expired in [false, true] {
        for acquired in [false, true] {
            for command in ["/renew-accept", "/renew-decline"] {
                let _scope = decision::Scope::new(ui.prompts.clone());
                let (x, baseline) = {
                    let l = l
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
                    let s = l.setup.as_ref().context("Fixture state")?;
                    (draft(s, "80", if expired { 2 } else { 600 })?, actual(s)?)
                };
                seed(&l, x.clone(), baseline.0.clone())?;
                display(&l, &ui)?;
                ingress.line(command.into())?;
                ingress.line("/status".into())?;
                ingress.line("/help".into())?;
                let acquired_input = if acquired { Some(take(&ui)?) } else { None };
                if expired {
                    while consent::now()? < x.body.expires {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                let mut y = {
                    let l = l
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
                    draft(
                        l.setup.as_ref().context("Fixture state")?,
                        if expired { "ff" } else { "10" },
                        600,
                    )?
                };
                y.approve(&peer_identity, actual(&peer)?.0)?;
                y.verify(&consent::saved_peers(&peer)?, None)?;
                let winner = y.body.id.clone();
                l.lock()
                    .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?
                    .incoming_renewal = Some(y);
                let report = if let Some(input) = acquired_input {
                    dispatch(&l, &ui, Some(&input))?
                } else {
                    let replaced = dispatch(&l, &ui, None)?;
                    ensure!(replaced.replaced);
                    display(&l, &ui)?; // Y is even published before old queued X is read.
                    ingress.line("/help".into())?;
                    ingress.line("/status".into())?;
                    dispatch(&l, &ui, Some(&take(&ui)?))?
                };
                ensure!(
                    report
                        .error
                        .as_ref()
                        .is_some_and(|e| e.contains("fresh confirmation")),
                    "Stale action must be refused: {:?}",
                    report.error
                );
                unapproved(&l, &winner, &baseline)?;
                // A distinct action following the actually emitted Y prompt is allowed.
                display(&l, &ui)?;
                ingress.line(command.into())?;
                ingress.line("/status".into())?;
                ingress.line("/help".into())?;
                let fresh = take(&ui)?;
                let accepted = dispatch(&l, &ui, Some(&fresh))?;
                ensure!(
                    accepted.error.is_none(),
                    "Fresh action: {:?}",
                    accepted.error
                );
                let l = l
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
                let s = l.setup.as_ref().context("Fixture state")?;
                let state = s.record.renewal.as_ref().context("Fixture state")?;
                let role = consent::role(s)?;
                if command == "/renew-accept" {
                    let p = state.pending.as_ref().context("Approved pending")?;
                    ensure!(
                        p.packet.body.id == winner
                            && p.approved
                            && p.packet.approvals[role].is_some()
                            && p.installed == [false; 2]
                    );
                } else {
                    ensure!(
                        state.pending.is_none()
                            && state
                                .refusal
                                .as_ref()
                                .is_some_and(|p| p.body.id == winner && p.declines[role].is_some())
                    );
                }
                ensure!(actual(s)? == baseline);
                println!(
                    "CONTINUITY_DECISION_PASS expired={expired} acquired_before_incoming={acquired} command={command} old_refused=true fresh_signed=true repository_unchanged=true"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn continuity_decision_ingress_generation_cancel_reopen_and_same_subject() -> Result<()> {
    let [own, peer] = pair()?;
    let (ui, ingress) = Ui::channel(true);
    let l = local(own, &ui)?;
    let (x, baseline) = {
        let l = l
            .lock()
            .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
        let s = l.setup.as_ref().context("Fixture state")?;
        (draft(s, "80", 600)?, actual(s)?)
    };
    seed(&l, x.clone(), baseline.0.clone())?;
    // The state API also refuses the same body/baseline in another profile.
    let subject = {
        let l = l
            .lock()
            .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
        renewal::decision_subject(l.setup.as_ref().context("Fixture state")?)?
    };
    let (other_ui, _other_ingress) = Ui::channel(true);
    let other = local(peer, &other_ui)?;
    let peer_baseline = actual(
        other
            .lock()
            .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?
            .setup
            .as_ref()
            .context("Fixture state")?,
    )?;
    ensure!(
        peer_baseline.0 == baseline.0,
        "Same body and baseline; only the profile differs"
    );
    seed(&other, x.clone(), peer_baseline.0.clone())?;
    ensure!(
        renewal::approve(
            other
                .lock()
                .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?
                .setup
                .as_mut()
                .context("Fixture state")?,
            &subject
        )
        .is_err()
    );
    unapproved(&other, &x.body.id, &peer_baseline)?;
    let scope = decision::Scope::new(ui.prompts.clone());
    display(&l, &ui)?;
    ingress.line("/renew-accept".into())?;
    let aba = take(&ui)?;
    // Same exact body/profile after cancel/re-entry still has a NEW display generation.
    drop(scope);
    let _next = decision::Scope::new(ui.prompts.clone());
    display(&l, &ui)?;
    ensure!(dispatch(&l, &ui, Some(&aba))?.error.is_some());
    unapproved(&l, &x.body.id, &baseline)?;
    // Bytes ingressed while publishing must not wait and acquire the new prompt.
    ui.prompts.clear();
    let subject = {
        let l = l
            .lock()
            .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
        renewal::decision_subject(l.setup.as_ref().context("Fixture state")?)?
    };
    ui.prompts
        .publish(subject, || ingress.line("/renew-accept".into()).is_ok())?;
    ensure!(dispatch(&l, &ui, Some(&take(&ui)?))?.error.is_some());
    unapproved(&l, &x.body.id, &baseline)?;
    ingress.line("/renew-accept".into())?;
    let old_process = take(&ui)?;
    let home = l
        .lock()
        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?
        .home
        .clone();
    drop(l);
    drop(_next);
    drop(ingress);
    let (ui, ingress) = Ui::channel(true);
    let l = local(Setup::open(&home)?, &ui)?;
    let _scope = decision::Scope::new(ui.prompts.clone());
    display(&l, &ui)?;
    ensure!(dispatch(&l, &ui, Some(&old_process))?.error.is_some());
    unapproved(&l, &x.body.id, &baseline)?;
    ingress.line("/renew-accept".into())?;
    let stopped = take(&ui)?;
    ingress.close();
    ensure!(dispatch(&l, &ui, Some(&stopped))?.error.is_some());
    unapproved(&l, &x.body.id, &baseline)?;
    let home = l
        .lock()
        .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?
        .home
        .clone();
    drop(l);
    drop(_scope);
    // Normal same-subject positive persists exactly this approval and real leg.
    let (ui, ingress) = Ui::channel(true);
    let l = local(Setup::open(&home)?, &ui)?;
    let _scope = decision::Scope::new(ui.prompts.clone());
    display(&l, &ui)?;
    ingress.line("/renew-accept".into())?;
    let accepted = dispatch(&l, &ui, Some(&take(&ui)?))?;
    ensure!(accepted.error.is_none(), "{:?}", accepted.error);
    let saved = {
        let l = l
            .lock()
            .map_err(|_| anyhow::anyhow!("Fixture lock poisoned"))?;
        let s = l.setup.as_ref().context("Fixture state")?;
        let p = s
            .record
            .renewal
            .as_ref()
            .context("Fixture state")?
            .pending
            .as_ref()
            .context("Fixture state")?;
        ensure!(
            p.approved
                && p.packet.body == x.body
                && p.packet.approvals[consent::role(s)?].is_some()
        );
        p.clone()
    };
    drop(l);
    drop(_scope);
    let reopened = Setup::open(&home)?;
    ensure!(
        reopened
            .record
            .renewal
            .as_ref()
            .context("Fixture state")?
            .pending
            .as_ref()
            == Some(&saved),
        "Previously persisted exact approval survives reopen without another action"
    );
    println!(
        "CONTINUITY_DECISION_GENERATION_PASS wrong_profile=true aba=true during_emit=true reopened=true cancelled=true same_proposal_signed=true persisted_exact_approval=true"
    );
    Ok(())
}
