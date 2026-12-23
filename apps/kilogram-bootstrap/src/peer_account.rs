//! One account-only enrollment. No placeholder peer/context, no legacy ratchet.
use super::{resolve_new_workspace, write_new_file};
use anyhow::{Context, Result, ensure};
use kilogram_bootstrap_contract::{
    ACCOUNT_BOOTSTRAP_MODE, AccountBootstrapOutput, AccountBootstrapPublic, ORDERED2_RECOVERY_SCOPE,
};
use kilogram_identity::{
    AccountRootState, DeviceCapability, DeviceCertificate, DeviceEncryptionIdentity, DeviceIdentity,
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
    root.publish_device_list(std::slice::from_ref(&cert))?;
    let info = assemble(&workspace, claim, &root, &device, &encryption, &cert, false)?;
    AccountBootstrapOutput::new(info, phrase.expose_secret().to_owned())
}

/// Assemble an ordinary account from the replacement credentials prepared by a
/// recovery attempt while it owns the final workspace. Existing artifacts
/// must exactly match the same operation before resuming.
pub fn assemble_recovered(
    workspace: &Path,
    claim: [u8; 32],
    root: &AccountRootState,
    device: &DeviceIdentity,
    encryption: &DeviceEncryptionIdentity,
    cert: &DeviceCertificate,
) -> Result<AccountBootstrapPublic> {
    ensure!(
        claim != [0; 32] && fs::canonicalize(workspace)? == workspace,
        "Recovery workspace binding"
    );
    ensure!(
        root.key_protection().as_str() == "windows-dpapi-current-user",
        "Recovery Root protection"
    );
    let public = workspace.join("public");
    match fs::create_dir(&public) {
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && fs::canonicalize(&public)? == public => {}
        result => result?,
    }
    assemble(workspace, claim, root, device, encryption, cert, true)
}

fn assemble(
    workspace: &Path,
    claim: [u8; 32],
    root: &AccountRootState,
    device: &DeviceIdentity,
    encryption: &DeviceEncryptionIdentity,
    cert: &DeviceCertificate,
    resume: bool,
) -> Result<AccountBootstrapPublic> {
    let public = workspace.join("public");
    let authority = root.authority_snapshot()?;
    let devices = root.published_device_list()?;
    ensure!(
        devices.devices() == std::slice::from_ref(cert),
        "Expected one active device"
    );
    let credential = wire::RootVerifiedCredential::from_parts(cert.clone(), authority.clone())?;
    let state_dir = workspace.join("device");
    if !resume || !state_dir.try_exists()? {
        // Only the empty Vault is relocated. Path-bound composer and
        // ordinary receipts are created later at their final locations.
        let staging = if resume {
            Some(
                tempfile::Builder::new()
                    .prefix(".recovery-vault-")
                    .tempdir_in(workspace)?,
            )
        } else {
            None
        };
        let directory = staging
            .as_ref()
            .map_or(state_dir.as_path(), tempfile::TempDir::path);
        let repo = db::RuntimeRepository::create_account(
            StateDirectoryLock::acquire(directory)?,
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
        if resume {
            ensure!(
                !state_dir.try_exists()?,
                "Recovered Vault destination exists"
            );
            fs::rename(directory, &state_dir)?;
        }
    }
    let info = AccountBootstrapPublic {
        account_id: root.account_id(),
        device_id: device.device_id(),
        claim: claim.iter().map(|n| format!("{n:02x}")).collect(),
        workspace_dir: workspace.to_owned(),
        account_root_dir: workspace.join("account-root"),
        state_dir,
        credential_file: public.join("credential.bin"),
        certificate_file: public.join("device-certificate.cert"),
        authority_file: public.join("authority.snapshot"),
        device_list_file: public.join("device-list.snapshot"),
        receipt_file: workspace.join("bootstrap-ready.json"),
        root_key_protection: root.key_protection().as_str().into(),
    };
    record(&info.credential_file, credential.raw(), resume)?;
    record(&info.certificate_file, &cert.encode()?, resume)?;
    record(&info.authority_file, &authority.encode()?, resume)?;
    record(&info.device_list_file, &devices.encode()?, resume)?;
    verify(&info)?;
    record(
        &workspace.join("bootstrap-candidate.json"),
        &receipt(&info, "candidate-validated-before-commit")?,
        resume,
    )?;
    record(
        &info.receipt_file,
        &receipt(&info, "ready-account8")?,
        resume,
    )?;
    Ok(info)
}

fn record(path: &Path, expected: &[u8], resume: bool) -> Result<()> {
    if resume && path.try_exists()? {
        ensure!(
            fs::canonicalize(path)? == path
                && fs::metadata(path)?.len() == expected.len() as u64
                && fs::read(path)? == expected,
            "Recovered bootstrap artifact mismatch"
        );
        return Ok(());
    }
    write_new_file(path, expected)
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
