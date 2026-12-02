use std::{
    cmp::Ordering,
    fmt, fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use kilogram_identity::{AccountId, DeviceId, DeviceIdentity};
pub use kilogram_protocol::{ConversationId, EventId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};

pub mod lab_diagnostics;
pub mod ordered2;
pub mod account3;
mod peer_reenrollment_contract;
mod recipient_import_consumption_contract;
mod recipient_import_execution_contract;

pub use peer_reenrollment_contract::*;
pub use recipient_import_consumption_contract::*;
pub use recipient_import_execution_contract::*;

const IPC_VERSION: u8 = 34;
const MAX_DESCRIPTOR_BYTES: u64 = 16 * 1024;
const MAX_LAUNCH_PROFILE_BYTES: u64 = 64 * 1024;
const MAX_LAUNCH_PROFILE_PATHS: usize = 64;
const MAX_RELAY_URL_BYTES: usize = 4 * 1024;
const MIN_RUNTIME_POLL_MILLISECONDS: u64 = 10;
const MAX_RUNTIME_POLL_MILLISECONDS: u64 = 10_000;
const MIN_RUNTIME_RETRY_SECONDS: u64 = 1;
const MAX_RUNTIME_RETRY_SECONDS: u64 = 3_600;
const MAX_RUNTIME_AUTO_SYNC_SECONDS: u64 = 3_600;
const MIN_VOLUNTEER_STORAGE_RETENTION_SECONDS: u64 = 30;
const MAX_VOLUNTEER_STORAGE_RETENTION_SECONDS: u64 = 60 * 60;
const MAX_VOLUNTEER_STORAGE_RECORD_BYTES: usize = 1024 * 1024;
const MAX_VOLUNTEER_STORAGE_TOTAL_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const MAX_VOLUNTEER_STORAGE_TRANSFER_BYTES: u64 = 16 * 1024 * 1024 * 1024 * 1024;
const MAX_VOLUNTEER_STORAGE_CHANNELS: u64 = 1_000_000;
const MAX_VOLUNTEER_STORAGE_REQUESTS_PER_MINUTE: u64 = 1_000_000;
const MAX_VOLUNTEER_STORAGE_CONNECTIONS: usize = 4_096;
const MAX_CHANGE_WAIT_MILLISECONDS: u32 = 25_000;
const MAX_FRAME_BYTES: usize = 256 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_CHANNEL_CAPACITY: usize = 64;
const DESCRIPTOR_SIGNATURE_DOMAIN: &[u8] = b"kilogram:runtime-ipc-descriptor:v15\0";
pub const RUNTIME_LAUNCH_PROFILE_VERSION: u8 = 1;
pub const MAX_RUNTIME_IPC_CONVERSATION_PAGE_SIZE: u16 = 64;
pub const MAX_RUNTIME_IPC_PEER_CAPABILITY_PAGE_SIZE: u16 = 64;
pub const MAX_RUNTIME_IPC_PEER_CAPABILITY_CONTACTS: u16 = 256;
pub const MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS: u16 = 4_096;
pub const MAX_RUNTIME_IPC_PEER_CAPABILITY_CANDIDATES_PER_CONTACT: u8 = 4;
pub const MAX_RUNTIME_IPC_SYNC_PATH_OBSERVATIONS: usize = 32;
pub const DEFAULT_VOLUNTEER_STORAGE_LISTEN_PORT: u16 = 0;
pub const DEFAULT_VOLUNTEER_STORAGE_TOTAL_BYTES: u64 = 200 * 1024 * 1024;
pub const DEFAULT_VOLUNTEER_STORAGE_ETHERNET_TRANSFER_BYTES: u64 = 500 * 1024 * 1024;
pub const DEFAULT_VOLUNTEER_STORAGE_WIFI_TRANSFER_BYTES: u64 = 500 * 1024 * 1024;
pub const DEFAULT_VOLUNTEER_STORAGE_MOBILE_TRANSFER_BYTES: u64 = 0;
pub const DEFAULT_VOLUNTEER_STORAGE_UNKNOWN_NETWORK_TRANSFER_BYTES: u64 = 0;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeLaunchSettings {
    pub state_dir: PathBuf,
    pub allowed_requester_account_id: AccountId,
    pub device_list_file: PathBuf,
    pub peer_prekey_pool_files: Vec<PathBuf>,
    pub ticket_file: Option<PathBuf>,
    pub relay_wait_seconds: u64,
    pub route_policy: RuntimeIpcRoutePolicy,
    pub relay_url: Option<String>,
    pub poll_milliseconds: u64,
    pub retry_base_seconds: u64,
    pub retry_max_seconds: u64,
    pub auto_sync_seconds: u64,
    pub ipc_file: PathBuf,
    #[serde(default)]
    pub volunteer_storage: Option<RuntimeVolunteerStorageSettings>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeVolunteerStorageSettings {
    pub data_dir: PathBuf,
    pub listen_port: u16,
    pub retention_seconds: u64,
    pub max_record_bytes: usize,
    pub max_channels: u64,
    pub per_ip_requests_per_minute: u64,
    pub global_requests_per_minute: u64,
    pub max_concurrent_connections: usize,
    pub max_total_storage_bytes: u64,
    pub ethernet_transfer_bytes_per_30_days: u64,
    pub wifi_transfer_bytes_per_30_days: u64,
    pub mobile_transfer_bytes_per_30_days: u64,
    pub unknown_network_transfer_bytes_per_30_days: u64,
}

impl RuntimeVolunteerStorageSettings {
    pub fn with_limits(
        data_dir: PathBuf,
        listen_port: u16,
        max_total_storage_bytes: u64,
        ethernet_transfer_bytes_per_30_days: u64,
        wifi_transfer_bytes_per_30_days: u64,
        mobile_transfer_bytes_per_30_days: u64,
        unknown_network_transfer_bytes_per_30_days: u64,
    ) -> Self {
        Self {
            data_dir,
            listen_port,
            retention_seconds: 15 * 60,
            max_record_bytes: 1024 * 1024,
            max_channels: 100_000,
            per_ip_requests_per_minute: 120,
            global_requests_per_minute: 10_000,
            max_concurrent_connections: 128,
            max_total_storage_bytes,
            ethernet_transfer_bytes_per_30_days,
            wifi_transfer_bytes_per_30_days,
            mobile_transfer_bytes_per_30_days,
            unknown_network_transfer_bytes_per_30_days,
        }
    }

    pub fn default_enabled(data_dir: PathBuf) -> Self {
        Self::with_limits(
            data_dir,
            DEFAULT_VOLUNTEER_STORAGE_LISTEN_PORT,
            DEFAULT_VOLUNTEER_STORAGE_TOTAL_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_ETHERNET_TRANSFER_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_WIFI_TRANSFER_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_MOBILE_TRANSFER_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_UNKNOWN_NETWORK_TRANSFER_BYTES,
        )
    }

    pub fn transfer_bytes_for(&self, network: RuntimeIpcNetworkClass) -> u64 {
        match network {
            RuntimeIpcNetworkClass::Ethernet => self.ethernet_transfer_bytes_per_30_days,
            RuntimeIpcNetworkClass::Wifi => self.wifi_transfer_bytes_per_30_days,
            RuntimeIpcNetworkClass::Mobile => self.mobile_transfer_bytes_per_30_days,
            RuntimeIpcNetworkClass::Unknown => self.unknown_network_transfer_bytes_per_30_days,
        }
    }

    pub fn allows(&self, network: RuntimeIpcNetworkClass) -> bool {
        self.transfer_bytes_for(network) != 0
    }

    fn validate(&self, state_dir: &Path) -> Result<()> {
        ensure!(
            self.data_dir.is_absolute(),
            "volunteer storage data directory must be absolute"
        );
        ensure!(
            !self.data_dir.starts_with(state_dir),
            "volunteer storage data must remain outside the protected client state"
        );
        ensure!(
            (MIN_VOLUNTEER_STORAGE_RETENTION_SECONDS..=MAX_VOLUNTEER_STORAGE_RETENTION_SECONDS)
                .contains(&self.retention_seconds),
            "volunteer storage retention is out of range"
        );
        ensure!(
            (1..=MAX_VOLUNTEER_STORAGE_RECORD_BYTES).contains(&self.max_record_bytes),
            "volunteer storage record limit is out of range"
        );
        ensure!(
            (1..=MAX_VOLUNTEER_STORAGE_CHANNELS).contains(&self.max_channels),
            "volunteer storage channel limit is out of range"
        );
        ensure!(
            (1..=MAX_VOLUNTEER_STORAGE_REQUESTS_PER_MINUTE)
                .contains(&self.per_ip_requests_per_minute)
                && (self.per_ip_requests_per_minute..=MAX_VOLUNTEER_STORAGE_REQUESTS_PER_MINUTE)
                    .contains(&self.global_requests_per_minute),
            "volunteer storage request limits are invalid"
        );
        ensure!(
            (1..=MAX_VOLUNTEER_STORAGE_CONNECTIONS).contains(&self.max_concurrent_connections),
            "volunteer storage connection limit is out of range"
        );
        ensure!(
            (self.max_record_bytes as u64..=MAX_VOLUNTEER_STORAGE_TOTAL_BYTES)
                .contains(&self.max_total_storage_bytes),
            "volunteer storage capacity is out of range"
        );
        let transfer_budgets = [
            self.ethernet_transfer_bytes_per_30_days,
            self.wifi_transfer_bytes_per_30_days,
            self.mobile_transfer_bytes_per_30_days,
            self.unknown_network_transfer_bytes_per_30_days,
        ];
        ensure!(
            transfer_budgets.iter().any(|budget| *budget != 0),
            "volunteer storage must be enabled for at least one network class"
        );
        ensure!(
            transfer_budgets.iter().all(|budget| *budget == 0
                || ((*budget >= self.max_record_bytes as u64)
                    && *budget <= MAX_VOLUNTEER_STORAGE_TRANSFER_BYTES)),
            "volunteer storage transfer budget is out of range"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeLaunchProfile {
    version: u8,
    settings: RuntimeLaunchSettings,
}

impl RuntimeLaunchProfile {
    pub fn new(settings: RuntimeLaunchSettings) -> Result<Self> {
        let profile = Self {
            version: RUNTIME_LAUNCH_PROFILE_VERSION,
            settings,
        };
        profile.validate()?;
        Ok(profile)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let metadata = fs::metadata(path)
            .with_context(|| format!("inspect runtime launch profile {}", path.display()))?;
        ensure!(
            metadata.len() <= MAX_LAUNCH_PROFILE_BYTES,
            "runtime launch profile is too large"
        );
        let profile: Self = serde_json::from_slice(
            &fs::read(path)
                .with_context(|| format!("read runtime launch profile {}", path.display()))?,
        )
        .context("decode runtime launch profile")?;
        profile.validate()?;
        profile.ensure_file_outside_state(path)?;
        profile.ensure_volunteer_storage_outside_state()?;
        Ok(profile)
    }

    pub fn write_new(&self, path: &Path) -> Result<()> {
        self.write(path, true)
    }

    pub fn write_replace(&self, path: &Path) -> Result<()> {
        self.write(path, false)
    }

    fn write(&self, path: &Path, no_clobber: bool) -> Result<()> {
        self.validate()?;
        self.ensure_volunteer_storage_outside_state()?;
        let lexical_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .context("read current directory for runtime launch profile")?
                .join(path)
        };
        ensure!(
            !lexical_path.starts_with(&self.settings.state_dir),
            "runtime launch profile must live outside the protected state directory"
        );
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "create runtime launch profile directory {}",
                parent.display()
            )
        })?;
        self.ensure_file_outside_state(path)?;
        let mut temporary =
            NamedTempFile::new_in(parent).context("create runtime launch profile")?;
        serde_json::to_writer_pretty(&mut temporary, self)
            .context("encode runtime launch profile")?;
        temporary
            .write_all(b"\n")
            .context("finish runtime launch profile")?;
        temporary
            .as_file()
            .sync_all()
            .context("sync runtime launch profile")?;
        let persisted = if no_clobber {
            temporary
                .persist_noclobber(path)
                .map_err(|error| error.error)
                .with_context(|| {
                    format!("persist new runtime launch profile to {}", path.display())
                })?
        } else {
            temporary
                .persist(path)
                .map_err(|error| error.error)
                .with_context(|| format!("replace runtime launch profile at {}", path.display()))?
        };
        persisted
            .sync_all()
            .with_context(|| format!("sync runtime launch profile at {}", path.display()))?;
        Ok(())
    }

    pub fn settings(&self) -> &RuntimeLaunchSettings {
        &self.settings
    }

    pub fn with_device_list_file(&self, device_list_file: PathBuf) -> Result<Self> {
        let mut settings = self.settings.clone();
        settings.device_list_file = device_list_file;
        Self::new(settings)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == RUNTIME_LAUNCH_PROFILE_VERSION,
            "unsupported runtime launch profile version"
        );
        for (name, path) in [
            ("state_dir", &self.settings.state_dir),
            ("device_list_file", &self.settings.device_list_file),
            ("ipc_file", &self.settings.ipc_file),
        ] {
            ensure!(
                path.is_absolute(),
                "runtime launch profile {name} must be absolute"
            );
        }
        ensure!(
            self.settings.peer_prekey_pool_files.len() <= MAX_LAUNCH_PROFILE_PATHS,
            "runtime launch profile must contain at most {MAX_LAUNCH_PROFILE_PATHS} peer prekey pool paths"
        );
        ensure!(
            self.settings
                .peer_prekey_pool_files
                .iter()
                .all(|path| path.is_absolute()),
            "runtime launch profile peer prekey pool paths must be absolute"
        );
        if let Some(path) = &self.settings.ticket_file {
            ensure!(
                path.is_absolute(),
                "runtime launch profile ticket_file must be absolute"
            );
            ensure!(
                !path.starts_with(&self.settings.state_dir),
                "runtime ticket must live outside the protected state directory"
            );
        }
        if let Some(url) = &self.settings.relay_url {
            ensure!(
                !url.is_empty() && url.len() <= MAX_RELAY_URL_BYTES,
                "runtime launch profile relay URL is invalid"
            );
        }
        ensure!(
            (MIN_RUNTIME_POLL_MILLISECONDS..=MAX_RUNTIME_POLL_MILLISECONDS)
                .contains(&self.settings.poll_milliseconds),
            "runtime launch profile poll interval is out of range"
        );
        ensure!(
            (MIN_RUNTIME_RETRY_SECONDS..=MAX_RUNTIME_RETRY_SECONDS)
                .contains(&self.settings.retry_base_seconds),
            "runtime launch profile retry base is out of range"
        );
        ensure!(
            self.settings.retry_max_seconds >= self.settings.retry_base_seconds
                && self.settings.retry_max_seconds <= MAX_RUNTIME_RETRY_SECONDS,
            "runtime launch profile retry maximum is out of range"
        );
        ensure!(
            self.settings.auto_sync_seconds <= MAX_RUNTIME_AUTO_SYNC_SECONDS,
            "runtime launch profile automatic sync interval is out of range"
        );
        ensure!(
            !self.settings.ipc_file.starts_with(&self.settings.state_dir),
            "runtime IPC descriptor must live outside the protected state directory"
        );
        if let Some(volunteer_storage) = &self.settings.volunteer_storage {
            volunteer_storage.validate(&self.settings.state_dir)?;
        }
        Ok(())
    }

    fn ensure_file_outside_state(&self, path: &Path) -> Result<()> {
        let absolute = absolute_output_path(path)?;
        let canonical_state = fs::canonicalize(&self.settings.state_dir)
            .context("resolve runtime launch profile state directory")?;
        ensure!(
            !absolute.starts_with(canonical_state),
            "runtime launch profile must live outside the protected state directory"
        );
        Ok(())
    }

    fn ensure_volunteer_storage_outside_state(&self) -> Result<()> {
        let Some(volunteer) = &self.settings.volunteer_storage else {
            return Ok(());
        };
        let canonical_state = fs::canonicalize(&self.settings.state_dir)
            .context("resolve state directory for volunteer storage boundary")?;
        let resolved_data = if volunteer.data_dir.exists() {
            fs::canonicalize(&volunteer.data_dir).with_context(|| {
                format!(
                    "resolve volunteer storage directory {}",
                    volunteer.data_dir.display()
                )
            })?
        } else {
            let name = volunteer
                .data_dir
                .file_name()
                .context("volunteer storage directory has no final component")?;
            let parent = volunteer
                .data_dir
                .parent()
                .context("volunteer storage directory has no parent")?;
            fs::canonicalize(parent)
                .with_context(|| {
                    format!(
                        "resolve volunteer storage parent directory {}",
                        parent.display()
                    )
                })?
                .join(name)
        };
        ensure!(
            !resolved_data.starts_with(canonical_state),
            "volunteer storage data must remain outside the protected client state"
        );
        Ok(())
    }
}

