use std::{fmt, net::IpAddr, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use iroh::{
    Endpoint, EndpointAddr, RelayMode, RelayUrl, TransportAddr,
    endpoint::{Builder, Connection, Incoming, RecvStream, SendStream, presets},
};
use kilogram_mailbox::{
    MAX_MAILBOX_PEER_REQUEST_BYTES, MAX_MAILBOX_PEER_RESPONSE_BYTES, MailboxPeerRequest,
    MailboxPeerResponse, SignedMailboxStorageOffer,
};
use kilogram_protocol::{ClientRequest, ServerResponse};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};
pub mod ordered;
pub mod ordered2;
pub mod recovery_discovery;
pub mod recovery_stream;
#[cfg(test)]
mod recovery_discovery_tests;

pub const ALPN: &[u8] = b"kilogram/m0/sync/8";
pub const CANONICAL_SYNC_ALPN_V1: &[u8] = b"kilogram/m1/sync/cbor/1";
pub const CANONICAL_SYNC_ALPN_V2: &[u8] = b"kilogram/m1/sync/cbor/2";
pub const MAILBOX_ALPN: &[u8] = b"kilogram/m0/blind-mailbox/1";
pub const MAX_WIRE_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
pub const WIRE_IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MAILBOX_ENDPOINT_DESCRIPTOR_BYTES: usize = 16 * 1024;
const SELECTED_PATH_LOCAL_DOMAIN_TAG_DOMAIN: &[u8] =
    b"kilogram:selected-path-local-domain-tag:v1\0";

/// Exact wire identifier selected before any synchronization frame is read.
///
/// The canonical identifier is allocated but deliberately not registered by
/// the active runtime yet. Callers must never infer a protocol by inspecting a
/// payload or fall back to Postcard after a canonical decode error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncWireProtocol {
    LegacyPostcardV6,
    CanonicalCborV1,
    CanonicalCborV2,
}

impl SyncWireProtocol {
    pub const fn alpn(self) -> &'static [u8] {
        match self {
            Self::LegacyPostcardV6 => ALPN,
            Self::CanonicalCborV1 => CANONICAL_SYNC_ALPN_V1,
            Self::CanonicalCborV2 => CANONICAL_SYNC_ALPN_V2,
        }
    }

    pub fn from_alpn(alpn: &[u8]) -> Result<Self> {
        if alpn == ALPN {
            return Ok(Self::LegacyPostcardV6);
        }
        if alpn == CANONICAL_SYNC_ALPN_V1 {
            return Ok(Self::CanonicalCborV1);
        }
        if alpn == CANONICAL_SYNC_ALPN_V2 {
            return Ok(Self::CanonicalCborV2);
        }
        bail!("unsupported Kilogram synchronization ALPN")
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::LegacyPostcardV6)
    }
}

/// Controls which transport may carry Kilogram application protocol frames.
///
/// `DirectOnly` deliberately keeps Iroh's relay transport available for connection
/// establishment and NAT traversal. The application must call [`await_route_policy`]
/// before opening or accepting its first protocol stream, so no Kilogram frame is sent
/// until a direct IP path is selected.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutePolicy {
    Auto,
    DirectOnly,
    RelayOnly,
}

impl RoutePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::DirectOnly => "direct-only",
            Self::RelayOnly => "relay-only",
        }
    }

    pub fn accepts(self, path: SelectedPathKind) -> bool {
        match self {
            Self::Auto => true,
            Self::DirectOnly => path == SelectedPathKind::Direct,
            Self::RelayOnly => path == SelectedPathKind::Relay,
        }
    }
}

/// Builds an Iroh endpoint with the transports required by `policy`.
pub fn endpoint_builder(policy: RoutePolicy) -> Builder {
    let builder = Endpoint::builder(presets::N0);
    match policy {
        // Relay remains available to coordinate hole punching. Application traffic is
        // gated by `await_route_policy` until a direct path exists.
        RoutePolicy::Auto | RoutePolicy::DirectOnly => builder,
        // Removing all IP transports makes relay-only strict at the Iroh layer.
        RoutePolicy::RelayOnly => builder.clear_ip_transports(),
    }
}

/// Builds an endpoint and optionally restricts relay selection to one explicit
/// relay URL.
pub fn endpoint_builder_with_relay(policy: RoutePolicy, relay_url: Option<RelayUrl>) -> Builder {
    let builder = endpoint_builder(policy);
    match relay_url {
        Some(relay_url) => builder.relay_mode(RelayMode::custom([relay_url])),
        None => builder,
    }
}

