//! Account-only enrollment. Contexts are allocated later, inside its sole owner.
use super::*;
use std::path::Component;

pub const ACCOUNT_BOOTSTRAP_MODE: &str = "peer-account-v3";
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AccountBootstrapPublic {
    pub account_id: AccountId,
    pub device_id: DeviceId,
    pub claim: String,
    pub workspace_dir: PathBuf,
    pub account_root_dir: PathBuf,
    pub state_dir: PathBuf,
    pub credential_file: PathBuf,
    pub certificate_file: PathBuf,
    pub authority_file: PathBuf,
    pub device_list_file: PathBuf,
    pub receipt_file: PathBuf,
    pub root_key_protection: String,
}
impl AccountBootstrapPublic {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            parse_ordered2_id(&self.claim)? != [0; 32]
                && self
                    .claim
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "account claim"
        );
        ensure!(
            self.workspace_dir.is_absolute()
                && self.workspace_dir.as_os_str().len() <= 4096
                && !self
                    .workspace_dir
                    .components()
                    .any(|c| matches!(c, Component::CurDir | Component::ParentDir)),
            "account workspace"
        );
        for (path, suffix) in [
            (&self.account_root_dir, "account-root"),
            (&self.state_dir, "device"),
            (&self.credential_file, "public/credential.bin"),
            (&self.certificate_file, "public/device-certificate.cert"),
            (&self.authority_file, "public/authority.snapshot"),
            (&self.device_list_file, "public/device-list.snapshot"),
            (&self.receipt_file, "bootstrap-ready.json"),
        ] {
            ensure!(
                *path == self.workspace_dir.join(suffix),
                "account path role"
            );
        }
        ensure!(
            matches!(
                self.root_key_protection.as_str(),
                "windows-dpapi-current-user" | "plaintext-development"
            ),
            "Root protection"
        );
        Ok(())
    }
    /// A public view of an ALREADY registered pair, never a creation receipt.
    pub fn pair(&self, contexts: [String; 2]) -> Result<Ordered2BootstrapPublic> {
        self.validate()?;
        let public = Ordered2BootstrapPublic {
            account_id: self.account_id,
            device_id: self.device_id,
            claim: self.claim.clone(),
            contexts,
            workspace_dir: self.workspace_dir.clone(),
            account_root_dir: self.account_root_dir.clone(),
            state_dir: self.state_dir.clone(),
            credential_file: self.credential_file.clone(),
            certificate_file: self.certificate_file.clone(),
            authority_file: self.authority_file.clone(),
            device_list_file: self.device_list_file.clone(),
            receipt_file: self.receipt_file.clone(),
            root_key_protection: self.root_key_protection.clone(),
        };
        public.validate()?;
        Ok(public)
    }
    pub fn from_pair(p: &Ordered2BootstrapPublic) -> Result<Self> {
        p.validate()?;
        let public = Self {
            account_id: p.account_id,
            device_id: p.device_id,
            claim: p.claim.clone(),
            workspace_dir: p.workspace_dir.clone(),
            account_root_dir: p.account_root_dir.clone(),
            state_dir: p.state_dir.clone(),
            credential_file: p.credential_file.clone(),
            certificate_file: p.certificate_file.clone(),
            authority_file: p.authority_file.clone(),
            device_list_file: p.device_list_file.clone(),
            receipt_file: p.receipt_file.clone(),
            root_key_protection: p.root_key_protection.clone(),
        };
        public.validate()?;
        Ok(public)
    }
}

#[derive(Deserialize, Serialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct AccountBootstrapOutput {
    #[zeroize(skip)]
    version: u8,
    profile_mode: String,
    #[zeroize(skip)]
    public: AccountBootstrapPublic,
    recovery_phrase: String,
    recovery_scope: String,
}
impl fmt::Debug for AccountBootstrapOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountBootstrapOutput")
            .field("public", &self.public)
            .field("recovery_phrase", &"[REDACTED]")
            .finish()
    }
}
impl AccountBootstrapOutput {
    pub fn new(public: AccountBootstrapPublic, recovery_phrase: String) -> Result<Self> {
        let out = Self {
            version: 1,
            profile_mode: ACCOUNT_BOOTSTRAP_MODE.into(),
            public,
            recovery_phrase,
            recovery_scope: ORDERED2_RECOVERY_SCOPE.into(),
        };
        out.validate()?;
        Ok(out)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1
                && self.profile_mode == ACCOUNT_BOOTSTRAP_MODE
                && self.recovery_scope == ORDERED2_RECOVERY_SCOPE,
            "account output mode"
        );
        self.public.validate()?;
        ensure!(
            AccountRecoveryPhrase::parse(&self.recovery_phrase)?.account_id()?
                == self.public.account_id,
            "account recovery binding"
        );
        Ok(())
    }
    pub fn public(&self) -> &AccountBootstrapPublic {
        &self.public
    }
    pub fn take_recovery_phrase(&mut self) -> Zeroizing<String> {
        Zeroizing::new(std::mem::take(&mut self.recovery_phrase))
    }
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        self.validate()?;
        let raw = Zeroizing::new(serde_json::to_vec(self)?);
        ensure!(
            raw.len() <= MAX_DESKTOP_BOOTSTRAP_OUTPUT_BYTES,
            "account output bound"
        );
        Ok(raw)
    }
    pub fn decode(raw: &[u8]) -> Result<Self> {
        ensure!(
            raw.len() <= MAX_DESKTOP_BOOTSTRAP_OUTPUT_BYTES,
            "account output bound"
        );
        let out: Self = serde_json::from_slice(raw)?;
        out.validate()?;
        Ok(out)
    }
}