fn absolute_output_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("read current directory for runtime launch profile")?
            .join(path)
    };
    let file_name = absolute
        .file_name()
        .context("runtime launch profile path has no file name")?;
    let parent = absolute
        .parent()
        .context("runtime launch profile path has no parent")?;
    Ok(fs::canonicalize(parent)
        .with_context(|| format!("resolve runtime launch profile parent {}", parent.display()))?
        .join(file_name))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct RuntimeIpcDescriptorContent {
    version: u8,
    address: String,
    token: String,
    account_id: AccountId,
    device_id: DeviceId,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcDescriptor {
    content: RuntimeIpcDescriptorContent,
    signature: Vec<u8>,
}

impl RuntimeIpcDescriptor {
    pub fn load(path: &Path) -> Result<Self> {
        load_descriptor(path)
    }

    pub fn issue_local(
        address: SocketAddr,
        token: [u8; 32],
        account_id: AccountId,
        identity: &DeviceIdentity,
    ) -> Result<Self> {
        ensure!(
            address.ip().is_loopback(),
            "runtime IPC descriptor must name a loopback address"
        );
        Self::new(address, token, account_id, identity)
    }

    pub fn account_id(&self) -> AccountId {
        self.content.account_id
    }

    pub fn device_id(&self) -> DeviceId {
        self.content.device_id
    }

    fn new(
        address: SocketAddr,
        token: [u8; 32],
        account_id: AccountId,
        identity: &DeviceIdentity,
    ) -> Result<Self> {
        let content = RuntimeIpcDescriptorContent {
            version: IPC_VERSION,
            address: address.to_string(),
            token: URL_SAFE_NO_PAD.encode(token),
            account_id,
            device_id: identity.device_id(),
        };
        let mut signing_bytes = Vec::with_capacity(DESCRIPTOR_SIGNATURE_DOMAIN.len() + 256);
        signing_bytes.extend_from_slice(DESCRIPTOR_SIGNATURE_DOMAIN);
        signing_bytes.extend_from_slice(
            &postcard::to_allocvec(&content).context("encode runtime IPC descriptor content")?,
        );
        let signature = identity.sign(&signing_bytes).to_vec();
        Ok(Self { content, signature })
    }

    fn verify(&self) -> Result<(SocketAddr, [u8; 32])> {
        ensure!(
            self.content.version == IPC_VERSION,
            "unsupported runtime IPC version"
        );
        let address: SocketAddr = self
            .content
            .address
            .parse()
            .context("runtime IPC descriptor has an invalid address")?;
        ensure!(
            address.ip().is_loopback(),
            "runtime IPC descriptor does not name a loopback address"
        );
        let encoded_token = URL_SAFE_NO_PAD
            .decode(&self.content.token)
            .context("runtime IPC descriptor has an invalid token")?;
        let token: [u8; 32] = encoded_token
            .try_into()
            .map_err(|_| anyhow::anyhow!("runtime IPC descriptor token has an invalid length"))?;
        let mut signing_bytes = Vec::with_capacity(DESCRIPTOR_SIGNATURE_DOMAIN.len() + 256);
        signing_bytes.extend_from_slice(DESCRIPTOR_SIGNATURE_DOMAIN);
        signing_bytes.extend_from_slice(
            &postcard::to_allocvec(&self.content)
                .context("encode runtime IPC descriptor for verification")?,
        );
        self.content
            .device_id
            .verify(&signing_bytes, &self.signature)
            .context("verify runtime IPC descriptor signature")?;
        Ok((address, token))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcCommand {
    Ping,
    AddContact {
        conversation: String,
        expected_peer_account_id: AccountId,
        descriptor_file: PathBuf,
    },
    QueueMessage {
        request_id: RuntimeIpcRequestId,
        conversation: String,
        peer_account_id: AccountId,
        message: String,
    },
    OutboxStatus,
    MailboxStatus,
    ImportVolunteerStorageOffer {
        encoded_offer: String,
    },
    SelectVolunteerStorageProviders {
        selection_salt: [u8; 32],
        requested: u8,
    },
    RevokeMailboxCapability {
        conversation: String,
        peer_account_id: AccountId,
        peer_device_id: DeviceId,
    },
    ApplyOwnDeviceDirectory {
        device_list_file: PathBuf,
    },
    OwnDeviceDirectoryStatus,
    RotatePublicationChannel {
        peer_account_id: AccountId,
    },
    CreatePublicationConflictRequest {
        channel_id: String,
        replacement_ticket_file: PathBuf,
        output_file: PathBuf,
    },
    ApplyPublicationConflictResponse {
        response_file: PathBuf,
    },
    PublishOwnTicket {
        conversation: String,
        peer_account_id: AccountId,
        service_base_url: String,
        ttl_seconds: u64,
    },
    RefreshContactTicket {
        conversation: String,
        peer_account_id: AccountId,
        service_base_url: String,
    },
    ConfigureTicketAutomation {
        conversation: String,
        peer_account_id: AccountId,
        enabled: bool,
        service_base_url: String,
        ttl_seconds: u64,
        refresh_before_seconds: u64,
        retry_base_seconds: u64,
        retry_max_seconds: u64,
        allow_ethernet: bool,
        allow_wifi: bool,
        allow_mobile: bool,
        allow_unknown_network: bool,
    },
    TicketAutomationStatus,
    ConfigureOwnDeviceAnnouncementAutomation {
        recipient_ticket_file: PathBuf,
        enabled: bool,
        interval_seconds: u64,
        validity_seconds: u64,
        retry_base_seconds: u64,
        retry_max_seconds: u64,
        allow_ethernet: bool,
        allow_wifi: bool,
        allow_mobile: bool,
        allow_unknown_network: bool,
    },
    OwnDeviceAnnouncementAutomationStatus,
    ConfigureOwnDeviceTicketDiscovery {
        recipient_device_id: DeviceId,
        enabled: bool,
        service_base_url: String,
        ttl_seconds: u64,
        refresh_before_seconds: u64,
        interval_seconds: u64,
        validity_seconds: u64,
        retry_base_seconds: u64,
        retry_max_seconds: u64,
        allow_ethernet: bool,
        allow_wifi: bool,
        allow_mobile: bool,
        allow_unknown_network: bool,
    },
    OwnDeviceTicketDiscoveryStatus,
    ConfigureOwnDeviceRosterAutomation {
        enabled: bool,
        service_base_url: String,
        ttl_seconds: u64,
        refresh_before_seconds: u64,
        interval_seconds: u64,
        validity_seconds: u64,
        retry_base_seconds: u64,
        retry_max_seconds: u64,
        allow_ethernet: bool,
        allow_wifi: bool,
        allow_mobile: bool,
        allow_unknown_network: bool,
    },
    OwnDeviceRosterAutomationStatus,
    ConversationListPage {
        cursor: Option<RuntimeIpcConversationCursor>,
        limit: u16,
    },
    HistoryPage {
        conversation: String,
        cursor: Option<RuntimeIpcHistoryCursor>,
        limit: u16,
    },
    WaitForChange {
        after_revision: u64,
        timeout_milliseconds: u32,
    },
    Shutdown,
    CreateExactMailboxCapability {
        conversation: String,
        peer_account_id: AccountId,
        peer_device_id: DeviceId,
        valid_for_seconds: u64,
    },
    RotateExactMailboxCapability {
        conversation: String,
        peer_account_id: AccountId,
        peer_device_id: DeviceId,
        valid_for_seconds: u64,
    },
    CanonicalSyncV2RuntimeStatus,
    PeerCapabilityQuarantinePage {
        cursor: Option<RuntimeIpcPeerCapabilityCursor>,
        limit: u16,
    },
    /// Nested descriptor-bound read-only peer re-enrollment request.
    PeerReenrollmentRead {
        request: Vec<u8>,
    },
    /// Nested descriptor-bound explicit peer re-enrollment mutation request.
    PeerReenrollmentMutation {
        request: Vec<u8>,
    },
    /// Nested descriptor-bound recipient import-consumption request.
    RecipientImportConsumption {
        request: Vec<u8>,
    },
    /// Explicit OD1 operations. The nested canonical codec is mode-specific;
    /// ordinary runtimes reject it before entering an OD1 writer.
    OrderedDialog {
        request: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcCanonicalSyncV2PolicySource {
    ImplicitDefault,
    SignedDeviceChain,
}

impl RuntimeIpcCanonicalSyncV2PolicySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImplicitDefault => "implicit-default",
            Self::SignedDeviceChain => "signed-device-chain",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcCanonicalSyncV2MigrationState {
    LegacyOnly,
    AdvertiseCanonicalV2,
    DualReaderPreferLegacy,
    DualReaderPreferCanonical,
    CanonicalRequired,
}

impl RuntimeIpcCanonicalSyncV2MigrationState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LegacyOnly => "legacy-only",
            Self::AdvertiseCanonicalV2 => "advertise-cbor-v2",
            Self::DualReaderPreferLegacy => "dual-reader-prefer-legacy",
            Self::DualReaderPreferCanonical => "dual-reader-prefer-canonical",
            Self::CanonicalRequired => "canonical-required",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcCanonicalSyncV2Disposition {
    Normal,
    EmergencyContainment,
}

impl RuntimeIpcCanonicalSyncV2Disposition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::EmergencyContainment => "emergency-containment",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcCanonicalSyncV2Permissions {
    pub legacy_reader_enabled: bool,
    pub publish_canonical_capability: bool,
    pub register_canonical_alpn: bool,
    pub accept_new_canonical_session: bool,
    pub initiate_new_canonical_session: bool,
    pub resume_selected_canonical_session: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcCanonicalSyncV2PolicySnapshot {
    pub source: RuntimeIpcCanonicalSyncV2PolicySource,
    pub record_id: Option<String>,
    pub migration_state: RuntimeIpcCanonicalSyncV2MigrationState,
    pub disposition: RuntimeIpcCanonicalSyncV2Disposition,
    pub migration_epoch: u64,
    pub canonical_evidence_id: Option<String>,
    pub permissions: RuntimeIpcCanonicalSyncV2Permissions,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcSyncPathDirection {
    Inbound,
    Outbound,
}

impl RuntimeIpcSyncPathDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcSyncPathProtocol {
    LegacyPostcardV6,
    CanonicalCborV2,
}

impl RuntimeIpcSyncPathProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LegacyPostcardV6 => "legacy-postcard-v6",
            Self::CanonicalCborV2 => "canonical-cbor-v2",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcSyncPathOutcome {
    Completed,
    Paused,
    Interrupted,
    Failed,
}

impl RuntimeIpcSyncPathOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Paused => "paused",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcSyncPathObservation {
    pub sequence: u64,
    pub direction: RuntimeIpcSyncPathDirection,
    pub protocol: RuntimeIpcSyncPathProtocol,
    pub outcome: RuntimeIpcSyncPathOutcome,
    pub peer_endpoint_id: String,
    pub peer_device_id: Option<DeviceId>,
    pub conversation_id: Option<ConversationId>,
    pub selection_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcCanonicalSyncV2RuntimeStatus {
    pub loaded: RuntimeIpcCanonicalSyncV2PolicySnapshot,
    pub configured: RuntimeIpcCanonicalSyncV2PolicySnapshot,
    pub configured_matches_loaded: bool,
    pub restart_required: bool,
    pub observation_capacity: u16,
    pub observations: Vec<RuntimeIpcSyncPathObservation>,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct RuntimeIpcPeerCapabilityCursor {
    contact_id: String,
}

impl RuntimeIpcPeerCapabilityCursor {
    pub fn new(contact_id: String) -> Result<Self> {
        validate_opaque_contact_id(&contact_id)?;
        Ok(Self { contact_id })
    }

    pub fn from_item(item: &RuntimeIpcPeerCapabilityStatusItem) -> Result<Self> {
        Self::new(item.contact_id.clone())
    }

    pub fn contact_id(&self) -> &str {
        &self.contact_id
    }

    pub fn validate(&self) -> Result<()> {
        validate_opaque_contact_id(&self.contact_id)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum RuntimeIpcPeerCapabilityQuarantineReason {
    RequiredInvitationCapabilityMissing,
    RequiredInvitationCapabilityMismatch,
    PinnedCanonicalCapabilityMissing,
    AuthenticatedAuthorityRevisionRegression,
    AuthenticatedTicketEpochRegression,
}

impl RuntimeIpcPeerCapabilityQuarantineReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RequiredInvitationCapabilityMissing => "required-invitation-capability-missing",
            Self::RequiredInvitationCapabilityMismatch => "required-invitation-capability-mismatch",
            Self::PinnedCanonicalCapabilityMissing => "pinned-canonical-capability-missing",
            Self::AuthenticatedAuthorityRevisionRegression => {
                "authenticated-authority-revision-regression"
            }
            Self::AuthenticatedTicketEpochRegression => "authenticated-ticket-epoch-regression",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcPeerCapabilityStatusItem {
    pub contact_id: String,
    pub durable_quarantined_candidate_count: u8,
    pub durable_reasons: Vec<RuntimeIpcPeerCapabilityQuarantineReason>,
    pub scheduler_sync_suppressed: bool,
    pub scheduler_queue_suppressed_count: u16,
    pub network_retry_queue_count: u16,
    pub pending_queue_count: u16,
}

impl RuntimeIpcPeerCapabilityStatusItem {
    fn validate(&self) -> Result<()> {
        validate_opaque_contact_id(&self.contact_id)?;
        ensure!(
            self.durable_quarantined_candidate_count
                <= MAX_RUNTIME_IPC_PEER_CAPABILITY_CANDIDATES_PER_CONTACT,
            "runtime IPC durable quarantine candidate count exceeds the contact bound"
        );
        ensure!(
            self.durable_reasons
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "runtime IPC peer capability reasons are not strictly ordered"
        );
        ensure!(
            (self.durable_quarantined_candidate_count == 0) == self.durable_reasons.is_empty(),
            "runtime IPC durable quarantine count and reasons disagree"
        );
        ensure!(
            self.pending_queue_count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS
                && self.scheduler_queue_suppressed_count
                    <= MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS
                && self.network_retry_queue_count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS
                && self
                    .scheduler_queue_suppressed_count
                    .checked_add(self.network_retry_queue_count)
                    .is_some_and(|count| count <= self.pending_queue_count),
            "runtime IPC peer capability queue counters are inconsistent"
        );
        ensure!(
            self.durable_quarantined_candidate_count != 0
                || self.scheduler_sync_suppressed
                || self.scheduler_queue_suppressed_count != 0
                || self.network_retry_queue_count != 0,
            "runtime IPC peer capability page contains an irrelevant contact"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcPeerCapabilityPage {
    pub capability_store_initialized: bool,
    pub total_relevant_contact_count: u16,
    pub durable_quarantined_contact_count: u16,
    pub scheduler_suppressed_contact_count: u16,
    pub scheduler_suppressed_queue_count: u16,
    pub network_retry_contact_count: u16,
    pub network_retry_queue_count: u16,
    pub items: Vec<RuntimeIpcPeerCapabilityStatusItem>,
    pub next_cursor: Option<RuntimeIpcPeerCapabilityCursor>,
}

impl RuntimeIpcPeerCapabilityPage {
    pub fn validate_for_request(
        &self,
        request_cursor: Option<&RuntimeIpcPeerCapabilityCursor>,
        limit: u16,
    ) -> Result<()> {
        ensure!(
            (1..=MAX_RUNTIME_IPC_PEER_CAPABILITY_PAGE_SIZE).contains(&limit),
            "runtime IPC peer capability page limit must be between 1 and {MAX_RUNTIME_IPC_PEER_CAPABILITY_PAGE_SIZE}"
        );
        if let Some(cursor) = request_cursor {
            cursor.validate()?;
        }
        ensure!(
            self.items.len() <= usize::from(limit),
            "runtime IPC peer capability page exceeds the requested limit"
        );
        ensure!(
            usize::from(self.total_relevant_contact_count) >= self.items.len(),
            "runtime IPC peer capability total is smaller than its page"
        );
        ensure!(
            self.total_relevant_contact_count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_CONTACTS
                && self.durable_quarantined_contact_count
                    <= MAX_RUNTIME_IPC_PEER_CAPABILITY_CONTACTS
                && self.scheduler_suppressed_contact_count
                    <= MAX_RUNTIME_IPC_PEER_CAPABILITY_CONTACTS
                && self.network_retry_contact_count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_CONTACTS,
            "runtime IPC peer capability contact counters exceed their global bound"
        );
        ensure!(
            self.scheduler_suppressed_queue_count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS
                && self.network_retry_queue_count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS
                && self
                    .scheduler_suppressed_queue_count
                    .checked_add(self.network_retry_queue_count)
                    .is_some_and(|count| count <= MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS),
            "runtime IPC peer capability queue counters exceed their global bound"
        );
        ensure!(
            self.durable_quarantined_contact_count <= self.total_relevant_contact_count
                && self.scheduler_suppressed_contact_count <= self.total_relevant_contact_count
                && self.network_retry_contact_count <= self.total_relevant_contact_count,
            "runtime IPC peer capability contact counters exceed the total"
        );
        if !self.capability_store_initialized {
            ensure!(
                self.durable_quarantined_contact_count == 0
                    && self
                        .items
                        .iter()
                        .all(|item| item.durable_quarantined_candidate_count == 0),
                "an absent peer capability store reported durable quarantine"
            );
        }
        for item in &self.items {
            item.validate()?;
        }
        ensure!(
            self.items
                .windows(2)
                .all(|pair| pair[0].contact_id < pair[1].contact_id),
            "runtime IPC peer capability page is not strictly ordered"
        );
        if let (Some(cursor), Some(first)) = (request_cursor, self.items.first()) {
            ensure!(
                cursor.contact_id < first.contact_id,
                "runtime IPC peer capability page did not advance beyond its request cursor"
            );
        }
        match (&self.next_cursor, self.items.last()) {
            (None, _) => {}
            (Some(_), None) => bail!("empty runtime IPC peer capability page has a continuation"),
            (Some(cursor), Some(last)) => {
                cursor.validate()?;
                ensure!(
                    self.items.len() == usize::from(limit),
                    "short runtime IPC peer capability page has a continuation"
                );
                ensure!(
                    cursor.contact_id == last.contact_id,
                    "runtime IPC peer capability continuation does not match the last item"
                );
            }
        }
        Ok(())
    }
}

fn validate_opaque_contact_id(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "runtime IPC opaque contact ID must be 64 lowercase hexadecimal characters"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct RuntimeIpcRequestId([u8; 32]);

impl RuntimeIpcRequestId {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).context("generate runtime IPC request ID")?;
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for RuntimeIpcRequestId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for RuntimeIpcRequestId {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        ensure!(
            value.len() == 64 && value.is_ascii(),
            "runtime IPC request ID must be 64 hexadecimal characters"
        );
        let mut bytes = [0_u8; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            let start = index * 2;
            *byte = u8::from_str_radix(&value[start..start + 2], 16)
                .context("runtime IPC request ID contains non-hexadecimal characters")?;
        }
        Ok(Self(bytes))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct RuntimeIpcConversationCursor {
    conversation_label: String,
    peer_account_id: AccountId,
}

impl RuntimeIpcConversationCursor {
    pub fn new(conversation_label: String, peer_account_id: AccountId) -> Result<Self> {
        let cursor = Self {
            conversation_label,
            peer_account_id,
        };
        cursor.validate()?;
        Ok(cursor)
    }

    pub fn from_summary(summary: &RuntimeIpcConversationSummary) -> Result<Self> {
        Self::new(summary.conversation_label.clone(), summary.peer_account_id)
    }

    pub fn conversation_label(&self) -> &str {
        &self.conversation_label
    }

    pub fn peer_account_id(&self) -> AccountId {
        self.peer_account_id
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.conversation_label.is_empty() && self.conversation_label.len() <= 4_096,
            "runtime IPC conversation cursor label must contain between 1 and 4096 bytes"
        );
        ensure!(
            self.peer_account_id != AccountId::from_bytes([0; 32]),
            "runtime IPC conversation cursor Account ID must be nonzero"
        );
        Ok(())
    }

    pub fn compare_key(&self, label: &str, peer_account_id: AccountId) -> Ordering {
        self.conversation_label
            .as_bytes()
            .cmp(label.as_bytes())
            .then_with(|| {
                self.peer_account_id
                    .as_bytes()
                    .cmp(peer_account_id.as_bytes())
            })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct RuntimeIpcHistoryCursor {
    snapshot_id: [u8; 32],
    before_index: u32,
}

impl RuntimeIpcHistoryCursor {
    pub fn new(snapshot_id: [u8; 32], before_index: u32) -> Self {
        Self {
            snapshot_id,
            before_index,
        }
    }

    pub fn snapshot_id(self) -> [u8; 32] {
        self.snapshot_id
    }

    pub fn before_index(self) -> u32 {
        self.before_index
    }
}

impl fmt::Display for RuntimeIpcHistoryCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.snapshot_id {
            write!(formatter, "{byte:02x}")?;
        }
        write!(formatter, ":{}", self.before_index)
    }
}

impl FromStr for RuntimeIpcHistoryCursor {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (snapshot, index) = value
            .split_once(':')
            .context("runtime IPC history cursor must contain one ':' separator")?;
        ensure!(
            snapshot.len() == 64 && snapshot.is_ascii(),
            "runtime IPC history cursor snapshot must be 64 hexadecimal characters"
        );
        let mut snapshot_id = [0_u8; 32];
        for (position, byte) in snapshot_id.iter_mut().enumerate() {
            let start = position * 2;
            *byte = u8::from_str_radix(&snapshot[start..start + 2], 16)
                .context("runtime IPC history cursor contains non-hexadecimal characters")?;
        }
        let before_index = index
            .parse::<u32>()
            .context("runtime IPC history cursor index is invalid")?;
        Ok(Self::new(snapshot_id, before_index))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcRoutePolicy {
    Auto,
    DirectOnly,
    RelayOnly,
}

impl RuntimeIpcRoutePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::DirectOnly => "direct-only",
            Self::RelayOnly => "relay-only",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcMessagePreview {
    pub event_id: EventId,
    pub author_account_id: AccountId,
    pub body: String,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcEndpointCandidateState {
    Usable,
    Stale,
    Quarantined,
}

impl RuntimeIpcEndpointCandidateState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::Stale => "stale",
            Self::Quarantined => "quarantined",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcEndpointCandidateStatus {
    pub peer_device_id: DeviceId,
    pub primary: bool,
    pub route_policy: RuntimeIpcRoutePolicy,
    pub descriptor_file: PathBuf,
    pub state: RuntimeIpcEndpointCandidateState,
    pub authority_revision: Option<u64>,
    pub publication_channel_id: Option<String>,
    pub observed_publication_generation: Option<u64>,
    pub observed_at_unix_seconds: Option<u64>,
    pub publication_conflict_generation: Option<u64>,
    pub publication_conflict_proof_id: Option<String>,
    pub publication_conflict_detected_at_unix_seconds: Option<u64>,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcConversationSummary {
    pub contact_id: String,
    pub conversation_label: String,
    pub conversation_id: ConversationId,
    pub peer_account_id: AccountId,
    pub peer_device_id: DeviceId,
    pub endpoint_candidate_count: u8,
    pub usable_endpoint_candidate_count: u8,
    pub stale_endpoint_candidate_count: u8,
    pub quarantined_endpoint_candidate_count: u8,
    pub endpoint_candidates: Vec<RuntimeIpcEndpointCandidateStatus>,
    pub route_policy: RuntimeIpcRoutePolicy,
    pub message_count: u32,
    pub latest_message: Option<RuntimeIpcMessagePreview>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcConversationPage {
    pub conversations: Vec<RuntimeIpcConversationSummary>,
    pub next_cursor: Option<RuntimeIpcConversationCursor>,
}

impl RuntimeIpcConversationPage {
    pub fn validate_for_request(
        &self,
        request_cursor: Option<&RuntimeIpcConversationCursor>,
        limit: u16,
    ) -> Result<()> {
        ensure!(
            (1..=MAX_RUNTIME_IPC_CONVERSATION_PAGE_SIZE).contains(&limit),
            "runtime IPC conversation page limit must be between 1 and {MAX_RUNTIME_IPC_CONVERSATION_PAGE_SIZE}"
        );
        if let Some(cursor) = request_cursor {
            cursor.validate()?;
        }
        ensure!(
            self.conversations.len() <= usize::from(limit),
            "runtime IPC conversation page exceeds the requested limit"
        );
        for summary in &self.conversations {
            validate_conversation_summary(summary)?;
        }
        ensure!(
            self.conversations.windows(2).all(|pair| {
                compare_conversation_keys(
                    &pair[0].conversation_label,
                    pair[0].peer_account_id,
                    &pair[1].conversation_label,
                    pair[1].peer_account_id,
                ) == Ordering::Less
            }),
            "runtime IPC conversation page is not strictly ordered"
        );
        if let (Some(cursor), Some(first)) = (request_cursor, self.conversations.first()) {
            ensure!(
                cursor.compare_key(&first.conversation_label, first.peer_account_id)
                    == Ordering::Less,
                "runtime IPC conversation page did not advance beyond its request cursor"
            );
        }
        match (&self.next_cursor, self.conversations.last()) {
            (None, _) => {}
            (Some(_), None) => bail!("empty runtime IPC conversation page has a continuation"),
            (Some(cursor), Some(last)) => {
                cursor.validate()?;
                ensure!(
                    self.conversations.len() == usize::from(limit),
                    "short runtime IPC conversation page has a continuation"
                );
                ensure!(
                    cursor.conversation_label == last.conversation_label
                        && cursor.peer_account_id == last.peer_account_id,
                    "runtime IPC conversation continuation does not match the last summary"
                );
            }
        }
        Ok(())
    }
}

fn compare_conversation_keys(
    left_label: &str,
    left_account_id: AccountId,
    right_label: &str,
    right_account_id: AccountId,
) -> Ordering {
    left_label
        .as_bytes()
        .cmp(right_label.as_bytes())
        .then_with(|| left_account_id.as_bytes().cmp(right_account_id.as_bytes()))
}

fn validate_conversation_summary(summary: &RuntimeIpcConversationSummary) -> Result<()> {
    ensure!(
        !summary.contact_id.is_empty()
            && summary.contact_id.len() <= 4_096
            && !summary.conversation_label.is_empty()
            && summary.conversation_label.len() <= 4_096
            && summary.conversation_id == ConversationId::from_label(&summary.conversation_label)
            && summary.peer_account_id != AccountId::from_bytes([0; 32]),
        "runtime IPC conversation summary identity is invalid"
    );
    ensure!(
        usize::from(summary.endpoint_candidate_count) == summary.endpoint_candidates.len(),
        "runtime IPC conversation endpoint count does not match its candidates"
    );
    let usable = summary
        .endpoint_candidates
        .iter()
        .filter(|candidate| candidate.state == RuntimeIpcEndpointCandidateState::Usable)
        .count();
    let stale = summary
        .endpoint_candidates
        .iter()
        .filter(|candidate| candidate.state == RuntimeIpcEndpointCandidateState::Stale)
        .count();
    let quarantined = summary
        .endpoint_candidates
        .iter()
        .filter(|candidate| candidate.state == RuntimeIpcEndpointCandidateState::Quarantined)
        .count();
    ensure!(
        usize::from(summary.usable_endpoint_candidate_count) == usable
            && usize::from(summary.stale_endpoint_candidate_count) == stale
            && usize::from(summary.quarantined_endpoint_candidate_count) == quarantined,
        "runtime IPC conversation endpoint state counts do not match their candidates"
    );
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcHistoryMessage {
    pub event_id: EventId,
    pub author_account_id: AccountId,
    pub author_device_id: DeviceId,
    pub author_sequence: u64,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcHistoryPage {
    pub conversation_id: ConversationId,
    pub total_messages: u32,
    pub messages: Vec<RuntimeIpcHistoryMessage>,
    pub next_cursor: Option<RuntimeIpcHistoryCursor>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcQueueState {
    Queued,
    Materialized,
    Delivered,
    MailboxPending,
    MailboxStored,
    MailboxExpired,
    MailboxFailed,
}

impl RuntimeIpcQueueState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Materialized => "materialized",
            Self::Delivered => "delivered",
            Self::MailboxPending => "mailbox-pending",
            Self::MailboxStored => "mailbox-stored",
            Self::MailboxExpired => "mailbox-expired",
            Self::MailboxFailed => "mailbox-failed",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcQueueItem {
    pub queue_id: String,
    pub peer_account_id: AccountId,
    pub conversation_id: ConversationId,
    pub state: RuntimeIpcQueueState,
    pub acknowledgement_event_id: Option<EventId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcOutboxStatus {
    pub contact_count: usize,
    pub queue_count: usize,
    pub pending_count: usize,
    pub materialized_count: usize,
    pub delivered_count: usize,
    pub mailbox_pending_count: usize,
    pub mailbox_stored_count: usize,
    pub mailbox_expired_count: usize,
    pub mailbox_failed_count: usize,
    pub retry_state_count: usize,
    pub items: Vec<RuntimeIpcQueueItem>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcMailboxStatus {
    pub local_binding_count: usize,
    pub local_usable_count: usize,
    pub peer_binding_count: usize,
    pub peer_usable_count: usize,
    pub local_update_count: usize,
    pub local_acknowledged_update_count: usize,
    pub local_unacknowledged_update_count: usize,
    pub peer_update_count: usize,
    pub local_revoked_head_count: usize,
    pub peer_revoked_head_count: usize,
    pub dispatch_count: usize,
    pub pending_upload_count: u64,
    pub stored_upload_count: u64,
    pub received_commit_count: u64,
    pub deleted_inbound_count: u64,
    pub expired_dispatch_count: usize,
    pub failed_dispatch_count: usize,
    pub delivery_state: String,
    pub capabilities: Vec<RuntimeIpcMailboxCapabilityStatus>,
}

/// Public, capability-free projection of one verified volunteer provider.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcVolunteerStorageProvider {
    pub offer_id: String,
    pub transport_identity: String,
    pub store_key: String,
    pub policy_class: String,
    pub capacity_hint_bytes: u64,
    pub max_record_bytes: u64,
    pub issued_at_unix_seconds: u64,
    pub expires_at_unix_seconds: u64,
    pub observed_at_unix_seconds: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcVolunteerStorageOfferImport {
    pub outcome: String,
    pub active_provider_count: usize,
    pub provider: RuntimeIpcVolunteerStorageProvider,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcVolunteerStorageProviderSet {
    pub selection_salt: String,
    pub requested: u8,
    pub selected_count: usize,
    pub active_provider_count: usize,
    pub providers: Vec<RuntimeIpcVolunteerStorageProvider>,
}

/// Secret-free lifecycle projection for one current mailbox capability chain.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcMailboxCapabilityStatus {
    pub contact_id: String,
    pub conversation_id: ConversationId,
    pub peer_account_id: AccountId,
    pub peer_device_id: DeviceId,
    pub direction: String,
    pub capability_format: String,
    pub binding_id: String,
    pub update_id: Option<String>,
    pub generation: Option<u64>,
    pub acknowledged: Option<bool>,
    pub revoked: bool,
    pub state: String,
    pub replica_set_discovery: String,
    pub replica_set_commitment_id: Option<String>,
    pub replica_set_store_count: usize,
}

/// Secret-free result of a runtime-owned mailbox lifecycle mutation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcMailboxCapabilityTransition {
    pub contact_id: String,
    pub conversation_id: ConversationId,
    pub peer_account_id: AccountId,
    pub peer_device_id: DeviceId,
    pub binding_id: String,
    pub update_id: String,
    pub generation: u64,
    pub action: String,
    pub delivery_state: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcDeviceDirectoryUpdate {
    pub account_id: AccountId,
    pub local_device_id: DeviceId,
    pub previous_authority_revision: u64,
    pub authority_revision: u64,
    pub active_device_count: usize,
    pub removed_device_ids: Vec<DeviceId>,
    pub ratchet_session_records_retired: usize,
    pub prekey_observations_retired: usize,
    pub pending_unmaterialized_messages: usize,
    pub pending_materialized_messages: usize,
    pub ticket_published: bool,
    pub launch_profile_update_required: bool,
    pub future_recipient_slot_status: String,
    pub preexisting_recipient_slot_status: String,
    pub history_availability_status: String,
    pub directory_status: RuntimeIpcDeviceDirectoryStatus,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcDeviceDirectoryStatus {
    pub account_id: AccountId,
    pub local_device_id: DeviceId,
    pub state_dir: PathBuf,
    pub authority_revision: u64,
    pub active_device_count: usize,
    pub receipt_id: Option<String>,
    pub receipt_generation: Option<u64>,
    pub device_list_digest: String,
    pub applied_device_list_file: PathBuf,
    pub launch_device_list_file: PathBuf,
    pub profile_convergence_status: String,
    pub restart_recovery_status: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcTicketPublication {
    pub contact_id: String,
    pub channel_id: String,
    pub publication_id: String,
    pub publication_generation: u64,
    pub expires_at_unix_seconds: u64,
    pub recipient_device_count: usize,
    pub encrypted_record_bytes: usize,
    pub service_base_url: String,
    pub local_store_status: String,
    pub upload_status: String,
    pub lookup_privacy_status: String,
    pub first_contact_freshness: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcPublicationChannelRotation {
    pub peer_account_id: AccountId,
    pub previous_publication_channel_id: String,
    pub publication_channel_id: String,
    pub publication_channel_epoch: u64,
    pub publication_channel_rotation_id: String,
    pub publication_channel_rotation_store: String,
    pub ticket_file: PathBuf,
    pub ticket_publish_status: String,
    pub runtime_restart_required: bool,
    pub peer_delivery_status: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcPublicationConflictRequest {
    pub publication_conflict_proof_id: String,
    pub publication_conflict_evidence_id: String,
    pub publication_conflict_resolution_request_id: String,
    pub request_artifact_digest: String,
    pub confirmation_code: String,
    pub old_publication_channel_id: String,
    pub new_publication_channel_id: String,
    pub authority_revision: u64,
    pub requested_at_unix_seconds: u64,
    pub request_file: PathBuf,
    pub runtime_restart_required: bool,
    pub next_action: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcPublicationConflictResolution {
    pub publication_conflict_resolution_request_id: String,
    pub publication_conflict_proof_id: String,
    pub publication_conflict_evidence_id: String,
    pub publication_conflict_resolution_id: String,
    pub old_publication_channel_id: String,
    pub new_publication_channel_id: String,
    pub publication_conflict_resolution_store: String,
    pub authorized_at_unix_seconds: u64,
    pub conflict_proof_retained: bool,
    pub runtime_restart_required: bool,
    pub next_action: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcEndpointTicketRefresh {
    pub peer_device_id: DeviceId,
    pub primary: bool,
    pub route_policy: RuntimeIpcRoutePolicy,
    pub descriptor_file: PathBuf,
    pub state: RuntimeIpcEndpointCandidateState,
    pub channel_id: Option<String>,
    pub publication_id: Option<String>,
    pub publication_generation: Option<u64>,
    pub expires_at_unix_seconds: Option<u64>,
    pub publisher_account_id: Option<AccountId>,
    pub authority_revision: Option<u64>,
    pub active_device_count: Option<usize>,
    pub local_observation_status: Option<String>,
    pub descriptor_publish_status: Option<String>,
    pub freshness_status: Option<String>,
    pub first_contact_freshness: Option<String>,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcContactTicketRefresh {
    pub contact_id: String,
    pub endpoint_candidate_count: u8,
    pub refreshed_endpoint_candidate_count: u8,
    pub complete: bool,
    pub results: Vec<RuntimeIpcEndpointTicketRefresh>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcNetworkClass {
    Ethernet,
    Wifi,
    Mobile,
    Unknown,
}

impl RuntimeIpcNetworkClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ethernet => "ethernet",
            Self::Wifi => "wifi",
            Self::Mobile => "mobile",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcTicketAutomationActionStatus {
    pub action: String,
    pub state: String,
    pub last_attempt_unix_seconds: Option<u64>,
    pub last_success_unix_seconds: Option<u64>,
    pub next_attempt_unix_seconds: Option<u64>,
    pub consecutive_failures: u32,
    pub publication_generation: Option<u64>,
    pub expires_at_unix_seconds: Option<u64>,
    pub last_result: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcTicketAutomationStatus {
    pub contact_id: String,
    pub conversation: String,
    pub peer_account_id: AccountId,
    pub enabled: bool,
    pub policy_generation: u64,
    pub service_base_url: String,
    pub ttl_seconds: u64,
    pub refresh_before_seconds: u64,
    pub retry_base_seconds: u64,
    pub retry_max_seconds: u64,
    pub allow_ethernet: bool,
    pub allow_wifi: bool,
    pub allow_mobile: bool,
    pub allow_unknown_network: bool,
    pub current_network: RuntimeIpcNetworkClass,
    pub network_allowed: bool,
    pub execution_scope: String,
    pub os_background_service_enabled: bool,
    pub publish: RuntimeIpcTicketAutomationActionStatus,
    pub refresh: RuntimeIpcTicketAutomationActionStatus,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcEndpointAnnouncementExport {
    pub bundle_id: String,
    pub source_device_id: DeviceId,
    pub recipient_device_id: DeviceId,
    pub authority_revision: u64,
    pub contact_count: usize,
    pub endpoint_count: usize,
    pub observation_count: usize,
    pub publication_conflict_count: usize,
    pub publication_resolution_count: usize,
    pub expires_at_unix_seconds: u64,
    pub output_file: PathBuf,
    pub protection: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcEndpointAnnouncementImport {
    pub bundle_id: String,
    pub source_device_id: DeviceId,
    pub recipient_device_id: DeviceId,
    pub authority_revision: u64,
    pub contact_count: usize,
    pub contact_added_count: usize,
    pub endpoint_count: usize,
    pub endpoint_added_count: usize,
    pub publication_binding_added_count: usize,
    pub observation_evidence_count: usize,
    pub observation_evidence_added_count: usize,
    pub publication_conflict_count: usize,
    pub publication_conflict_added_count: usize,
    pub publication_resolution_count: usize,
    pub publication_resolution_added_count: usize,
    pub descriptor_directory: PathBuf,
    pub authority_status: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcEndpointAnnouncementPush {
    pub bundle_id: String,
    pub source_device_id: DeviceId,
    pub recipient_device_id: DeviceId,
    pub authority_revision: u64,
    pub contact_count: usize,
    pub endpoint_count: usize,
    pub observation_count: usize,
    pub publication_conflict_count: usize,
    pub publication_resolution_count: usize,
    pub encrypted_bundle_bytes: usize,
    pub recipient_contact_added_count: usize,
    pub recipient_endpoint_added_count: usize,
    pub recipient_publication_binding_added_count: usize,
    pub recipient_observation_evidence_added_count: usize,
    pub recipient_publication_conflict_added_count: usize,
    pub recipient_publication_resolution_added_count: usize,
    pub transport_path: String,
    pub acknowledgement_status: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcOwnDeviceAnnouncementAutomationStatus {
    pub recipient_device_id: DeviceId,
    pub enabled: bool,
    pub policy_generation: u64,
    pub recipient_ticket_file: PathBuf,
    pub interval_seconds: u64,
    pub validity_seconds: u64,
    pub retry_base_seconds: u64,
    pub retry_max_seconds: u64,
    pub allow_ethernet: bool,
    pub allow_wifi: bool,
    pub allow_mobile: bool,
    pub allow_unknown_network: bool,
    pub current_network: RuntimeIpcNetworkClass,
    pub network_allowed: bool,
    pub state: String,
    pub last_attempt_unix_seconds: Option<u64>,
    pub last_success_unix_seconds: Option<u64>,
    pub next_attempt_unix_seconds: Option<u64>,
    pub consecutive_failures: u32,
    pub last_bundle_id: Option<String>,
    pub last_transport_path: Option<String>,
    pub execution_scope: String,
    pub os_background_service_enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcOwnDeviceTicketDiscoveryStatus {
    pub recipient_device_id: DeviceId,
    pub enabled: bool,
    pub policy_generation: u64,
    pub service_base_url: String,
    pub ttl_seconds: u64,
    pub refresh_before_seconds: u64,
    pub outbound_channel_id: String,
    pub inbound_channel_id: String,
    pub recipient_ticket_file: PathBuf,
    pub privacy_status: String,
    pub announcement: RuntimeIpcOwnDeviceAnnouncementAutomationStatus,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeIpcOwnDeviceRosterAutomationStatus {
    pub enabled: bool,
    pub policy_generation: u64,
    pub service_base_url: String,
    pub ttl_seconds: u64,
    pub refresh_before_seconds: u64,
    pub interval_seconds: u64,
    pub validity_seconds: u64,
    pub retry_base_seconds: u64,
    pub retry_max_seconds: u64,
    pub allow_ethernet: bool,
    pub allow_wifi: bool,
    pub allow_mobile: bool,
    pub allow_unknown_network: bool,
    pub current_network: RuntimeIpcNetworkClass,
    pub network_allowed: bool,
    pub authority_revision: u64,
    pub active_recipient_count: usize,
    pub configured_recipient_count: usize,
    pub retired_recipient_count: usize,
    pub max_parallel_workflows: u8,
    pub state: String,
    pub execution_scope: String,
    pub os_background_service_enabled: bool,
    pub recipients: Vec<RuntimeIpcOwnDeviceTicketDiscoveryStatus>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RuntimeIpcResponse {
    Pong {
        account_id: AccountId,
        device_id: DeviceId,
    },
    MessageQueued {
        queue_id: String,
        contact_id: String,
        inserted: bool,
    },
    ContactAdded {
        contact_id: String,
        peer_account_id: AccountId,
        peer_device_id: DeviceId,
        endpoint_candidate_count: u8,
        endpoint_candidate_added: bool,
        inserted: bool,
    },
    OutboxStatus(RuntimeIpcOutboxStatus),
    MailboxStatus(RuntimeIpcMailboxStatus),
    VolunteerStorageOfferImported(Box<RuntimeIpcVolunteerStorageOfferImport>),
    VolunteerStorageProviders(Box<RuntimeIpcVolunteerStorageProviderSet>),
    MailboxCapabilityChanged(Box<RuntimeIpcMailboxCapabilityTransition>),
    OwnDeviceDirectoryApplied(Box<RuntimeIpcDeviceDirectoryUpdate>),
    OwnDeviceDirectoryStatus(RuntimeIpcDeviceDirectoryStatus),
    PublicationChannelRotated(Box<RuntimeIpcPublicationChannelRotation>),
    PublicationConflictRequestCreated(Box<RuntimeIpcPublicationConflictRequest>),
    PublicationConflictResponseApplied(Box<RuntimeIpcPublicationConflictResolution>),
    OwnTicketPublished(Box<RuntimeIpcTicketPublication>),
    ContactTicketRefreshed(Box<RuntimeIpcContactTicketRefresh>),
    TicketAutomationConfigured(Box<RuntimeIpcTicketAutomationStatus>),
    TicketAutomationStatus(Vec<RuntimeIpcTicketAutomationStatus>),
    OwnDeviceAnnouncementAutomationConfigured(Box<RuntimeIpcOwnDeviceAnnouncementAutomationStatus>),
    OwnDeviceAnnouncementAutomationStatus(Vec<RuntimeIpcOwnDeviceAnnouncementAutomationStatus>),
    OwnDeviceTicketDiscoveryConfigured(Box<RuntimeIpcOwnDeviceTicketDiscoveryStatus>),
    OwnDeviceTicketDiscoveryStatus(Vec<RuntimeIpcOwnDeviceTicketDiscoveryStatus>),
    OwnDeviceRosterAutomationConfigured(Box<RuntimeIpcOwnDeviceRosterAutomationStatus>),
    OwnDeviceRosterAutomationStatus(Option<Box<RuntimeIpcOwnDeviceRosterAutomationStatus>>),
    ConversationListPage(RuntimeIpcConversationPage),
    HistoryPage(RuntimeIpcHistoryPage),
    ChangeState {
        revision: u64,
        changed: bool,
    },
    ShutdownAccepted,
    Error {
        message: String,
    },
    CanonicalSyncV2RuntimeStatus(Box<RuntimeIpcCanonicalSyncV2RuntimeStatus>),
    PeerCapabilityQuarantinePage(Box<RuntimeIpcPeerCapabilityPage>),
    /// Current-Device-signed response to a nested read-only request.
    PeerReenrollmentRead {
        signed_response: Vec<u8>,
    },
    /// Current-Device-signed response to an explicit mutation request.
    PeerReenrollmentMutation {
        signed_response: Vec<u8>,
    },
    /// Current-Device-signed response to a recipient import-consumption request.
    RecipientImportConsumption {
        signed_response: Vec<u8>,
    },
    OrderedDialog {
        response: Vec<u8>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
struct RuntimeIpcRequest {
    version: u8,
    token: [u8; 32],
    command: RuntimeIpcCommand,
}

pub struct RuntimeIpcWork {
    command: RuntimeIpcCommand,
    response: oneshot::Sender<RuntimeIpcResponse>,
}

impl RuntimeIpcWork {
    pub fn into_parts(self) -> (RuntimeIpcCommand, oneshot::Sender<RuntimeIpcResponse>) {
        (self.command, self.response)
    }
}

pub struct RuntimeIpcServer {
    descriptor_path: PathBuf,
    descriptor: RuntimeIpcDescriptor,
    changes: watch::Sender<u64>,
    accept_task: JoinHandle<()>,
}

impl RuntimeIpcServer {
    pub async fn start(
        descriptor_path: PathBuf,
        account_id: AccountId,
        identity: &DeviceIdentity,
    ) -> Result<(Self, mpsc::Receiver<RuntimeIpcWork>)> {
        Self::start_inner(descriptor_path, account_id, identity, false).await
    }
    /// Fresh OD2 has a smaller queue/wire cap and pre-authentication connection bound.
    pub async fn start_ordered2(
        descriptor_path: PathBuf,
        account_id: AccountId,
        identity: &DeviceIdentity,
    ) -> Result<(Self, mpsc::Receiver<RuntimeIpcWork>)> {
        Self::start_inner(descriptor_path, account_id, identity, true).await
    }
    async fn start_inner(
        descriptor_path: PathBuf,
        account_id: AccountId,
        identity: &DeviceIdentity,
        ordered2: bool,
    ) -> Result<(Self, mpsc::Receiver<RuntimeIpcWork>)> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .context("bind authenticated runtime IPC loopback listener")?;
        let address = listener
            .local_addr()
            .context("read runtime IPC loopback address")?;
        let mut token = [0_u8; 32];
        getrandom::fill(&mut token).context("generate runtime IPC bearer token")?;
        let descriptor = RuntimeIpcDescriptor::new(address, token, account_id, identity)?;
        publish_descriptor(&descriptor_path, &descriptor)?;
        let (sender, receiver) = mpsc::channel(if ordered2 {
            16
        } else {
            REQUEST_CHANNEL_CAPACITY
        });
        let (changes, change_receiver) = watch::channel(0_u64);
        let accept_task = tokio::spawn(run_accept_loop(
            listener,
            token,
            sender,
            change_receiver,
            ordered2,
        ));
        Ok((
            Self {
                descriptor_path,
                descriptor,
                changes,
                accept_task,
            },
            receiver,
        ))
    }

    pub fn address(&self) -> &str {
        &self.descriptor.content.address
    }

    pub fn descriptor(&self) -> &RuntimeIpcDescriptor {
        &self.descriptor
    }

    pub fn publish_change(&self) -> u64 {
        let mut published = 0_u64;
        self.changes.send_modify(|revision| {
            *revision = revision.saturating_add(1);
            published = *revision;
        });
        published
    }

    pub async fn shutdown(self) -> Result<()> {
        self.accept_task.abort();
        let current = load_descriptor(&self.descriptor_path);
        if current
            .as_ref()
            .is_ok_and(|value| value == &self.descriptor)
        {
            fs::remove_file(&self.descriptor_path).with_context(|| {
                format!(
                    "remove stopped runtime IPC descriptor {}",
                    self.descriptor_path.display()
                )
            })?;
        }
        Ok(())
    }
}

impl Drop for RuntimeIpcServer {
    fn drop(&mut self) {
        self.accept_task.abort();
        let current = load_descriptor(&self.descriptor_path);
        if current
            .as_ref()
            .is_ok_and(|value| value == &self.descriptor)
        {
            let _ = fs::remove_file(&self.descriptor_path);
        }
    }
}

pub async fn call(
    descriptor_path: &Path,
    command: RuntimeIpcCommand,
) -> Result<RuntimeIpcResponse> {
    let descriptor = load_descriptor(descriptor_path)?;
    call_descriptor(&descriptor, command, MAX_FRAME_BYTES).await
}

/// Identity checks and transport inputs always use the same verified object.
pub async fn call_with_descriptor(
    descriptor: &RuntimeIpcDescriptor,
    expected: (AccountId, DeviceId),
    command: RuntimeIpcCommand,
) -> Result<RuntimeIpcResponse> {
    descriptor.verify()?;
    ensure!(
        descriptor.account_id() == expected.0 && descriptor.device_id() == expected.1,
        "runtime identity mismatch"
    );
    call_descriptor(descriptor, command, 64 * 1024).await
}
async fn call_descriptor(
    descriptor: &RuntimeIpcDescriptor,
    command: RuntimeIpcCommand,
    cap: usize,
) -> Result<RuntimeIpcResponse> {
    let (address, token) = descriptor.verify()?;
    let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(address))
        .await
        .context("runtime IPC connect timed out")?
        .context("connect to runtime IPC")?;
    let request = RuntimeIpcRequest {
        version: IPC_VERSION,
        token,
        command,
    };
    timeout(IO_TIMEOUT, write_frame(&mut stream, &request))
        .await
        .context("runtime IPC request timed out")??;
    timeout(IO_TIMEOUT, read_frame_limited(&mut stream, cap))
        .await
        .context("runtime IPC response timed out")?
}

async fn run_accept_loop(
    listener: TcpListener,
    expected_token: [u8; 32],
    sender: mpsc::Sender<RuntimeIpcWork>,
    changes: watch::Receiver<u64>,
    ordered2: bool,
) {
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
    loop {
        let Ok((stream, remote)) = listener.accept().await else {
            return;
        };
        if !remote.ip().is_loopback() {
            continue;
        }
        let permit = if ordered2 {
            match permits.clone().try_acquire_owned() {
                Ok(p) => Some(p),
                Err(_) => continue,
            }
        } else {
            None
        };
        let connection_sender = sender.clone();
        let connection_changes = changes.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = serve_connection(
                stream,
                expected_token,
                connection_sender,
                connection_changes,
                ordered2,
            )
            .await;
        });
    }
}

async fn serve_connection(
    mut stream: TcpStream,
    expected_token: [u8; 32],
    sender: mpsc::Sender<RuntimeIpcWork>,
    mut changes: watch::Receiver<u64>,
    ordered2: bool,
) -> Result<()> {
    let request: RuntimeIpcRequest = timeout(
        IO_TIMEOUT,
        read_frame_limited(
            &mut stream,
            if ordered2 {
                32 * 1024 + 128
            } else {
                MAX_FRAME_BYTES
            },
        ),
    )
    .await
    .context("runtime IPC client request timed out")??;
    ensure!(
        request.version == IPC_VERSION,
        "unsupported runtime IPC request"
    );
    ensure!(
        request.token == expected_token,
        "runtime IPC authentication failed"
    );
    let response = if ordered2
        && !matches!(
            &request.command,
            RuntimeIpcCommand::OrderedDialog { .. } | RuntimeIpcCommand::Shutdown
        ) {
        RuntimeIpcResponse::Error {
            message: "UnsupportedProfile: ordinary IPC forbidden in runtime2".into(),
        }
    } else {
        match request.command {
            RuntimeIpcCommand::WaitForChange {
                after_revision,
                timeout_milliseconds,
            } => wait_for_change(&mut changes, after_revision, timeout_milliseconds).await,
            command => {
                let (response_sender, response_receiver) = oneshot::channel();
                timeout(
                    IO_TIMEOUT,
                    sender.send(RuntimeIpcWork {
                        command,
                        response: response_sender,
                    }),
                )
                .await
                .context("runtime IPC actor queue timed out")?
                .context("runtime IPC actor stopped")?;
                timeout(IO_TIMEOUT, response_receiver)
                    .await
                    .context("runtime IPC actor response timed out")?
                    .context("runtime IPC actor dropped its response")?
            }
        }
    };
    timeout(
        IO_TIMEOUT,
        write_frame_limited(
            &mut stream,
            &response,
            if ordered2 { 48 * 1024 } else { MAX_FRAME_BYTES },
        ),
    )
    .await
    .context("runtime IPC client response timed out")??;
    Ok(())
}

async fn wait_for_change(
    changes: &mut watch::Receiver<u64>,
    after_revision: u64,
    timeout_milliseconds: u32,
) -> RuntimeIpcResponse {
    if !(1..=MAX_CHANGE_WAIT_MILLISECONDS).contains(&timeout_milliseconds) {
        return RuntimeIpcResponse::Error {
            message: format!(
                "change wait must be between 1 and {MAX_CHANGE_WAIT_MILLISECONDS} milliseconds"
            ),
        };
    }
    let current = *changes.borrow_and_update();
    if current != after_revision {
        return RuntimeIpcResponse::ChangeState {
            revision: current,
            changed: true,
        };
    }
    match timeout(
        Duration::from_millis(u64::from(timeout_milliseconds)),
        changes.changed(),
    )
    .await
    {
        Ok(Ok(())) => RuntimeIpcResponse::ChangeState {
            revision: *changes.borrow_and_update(),
            changed: true,
        },
        Ok(Err(_)) => RuntimeIpcResponse::Error {
            message: "runtime change publisher stopped".to_owned(),
        },
        Err(_) => {
            let revision = *changes.borrow_and_update();
            RuntimeIpcResponse::ChangeState {
                revision,
                changed: revision != after_revision,
            }
        }
    }
}

fn publish_descriptor(path: &Path, descriptor: &RuntimeIpcDescriptor) -> Result<()> {
    descriptor.verify()?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "create runtime IPC descriptor directory {}",
                parent.display()
            )
        })?;
    }
    let temporary_directory = parent.unwrap_or_else(|| Path::new("."));
    let mut temporary =
        NamedTempFile::new_in(temporary_directory).context("create runtime IPC descriptor")?;
    serde_json::to_writer(&mut temporary, descriptor).context("encode runtime IPC descriptor")?;
    temporary
        .write_all(b"\n")
        .context("finish runtime IPC descriptor")?;
    temporary
        .as_file()
        .sync_all()
        .context("sync runtime IPC descriptor")?;
    let persisted = temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("publish runtime IPC descriptor to {}", path.display()))?;
    persisted
        .sync_all()
        .with_context(|| format!("sync runtime IPC descriptor at {}", path.display()))?;
    Ok(())
}

fn load_descriptor(path: &Path) -> Result<RuntimeIpcDescriptor> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("inspect runtime IPC descriptor {}", path.display()))?;
    ensure!(
        metadata.len() <= MAX_DESCRIPTOR_BYTES,
        "runtime IPC descriptor is too large"
    );
    let mut raw = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(fs::File::open(path)?, MAX_DESCRIPTOR_BYTES + 1),
        &mut raw,
    )?;
    ensure!(
        raw.len() as u64 <= MAX_DESCRIPTOR_BYTES,
        "runtime IPC descriptor grew beyond cap"
    );
    let descriptor: RuntimeIpcDescriptor =
        serde_json::from_slice(&raw).context("decode runtime IPC descriptor")?;
    descriptor.verify()?;
    Ok(descriptor)
}

async fn write_frame<T: Serialize>(stream: &mut TcpStream, value: &T) -> Result<()> {
    write_frame_limited(stream, value, MAX_FRAME_BYTES).await
}
async fn write_frame_limited<T: Serialize>(
    stream: &mut TcpStream,
    value: &T,
    cap: usize,
) -> Result<()> {
    let encoded = postcard::to_allocvec(value).context("encode runtime IPC frame")?;
    ensure!(encoded.len() <= cap, "runtime IPC frame is too large");
    let length = u32::try_from(encoded.len()).context("runtime IPC frame length overflow")?;
    stream
        .write_all(&length.to_be_bytes())
        .await
        .context("write runtime IPC frame length")?;
    stream
        .write_all(&encoded)
        .await
        .context("write runtime IPC frame body")?;
    stream.flush().await.context("flush runtime IPC frame")
}

#[cfg(test)]
async fn read_frame<T: DeserializeOwned>(stream: &mut TcpStream) -> Result<T> {
    read_frame_limited(stream, MAX_FRAME_BYTES).await
}
async fn read_frame_limited<T: DeserializeOwned>(stream: &mut TcpStream, cap: usize) -> Result<T> {
    let mut encoded_length = [0_u8; 4];
    stream
        .read_exact(&mut encoded_length)
        .await
        .context("read runtime IPC frame length")?;
    let length = usize::try_from(u32::from_be_bytes(encoded_length))
        .context("runtime IPC frame length conversion")?;
    if length > cap {
        bail!("runtime IPC frame is too large");
    }
    let mut encoded = vec![0_u8; length];
    stream
        .read_exact(&mut encoded)
        .await
        .context("read runtime IPC frame body")?;
    postcard::from_bytes(&encoded).context("decode runtime IPC frame")
}

#[cfg(test)]
mod tests {
    use std::{error::Error, net::IpAddr};

    use kilogram_identity::AccountRootState;

    use super::*;

    fn launch_settings(directory: &Path) -> Result<RuntimeLaunchSettings> {
        let state_dir = directory.join("state");
        fs::create_dir_all(&state_dir)?;
        Ok(RuntimeLaunchSettings {
            state_dir,
            allowed_requester_account_id: AccountId::from_bytes([3_u8; 32]),
            device_list_file: directory.join("device-list.bin"),
            peer_prekey_pool_files: vec![directory.join("peer-prekeys.bin")],
            ticket_file: Some(directory.join("runtime.ticket")),
            relay_wait_seconds: 15,
            route_policy: RuntimeIpcRoutePolicy::Auto,
            relay_url: None,
            poll_milliseconds: 250,
            retry_base_seconds: 1,
            retry_max_seconds: 60,
            auto_sync_seconds: 30,
            ipc_file: directory.join("runtime.ipc.json"),
            volunteer_storage: None,
        })
    }

    #[test]
    fn launch_profile_round_trips_bounded_volunteer_storage_policy() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let mut settings = launch_settings(directory.path())?;
        settings.volunteer_storage = Some(RuntimeVolunteerStorageSettings::with_limits(
            directory.path().join("volunteer-storage"),
            DEFAULT_VOLUNTEER_STORAGE_LISTEN_PORT,
            DEFAULT_VOLUNTEER_STORAGE_TOTAL_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_ETHERNET_TRANSFER_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_WIFI_TRANSFER_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_MOBILE_TRANSFER_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_UNKNOWN_NETWORK_TRANSFER_BYTES,
        ));
        let profile = RuntimeLaunchProfile::new(settings)?;
        let path = directory.path().join("volunteer.launch.json");
        profile.write_new(&path)?;
        assert_eq!(RuntimeLaunchProfile::load(&path)?, profile);
        let policy = profile
            .settings()
            .volunteer_storage
            .as_ref()
            .context("volunteer storage policy")?;
        assert!(policy.allows(RuntimeIpcNetworkClass::Ethernet));
        assert!(policy.allows(RuntimeIpcNetworkClass::Wifi));
        assert!(!policy.allows(RuntimeIpcNetworkClass::Mobile));
        assert!(!policy.allows(RuntimeIpcNetworkClass::Unknown));
        Ok(())
    }

    #[test]
    fn launch_profile_rejects_unsafe_volunteer_storage_boundaries() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let mut settings = launch_settings(directory.path())?;
        settings.volunteer_storage = Some(RuntimeVolunteerStorageSettings::with_limits(
            settings.state_dir.join("forbidden"),
            DEFAULT_VOLUNTEER_STORAGE_LISTEN_PORT,
            DEFAULT_VOLUNTEER_STORAGE_TOTAL_BYTES,
            DEFAULT_VOLUNTEER_STORAGE_ETHERNET_TRANSFER_BYTES,
            0,
            0,
            0,
        ));
        assert!(RuntimeLaunchProfile::new(settings).is_err());

        let mut settings = launch_settings(directory.path())?;
        settings.volunteer_storage = Some(RuntimeVolunteerStorageSettings::with_limits(
            directory.path().join("disabled"),
            DEFAULT_VOLUNTEER_STORAGE_LISTEN_PORT,
            DEFAULT_VOLUNTEER_STORAGE_TOTAL_BYTES,
            0,
            0,
            0,
            0,
        ));
        assert!(RuntimeLaunchProfile::new(settings).is_err());
        Ok(())
    }

    #[test]
    fn legacy_launch_profile_without_volunteer_field_remains_loadable() -> Result<(), Box<dyn Error>>
    {
        let directory = tempfile::tempdir()?;
        let profile = RuntimeLaunchProfile::new(launch_settings(directory.path())?)?;
        let mut encoded = serde_json::to_value(&profile)?;
        encoded
            .get_mut("settings")
            .and_then(serde_json::Value::as_object_mut)
            .context("profile settings object")?
            .remove("volunteer_storage");
        let path = directory.path().join("legacy.launch.json");
        fs::write(&path, serde_json::to_vec_pretty(&encoded)?)?;
        let loaded = RuntimeLaunchProfile::load(&path)?;
        assert!(loaded.settings().volunteer_storage.is_none());
        Ok(())
    }

    #[test]
    fn launch_profile_round_trip_is_bounded_no_clobber_and_outside_state()
    -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let profile = RuntimeLaunchProfile::new(launch_settings(directory.path())?)?;
        let path = directory.path().join("runtime.launch.json");
        profile.write_new(&path)?;
        assert_eq!(RuntimeLaunchProfile::load(&path)?, profile);
        assert!(profile.write_new(&path).is_err());
        let mut replacement_settings = launch_settings(directory.path())?;
        replacement_settings.auto_sync_seconds = 45;
        let replacement = RuntimeLaunchProfile::new(replacement_settings)?;
        replacement.write_replace(&path)?;
        assert_eq!(RuntimeLaunchProfile::load(&path)?, replacement);
        assert!(
            profile
                .write_new(&profile.settings().state_dir.join("forbidden.json"))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn launch_profile_rejects_relative_authority_paths() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let mut settings = launch_settings(directory.path())?;
        settings.ipc_file = PathBuf::from("relative.ipc.json");
        assert!(RuntimeLaunchProfile::new(settings).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn authenticated_loopback_round_trip_and_cleanup() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let descriptor_path = directory.path().join("runtime.ipc.json");
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let (server, mut receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;
        let client = tokio::spawn({
            let descriptor_path = descriptor_path.clone();
            async move { call(&descriptor_path, RuntimeIpcCommand::Ping).await }
        });
        let work = receiver.recv().await.context("receive loopback IPC work")?;
        let (command, response) = work.into_parts();
        assert_eq!(command, RuntimeIpcCommand::Ping);
        response
            .send(RuntimeIpcResponse::Pong {
                account_id: root.account_id(),
                device_id: identity.device_id(),
            })
            .map_err(|_| anyhow::anyhow!("send test IPC response"))?;
        assert!(matches!(client.await??, RuntimeIpcResponse::Pong { .. }));
        server.shutdown().await?;
        assert!(!descriptor_path.exists());
        Ok(())
    }

    #[tokio::test]
    async fn wrong_token_is_rejected_before_actor_dispatch() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let descriptor_path = directory.path().join("runtime.ipc.json");
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let (server, mut receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;
        let descriptor = load_descriptor(&descriptor_path)?;
        let (address, mut token) = descriptor.verify()?;
        token[0] ^= 1;
        let mut stream = TcpStream::connect(address).await?;
        write_frame(
            &mut stream,
            &RuntimeIpcRequest {
                version: IPC_VERSION,
                token,
                command: RuntimeIpcCommand::Ping,
            },
        )
        .await?;
        assert!(read_frame::<RuntimeIpcResponse>(&mut stream).await.is_err());
        assert!(
            timeout(Duration::from_millis(100), receiver.recv())
                .await
                .is_err()
        );
        server.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn version_32_request_is_rejected_before_actor_dispatch() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let descriptor_path = directory.path().join("runtime.ipc.json");
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let (server, mut receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;
        let descriptor = load_descriptor(&descriptor_path)?;
        let (address, token) = descriptor.verify()?;
        let mut stream = TcpStream::connect(address).await?;
        write_frame(
            &mut stream,
            &RuntimeIpcRequest {
                version: 32,
                token,
                command: RuntimeIpcCommand::Ping,
            },
        )
        .await?;
        assert!(read_frame::<RuntimeIpcResponse>(&mut stream).await.is_err());
        assert!(
            timeout(Duration::from_millis(100), receiver.recv())
                .await
                .is_err()
        );
        server.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn version_33_request_is_rejected_before_actor_dispatch() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let descriptor_path = directory.path().join("runtime.ipc.json");
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let (server, mut receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;
        let descriptor = load_descriptor(&descriptor_path)?;
        let (address, token) = descriptor.verify()?;
        let mut stream = TcpStream::connect(address).await?;
        write_frame(
            &mut stream,
            &RuntimeIpcRequest {
                version: 33,
                token,
                command: RuntimeIpcCommand::Ping,
            },
        )
        .await?;
        assert!(read_frame::<RuntimeIpcResponse>(&mut stream).await.is_err());
        assert!(
            timeout(Duration::from_millis(100), receiver.recv())
                .await
                .is_err()
        );
        server.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn change_wait_is_long_polled_without_blocking_actor() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let descriptor_path = directory.path().join("runtime.ipc.json");
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let (server, mut receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;

        let waiting = tokio::spawn({
            let descriptor_path = descriptor_path.clone();
            async move {
                call(
                    &descriptor_path,
                    RuntimeIpcCommand::WaitForChange {
                        after_revision: 0,
                        timeout_milliseconds: 1_000,
                    },
                )
                .await
            }
        });
        tokio::task::yield_now().await;
        assert_eq!(server.publish_change(), 1);
        assert_eq!(
            waiting.await??,
            RuntimeIpcResponse::ChangeState {
                revision: 1,
                changed: true,
            }
        );
        assert!(
            timeout(Duration::from_millis(100), receiver.recv())
                .await
                .is_err()
        );

        assert_eq!(
            call(
                &descriptor_path,
                RuntimeIpcCommand::WaitForChange {
                    after_revision: 1,
                    timeout_milliseconds: 10,
                },
            )
            .await?,
            RuntimeIpcResponse::ChangeState {
                revision: 1,
                changed: false,
            }
        );
        server.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn old_instance_does_not_remove_replacement_descriptor() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let descriptor_path = directory.path().join("runtime.ipc.json");
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let (first, _first_receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;
        let first_descriptor = load_descriptor(&descriptor_path)?;
        let (second, _second_receiver) =
            RuntimeIpcServer::start(descriptor_path.clone(), root.account_id(), &identity).await?;
        let second_descriptor = load_descriptor(&descriptor_path)?;
        assert_ne!(first_descriptor, second_descriptor);
        first.shutdown().await?;
        assert_eq!(load_descriptor(&descriptor_path)?, second_descriptor);
        second.shutdown().await?;
        assert!(!descriptor_path.exists());
        Ok(())
    }

    #[test]
    fn descriptor_rejects_non_loopback_addresses() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let descriptor = RuntimeIpcDescriptor::new(
            SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 1),
            [7_u8; 32],
            root.account_id(),
            &identity,
        )?;
        assert!(descriptor.verify().is_ok());
        let mut old_version = descriptor.clone();
        old_version.content.version = 30;
        let mut old_signing_bytes = b"kilogram:runtime-ipc-descriptor:v11\0".to_vec();
        old_signing_bytes.extend_from_slice(&postcard::to_allocvec(&old_version.content)?);
        old_version.signature = identity.sign(&old_signing_bytes).to_vec();
        assert!(old_version.verify().is_err());
        let mut tampered = descriptor.clone();
        tampered.content.address = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 2).to_string();
        assert!(tampered.verify().is_err());
        let mut remote = descriptor;
        remote.content.address = SocketAddr::new(IpAddr::from([192, 0, 2, 1]), 1).to_string();
        assert!(remote.verify().is_err());
        Ok(())
    }

    #[test]
    fn version_33_descriptor_signed_with_v14_domain_is_rejected() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = AccountRootState::create(directory.path().join("root"))?;
        let identity = kilogram_identity::DeviceIdentity::generate()?;
        let mut descriptor = RuntimeIpcDescriptor::new(
            SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 1),
            [7_u8; 32],
            root.account_id(),
            &identity,
        )?;
        descriptor.content.version = 33;
        let mut predecessor_signing_bytes = b"kilogram:runtime-ipc-descriptor:v14\0".to_vec();
        predecessor_signing_bytes.extend_from_slice(&postcard::to_allocvec(&descriptor.content)?);
        descriptor.signature = identity.sign(&predecessor_signing_bytes).to_vec();
        assert!(descriptor.verify().is_err());
        Ok(())
    }

    #[test]
    fn request_id_text_round_trips() -> Result<(), Box<dyn Error>> {
        let request_id = RuntimeIpcRequestId::generate()?;
        assert_eq!(
            request_id.to_string().parse::<RuntimeIpcRequestId>()?,
            request_id
        );
        assert!("00".parse::<RuntimeIpcRequestId>().is_err());
        assert!(
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
                .parse::<RuntimeIpcRequestId>()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn conversation_page_requires_exact_monotonic_continuation() -> Result<(), Box<dyn Error>> {
        fn summary(
            label: &str,
            account_byte: u8,
            peer_device_id: DeviceId,
        ) -> RuntimeIpcConversationSummary {
            RuntimeIpcConversationSummary {
                contact_id: format!("{account_byte:064x}"),
                conversation_label: label.to_owned(),
                conversation_id: ConversationId::from_label(label),
                peer_account_id: AccountId::from_bytes([account_byte; 32]),
                peer_device_id,
                endpoint_candidate_count: 1,
                usable_endpoint_candidate_count: 1,
                stale_endpoint_candidate_count: 0,
                quarantined_endpoint_candidate_count: 0,
                endpoint_candidates: vec![RuntimeIpcEndpointCandidateStatus {
                    peer_device_id,
                    primary: true,
                    route_policy: RuntimeIpcRoutePolicy::Auto,
                    descriptor_file: PathBuf::from("peer.ticket"),
                    state: RuntimeIpcEndpointCandidateState::Usable,
                    authority_revision: Some(1),
                    publication_channel_id: None,
                    observed_publication_generation: None,
                    observed_at_unix_seconds: None,
                    publication_conflict_generation: None,
                    publication_conflict_proof_id: None,
                    publication_conflict_detected_at_unix_seconds: None,
                    detail: "usable".to_owned(),
                }],
                route_policy: RuntimeIpcRoutePolicy::Auto,
                message_count: 0,
                latest_message: None,
            }
        }

        let peer_device_id = kilogram_identity::DeviceIdentity::generate()?.device_id();
        let first = summary("a", 1, peer_device_id);
        let second = summary("b", 2, peer_device_id);
        let continuation = RuntimeIpcConversationCursor::from_summary(&second)?;
        let page = RuntimeIpcConversationPage {
            conversations: vec![first.clone(), second.clone()],
            next_cursor: Some(continuation.clone()),
        };
        page.validate_for_request(None, 2)?;

        let request_cursor = RuntimeIpcConversationCursor::from_summary(&first)?;
        RuntimeIpcConversationPage {
            conversations: vec![second.clone()],
            next_cursor: None,
        }
        .validate_for_request(Some(&request_cursor), 2)?;

        let mut wrong_continuation = page.clone();
        wrong_continuation.next_cursor = Some(request_cursor.clone());
        assert!(wrong_continuation.validate_for_request(None, 2).is_err());

        let mut duplicate = page.clone();
        duplicate.conversations[1] = first.clone();
        assert!(duplicate.validate_for_request(None, 2).is_err());

        let short_with_continuation = RuntimeIpcConversationPage {
            conversations: vec![second.clone()],
            next_cursor: Some(continuation),
        };
        assert!(
            short_with_continuation
                .validate_for_request(None, 2)
                .is_err()
        );

        let nonadvancing = RuntimeIpcConversationPage {
            conversations: vec![first],
            next_cursor: None,
        };
        assert!(
            nonadvancing
                .validate_for_request(Some(&request_cursor), 2)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn peer_capability_page_is_bounded_monotonic_and_privacy_preserving()
    -> Result<(), Box<dyn Error>> {
        fn item(
            contact_byte: u8,
            durable: bool,
            scheduler_sync_suppressed: bool,
            scheduler_queue_suppressed_count: u16,
            network_retry_queue_count: u16,
        ) -> RuntimeIpcPeerCapabilityStatusItem {
            RuntimeIpcPeerCapabilityStatusItem {
                contact_id: format!("{contact_byte:064x}"),
                durable_quarantined_candidate_count: u8::from(durable),
                durable_reasons: durable
                    .then_some(
                        RuntimeIpcPeerCapabilityQuarantineReason::PinnedCanonicalCapabilityMissing,
                    )
                    .into_iter()
                    .collect(),
                scheduler_sync_suppressed,
                scheduler_queue_suppressed_count,
                network_retry_queue_count,
                pending_queue_count: scheduler_queue_suppressed_count + network_retry_queue_count,
            }
        }

        let first = item(1, true, false, 0, 0);
        let second = item(2, false, true, 1, 0);
        let third = item(3, false, false, 0, 1);
        let continuation = RuntimeIpcPeerCapabilityCursor::from_item(&second)?;
        let page = RuntimeIpcPeerCapabilityPage {
            capability_store_initialized: true,
            total_relevant_contact_count: 3,
            durable_quarantined_contact_count: 1,
            scheduler_suppressed_contact_count: 1,
            scheduler_suppressed_queue_count: 1,
            network_retry_contact_count: 1,
            network_retry_queue_count: 1,
            items: vec![first.clone(), second.clone()],
            next_cursor: Some(continuation.clone()),
        };
        page.validate_for_request(None, 2)?;

        RuntimeIpcPeerCapabilityPage {
            items: vec![third],
            next_cursor: None,
            ..page.clone()
        }
        .validate_for_request(Some(&continuation), 2)?;

        let command = RuntimeIpcCommand::PeerCapabilityQuarantinePage {
            cursor: Some(continuation),
            limit: 2,
        };
        let encoded = postcard::to_allocvec(&command)?;
        assert_eq!(
            postcard::from_bytes::<RuntimeIpcCommand>(&encoded)?,
            command
        );
        let response = RuntimeIpcResponse::PeerCapabilityQuarantinePage(Box::new(page.clone()));
        let encoded = postcard::to_allocvec(&response)?;
        assert_eq!(
            postcard::from_bytes::<RuntimeIpcResponse>(&encoded)?,
            response
        );
        let public_projection = serde_json::to_string(&response)?;
        for forbidden in [
            "peer_account_id",
            "peer_device_id",
            "queue_id",
            "ticket",
            "endpoint",
            "message",
            "root_secret",
            "device_secret",
        ] {
            assert!(!public_projection.contains(forbidden));
        }

        let mut unordered = page.clone();
        unordered.items.swap(0, 1);
        assert!(unordered.validate_for_request(None, 2).is_err());
        let mut excessive_contacts = page.clone();
        excessive_contacts.total_relevant_contact_count =
            MAX_RUNTIME_IPC_PEER_CAPABILITY_CONTACTS + 1;
        assert!(excessive_contacts.validate_for_request(None, 2).is_err());
        let mut excessive_queue_total = page.clone();
        excessive_queue_total.scheduler_suppressed_queue_count =
            MAX_RUNTIME_IPC_PEER_CAPABILITY_QUEUE_ITEMS;
        excessive_queue_total.network_retry_queue_count = 1;
        assert!(excessive_queue_total.validate_for_request(None, 2).is_err());
        let mut excessive_candidates = page.clone();
        excessive_candidates.items[0].durable_quarantined_candidate_count =
            MAX_RUNTIME_IPC_PEER_CAPABILITY_CANDIDATES_PER_CONTACT + 1;
        assert!(excessive_candidates.validate_for_request(None, 2).is_err());
        let mut overlapping_queue_classes = page.clone();
        overlapping_queue_classes.items[1].network_retry_queue_count = 1;
        assert!(
            overlapping_queue_classes
                .validate_for_request(None, 2)
                .is_err()
        );
        let mut absent_store_with_quarantine = page;
        absent_store_with_quarantine.capability_store_initialized = false;
        assert!(
            absent_store_with_quarantine
                .validate_for_request(None, 2)
                .is_err()
        );
        assert!(RuntimeIpcPeerCapabilityCursor::new("AA".repeat(32)).is_err());
        Ok(())
    }

    #[test]
    fn mailbox_lifecycle_ipc_round_trips_without_capability_secrets() -> Result<(), Box<dyn Error>>
    {
        let peer_account_id = AccountId::from_bytes([8_u8; 32]);
        let peer_device_id = kilogram_identity::DeviceIdentity::generate()?.device_id();
        for command in [
            RuntimeIpcCommand::RevokeMailboxCapability {
                conversation: "ipc-mailbox".to_owned(),
                peer_account_id,
                peer_device_id,
            },
            RuntimeIpcCommand::CreateExactMailboxCapability {
                conversation: "ipc-mailbox".to_owned(),
                peer_account_id,
                peer_device_id,
                valid_for_seconds: 86_400,
            },
            RuntimeIpcCommand::RotateExactMailboxCapability {
                conversation: "ipc-mailbox".to_owned(),
                peer_account_id,
                peer_device_id,
                valid_for_seconds: 86_400,
            },
        ] {
            let encoded = postcard::to_allocvec(&command)?;
            assert_eq!(
                postcard::from_bytes::<RuntimeIpcCommand>(&encoded)?,
                command
            );
        }

        let response = RuntimeIpcResponse::MailboxCapabilityChanged(Box::new(
            RuntimeIpcMailboxCapabilityTransition {
                contact_id: "11".repeat(32),
                conversation_id: ConversationId::from_label("ipc-mailbox"),
                peer_account_id,
                peer_device_id,
                binding_id: "22".repeat(32),
                update_id: "33".repeat(32),
                generation: 2,
                action: "rotated".to_owned(),
                delivery_state: "queued-for-authenticated-runtime-session".to_owned(),
            },
        ));
        let encoded = postcard::to_allocvec(&response)?;
        assert_eq!(
            postcard::from_bytes::<RuntimeIpcResponse>(&encoded)?,
            response
        );
        let public_projection = serde_json::to_string(&response)?;
        for forbidden in [
            "read_capability",
            "write_capability",
            "root_secret",
            "device_secret",
            "encrypted_offer",
        ] {
            assert!(!public_projection.contains(forbidden));
        }

        let capability_status = RuntimeIpcMailboxCapabilityStatus {
            contact_id: "44".repeat(32),
            conversation_id: ConversationId::from_label("ipc-mailbox"),
            peer_account_id,
            peer_device_id,
            direction: "receive".to_owned(),
            capability_format: "v2-exact-volunteer".to_owned(),
            binding_id: "55".repeat(32),
            update_id: Some("66".repeat(32)),
            generation: Some(2),
            acknowledged: Some(false),
            revoked: false,
            state: "rotation-pending".to_owned(),
            replica_set_discovery: "exact-authenticated".to_owned(),
            replica_set_commitment_id: Some("77".repeat(32)),
            replica_set_store_count: 2,
        };
        let encoded = postcard::to_allocvec(&capability_status)?;
        assert_eq!(
            postcard::from_bytes::<RuntimeIpcMailboxCapabilityStatus>(&encoded)?,
            capability_status
        );
        let public_projection = serde_json::to_string(&capability_status)?;
        assert!(public_projection.contains("exact-authenticated"));
        assert!(public_projection.contains("replica_set_commitment_id"));
        for forbidden in ["read_capability", "write_capability", "encrypted_offer"] {
            assert!(!public_projection.contains(forbidden));
        }
        Ok(())
    }

    #[test]
    fn volunteer_provider_ipc_is_bounded_and_capability_free() -> Result<(), Box<dyn Error>> {
        for command in [
            RuntimeIpcCommand::ImportVolunteerStorageOffer {
                encoded_offer: "public-signed-offer".to_owned(),
            },
            RuntimeIpcCommand::SelectVolunteerStorageProviders {
                selection_salt: [7_u8; 32],
                requested: 3,
            },
        ] {
            let encoded = postcard::to_allocvec(&command)?;
            assert_eq!(
                postcard::from_bytes::<RuntimeIpcCommand>(&encoded)?,
                command
            );
        }

        let provider = RuntimeIpcVolunteerStorageProvider {
            offer_id: "11".repeat(32),
            transport_identity: "22".repeat(32),
            store_key: "33".repeat(32),
            policy_class: "bounded-volunteer".to_owned(),
            capacity_hint_bytes: 200 * 1024 * 1024,
            max_record_bytes: 1024 * 1024,
            issued_at_unix_seconds: 1_000,
            expires_at_unix_seconds: 1_900,
            observed_at_unix_seconds: 1_001,
        };
        let response = RuntimeIpcResponse::VolunteerStorageProviders(Box::new(
            RuntimeIpcVolunteerStorageProviderSet {
                selection_salt: "44".repeat(32),
                requested: 3,
                selected_count: 1,
                active_provider_count: 1,
                providers: vec![provider],
            },
        ));
        let encoded = postcard::to_allocvec(&response)?;
        assert_eq!(
            postcard::from_bytes::<RuntimeIpcResponse>(&encoded)?,
            response
        );
        let public_projection = serde_json::to_string(&response)?;
        for forbidden in [
            "mailbox_id",
            "read_capability",
            "write_capability",
            "account_id",
            "device_id",
            "conversation_id",
            "encrypted_offer",
        ] {
            assert!(!public_projection.contains(forbidden));
        }
        Ok(())
    }

    #[test]
    fn endpoint_candidate_quarantine_state_is_explicit() {
        assert_eq!(
            RuntimeIpcEndpointCandidateState::Quarantined.as_str(),
            "quarantined"
        );
    }

    #[test]
    fn history_cursor_text_round_trips_and_rejects_invalid_input() -> Result<(), Box<dyn Error>> {
        let cursor = RuntimeIpcHistoryCursor::new([0xab; 32], 42);
        assert_eq!(
            cursor.to_string().parse::<RuntimeIpcHistoryCursor>()?,
            cursor
        );
        assert!("ab:42".parse::<RuntimeIpcHistoryCursor>().is_err());
        assert!(
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz:42"
                .parse::<RuntimeIpcHistoryCursor>()
                .is_err()
        );
        assert!(
            "abababababababababababababababababababababababababababababababab:not-a-number"
                .parse::<RuntimeIpcHistoryCursor>()
                .is_err()
        );
        Ok(())
    }
}
