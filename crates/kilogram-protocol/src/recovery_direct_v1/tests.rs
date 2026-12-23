use super::*;
use kilogram_identity::{
    AccountRootState, DeviceCapability, DeviceEncryptionIdentity, ScopedAuthorityNonce,
};

#[test]
fn recovery_direct_fresh_session_preserves_intent_and_separates_renewal()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let roots = tempfile::tempdir()?;
    let a = AccountRootState::create(&roots.path().join("a"))?;
    let b = AccountRootState::create(&roots.path().join("b"))?;
    let [a_local, b_local, old_a, old_b, restored_a] = [
        DeviceIdentity::generate()?,
        DeviceIdentity::generate()?,
        DeviceIdentity::generate()?,
        DeviceIdentity::generate()?,
        DeviceIdentity::generate()?,
    ];
    let a_cert = a.issue_device_certificate(
        a_local.device_id(),
        DeviceEncryptionIdentity::generate()?.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    let b_cert = b.issue_device_certificate(
        b_local.device_id(),
        DeviceEncryptionIdentity::generate()?.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    let a_nonce = ScopedAuthorityNonce::generate()?;
    let b_nonce = ScopedAuthorityNonce::generate()?;
    let scope = ScopedIdentityScope {
        purpose: ScopedPurpose::Direct,
        id: [15; 32],
        incarnation: [16; 32],
    };
    let a_old = a.prepare_scoped_grant(
        &a_cert,
        scope,
        &a_nonce,
        1,
        Some((
            old_a.device_id(),
            DeviceEncryptionIdentity::generate()?.public_key(),
        )),
    )?;
    let b_grant = b.prepare_scoped_grant(
        &b_cert,
        scope,
        &b_nonce,
        1,
        Some((
            old_b.device_id(),
            DeviceEncryptionIdentity::generate()?.public_key(),
        )),
    )?;
    let a_new = a.prepare_scoped_grant(
        &a_cert,
        scope,
        &a_nonce,
        2,
        Some((
            restored_a.device_id(),
            DeviceEncryptionIdentity::generate()?.public_key(),
        )),
    )?;
    let prior = Predecessor {
        pair: [17; 32],
        scope,
        generation: 0,
        checkpoint: [18; 32],
        lanes: [[19; 32], [20; 32]],
        epochs: [[21; 32], [22; 32]],
        floors: [a_old.floor(), b_grant.floor()],
    };
    let anchor = Anchor {
        request: [23; 16],
        initial: prior.clone(),
        routes: [[24; 32], [25; 32]],
    };
    let first = anchor.sign(&old_a)?;
    let second = anchor.sign(&old_b)?;
    let pin = anchor.verify([&first, &second], [&a_old, &b_grant])?;
    let ready = anchor.ready(&old_b, Role::Partner, pin)?;
    anchor.verify_ready(&ready, Role::Partner, pin, &b_grant)?;
    assert!(
        anchor
            .verify_ready(&ready, Role::Coordinator, pin, &a_old)
            .is_err()
    );

    let intent = Intent {
        request: [26; 16],
        prior: prior.clone(),
        next_generation: 1,
        next_epochs: [[27; 32], [28; 32]],
        next_floors: [a_new.floor(), b_grant.floor()],
        history_boundary: [29; 32],
        next_routes: [[30; 32], [31; 32]],
    };
    let first = intent.clone().check(&prior, [&a_new, &b_grant])?;
    let packed = wire::encode(&intent, CONTROL_CAP)?;
    for root in [a.account_id(), b.account_id()] {
        assert!(!packed.windows(32).any(|window| window == root.as_bytes()));
    }
    assert!(intent.clone().check(&prior, [&a_old, &b_grant]).is_err());
    let start = 100;
    let late = start + CONSENT_WINDOW;
    let old_permission = first.consent(&restored_a, Role::Coordinator, 1, start)?;
    assert!(
        first
            .verify_consent(&old_permission, Role::Coordinator, late, 1)
            .is_err()
    );
    let renewal = first.consent(&restored_a, Role::Coordinator, 2, late)?;
    first.verify_consent(&renewal, Role::Coordinator, late, 2)?;
    let a_prepared = first.prepared(&restored_a, Role::Coordinator, [32; 32])?;
    let b_prepared = first.prepared(&old_b, Role::Partner, [33; 32])?;
    let prepared = first.verify_preparations([&a_prepared, &b_prepared])?;
    let receipt = first.committed(&restored_a, Role::Coordinator, prepared)?;
    let initial = Session {
        subject: first.subject(Role::Coordinator),
        action: Action::Continue,
        endpoints: [[34; 32], [35; 32]],
        challenges: [[36; 32], [37; 32]],
        exporter: [38; 32],
    };
    let old_proof = first.session(&restored_a, initial.clone())?;
    let fresh = Session {
        action: Action::ReadOutcome,
        endpoints: [[39; 32], [40; 32]],
        challenges: [[41; 32], [42; 32]],
        exporter: [43; 32],
        ..initial
    };
    let decoded: Intent = wire::decode(&packed, CONTROL_CAP)?;
    let reopened = decoded.check(&prior, [&a_new, &b_grant])?;
    assert!(reopened.verify_session(&old_proof, &fresh).is_err());
    reopened.verify_session(&reopened.session(&restored_a, fresh.clone())?, &fresh)?;
    reopened.verify_commit(&receipt, Role::Coordinator, prepared)?;
    assert!(
        reopened
            .verify_commit(&receipt, Role::Partner, prepared)
            .is_err()
    );
    Ok(())
}
