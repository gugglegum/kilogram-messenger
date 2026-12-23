use anyhow::{Context, Result, ensure};
use kilogram_first_dialog::model::{Setup, SetupOwnership};
use kilogram_identity::{
    AccountRootRecoveryPackage, AccountRootRecoveryWitness, AccountRootState, DeviceId,
    DeviceIdentity,
};
use kilogram_state::ScopedRecoveryInspection;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use zeroize::{Zeroize, Zeroizing};

use super::Plan;

const REPARSE: u32 = 0x400;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const CAP: usize = 96 * 1024;
const FORMAT: &str = "Kilogram local account recovery 1";

pub(super) fn hex(value: &[u8]) -> String {
    value.iter().map(|n| format!("{n:02x}")).collect()
}

pub(super) fn directory_path(path: &Path) -> Result<()> {
    ensure!(
        matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
        "Выберите папку на локальном диске"
    );
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(ancestor)?;
        ensure!(
            meta.is_dir() && meta.file_attributes() & REPARSE == 0,
            "Ожидалась обычная локальная папка"
        );
    }
    Ok(())
}

pub(super) fn read(path: &Path, cap: usize) -> Result<Vec<u8>> {
    ensure!(path.is_absolute(), "Ожидался абсолютный путь");
    directory_path(path.parent().context("Нет родительской папки")?)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.file_attributes() & REPARSE == 0 && meta.len() <= cap as u64,
        "Ожидался обычный файл допустимого размера"
    );
    let mut buffer = Vec::new();
    file.take(cap as u64 + 1).read_to_end(&mut buffer)?;
    ensure!(buffer.len() <= cap, "Файл превысил допустимый размер");
    Ok(buffer)
}

fn write(path: &Path, raw: &[u8], replace: bool) -> Result<()> {
    let parent = path.parent().context("Нет родительской папки")?;
    directory_path(parent)?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    output.write_all(raw)?;
    output.as_file().sync_all()?;
    if replace {
        output.persist(path)?;
    } else {
        output.persist_noclobber(path)?;
    }
    Ok(())
}

