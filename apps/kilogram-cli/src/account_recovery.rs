//! Local recovery before network or conversation services are started.
mod layout;
mod records;
#[cfg(test)]
mod tests;

use crate::recovery_view::RecoveryPreview;
use anyhow::{Context, Result, ensure};
use kilogram_first_dialog::{
    account::Profile,
    model::{Setup, SetupOwnership},
};
use kilogram_identity::{
    AccountRecoveryPhrase, AccountRootState, DeviceCapability, DeviceEncryptionIdentity,
    DeviceIdentity, MAX_ACCOUNT_DEVICES,
};
use kilogram_state::{
    KnownScopedRecovery, SCOPED_BUNDLE_CAP, SCOPED_RECOVERY_PRIOR_CAP, SCOPED_WITNESS_CAP,
    ScopedRecoveryFiles, ScopedRecoveryInspection,
};
use records::{Attempt, Floor, Journal, Phase};
use std::{
    fs,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub struct KnownFiles {
    pub witness: PathBuf,
    pub package: Option<PathBuf>,
}

pub struct Files {
    pub package: PathBuf,
    pub witness: PathBuf,
    pub known: Vec<KnownFiles>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Plan {
    pub account: String,
    pub publication: u64,
    pub authority: u64,
    pub target: PathBuf,
    pub replacing: Vec<String>,
    pub verified_metadata: bool,
    pub verified_words: bool,
    pub catalogue: Option<RecoveryPreview>,
    seal: [u8; 32],
    evidence: [u8; 32],
    relocate_from: Option<[u8; 32]>,
}

impl Plan {
    pub fn changes_recovery_destination(&self) -> bool {
        self.relocate_from.is_some()
    }
}

pub struct Secrets {
    pub words: Zeroizing<String>,
    pub password: Zeroizing<String>,
}

pub enum RestoreStatus {
    Ready {
        account: String,
        device: String,
        fingerprints: Vec<[u8; 32]>,
    },
    Readback {
        account: String,
        device: String,
        fingerprints: Vec<[u8; 32]>,
    },
}

const RESERVATION: &str = ".account-recovery-reserved";
const COMPLETED: &str = ".account-recovery-complete";

pub(crate) fn has_interrupted_recovery(home: &Path) -> Result<bool> {
    let reservation = home.join(RESERVATION);
    if !reservation.try_exists()? {
        return Ok(false);
    }
    let completed = home.join(COMPLETED);
    if !completed.try_exists()? {
        return Ok(true);
    }
    let claim = records::read(&reservation, 32)?;
    ensure!(
        claim.len() == 32 && records::read(&completed, 32)? == claim,
        "Метка восстановления повреждена"
    );
    Ok(false)
}

pub fn kit_refresh_needed(home: &Path) -> bool {
    home.join(COMPLETED).try_exists().unwrap_or(false)
        && !records::verified_kit(home).is_ok_and(|record| record.is_some())
}

pub(crate) fn verified_current_kit(
    home: &Path,
    account: &str,
    claim: [u8; 32],
    package: &[u8],
    witnesses: &[u8],
) -> Result<()> {
    if home.join(COMPLETED).try_exists()? {
        records::save_verified_kit(home, account, claim, package, witnesses)?;
    }
    Ok(())
}

struct Checked {
    inspection: ScopedRecoveryInspection,
    seal: [u8; 32],
    evidence: [u8; 32],
}

fn checked(files: &Files) -> Result<Checked> {
    ensure!(
        files.known.len() <= SCOPED_RECOVERY_PRIOR_CAP,
        "Слишком много подтверждений"
    );
    let package = records::read(&files.package, SCOPED_BUNDLE_CAP)?;
    let witness = records::read(&files.witness, SCOPED_WITNESS_CAP)?;
    if let Ok(root) = kilogram_identity::AccountRootRecoveryPackage::decode_and_verify(&package) {
        kilogram_identity::AccountRootRecoveryWitness::decode_and_verify(&witness)?
            .verify_package(&root)?;
        anyhow::bail!(
            "Это комплект только для корня аккаунта. Для мастера нужен полный комплект и отдельное подтверждение контекстных идентичностей"
        );
    }
    let earlier = files
        .known
        .iter()
        .map(|earlier| -> Result<_> {
            let package = earlier
                .package
                .as_ref()
                .map(|name| records::read(name, SCOPED_BUNDLE_CAP))
                .transpose()?;
            Ok((
                package,
                records::read(&earlier.witness, SCOPED_WITNESS_CAP)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let known = earlier
        .iter()
        .map(|(package, witness)| KnownScopedRecovery {
            package: package.as_deref(),
            witnesses: witness,
        })
        .collect::<Vec<_>>();
    let inspection = ScopedRecoveryFiles::inspect(&package, &witness, &known)?;
    let mut digest = blake3::Hasher::new();
    let mut evidence = blake3::Hasher::new();
    for (path, data) in [
        (Some(&files.package), Some(&package)),
        (Some(&files.witness), Some(&witness)),
    ]
    .into_iter()
    .chain(files.known.iter().zip(&earlier).flat_map(|(file, (p, w))| {
        [
            (file.package.as_ref(), p.as_ref()),
            (Some(&file.witness), Some(w)),
        ]
    })) {
        if let (Some(path), Some(data)) = (path, data) {
            let name = path.to_str().context("Путь к материалам")?;
            let hash = blake3::hash(data);
            digest.update(&(name.len() as u64).to_le_bytes());
            digest.update(name.as_bytes());
            digest.update(hash.as_bytes());
            evidence.update(&[1]);
            evidence.update(hash.as_bytes());
        } else {
            digest.update(&0u64.to_le_bytes());
            evidence.update(&[0]);
        }
    }
    Ok(Checked {
        inspection,
        seal: *digest.finalize().as_bytes(),
        evidence: *evidence.finalize().as_bytes(),
    })
}

pub fn words_match(words: &str, account: &str) -> bool {
    phrase(words)
        .and_then(|phrase| Ok(phrase.account_id()?.to_string() == account))
        .unwrap_or(false)
}

pub fn word_fingerprint(words: &str) -> Result<String> {
    Ok(phrase(words)?.account_id()?.to_string())
}

fn phrase(words: &str) -> Result<AccountRecoveryPhrase> {
    ensure!(words.len() <= 4096, "Слишком длинная фраза");
    AccountRecoveryPhrase::parse(words)
        .map_err(|_| anyhow::anyhow!("Проверьте 24 английских слова"))
}

fn target(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && path.as_os_str().len() <= 4096,
        "Нужен абсолютный путь к новому профилю"
    );
    let parent = path.parent().context("Нет родительской папки")?;
    let leaf = path.file_name().context("Нет имени новой папки")?;
    records::directory_path(parent)?;
    Ok(fs::canonicalize(parent)?.join(leaf))
}

pub fn inspect(home: &Path, files: &Files, secrets: &Secrets, qualification: bool) -> Result<Plan> {
    let destination = target(home)?;
    let Checked {
        inspection,
        seal,
        evidence,
    } = checked(files)?;
    let account = inspection.account_id().to_string();
    let publication = inspection.publication();
    let authority = inspection.authority_revision();
    let mut relocate_from = None;
    if let Some(record) = Journal::load(&destination, &account, qualification)?
        && !record.same_request(&destination, &seal, &evidence)
    {
        record.check_floor(&inspection)?;
        if record.can_relocate(&destination, &seal, &evidence)? {
            relocate_from = Some(record.claim);
        } else if record.phase == Phase::Allocating {
            anyhow::bail!("Для продолжения нужны те же проверенные комплект и подтверждения");
        }
    }
    let verified_words = if secrets.words.is_empty() {
        false
    } else {
        ensure!(
            words_match(&secrets.words, &account),
            "Записанные слова относятся к другому аккаунту или содержат ошибку"
        );
        true
    };
    let (verified_metadata, replacing, catalogue) = if secrets.password.is_empty() {
        (false, Vec::new(), None)
    } else {
        let unlocked = inspection
            .unlock(secrets.password.as_bytes())
            .map_err(|_| anyhow::anyhow!("Пароль не подошёл или комплект повреждён"))?;
        (
            true,
            unlocked.devices().map(|id| id.to_string()).collect(),
            unlocked.catalogue().map(RecoveryPreview::from_catalogue),
        )
    };
    Ok(Plan {
        account,
        publication,
        authority,
        target: destination,
        replacing,
        verified_metadata,
        verified_words,
        catalogue,
        seal,
        evidence,
        relocate_from,
    })
}

/// Recheck the captured inputs under the per-account lock, then create or
/// resume the one exact protected attempt. No normal runtime is used here.
pub fn restore(
    plan: &Plan,
    files: &Files,
    secrets: &Secrets,
    qualification: bool,
) -> Result<RestoreStatus> {
    restore_inner(plan, files, secrets, qualification, |_| Ok(()))
}

#[derive(PartialEq, Eq)]
enum RestoreStep {
    BeforeDirectory,
    DirectoryCreated,
    MarkerWritten,
    Reserved,
    Prepared,
    Published,
}

#[derive(Debug)]
pub struct EarlyDestinationError;

impl std::fmt::Display for EarlyDestinationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Мастер не подготовил профиль в выбранной папке. Проверьте путь или выберите другую новую папку")
    }
}

impl std::error::Error for EarlyDestinationError {}

fn reserve_destination(
    attempt: &Attempt,
    checkpoint: &mut impl FnMut(RestoreStep) -> Result<()>,
) -> Result<(PathBuf, SetupOwnership)> {
    let path = &attempt.target;
    ensure!(target(path)? == *path, "Путь нового профиля изменился");
    let marker = path.join(RESERVATION);
    let create = records::absent(path)?;
    if create {
        ensure!(
            attempt.phase.before_prepared(),
            "Каталог прежней попытки недоступен"
        );
        checkpoint(RestoreStep::BeforeDirectory)?;
        fs::create_dir(path)?;
        checkpoint(RestoreStep::DirectoryCreated)?;
    } else {
        ensure!(
            records::read(&marker, 32)? == attempt.claim,
            "Папка не принадлежит этой попытке"
        );
    }
    let (home, ownership) = Setup::account_ownership(path)?;
    ensure!(home == *path, "Резерв профиля изменился");
    if create || attempt.phase == Phase::Allocating {
        ensure!(
            fs::read_dir(&home)?.all(|entry| entry.is_ok_and(|entry| {
                let name = entry.file_name();
                name == ".onboarding.lock" || (!create && name == RESERVATION)
            })),
            "В папке уже есть посторонние данные"
        );
    }
    if create {
        records::write_once(&marker, &attempt.claim)?;
        checkpoint(RestoreStep::MarkerWritten)?;
    }
    ensure!(
        records::read(&marker, 32)? == attempt.claim,
        "Резерв профиля изменился"
    );
    Ok((home, ownership))
}

fn restore_inner(
    plan: &Plan,
    files: &Files,
    secrets: &Secrets,
    qualification: bool,
    mut checkpoint: impl FnMut(RestoreStep) -> Result<()>,
) -> Result<RestoreStatus> {
    ensure!(
        plan.verified_words && plan.verified_metadata,
        "Сначала проверьте все материалы"
    );
    let mut journal = Journal::lock(&plan.target, &plan.account, qualification)?;
    let Checked {
        inspection,
        seal,
        evidence,
    } = checked(files)?;
    ensure!(
        seal == plan.seal
            && evidence == plan.evidence
            && inspection.account_id().to_string() == plan.account
            && inspection.publication() == plan.publication
            && inspection.authority_revision() == plan.authority,
        "Материалы изменились. Проверьте комплект заново"
    );
    let old = journal.read()?;
    if let Some(previous) = &old
        && !previous.same_request(&plan.target, &seal, &evidence)
    {
        previous.check_floor(&inspection)?;
        if plan.relocate_from == Some(previous.claim) {
            ensure!(
                previous.can_relocate(&plan.target, &seal, &evidence)?,
                "Сначала завершите прежнюю попытку"
            );
        } else {
            ensure!(
                plan.relocate_from.is_none(),
                "Попытка изменилась. Проверьте материалы заново"
            );
            ensure!(
                previous.phase == Phase::Published,
                "Сначала завершите прежнюю попытку"
            );
        }
    }
    let words = phrase(&secrets.words)?;
    ensure!(
        words.account_id()? == inspection.account_id(),
        "Слова не соответствуют комплекту"
    );
    let unlocked = inspection.unlock(secrets.password.as_bytes())?;
    ensure!(
        unlocked.publication() < u64::MAX
            && unlocked
                .devices()
                .map(|id| id.to_string())
                .eq(plan.replacing.iter().cloned())
            && !plan.replacing.is_empty(),
        "План замены изменился или исчерпан"
    );
    let mut attempt = match old {
        Some(attempt) if attempt.same_request(&plan.target, &seal, &evidence) => attempt,
        Some(mut previous) if plan.relocate_from == Some(previous.claim) => {
            ensure!(records::absent(&plan.target)?, EarlyDestinationError);
            previous.relocate(plan)?;
            journal.store(&previous)?;
            previous
        }
        previous => {
            ensure!(
                plan.relocate_from.is_none(),
                "Попытка изменилась. Проверьте материалы заново"
            );
            ensure!(records::absent(&plan.target)?, EarlyDestinationError);
            let attempt = Attempt::new(plan, previous.and_then(|previous| previous.floor))?;
            journal.store(&attempt)?;
            attempt
        }
    };
    if attempt.phase == Phase::Published {
        let (_, _ownership) = Setup::account_ownership(&attempt.target)?;
        attempt.verify_publication()?;
        let workspace = attempt
            .target
            .join(format!("account-{}", records::hex(&attempt.claim)));
        let root = AccountRootState::load(workspace.join("account-root"))?;
        unlocked.check_restored_root(&root)?;
        let fingerprints = unlocked.fingerprint_summary(&root)?;
        records::write_once(&attempt.target.join(COMPLETED), &attempt.claim)?;
        return Ok(RestoreStatus::Readback {
            account: plan.account.clone(),
            device: attempt.device_id(),
            fingerprints,
        });
    }
    let claim = attempt.claim;
    let reservation = reserve_destination(&attempt, &mut checkpoint);
    let (home, ownership) = match reservation {
        Ok(value) => value,
        Err(error)
            if attempt.phase == Phase::Allocating
                || attempt.legacy_unstarted().unwrap_or(false) =>
        {
            return Err(error.context(EarlyDestinationError));
        }
        Err(error) => return Err(error),
    };
    if home.join("setup.json").try_exists()? {
        ensure!(
            attempt.phase == Phase::Prepared,
            "Обычный профиль уже существует"
        );
        attempt.verify_publication()?;
    }
    if attempt.phase == Phase::Allocating {
        attempt.mark_reserved(plan);
        journal.store(&attempt)?;
    }
    checkpoint(RestoreStep::Reserved)?;
    let workspace = home.join(format!("account-{}", records::hex(&claim)));
    if !workspace.try_exists()? {
        fs::create_dir(&workspace)?;
    }
    records::directory_path(&workspace)?;
    let root_dir = workspace.join("account-root");
    let root = if root_dir.try_exists()? {
        records::directory_path(&root_dir)?;
        let root = AccountRootState::load(&root_dir)?;
        unlocked.check_restored_root(&root)?;
        root
    } else {
        ensure!(attempt.phase == Phase::Reserved, "Нет Root прежней попытки");
        unlocked.restore_root(&root_dir, &words)?
    };
    drop(words);
    let fingerprints = unlocked.fingerprint_summary(&root)?;
    let keys = attempt
        .keys
        .as_ref()
        .context("Защищённые удостоверения попытки недоступны")?;
    let device = DeviceIdentity::from_secret_bytes(keys.signing);
    let encryption = DeviceEncryptionIdentity::from_secret_bytes(keys.encryption);
    let devices = unlocked.devices().collect::<Vec<_>>();
    if devices.len() == MAX_ACCOUNT_DEVICES {
        root.revoke_and_publish_device_list(devices[0])?;
    }
    let (certificate, _) = root.enroll_device(
        device.device_id(),
        encryption.public_key(),
        &DeviceCapability::MESSAGING,
    )?;
    for old in devices {
        root.revoke_and_publish_device_list(old)?;
    }
    unlocked.check_restored_root(&root)?;
    let public = kilogram_bootstrap::peer_account::assemble_recovered(
        &workspace,
        claim,
        &root,
        &device,
        &encryption,
        &certificate,
    )?;
    let mut profile = Profile::recovered(ownership, public)?;
    layout::initialize(&mut profile, plan.publication, unlocked.retained_metadata())?;
    let header = profile.recovered_header_bytes()?;
    let floor = Floor::capture(&root, plan.publication)?;
    if attempt.phase == Phase::Prepared {
        ensure!(
            attempt.floor.as_ref() == Some(&floor)
                && attempt.header_digest == *blake3::hash(&header).as_bytes(),
            "Подготовленный профиль изменился"
        );
    } else {
        attempt.mark_prepared(floor, &header);
        journal.store(&attempt)?;
    }
    checkpoint(RestoreStep::Prepared)?;
    let final_evidence = checked(files)?;
    ensure!(
        final_evidence.seal == seal
            && final_evidence.inspection.account_id().to_string() == plan.account,
        "Файлы изменились во время восстановления. Нужны исходные проверенные материалы"
    );
    profile.publish_recovered(&header)?;
    attempt.verify_publication()?;
    checkpoint(RestoreStep::Published)?;
    attempt.phase = Phase::Published;
    attempt.keys = None;
    journal.store(&attempt)?;
    records::write_once(&home.join(COMPLETED), &claim)?;
    Ok(RestoreStatus::Ready {
        account: plan.account.clone(),
        device: attempt.device_id(),
        fingerprints,
    })
}
