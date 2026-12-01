//! Actual repository commits/reopen and real Root/device signatures. No sockets.
use super::*;
use kilogram_first_dialog::renewal_wire::{Body, Packet};
use kilogram_state::StateDirectoryLock;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;
#[allow(dead_code)]
mod support {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/kilogram-protocol/tests/support/ordered_dialog_v2.rs"
    ));
    pub fn revoked(actor: &Actors, role: usize) -> TestResult<Vec<u8>> {
        #[derive(Serialize)]
        struct Content {
            version: u8,
            account_id: AccountId,
            device_id: DeviceId,
            authority_sequence: u64,
        }
        let account = actor.credentials[role].certificate().account_id();
        let raw = signed(
            Content {
                version: 1,
                account_id: account,
                device_id: actor.devices[role].device_id(),
                authority_sequence: 3,
            },
            &actor.roots[role],
            b"kilogram:device-revocation-signature:v1\0",
        )?;
        let rev = DeviceRevocation::decode_and_verify(&raw)?;
        signed(
            AuthorityContent {
                version: 1,
                account_id: account,
                revision: 3,
                revocations: vec![rev],
            },
            &actor.roots[role],
            b"kilogram:account-authority-snapshot-signature:v1\0",
        )
    }
}
struct Fixture {
    path: PathBuf,
    actors: [support::Actors; 2],
}
impl Fixture {
    fn new() -> Result<(Self, db::RuntimeRepository)> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.tmp/usable-peer-chat/everyday-native-fixtures");
        std::fs::create_dir_all(&base)?;
        let path = tempfile::Builder::new()
            .prefix("repo-")
            .tempdir_in(base)?
            .keep();
        let contexts = [
            wire::hash(b"continuity-C0", path.to_string_lossy().as_bytes()),
            wire::hash(b"continuity-C1", path.to_string_lossy().as_bytes()),
        ];
        let actors = [
            support::Actors::new(contexts[0]).map_err(|e| anyhow::anyhow!(e.to_string()))?,
            support::Actors::new(contexts[1]).map_err(|e| anyhow::anyhow!(e.to_string()))?,
        ];
        let peer = &actors[0].credentials[0];
        let mut repo = db::RuntimeRepository::create(
            StateDirectoryLock::acquire(&path)?,
            db::CreationClaim {
                account: *peer.certificate().account_id().as_bytes(),
                claim: [19; 32],
                signing_secret: Zeroizing::new(actors[0].devices[0].secret_bytes()),
                encryption_secret: Zeroizing::new([31; 32]),
                contexts,
            },
            db::RuntimeEnrollment {
                device: *peer.certificate().device_id().as_bytes(),
                certificate: peer.certificate().encode()?,
                authority: peer.authority().encode()?,
                authority_revision: peer.authority().revision(),
            },
            db::Config::default(),
        )?;
        let wall = now()?;
        for actor in &actors {
            let body = kilogram_first_dialog::renewal_wire::consent_body(
                actor.c,
                &actor.credentials,
                wall - 20,
                wall - 1,
            );
            let bytes = wire::signing_bytes(wire::CONSENT, &body, 4096)?;
            let consent = wire::encode(
                &a([
                    body,
                    b(actor.roots[0].sign(&bytes)),
                    b(actor.roots[1].sign(&bytes)),
                ]),
                4096,
            )?;
            let raw = wire::encode(
                &a([
                    u(2),
                    b(actor.c),
                    b(actor.credentials[0].raw()),
                    b(actor.credentials[1].raw()),
                    b(&actor.membership),
                    b(consent),
                ]),
                16 * 1024,
            )?;
            super::super::admin::install(&mut repo, &raw)?;
        }
        Ok((Self { path, actors }, repo))
    }
    fn open(&self) -> Result<db::RuntimeRepository> {
        Ok(db::RuntimeRepository::open(
            StateDirectoryLock::acquire(&self.path)?,
            db::ExpectedOwner {
                account: *self.actors[0].credentials[0]
                    .certificate()
                    .account_id()
                    .as_bytes(),
                claim: [19; 32],
            },
            db::Config::default(),
        )?)
    }
    fn device(&self) -> [u8; 32] {
        *self.actors[0].devices[0].device_id().as_bytes()
    }
    fn packet(&self, repo: &mut db::RuntimeRepository, ttl: u64) -> Result<Packet> {
        let refs = execute(repo, self.device(), "status", None, 0, None, 8)?["references"].clone();
        let previous: [String; 2] = serde_json::from_value(refs)?;
        let body = Body::new(
            "11".repeat(32),
            self.actors.each_ref().map(|a| hex(&a.c)),
            &self.actors[0].credentials,
            now()?,
            ttl,
        )?;
        let mut packet = Packet::draft(body);
        packet.approve(&self.actors[0].devices[0], previous.clone())?;
        packet.approve(&self.actors[0].devices[1], previous)?;
        let mut proposals = [String::new(), String::new()];
        let mut finals = proposals.clone();
        for slot in 0..2 {
            let actor = &self.actors[slot];
            let body = kilogram_first_dialog::renewal_wire::consent_body(
                actor.c,
                &actor.credentials,
                packet.body.not_before,
                packet.body.expires,
            );
            let signature = actor.roots[0].sign(&wire::signing_bytes(wire::CONSENT, &body, 4096)?);
            let witness = a([
                b(wire::FRESH_PROPOSAL_TAG2),
                a(actor
                    .credentials
                    .each_ref()
                    .map(|p| b(wire::hash(b"", p.raw())))),
                b(wire::hash(b"", &actor.membership)),
                body.clone(),
                b(signature),
            ]);
            let seal = actor.roots[0].sign(&wire::signing_bytes(wire::CONSENT, &witness, 4096)?);
            proposals[slot] = hex(&wire::encode(
                &a([
                    b(wire::FRESH_PROPOSAL_TAG2),
                    b(actor.credentials[0].raw()),
                    b(actor.credentials[1].raw()),
                    b(&actor.membership),
                    body.clone(),
                    b(signature),
                    b(seal),
                ]),
                16 * 1024,
            )?);
            let consent = wire::encode(
                &a([
                    body.clone(),
                    b(signature),
                    b(actor.roots[1].sign(&wire::signing_bytes(wire::CONSENT, &body, 4096)?)),
                ]),
                4096,
            )?;
            finals[slot] = hex(&wire::encode(
                &a([
                    u(2),
                    b(actor.c),
                    b(actor.credentials[0].raw()),
                    b(actor.credentials[1].raw()),
                    b(&actor.membership),
                    b(consent),
                ]),
                16 * 1024,
            )?);
        }
        packet.proposals = Some(proposals);
        packet.finals = Some(finals);
        packet.verify(&self.actors[0].credentials, Some(now()?))?;
        Ok(packet)
    }
}
#[test]
fn continuity_actual_partial_install_reopen_idempotency_and_three_renewals() -> Result<()> {
    let (f, mut repo) = Fixture::new()?;
    let packet = f.packet(&mut repo, 600)?;
    let expected = packet.references()?;
    let old = packet.approvals[0]
        .as_ref()
        .context("Own approval")?
        .previous
        .clone();
    let baseline = repo.snapshot(0)?.head;
    let failed = checked(
        &mut repo,
        f.device(),
        "install",
        Some(packet.clone()),
        0,
        None,
        8,
        None,
        now()?,
        &mut |slot| {
            ensure!(
                slot != 0,
                "synthetic lost reply after actual first durable slot"
            );
            Ok(())
        },
    );
    ensure!(failed.is_err());
    drop(repo);
    repo = f.open()?;
    let actual = execute(&mut repo, f.device(), "status", None, 0, None, 8)?;
    ensure!(
        actual["references"] == json!([expected[0], old[1]]),
        "Actual partial durable state"
    );
    let result = execute(
        &mut repo,
        f.device(),
        "install",
        Some(packet.clone()),
        0,
        None,
        8,
    )?;
    ensure!(result["references"] == json!(expected));
    let generation = repo.generation();
    execute(
        &mut repo,
        f.device(),
        "install",
        Some(packet.clone()),
        0,
        None,
        8,
    )?;
    ensure!(
        repo.generation() == generation,
        "Lost-reply retry wrote again"
    );
    for ttl in [601, 602] {
        let p = f.packet(&mut repo, ttl)?;
        execute(&mut repo, f.device(), "install", Some(p), 0, None, 8)?;
    }
    let final_head = repo.snapshot(0)?.head;
    let mut before = serde_json::to_value(baseline)?;
    let mut after = serde_json::to_value(final_head)?;
    before.as_object_mut().context("Head")?.remove("generation");
    after.as_object_mut().context("Head")?.remove("generation");
    ensure!(before == after, "Renewal changed native/history lineage");
    let generation = repo.generation();
    ensure!(execute(&mut repo, f.device(), "install", Some(packet), 0, None, 8).is_err());
    ensure!(
        repo.generation() == generation,
        "Superseded replay mutated state"
    );
    println!(
        "CONTINUITY actual_slot0_commit_reopened=true exact_predecessor_rollforward=true repeated_reply_no_commit=true successive_renewals=3 native_head_preserved=true superseded_refused=true"
    );
    Ok(())
}
#[test]
fn continuity_wrong_bindings_signatures_current_ref_and_clock_fail_before_commit() -> Result<()> {
    let (f, mut repo) = Fixture::new()?;
    let packet = f.packet(&mut repo, 600)?;
    let generation = repo.generation();
    ensure!(execute(&mut repo, [3; 32], "sign", Some(packet.clone()), 0, None, 8).is_err());
    let mut broken = packet.clone();
    broken.approvals[0].as_mut().context("Approval")?.signature = "00".repeat(64);
    ensure!(execute(&mut repo, f.device(), "install", Some(broken), 0, None, 8).is_err());
    let mut broken = packet.clone();
    let raw = kilogram_first_dialog::renewal_wire::public_payload(
        &broken.finals.as_ref().context("Finals")?[0],
    )?;
    let value = wire::decode(&raw, 16 * 1024)?;
    let fields = value.fields(6)?;
    let signed = wire::decode(fields[5].bytes()?, 4096)?;
    let s = signed.fields(3)?;
    let corrupted = wire::encode(&a([s[0].clone(), s[1].clone(), b([0; 64])]), 4096)?;
    broken.finals.as_mut().context("Finals")?[0] = hex(&wire::encode(
        &a([
            fields[0].clone(),
            fields[1].clone(),
            fields[2].clone(),
            fields[3].clone(),
            fields[4].clone(),
            b(corrupted),
        ]),
        16 * 1024,
    )?);
    ensure!(execute(&mut repo, f.device(), "install", Some(broken), 0, None, 8).is_err());
    let mut wrong = packet.clone();
    let mut previous = packet.approvals[0]
        .as_ref()
        .context("Approval")?
        .previous
        .clone();
    previous[1] = "01".repeat(32);
    wrong.approvals = [None, None];
    for d in &f.actors[0].devices {
        wrong.approve(d, previous.clone())?;
    }
    ensure!(execute(&mut repo, f.device(), "install", Some(wrong), 0, None, 8).is_err());
    let mut wrong = packet.clone();
    wrong.body.contexts[0] = "01".repeat(32);
    let previous = packet.approvals[0]
        .as_ref()
        .context("Approval")?
        .previous
        .clone();
    wrong.approvals = [None, None];
    for d in &f.actors[0].devices {
        wrong.approve(d, previous.clone())?;
    }
    ensure!(execute(&mut repo, f.device(), "install", Some(wrong), 0, None, 8).is_err());
    ensure!(
        repo.generation() == generation,
        "Invalid transaction wrote a slot"
    );
    execute(&mut repo, f.device(), "install", Some(packet), 0, None, 8)?;
    let fresh = f.packet(&mut repo, 601)?;
    let generation = repo.generation();
    let rollback = repo.profile()?.wall_high_water - 1;
    ensure!(
        checked(
            &mut repo,
            f.device(),
            "install",
            Some(fresh),
            0,
            None,
            8,
            None,
            rollback,
            &mut |_| Ok(())
        )
        .is_err()
    );
    ensure!(repo.generation() == generation, "Rollback wrote a slot");
    Ok(())
}
#[test]
fn continuity_current_revocation_refuses_new_approval_and_install() -> Result<()> {
    let (f, mut repo) = Fixture::new()?;
    let packet = f.packet(&mut repo, 600)?;
    let raw = support::revoked(&f.actors[0], 1).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let p = repo.profile()?;
    repo.commit(
        repo.generation(),
        shared_admin::random()?,
        db::RuntimeOperation::PinAuthority {
            account: *f.actors[0].credentials[1]
                .certificate()
                .account_id()
                .as_bytes(),
            revision: 3,
            raw,
            expected_policy: p.policy_generation,
        },
        &mut || Ok(()),
    )?;
    let generation = repo.generation();
    ensure!(
        execute(
            &mut repo,
            f.device(),
            "sign",
            Some(packet.clone()),
            0,
            None,
            8
        )
        .is_err()
    );
    ensure!(execute(&mut repo, f.device(), "install", Some(packet), 0, None, 8).is_err());
    ensure!(repo.generation() == generation);
    Ok(())
}