pub(super) fn write_once(path: &Path, raw: &[u8]) -> Result<()> {
    if !path.try_exists()? {
        write(path, raw, false)?;
    }
    ensure!(read(path, raw.len())? == raw, "Запись попытки изменилась");
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Phase {
    Reserved,
    Prepared,
    Published,
    // Appended so older journal readers refuse this phase rather than reading it as Reserved.
    Allocating,
}

impl Phase {
    pub fn before_prepared(self) -> bool {
        matches!(self, Self::Allocating | Self::Reserved)
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Floor {
    package: Vec<u8>,
    witness: Vec<u8>,
    publication: u64,
}

impl Floor {
    pub fn capture(root: &AccountRootState, publication: u64) -> Result<Self> {
        let (package, witness) = root.export_recovery()?;
        Ok(Self {
            package: package.encode()?,
            witness: witness.encode()?,
            publication,
        })
    }

    fn validate(&self, account: &str) -> Result<()> {
        let package = AccountRootRecoveryPackage::decode_and_verify(&self.package)?;
        let witness = AccountRootRecoveryWitness::decode_and_verify(&self.witness)?;
        witness.verify_package(&package)?;
        ensure!(
            package.account_id().to_string() == account && self.publication > 0,
            "Запись границы относится к другому аккаунту"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct DeviceKeys {
    pub signing: [u8; 32],
    pub encryption: [u8; 32],
}

impl Drop for DeviceKeys {
    fn drop(&mut self) {
        self.signing.zeroize();
        self.encryption.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Attempt {
    format: String,
    account: String,
    pub target: PathBuf,
    seal: [u8; 32],
    pub claim: [u8; 32],
    pub keys: Option<DeviceKeys>,
    device: DeviceId,
    pub phase: Phase,
    pub floor: Option<Floor>,
    pub header_digest: [u8; 32],
}

impl Attempt {
    fn new_claim() -> Result<[u8; 32]> {
        let mut claim = [0; 32];
        getrandom::fill(&mut claim)?;
        ensure!(claim != [0; 32], "Не удалось создать номер восстановления");
        Ok(claim)
    }

    pub fn new(plan: &Plan, floor: Option<Floor>) -> Result<Self> {
        let claim = Self::new_claim()?;
        let signing = Zeroizing::new(DeviceIdentity::generate()?.secret_bytes());
        let encryption =
            Zeroizing::new(kilogram_identity::DeviceEncryptionIdentity::generate()?.secret_bytes());
        let device = DeviceIdentity::from_secret_bytes(*signing).device_id();
        Ok(Self {
            format: FORMAT.into(),
            account: plan.account.clone(),
            target: plan.target.clone(),
            seal: plan.evidence,
            claim,
            keys: Some(DeviceKeys {
                signing: *signing,
                encryption: *encryption,
            }),
            device,
            phase: Phase::Allocating,
            floor,
            header_digest: [0; 32],
        })
    }

    pub fn device_id(&self) -> String {
        self.device.to_string()
    }

    pub fn same_request(&self, target: &Path, seal: &[u8; 32], evidence: &[u8; 32]) -> bool {
        self.target == target
            && &self.seal
                == if self.phase == Phase::Allocating {
                    evidence
                } else {
                    seal
                }
    }

    pub fn can_relocate(
        &self,
        target: &Path,
        seal: &[u8; 32],
        evidence: &[u8; 32],
    ) -> Result<bool> {
        if self.phase == Phase::Allocating {
            return Ok(self.target != target && &self.seal == evidence);
        }
        if self.phase != Phase::Reserved || self.target == target || &self.seal != seal {
            return Ok(false);
        }
        self.legacy_unstarted()
    }

    pub fn legacy_unstarted(&self) -> Result<bool> {
        if self.phase != Phase::Reserved {
            return Ok(false);
        }
        // A pre-upgrade Reserved record could already have made a workspace. For this
        // compatibility path require a reachable parent and positively check its absence.
        let parent = self
            .target
            .parent()
            .context("Нет родительской папки прежней попытки")?;
        directory_path(parent)?;
        if absent(&self.target)? {
            directory_path(parent)?;
            return Ok(true);
        }
        directory_path(&self.target)?;
        let unstarted = absent(&self.target.join("setup.json"))?
            && absent(&self.target.join(super::COMPLETED))?
            && absent(&self.target.join(format!("account-{}", hex(&self.claim))))?;
        directory_path(&self.target)?;
        Ok(unstarted)
    }

    pub fn relocate(&mut self, plan: &Plan) -> Result<()> {
        self.claim = Self::new_claim()?;
        self.target = plan.target.clone();
        self.seal = plan.evidence;
        self.phase = Phase::Allocating;
        Ok(())
    }

    pub fn mark_reserved(&mut self, plan: &Plan) {
        self.phase = Phase::Reserved;
        self.seal = plan.seal;
    }

    pub fn check_floor(&self, current: &ScopedRecoveryInspection) -> Result<()> {
        if let Some(floor) = &self.floor {
            current.check_replacement_floor(&floor.package, &floor.witness, floor.publication)?;
        }
        // Allocating is stored before any profile files can be initialized. A
        // disconnected destination cannot carry a published profile of this attempt.
        if self.phase != Phase::Allocating
            && let Some(known) = verified_kit(&self.target)?
        {
            current.check_published_snapshot(&known.package, &known.witnesses)?;
        }
        Ok(())
    }

    pub fn mark_prepared(&mut self, checkpoint: Floor, header: &[u8]) {
        self.floor = Some(checkpoint);
        self.header_digest = *blake3::hash(header).as_bytes();
        self.phase = Phase::Prepared;
    }

    pub fn verify_publication(&self) -> Result<()> {
        let header = read(&self.target.join("setup.json"), 256 * 1024)?;
        ensure!(
            *blake3::hash(&header).as_bytes() == self.header_digest,
            "Готовый профиль не совпал с записью восстановления"
        );
        Ok(())
    }
}

pub(super) fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

const KIT_RECORD: &str = ".account-recovery-verified-kit";
#[derive(Serialize, Deserialize)]
pub(super) struct VerifiedKit {
    claim: [u8; 32],
    account: String,
    package: Vec<u8>,
    witnesses: Vec<u8>,
}

pub(super) fn verified_kit(home: &Path) -> Result<Option<VerifiedKit>> {
    let file = home.join(KIT_RECORD);
    if let Err(error) = fs::symlink_metadata(&file) {
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error.into());
    }
    let sealed = read(&file, CAP)?;
    let raw = Zeroizing::new(stellar_agent_windows_identity::dpapi_unprotect(&sealed)?);
    ensure!(
        raw.len() <= CAP,
        "Запись проверки комплекта превышает допустимый размер"
    );
    let record: VerifiedKit = postcard::from_bytes(&raw)?;
    let package = AccountRootRecoveryPackage::decode_and_verify(&record.package)?;
    ensure!(
        read(&home.join(super::COMPLETED), 32)? == record.claim
            && package.account_id().to_string() == record.account,
        "Запись проверки относится к другому профилю"
    );
    Ok(Some(record))
}

pub(super) fn save_verified_kit(
    home: &Path,
    account: &str,
    claim: [u8; 32],
    package: &[u8],
    witnesses: &[u8],
) -> Result<()> {
    ensure!(
        read(&home.join(super::COMPLETED), 32)? == claim,
        "Профиль восстановления изменился"
    );
    let record = VerifiedKit {
        claim,
        account: account.into(),
        package: package.into(),
        witnesses: witnesses.into(),
    };
    let raw = Zeroizing::new(postcard::to_allocvec(&record)?);
    let sealed = stellar_agent_windows_identity::dpapi_protect(&raw)?;
    ensure!(
        sealed.len() <= CAP,
        "Запись проверки комплекта превышает допустимый размер"
    );
    let file = home.join(KIT_RECORD);
    write(&file, &sealed, file.try_exists()?)?;
    ensure!(
        read(&file, CAP)? == sealed,
        "Запись проверки комплекта не подтверждена"
    );
    Ok(())
}

pub(super) struct Journal {
    _lock: SetupOwnership,
    path: PathBuf,
    account: String,
}

fn journal_path(home: &Path, account: &str, qualification: bool) -> Result<PathBuf> {
    ensure!(
        account.len() == 64 && account.bytes().all(|n| n.is_ascii_hexdigit()),
        "Неверный отпечаток аккаунта"
    );
    let directory = if qualification {
        #[cfg(not(debug_assertions))]
        anyhow::bail!("Изолированный журнал недоступен в этом клиенте");
        #[cfg(debug_assertions)]
        {
            let base = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.tmp/usable-peer-chat")
                .canonicalize()?;
            let parent = home.parent().context("Disposable profile parent")?;
            let relative = parent.strip_prefix(base)?;
            ensure!(
                home.file_name().is_some_and(|name| name == "profile")
                    && relative.components().next().is_some_and(|path| path
                        .as_os_str()
                        .to_string_lossy()
                        .starts_with("gui-public-")),
                "Only a disposable recovery namespace is eligible"
            );
            let case = relative.components().next().context("Disposable case")?;
            parent
                .ancestors()
                .find(|ancestor| ancestor.file_name() == Some(case.as_os_str()))
                .context("Disposable journal parent")?
                .join("recovery-journal")
        }
    } else {
        PathBuf::from(
            std::env::var_os("LOCALAPPDATA").context("Локальная папка Windows недоступна")?,
        )
        .join("Kilogram")
        .join("AccountRecovery")
    };
    ensure!(
        directory.is_absolute(),
        "Локальная папка Windows недоступна"
    );
    Ok(directory.join(account).join("attempt.sealed"))
}

impl Journal {
    pub fn load(home: &Path, account: &str, qualification: bool) -> Result<Option<Attempt>> {
        let path = journal_path(home, account, qualification)?;
        Self::read_path(&path, account)
    }

    pub fn lock(home: &Path, account: &str, qualification: bool) -> Result<Self> {
        let path = journal_path(home, account, qualification)?;
        let (directory, lock) = Setup::account_ownership(path.parent().context("Папка журнала")?)?;
        Ok(Self {
            _lock: lock,
            path: directory.join("attempt.sealed"),
            account: account.into(),
        })
    }

    pub fn read(&self) -> Result<Option<Attempt>> {
        Self::read_path(&self.path, &self.account)
    }

    fn read_path(path: &Path, account: &str) -> Result<Option<Attempt>> {
        if !path.try_exists()? {
            // A dangling link is an invalid journal, not an empty one.
            if let Err(e) = fs::symlink_metadata(path) {
                if e.kind() == std::io::ErrorKind::NotFound {
                    return Ok(None);
                }
            }
        }
        let sealed = read(path, CAP)?;
        let raw = Zeroizing::new(stellar_agent_windows_identity::dpapi_unprotect(&sealed)?);
        ensure!(
            raw.len() <= CAP,
            "Запись восстановления превышает допустимый размер"
        );
        let attempt: Attempt = postcard::from_bytes(&raw)?;
        ensure!(
            attempt.format == FORMAT
                && attempt.account == account
                && attempt.claim != [0; 32]
                && attempt.target.is_absolute()
                && (attempt.phase == Phase::Published) == attempt.keys.is_none()
                && attempt
                    .keys
                    .as_ref()
                    .is_none_or(
                        |keys| DeviceIdentity::from_secret_bytes(keys.signing).device_id()
                            == attempt.device
                    )
                && (attempt.phase.before_prepared()
                    || attempt.floor.is_some() && attempt.header_digest != [0; 32]),
            "Запись восстановления повреждена"
        );
        if let Some(floor) = &attempt.floor {
            floor.validate(account)?;
        }
        Ok(Some(attempt))
    }

    pub fn store(&mut self, attempt: &Attempt) -> Result<()> {
        let raw = Zeroizing::new(postcard::to_allocvec(attempt)?);
        ensure!(
            raw.len() <= CAP,
            "Запись восстановления превышает допустимый размер"
        );
        let sealed = stellar_agent_windows_identity::dpapi_protect(&raw)?;
        ensure!(
            sealed.len() <= CAP,
            "Защищённая запись превышает допустимый размер"
        );
        write(&self.path, &sealed, self.path.try_exists()?)?;
        ensure!(
            read(&self.path, CAP)? == sealed,
            "Запись восстановления не подтверждена"
        );
        Ok(())
    }
}
