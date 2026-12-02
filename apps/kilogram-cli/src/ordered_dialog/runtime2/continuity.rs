//! Offline, owner-bound history/renewal operations. Never creates a transport.
use super::*;
use kilogram_first_dialog::renewal_wire::Packet;
use kilogram_identity::{AccountAuthoritySnapshot, DeviceIdentity};
use serde_json::{Value as Json, json};

fn peers(s: &db::RuntimeSnapshot) -> Result<[wire::RootVerifiedCredential; 2]> {
    let own = usize::from(s.head.role);
    let pin = s.profile.peer.as_ref().context("Saved peer missing")?;
    ensure!(
        pin.account == s.spec.accounts[1 - own] && pin.certificate == s.spec.certs[1 - own],
        "Saved peer authority binding"
    );
    let authorities = if own == 0 {
        [&s.profile.enrollment.authority, &pin.authority]
    } else {
        [&pin.authority, &s.profile.enrollment.authority]
    };
    let mut out = Vec::new();
    for (i, authority) in authorities.into_iter().enumerate() {
        let credential =
            wire::ParsedCredentialBundle::parse(&s.spec.credentials[i])?.verify_root()?;
        let p = wire::RootVerifiedCredential::from_parts(
            credential.certificate().clone(),
            AccountAuthoritySnapshot::decode_and_verify(authority)?,
        )?;
        ensure!(
            p.cert_ref() == s.spec.certs[i]
                && p.certificate().account_id().as_bytes() == &s.spec.accounts[i],
            "Current renewal authority/certificate binding"
        );
        out.push(p);
    }
    Ok(out
        .try_into()
        .map_err(|_| anyhow::anyhow!("Renewal pair"))?)
}
pub fn execute(
    repo: &mut db::RuntimeRepository,
    expected_device: [u8; 32],
    action: &str,
    packet: Option<Packet>,
    slot: u8,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Json> {
    execute_bound(
        repo,
        expected_device,
        action,
        packet,
        slot,
        cursor,
        limit,
        None,
    )
}
pub fn execute_bound(
    repo: &mut db::RuntimeRepository,
    expected_device: [u8; 32],
    action: &str,
    packet: Option<Packet>,
    slot: u8,
    cursor: Option<&str>,
    limit: usize,
    expected_current: Option<[String; 2]>,
) -> Result<Json> {
    let wall = if matches!(action, "history" | "status") {
        0
    } else {
        now()?
    };
    checked(
        repo,
        expected_device,
        action,
        packet,
        slot,
        cursor,
        limit,
        expected_current,
        wall,
        &mut |_| Ok(()),
    )
}
fn checked(
    repo: &mut db::RuntimeRepository,
    expected_device: [u8; 32],
    action: &str,
    packet: Option<Packet>,
    slot: u8,
    cursor: Option<&str>,
    limit: usize,
    expected_current: Option<[String; 2]>,
    wall: u64,
    after: &mut impl FnMut(u8) -> Result<()>,
) -> Result<Json> {
    checked_slots(
        repo,
        expected_device,
        action,
        packet,
        slot,
        cursor,
        limit,
        expected_current,
        wall,
        after,
        [0, 1],
        None,
    )
}
pub(super) fn execute_pair(
    repo: &mut db::RuntimeRepository,
    device: &DeviceIdentity,
    slots: [u8; 2],
    action: &str,
    packet: Option<Packet>,
    slot: u8,
    cursor: Option<&str>,
    limit: usize,
    expected_current: Option<[String; 2]>,
) -> Result<Json> {
    ensure!(
        slots[0] % 2 == 0 && slots[1] == slots[0] + 1,
        "Continuity pair scope"
    );
    checked_slots(
        repo,
        *device.device_id().as_bytes(),
        action,
        packet,
        slot,
        cursor,
        limit,
        expected_current,
        if matches!(action, "history" | "status") {
            0
        } else {
            now()?
        },
        &mut |_| Ok(()),
        slots,
        Some(device),
    )
}
fn checked_slots(
    repo: &mut db::RuntimeRepository,
    expected_device: [u8; 32],
    action: &str,
    packet: Option<Packet>,
    slot: u8,
    cursor: Option<&str>,
    limit: usize,
    expected_current: Option<[String; 2]>,
    wall: u64,
    after: &mut impl FnMut(u8) -> Result<()>,
    slots: [u8; 2],
    device: Option<&DeviceIdentity>,
) -> Result<Json> {
    let preview=action=="validate-install";
    let action=if preview{"install"}else{action};
    let profile = repo.profile_for_context(slots[0])?;
    ensure!(
        profile.enrollment.device == expected_device,
        "Local history/renewal device mismatch"
    );
    ensure!(slot < 2, "History slot");
    if action == "history" {
        // The authenticated immutable history reader needs local ownership, not
        // a current network permission, clock fiction or a messaging worker.
        ensure!((1..=8).contains(&limit), "History page bound");
        let cursor = cursor.map(db::HistoryCursor::from_base64).transpose()?;
        let page = repo.history(slots[usize::from(slot)], cursor.as_ref(), limit)?;
        let rows: Vec<_> = page
            .items
            .into_iter()
            .map(|r| json!({"event_id":hex(&r.id),"role":r.role,"ordinal":r.ordinal,"text":r.text}))
            .collect();
        return Ok(
            json!({"items":rows,"cursor":if page.finished{None}else{Some(page.cursor.to_base64())},"authenticated_local_history":true}),
        );
    }
    let snaps = [repo.snapshot(slots[0])?, repo.snapshot(slots[1])?];
    let references = [
        hex(&wire::ParsedConsent2::parse(&snaps[0].spec.consent)?.reference()),
        hex(&wire::ParsedConsent2::parse(&snaps[1].spec.consent)?.reference()),
    ];
    if action == "status" {
        return Ok(
            json!({"references":references,"contexts":profile.contexts.map(|id|hex(&id)),"role":snaps[0].head.role,"wall_high_water":profile.wall_high_water}),
        );
    }
    ensure!(
        matches!(action, "sign" | "install" | "decline"),
        "Closed continuity action"
    );
    let mut packet = packet.context("Renewal packet required")?;
    ensure!(wall >= profile.wall_high_water, "ClockBlocked");
    let pair = peers(&snaps[0])?;
    packet.verify(
        &pair,
        if action == "decline" {
            None
        } else {
            Some(wall)
        },
    )?;
    ensure!(
        packet.body.contexts == profile.contexts.map(|id| hex(&id)),
        "Renewal immutable contexts"
    );
    let target = if packet.finals.is_some() {
        Some(packet.references()?)
    } else {
        None
    };
    let role = usize::from(snaps[0].head.role);
    let previous = if matches!(action, "sign" | "decline") {
        let expected = expected_current.context("Explicit local predecessors required")?;
        ensure!(
            references == expected,
            "Local approval predecessor/current conflict"
        );
        expected
    } else {
        packet.approvals[role]
            .as_ref()
            .context("Own device approval required")?
            .previous
            .clone()
    };
    for i in 0..2 {
        ensure!(
            snaps[i].head.blocked.is_none()
                && snaps[i].head.role == snaps[0].head.role
                && snaps[i].spec.certs == snaps[0].spec.certs,
            "Renewal blocked or inconsistent context"
        );
        ensure!(
            references[i] == previous[i]
                || action == "install" && target.as_ref().is_some_and(|r| r[i] == references[i]),
            "Renewal predecessor/current conflict"
        );
        if let Some(finals) = &packet.finals {
            let value = wire::decode(
                &kilogram_first_dialog::renewal_wire::public_payload(&finals[i])?,
                16 * 1024,
            )?;
            ensure!(
                value.fields(6)?[4].bytes()? == snaps[i].spec.membership,
                "Renewal immutable membership"
            );
        }
    }
    if preview {
        ensure!(packet.complete(), "Both explicit approvals and Root finals required");
        return Ok(json!({"validated":true,"references":references,"target":target}));
    }
    if matches!(action, "sign" | "decline") {
        let retained;
        let signing = if let Some(device) = device {
            device
        } else {
            let material = repo.owner_material()?;
            retained = DeviceIdentity::from_secret_bytes(*material.signing);
            &retained
        };
        ensure!(
            signing.device_id().as_bytes() == &expected_device,
            "Renewal retained signing identity"
        );
        if action == "decline" {
            packet.reject(signing, previous)?;
        } else {
            packet.approve(signing, previous)?;
        }
        return Ok(json!({"packet":packet}));
    }
    ensure!(
        packet.complete(),
        "Both explicit approvals and Root finals required"
    );
    let target = target.context("Renewal finals")?;
    // Both contexts, both signatures, current authority and both CAS bindings
    // were checked before the first durable operation. Retry reads actual state.
    for i in 0..2 {
        if references[i] == target[i] {
            continue;
        }
        let s = repo.snapshot(slots[i])?;
        let raw = kilogram_first_dialog::renewal_wire::public_payload(
            &packet.finals.as_ref().context("Finals")?[i],
        )?;
        let v = wire::decode(&raw, 16 * 1024)?;
        repo.commit(
            repo.generation(),
            shared_admin::random()?,
            db::RuntimeOperation::RenewConsent {
                context: slots[i],
                fence: s.fence(wall),
                expected_ref: parse_id(&previous[i])?,
                raw: v.fields(6)?[5].bytes()?.to_vec(),
            },
            &mut || Ok(()),
        )?;
        after(i as u8)?;
    }
    let actual = [
        hex(&wire::ParsedConsent2::parse(&repo.snapshot(slots[0])?.spec.consent)?.reference()),
        hex(&wire::ParsedConsent2::parse(&repo.snapshot(slots[1])?.spec.consent)?.reference()),
    ];
    ensure!(actual == target, "Both actual renewal installs required");
    Ok(json!({"references":actual,"installed":[true,true]}))
}

#[cfg(test)]
#[path = "continuity_tests.rs"]
mod tests;