#[test]
fn continuity_two_devices_with_different_actual_predecessors_approve_one_target() -> Result<()> {
    let (f, mut left) = Fixture::new()?;
    let path = f.path.join("peer-repository");
    let peer = &f.actors[0].credentials[1];
    let mut right = db::RuntimeRepository::create(
        StateDirectoryLock::acquire(&path)?,
        db::CreationClaim {
            account: *peer.certificate().account_id().as_bytes(),
            claim: [19; 32],
            signing_secret: Zeroizing::new(f.actors[0].devices[1].secret_bytes()),
            encryption_secret: Zeroizing::new([32; 32]),
            contexts: f.actors.each_ref().map(|a| a.c),
        },
        db::RuntimeEnrollment {
            device: *peer.certificate().device_id().as_bytes(),
            certificate: peer.certificate().encode()?,
            authority: peer.authority().encode()?,
            authority_revision: peer.authority().revision(),
        },
        db::Config::default(),
    )?;
    for slot in 0..2 {
        let s = left.snapshot(slot)?;
        let raw = wire::encode(
            &a([
                u(2),
                b(f.actors[usize::from(slot)].c),
                b(&s.spec.credentials[0]),
                b(&s.spec.credentials[1]),
                b(&s.spec.membership),
                b(&s.spec.consent),
            ]),
            16 * 1024,
        )?;
        super::super::admin::install(&mut right, &raw)?;
    }
    let device = *f.actors[0].devices[1].device_id().as_bytes();
    let first = f.packet(&mut left, 600)?;
    execute(&mut right, device, "install", Some(first), 0, None, 8)?;
    let old: [String; 2] = serde_json::from_value(
        execute(&mut left, f.device(), "status", None, 0, None, 8)?["references"].clone(),
    )?;
    let newer: [String; 2] = serde_json::from_value(
        execute(&mut right, device, "status", None, 0, None, 8)?["references"].clone(),
    )?;
    ensure!(old != newer, "Fixture must have actual asymmetric commits");
    let mut fresh = f.packet(&mut left, 601)?;
    fresh.approvals = [None, None];
    let generation = left.generation();
    ensure!(
        execute_bound(
            &mut left,
            f.device(),
            "sign",
            Some(fresh.clone()),
            0,
            None,
            8,
            Some(newer.clone())
        )
        .is_err()
    );
    ensure!(
        left.generation() == generation,
        "Stale local approval binding mutated state"
    );
    let l = execute_bound(
        &mut left,
        f.device(),
        "sign",
        Some(fresh.clone()),
        0,
        None,
        8,
        Some(old.clone()),
    )?;
    let r = execute_bound(
        &mut right,
        device,
        "sign",
        Some(fresh.clone()),
        0,
        None,
        8,
        Some(newer.clone()),
    )?;
    fresh.merge(&serde_json::from_value(l["packet"].clone())?)?;
    fresh.merge(&serde_json::from_value(r["packet"].clone())?)?;
    ensure!(fresh.approvals[0].as_ref().context("A")?.previous == old);
    ensure!(fresh.approvals[1].as_ref().context("B")?.previous == newer);
    let target = fresh.references()?;
    for (repo, dev) in [(&mut left, f.device()), (&mut right, device)] {
        let installed = execute(repo, dev, "install", Some(fresh.clone()), 0, None, 8)?;
        ensure!(installed["references"] == json!(target));
    }
    println!(
        "CONTINUITY actual_two_repositories=true different_predecessors=true own_device_receipts=true common_target=true stale_local_binding_refused=true"
    );
    Ok(())
}
