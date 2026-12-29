use iroh_metrics::{Counter, MetricsGroup};
use serde::{Deserialize, Serialize};

/// Enum of metrics for the module
#[derive(Debug, Default, MetricsGroup, Serialize, Deserialize)]
#[metrics(name = "net_report")]
#[non_exhaustive]
pub struct Metrics {
    /// Periodic idle IPv4 comparisons covered by fresh matching STUN.
    pub qad4_deferred: Counter,
    /// IPv6 QAD handshakes avoided on a Windows no-route result.
    pub qad6_no_route: Counter,
    /// Two-server IPv4 comparisons on the current socket.
    pub stun4_checks: Counter,
    /// Binding request payload sent outside the normal QUIC transmit counter.
    pub stun4_sent_bytes: Counter,
    /// Matched publicly routable responses, before consensus.
    pub stun4_replies: Counter,
    /// Comparisons yielding a candidate.
    pub stun4_agreed: Counter,
    /// Two replies with inconsistent mappings or insufficient independence.
    pub stun4_conflicts: Counter,
    /// Both services resolved into the same /24.
    pub stun4_same_network: Counter,
    /// Mapped IPv4 addresses differed, ports matched.
    pub stun4_diff_ip: Counter,
    /// Mapped ports differed, IPv4 addresses matched.
    pub stun4_diff_port: Counter,
    /// Both components differed.
    pub stun4_diff_both: Counter,
    /// Additional comparisons after two different valid mappings.
    pub stun4_rechecks: Counter,
    /// Additional comparisons yielding a fresh agreement.
    pub stun4_recovered: Counter,
    /// The two different mappings were both reproduced on recheck.
    pub stun4_repeat_split: Counter,
    /// Lost IPv4, attempted one speculative binding.
    pub qad4_refresh_started: Counter,
    /// Dedicated IPv4 probe tasks on speculative sockets.
    pub qad4_refresh_probes: Counter,
    /// Speculative binding replaced the active socket after verified QAD.
    pub qad4_refresh_ok: Counter,
    /// Kept an existing path, stale report or already attempted on this link.
    pub qad4_refresh_skipped: Counter,
    /// Number of reports executed by net_report, including full reports.
    pub reports: Counter,
    /// Number of full reports executed by net_report
    pub reports_full: Counter,
    /// Active IPv4 QAD connections with a known NOQ address but no cached report.
    pub qad4_empty: Counter,
    /// IPv4 reports sourced from the current QAD connection.
    pub qad4_reused: Counter,
    /// Retained IPv4 observers discarded after a silent ACK window.
    pub qad4_unresponsive: Counter,
    /// Retained IPv6 observers discarded after a silent ACK window.
    pub qad6_unresponsive: Counter,
    /// Previously retained IPv4 QAD connections found closed.
    pub qad4_closed: Counter,
    /// Retained IPv4 connections closed with a QUIC timeout.
    pub qad4_idle: Counter,
    /// Keepalive and recovery PING frames on retained IPv4 sessions later found closed.
    pub qad4_closed_ping: Counter,
    /// Datagrams received after initial discovery on those closed sessions.
    pub qad4_closed_rx: Counter,
    /// Datagrams transmitted after initial discovery on those closed sessions.
    pub qad4_closed_tx: Counter,
    /// Transitions to an IPv4 mapping from a report with none.
    pub qad4_found: Counter,
    /// IPv4 observations missing from the next report.
    pub qad4_lost: Counter,
    /// Changes to the observed IPv4 address between consecutive observations.
    pub qad4_ip_changes: Counter,
    /// Changes to the observed port between consecutive IPv4 observations.
    pub qad4_port_changes: Counter,
    /// IPv4 QAD probes started, including those later cancelled.
    pub qad4_started: Counter,
    /// IPv4 probes that reached QUIC dial after resolving the destination.
    pub qad4_dial: Counter,
    /// IPv4 probes whose QUIC handshake completed before address discovery.
    pub qad4_connected: Counter,
    /// Successful IPv4 QAD probes.
    pub qad4_ok: Counter,
    /// IPv4 QAD probes timed out.
    pub qad4_timeout: Counter,
    /// IPv4 probes without a resolved server address.
    pub qad4_resolve: Counter,
    /// IPv4 probes with QUIC setup errors.
    pub qad4_quic: Counter,
    /// Other IPv4 probe errors.
    pub qad4_other: Counter,
    /// IPv6 reports sourced from the current QAD connection.
    pub qad6_reused: Counter,
    /// Number of port mapping attempts.
    pub portmap_attempts: Counter,
    /// Number of times an external address was obtained via port mapping.
    pub portmap_external_address_updated: Counter,
}