/// Builds a dialing endpoint whose strict relay route is pinned to the remote
/// endpoint's advertised home relay.
///
/// Iroh normally manages relay selection dynamically. Pinning the strict
/// relay-only dialer to the signed ticket avoids selecting a different home
/// relay from the listener while no IP transports are available.
pub fn endpoint_builder_for_remote(policy: RoutePolicy, remote: &EndpointAddr) -> Result<Builder> {
    let builder = endpoint_builder(policy);
    if policy != RoutePolicy::RelayOnly {
        return Ok(builder);
    }

    let relay_urls = remote.relay_urls().cloned().collect::<Vec<_>>();
    ensure!(
        !relay_urls.is_empty(),
        "relay-only remote endpoint has no relay address"
    );
    Ok(builder.relay_mode(RelayMode::custom(relay_urls)))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedPathKind {
    Direct,
    Relay,
    Custom,
}

impl SelectedPathKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relay => "relay",
            Self::Custom => "custom",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedPathLocalDomainKind {
    DirectRemoteIp,
    RelayOrigin,
}

impl SelectedPathLocalDomainKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectRemoteIp => "direct-remote-ip",
            Self::RelayOrigin => "relay-origin",
        }
    }
}

/// An installation-local pseudonym for the selected network path domain.
///
/// The tag is derived with a caller-supplied local subkey. Its consuming byte
/// handoff exists only for local persistence adapters; `Debug` is redacted and
/// callers must not log or place the bytes on a wire.
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SelectedPathLocalDomainTag([u8; 32]);

impl SelectedPathLocalDomainTag {
    pub fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

impl fmt::Debug for SelectedPathLocalDomainTag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SelectedPathLocalDomainTag(<redacted>)")
    }
}

#[derive(Clone, Eq, PartialEq)]
enum SelectedPathLocalDomain {
    DirectRemoteIp(IpAddr),
    RelayOrigin(String),
}

#[derive(Clone, Eq, PartialEq)]
pub struct SelectedPathDiagnostics {
    pub kind: SelectedPathKind,
    pub remote_address: String,
    pub round_trip_time: Duration,
    pub open_paths: usize,
    local_domain: Option<SelectedPathLocalDomain>,
}

impl fmt::Debug for SelectedPathDiagnostics {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SelectedPathDiagnostics")
            .field("kind", &self.kind)
            .field("remote_address", &self.remote_address)
            .field("round_trip_time", &self.round_trip_time)
            .field("open_paths", &self.open_paths)
            .field("has_local_domain", &self.local_domain.is_some())
            .finish()
    }
}

impl SelectedPathDiagnostics {
    /// Derives a non-transferable local tag from the exact selected remote IP
    /// (with its port removed) or relay URL origin. Different tags do not prove
    /// different networks or operators; equality only corroborates one shared
    /// locally observed path domain.
    pub fn local_domain_tag(
        &self,
        local_subkey: &[u8; 32],
    ) -> Option<(SelectedPathLocalDomainKind, SelectedPathLocalDomainTag)> {
        let mut hasher = blake3::Hasher::new_keyed(local_subkey);
        hasher.update(SELECTED_PATH_LOCAL_DOMAIN_TAG_DOMAIN);
        let kind = match &self.local_domain {
            Some(SelectedPathLocalDomain::DirectRemoteIp(IpAddr::V4(address))) => {
                hasher.update(b"direct-ip-v4\0");
                hasher.update(&address.octets());
                SelectedPathLocalDomainKind::DirectRemoteIp
            }
            Some(SelectedPathLocalDomain::DirectRemoteIp(IpAddr::V6(address))) => {
                hasher.update(b"direct-ip-v6\0");
                hasher.update(&address.octets());
                SelectedPathLocalDomainKind::DirectRemoteIp
            }
            Some(SelectedPathLocalDomain::RelayOrigin(origin)) => {
                hasher.update(b"relay-origin\0");
                hasher.update(origin.as_bytes());
                SelectedPathLocalDomainKind::RelayOrigin
            }
            None => return None,
        };
        Some((
            kind,
            SelectedPathLocalDomainTag(*hasher.finalize().as_bytes()),
        ))
    }
}

/// Defer allocating a bounded application/TLS task until the source can reply.
/// A stateless Retry is transport reachability evidence, not peer authentication.
/// The returned Incoming still requires full TLS and application permission.
pub fn retry_unvalidated_incoming(incoming: Incoming) -> Option<Incoming> {
    if incoming.remote_addr_validated() {
        return Some(incoming);
    }
    if let Err(error) = incoming.retry() {
        error.into_incoming().refuse();
    }
    None
}

