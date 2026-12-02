//! One account-only enrollment. No placeholder peer/context, no legacy ratchet.
use super::{resolve_new_workspace, write_new_file};
use anyhow::{Context, Result, ensure};
use kilogram_bootstrap_contract::{
    ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapOutput, AccountBootstrapPublic, ORDERED2_RECOVERY_SCOPE,
};
use kilogram_identity::{
    AccountRootState, DeviceCapability, DeviceEncryptionIdentity, DeviceIdentity,
};
use kilogram_protocol::ordered_dialog_v2 as wire;
use kilogram_state::{StateDirectoryLock, indexed_dialog as db};
use std::{fs, path::Path};
use zeroize::Zeroizing;

fn receipt(info: &AccountBootstrapPublic, status: &str) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(
        &serde_json::json!({"version":1,"profile_mode":ACCOUNT_BOOTSTRAP_MODE,
        "status":status,"public":info,"recovery_scope":ORDERED2_RECOVERY_SCOPE}),
    )?)
}
fn verify(info: &AccountBootstrapPublic) -> Result<()> {
    info.validate()?;
    let mut repo = db::RuntimeRepository::open(
        StateDirectoryLock::acquire(&info.state_dir)?,
        db::ExpectedOwner {
            account: *info.account_id.as_bytes(),
            claim: kilogram_bootstrap_contract::parse_ordered2_id(&info.claim)?,
        },
        db::Config::default(),
    )?;
    let material = repo.device_material()?;
    let device = DeviceIdentity::from_secret_bytes(*material.signing);
    let encryption = DeviceEncryptionIdentity::from_secret_bytes(*material.encryption);
    let credential =
        wire::ParsedCredentialBundle::parse(&fs::read(&info.credential_file)?)?.verify_root()?;
    ensure!(
        material.contacts
            && material.contexts.is_empty()
            && repo.account_profile()?.directory.relationships.is_empty()
            && material.account == *info.account_id.as_bytes()
            && device.device_id() == info.device_id
            && credential.certificate().device_id() == info.device_id
            && credential.certificate().account_id() == info.account_id
            && credential.certificate().encryption_public_key() == encryption.public_key()
            && material.enrollment.certificate == credential.certificate().encode()?
            && material.enrollment.authority == credential.authority().encode()?,
        "empty account final binding"
    );
    ensure!(
        AccountRootState::load(&info.account_root_dir)?.account_id() == info.account_id,
        "Root final binding"
    );
    Ok(())
}
pub fn create(requested: &Path) -> Result<AccountBootstrapOutput> {
    let mut claim = [0; 32];
    getrandom::fill(&mut claim)?;
    create_bound(requested, claim)
}
pub fn create_bound(requested: &Path, claim: [u8; 32]) -> Result<AccountBootstrapOutput> {
    ensure!(claim != [0; 32], "nonzero account creation intent");
    ensure!(
        !requested.try_exists()?,
        "account destination already exists"
    );
    let workspace = resolve_new_workspace(requested)?;
    ensure!(workspace.as_os_str().len() <= 4096, "account path cap");
    let _ = serde_json::to_vec(&workspace)?;
    // Atomic no-clobber reservation; incomplete/uncertain creations are kept.
    fs::create_dir(&workspace).context("reserve account workspace")?;
    write_new_file(
        &workspace.join("bootstrap-pending.json"),
        br#"{"version":1,"profile_mode":"peer-account-v3","status":"incomplete-reservation"}"#,
    )?;
    let public = workspace.join("public");
    fs::create_dir(&public)?;
    let (root, phrase) = AccountRootState::create_recoverable(workspace.join("account-root"))?;
    let device = DeviceIdentity::generate()?;
    let encryption = DeviceEncryptionIdentity::generate()?;
    let cert = root.issue_device_certificate(
        device.device_id(),
        encryption.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    let authority = root.authority_snapshot()?;
    let devices = root.publish_device_list(std::slice::from_ref(&cert))?;
    let credential = wire::RootVerifiedCredential::from_parts(cert.clone(), authority.clone())?;
    let repo = db::RuntimeRepository::create_account(
        StateDirectoryLock::acquire(workspace.join("device"))?,
        db::AccountCreationClaim {
            account: *root.account_id().as_bytes(),
            claim,
            signing_secret: Zeroizing::new(device.secret_bytes()),
            encryption_secret: Zeroizing::new(encryption.secret_bytes()),
        },
        db::RuntimeEnrollment {
            device: *device.device_id().as_bytes(),
            certificate: cert.encode()?,
            authority: authority.encode()?,
            authority_revision: authority.revision(),
        },
        db::Config::default(),
    )?;
    drop(repo);
    let info = AccountBootstrapPublic {
        account_id: root.account_id(),
        device_id: device.device_id(),
        claim: claim.iter().map(|n| format!("{n:02x}")).collect(),
        workspace_dir: workspace.clone(),
        account_root_dir: workspace.join("account-root"),
        state_dir: workspace.join("device"),
        credential_file: public.join("credential.bin"),
        certificate_file: public.join("device-certificate.cert"),
        authority_file: public.join("authority.snapshot"),
        device_list_file: public.join("device-list.snapshot"),
        receipt_file: workspace.join("bootstrap-ready.json"),
        root_key_protection: root.key_protection().as_str().into(),
    };
    write_new_file(&info.credential_file, credential.raw())?;
    write_new_file(&info.certificate_file, &cert.encode()?)?;
    write_new_file(&info.authority_file, &authority.encode()?)?;
    write_new_file(&info.device_list_file, &devices.encode()?)?;
    let output = AccountBootstrapOutput::new(info, phrase.expose_secret().to_owned())?;
    drop(root);
    drop(device);
    drop(encryption);
    drop(phrase);
    verify(output.public())?;
    write_new_file(
        &workspace.join("bootstrap-candidate.json"),
        &receipt(output.public(), "candidate-validated-before-commit")?,
    )?;
    write_new_file(
        &output.public().receipt_file,
        &receipt(output.public(), "ready-account8")?,
    )?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_contact_account_bootstrap_creates_one_recoverable_identity_without_contexts()
    -> Result<()> {
        let parent = tempfile::tempdir()?;
        let workspace = parent.path().join("account");
        let mut output = create_bound(&workspace, [55; 32])?;
        let public = output.public().clone();
        ensure!(public.claim == "37".repeat(32), "Creation intent binding");
        let encoded = output.encode()?;
        let decoded = AccountBootstrapOutput::decode(&encoded)?;
        ensure!(decoded.public() == &public, "Bootstrap output binding");
        let phrase = output.take_recovery_phrase();
        ensure!(
            kilogram_identity::AccountRecoveryPhrase::parse(&phrase)?.account_id()?
                == public.account_id,
            "Recovery belongs to same account"
        );
        let before = fs::read(&public.credential_file)?;
        ensure!(
            create(&workspace).is_err(),
            "Repeated bootstrap replaced an existing account"
        );
        ensure!(
            fs::read(&public.credential_file)? == before,
            "Creation refusal changed identity"
        );
        verify(&public)?;
        let mut repo = db::RuntimeRepository::open(
            StateDirectoryLock::acquire(&public.state_dir)?,
            db::ExpectedOwner {
                account: *public.account_id.as_bytes(),
                claim: kilogram_bootstrap_contract::parse_ordered2_id(&public.claim)?,
            },
            db::Config::default(),
        )?;
        ensure!(
            repo.device_material()?.contexts.is_empty()
                && repo.context_ids()?.is_empty()
                && repo.profile().is_err(),
            "Empty account fabricated a trusted pair"
        );
        ensure!(
            !format!("{decoded:?}").contains(phrase.as_str()),
            "Recovery escaped Debug"
        );
        println!(
            "ACCOUNT_BOOTSTRAP one_root=true one_device=true recovery_bound=true contexts=0 repeat_refused=true"
        );
        Ok(())
    }
}
