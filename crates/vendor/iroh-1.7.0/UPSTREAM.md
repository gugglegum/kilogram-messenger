# Kilogram Direct v2 and Iroh 1.7.0

Only `kilogram-core-v2` uses this workspace path dependency.
Direct requires relay protocol v3, including on custom relay maps.
The source gate checks the local tree separately from registry archives.

The source is the [published crate](https://crates.io/crates/iroh/1.7.0)
with SHA-256 `1a77268a1eee8cc08d4379f5ec1fb141ed801e8d3b002cd2eaa339505dcb0359`.
Its `.cargo_vcs_info.json` identifies the [original tree](https://github.com/n0-computer/iroh/tree/21eba9a79aacee3542db5ca2e820c8414e36f26f/iroh).
Keep the MIT notice from the upstream repository and the included BSD-3
notice for derived code. Use the published build script, library sources,
README and original manifest. The normalized Cargo manifest omits the
standalone example and test targets. Their source and package metadata
are unnecessary for the library build.

## Local changes

* The opt-in `loopback_nat_lab` diagnostic setting keeps only explicit
  loopback aliases as candidates. It prevents shortcuts around the two
  test gateways. It is absent from the normal Direct build. No transport
  or discovery protocol is replaced by the harness.

* The Kilogram Internet transport opts in to `prefer_https_relay`.
  `src/net_report.rs` collects completed HTTPS samples before a QAD
  early exit. `src/net_report/report.rs` retains their order in memory
  across incremental updates until a full report or a network change.
  Keep the original preference when no HTTP sample is available.
  A QUIC address discovery RTT excludes TCP and TLS establishment costs.
  An incremental STUN-only result with a usable prior ranking does
  not trigger a repeat of the full HTTPS scan.
  During a full comparison only the first successful HTTPS sample
  for a given URL is needed. Stop its siblings without cancelling
  other URLs. Hedge at 1.0 and 1.8 s, keeping the 0.2 s start and
  3 s timeout. See `net_report/{probes,reportgen}.rs`.
* On an idle periodic full report with no remote actors, a still-valid
  STUN-only result on the current socket permits a fresh comparison.
  If both servers confirm that same address within 400 ms, omit the
  IPv4 QAD wave once. Never skip two in a row. Do not apply to startup,
  active peer actors, link or relay map changes, HTTPS ranking or IPv6.
* On Windows a ULA may be present without an IPv6 Internet route.
  Before a QAD IPv6 handshake ask Winsock to select a route to this
  exact server using UDP connect without sending data. Only an explicit
  network/host unreachable suppresses this attempt. Recheck every time.
  No other IPv6 destinations, peer paths or LAN traffic are disabled.
* `src/endpoint/route_policy.rs` shares decisions with offline tests.
  `remote_state.rs` merges address notifications for the current QUIC
  connection. NOQ starts a complete new round on every invocation, so
  avoid cancelling a useful round for every additional candidate.
  The first remote targets following an empty round bypass the cooldown.
  So does the first public candidate of each address family on each
  side of a connection. Remember the submitted families across withdrawals
  and port changes. Reconsider traversal when the client owning the
  previous round closes and a replacement connection remains.
* Send mixed Initials concurrently. For the one extra greeting handshake,
  `ConnectOptions::alternative_to` maps the peer and an excluded configured
  relay to a separate mixed address. Filter only that handshake when
  another relay is available. Keep IP paths and the original connection.
  The relay actor must send these Initials via the requested relays even
  when it previously heard the peer on the excluded one. This setting
  has no effect on a single-relay dial or established streams. Local
  relay failures still inform the choice of home relay.
* With `unstable-net-report`, an optional process observer can trace
  transport boundaries in the two-device diagnostic. The consumer
  uses a bounded buffer of phase, time, region and counts, enabled by
  `KILOGRAM_LINK_PHASES=1`. No observer is installed by normal Direct.

* `src/net_report.rs` seeds each live QAD observer with the first
  observation. The subscription belongs to the retained connection, so
  cancelling outstanding probes cannot terminate its address updates.
  Drop connections on loss of the corresponding address family. Preserve
  the existing reset on a full report and never reuse a closed session.
  `src/net_report/metrics.rs` counts probe stages, reuse, loss and changes
  without recording addresses. In the Internet profile, check retained
  sessions once per incremental report. A PING and advancing ACK counters
  provide a bounded liveness hint. This does not prove which packet was
  acknowledged. On silence discard that observer and seek fresh evidence.
* The Kilogram Internet transport explicitly enables `recover_ipv4` with
  port mapping disabled. After losing a previously observed IPv4 and
  exhausting normal discovery, allow one trial per major network epoch.
  `src/socket/transports/ip/renewal.rs` demultiplexes only registered QAD
  destinations to the temporary socket, keeping the NOQ endpoint, ordinary
  peer traffic and relay sessions intact. Commit only after fresh QAD,
  without a network change or an open IP path on any peer. The default,
  fixed ports, custom transports and multiple IPv4 bindings do not opt in.
* `src/net_report/stun.rs` implements explicitly enabled IPv4 fallback
  for that Internet profile without an explicit proxy. Missing QAD can
  trigger two parallel Binding requests on the existing socket to
  `stun.cloudflare.com` and `global.stun.twilio.com` over UDP 3478.
  Both services see the source endpoint. Require distinct /24s, exact
  source and transaction matching, and the same public IP and port.
  Distinguish same-subnet replies and IP-only, port-only or combined
  conflicts. On different mappings try one new pair to the same services
  within the original time limit and binding epoch. No mixing of samples,
  no extra retry for the short idle check or its subsequent fallback.
  This is an unauthenticated candidate for normal path validation.
  Refresh from scratch on regular reports until a full QAD report,
  failure or network change. Expire after 60 seconds at the latest.
  Only fresh QAD can authorize port rotation. The diagnostic comparison
  shares the parser but never feeds its own samples to the candidate set.
* `src/socket/metrics.rs` and the remote actor count NOQ traversal
  requests, accepted rounds and refusal reasons. QUIC frame counters in
  the diagnostic tool come from NOQ itself.
* `src/socket/remote_map/remote_state.rs` waits for address updates when
  there are no local candidates. The existing address subscription owns
  updates for all connections. A fresh QUIC handshake can try known
  relays when the old selection was a relay. Keep a working relay selected
  on a new connection if another connection's preferred relay or IP
  is absent here. Clients still try opening the preferred IP. Preserve
  the old IP connection's own selection until its path actually ends.
  Coalesce the initial empty candidate list for up to 600 ms. Stop
  scheduling traversal once every live connection has the selected IP
  path. Re-arm on its loss or a major network change. NOQ still finishes
  probes already in flight and can validate other paths independently.
  In the Windows Internet profile, prioritize routed Ethernet and Wi-Fi
  IPv4 addresses for the first round, alongside public candidates and
  IPv6. Defer other private IPv4 addresses for up to five seconds if
  there is a matching preferred address. Without a working direct path,
  expand the candidate set. This does not change binding or OS routing.
* `src/socket/transports/relay/actor.rs` uses recent relay failures and
  the HTTP order when available to choose a fallback within the configured
  map. Repeated sends to a known peer without a read arm one health check
  one second after the first batch. Reads cancel it. A pending ping keeps
  its original timeout. The matching pong clears it.
  Stale peer observations expire for the purpose of redirecting dials.
  The state is local to the running endpoint.

* The diagnostic idle sampler counts successful STUN Binding sends at
  the socket. Those bypass the regular Iroh transmit counters. The
  receive counters already include their replies. Measurement adds no
  network requests. TCP, HTTP, WebSocket control and link overhead
  need separate accounting.

## Upgrade

See the [1.7.0 assessment](../../../ai-docs/core-v2/direct-connectivity.md#iroh-170).
Keep the v3 minimum when updating the relay client. Verify the fork
against the published crate before updating the tree hash in policy.
Also run `direct_duplex_prefers_incoming_ip` and
`direct_relay_different_homes` when rebasing.

Compare these files with the next upstream version, including changes to
NOQ address events, QAD observer lifetime, shared path selection, relay actor backoff and ping
deadlines. Remove local changes covered upstream. Check the registry
checksum and licenses again. To retire this copy restore the workspace
dependency, remove the workspace exclusion and refresh the lockfile.
Run the Direct tests through `scripts/test-core-v2.ps1`, especially
`direct_stalled_greeting_reply_and_dial` and
`direct_relay_home_loss_redials_other_server`. Run the separate
`-Mode Scale -Direct -Case direct_qad_reuses_live_observation` check with
its isolated QUIC server and `direct_qad_moves_only_after_fresh_observation`
with loss of all packets from the old source port. Also run
`direct_qad_loses_only_server_replies` and `direct_qad_remaps_external_port`.
Then check relay-only
and IP-enabled connections on two devices. Keep the executable path stable.