/// Waits until the selected path satisfies the policy or returns a bounded diagnostic error.
pub async fn await_route_policy(
    connection: &Connection,
    policy: RoutePolicy,
    wait: Duration,
) -> Result<SelectedPathDiagnostics> {
    let deadline = Instant::now() + wait;
    let mut last_path = None;
    loop {
        // A closed connection cannot acquire a usable route. In particular,
        // locator invalidation must release its admission slot/permit promptly
        // instead of retaining this wait for the full route deadline.
        ensure!(
            connection.close_reason().is_none(),
            "connection closed before route selection"
        );
        if let Some(path) = selected_path_snapshot(connection) {
            if policy.accepts(path.kind) {
                return Ok(path);
            }
            last_path = Some(path.kind);
        }
        if Instant::now() >= deadline {
            let selected = last_path.map_or("unknown", SelectedPathKind::as_str);
            bail!(
                "route policy {} was not satisfied within {:.1}s; selected path={selected}",
                policy.as_str(),
                wait.as_secs_f64()
            );
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Waits briefly for relay-to-direct path migration and returns the final snapshot.
pub async fn selected_path_diagnostics(
    connection: &Connection,
    direct_wait: Duration,
) -> Option<SelectedPathDiagnostics> {
    let deadline = Instant::now() + direct_wait;
    loop {
        let diagnostics = selected_path_snapshot(connection);
        if diagnostics
            .as_ref()
            .is_some_and(|path| path.kind == SelectedPathKind::Direct)
            || Instant::now() >= deadline
        {
            return diagnostics;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn selected_path_snapshot(connection: &Connection) -> Option<SelectedPathDiagnostics> {
    let paths = connection.paths();
    let open_paths = paths.len();
    let selected = paths.iter().find(|path| path.is_selected())?;
    let kind = if selected.is_ip() {
        SelectedPathKind::Direct
    } else if selected.is_relay() {
        SelectedPathKind::Relay
    } else {
        SelectedPathKind::Custom
    };
    let local_domain = match selected.remote_addr() {
        TransportAddr::Ip(address) => Some(SelectedPathLocalDomain::DirectRemoteIp(address.ip())),
        TransportAddr::Relay(url) => Some(SelectedPathLocalDomain::RelayOrigin(
            url.origin().ascii_serialization(),
        )),
        _ => None,
    };
    Some(SelectedPathDiagnostics {
        kind,
        remote_address: selected.remote_addr().to_string(),
        round_trip_time: selected.rtt(),
        open_paths,
        local_domain,
    })
}

pub async fn read_client_request(receive: &mut RecvStream) -> Result<ClientRequest> {
    let bytes = timeout(WIRE_IO_TIMEOUT, receive.read_to_end(MAX_WIRE_MESSAGE_BYTES))
        .await
        .with_context(|| wire_timeout_message("read client protocol request"))?
        .context("read client protocol request")?;
    ClientRequest::decode(&bytes).context("decode and verify client protocol request")
}

pub async fn write_client_request(send: &mut SendStream, request: &ClientRequest) -> Result<()> {
    timeout(WIRE_IO_TIMEOUT, send.write_all(&request.encode()?))
        .await
        .with_context(|| wire_timeout_message("send client protocol request"))?
        .context("send client protocol request")?;
    send.finish().context("finish client protocol request")?;
    Ok(())
}

pub async fn read_server_response(receive: &mut RecvStream) -> Result<ServerResponse> {
    let bytes = timeout(WIRE_IO_TIMEOUT, receive.read_to_end(MAX_WIRE_MESSAGE_BYTES))
        .await
        .with_context(|| wire_timeout_message("read server protocol response"))?
        .context("read server protocol response")?;
    ServerResponse::decode(&bytes).context("decode and verify server protocol response")
}

pub async fn write_server_response(send: &mut SendStream, response: &ServerResponse) -> Result<()> {
    write_server_response_frame(send, response).await?;
    let stopped = timeout(WIRE_IO_TIMEOUT, send.stopped())
        .await
        .with_context(|| wire_timeout_message("confirm server protocol response delivery"))?
        .context("confirm server protocol response delivery")?;
    ensure!(
        stopped.is_none(),
        "client stopped the server protocol response stream with code {stopped:?}"
    );
    Ok(())
}

/// Writes an intermediate response whose receipt is proven by a required
/// follow-up request on another stream of the same live connection.
///
/// This deliberately preserves the M1.0.0 stream lifecycle: older peers can
/// wait for the response FIN before they open that follow-up stream. Callers
/// must not use it for the final response before closing a connection.
pub async fn write_intermediate_server_response(
    send: &mut SendStream,
    response: &ServerResponse,
) -> Result<()> {
    write_server_response_frame(send, response).await
}

async fn write_server_response_frame(
    send: &mut SendStream,
    response: &ServerResponse,
) -> Result<()> {
    timeout(WIRE_IO_TIMEOUT, send.write_all(&response.encode()?))
        .await
        .with_context(|| wire_timeout_message("send server protocol response"))?
        .context("send server protocol response")?;
    send.finish().context("finish server protocol response")?;
    Ok(())
}

pub fn encode_mailbox_provider_endpoint(endpoint: &EndpointAddr) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(endpoint).context("encode mailbox provider endpoint")?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_MAILBOX_ENDPOINT_DESCRIPTOR_BYTES,
        "mailbox provider endpoint descriptor size is invalid"
    );
    Ok(bytes)
}

pub fn mailbox_provider_endpoint_from_offer(
    offer: &SignedMailboxStorageOffer,
) -> Result<EndpointAddr> {
    let bytes = offer.provider_endpoint();
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_MAILBOX_ENDPOINT_DESCRIPTOR_BYTES,
        "mailbox provider endpoint descriptor size is invalid"
    );
    serde_json::from_slice(bytes).context("decode mailbox provider endpoint")
}

pub async fn read_mailbox_peer_request(receive: &mut RecvStream) -> Result<MailboxPeerRequest> {
    let bytes = timeout(
        WIRE_IO_TIMEOUT,
        receive.read_to_end(MAX_MAILBOX_PEER_REQUEST_BYTES),
    )
    .await
    .with_context(|| wire_timeout_message("read blind mailbox peer request"))?
    .context("read blind mailbox peer request")?;
    MailboxPeerRequest::decode_and_verify(&bytes)
        .context("decode and authenticate blind mailbox peer request")
}

pub async fn write_mailbox_peer_request(
    send: &mut SendStream,
    request: &MailboxPeerRequest,
) -> Result<()> {
    timeout(WIRE_IO_TIMEOUT, send.write_all(&request.encode()?))
        .await
        .with_context(|| wire_timeout_message("send blind mailbox peer request"))?
        .context("send blind mailbox peer request")?;
    send.finish().context("finish blind mailbox peer request")?;
    Ok(())
}

pub async fn read_mailbox_peer_response(
    receive: &mut RecvStream,
    request: &MailboxPeerRequest,
) -> Result<MailboxPeerResponse> {
    let bytes = timeout(
        WIRE_IO_TIMEOUT,
        receive.read_to_end(MAX_MAILBOX_PEER_RESPONSE_BYTES),
    )
    .await
    .with_context(|| wire_timeout_message("read blind mailbox peer response"))?
    .context("read blind mailbox peer response")?;
    MailboxPeerResponse::decode_and_verify(&bytes, request)
        .context("decode and bind blind mailbox peer response")
}

pub async fn write_mailbox_peer_response(
    send: &mut SendStream,
    request: &MailboxPeerRequest,
    response: &MailboxPeerResponse,
) -> Result<()> {
    timeout(WIRE_IO_TIMEOUT, send.write_all(&response.encode(request)?))
        .await
        .with_context(|| wire_timeout_message("send blind mailbox peer response"))?
        .context("send blind mailbox peer response")?;
    send.finish()
        .context("finish blind mailbox peer response")?;
    let stopped = timeout(WIRE_IO_TIMEOUT, send.stopped())
        .await
        .with_context(|| wire_timeout_message("confirm blind mailbox peer response delivery"))?
        .context("confirm blind mailbox peer response delivery")?;
    ensure!(
        stopped.is_none(),
        "blind mailbox peer stopped the response stream with code {stopped:?}"
    );
    Ok(())
}

fn wire_timeout_message(operation: &str) -> String {
    format!(
        "{operation} timed out after {:.1}s",
        WIRE_IO_TIMEOUT.as_secs_f64()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::{Endpoint, SecretKey, TransportAddr, endpoint::presets};
    use kilogram_mailbox::MailboxStoreIdentity;

    #[test]
    fn strict_route_policies_accept_only_the_requested_path() {
        assert!(RoutePolicy::Auto.accepts(SelectedPathKind::Direct));
        assert!(RoutePolicy::Auto.accepts(SelectedPathKind::Relay));
        assert!(RoutePolicy::DirectOnly.accepts(SelectedPathKind::Direct));
        assert!(!RoutePolicy::DirectOnly.accepts(SelectedPathKind::Relay));
        assert!(RoutePolicy::RelayOnly.accepts(SelectedPathKind::Relay));
        assert!(!RoutePolicy::RelayOnly.accepts(SelectedPathKind::Direct));
    }

    #[test]
    fn route_policy_uses_stable_ticket_names() -> Result<()> {
        assert_eq!(serde_json::to_string(&RoutePolicy::Auto)?, "\"auto\"");
        assert_eq!(
            serde_json::to_string(&RoutePolicy::DirectOnly)?,
            "\"direct-only\""
        );
        assert_eq!(
            serde_json::to_string(&RoutePolicy::RelayOnly)?,
            "\"relay-only\""
        );
        Ok(())
    }

    #[test]
    fn synchronization_alpns_are_exact_distinct_and_fail_closed() -> Result<()> {
        assert_eq!(
            SyncWireProtocol::from_alpn(ALPN)?,
            SyncWireProtocol::LegacyPostcardV6
        );
        assert_eq!(
            SyncWireProtocol::from_alpn(CANONICAL_SYNC_ALPN_V1)?,
            SyncWireProtocol::CanonicalCborV1
        );
        assert_eq!(
            SyncWireProtocol::from_alpn(CANONICAL_SYNC_ALPN_V2)?,
            SyncWireProtocol::CanonicalCborV2
        );
        assert_eq!(SyncWireProtocol::LegacyPostcardV6.alpn(), ALPN);
        assert_eq!(
            SyncWireProtocol::CanonicalCborV1.alpn(),
            CANONICAL_SYNC_ALPN_V1
        );
        assert_eq!(
            SyncWireProtocol::CanonicalCborV2.alpn(),
            CANONICAL_SYNC_ALPN_V2
        );
        assert!(SyncWireProtocol::LegacyPostcardV6.is_active());
        assert!(!SyncWireProtocol::CanonicalCborV1.is_active());
        assert!(!SyncWireProtocol::CanonicalCborV2.is_active());
        assert_ne!(ALPN, CANONICAL_SYNC_ALPN_V1);
        assert_ne!(ALPN, CANONICAL_SYNC_ALPN_V2);
        assert_ne!(CANONICAL_SYNC_ALPN_V1, CANONICAL_SYNC_ALPN_V2);
        assert!(SyncWireProtocol::from_alpn(b"kilogram/m1/sync/cbor").is_err());
        assert!(SyncWireProtocol::from_alpn(b"kilogram/m1/sync/cbor/3").is_err());
        Ok(())
    }

    #[test]
    fn relay_only_dialer_requires_a_remote_relay() -> Result<()> {
        let endpoint_id = SecretKey::generate().public();
        let remote_without_relay = EndpointAddr::new(endpoint_id);
        let remote_with_relay = EndpointAddr::new(endpoint_id)
            .with_relay_url("https://euc1-1.relay.n0.iroh.link./".parse()?);

        assert!(endpoint_builder_for_remote(RoutePolicy::Auto, &remote_without_relay).is_ok());
        assert!(
            endpoint_builder_for_remote(RoutePolicy::RelayOnly, &remote_without_relay).is_err()
        );
        assert!(endpoint_builder_for_remote(RoutePolicy::RelayOnly, &remote_with_relay).is_ok());
        Ok(())
    }

    #[test]
    fn signed_mailbox_offer_carries_a_bounded_iroh_endpoint() -> Result<()> {
        let endpoint_id = SecretKey::generate().public();
        let endpoint = EndpointAddr::new(endpoint_id)
            .with_relay_url("https://euc1-1.relay.n0.iroh.link./".parse()?);
        let identity = MailboxStoreIdentity::from_secret_bytes([9_u8; 32]);
        let offer = identity.storage_offer(
            encode_mailbox_provider_endpoint(&endpoint)?,
            200 * 1024 * 1024,
            1024 * 1024,
            1_000,
            300,
        )?;
        offer.verify_at(1_001)?;
        assert_eq!(mailbox_provider_endpoint_from_offer(&offer)?, endpoint);
        Ok(())
    }

    fn path_diagnostics(address: TransportAddr) -> SelectedPathDiagnostics {
        let (kind, local_domain) = match &address {
            TransportAddr::Ip(address) => (
                SelectedPathKind::Direct,
                Some(SelectedPathLocalDomain::DirectRemoteIp(address.ip())),
            ),
            TransportAddr::Relay(url) => (
                SelectedPathKind::Relay,
                Some(SelectedPathLocalDomain::RelayOrigin(
                    url.origin().ascii_serialization(),
                )),
            ),
            _ => (SelectedPathKind::Custom, None),
        };
        SelectedPathDiagnostics {
            kind,
            remote_address: address.to_string(),
            round_trip_time: Duration::ZERO,
            open_paths: 1,
            local_domain,
        }
    }

    #[test]
    fn local_path_domain_tags_strip_direct_ports_and_relay_paths() -> Result<()> {
        let key = [7_u8; 32];
        let direct_a = path_diagnostics(TransportAddr::Ip("203.0.113.9:41000".parse()?));
        let direct_b = path_diagnostics(TransportAddr::Ip("203.0.113.9:51000".parse()?));
        let direct_other = path_diagnostics(TransportAddr::Ip("203.0.113.10:41000".parse()?));
        assert_eq!(
            direct_a.local_domain_tag(&key),
            direct_b.local_domain_tag(&key)
        );
        assert_ne!(
            direct_a.local_domain_tag(&key),
            direct_other.local_domain_tag(&key)
        );

        let relay_a = path_diagnostics(TransportAddr::Relay(
            "https://relay.example./first".parse()?,
        ));
        let relay_b = path_diagnostics(TransportAddr::Relay(
            "https://relay.example./second".parse()?,
        ));
        let relay_other =
            path_diagnostics(TransportAddr::Relay("https://other.example./".parse()?));
        assert_eq!(
            relay_a.local_domain_tag(&key),
            relay_b.local_domain_tag(&key)
        );
        assert_ne!(
            relay_a.local_domain_tag(&key),
            relay_other.local_domain_tag(&key)
        );
        Ok(())
    }

    #[test]
    fn local_path_domain_tags_are_installation_scoped_and_redacted() -> Result<()> {
        let path = path_diagnostics(TransportAddr::Ip("198.51.100.8:443".parse()?));
        let first = path.local_domain_tag(&[1_u8; 32]).context("first tag")?;
        let second = path.local_domain_tag(&[2_u8; 32]).context("second tag")?;
        assert_ne!(first, second);
        let rendered = format!("{:?}", first.1);
        let raw = first
            .1
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains(&raw));
        Ok(())
    }

    #[tokio::test]
    async fn bidirectional_response_larger_than_one_packet_is_delivered() -> Result<()> {
        const TEST_ALPN: &[u8] = b"kilogram/test/bi-response/1";
        let server = Endpoint::builder(presets::Minimal)
            .clear_ip_transports()
            .clear_relay_transports()
            .bind_addr("127.0.0.1:0")?
            .alpns(vec![TEST_ALPN.to_vec()])
            .bind()
            .await?;
        let client = Endpoint::builder(presets::Minimal)
            .clear_ip_transports()
            .clear_relay_transports()
            .bind_addr("127.0.0.1:0")?
            .bind()
            .await?;
        let expected = vec![0x5a_u8; 8_123];
        let server_socket = server
            .bound_sockets()
            .into_iter()
            .next()
            .context("test server did not bind a loopback socket")?;
        let server_addr = EndpointAddr::new(server.id()).with_ip_addr(server_socket);
        let server_response = expected.clone();
        let server_task = tokio::spawn({
            let server = server.clone();
            async move {
                let connection = server
                    .accept()
                    .await
                    .context("accept test connection")?
                    .await
                    .context("complete test handshake")?;
                let (mut send, mut receive) = connection.accept_bi().await?;
                let request = receive.read_to_end(1024).await?;
                ensure!(request == b"inventory");
                send.write_all(&server_response).await?;
                send.finish()?;
                let stopped = send.stopped().await?;
                ensure!(stopped.is_none());
                Ok::<_, anyhow::Error>(())
            }
        });

        let connection = client.connect(server_addr, TEST_ALPN).await?;
        let (mut send, mut receive) = connection.open_bi().await?;
        send.write_all(b"inventory").await?;
        send.finish()?;
        let actual = receive.read_to_end(16 * 1024).await?;
        ensure!(actual == expected);
        server_task.await??;
        client.close().await;
        server.close().await;
        Ok(())
    }
}
