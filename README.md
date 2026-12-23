# Kilogram

Kilogram is an experimental peer-to-peer messenger intended to provide
end-to-end encryption. The protocol is currently at the architecture,
authorization, and transport proof-of-concept stage. Do not use it for
sensitive communication.

## Security status

Kilogram M1.0.0 is a Windows technical proof of concept, not a production
security release. It has not received an independent security audit and must
not be relied on for sensitive or high-risk communication. Please read
[`SECURITY.md`](SECURITY.md) before reporting a suspected vulnerability and do
not publish exploitable details in a public issue.

## License

Unless a file states otherwise, the Kilogram source code in this repository,
including the source snapshot identified by the `M1.0.0` tag, is licensed
under the GNU Affero General Public License, version 3 or any later version
(`AGPL-3.0-or-later`). See [`LICENSE`](LICENSE) for the complete terms.

The project goals and draft architecture are documented in
[`docs/RFC-0001-core-architecture.md`](docs/RFC-0001-core-architecture.md).
The accepted scope and limitations of the M1.0.0 Windows technical proof of
concept are documented in
[`docs/RFC-0123-m1-technical-poc-acceptance.md`](docs/RFC-0123-m1-technical-poc-acceptance.md).
The implemented Account Root / device authority slice is specified in
[`docs/RFC-0002-account-device-authority.md`](docs/RFC-0002-account-device-authority.md).
The implemented M0 conversation authorization slice is specified in
[`docs/RFC-0003-conversation-membership.md`](docs/RFC-0003-conversation-membership.md).
The implemented pairwise HPKE payload spike is specified in
[`docs/RFC-0004-pairwise-hpke-payload.md`](docs/RFC-0004-pairwise-hpke-payload.md).
The local-history separation required before a ratchet is specified in
[`docs/RFC-0005-local-encrypted-history-projection.md`](docs/RFC-0005-local-encrypted-history-projection.md).
The authenticated persistent ratchet spike is specified in
[`docs/RFC-0006-pairwise-double-ratchet.md`](docs/RFC-0006-pairwise-double-ratchet.md).
The signed account device-list and ratchet fan-out slice is specified in
[`docs/RFC-0007-multi-device-ratchet-fanout.md`](docs/RFC-0007-multi-device-ratchet-fanout.md).
The authenticated same-account history recovery slice is specified in
[`docs/RFC-0008-authenticated-history-rewrap.md`](docs/RFC-0008-authenticated-history-rewrap.md).
The authenticated prekey-pool and concurrent-initiation slice is specified in
[`docs/RFC-0009-authenticated-prekey-pools.md`](docs/RFC-0009-authenticated-prekey-pools.md).
The crash-consistent local state transaction is specified in
[`docs/RFC-0010-crash-consistent-local-state.md`](docs/RFC-0010-crash-consistent-local-state.md).
The consent-gated network history recovery flow is specified in
[`docs/RFC-0011-network-history-rewrap.md`](docs/RFC-0011-network-history-rewrap.md).
The resumable authenticated history-recovery flow is specified in
[`docs/RFC-0012-resumable-history-recovery.md`](docs/RFC-0012-resumable-history-recovery.md).
The encrypted transactional shadow-vault migration is specified in
[`docs/RFC-0013-encrypted-transactional-state-vault.md`](docs/RFC-0013-encrypted-transactional-state-vault.md).
The recoverable live shadow dual-write is specified in
[`docs/RFC-0014-recoverable-shadow-dual-write.md`](docs/RFC-0014-recoverable-shadow-dual-write.md).
The typed incremental encrypted mirror is specified in
[`docs/RFC-0015-typed-incremental-shadow-repositories.md`](docs/RFC-0015-typed-incremental-shadow-repositories.md).
The first immutable vault primary-read canary is specified in
[`docs/RFC-0016-immutable-vault-primary-read-canary.md`](docs/RFC-0016-immutable-vault-primary-read-canary.md).
The vault-primary history-rewrap source cutover is specified in
[`docs/RFC-0017-vault-primary-history-rewrap.md`](docs/RFC-0017-vault-primary-history-rewrap.md).
The command-local vault-primary sync overlay is specified in
[`docs/RFC-0018-command-local-sync-read-overlay.md`](docs/RFC-0018-command-local-sync-read-overlay.md).
The vault-primary transaction checkpoint is specified in
[`docs/RFC-0019-vault-primary-transaction-checkpoint.md`](docs/RFC-0019-vault-primary-transaction-checkpoint.md).
The typed journal delta and mutable sequence canary are specified in
[`docs/RFC-0020-typed-journal-delta-and-mutable-sequence.md`](docs/RFC-0020-typed-journal-delta-and-mutable-sequence.md).
The DB-primary ratchet workspace and registered append contract are specified in
[`docs/RFC-0021-db-primary-ratchet-workspace-and-registered-appends.md`](docs/RFC-0021-db-primary-ratchet-workspace-and-registered-appends.md).
Repository-owned write receipts and the authenticated incremental manifest
index are specified in
[`docs/RFC-0022-repository-write-receipts-and-manifest-index.md`](docs/RFC-0022-repository-write-receipts-and-manifest-index.md).
The DB-primary authority/contact trust repository is specified in
[`docs/RFC-0023-db-primary-trust-repository.md`](docs/RFC-0023-db-primary-trust-repository.md).
The versioned protected vault-key envelope is specified in
[`docs/RFC-0024-protected-vault-key-provider.md`](docs/RFC-0024-protected-vault-key-provider.md).
Portable vault-key recovery and the external rollback witness are specified in
[`docs/RFC-0025-portable-vault-key-recovery-and-rollback-witness.md`](docs/RFC-0025-portable-vault-key-recovery-and-rollback-witness.md).
DB-primary and DB-only device identity are specified in
[`docs/RFC-0026-db-primary-device-identity.md`](docs/RFC-0026-db-primary-device-identity.md)
and [`docs/RFC-0027-db-only-device-identity-layout.md`](docs/RFC-0027-db-only-device-identity-layout.md).
The bounded multi-page recovery coordinator is specified in
[`docs/RFC-0028-bounded-multi-page-history-recovery-session.md`](docs/RFC-0028-bounded-multi-page-history-recovery-session.md).
The compact signed recovery device link is specified in
[`docs/RFC-0029-signed-history-recovery-device-link.md`](docs/RFC-0029-signed-history-recovery-device-link.md).
The bounded PNG/JPEG QR ceremony is specified in
[`docs/RFC-0030-bounded-history-recovery-qr-ceremony.md`](docs/RFC-0030-bounded-history-recovery-qr-ceremony.md).
The opt-in authenticated LAN recovery discovery slice is specified in
[`docs/RFC-0031-authenticated-lan-recovery-discovery.md`](docs/RFC-0031-authenticated-lan-recovery-discovery.md).
The consent-bound retry coordinator is specified in
[`docs/RFC-0032-consent-bound-history-recovery-scheduler.md`](docs/RFC-0032-consent-bound-history-recovery-scheduler.md).
Persistent signed scheduler state is specified in
[`docs/RFC-0033-persistent-history-recovery-scheduler-state.md`](docs/RFC-0033-persistent-history-recovery-scheduler-state.md).
The first native Windows recovery platform context is specified in
[`docs/RFC-0034-windows-recovery-platform-context.md`](docs/RFC-0034-windows-recovery-platform-context.md).
The bounded event-driven Windows recovery worker is specified in
[`docs/RFC-0035-bounded-windows-recovery-worker.md`](docs/RFC-0035-bounded-windows-recovery-worker.md).
The first long-lived multi-session messaging runtime is specified in
[`docs/RFC-0036-long-lived-messaging-runtime.md`](docs/RFC-0036-long-lived-messaging-runtime.md).
The persistent signed contact and durable runtime outbox are specified in
[`docs/RFC-0037-persistent-runtime-contact-and-outbox.md`](docs/RFC-0037-persistent-runtime-contact-and-outbox.md).
The authenticated local runtime actor API is specified in
[`docs/RFC-0038-authenticated-local-runtime-ipc.md`](docs/RFC-0038-authenticated-local-runtime-ipc.md).
The first desktop client over that API is specified in
[`docs/RFC-0039-minimal-desktop-runtime-client.md`](docs/RFC-0039-minimal-desktop-runtime-client.md).
The actor-owned chat list and paginated local history are specified in
[`docs/RFC-0040-actor-owned-chat-read-model.md`](docs/RFC-0040-actor-owned-chat-read-model.md).
Desktop contact onboarding and foreground runtime lifecycle are specified in
[`docs/RFC-0041-desktop-contact-onboarding-and-runtime-lifecycle.md`](docs/RFC-0041-desktop-contact-onboarding-and-runtime-lifecycle.md).
Desktop runtime-profile editing and change notifications are specified in
[`docs/RFC-0042-desktop-runtime-setup-and-change-notifications.md`](docs/RFC-0042-desktop-runtime-setup-and-change-notifications.md).
Desktop creation of a recoverable first account/device is specified in
[`docs/RFC-0043-desktop-first-account-bootstrap.md`](docs/RFC-0043-desktop-first-account-bootstrap.md).
Existing-account enrollment and recipient-encrypted authority transfer are
specified in
[`docs/RFC-0044-existing-account-device-link.md`](docs/RFC-0044-existing-account-device-link.md).
The desktop enrollment and multi-source recovery orchestration boundary is
specified in
[`docs/RFC-0045-desktop-device-link-and-recovery-wizard.md`](docs/RFC-0045-desktop-device-link-and-recovery-wizard.md).
Portable Account Root authority recovery and its desktop ceremony are specified
in [`docs/RFC-0046-account-root-authority-recovery.md`](docs/RFC-0046-account-root-authority-recovery.md)
and [`docs/RFC-0047-desktop-account-root-recovery.md`](docs/RFC-0047-desktop-account-root-recovery.md).
Recovery freshness modes and the exact-export lifecycle are specified in
[`docs/RFC-0048-recovery-freshness-and-checkpoint-lifecycle.md`](docs/RFC-0048-recovery-freshness-and-checkpoint-lifecycle.md).
Live application of a Root-signed device removal to the running actor is
specified in
[`docs/RFC-0049-live-runtime-device-directory-refresh.md`](docs/RFC-0049-live-runtime-device-directory-refresh.md).
Restart-safe persistence of that applied roster and bounded launch-profile
convergence are specified in
[`docs/RFC-0050-restart-safe-runtime-device-directory.md`](docs/RFC-0050-restart-safe-runtime-device-directory.md).
Signed recipient-encrypted wide-area publication of refreshed runtime tickets is
specified in
[`docs/RFC-0051-signed-wide-area-ticket-publication.md`](docs/RFC-0051-signed-wide-area-ticket-publication.md).
The separately runnable bounded opaque store for that contract is specified in
[`docs/RFC-0052-self-hostable-opaque-ticket-store.md`](docs/RFC-0052-self-hostable-opaque-ticket-store.md).
Foreground opt-in publication automation and bounded authenticated compaction
are specified in
[`docs/RFC-0053-opt-in-ticket-automation.md`](docs/RFC-0053-opt-in-ticket-automation.md)
and
[`docs/RFC-0054-authenticated-runtime-ticket-compaction.md`](docs/RFC-0054-authenticated-runtime-ticket-compaction.md).
The current self-authenticating store write capability is specified in
[`docs/RFC-0055-unlinkable-ticket-write-capability.md`](docs/RFC-0055-unlinkable-ticket-write-capability.md).
Authenticated multi-device endpoint enrollment and bounded runtime failover are
specified in
[`docs/RFC-0056-authenticated-endpoint-candidate-failover.md`](docs/RFC-0056-authenticated-endpoint-candidate-failover.md).
Independent per-Device publication refresh and typed endpoint health are
specified in
[`docs/RFC-0057-multi-candidate-ticket-refresh.md`](docs/RFC-0057-multi-candidate-ticket-refresh.md).
Expiry-independent locally signed publication-channel bindings are specified in
[`docs/RFC-0058-expiry-independent-publication-binding.md`](docs/RFC-0058-expiry-independent-publication-binding.md).
Recipient-encrypted endpoint/high-water transfer between authorized devices is
specified in
[`docs/RFC-0059-authenticated-own-device-endpoint-announcements.md`](docs/RFC-0059-authenticated-own-device-endpoint-announcements.md).
Authenticated online transport and recipient-signed acknowledgement for that
same envelope are specified in
[`docs/RFC-0060-network-own-device-endpoint-announcements.md`](docs/RFC-0060-network-own-device-endpoint-announcements.md).
Multi-audience runtime authorization and durable foreground own-device
announcement schedules are specified in
[`docs/RFC-0061-multi-audience-own-device-automation.md`](docs/RFC-0061-multi-audience-own-device-automation.md).
Pairwise private discovery of fresh sibling-device runtime tickets through the
opaque store is specified in
[`docs/RFC-0062-pairwise-own-device-ticket-discovery.md`](docs/RFC-0062-pairwise-own-device-ticket-discovery.md).
Roster-wide projection of the current Root device list into those pairwise
availability schedules is specified in
[`docs/RFC-0063-roster-wide-own-device-availability.md`](docs/RFC-0063-roster-wide-own-device-availability.md).
Transitive accepted-observation convergence and its bounded high-water
compaction are specified in
[`docs/RFC-0064-convergent-sibling-publication-evidence.md`](docs/RFC-0064-convergent-sibling-publication-evidence.md).
Durable quarantine, sibling proof propagation, offline Root recovery and its
live incident lifecycle are specified in
[`docs/RFC-0065-durable-publication-conflict-quarantine.md`](docs/RFC-0065-durable-publication-conflict-quarantine.md),
[`docs/RFC-0066-sibling-conflict-proof-and-root-channel-rotation.md`](docs/RFC-0066-sibling-conflict-proof-and-root-channel-rotation.md),
[`docs/RFC-0067-offline-root-conflict-recovery.md`](docs/RFC-0067-offline-root-conflict-recovery.md),
and [`docs/RFC-0068-live-publication-incident-lifecycle.md`](docs/RFC-0068-live-publication-incident-lifecycle.md).
The hardened public viewer, compact QR claim and confirmation-gated offline
signer ceremony are specified in
[`docs/RFC-0069-hardened-offline-publication-conflict-ceremony.md`](docs/RFC-0069-hardened-offline-publication-conflict-ceremony.md).
The purpose-built offline signer/viewer and deterministic portable package are
specified in
[`docs/RFC-0070-minimal-offline-publication-conflict-appliance.md`](docs/RFC-0070-minimal-offline-publication-conflict-appliance.md).
The single network-free implementation of the signed publication-conflict
artifact chain is specified in
[`docs/RFC-0071-shared-publication-conflict-artifacts.md`](docs/RFC-0071-shared-publication-conflict-artifacts.md).
The two-clean-root offline release gate and bounded Cargo cache policy are
specified in
[`docs/RFC-0072-reproducible-offline-release-and-bounded-cargo-cache.md`](docs/RFC-0072-reproducible-offline-release-and-bounded-cargo-cache.md).
The blind asynchronous-delivery capability contract and bounded durable store
are specified in
[`docs/RFC-0073-blind-mailbox-contract-and-durable-store.md`](docs/RFC-0073-blind-mailbox-contract-and-durable-store.md).
The bounded mailbox HTTP adapter and crash-safe client ledger are specified in
[`docs/RFC-0074-bounded-mailbox-http-and-client-ledger.md`](docs/RFC-0074-bounded-mailbox-http-and-client-ledger.md).
Recipient-bound capability provisioning, runtime fallback, authenticated
lifecycle exchange and deterministic convergence are specified in
[`docs/RFC-0075-recipient-bound-mailbox-provisioning.md`](docs/RFC-0075-recipient-bound-mailbox-provisioning.md),
[`docs/RFC-0076-runtime-mailbox-fallback-and-ack.md`](docs/RFC-0076-runtime-mailbox-fallback-and-ack.md),
[`docs/RFC-0077-authenticated-mailbox-capability-lifecycle.md`](docs/RFC-0077-authenticated-mailbox-capability-lifecycle.md), and
[`docs/RFC-0078-transport-independent-mailbox-capability-convergence.md`](docs/RFC-0078-transport-independent-mailbox-capability-convergence.md).
Authenticated secret-free lifecycle control from the Windows client is
specified in
[`docs/RFC-0079-authenticated-mailbox-desktop-control.md`](docs/RFC-0079-authenticated-mailbox-desktop-control.md).
The controlled debug-only lost-ACK/restart field harness and fail-closed
evidence contract are specified in
[`docs/RFC-0080-controlled-mailbox-lifecycle-field-test.md`](docs/RFC-0080-controlled-mailbox-lifecycle-field-test.md),
with the Russian operator procedure in
[`docs/M0.9.58-MAILBOX-LIFECYCLE-FIELD-TEST-RU.md`](docs/M0.9.58-MAILBOX-LIFECYCLE-FIELD-TEST-RU.md).
The manual independent Windows builder, byte-equality gate and GitHub-signed
provenance verification foundation are specified in
[`docs/RFC-0081-independent-builder-and-signed-provenance.md`](docs/RFC-0081-independent-builder-and-signed-provenance.md).
The no-archive debug M1 acceptance kit, ordered field driver and trusted HTTPS
mailbox preflight are specified in
[`docs/RFC-0082-m1-acceptance-kit-and-mailbox-preflight.md`](docs/RFC-0082-m1-acceptance-kit-and-mailbox-preflight.md),
with the Russian operator guide in
[`docs/M0.9.60-M1-ACCEPTANCE-RU.md`](docs/M0.9.60-M1-ACCEPTANCE-RU.md).
The default-on bounded volunteer blind-storage role is specified in
[`docs/RFC-0083-default-volunteer-blind-storage-role.md`](docs/RFC-0083-default-volunteer-blind-storage-role.md).
Its dedicated Iroh ingress and store-signed expiring provider offer are
specified in
[`docs/RFC-0084-volunteer-storage-iroh-ingress-and-offers.md`](docs/RFC-0084-volunteer-storage-iroh-ingress-and-offers.md).
The bounded client-side provider registry and deterministic transport-distinct
selection are specified in
[`docs/RFC-0085-bounded-volunteer-provider-registry-and-selection.md`](docs/RFC-0085-bounded-volunteer-provider-registry-and-selection.md).
Authenticated bounded provider-offer gossip over existing peer sessions is
specified in
[`docs/RFC-0086-authenticated-bounded-volunteer-provider-gossip.md`](docs/RFC-0086-authenticated-bounded-volunteer-provider-gossip.md).
The service-free exact-volunteer mailbox capability v2 and bounded v1 migration
are specified in
[`docs/RFC-0098-service-free-exact-mailbox-capability-v2.md`](docs/RFC-0098-service-free-exact-mailbox-capability-v2.md).
The fresh service-free v2 two-network field harness and its fail-closed evidence
contract are specified in
[`docs/RFC-0099-service-free-v2-field-run.md`](docs/RFC-0099-service-free-v2-field-run.md).
The pinned Rust-toolchain LLD contract for independent Windows reproduction is
specified in
[`docs/RFC-0100-toolchain-bundled-lld-independent-reproduction.md`](docs/RFC-0100-toolchain-bundled-lld-independent-reproduction.md).
Exact native input capture and the hash-locked installed MSVC/Windows SDK
continuation are specified in
[`docs/RFC-0101-exact-native-link-input-provenance.md`](docs/RFC-0101-exact-native-link-input-provenance.md)
and
[`docs/RFC-0102-hash-locked-windows-native-toolchain.md`](docs/RFC-0102-hash-locked-windows-native-toolchain.md).
Canonical Cargo-registry source-path remapping and its post-build PE leak gate
are specified in
[`docs/RFC-0103-canonical-cargo-registry-path-remapping.md`](docs/RFC-0103-canonical-cargo-registry-path-remapping.md).
The fail-closed M1 candidate record and continuity proof are specified in
[`docs/RFC-0104-m1-candidate-evidence-composition.md`](docs/RFC-0104-m1-candidate-evidence-composition.md).
The bounded identity-creation cost for new volunteer provider offers is
specified in
[`docs/RFC-0105-sybil-costed-provider-admission.md`](docs/RFC-0105-sybil-costed-provider-admission.md).
Local authenticated observation provenance for those offers is specified in
[`docs/RFC-0106-local-authenticated-provider-observation-provenance.md`](docs/RFC-0106-local-authenticated-provider-observation-provenance.md).
Bootstrap-safe use of that provenance during new provider selection is
specified in
[`docs/RFC-0107-bootstrap-safe-provider-selection.md`](docs/RFC-0107-bootstrap-safe-provider-selection.md).
Local post-exchange provenance for the selected direct IP or relay origin is
specified in
[`docs/RFC-0108-local-provider-path-domain-provenance.md`](docs/RFC-0108-local-provider-path-domain-provenance.md).
Positive-only use of that evidence to avoid a known co-located provider during
new replica selection is specified in
[`docs/RFC-0109-positive-provider-path-colocation-avoidance.md`](docs/RFC-0109-positive-provider-path-colocation-avoidance.md).
The controlled multi-host evidence contract for two separately operated
volunteer providers is specified in
[`docs/RFC-0110-independent-provider-field-contract.md`](docs/RFC-0110-independent-provider-field-contract.md).
Host-neutral comparison of the pinned Cargo identity during independent
reproduction is specified in
[`docs/RFC-0111-host-neutral-cargo-identity-verification.md`](docs/RFC-0111-host-neutral-cargo-identity-verification.md).
The refreshed current M1 candidate evidence composition is specified in
[`docs/RFC-0112-current-m1-candidate-evidence-refresh.md`](docs/RFC-0112-current-m1-candidate-evidence-refresh.md).
The closed all-boundary M1 readiness gate is specified in
[`docs/RFC-0113-complete-m1-readiness-gate.md`](docs/RFC-0113-complete-m1-readiness-gate.md).
Continuous hosted Windows readiness and Rust tests are specified in
[`docs/RFC-0114-continuous-windows-readiness-and-tests.md`](docs/RFC-0114-continuous-windows-readiness-and-tests.md).
The current two-network Windows procedure is in
[`docs/M0.3-CROSS-NETWORK-TEST-RU.md`](docs/M0.3-CROSS-NETWORK-TEST-RU.md), and
the pause/reconnect procedure is in
[`docs/M0.4-RESUMABLE-SYNC-TEST-RU.md`](docs/M0.4-RESUMABLE-SYNC-TEST-RU.md).

## Current milestone: M1.0.0 Windows technical proof of concept — accepted

M1.0.0 is the first evidence-backed Windows technical proof of concept. The
candidate composes a successful physical two-host field lifecycle, an
independently reproduced byte-identical offline executable and complete hosted
Windows readiness. Hosted runs `38588961507` and `38595445191` each passed all
`33/33` readiness gates, the isolated lifecycle test and all 276 aggregate
tests. The latter executed 277 tests in total with zero failures.

This milestone is not a public security release. Strict independent-provider
field acceptance remains pending; operator/network independence is unproven;
Sybil resistance is incomplete; traffic correlation is not hidden; field
evidence is Windows-only; and no independent security audit has been
performed. Do not use Kilogram for sensitive communication.

The annotated `M1.0.0` Git tag identifies the accepted source revision. No
release binary, ZIP archive or GitHub Release is implied. The Cargo workspace
version remains `0.1.0` because M1.0.0 names the project milestone rather than
a stable library API.

## Previous milestone: M0.9.90 complete M1 readiness gate — accepted locally

`scripts/verify-kilogram-m1-readiness.ps1` closes over all 32 boundary scripts,
requires each exact success marker, reruns the production candidate continuity
proof, checks formatting and runs locked offline strict Clippy with two jobs.
Its self-test rejects missing markers and inventory drift. It does not run Rust
test executables, build a release artifact, create an archive or tag, or open a
field network connection. Revision `56c93aba...` passed production with
`boundary_gates=32/32`, candidate continuity, format and offline strict Clippy
all verified.

## Previous milestone: M0.9.89 current M1 candidate evidence refresh — accepted locally

`M1-CANDIDATE.json` now pins clean M0.9.87 run `20261014-080905` and accepted
M0.9.88 GitHub run `38507114425`/attestation `55683374`. The verifier
recomputes the exact 83-entry runtime/protocol surface and 66-entry independent
artifact surface from their evidence revisions through current `HEAD`.

The field result remains explicitly `verified-reduced-two-host` with
`independent_provider_field_acceptance=false`. The candidate therefore records
strict independent-provider acceptance, operator/network independence, full
Sybil resistance, access-correlation privacy, non-Windows field evidence and a
public security release as unfinished. Candidate revision `d9142003...` passed
the production verifier from a clean tree with both protected surfaces
unchanged; no new field test or release build is needed while those surfaces
remain unchanged.

## Previous milestone: M0.9.88 host-neutral Cargo identity verification — accepted externally

The independent reproduction verifier now compares the pinned Cargo version,
commit, target and bundled libgit2/libcurl identities while treating Cargo's
Windows release line as runner metadata. The line must still describe 64-bit
Windows, and the independent record remains restricted to a GitHub-hosted
Windows runner; only Windows 11 versus Windows Server release text may differ.

GitHub diagnostic run `38506048297` reproduced the expected 2,432,000-byte
offline executable exactly and created attestation `55680587`. That run exposed
the verifier's former full-string comparison. The corrected production
verifier accepts the genuine cross-Windows evidence and its self-test rejects a
changed Cargo commit identity.

Exact corrected revision `68804c93...` passed the two-clean-root local build and
GitHub run `38507114425`; both produced the same artifact hash. GitHub created
attestation `55683374`, and the production verifier validated all four signed
subjects. M0.9.88 is accepted without changing messenger runtime or wire data.

## Previous milestone: M0.9.87 independent-provider field contract — reduced run verified

The new debug-only field kit separates Alice, Provider 1, Provider 2 and Bob
into four synchronized role folders. A full run requires at least three
physical hosts (four are ideal); the two providers must use different machines,
access networks and declared operators. Bob may share a host with one provider.

Each provider keeps its private state and open runtime log below
`%LOCALAPPDATA%`. The synchronized directory receives only atomic public offers,
closed-schema attestations and closed final logs. Run-scoped SHA-256 pseudonyms
bind the controlled machine/operator/network claims without retaining raw
`MachineGuid` or entered labels. Equal claims fail closed. Unequal claims remain
controlled self-attestation, not a protocol proof or Sybil resistance.

The evidence verifier inherits the service-free exact `2/2` lifecycle and has
negative fixtures for same-machine, same-operator, same-network and injected
raw-field evidence. The generator performs a locked debug build with two jobs
by default and creates no release build, ZIP, HTTPS mailbox service, new
executable or network process. Clean two-host run `20261014-080905` completed
the full lifecycle with `verified-reduced-two-host`; external strict
three-/four-host acceptance is still pending.

## Previous milestone: M0.9.86 positive provider path co-location avoidance — accepted locally

New replica-set creation, automatic legacy upgrade and diagnostic selection
now defer a second exact offer positively known to share the selected local
path domain while a non-conflicting or path-unknown candidate remains. The
existing 18-bit admission floor, binary authenticated-observation preference,
salted rendezvous rank and transport-identity deduplication are preserved.

Missing path evidence remains eligible in the first pass. If alternatives
cannot fill the request, deferred co-located offers return in their original
ranked order, so the new preference cannot reduce availability. Different tags
receive no independence bonus and do not prove different operators, networks
or hosts. Existing exact replica commitments, wire formats and IPC v26 remain
unchanged.

The network-free debug acceptance passed 19 mailbox-client tests, six transport
tests, seven mailbox tests, two focused CLI runtime tests, all 17
mailbox/provider/service-free fail-closed boundaries, formatting and Clippy
with warnings denied. It created no release build, ZIP, new executable,
background service, field connection or external publication.

## Previous milestone: M0.9.85 local verified provider path-domain provenance — accepted locally

After a cryptographically verified volunteer-mailbox PUT, LIST or DELETE,
Kilogram now derives an installation-local keyed pseudonym for the selected
direct remote IP (without its port) or relay origin. The registry retains only
the latest verified path domain for the exact signed offer; replacement or
expiry removes it, and a local Device-secret derivation epoch prevents old and
new tags from being treated as different domains.

Raw IP addresses, relay URLs, tags and epochs are not added to provider offers,
gossip, protocol messages, logs or authenticated IPC v26. At M0.9.85 this stage
recorded evidence without changing provider selection: equal tags corroborate
a shared local path domain, while unequal tags do not prove different
operators, networks or physical hosts.

The network-free debug acceptance passed 18 mailbox-client tests, six transport
tests, seven mailbox tests, two focused CLI runtime tests, all 16
mailbox/provider/service-free fail-closed boundaries, formatting and Clippy
with warnings denied. It created no release build, ZIP, new executable,
background service, field connection or external publication.

## Earlier milestone: M0.9.84 bootstrap-safe locally corroborated provider selection — accepted locally

New replica-set creation, automatic legacy upgrade and diagnostic selection
still require the 18-bit admission-work floor, then prefer exact offers seen
through at least one authenticated peer session. The preference is binary:
additional observing Devices add no rank and are not treated as independent
operators.

When locally corroborated offers cannot fill the request, deterministic
transport-distinct rendezvous selection fills every remaining slot from
unobserved admission-qualified offers. Exact committed sets remain resolvable
without re-ranking, and replacement/expiry naturally removes the preference.
IPC remains v26 and exposes no observation count, tag or social identifier.

The network-free debug acceptance passed 17 mailbox-client tests, seven
mailbox tests, three focused CLI runtime tests, all 13 mailbox/provider/service-
free fail-closed boundaries, formatting and Clippy with warnings denied. No
release build, ZIP, new executable, background service or external publication
was created.

## Earlier milestone: M0.9.83 local authenticated provider observation provenance — accepted locally

Provider offers received through an already Device-authenticated gossip
session now gain a bounded local pseudonymous observation. Repeated delivery by
one peer refreshes one row; at most eight distinct observations are retained
for an exact signed offer, and replacement clears the old provenance.

The tag is derived from the local Device secret and the authenticated remote
Account/Device identity. Raw social identifiers and tags never enter the offer,
gossip wire, logs or IPC v26. This stage records evidence but deliberately does
not rank providers by observation count or claim operator independence.

The network-free debug acceptance passed 16 mailbox-client tests, three
focused CLI runtime tests, all 12 mailbox/provider/service-free fail-closed
boundaries, formatting and Clippy with warnings denied. No release build, ZIP,
new executable, background service or external publication was created.

## Previous milestone: M0.9.82 Sybil-costed provider admission — accepted locally

New volunteer storage offers carry a bounded 18-bit, domain-separated
Hashcash-style admission proof bound to the signed store key, endpoint,
capacity and lifetime. New replica-set selection and authenticated gossip
exclude offers below that floor while existing exact commitments can still be
resolved for compatibility and cleanup.

This makes cheap identity churn more expensive; it does not prove that
providers have different operators or make Kilogram Sybil-proof. M0.9.82 adds
no executable or IPC schema change and runs no release build, ZIP creation or
network field test. The admission, mailbox/provider compatibility and service-
free boundaries pass together; 30 library tests, three focused runtime tests
and Clippy with warnings denied also pass in the debug profile.

## Previous milestone: M0.9.81 M1 candidate evidence composition — accepted

`M1-CANDIDATE.json` composes the accepted service-free M0.9.76 field result
with the accepted M0.9.80 independent reproduction. Its verifier recomputes
canonical Git manifests for the complete field-tested runtime/protocol surface
and the independently reproduced offline artifact surface. Any drift, missing
ancestor, dirty protected path, weakened residual-risk list or changed evidence
identity fails closed.

M0.9.81 runs no network process, compiles no release target, creates no archive,
background service or Git tag, and does not claim a public security release.
The production verifier accepted committed candidate revision
`485857ec29c838ddcea7cc61fc74ecae629d2d84`: both evidence revisions are
ancestors and both protected Git surfaces remain unchanged.
Run the committed candidate check with:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass `
  -File .\scripts\verify-kilogram-m1-candidate.ps1
```

## Previous milestone: M0.9.80 canonical Cargo registry paths — accepted

GitHub run `35473329174` proved that the M0.9.79 native boundary works: Rust,
bundled LLD, MSVC 14.44.35207, Windows SDK 10.0.19041.0 and all ten observed
native inputs matched exactly. The workflow nevertheless found another honest
1,024-byte executable divergence and created no attestation.

The retained binaries identified the remaining host input: release diagnostics
contained `C:\Users\Paul\.cargo\registry\src` locally and
`C:\Users\runneradmin\.cargo\registry\src` on GitHub. M0.9.80 remaps that root
to `Z:/cargo-registry-src` in addition to the existing checkout remap. A
post-build PE gate requires the canonical marker and rejects raw Cargo registry
or known host-root leakage. Format v6 binds both mappings and their verified
result. Exact revision `4e9054ab...` was reproduced locally and by GitHub run
`35474774356`; both normalized executables are 2,432,000 bytes with SHA-256
`d9f9f450...cacb4`, and GitHub created attestation `48691093`. Details are in
[`docs/RFC-0103-canonical-cargo-registry-path-remapping.md`](docs/RFC-0103-canonical-cargo-registry-path-remapping.md).

## Previous milestone: M0.9.76 service-free v2 field lifecycle — verified

The existing three-folder, six-launch Windows harness now has a fresh M0.9.76
mode which creates the mailbox only through the v2 exact command. The generated
kit contains no mailbox URL, central store key, HTTPS fixture or ticket-store
executable. Its verifier requires exact volunteer receipts `2/2`, no attempted
HTTP PUT, Alice offline before retrieval, two recipient commit-before-delete
results and no redelivery after Bob restart.

Fresh two-network run `20260920-001614` from revision `ff38e1b89dc5` passed the
bundled fail-closed verifier. It proved exact signed receipts `2/2`, no central
descriptor or HTTP PUT, Alice offline before retrieval, two recipient
commit-before-delete results, one message occurrence and no restart redelivery.
The generator remains debug-only, limits Cargo to two jobs, creates no archive
and starts no network process. Details are in
[`docs/RFC-0099-service-free-v2-field-run.md`](docs/RFC-0099-service-free-v2-field-run.md).

## Previous milestone: M0.9.75 service-free exact mailbox capability v2 — complete locally

New exact-volunteer mailbox bindings and recipient offers no longer serialize
an HTTPS URL, central store key or `MailboxServiceDescriptor`. Their
Device-signed v2 activation commits the exact volunteer set and fails closed
unless at least two active transport-distinct providers are available. New
outbound messages and reverse acknowledgements use only that set; incomplete
v2 replication remains pending and cannot fall back to HTTPS.

Bounded v1 decoding and explicit legacy commands remain for migration. An
acknowledged active v1 head rotates automatically to v2, while chain validation
forbids v2-to-v1 downgrade. Authenticated IPC v26 and the Windows desktop use
service-free create/rotate commands and expose the capability format without
secrets. No server or executable was added. Details are in
[`docs/RFC-0098-service-free-exact-mailbox-capability-v2.md`](docs/RFC-0098-service-free-exact-mailbox-capability-v2.md).

## Previous milestone: M0.9.74 no-HTTPS lifecycle and crash recovery — verified

Clean two-network run `20260919-203722` verified exact volunteer durability
`2/2`, Alice offline before retrieval, two recipient commits and signed deletes,
no restart redelivery and no HTTP PUT. The replication ledger also has a
separate real-process-crash regression with typed, non-destructive Redb
recovery. The accepted run used the legacy wire tuple only as inert data;
M0.9.75 removes it from newly created exact capabilities.

## Previous milestone: M0.9.71 exact mailbox HTTPS-copy retirement — complete

For an authenticated exact replica-set capability, the sender now writes the
encrypted item to the committed volunteer stores first. Two verified
transport-distinct signed receipts are durably committed as the delivery
result before the HTTPS client can be reached; that item therefore creates no
HTTPS compatibility copy. A legacy capability, incomplete exact replication
or reverse mailbox acknowledgement keeps the compatibility path.

The pending-to-replicated transition is crash-safe and old HTTPS receipt
records remain byte-compatible. Receipts from an earlier random provider set
cannot satisfy a later exact locator. No IPC change, server or executable was
added. Details are in
[`docs/RFC-0094-exact-mailbox-https-copy-retirement.md`](docs/RFC-0094-exact-mailbox-https-copy-retirement.md).

## Previous milestone: M0.9.70 automatic legacy mailbox upgrade — complete

A running client now upgrades an acknowledged legacy receive-mailbox
capability automatically once it knows at least two active transport-distinct
volunteer providers. The migration appends the existing Device-signed exact
replica-set rotation, retains the predecessor in safe overlap until the new
generation is acknowledged, queues no conversation message and is idempotent
across restart. Incomplete provider state or an unacknowledged/revoked head
leaves the old chain unchanged.

Authenticated runtime IPC v25 exposes the locator mode, commitment ID and
store count to the diagnostic CLI and Windows GUI. At this milestone HTTPS was
still retained for every delivery; M0.9.71 narrows it per item after exact
volunteer durability. Details are in
[`docs/RFC-0093-automatic-legacy-mailbox-upgrade.md`](docs/RFC-0093-automatic-legacy-mailbox-upgrade.md).

## Previous milestone: M0.9.69 clean external exact-locator field run — complete

The three-folder Windows harness makes provider availability precede mailbox
activation and proves that sender and recipient use one exact two-store
commitment. Clean cross-network run `20260919-144857` passed its fail-closed
verifier: capability apply/ACK converged, both volunteer replicas were stored,
committed and deleted, Alice was offline before retrieval, restart produced no
redelivery, and history contained the message once. HTTPS was retained only as
a stopped loopback compatibility copy. Details are in
[`docs/RFC-0092-clean-external-exact-locator-field-run.md`](docs/RFC-0092-clean-external-exact-locator-field-run.md).

## Previous milestone: M0.9.68 authenticated volunteer replica-set locator — complete

For a newly activated or rotated mailbox, the owner now selects up to three
transport-distinct volunteer store keys and authenticates that exact set in the
existing Device-signed capability update. Sender and recipient retain the same
commitment. The sender durably binds it to each replication plan; both sides
resolve only those exact keys through indexed lookups of fresh signed endpoint
offers instead of sampling unrelated providers from a large registry.

The commitment itself contains no Account, Device, conversation or mailbox ID
and is never sent to volunteer stores. Existing capability actions remain
compatible. If fewer than two providers are known during activation, the
runtime visibly retains the old bounded random fallback until an explicit
rotation installs a locator. HTTPS remains a compatibility copy pending a clean
external exact-locator run. No global directory, listener, server or executable
was added. Details are in
[`docs/RFC-0091-authenticated-volunteer-replica-set-locator.md`](docs/RFC-0091-authenticated-volunteer-replica-set-locator.md).

## Previous milestone: M0.9.67 volunteer mailbox field run — complete with recovery evidence

The simplified three-folder field harness completed a cross-network run with
two volunteer commits and signed deletes, no redelivery after Bob restart and
exactly one message in local history. Its fail-closed verifier returned
`result=verified`; because defects were repaired while preserving the same
durable run, this is qualified recovery evidence rather than a clean
single-revision release attestation. See
[`docs/M0.9.67-VOLUNTEER-MAILBOX-FIELD-TEST-RU.md`](docs/M0.9.67-VOLUNTEER-MAILBOX-FIELD-TEST-RU.md)
and [`docs/RFC-0090-three-folder-m0967-harness.md`](docs/RFC-0090-three-folder-m0967-harness.md).

## Previous milestone: M0.9.66 bounded volunteer mailbox retrieval — complete

The ordinary recipient runtime now probes at most three verified,
transport-distinct volunteer providers concurrently over the dedicated blind
mailbox Iroh ALPN and requests one opaque item from each. A valid event is
durably committed to local append-only history before any source DELETE is
authorized. Store-specific commit/deletion evidence survives restart, verifies
the signed deletion receipt and resumes an interrupted delete independently for
every replica.

HTTPS remains a compatibility fallback until a real cross-network
Alice/Bob/volunteer run is captured. The receiver currently samples its local
authenticated provider registry; it does not yet know the sender's exact
replica set, so discovery is bounded and probabilistic rather than immediate at
large scale. This milestone adds no executable, listener, task or global
directory. Details are in
[`docs/RFC-0088-bounded-volunteer-mailbox-retrieval.md`](docs/RFC-0088-bounded-volunteer-mailbox-retrieval.md).

## Previous milestone: M0.9.65 resumable volunteer mailbox replication — complete

After direct delivery fails, the runtime now binds a fresh random provider
selection salt to the exact signed outbox dispatch and copies the same opaque
E2EE mailbox PUT to up to three transport-distinct remote volunteers over the
existing blind-mailbox Iroh ALPN. A separate crash-safe ledger retains the exact
encrypted request, its immutable plan, a durable 60-second retry cooldown and
independent store-signed receipts; two receipts satisfy the current durability
policy.

The existing HTTPS mailbox upload remains enabled as a compatibility delivery
path until recipient volunteer retrieval has external field evidence.
Provider failures never suppress or delay it; replicas are resumable independent
work after the exact plan is durable. This milestone adds no executable,
listener, global directory, scheduled task or OS service. Details are in
[`docs/RFC-0087-resumable-volunteer-mailbox-replication.md`](docs/RFC-0087-resumable-volunteer-mailbox-replication.md).

## Earlier milestone: M0.9.61 default volunteer blind storage — complete

New runtime profiles now enable a bounded volunteer storage role by default:
200 MiB of opaque ciphertext storage, 500 MiB of application-payload transfer
per fixed 30-day window on Ethernet, another 500 MiB on Wi-Fi, and zero on
mobile or unknown networks. The Windows profile editor can disable the role or
change every limit. Existing profiles remain disabled until their owner opts in
or recreates them, so an upgrade does not silently start a listener.

The ordinary runtime embeds the mailbox-only storage engine; no additional
executable, scheduled task or OS service is introduced. Storage lives outside
the protected messenger state and the transfer counter is durable across
restarts. At this stage the engine exposed only a loopback adapter; M0.9.62
subsequently added dedicated Iroh ingress and signed manual offers. Details are in
[`docs/RFC-0083-default-volunteer-blind-storage-role.md`](docs/RFC-0083-default-volunteer-blind-storage-role.md).

## Previous milestone: M0.9.60 M1 acceptance kit — complete

An explicit clean-HEAD builder now produces a plain portable directory with
stable debug `kilogram-cli.exe` and `kilogram-windows.exe` names, exact hashes,
precomputed static boundary evidence and an ordered no-clobber field driver. It
does not create a ZIP or release build and does not launch a network process.

Before the lifecycle test, a dedicated preflight checks the configured mailbox
startup log, exact pinned store key and `GET /healthz` over ordinary trusted
HTTPS with redirects disabled. Runtime profiles, IPC bearer descriptors, state
and keys must remain outside the shared kit/evidence directory. A Windows
Alice host may run the loopback-only store plus an HTTPS reverse proxy during
the test; only the Alice messenger is taken offline, so this does not claim
whole-computer-off delivery. Details are in
[`docs/RFC-0082-m1-acceptance-kit-and-mailbox-preflight.md`](docs/RFC-0082-m1-acceptance-kit-and-mailbox-preflight.md).

## Previous milestone: M0.9.59 independent builder foundation — complete

A manual-only GitHub-hosted Windows workflow can now rebuild the isolated
`kilogram-offline.exe` for an exact commit and compare it with the SHA-256 from
M0.9.50's two local clean-root builds. A mismatch is retained only as bounded
diagnostic evidence and fails closed; only an exact byte match is attested.

The production verifier requires matching local and external records plus
GitHub attestations for both the executable and builder record. It constrains
the repository, exact source commit, signer workflow and GitHub-hosted runner.
The workflow has no push, pull-request, schedule or release trigger. A later
manual run for commit `e84d557dd80e07721296777aebe8ebbc6a8af392` completed the
independent build but correctly failed the strict byte gate: the GitHub binary
was 1024 bytes larger than the local one, with MSVC linker 14.51 versus 14.44.
No attestation was issued. This diagnostic result does not block M1; exact
cross-environment reproducibility was deferred to public-release hardening.
M0.9.77 now supplies the controlled bundled-LLD replacement plus narrowly
bounded PE metadata normalization, but still needs a fresh external run.
Historical details are in
[`docs/RFC-0081-independent-builder-and-signed-provenance.md`](docs/RFC-0081-independent-builder-and-signed-provenance.md).

## Previous milestone: M0.9.58 controlled mailbox field harness — complete

A debug build can now perform a deterministic one-shot recipient fault exactly
after a signed mailbox capability update is durably applied and before its ACK
is signed. The runtime completes its vault mirror, closes the connection and
stops at an explicit restart boundary. Release builds reject the fault setting
before opening a network endpoint.

No-clobber PowerShell helpers capture foreground runtime logs and authenticated
IPC mailbox status. A fail-closed verifier correlates exact update/binding IDs
across activation retry, rotation and revocation; requires both direct and relay
paths plus a store-signed opaque mailbox round trip; and rejects supplied store
logs that expose application identifiers. Its network-free self-test accepts a
valid fixture and rejects a metadata leak. No network process, release build,
ZIP or additional executable was created. The actual two-device run remains an
explicit field operation. Details are in
[`docs/RFC-0080-controlled-mailbox-lifecycle-field-test.md`](docs/RFC-0080-controlled-mailbox-lifecycle-field-test.md).

## Previous milestone: M0.9.57 authenticated mailbox desktop control — complete

The existing Windows client can now activate, inspect, rotate and revoke a
mailbox capability for an exact enrolled peer Device through authenticated IPC
v23. The single serialized runtime remains the only state owner; the GUI sees
only public service parameters plus opaque IDs, generations and convergence
states. Mailbox read/write capabilities and Root/device secrets never cross
the desktop IPC boundary.

The desktop automatically refreshes secret-free lifecycle status after a
mutation. A fail-closed verifier guards command mapping, locked runtime
ownership, absence of manual offer export and absence of another executable.
The network-bearing targets were compiled but not launched; no release build or
ZIP package was produced. Details are in
[`docs/RFC-0079-authenticated-mailbox-desktop-control.md`](docs/RFC-0079-authenticated-mailbox-desktop-control.md).

## Previous milestone: M0.9.56 mailbox capability convergence — complete

Mailbox activation, rotation, revocation and recipient ACK state now converge
through one transport-independent `kilogram-mailbox-provisioning` state
machine. It is reconstructed only from signed retained artifacts and decides
the sole eligible retry, idempotent recipient replay, active write head,
bounded receive overlap during rotation and immediate revocation.

Runtime loading, automatic control delivery, recipient application and mailbox
binding selection use the same fail-closed implementation. A deterministic
network-free regression covers activation, lost ACK, encode/decode restart,
retry, rotation, another restart and revocation without opening a listener or
triggering Windows Firewall. Six provisioning tests pass; no release build or
ZIP package is produced. Details are in
[`docs/RFC-0078-transport-independent-mailbox-capability-convergence.md`](docs/RFC-0078-transport-independent-mailbox-capability-convergence.md).

## Earlier milestone: M0.9.55 authenticated mailbox capability lifecycle — complete

Device-signed contiguous activation/rotation/revocation updates are exchanged
through the existing authenticated Device session. A recipient durably applies
an update before returning its session-bound signed ACK; the sender cannot
advance another generation until that ACK is retained. Capability material
does not enter public endpoint discovery. Details are in
[`docs/RFC-0077-authenticated-mailbox-capability-lifecycle.md`](docs/RFC-0077-authenticated-mailbox-capability-lifecycle.md).

## Earlier milestone: M0.9.54 runtime mailbox fallback and ACK — complete

After bounded direct/relay failure, the existing runtime can upload an
encrypted message through a provisioned blind mailbox. Store receipts mean
stored, while only a peer-signed acknowledgement means delivered. Application
commit precedes conditional deletion and reverse ACKs use the same durable
fallback. Details are in
[`docs/RFC-0076-runtime-mailbox-fallback-and-ack.md`](docs/RFC-0076-runtime-mailbox-fallback-and-ack.md).

## Earlier milestone: M0.9.53 recipient-bound provisioning — complete

The network-free provisioning layer keeps read authority on the owner Device
and exports only an exact-recipient HPKE-encrypted write offer, bound to
current Device authority, conversation scope, service URL, pinned store key and
expiry. Details are in
[`docs/RFC-0075-recipient-bound-mailbox-provisioning.md`](docs/RFC-0075-recipient-bound-mailbox-provisioning.md).

## Earlier milestone: M0.9.52 bounded mailbox HTTP and client ledger — complete

The exact blind-mailbox objects now have versioned bounded Postcard framing,
signed cursor pagination of at most eight ciphertexts and three HTTP routes in
the existing `kilogram-ticket-store` process. The service still binds only to
loopback behind a required HTTPS reverse proxy, persists one receipt-signing
identity and exposes its public store key without adding another executable.

The new `kilogram-mailbox-client` library rejects redirects and non-HTTPS
remote URLs, verifies every positive response against the configured store key
and keeps a crash-safe Redb ledger. Identical encrypted uploads can be retried
until a signed acceptance receipt; a received item cannot become eligible for
conditional deletion until the caller records a durable application commit.
Logical receipt replays are idempotent and expired ledger records are boundedly
cleaned. The library intentionally has no Account, Device, conversation, event
or runtime dependency.

At that milestone, six network-free contract/client tests and one filtered pure
server-route test were executed. Network-bearing harnesses remained
compile-only; no listener, release build or ZIP package was started. Details
are in
[`docs/RFC-0074-bounded-mailbox-http-and-client-ledger.md`](docs/RFC-0074-bounded-mailbox-http-and-client-ledger.md).

## Earlier milestone: M0.9.51 blind mailbox contract and durable store — complete

The new network-free `kilogram-mailbox` crate defines unrelated read/write
Ed25519 capabilities, a registration-free opaque mailbox ID and random item
IDs. Recipient-encrypted HPKE envelopes bind mailbox/item IDs and expiry;
storage nodes receive no Kilogram Account, Device, conversation, message or
event identifiers.

The Redb store enforces TTL, envelope, per-mailbox, global item and global byte
bounds. Exact `put` retries are idempotent, the store returns signed acceptance
receipts, and read-capability-authorized conditional deletion leaves a signed
replay-safe tombstone until the original expiry. A locked fail-closed boundary
gate rejects network/runtime dependencies and application identifier types.
Details and honest metadata limitations are in
[`docs/RFC-0073-blind-mailbox-contract-and-durable-store.md`](docs/RFC-0073-blind-mailbox-contract-and-durable-store.md).

Development verification now stays on debug/verification profiles. Release
builds and ZIP packaging remain available for an actual external test or
release, but are not run for routine milestones.

## Previous milestone: M0.9.50 reproducible offline release — complete

`kilogram-offline` is now built twice from the exact same SHA-256-manifested
source set in separate clean source and Cargo target roots. Both builds are
frozen, non-incremental, path-remapped and linked with `/Brepro`. M0.9.77 also
normalizes only parsed LLD/PDB identity metadata; a bounded
machine-verifiable record is emitted only when executable size and SHA-256 are
identical. A clean portable package requires that verified record to match the
current `HEAD` and includes its source manifest, lockfile and pinned toolchain.

This proves same-host clean-root reproducibility, not reproduction by a second
independent builder. Signed release provenance and a separately administered
rebuild remain later public-release work.

The original M0.9.50 cache policy is documented in
[`docs/RFC-0072-reproducible-offline-release-and-bounded-cargo-cache.md`](docs/RFC-0072-reproducible-offline-release-and-bounded-cargo-cache.md).

For current local development, the stable Windows test runner and both
peer-chat build scripts default to `verification` with incremental compilation,
optimization level 0 and line tables. Use the same target directory across edits.
The scripts default to Idle priority and one Cargo job. Select
`-Profile verification-scale` explicitly for optimized, non-incremental builds.
The staging and packaging scripts use the profile recorded in the build receipt.

Run `pwsh -File scripts/cargo-cache-maintenance.ps1` for a read-only report
on the workspace target. It warns above 30 GiB for the combined debug and
verification incremental caches and above 40 GiB for the entire target.
The warnings never delete files. Review any external target separately.

Network-bearing Rust harnesses were compiled only and not executed.

## Previous milestone: M0.9.49 shared publication-conflict artifacts — complete

The new `kilogram-publication-conflict` crate is the single implementation of
signed ticket publications/observations, conflict proofs, Device requests,
Root resolutions/responses and compact KPC1 claims. Both the online CLI and
`kilogram-offline` now use those exact encoders and verifiers; the duplicated
wire implementations have been removed without changing a wire version.

The shared crate has no Iroh, Tokio, Reqwest, image/QR, runtime IPC, protocol,
session, state, store or transport dependency. A locked dependency gate also
rejects duplicate wire definitions outside the crate. A network-free
cross-component regression requires online and offline inspectors to agree on
request/response IDs, artifact digests and KPC1, with byte-exact response
round-trip. Details are in
[`docs/RFC-0071-shared-publication-conflict-artifacts.md`](docs/RFC-0071-shared-publication-conflict-artifacts.md).

Network-bearing Rust harnesses are still only compiled by default and were not
started for this milestone, so development verification cannot unexpectedly
open a Windows Firewall dialog.

## Previous milestone: M0.9.48 minimal offline conflict appliance — complete

`kilogram-offline` is a separate purpose-built executable with exactly three
commands: read-only request inspection, confirmation-gated Account Root
authorization and read-only response inspection. It does not depend on Iroh,
Tokio, Reqwest, runtime IPC, protocol/session, state or store crates, and has no
network or live-runtime command surface. The Windows client now tells the user
to perform the isolated phase with this binary rather than the general CLI.

The offline decoder is byte-compatible with the existing `.pcrq`, `.pcrp`,
connection-ticket v13 and QR claim v1 formats. A cross-component regression
uses a request created by the online runtime, signs it with `kilogram-offline`,
then verifies and applies the response through the original runtime. A checked
dependency-boundary script rejects accidental network/runtime dependencies.

`scripts/package-kilogram-offline.ps1` builds with `--locked`, rejects a dirty
worktree by default and creates a stable-name portable directory and
deterministic ZIP containing `kilogram-offline.exe`, instructions, build
provenance and SHA-256 checksums. The same inputs produced byte-identical ZIPs
in the release check. The design and the now-resolved duplicated-codec risk are
documented in
[`docs/RFC-0070-minimal-offline-publication-conflict-appliance.md`](docs/RFC-0070-minimal-offline-publication-conflict-appliance.md).

On Windows, network-bearing Rust tests must not be started directly with
`cargo test`: Cargo executes a new hash-named EXE whenever the harness changes,
which can repeatedly open Windows Firewall approval dialogs. Use
`scripts/run-cargo-tests-stable.ps1` instead. Its safe default only compiles and
copies every harness beside the Cargo artifact under a stable name; `-Run` is
required explicitly to start tests. The first network-listening run of a new
stable path can still require one approval, so it should be scheduled rather
than launched during unrelated user activity.

## Previous milestone: M0.9.47 hardened offline conflict ceremony — complete

Publication-conflict request and response artifacts now have bounded public
inspectors that authenticate every signature and exact embedded replacement
ticket without loading Root or runtime state. They can emit or verify a compact
no-clobber QR claim; the complete multi-MiB-capable `.pcrq`/`.pcrp` remains on
removable media rather than being hidden inside a QR code.

The offline Root signer requires an exact 96-bit KPC1 confirmation code before
it resolves or loads the Root directory. The same code binds request and
response to the account, authority revision, evidence, peer, channel transition
and ticket digest. IPC v20 and the Windows incident panel show the request
digest, code and exact inspect/authorize commands while keeping Root material
outside the GUI and live runtime.

The format, validation order and honest human/media trust boundary are specified
in
[`docs/RFC-0069-hardened-offline-publication-conflict-ceremony.md`](docs/RFC-0069-hardened-offline-publication-conflict-ceremony.md).

## Previous milestone: M0.9.46 live publication incident lifecycle — complete

Publication-channel recovery no longer requires stopping the messaging
runtime. Authenticated IPC v19 serializes three live actor operations: rotate
this listener's channel for its exact primary peer, create a Device-signed
`.pcrq`, and apply a self-contained Root-signed `.pcrp`. Live rotation advances
the durable epoch, atomically republishes the configured ticket for the same
Iroh endpoint and reconciles a commit-without-publish retry without skipping an
epoch. Every operation explicitly reports that no restart is required.

The Windows client combines peer-side rotation, request creation, the isolated
Root handoff and response application into one incident lifecycle. It never
receives Root material and only enables mutations while connected to the
authenticated runtime. Applying the response is idempotent and leaves the
original conflict proof available for audit and sibling propagation.

The actor contract, crash/retry ordering, UI phases and remaining manual ticket
transfer boundary are specified in
[`docs/RFC-0068-live-publication-incident-lifecycle.md`](docs/RFC-0068-live-publication-incident-lifecycle.md).

## Earlier milestone: M0.9.45 offline Root recovery and sibling convergence — complete

Publication-conflict recovery no longer loads online runtime state and the
Account Root in one process. The affected Device creates a bounded
Device-signed `.pcrq` containing the retained proof and exact rotated peer
ticket. A separate offline command verifies it against the Root's exact current
device list and produces a self-contained Root-signed `.pcrp`; the online
Device applies only that response. The Root signer never opens runtime state,
and the desktop client never receives a Root path or secret.

An applied resolution now travels with the exact replacement endpoint in
source-signed, recipient-HPKE own-device announcements. A sibling accepts it
only with the same exact Root roster, old durable binding and stable local
conflict evidence. Bundle v4, acknowledgement v2 and IPC v18 expose separate
resolution counts. The Windows client guides request creation and response
application while the runtime is stopped.

The split ceremony, propagation gates, crash behavior and honest boundary are
specified in
[`docs/RFC-0067-offline-root-conflict-recovery.md`](docs/RFC-0067-offline-root-conflict-recovery.md).

## Earlier milestone: M0.9.44 sibling proof propagation and Root channel rotation — complete

An exact-current Account Device now forwards a retained publication-conflict
proof inside the recipient-encrypted endpoint-announcement bundle. The
recipient verifies the original observation signatures, the detector signature
and exact current Root roster, then signs and stores the same canonical pair as
its own durable proof. Detector-specific proof IDs remain local, while a stable
evidence ID lets one audited Root decision apply across sibling Devices.

Ticket v11 introduced an authenticated publication-channel epoch; current
ticket v13 retains it and additionally binds sync transport capability v2 to
the inactive history-compatible `/cbor/2` candidate. An explicit
Device-signed rotation changes the derived opaque write capability, rather than
reissuing the same conflicted channel. The Account Root can then authorize one
exact fresh peer-signed replacement ticket, old/new channel pair and retained
evidence ID. Applying that artifact keeps the original `.pcf` and immutable
binding for audit, adds an append-only `.pcr`, and makes only the authorized new
channel effective. Tampered artifacts, wrong tickets, stale Root revisions and
silent replacements fail closed.

Endpoint-announcement bundles advance to v3 and IPC to v17. The full manual
ceremony, crash behavior and remaining limits are specified in
[`docs/RFC-0066-sibling-conflict-proof-and-root-channel-rotation.md`](docs/RFC-0066-sibling-conflict-proof-and-root-channel-rotation.md).

## Earlier milestone: M0.9.43 durable publication-conflict quarantine — complete

A same-generation mismatch no longer disappears as a transient import error.
The first detector stores one append-only local-Device-signed proof containing
both canonical signed observations, reload-verifies it against the local
identity and durable endpoint binding, and quarantines that publication channel
across restart. Replays return the existing proof instead of producing records.

Delivery, automatic sync and ticket refresh exclude the quarantined endpoint;
pre-network lookup and post-fetch installation both enforce the stop. Healthy
independent endpoints remain usable only at the pinned peer-authority
high-water, preventing fallback to an older descriptor. IPC v16 exposes a
distinct quarantined state, proof ID, generation and detection time, while the
Windows client displays an explicit red audit/re-enrollment warning. Neither
the GUI nor the opaque store can clear quarantine.

This proof establishes contradictory assertions by Account Devices at one
local detector; it is not global consensus and does not by itself prove that
the peer publisher signed two publications. The exact security boundary and
original quarantine boundary is specified in
[`docs/RFC-0065-durable-publication-conflict-quarantine.md`](docs/RFC-0065-durable-publication-conflict-quarantine.md).

## Earlier milestone: M0.9.42 convergent sibling publication evidence — complete

An endpoint-announcement source now forwards either its latest direct
publication observation or its higher signed acceptance of another Account
Device's observation. The recipient validates the original observer, the
forwarding witness and the exact current Root roster, then creates its own
Device-signed acceptance. Evidence therefore converges across A -> B -> C
without a shared folder or a trusted store.

Every import compares the claim with all local direct and accepted observations
before any descriptor or vault write. Different publication IDs or ticket
digests at one channel generation reject the complete bundle. Repeated claims
are not stored again, and accepted evidence now compacts after eight records to
one signed per-channel high-water protected by the cumulative runtime-ticket
checkpoint. Endpoint-announcement bundles advance to v2; IPC remains v15.

One local Device-signed roster policy now configures availability exchange with
every other active Device in the exact current Root-signed Account list. The
runtime deterministically materializes the existing pairwise discovery and
announcement policy chains, preserves their network limits and backoff, and
serializes the complete publish/fetch/push workflow to at most one active child
inside the foreground actor. The detailed IPC status distinguishes active,
historical revoked and network-blocked recipients and states that no OS
background service is enabled.

A complete expanded launch roster automatically creates schedules for newly
enrolled Devices at runtime start. The existing authenticated live update is
still deliberately removal-only because hot enrollment also needs fresh signed
prekeys and launch-profile convergence; a valid live Root revocation disables
the removed recipient immediately. Parent and child changes commit together,
identical reconciliation is a no-op, and the new policy chain joins bounded
transactional checkpoint compaction. IPC advances to v15.

Two already-authorized Devices with the byte-exact current Root roster can now
derive directional pairwise opaque-store channels from their certified X25519
keys. Each runtime publishes its fresh own-device ticket as a source-signed,
recipient-HPKE ciphertext and fetches the sibling's inverse channel. The store
learns no explicit Account/Device ID and cannot decrypt the ticket, although IP,
timing, size and repeated channel access remain visible.

IPC v14 installs one Device-signed discovery policy together with the existing
announcement schedule. The foreground actor publishes, fetches, verifies and
atomically installs the recipient ticket under its managed public directory,
then performs the unchanged M0.9.39 authenticated announcement push. Signed
publication observations reject rollback/equivocation, policy chains join the
existing bounded checkpoint compaction, and revocation/network policy stop new
work. This is authenticated online discovery, not device enrollment, a durable
mailbox, OS background execution or anonymity.

One long-lived runtime endpoint now serves its configured peer Account and the
exact current Devices of its own Account simultaneously. It atomically
publishes a primary per-peer ticket and a stable
`kilogram-own-device-<device-id>.ticket` beside IPC; both are independently
Device-signed views of the same endpoint. Same-account authorization requires
the byte-exact current Root roster, while the primary peer keeps its monotonic
authority pin. Other Accounts remain outside the bounded audience.

IPC v13 adds an opt-in restart-safe schedule per recipient Device. Its
Device-signed policy controls interval, encrypted-bundle validity, bounded
exponential retry and separate Ethernet/Wi-Fi/mobile/unknown-network
permissions. Device-signed attempt heads record success/backoff, bundle ID,
verified direct/relay path and next due time. The foreground actor performs at
most one automation action per check, shares the existing outbound-action
limit, stops after revocation, and compacts both chains through the existing
transactional signed checkpoint. No OS autostart or background service is
enabled.

An active device can now push its bounded contact endpoint set and signed
publication observation heads directly to another running device of the same
account. IPC v12 accepts the recipient runtime ticket, verifies an exact current
same-account roster, builds the existing source-signed/recipient-HPKE envelope
in memory and carries it over the normal Root- and session-authenticated Device
connection. Manual encrypted-file exchange remains available for diagnostics.

The recipient invokes the same M0.9.37 import gate, creates fresh
local-Device-signed records and returns a recipient-signed acknowledgement
bound to the exact bundle and current transport session. Replay is idempotent;
a captured acknowledgement is invalid on another session. One session carries
one envelope, capped at 7 MiB, and one acknowledgement, capped at 4 KiB. The
sender cannot choose recipient descriptor paths, Root authority or membership.

One peer account/conversation contact can now enroll up to four independently
signed Device endpoints without changing its stable contact ID or queued
messages. Re-importing a ticket for another authorized Device adds a local
signed candidate. The runtime deterministically tries usable candidates for
delivery and current-authority candidates for automatic sync, materializes one
immutable ratchet fan-out event, and accepts an acknowledgement only from the
Device endpoint currently being tried. Invalid or missing candidate files are
isolated instead of disabling the whole contact.

Ticket refresh now snapshots every enrolled Device candidate, performs the
bounded publication lookups concurrently, and serializes authenticated local
commits per candidate. A partial result preserves successful descriptor and
observation updates while foreground automation records a normal backoff
failure until every candidate succeeds. Runtime IPC v15 retains the v10 read
model through which the Windows desktop shows exact `usable`/`stale` counts,
per-Device diagnostics and each opaque
channel's local publication high-water and adds the network announcement,
own-device automation and pairwise discovery commands. Runtime and desktop
binaries must be upgraded together.

Each enrolled endpoint now also has a local-device-signed, vault-primary
publication binding that pins its contact, peer Device, route/path contract and
self-authenticating opaque channel independently of prekey expiry. A long-
offline client can use that binding to fetch a fresh ticket while the expired
descriptor remains explicitly stale and cannot be used for transport. Existing
M0.9.35 contacts lazily create the binding from the exact authenticated legacy
ticket, skipping only current prekey time validity, before any network fetch.
The fetched ticket still passes the complete normal freshness, authority,
membership, anti-rollback and exact-channel checks before atomic installation.

Plaintext `Text` events and static peer HPKE boxes no longer exist in the
replicated protocol. Account Root now signs one complete canonical device list
at each authority revision. Ticket v10 retains v9's complete list and exactly
one fresh device-signed Olm prekey pool per authorized device, and adds a
per-peer ticket-publication write key. Every pool contains
16 independently consumable keys by default, a monotonic generation and
sequence range, and signed publication/expiry times. One `RatchetText` v5
event carries a sorted recipient table with a separate persistent pairwise
ratchet ciphertext for every device in the peer account. A connected device
decrypts its own slot; another offline device can later receive the same event
through sync and decrypt its different slot.

A device enrolled after an event was created has no old ratchet slot by design.
M0.7.5 lets a live device of the same account export an explicit canonical
text-event range to that new device. The source signs the complete source
inventory digest, range, original `AuthorizedEvent` values and HPKE ciphertexts
addressed to the recipient certificate. Import verifies account/device
authority and conversation membership, then stores unchanged events plus an
immutable local projection v2 with durable source provenance. Partial bundles
are explicitly marked incomplete relative to the source inventory.

The sender-readable copy is no longer part of the replicated event. Every
endpoint writes a separate immutable `STATE_DIR/local-messages/*.local-text`
projection encrypted to its own device key. A sender creates it from the text it
authored; a recipient creates it only after decrypting and authenticating the
ratchet message. `history` reads this local projection, while sync transfers
only ratchet ciphertext events and public authorization proofs. This allows
the ratchet to delete consumed message keys without losing the user's local
chat history or retaining a static sender box that defeats forward secrecy.

Olm account and the bounded active/retained session set per peer Device ID are
encrypted before being stored under `STATE_DIR/ratchet`. The development pickle
key is kept next to them, so this is a structural persistence boundary rather
than a protected keystore. The root-signed DeviceCertificate v2 encryption key
is now used for the local projection, not for replicated message decryption.

M0.7.6 persists the maximum prekey generation seen for every peer device and
rejects rollback or same-generation equivocation. `connect` and `sync` observe
this authenticated directory directly from the ticket. Crossed first messages
may temporarily create two Olm sessions for one Device-ID pair; both endpoints
choose the same active session by session ID and retain the loser only for
already in-flight messages.

M0.7.7 serializes every CLI command that uses a device `STATE_DIR` with an
exclusive OS file lock. A prepared write-ahead journal snapshots mutable
ratchet and author-sequence state and records the baseline of the immutable
event, local-projection, and history-rewrap stores. Delivery, synchronization,
history seeding/import, and prekey rotation either commit all related files or
restore the previous ratchet/sequence and remove only newly created immutable
files on error or the next startup. Network frames are sent only after the
corresponding local transaction commits.

M0.7.8 moves history rewrap from manual file exchange into the authenticated
Iroh device session. The recipient signs a session-bound request for one
bounded range; the source must explicitly approve the same account device,
conversation, range, and independently compared 12-digit SAS. The source signs
the response over the exact request and encrypted bundle. Import stores events,
local projections, the original bundle, and network transfer provenance in one
crash-consistent transaction. Local reconciliation merges ranges per signed
source claim and reports `incomplete`, `single-source`, `agreed`, or `divergent`
while always stating that global completeness is not proven.

M0.7.9 adds a recipient-signed append-only recovery checkpoint chain. Each
fresh authenticated session fetches the next bounded page from one explicitly
selected source, pins the first source inventory claim, and atomically commits
the imported page with the next checkpoint. A completed plan retries without a
network connection.

M0.9.1 removes the per-page reconnect ceremony without changing the trust
model. One explicitly approved source listener now serves up to 64 contiguous
pages over one authenticated Iroh connection. `history-recovery-resume` commits
every page and its signed checkpoint atomically before requesting the next one,
and `--max-pages` provides a hard per-session resource bound. A disconnect or
limit leaves a durable plan that resumes from the exact next page with a fresh
ticket.

M0.9.2 replaces that manual recovery-ticket ceremony with a compact,
recipient-specific signed URI. It binds the source endpoint and certificate,
root-signed device list, exact recipient, conversation, approved range, page
size, route policy and a short expiry without embedding the large prekey pools.
`history-recovery-link-inspect` verifies it offline, while
`history-recovery-link-accept` requires the exact local recipient and explicit
SAS confirmation before opening a connection. The link is public bootstrap
metadata, not a bearer capability; the listener still authenticates the device
and independently enforces its local consent. The implemented payload is
QR-ready; M0.9.3 adds the file-based image round-trip, while live capture and
wide-area automatic discovery remain future client work. M0.9.4 now covers an
explicit local-network discovery mode.

M0.9.3 implements that QR image boundary. A listener may directly publish a
no-clobber PNG, and a separate command can render an existing verified link.
Offline inspect and explicit accept decode exactly one QR from a bounded PNG or
JPEG before running the same signed-link verifier. File size, dimensions,
decoded payload and accepted formats are bounded; multiple QR codes are
rejected as ambiguous. This is file-based CLI scanning, not yet a live camera,
clipboard, GUI or OS deep-link integration.

M0.9.4 adds explicit opt-in discovery of the same signed, expiring,
recipient-specific descriptors on an IPv4 local-network multicast group. The
recipient verifies the source/root signatures, exact local device and
conversation, expiry, membership and local authority freshness while making no
Iroh connection. A unique candidate may be saved as a no-clobber link file, but
discovery never grants consent: the user must still compare the displayed SAS
and invoke the separate accept command. LAN observers can see the public
descriptor metadata, so publication remains disabled by default and is not a
global, anonymous, or privacy-preserving discovery service.

M0.9.5 makes retries possible without turning discovery into implicit trust. An
exact recipient explicitly confirms SAS once and signs a short-lived local plan
that binds the source/device list, conversation, range, page size, route, and
network/power policy. A bounded runner may then discover a fresh endpoint after
the source restarts, but only an otherwise exact matching descriptor can resume
the existing signed checkpoint chain. Mobile and unknown networks are denied by
default. In that milestone the CLI accepted caller-supplied network/power
context and released the device-state lock during discovery and backoff;
M0.9.7 replaces the default context path while scheduling remains platform work.

M0.9.6 makes the retry state survive process restart. The exact recipient signs
an append-only per-plan state chain containing monotonic generations, attempt
leases, counters, the observed clock high-water mark and the next deadline.
Failures use bounded exponential equal-jitter backoff; an immediate restart
before the signed deadline performs no discovery. A terminal signed cancel
record prevents later connection for that Plan ID, while a completed recovery
is reconciled with the existing signed checkpoint chain. The state is mirrored
through the encrypted vault when enabled. Whole-directory rollback still needs
an external witness. OS wakeups and live network/power change subscriptions
remain platform work.

M0.9.7 replaces the default caller-supplied recovery context with a native
Windows snapshot. It classifies exact Ethernet/Wi-Fi/WWAN interfaces, connection
cost, metering, roaming, data-limit signals, power supply, battery and Energy
Saver without exposing profile names, SSIDs or adapter identifiers. A VPN tunnel
is never treated as Ethernet by guess: the adapter may use one unambiguous active
physical profile underneath it, while absent or conflicting evidence becomes
`unknown`. Metered or roaming profiles use the already signed `mobile` policy
bucket. The old network/power arguments remain an all-or-none development
override; other platforms fail closed until they gain their own adapter.
Optional OS background registration remained future work at that boundary;
M0.9.8 adds the bounded process and change-event wakeups without installing an
OS task.

M0.9.8 adds `history-recovery-plan-watch`, a bounded foreground worker ready for
optional later Windows background integration. It waits for the
recipient-signed retry deadline or native WinRT network/power change events,
polls the signed scheduler chain for cross-process cancellation without holding
the state lock, and stops at explicit runtime and wakeup limits. The runner
re-probes policy immediately before discovery and again before connection; a
newly forbidden context opens no connection and cannot bypass consent. OS
service/Task Scheduler installation is deliberately not required: an ordinary
running client can host the worker, while explicit autostart/background mode
remains a future user-facing option.

M0.9.9 adds `runtime`, the first long-lived messaging process boundary. One
stable Iroh endpoint and signed ticket now serve successive delivery and sync
connections; every connection is independently device/account authorized, and
a failed session does not stop the listener. Network wait holds no device-state
lock. Each accepted application session instead gets one bounded exclusive
state/vault transaction, preserving the existing single-writer ratchet and
sequence invariants while allowing foreground commands between sessions.
Runtime exits cleanly on Ctrl+C or optional test bounds, and atomically replaces
its public ticket after restart.

M0.9.10 adds signed contacts pinned to exact peer account/device, conversation,
route and an atomically refreshable public ticket file. `runtime-queue-message`
seals plaintext immediately to the local device and appends it to a typed,
authenticated outbox. The running process materializes one signed ratchet event
per Queue ID, retries that exact event with persistent equal-jitter backoff,
stores ACK plus delivery marker atomically, and periodically synchronizes idle
contacts. A replayed delivery returns the original ACK without allocating a new
sequence. The encrypted vault treats all runtime records as a bounded
append-only state kind. Wide-area descriptor discovery and the GUI itself
remain future work.

M0.9.11 adds the reusable `kilogram-runtime-ipc` crate and an authenticated
local actor API. A runtime may bind an ephemeral loopback TCP port and
atomically publish a device-signed descriptor containing a random bearer
token. Bounded framed requests are authenticated before entering the runtime's
serialized actor loop. Local clients can ping the runtime, queue an idempotent
message, and read structured outbox status without opening or writing the
device state themselves. The descriptor is removed only by the runtime
instance that published it. This is a same-user local boundary, not a remote
network API; stronger OS-specific peer credentials remain future work.

M0.9.12 adds `kilogram-windows.exe`, the first safe-Rust desktop shell over
that actor API. It authenticates a private runtime descriptor, displays the
runtime Account/Device IDs, queues messages without opening `STATE_DIR`, and
polls structured outbox state every two seconds on a background IPC worker.
An uncertain send retains its request ID for an idempotent retry. Contact and
history views wait for an expanded actor-owned read API rather than reading
device files from the GUI.

M0.9.13 adds that actor-owned read model. The runtime verifies signed contacts,
membership, event authorization and device-local encrypted projections before
returning bounded conversation summaries or snapshot-bound history pages over
the authenticated loopback channel. The desktop now selects a chat from the
contact list, displays readable local history, loads older pages and routes the
composer from the selected signed contact. The GUI still has no `STATE_DIR`,
storage, ratchet, session or transport access.

M0.9.14 moves signed contact import and foreground runtime start/stop into the
desktop flow. A versioned secret-free launch profile carries only public
settings and absolute paths; the GUI starts the same CLI runtime implementation
and shuts it down through authenticated IPC. Runtime remains the only authority
and state writer, and no service, autostart entry or Scheduled Task is created.

M0.9.15 lets the desktop load, edit and atomically save that launch profile for
an already enrolled device. IPC v4 adds a bounded per-runtime change revision:
long polls are served outside the actor queue, while committed contact, queue,
delivery, retry and synchronization work publishes a wake-up hint. A dedicated
desktop worker coalesces those hints and refreshes actor-owned chat, history and
outbox snapshots, replacing unconditional two-second polling.

M0.9.16 adds a separate one-shot `kilogram-bootstrap` process and first-run
desktop panel. A new 24-word BIP39 phrase deterministically encodes the Account
Root key; the local root is stored in a versioned Windows DPAPI CurrentUser
envelope, while legacy raw root keys migrate without changing Account ID. The
helper atomically creates the first certified device, signed device list and
prekey pool, migrates it to a verified encrypted vault, and persists only a
public receipt. The phrase is shown once through a bounded redacted/zeroizing
response and is never written to the receipt or runtime profile. Phrase-only
restore remains deliberately disabled until current authority history can be
authenticated.

M0.9.17 adds an existing-account enrollment ceremony without transferring the
seed or any private key. A new device atomically creates a provisional encrypted
vault and a short-lived device-signed request. After offline inspection and an
exact 12-digit SAS confirmation, the existing Account Root idempotently issues
the certificate and atomically publishes a new complete device list. The exact
Root-signed authorization is HPKE-encrypted to the requesting device; accept
reads its identity only from the authenticated DB-primary vault and commits the
certificate/authority through the existing trust transaction. The newly linked
device is then eligible for one or more independent recipient-bound resumable
history recovery plans; reconciliation still reports divergence without
claiming global completeness.

M0.9.18 exposes that ceremony in the desktop client without moving Account Root
or device secrets into the GUI. The user explicitly creates or drops a request,
inspects it, compares a large 12-digit SAS, authorizes the exact inspected file,
and returns a recipient-encrypted response. Accept fills the new device's
secret-free runtime-profile draft but does not pretend that authority enrollment
also transferred history. The recovery panel can hold several independent
recipient-signed plan files, run one bounded attempt at a time, and display
signed scheduler progress. Reconciliation reports `incomplete`,
`single-source`, `agreed`, or `divergent` while always preserving
`global_completeness_proven=false`. No background service or Task Scheduler entry
is installed.

M0.9.19 enables phrase recovery without silently resetting Root authority to
revision zero. A Root-signed portable package contains the current authority
snapshot, complete device list, revocations and all current conversation
membership heads. A separate Root-signed witness pins the exact package digest
and revision. Restore accepts only an agreeing phrase/package/witness set and
publishes a newly reconstructed Root directory atomically; it never overwrites
an existing Root. An old package paired with the newest witness is rejected.
The witness must be stored independently and kept current: rolling back both
files together still requires a future monotonic service or current-device
quorum to detect.

M0.9.20 exposes export, offline inspect, and phrase restore in the desktop
client while retaining `kilogram-bootstrap` as the only Root writer. The phrase
is masked, zeroized after submission, redacted from diagnostics, and sent to the
helper only over stdin. Restore is bound to the exact package ID and authority
revision displayed by inspect, requires an explicit newest-witness confirmation,
and writes only a new Root directory. Success pre-fills the existing device-link
ceremony; device enrollment and message-history recovery remain explicit later
steps.

M0.9.21 makes recovery-backup maintenance observable instead of relying on a
remembered manual step. A successful export records the exact Root-signed
witness inside the Account Root only after revalidating that Root state did not
change during external publication. Status rebuilds the current package under
the authority lock and reports `current` or `update-required`, including for a
membership-only change at the same authority revision. This local receipt is a
lifecycle check, not an anti-rollback oracle. RFC-0048 therefore defines a fresh
challenge-bound strict-majority current-device ceremony as the next serverless
freshness layer, while retaining an explicitly weaker offline fallback. Every
approval binds one exact recovery roster; safe changes between roster epochs
require joint majorities of the old and new rosters rather than a Root signature
alone.

M0.8.1 adds a reversible encrypted shadow snapshot of the entire device state.
`state-vault-migrate` publishes encrypted records and a keyed manifest in one
immediate-durability `redb` transaction. `state-vault-verify` authenticates the
complete vault and compares it with the retained legacy tree;
`state-vault-restore` reconstructs an exact snapshot only in a new directory.
Paths and contents are encrypted with XChaCha20-Poly1305, while keyed BLAKE3
identifiers avoid plaintext path keys in the database.

M0.8.2 mirrors every live device-state CLI command once a vault is initialized.
Before the command, an immediate-durability transaction stores a keyed,
authenticated intent bound to the exact active generation and snapshot. After
the command—even when it reports a later network error—the actually committed
legacy tree is atomically mirrored and the intent removed. A restart may repair
drift only when that valid intent exists; unexplained drift remains fail-closed.
Read-only commands keep the generation unchanged, while changed state advances
it monotonically. `state-vault-recover` exposes the same constrained recovery
explicitly.

M0.8.3 replaces the full encrypted rewrite with an atomic per-record delta.
Changed and new records are encrypted and upserted, removed records are
deleted, and unchanged ciphertext values stay untouched. Nine typed state
categories expose exact DB/legacy shadow-read inventory through
`state-vault-shadow-read`; any per-path mismatch fails closed. Live commands
also report upsert/remove/unchanged counters. Encryption and DB mutations are
now proportional to the delta, while the conservative full scan/decrypt/compare
remains proportional to total state.

M0.8.4 makes the read-only `history` command the first real DB-primary canary.
When a vault is initialized, event, authorization, and local-projection bytes
come from an owned authenticated vault snapshot. The complete retained legacy
tree must still match exactly before those bytes are returned. Strict read
adapters reapply event signatures, IDs, Account Root and membership
authorization, writer sequencing, and projection binding. A drifted or invalid
initialized vault fails closed; it never silently downgrades history to the
filesystem. States that have never been migrated remain legacy-compatible.

M0.8.5 applies the same fail-closed immutable read-set to both history-rewrap
source paths. Manual export captures authenticated vault events/projections
before local authority updates; an explicitly approved network listener
captures the same owned snapshot before transport-side authority, prekey, and
request processing. Bundle construction now depends only on read traits, and
listener diagnostics expose the physical primary source. The event read trait
also supports authorized inventory and events-by-ID for the next sync stage.
Mixed read/write sync remains legacy-primary until a command-local overlay can
make newly committed events and projections visible without weakening crash
recovery.

M0.8.6 moves sync inventory and events-by-ID reads onto an authenticated
immutable vault base plus a command-local committed overlay. Incoming event and
local-projection batches are validated and staged first, written through the
existing crash-consistent filesystem transaction, and published to the overlay
only after that transaction commits. Subsequent bounded rounds therefore see
records accepted earlier in the same connection. Both sync peers report their
physical primary source and overlay sizes; an initialized invalid or drifted
vault still fails closed without filesystem fallback.

M0.8.7 makes the encrypted vault the irreversible commit point for every
operation already covered by the crash-consistent filesystem journal. The
legacy tree is first used as staging; one immediate redb transaction publishes
the encrypted delta, manifest, generation, rotated mirror intent, and an
authenticated primary-shadow intent. Only then is the filesystem journal
committed and verified as an exact shadow. A crash in between restores the
legacy shadow from the committed vault, including coupled ratchet and sequence
state. Delivery and sync frames are emitted only after this barrier.

M0.8.8 replaces the live full-filesystem checkpoint with a typed delta derived
from the active crash journal. Ratchet and sequence changes, new append-only
events/projections/recovery records, and permitted removals are validated by
canonical kind and path before one direct vault transaction. Existing history
payloads are no longer reread from filesystem while constructing the
pre-commit delta; the post-commit exact shadow confirmation still scans them.
Author sequence is the first mutable DB-primary adapter: an initialized vault
supplies the authenticated current counter, while `next-sequence` is retained
only as transactional compatibility shadow. Sequence, ratchet, event, and
projection still cross the same vault-primary commit barrier.

Authority and contact writers have not yet moved into `StateTransaction`, so
the coordinator also folds only the bounded trust namespaces into that same
commit and rejects removal of an already committed trust record. This is a
compatibility bridge, not a DB-primary trust repository.

M0.8.9 makes ratchet reads DB-primary at every transaction boundary. The
authenticated vault snapshot is installed into a crash-journaled staging
workspace before `RatchetState` opens it; commit compares that workspace with
the DB baseline, and rollback restores a durable DB-primary backup. Sequence
uses the same rollback rule. Append-only writers now register exact canonical
paths, replacing the second history-directory walk with a typed write-set.
Committed append records cannot be removed or modified in place.

M0.8.10 moves append-only path ownership into the repositories that actually
write each record. Event, authorization, local-projection, history-rewrap,
transfer, and recovery-checkpoint writes return exact receipts; the transaction
coordinator validates those absolute paths against its canonical state root and
no longer reconstructs repository extensions in the CLI. Vault schema v2 adds
an encrypted authenticated index of canonical path, payload length, and payload
hash. A normal typed commit updates this index and the keyed snapshot manifest
from the journal delta without enumerating or decrypting unchanged DB payload
records. Existing schema-v1 vaults are verified and rebuilt once, then continue
on the incremental path. Diagnostics expose the index mode and exact number of
DB payload records loaded by the commit.

M0.8.11 removes the bounded filesystem trust ingress from normal direct
commits. Certificate, own/peer authority snapshot, and conversation-membership
reads now come from an authenticated DB-primary trust repository whenever a
vault exists. Schema-v2 reads decrypt only selected trust payload records after
verifying the encrypted manifest index. Every trust mutation explicitly opens
a crash-journaled workspace hydrated from the DB baseline; typed trust delta is
committed to the vault before the retained filesystem shadow. Rollback and
next-start recovery restore DB-authoritative trust bytes, and an unregistered
filesystem trust change can no longer become an implicit authority update.

M0.8.12 replaces the adjacent raw 256-bit vault master key with a versioned
key envelope. Windows builds protect the key with DPAPI CurrentUser scope and
persist only the protected blob; a fresh key is never written to disk in
plaintext. Existing 32-byte development key files are detected and atomically
rewrapped without re-encrypting the vault. Corrupt envelopes, unavailable
providers, and DPAPI failures are fail-closed before the database is opened.
Non-Windows builds retain an explicitly reported plaintext-development
provider until platform keystore/passphrase support is implemented.

M0.8.13 adds an explicit portable recovery package. The vault master key is
wrapped with Argon2id and XChaCha20-Poly1305 in an external no-clobber file,
bound to an authenticated schema/generation/snapshot witness, and verified
against the database before a local provider envelope is installed.

M0.8.14 makes the immutable device signing and encryption identity DB-primary.
Once a vault exists, all production commands decrypt exactly those selected
records from the authenticated manifest index and never fall back to raw
filesystem keys.

M0.8.15 introduces vault schema v3 as the DB-only identity layout marker. The
upgrade commits the new schema and generation before deleting matching
`device-secret.key` and `device-encryption-secret.key` files. Exact shadow
checks merge the immutable DB identity with the remaining filesystem shadow,
and primary-shadow crash recovery no longer recreates either raw key. A
mismatched reappearing copy is rejected rather than imported.

This is still a narrow integration spike. The vault is now primary for the
implemented immutable history, ratchet, sequence, and authority/contact trust
paths, and device identity has been removed from the normal retained shadow.
Other state still has a filesystem compatibility shadow. The initial
crash-journal baseline, outer
pre-command equivalence gate, and final exact shadow confirmation still perform
full-state work. The indexed commit itself avoids the active DB payload scan,
but index decode/re-encode is `O(record count)` metadata and the whole command
path is therefore not yet `O(changed)`.
The Windows vault key is OS-protected and has an explicit passphrase recovery
export, but the live envelope is still bound to its Windows user/machine and
the external package is not a monotonic service. Account-root and ratchet
pickle keys are not all protected by the same provider. The prototype does not
yet provide a
global DHT or gossip freshness proof, atomic remote prekey reservation,
portable protected local key storage, full DB-primary repository cutover,
PQXDH, or
cross-account recovery. Losing every readable projection
still cannot be repaired from old ciphertext with only the device signing key.
Do not use it for sensitive communication.

An owner Account Root now signs a complete, canonical, add-only conversation
membership snapshot. Each participant installs the same public snapshot as a
local trust anchor. Devices reject older revisions, conflicting state at one
revision, a different owner, and updates that remove an existing member.

Delivery and synchronization no longer accept a bare `SignedEvent`. An
`AuthorizedEvent` carries the event, the author's root-signed device
certificate, and the author's complete authority snapshot. Every receiver
checks conversation membership, account authority, device capability and
revocation state, and finally the event signature. Direct delivery also binds
the author to the already authorized account/device session. The original event
remains content-addressed; its authorization proof is stored in a mandatory
immutable sidecar.

The `kilogram-identity` crate now separates an account's Ed25519 root authority
from per-installation device keys. The root issues capability-bearing device
certificates and permanent root-signed revocations. Public verification binds a
certificate to the expected Account ID, checks the required `sign-events` and
`sync-history` capabilities, and rejects a revoked device key even if a later
certificate is issued for it.

Ticket v10 embeds the listener's root-signed certificate, complete signed device
list/authority snapshot and one fresh device-signed prekey pool for every listed
device. It authorizes one requester Account ID rather than one hard-coded
device. Before any event or
inventory is sent, the requester presents its certificate, authority snapshot,
and a device-signed proof bound to the listener's current Endpoint ID. Both
peers persist the maximum seen snapshot revision per account. Older state is
rejected as rollback; conflicting signed state at the same revision is rejected
as root equivocation. A revoked device is rejected on the authorization stream.

The development CLI covers the authority lifecycle with `account-create`,
`account-show`, `account-snapshot`, `account-device-list`, `device-enroll`,
`device-authority-update`, `device-authorize`, and `device-revoke`.
Conversation lifecycle commands are `conversation-create`,
`conversation-member-add`, and `conversation-membership-install`.
`listen` now uses `--allow-account`; `connect` and `sync` require
`--expect-account`. Ticket/session snapshots replace the former manually copied
`--peer-revocation-file` lists.

M0.4 resumable synchronization remains complete. Its tested transport and
storage behavior is summarized below.

The CLI exchanges a signed Double Ratchet text event and a signed acknowledgement over an
authenticated Iroh/QUIC connection. Application-level device identities are
persistent and deliberately separate from ephemeral Iroh transport identities.
Every verified event is also persisted locally before the corresponding send
or acknowledgement. Repeated writes are idempotent and stored corruption is
detected when history is read.

Certified devices of the allowed account can reconcile bounded batches in both
directions until their event logs converge. The inventory is signed by the
requesting application device and bound to the listener's current Iroh Endpoint
ID. The listener signs its diff with the certified device key embedded in the
ticket. A newly enrolled device can authenticate and sync the immutable log
without first authoring a synthetic event. Old ratchet text requires a prior
authenticated history rewrap from a live device because the new device was not
one of the original ciphertext recipients.

The transport-independent reconciliation state machine lives in
`kilogram-session`; the Iroh ALPN and typed stream framing live in
`kilogram-transport-iroh`. The CLI only orchestrates these layers. This is the
first concrete transport-replacement boundary, not yet the final transport API.

After a delivery or synchronization exchange, both peers wait up to three
seconds for Iroh relay-to-direct migration and print `transport_path` (`direct`,
`relay`, `custom`, or `unknown`), the selected remote transport address, RTT,
and number of open paths. These development diagnostics made the two-host LAN
test distinguish a real direct path from a successful relay fallback.

The listener signs one of three application route policies into ticket v13:

- `auto` accepts Iroh's selected direct or relay path;
- `direct-only` permits relay-assisted connection establishment and NAT traversal,
  but withholds Kilogram protocol frames until a direct IP path is selected;
- `relay-only` disables all IP transports at both endpoints, so the ticket and
  the established connection contain only a relay path.

Connection establishment, route selection, stream opening, and framed wire I/O
have bounded timeouts with operation-specific diagnostics. M0.3 external tests
verified direct LAN, a valid no-direct result between home and cellular NAT,
automatic relay fallback, and strict relay-only delivery/sync through a pinned
`aps1` public relay.

M0.4 adds a clean `SyncPause` / `SyncPaused` boundary after completed bounded
rounds. The full-ID M0 profile resumes from the durable event set with a fresh
session-bound inventory rather than reusing an old transport authorization.
An external two-host test paused after 64/64 events on direct LAN, moved Bob to
cellular, created a new relay-only session, and transferred only the remaining
6/6 events. Both verified histories then contained the same 142 events and
causal frontier.

The listener treats failed QUIC Initial/handshake attempts as recoverable network
input and keeps accepting. This is required for public UDP endpoints because Iroh
documents that retransmitted or unrelated datagrams may fail early authentication.

The file event store canonicalizes its root before deriving content-addressed
event paths. On Windows this produces verbatim absolute paths and avoids the
legacy 260-character limit even when `LongPathsEnabled=1` is insufficient for a
specific atomic-file operation. A Windows regression test and a full release
recovery smoke cover event paths longer than 260 characters.

M0.2 is complete on two physical Windows PCs. A signed text event and its
signed acknowledgement travelled over a direct LAN path with approximately
1 ms RTT. A second client store containing only Alice's device key recovered
both events from Bob in one sync round, verified them on read, and reconstructed
the acknowledgement as the single causal frontier.

This remains a development prototype. It now implements persistent pairwise
Olm sessions, bounded signed prekey pools, crossed-session resolution,
account-wide ciphertext fan-out and same-account history rewrap, but does **not**
yet implement a production-audited pairwise protocol, protected local key
storage, global device/prekey discovery, seed phrases/root
recovery, member removal, or production groups. Account Root and local
device secrets remain unencrypted in their explicitly selected directories.
A snapshot proves state at its signed revision and prevents
rollback after a newer revision has been observed. The protocol does not yet
discover whether newer account or membership state exists at first contact.
Do not use it for sensitive communication.

Create separate Account Roots and enroll Alice and Bob devices locally. Preserve
the two printed Account IDs:

```powershell
cargo run -p kilogram-cli -- account-create --account-dir .tmp/alice-account
cargo run -p kilogram-cli -- account-create --account-dir .tmp/bob-account
cargo run -p kilogram-cli -- device-enroll `
  --account-dir .tmp/alice-account `
  --state-dir .tmp/alice `
  --certificate-file .tmp/alice.cert
cargo run -p kilogram-cli -- device-enroll `
  --account-dir .tmp/bob-account `
  --state-dir .tmp/bob `
  --certificate-file .tmp/bob.cert
cargo run -p kilogram-cli -- account-device-list `
  --account-dir .tmp/bob-account `
  --device-certificate-file .tmp/bob.cert `
  --device-list-file .tmp/bob-devices.snapshot
```

Create one membership owned by Alice, then install the same public snapshot on
both devices:

```powershell
cargo run -p kilogram-cli -- conversation-create `
  --account-dir .tmp/alice-account `
  --conversation m0-local-smoke `
  --member-account <BOB_ACCOUNT_ID> `
  --membership-file .tmp/m0-local-smoke-v1.membership
cargo run -p kilogram-cli -- conversation-membership-install `
  --state-dir .tmp/alice `
  --membership-file .tmp/m0-local-smoke-v1.membership
cargo run -p kilogram-cli -- conversation-membership-install `
  --state-dir .tmp/bob `
  --membership-file .tmp/m0-local-smoke-v1.membership
```

Start Bob's listener with Alice's Account ID authorized:

```powershell
cargo run -p kilogram-cli -- listen `
  --state-dir .tmp/bob `
  --allow-account <ALICE_ACCOUNT_ID> `
  --device-list-file .tmp/bob-devices.snapshot `
  --ticket-file .tmp/listener.ticket `
  --route-policy auto
```

For a client-like process that stays online across successive deliveries and
syncs, use `runtime` with the same public inputs:

```powershell
cargo run -p kilogram-cli -- runtime `
  --state-dir .tmp/bob `
  --allow-account <ALICE_ACCOUNT_ID> `
  --device-list-file .tmp/bob-devices.snapshot `
  --ticket-file .tmp/bob-runtime.ticket `
  --route-policy auto
```

The ticket remains valid while this process is running. Separate `connect` and
`sync` invocations can reuse it; stop the runtime with Ctrl+C. On restart the
runtime atomically replaces the ticket with one containing its new Endpoint ID.
`--max-sessions` and `--idle-seconds` provide optional bounded test/embedding
modes; zero means no such bound.

On Alice, pin Bob's current public descriptor once:

```powershell
cargo run -p kilogram-cli -- runtime-contact-add `
  --state-dir .tmp/alice `
  --conversation m0-local-smoke `
  --expect-account <BOB_ACCOUNT_ID> `
  --descriptor-file .tmp/bob-runtime.ticket
```

Run the same command with Bob's second Device ticket and the same conversation
and Account ID to add an authenticated failover endpoint. The contact ID and
existing queue remain unchanged; at most four Device endpoints are enrolled.
The desktop `+ Contact` form has the same behavior and shows the endpoint count.
The chat header additionally shows which enrolled endpoints are currently
`usable` or `stale`; the ticket refresh action updates all enrolled Device
publication channels rather than only the primary descriptor.

Then run Alice's own runtime with a private, machine-local IPC descriptor. It
sends queued work to Bob, retries failures with persistent bounded backoff,
stores verified ACKs, and periodically synchronizes the contact:

```powershell
cargo run -p kilogram-cli -- runtime `
  --state-dir .tmp/alice `
  --allow-account <BOB_ACCOUNT_ID> `
  --device-list-file .tmp/alice-devices.snapshot `
  --ticket-file .tmp/alice-runtime.ticket `
  --ipc-file .tmp/alice-runtime.ipc.json `
  --route-policy auto
```

While that runtime stays open, a UI or these development adapters can use the
local actor API without writing `STATE_DIR`:

```powershell
cargo run -p kilogram-cli -- runtime-ipc-ping `
  --ipc-file .tmp/alice-runtime.ipc.json

cargo run -p kilogram-cli -- runtime-ipc-queue-message `
  --ipc-file .tmp/alice-runtime.ipc.json `
  --conversation m0-local-smoke `
  --peer-account <BOB_ACCOUNT_ID> `
  --message "hello through the runtime actor"

cargo run -p kilogram-cli -- runtime-ipc-outbox-status `
  --ipc-file .tmp/alice-runtime.ipc.json
```

The desktop client uses the same API. It can connect to an existing runtime:

```powershell
cargo run -p kilogram-windows -- --ipc-file .tmp/alice-runtime.ipc.json
```

You can also drop `runtime.ipc.json` onto the window. For an already enrolled
device, expand **Runtime launch settings** to load/edit/save the secret-free
profile and use **Start runtime**; the old `runtime-profile-create` command is
not mandatory. Contacts can be imported with **+ Contact** from a signed peer
runtime ticket. On a first run, expand **First run · create account**, choose a
new non-existing workspace and run the sibling `kilogram-bootstrap` helper.
Save the phrase offline before hiding it; the panel then fills the local public
profile paths. A peer Account ID and current peer prekey pool are still required
before that profile can be saved and the runtime started. Account Root recovery
is an explicit helper ceremony and remains separate from device enrollment and
message-history recovery.

The desktop client now includes both existing-account link and Account Root
recovery panels. The same operations remain available through the helper:

```powershell
# New device
kilogram-bootstrap device-link-request `
  --workspace-dir .\kilogram-linked-device `
  --account-id <ACCOUNT_ID>

# Existing Account Root, after comparing the printed SAS
kilogram-bootstrap device-link-authorize `
  --account-root-dir .\kilogram-account\account-root `
  --request-file .\kilogram-linked-device\device-link\request.kdl `
  --confirm-sas 1234-5678-9012 `
  --response-file .\response.kdl `
  --device-list-file .\kilogram-account\public\account-device-list.snapshot

# Exact requesting device
kilogram-bootstrap device-link-accept `
  --workspace-dir .\kilogram-linked-device `
  --response-file .\response.kdl
```

Export and inspect an Account Root authority recovery checkpoint after account
creation and after every authority or membership change:

```powershell
kilogram-bootstrap account-recovery-export `
  --account-root-dir .\kilogram-account\account-root `
  --package-file .\kilogram-root-20260904.karp `
  --witness-file .\kilogram-root-latest.karw

kilogram-bootstrap account-recovery-status `
  --account-root-dir .\kilogram-account\account-root

kilogram-bootstrap account-recovery-inspect `
  --package-file .\kilogram-root-20260904.karp `
  --witness-file .\kilogram-root-latest.karw

$RecoveryPhrase = Read-Host 'Enter the 24 recovery words'
$RecoveryPhrase | kilogram-bootstrap account-recovery-restore `
  --account-root-dir .\kilogram-account-restored\account-root `
  --package-file .\kilogram-root-20260904.karp `
  --witness-file .\kilogram-root-latest.karw `
  --expected-package-id <PACKAGE_ID_SHOWN_BY_INSPECT> `
  --expected-authority-revision <REVISION_SHOWN_BY_INSPECT> `
  --recovery-phrase-stdin
$RecoveryPhrase = $null
```

The package and the latest witness must be retained in independent places; a
matching old pair cannot by itself prove global freshness. Neither file contains
the phrase or a private key, but both expose account/device/membership metadata.
The full contract is in
[`docs/RFC-0046-account-root-authority-recovery.md`](docs/RFC-0046-account-root-authority-recovery.md),
with the desktop boundary in
[`docs/RFC-0047-desktop-account-root-recovery.md`](docs/RFC-0047-desktop-account-root-recovery.md)
and freshness/lifecycle rules in
[`docs/RFC-0048-recovery-freshness-and-checkpoint-lifecycle.md`](docs/RFC-0048-recovery-freshness-and-checkpoint-lifecycle.md).

Create a fresh approval request, let each current device approve it from its
DB-primary vault, then verify the collected distinct approvals:

```powershell
kilogram-bootstrap account-recovery-quorum-request `
  --package-file .\kilogram-root-20260904.karp `
  --witness-file .\kilogram-root-latest.karw `
  --request-file .\recovery-attempt.karq

kilogram-bootstrap account-recovery-quorum-approve `
  --state-dir .\kilogram-account\device `
  --request-file .\recovery-attempt.karq `
  --approval-file .\this-device.kara

kilogram-bootstrap account-recovery-quorum-verify `
  --request-file .\recovery-attempt.karq `
  --approval-file .\device-1.kara `
  --approval-file .\device-2.kara `
  --require-majority
```

For a live ceremony, each current device instead starts a one-shot listener and
shares its signed `.kart` ticket. The recovering device may collect several
distinct approvals in one command:

```powershell
# Run once on each current device. The .kart file appears only after the
# DB-primary approval head has committed; the process then waits for collection.
kilogram-bootstrap account-recovery-quorum-listen `
  --state-dir .\kilogram-account\device `
  --request-file .\recovery-attempt.karq `
  --ticket-file .\device-1.kart `
  --route-policy auto

# Run on the recovering device after receiving the signed tickets.
kilogram-bootstrap account-recovery-quorum-collect `
  --request-file .\recovery-attempt.karq `
  --ticket-file .\device-1.kart `
  --ticket-file .\device-2.kart `
  --approval-dir .\recovery-approvals `
  --require-majority
```

The ticket binds the exact Request ID, expiry, approver certificate, Iroh
endpoint, bearer capability and route policy under the current device's
signature. QUIC authenticates that endpoint; the returned `.kara` is checked
again by the unchanged exact-roster verifier. The ticket is an explicit
one-shot consent capability because a disaster-recovery client is not yet an
enrolled device and therefore cannot mutually authenticate as one.

The Windows recovery panel now creates requests, runs current-device listeners,
collects multiple tickets, verifies saved approvals and displays the exact
freshness claim. Restore is enabled by an exact-package majority or by a
separately explicit reduced-assurance offline fallback; it never silently
downgrades a required majority. A roster change remains rejected until a joint
old/new-majority transition is installed. M0.9.24 adds that missing policy
layer: every participating device anchors `(account, epoch, roster digest,
previous transition ID)` in DB-primary trust, and a voter-set change advances
exactly one epoch only after strict majorities of both rosters sign the same
short-lived request.

The offline transition ceremony is intentionally explicit:

```powershell
# After enrollment/revocation, export the last old-roster checkpoint and the
# new checkpoint. Epoch zero uses the default all-zero predecessor.
kilogram-bootstrap account-recovery-policy-transition-request `
  --old-package-file .\root-old.karp `
  --old-witness-file .\root-old.karw `
  --new-package-file .\root-new.karp `
  --new-witness-file .\root-new.karw `
  --old-epoch 0 `
  --request-file .\roster-change.karpt

# Run on participating old/new devices. An overlap device counts in both
# thresholds; a new-only device never contributes to the old threshold.
kilogram-bootstrap account-recovery-policy-transition-approve `
  --state-dir .\kilogram-account\device `
  --request-file .\roster-change.karpt `
  --approval-file .\device-1.karpa

# Or publish each committed approval through a signed one-shot ticket. Keep
# the listener running while the collector fetches the exact .karpa.
kilogram-bootstrap account-recovery-policy-transition-listen `
  --state-dir .\kilogram-account\device `
  --request-file .\roster-change.karpt `
  --ticket-file .\device-1.karpticket `
  --route-policy auto

kilogram-bootstrap account-recovery-policy-transition-collect `
  --request-file .\roster-change.karpt `
  --ticket-file .\device-1.karpticket `
  --ticket-file .\device-2.karpticket `
  --approval-dir .\policy-approvals `
  --require-joint-majority

kilogram-bootstrap account-recovery-policy-transition-certify `
  --request-file .\roster-change.karpt `
  --approval-file .\device-1.karpa `
  --approval-file .\device-2.karpa `
  --certificate-file .\roster-change.karpc

kilogram-bootstrap account-recovery-policy-transition-install `
  --state-dir .\kilogram-account\device `
  --certificate-file .\roster-change.karpc
```

Certification fails unless both exact thresholds are met. Each signer commits
an anti-equivocation transition head before publishing `.karpa`; install is an
authenticated DB-primary transaction and only admits an active device in the
new roster. A later recovery verification may add
`--policy-certificate-file .\roster-change.karpc`; only an exact-package device
majority whose package extends that certified new policy receives
`cross_roster_fork_safety=true`. File exchange is implemented in this stage;
M0.9.25 also carries `.karpa` over the existing Iroh LAN/hole-punch/relay
transport. Its signed `.karpticket` binds the exact transition request,
approver certificate, endpoint, bearer token, expiry and route policy. The
collector rejects duplicate Device IDs, writes `{device_id}.karpa`
idempotently, and reports old/new thresholds separately. Collection alone
continues to report `cross_roster_fork_safety=false`; only the canonical
`.karpc` and its installation activate the new policy.

The Windows desktop places this lifecycle next to device-link. It shows three
independent states instead of one ambiguous success flag: the Root roster
operation, recovery-policy activation, and message-history recovery. It can
create `.karpt`, run a voter listener, collect multiple tickets, certify the
joint majority and install `.karpc` into one selected active device. Root and
device private keys remain inside their protected stores; the GUI passes only
public artifact paths and invokes the one-shot helper.

M0.9.26 adds permanent device removal as a separate stopped-runtime Root
operation. `kilogram-bootstrap device-remove` requires the exact exported
`.karp`/`.karw` pair from before the change, rejects an unknown device and the
last active device, persists a Root-signed revocation, and republishes the
complete active-device list at the exact next authority revision. If execution
stops between those two Root writes, recovery export remains fail-closed and an
exact retry repairs the list without allocating another revocation sequence.

The command also publishes a public revocation, refreshed device list, and the
exact after-change `.karp`/`.karw` pair, then records that pair as the current
local recovery checkpoint. The desktop requires the full Device ID to be typed
again, fills those exact before/after paths into the existing joint-majority
policy transition, and updates the draft runtime device-list path. It reports
device removal, recovery-policy activation, runtime peer-directory refresh,
ratchet/session retirement, and old-history availability independently. In
particular, revocation does not erase ciphertext or plaintext already held by
the removed device.

M0.9.27 activates that removal in a running process. Authenticated loopback IPC
version 5 accepts only a verified same-account monotonic removal-only device
list which retains the running device's exact certificate. One vault-primary
transaction installs its authority high-water mark and retires every revoked
device's ratchet session and remembered prekey-pool observation. The public
runtime ticket is then atomically replaced while the current Endpoint ID and
route policy remain unchanged; repeating the exact update is idempotent.

```powershell
cargo run -p kilogram-cli -- runtime-ipc-apply-device-directory `
  --ipc-file C:\Kilogram\private\runtime.ipc.json `
  --device-list-file C:\Kilogram\public\devices-after.kadl
```

Peers already reload that public ticket before materializing an outbound queue
item. Once they observe the refresh, new recipient tables exclude the revoked
Device ID and their corresponding ratchet/prekey observations are retired in
the same state transaction. A previously materialized recipient table is part
of an immutable signed event and is not rewritten. The CLI and desktop report
that boundary separately: future fanout is updated, old signed slots are
immutable, and existing history copies remain readable. If the applied list
path differs from the launch profile, the UI reports profile convergence as a
separate state.

M0.9.28 removes that restart gap. The live update now appends a device-signed,
hash-chained directory receipt inside the same vault-primary transaction that
installs authority and retires ratchet state. On restart the actor verifies the
receipt chain and exact Root-signed list digest before opening IPC or publishing
a ticket; an older launch-profile roster is not used as fallback. Missing or
replaced receipt input fails closed and names the repair path.

Runtime IPC v6 exposes the applied revision, receipt generation, roster digest,
launch/applied paths and explicit convergence/restart state:

```powershell
cargo run -p kilogram-cli -- runtime-ipc-device-directory-status `
  --ipc-file C:\Kilogram\private\runtime.ipc.json
```

The desktop reads this status on connect. When profile convergence is required,
`Reconcile launch profile` verifies the exact connected IPC descriptor, state
directory, old path, new canonical non-symlink path and unchanged profile bytes;
it then atomically changes only `device_list_file` and reloads the result. The
runtime itself still has no general configuration-file write authority.

M0.9.29 introduced an explicit wide-area publication/fetch adapter. M0.9.33
now addresses each publisher-device/recipient-account pair through the hash of
an unrelated Ed25519 write key carried in signed connection ticket v13. The
private capability is deterministically derived under a separate KDF domain
from protected local device material and is never persisted or uploaded. The
store can verify PUT authority without learning an Account ID or Device ID.

The publishing device signs a short-lived monotonic head, HPKE-seals it
separately to every active device in the peer's last verified account
directory, and uploads only the opaque envelope. The store still observes IP
addresses, channel access, timing, generation, and ciphertext size;
this is pseudonymous lookup, not metadata anonymity.

With both contacts already enrolled, the running actors expose:

```powershell
cargo run -p kilogram-cli -- runtime-ipc-publish-ticket `
  --ipc-file C:\Kilogram\private\runtime.ipc.json `
  --conversation friends `
  --peer-account <PEER_ACCOUNT_ID> `
  --service-base-url https://ticket-store.example

cargo run -p kilogram-cli -- runtime-ipc-refresh-contact-ticket `
  --ipc-file C:\Kilogram\private\runtime.ipc.json `
  --conversation friends `
  --peer-account <PEER_ACCOUNT_ID> `
  --service-base-url https://ticket-store.example
```

Fetch validates the publication, complete ticket, membership, account/device,
route, authority and prekey state before atomically replacing the existing
contact descriptor. Each device persists a signed observation high-water and
rejects an older or conflicting generation after observation; exact retries are
idempotent. First contact still requires an independently verified ticket, and
the repository does not yet ship a public Internet object service. The Windows
desktop exposes the same two explicit actions without enabling a background
task.

M0.9.30 adds the separately runnable `kilogram-ticket-store`. It listens only
on loopback HTTP and must sit behind an operator-controlled HTTPS reverse proxy:

```powershell
cargo run -p kilogram-ticket-store -- `
  --listen 127.0.0.1:8787 `
  --data-dir C:\Kilogram\ticket-store-data `
  --retention-seconds 900 `
  --trust-x-real-ip
```

The service stores only a pseudonymous 32-byte channel, declared generation,
service receipt/expiry and the opaque HPKE body in durable Redb. Greater
generations replace atomically, exact retries are idempotent, and rollback or a
different body at the same generation returns HTTP 409. Fixed retention,
record/channel/connection limits, bounded HTTP parsing and per-IP/global rate
limits, including a 1 GiB default combined-body cap, are enforced. The service
requires an Ed25519 authorization over the exact channel, generation, body
length and body digest. Because the channel is derived from that public write
key, another key cannot claim a known channel or inject an arbitrary high
generation. GET remains capability-addressed but unauthenticated. Deployment and
two-network verification are in
[`docs/M0.9.30-OPAQUE-STORE-INTERNET-TEST-RU.md`](docs/M0.9.30-OPAQUE-STORE-INTERNET-TEST-RU.md).

M0.9.31 adds signed opt-in foreground publish/refresh automation; M0.9.32
compacts its append-only publication, observation, policy, and attempt chains
behind a device-signed crash-safe checkpoint. Neither stage installs a Windows
scheduled task or hidden background service.

The queue command prints `runtime_ipc_request_id` before connecting. If its
result is uncertain, repeat the same message with `--request-id <PRINTED_ID>`;
the runtime returns the existing Queue ID instead of creating a duplicate.

The contact stores the canonical absolute descriptor path, so the same file
must be atomically refreshed after Bob restarts. In M0.9.10 this path is a local
development adapter (for example a synchronized folder), not a global
discovery protocol. The queued body is encrypted at rest and is not printed by
the status command. `--poll-milliseconds`, `--retry-base-seconds`,
`--retry-max-seconds`, and `--auto-sync-seconds` tune the runtime; setting the
last option to zero disables periodic sync.

Keep the IPC descriptor in a private local directory: it contains a bearer
secret and must not be placed in a synchronized/shared folder. It is signed by
the runtime device and names only `127.0.0.1`; it is not part of the P2P wire
protocol. The older direct outbox commands remain useful only as offline M0
adapters when no runtime/UI owns the state.

For every additional device in Bob's signed list, export its current public
pool and repeat `--peer-prekey-pool-file <DEVICE.prekeys>` on the listener:

```powershell
cargo run -p kilogram-cli -- ratchet-prekey-pool `
  --state-dir .tmp/bob-2 `
  --pool-file .tmp/bob-2.prekeys
```

The listener adds its own current pool automatically and rejects incomplete,
duplicate, expired, rolled-back, or mismatched device coverage. A pool contains
16 OTKs and is valid for seven days by default; `--refresh` publishes the next
generation explicitly.

In another terminal, connect and send a message:

```powershell
cargo run -p kilogram-cli -- connect `
  --state-dir .tmp/alice `
  --ticket-file .tmp/listener.ticket `
  --expect-account <BOB_ACCOUNT_ID> `
  --message "hello"
```

The one-shot listener exits after acknowledging one event; `runtime` returns to
listening. Reusing a state directory preserves the application device ID and
advances its author sequence across restarts. Ordinary commands retain an
exclusive outer lock. The runtime instead holds the same lock only during one
accepted application session and waits briefly for a foreground command, so do
not start two runtimes or otherwise introduce multiple concurrent state writers
for one state directory.

Inspect and cryptographically verify the local history after either process has
exited:

```powershell
cargo run -p kilogram-cli -- history --state-dir .tmp/alice
cargo run -p kilogram-cli -- history --state-dir .tmp/bob
```

Events are stored as immutable content-addressed files beneath
`STATE_DIR/events`, together with immutable authorization sidecars. Readable
message bodies are separate encrypted local-only projections beneath
`STATE_DIR/local-messages`; they are never part of sync. The `history` command
verifies the event and authorization against the installed membership, then
opens the matching local projection and prints the current causal frontier. Its
file-order output is deterministic but is not yet a chat timeline. M0.6.1 state
without authorization sidecars and pre-M0.7.4 single-recipient events are
intentionally not migrated. Direct local projections v1 remain readable;
history-rewrapped projections use v2 and retain signed source provenance.

To recover old text history on a newly enrolled device of the same account,
publish a fresh root-signed list containing both devices. On the live source:

```powershell
cargo run -p kilogram-cli -- history-rewrap-export `
  --state-dir .tmp/bob-1 `
  --conversation m0-local-smoke `
  --device-list-file .tmp/bob-devices.snapshot `
  --recipient-device <BOB_2_DEVICE_ID> `
  --range-start 0 `
  --count 256 `
  --bundle-file .tmp/bob-2-history.rewrap
```

After installing the same conversation membership on the new device:

```powershell
cargo run -p kilogram-cli -- history-rewrap-import `
  --state-dir .tmp/bob-2 `
  --conversation m0-local-smoke `
  --bundle-file .tmp/bob-2-history.rewrap
```

`source_inventory_complete=true` means that this bundle covers the source
device's entire signed text inventory. It is not a global completeness proof if
the source itself has a stale or incomplete replica. Bundles contain no ratchet
session keys and can be followed by ordinary sync for remaining events.

To synchronize missing events, start `listen` again on one device and run:

```powershell
cargo run -p kilogram-cli -- sync `
  --state-dir .tmp/alice `
  --ticket-file .tmp/listener.ticket `
  --expect-account <BOB_ACCOUNT_ID>
```

Each round accepts at most 4,096 inventory IDs and transfers at most 64 events
in each direction. One `sync` invocation automatically continues for up to 64
rounds on the same Iroh connection and finishes with
`sync_more_available=false`. This full-ID inventory is an M0 mechanism, not the
future compact Merkle summary: once a local conversation exceeds 4,096 events,
this development profile must be replaced rather than treated as scalable sync.

For an interruption/reconnect test, pass `--max-rounds 1`. If more events
remain, both peers finish the completed round cleanly with `status=paused` and
`sync_resume_checkpoint=event-store`. Restart the listener, transfer its new
ticket, and run `sync` again. A fresh session-bound inventory is signed, while
the durable event stores ensure that only still-missing events are transferred.
An explicit portable cursor is intentionally deferred until full-ID inventory
is replaced by a compact authenticated summary. The development-only
`seed-history` command creates ratchet-encrypted fixture events and requires the
other account's public certificate, root-signed device list, and signed pool
through `--peer-certificate-file`, `--peer-device-list-file`, and
`--peer-prekey-pool-file`. Generate the latter offline with
`ratchet-prekey-pool --state-dir <PEER_STATE> --pool-file <FILE>`;
see [`docs/M0.4-RESUMABLE-SYNC-TEST-RU.md`](docs/M0.4-RESUMABLE-SYNC-TEST-RU.md).

The connection ticket is public addressing and authorization data: it contains
the listener's Iroh address, root-signed public device certificate, complete
root-signed device list/authority snapshot, one fresh device-signed prekey pool for
every listed device, allowed requester Account ID, per-peer publication write
key, and route policy.
The certified listener device signs the whole mapping, so tampering is detected
before a connection or inventory is sent. Possession of the ticket alone is
insufficient: the requester must present a certificate and authority snapshot
for the allowed account and prove possession of its device key.
The ticket contains neither the Iroh endpoint secret nor any application secret.
Ticket JSON, Postcard messages, and development conversation-label derivation
remain provisional choices. Ticket v13 intentionally does not decode v1-v12
tickets; restart the listener to generate a ticket matching this build. See
[`RFC-0002`](docs/RFC-0002-account-device-authority.md) for snapshot and
first-contact freshness boundaries.

## Security and protocol baseline

[`RFC-0125`](docs/RFC-0125-m11-threat-model-and-security-claims.md) defines the
M1.1 threat model, current claims and explicit non-guarantees.
[`PROTOCOL-COMPATIBILITY.json`](PROTOCOL-COMPATIBILITY.json) and
[`RFC-0126`](docs/RFC-0126-m11-protocol-compatibility-baseline.md) inventory the
experimental cross-process and interoperability versions, ALPN identifiers and
cryptographic domains. The inventory prevents silent constant drift; it does
not make the current Postcard structures a final cross-language wire format.
[`CANONICAL-WIRE-SCHEMA.json`](CANONICAL-WIRE-SCHEMA.json),
[`CANONICAL-WIRE-VECTORS.json`](CANONICAL-WIRE-VECTORS.json), and
[`RFC-0127`](docs/RFC-0127-m111-canonical-wire-and-golden-vectors.md) define the
first inactive deterministic-CBOR candidate schemas and reproducible byte,
Ed25519-signature, and BLAKE3-ID vectors. They are conformance material only:
the runtime still uses Postcard, and activation requires a separately versioned
migration. [`CANONICAL-AUTHORITY.cddl`](CANONICAL-AUTHORITY.cddl),
[`CANONICAL-AUTHORITY-SCHEMA.json`](CANONICAL-AUTHORITY-SCHEMA.json),
[`CANONICAL-AUTHORITY-VECTORS.json`](CANONICAL-AUTHORITY-VECTORS.json), and
[`RFC-0128`](docs/RFC-0128-m112-canonical-authority-and-session.md) extend that
inactive profile through the Root-signed Device certificate, revocation and
authority snapshot to a session-bound Device authorization. Rust performs
strict decode/verification, while an independent JavaScript/Node reference
reconstructs every byte and Ed25519 signature. None of these baselines turns
the M1.0.0 technical PoC into a
production/security release.

[`RFC-0178`](docs/RFC-0178-m1152-canonical-sync-historical-signature-bridge.md)
records a pre-activation compatibility constraint: historical Postcard event
signatures cannot be translated into native canonical signatures without the
original authors' keys. The inactive bridge preserves and re-verifies the exact
authorized-event bytes. The allocated canonical sync v1 ALPN therefore remains
unregistered and undialed until a separately identified history-compatible
generation integrates that bridge.

[`RFC-0179`](docs/RFC-0179-m1153-typed-history-compatible-sync-event-carrier.md)
allocates that successor as `kilogram/m1/sync/cbor/2` and gives every event a
typed `(namespace, Event ID)` identity. Its closed carrier verifies either the
exact historical Postcard bridge or a native canonical event without sniffing
or fallback.

[`RFC-0180`](docs/RFC-0180-m1154-history-compatible-canonical-sync-v2-frames.md)
defines the complete closed inventory, diff, event-batch, complete,
pause/paused and rejection frame set over those typed keys and carriers. This
remains conformance-only.

[`RFC-0181`](docs/RFC-0181-m1155-typed-canonical-sync-v2-session-checkpoint.md)
adds a separate Device-signed, hash-linked durable checkpoint for `/cbor/2`.
The checkpoint signs the exact protocol identifier and keeps cumulative
evidence as namespace-aware Event keys, so restart cannot collapse legacy and
native-canonical identities. The signed ticket still does not advertise
`/cbor/2`, and no endpoint registers or dials the new ALPN.

[`RFC-0182`](docs/RFC-0182-m1156-authenticated-history-compatible-sync-capability.md)
migrates the portable connection ticket from v12 to v13 and its separately
Device-signed sync capability from v1 to v2. The inactive candidate is now
exactly `/cbor/2`; `/cbor/1` and old ticket/capability generations fail closed.
The active set still contains only Postcard v6, `canonical_dial_enabled` is
false, and `/cbor/2` remains absent from endpoint registration and dial paths.

[`RFC-0183`](docs/RFC-0183-m1157-dormant-history-compatible-sync-runtime-adapter.md)
adds a transport-independent dormant client/server state machine for exact
`/cbor/2` frames. Its generic store contract preserves the full typed Event
key, and a mandatory policy hook authorizes each received carrier before it can
reach storage. Regression covers both legacy Postcard and native canonical
carriers in both transfer directions. There is still no active store, runtime
membership policy, checkpoint transaction, endpoint registration or dial path;
Postcard v6 remains the only active synchronization wire.

[`RFC-0184`](docs/RFC-0184-m1158-dormant-atomic-typed-sync-store.md)
implements the dormant `/cbor/2` store contract as a separately versioned redb
database. Its immutable key combines conversation ID, Event namespace and
Event ID; reads strictly revalidate the closed carrier, while a write batch is
preflighted and committed atomically with immediate durability. Reopen,
idempotence, corruption and conflict regression is covered, but installed
Postcard history is not imported and this database is not used by the active
runtime. Membership policy, checkpoint coupling and capability-driven
activation remain separate fail-closed work.

[`RFC-0185`](docs/RFC-0185-m1159-dormant-cross-format-membership-policy.md)
adds the concrete dormant membership policy required before a received
`/cbor/2` carrier may reach that store. Either the installed Postcard
membership snapshot or its future canonical-CBOR successor can authorize both
the exact legacy carrier and a native canonical event, while snapshot
signature, conversation binding, event authorization and membership are all
reverified fail closed. This deliberately avoids forcing owners to re-sign
existing conversation membership solely for migration. Legacy import,
checkpoint/store coupling and authenticated capability selection remain
inactive follow-up work.

[`RFC-0186`](docs/RFC-0186-m1160-dormant-bounded-legacy-history-import.md)
adds the dormant importer from the installed filesystem `EventStore` into the
separate namespace-aware `/cbor/2` carrier database. A deterministic plan binds
the exact verified Postcard membership snapshot and at most 4096 strictly
ordered source events; pages contain at most 64 events and preserve each exact
authorized Postcard payload inside the legacy bridge instead of synthesizing a
native canonical event. Resume cursors are plan-bound, skipped prefixes and
changed source claims fail closed, and each page uses one atomic carrier-store
transaction. The cursor itself is deliberately not durable yet, so atomic
cursor/store/checkpoint coupling and authenticated runtime selection remain
inactive follow-up work.

[`RFC-0187`](docs/RFC-0187-m1161-dormant-atomic-legacy-import-checkpoint.md)
makes that local import cursor durable without overstating network readiness.
The plan-scoped fixed-format checkpoint and its carrier page are committed in
one immediate-durability redb transaction; stale/skipped cursors, corruption,
conflicts and mismatched plans fail closed, while an exact lost-response retry
is idempotent. This is local migration progress, not the Device-signed peer
session checkpoint: `/cbor/2` remains unregistered and undialed until explicit
runtime/checkpoint and authenticated capability-selection work is complete.

[`RFC-0188`](docs/RFC-0188-m1162-dormant-signed-session-bootstrap.md) now gates
the first Device-signed `/cbor/2` session checkpoint on completion of that exact
durable import plan. The immutable signed record and its head are committed in
one immediate-durability redb transaction, verified again on read/reopen and
replayed idempotently. Only sequence 1 is integrated: successor checkpoints,
mutual authenticated capability selection and active transport remain pending,
so `/cbor/2` is still unregistered and undialed.

[`RFC-0189`](docs/RFC-0189-m1163-dormant-signed-session-successor-store.md)
extends that dormant journal with atomic Device-signed successor append and
bounded full-chain restore. Every immutable record, signature, checkpoint ID,
predecessor edge and transition is reverified after reopen; gaps, forks,
corruption and missing ancestry fail closed. Runtime frame transitions do not
yet emit or resume from these checkpoints, so `/cbor/2` remains unregistered
and undialed pending runtime integration and mutual capability selection.

[`RFC-0190`](docs/RFC-0190-m1164-checkpoint-bound-runtime-frame-journal.md)
adds the missing local exact-frame prerequisite for restart. A versioned redb
runtime record binds either no pending client frame or the strict canonical
Inventory/EventBatch bytes to the current verified signed checkpoint. Bootstrap
and successor writes create or rebind that record atomically; frame install is
write-once, exact retry is idempotent, and stale, conflicting, malformed or
orphan state fails closed. The state machine still does not advance or resume
from this journal, so active Postcard v6 is unchanged and `/cbor/2` remains
unregistered and undialed.

[`RFC-0191`](docs/RFC-0191-m1165-atomic-runtime-transition-transaction.md)
adds the atomic local transition prerequisite. One immediate-durability redb
transaction now commits verified received carriers, the immutable signed
successor, its replacement head and the exact successor-bound pending frame.
The previously restored runtime is an optimistic concurrency token; exact
lost-response retry is idempotent, while stale state, an orphan successor or a
carrier conflict rejects the whole transition. The dormant adapter still does
not invoke this primitive, so active Postcard v6 is unchanged and `/cbor/2`
remains unregistered and undialed.

The current operator-facing activation boundary is specified by
[`RFC-0210`](docs/RFC-0210-m1186-desktop-canonical-sync-v2-activation.md),
[`RFC-0211`](docs/RFC-0211-m1187-canonical-sync-v2-runtime-observability.md),
and
[`RFC-0212`](docs/RFC-0212-m1188-canonical-sync-v2-guided-restart.md).
Together they keep signing authority offline, expose only authenticated
read-only loaded/configured policy state, and require an exact verified fresh
runtime after every desktop activation apply. The public default remains
legacy-only.

[`RFC-0213`](docs/RFC-0213-m1189-canonical-sync-v2-public-rollout-decision.md)
turns the next public-rollout choice into a fail-closed decision gate. The
current verdict is `hold`: cohort assignment, private local health evidence,
N/N-1 production interoperability, an operational containment drill and an
independent security review remain mandatory. No runtime consumes this
decision manifest, and the public default is still `legacy-only`.

[`RFC-0214`](docs/RFC-0214-m1190-rollout-local-authority.md) implements the
first two local prerequisites without activating them: a signed, monotonic
release-policy chain over an installation-only random cohort seed, and at most
sixteen durable privacy-safe health aggregates with explicit export only. The
new crate has no runtime or network consumer, returns no activation authority,
and keeps the public default `legacy-only` while N/N-1 interoperability and a
real containment rehearsal remain open.

[`RFC-0216`](docs/RFC-0216-m1192-peer-capability-floor.md) makes the
first-contact downgrade boundary explicit. An extension-free legacy ticket is
`legacy-unasserted`, not proof that its peer is old. A current invitation or an
authenticated canonical capability can raise a monotonic local floor; once
pinned, extension removal or authority/publication regression is quarantined
instead of silently falling back. The model is dormant and does not change the
public `legacy-only` default.

[`RFC-0217`](docs/RFC-0217-m1193-current-peer-invitation.md) defines the
Device-signed current invitation that can safely raise that floor. The bounded
outer artifact commits to the entire compatible connection ticket, its exact
independently signed canonical capability and all Account, Device, endpoint,
authority, publication and validity bindings. Creation is no-clobber and
inspection never prints the embedded ticket. Import, contact enrollment and
network connection remain deliberately inactive until the durable pin store is
available; the public default is still `legacy-only`.

[`RFC-0218`](docs/RFC-0218-m1194-durable-peer-capability-store.md) persists the
floor as a bounded per-peer chain of local Device-signed redb records. Current
invitation import verifies the local Account binding, commits the exact
invitation requirement and capability pin, and only then exports the embedded
ticket to a new file. Stripping or regression after a pin is durable
quarantine; network input cannot clear it. Runtime consumption and whole-store
rollback resistance without an external witness remain explicit non-claims,
and the public default remains `legacy-only`.

[`RFC-0219`](docs/RFC-0219-m1195-dormant-rollout-controller.md) adds the
dormant fail-closed rollout evaluator. It can only hold or propose one bounded
Device-approved step after matching signed policy and authenticated local
health; it cannot write activation state or sign approval. Emergency
containment preserves already authenticated canonical evidence, cannot enroll
a legacy-only installation and cannot clear itself. No runtime, desktop or CLI
consumer is enabled, so the public default remains `legacy-only`.

[`RFC-0220`](docs/RFC-0220-m1196-read-only-rollout-controller-observer.md)
exposes that decision through a bounded offline CLI status command. It opens
only an already initialized rollout database through redb's read-only API,
validates the explicit pinned release key and Device activation authority, and
prints a privacy-safe hold or proposal. A missing store remains absent and
means hold; the command cannot approve or apply activation, use runtime IPC or
perform network I/O. The public default remains `legacy-only`.

[`RFC-0221`](docs/RFC-0221-m1197-rollout-containment-rehearsal.md) closes a
containment-recovery edge case: a later healthy policy can no longer make the
controller propose a normal step while emergency containment is active.
Health is additionally bound to the exact release artifact. A deterministic
640-case controller matrix and corrupt/partial redb rehearsals preserve the
explicit Device approval boundary; public behavior remains `legacy-only`.

[`RFC-0222`](docs/RFC-0222-m1198-exact-binary-two-host-portability.md) records
the exact-binary portability gate for that dormant control plane. The same
verification harness and debug CLI were SHA-256 matched on two physical
Windows hosts; both passed 56/56 rollout tests, the named end-to-end rehearsal
and absent-store/operator no-create observers. Only bounded anonymous evidence
is tracked. The SSH control channel was not a peer-network test, and the public
default remains `legacy-only`.

[`RFC-0223`](docs/RFC-0223-m1199-offline-release-keyring.md) separates the
long-lived offline release trust root from at most eight operational policy
keys. Root-signed complete snapshots form a monotonic predecessor-bound chain;
keys cannot disappear or mutate, revocation is irreversible, and a narrow
containment-only key cannot authorize normal rollout. The keyring remains a
dormant pure-verification primitive with no embedded production root, policy
delivery, runtime/desktop/CLI consumer or automatic enrollment. Public behavior
therefore remains `legacy-only`.

[`RFC-0224`](docs/RFC-0224-m1200-rotation-aware-policy-bundle.md) binds each
release policy to its exact root-signed keyring snapshot, operational signer
and narrow purpose. Successive policies can cross exactly one verified key
rotation while retaining the existing exact policy-predecessor chain. A
containment-only key may stop rollout but cannot expand it. The self-contained
bundle remains dormant and has no durable store, downloader or runtime
authority; public behavior remains `legacy-only`.

[`RFC-0225`](docs/RFC-0225-m1201-atomic-policy-inbox.md) adds an explicit-file
inbox for those bundles. A bounded regular file is fully verified before one
immediate-durability transaction appends the immutable record and head; reopen
revalidates the complete bounded chain. Malformed, stale, forked, foreign,
oversized or unsafe input is rejected without changing the head. There is no
downloader, background polling, remote administration or activation authority,
so public behavior remains `legacy-only`.

[`RFC-0226`](docs/RFC-0226-m1202-device-signed-rollout-approval.md) bridges an
eligible rollout proposal to the existing activation model without transferring
authority to release infrastructure. An explicit local action creates a bounded
Device-signed approval over the exact trusted bundle, proposal, activation head
and independently Device-signed candidate record. Changed policy/head, tamper,
wrong Device and evidence-free containment fail closed; no persistence, runtime
IPC or network side effect occurs. Public behavior remains `legacy-only`.

[`RFC-0227`](docs/RFC-0227-m1203-explicit-containment-recovery.md) makes
leaving emergency containment a distinct Device-signed ceremony. A healthy
root-verified normal policy and exact local health are prerequisites rather
than authority; explicit local approval must preserve the current migration
target and authenticated evidence. Changed policy, health, Device or head fail
closed, and `canonical-required` remains outside this public controller. No
state is persisted and the public default remains `legacy-only`.

[`RFC-0228`](docs/RFC-0228-m1204-rollout-operator-ux.md) exposes the complete
release trust, policy, health, controller and Device-activation state through a
privacy-safe CLI observer and an explicitly configured read-only Windows panel.
Policy import, Device approval apply and containment recovery remain separate
confirmation-bound CLI ceremonies with exact artifact IDs; the desktop has no
rollout toggle or signing authority. Missing stores remain absent, automatic
enrollment is forbidden and the public default remains `legacy-only`.

[`RFC-0229`](docs/RFC-0229-m1205-rollout-end-to-end-rehearsal.md) joins those
pieces in one disposable end-to-end rehearsal. The offline root verifies a
complete policy/key-rotation chain; installation health follows that verified
chain; explicit Device approval, containment and explicit recovery are tested
together. Interrupted apply can repair only the missing high-water for the
same exact Device-signed artifact. Foreign, stale, truncated and forked input
fails closed. The exact implementation binaries also passed the full rollout
suite and named rehearsal on two physical Windows hosts with matching hashes;
this is portability evidence, not an independent security review. Public
behavior remains `legacy-only`, and accept-canary still requires a separate
decision plus independent security review.

[`RFC-0230`](docs/RFC-0230-m1206-peer-capability-transport-enforcement.md)
enforces the durable peer capability floor in the real outbound sync path
before an Iroh endpoint is bound. A signed canonical candidate is pinned before
network use, stripping it after the pin durably quarantines the peer, and a
mutually signed persisted canonical selection remains authoritative for resume
without legacy fallback. Unknown extension-free first contact remains honest
`legacy-unasserted` and does not create a capability store; generic
first-contact stripping detection is still an explicit non-claim. Wire/IPC are
unchanged and the public default remains `legacy-only`.

[`RFC-0231`](docs/RFC-0231-m1207-peer-capability-two-host-rehearsal.md)
confirms that enforcement with one exact debug executable on two physical
Windows hosts. Extension-free first contact retained legacy interoperability
without creating a capability store; a previously signed candidate was then
quarantined before endpoint creation when stripped; and a persisted mutually
signed canonical selection resumed on `/cbor/2` without fallback even when the
current optional extension was removed. Raw state, tickets, addresses and
identifiers remain outside Git. The public default remains `legacy-only`.

[`RFC-0232`](docs/RFC-0232-m1208-automated-runtime-enforcement.md) applies the
same durable decision to queued delivery and scheduled runtime sync. Every
authenticated endpoint candidate is preflighted before message materialization
or network use; quarantined work is skipped for the process lifetime without a
retry or mailbox fallback, then safely rechecked from durable state after
restart. A blocked contact cannot starve other due contacts. Wire/IPC remain
unchanged, automatic recovery is absent and the public default is still
`legacy-only`.

[`RFC-0233`](docs/RFC-0233-m1209-runtime-quarantine-observability.md) exposes
durable quarantine, process-local scheduler suppression and ordinary network
retry as three distinct privacy-safe states through read-only IPC. Opaque
contact IDs replace raw identity and no clear, retry, downgrade or recovery
authority is added.

[`RFC-0234`](docs/RFC-0234-m1210-device-authorized-peer-reenrollment-plan.md)
defines an offline Device-signed re-enrollment plan tied to the exact old
quarantine head, old and replacement Root-signed authorities, fresh invitation
and monotonic history. The plan cannot itself clear quarantine or use network.

[`RFC-0235`](docs/RFC-0235-m1211-durable-peer-reenrollment-acceptance.md)
persists explicit acceptance in a separate immediate-durability store. A
current Device signs the receipt; replay is idempotent, while a second
successor, changed context, fork or corruption fails closed.

[`RFC-0236`](docs/RFC-0236-m1212-fresh-start-peer-reenrollment-consumption.md)
makes an accepted successor usable only through a Device-signed
`prepared -> consumed` transition on a fresh runtime start before endpoint
creation. It preserves the predecessor contact and quarantine as audit
evidence and does not auto-send queued work.

[`RFC-0237`](docs/RFC-0237-m1213-peer-reenrollment-two-host-rehearsal.md)
records exact-binary two-host evidence for that fresh-start path. A quarantined
predecessor stayed blocked, a substituted descriptor failed before network,
and the accepted successor delivered queued ciphertext once; old readable
history remained a separate problem.

[`RFC-0238`](docs/RFC-0238-m1214-canonical-runtime-ipc-peer-reenrollment-contract.md)
defines a dormant canonical IPC codec for inspect, plan, approve, accept and
status without adding those mutations to active runtime IPC. Only opaque IDs,
verified summaries and confirmation phrases cross the boundary.

[`RFC-0239`](docs/RFC-0239-m1215-read-only-runtime-peer-reenrollment-adapter.md)
connects only inspect and status to active IPC. Existing stores are opened with
no-create/no-repair semantics; plan, approve and accept are rejected before
store access, and secrets, tickets, endpoints and paths remain hidden.

[`RFC-0240`](docs/RFC-0240-m1216-fresh-start-peer-reenrollment-mutation-adapter.md)
adds explicit plan, approve and accept to authenticated IPC behind exact
descriptor, Device, authority, quarantine and typed-confirmation checks. A
signed monotonic journal makes crash points visible and resumable; only a
complete ceremony can be consumed on a later fresh start.

[`RFC-0241`](docs/RFC-0241-m1217-guided-desktop-peer-reenrollment-ceremony.md)
guides that ceremony in the Windows client without moving identity secrets or
network authority into the GUI. Consent resets on any signed-context drift;
success requires a clean desktop-owned runtime restart and exact consumed
receipt/transition verification.

[`RFC-0242`](docs/RFC-0242-m1218-explicit-old-history-recovery-plan.md)
separates replacement-Device enrollment from old-history access. Device-signed
body-free source claims form a bounded inventory; divergence blocks planning,
and a content-addressed plan requires a separate history-owner signature over
the exact authority, membership, recipient, source, ranges and checkpoints.
No transfer, rewrap, store, network or active IPC authority is included.

[`RFC-0243`](docs/RFC-0243-m1219-durable-old-history-recovery-consent.md)
persists that exact source-owner consent in a separate Account/Device-bound
immediate-durability store. First commit rechecks the complete live context;
exact replay remains idempotent after expiry, while competing plans, foreign
owners, orphaned records and corruption fail closed. The read-only projection
contains no message bodies or execution authority.

[`RFC-0244`](docs/RFC-0244-m1220-bounded-single-source-history-recovery-execution.md)
executes that durable consent locally in bounded source-signed history-rewrap
chunks. The replacement Device produces encrypted local projections and
recipient-signed checkpoints; one immediate append-only journal makes restart
and exact replay idempotent while divergent output fails closed. Product
history import, network transfer, multi-source scheduling, IPC and desktop
authority remain outside this stage.

[`RFC-0245`](docs/RFC-0245-m1221-atomic-recipient-history-store-import.md)
atomically publishes one exact committed recovery chunk into the recipient's
ordinary event and encrypted projection stores. A recipient-Device-signed
linear receipt chain, state transaction and vault-primary dual write make
restart and exact replay fail closed without granting network, IPC or desktop
authority; public default remains `legacy-only`.

[`RFC-0246`](docs/RFC-0246-m1222-authenticated-history-recovery-transfer-inbox.md)
separates the source execution journal from recipient state with a bounded
canonical source-Device-signed envelope. The recipient inbox atomically stages
exact encrypted artifacts and a linear backlog, while the recipient-signed
import receipt chain still controls consumption order; no network, IPC or
desktop authority is added.

[`RFC-0247`](docs/RFC-0247-m1223-authenticated-iroh-history-transfer-session.md)
adds a dedicated bounded Iroh session for one exact M1.2.22 envelope. The
source-signed request binds both authenticated Endpoint IDs, Devices, nonce and
transfer; durable recipient staging precedes its signed response, exact replay
is idempotent, and the active runtime still does not register this authority.

[`RFC-0248`](docs/RFC-0248-m1224-durable-history-transfer-outbox.md) persists
the exact signed request before networking and the exact signed receipt after
it in a bounded immediate-durability outbox. Restart preserves nonce and
Endpoint bindings; competing intent/receipt and partial commit fail closed,
while runtime, IPC and desktop remain outside the authority boundary.

[`RFC-0249`](docs/RFC-0249-m1225-explicit-restart-safe-history-transfer-executor.md)
adds an explicitly invoked executor for one durable pending request. Its
bounded retries always send the exact stored bytes over the dedicated ALPN,
conservatively classify post-connect ambiguity, persist a verified receipt
before success and never reopen the network for an acknowledged transfer.

[`RFC-0250`](docs/RFC-0250-m1226-explicit-bounded-recipient-acceptor.md)
adds the matching explicitly invoked recipient acceptor. A caller-owned
endpoint accepts at most eight sequential dedicated-ALPN sessions with bounded
idle, request and completion deadlines; rejected sessions consume a slot but
do not block the remaining finite budget, and no background listener or import
authority is created.

[`RFC-0251`](docs/RFC-0251-m1227-bounded-multi-source-recovery-scheduler.md)
adds finite fair scheduling across at most eight caller-supplied durable source
intents. Every candidate is preflighted before network; one exact attempt per
pending source per round prevents an unavailable source from starving the
others, while round and total budgets leave unfinished requests resumable.

[`RFC-0252`](docs/RFC-0252-m1228-durable-recipient-recovery-coordinator.md)
adds a separate durable recipient coordinator over approved selections, exact
staged-transfer heads and recipient-signed import receipt heads. Planning is
read-only; explicit apply revalidates the exact observation under the state
lock and atomically advances only opaque IDs and monotonic progress. It neither
opens the network nor imports history.

[`RFC-0253`](docs/RFC-0253-m1229-explicit-recipient-recovery-import-plan.md)
adds a read-only, coordinator-bound plan for the next unimported staged page
and an explicit one-transfer apply. The coordinator and import are revalidated
under one state lock, linear backlog generations cannot be skipped, and a
restart after durable import but before coordinator refresh resumes without
duplicating events. No automatic loop, runtime/desktop command or network
authority is added.

[`RFC-0254`](docs/RFC-0254-m1230-bounded-multi-source-recipient-import-round.md)
adds an explicit bounded recipient-side round across caller-ordered recovery
sources. Every source and membership is preflighted before the first import;
each source receives at most one sequential import per round, and an exact
durable prefix can be resumed or replayed without duplicate events. The round
does not discover sources, open the network or gain runtime/desktop authority.

[`RFC-0255`](docs/RFC-0255-m1231-durable-recipient-import-round-intent.md)
persists one explicitly confirmed recipient import round as a signed,
content-addressed local intent. Read-only inspection verifies exact ordered
prefix progress across restarts, including the import-before-coordinator-refresh
window; explicit consumption is blocked until the final coordinator is durable.
The intent itself never imports history, opens the network, discovers sources
or grants runtime/desktop authority.

[`RFC-0256`](docs/RFC-0256-m1232-explicit-durable-recipient-import-round-executor.md)
adds an explicit foreground executor for exactly one active signed intent.
A read-only content-addressed plan matches caller-supplied live memberships;
`apply_next` and bounded sequential apply revalidate the signed candidate and
durable ordered prefix after every source. Crash-window coordinator refresh is
reconciled without duplicate import, while automatic consume, discovery,
background work, network and runtime/desktop authority remain absent.

[`RFC-0257`](docs/RFC-0257-m1233-dormant-cross-process-recipient-import-execution-contract.md)
defines a dormant descriptor-bound cross-process vocabulary for read-only
planning/status, explicit confirmation and bounded apply. Only ordered
authenticated membership references cross the boundary and every later stage
repeats their exact digest; a future adapter must reload the caller-authorized
live context. No active runtime command, adapter, CLI/desktop control, implicit
intent execution or automatic consume is introduced.

[`RFC-0258`](docs/RFC-0258-m1234-dormant-recipient-import-read-adapter.md)
adds a dormant transport-independent adapter for only `Plan` and `Status`.
Planning reloads every exact caller-owned membership reference and invokes the
existing bounded planner; exact known-plan status reloads and replans before it
reports. Confirmation and apply commands are rejected, plans remain ephemeral,
and no active runtime registration, persistence, import or consume is added.
The dependency bridge is isolated in
`kilogram-peer-history-recovery-runtime`; the offline execution library has no
production dependency on runtime IPC.

[`RFC-0259`](docs/RFC-0259-m1235-durable-recipient-import-confirmation-ledger.md)
adds a dormant Device-signed ledger for explicit confirmation of one exact
ephemeral recipient import plan. Planning creates no state; atomic commit
binds the plan, membership-set digest, nonce and short expiry into a bounded
monotonic chain. Exact replay is idempotent, while nonce substitution, stale
concurrent plans and internal corruption fail closed. Confirmation alone does
not import history, consume the intent or activate runtime/desktop control.

[`RFC-0260`](docs/RFC-0260-m1236-explicit-bounded-recipient-import-mutation-adapter.md)
adds the dormant foreground mutation adapter for only `ApplyNext` and
`ApplyBounded`. It requires the exact durable confirmation, reloads live
memberships, revalidates the active intent and coordinator, and persists a
Device-signed nonce-bound receipt before returning success. A prepared retry
reconciles the import-before-coordinator-refresh crash window without duplicate
events; the intent is still never consumed automatically and no active
runtime, CLI, desktop, background or network authority is introduced.

[`RFC-0261`](docs/RFC-0261-m1237-explicit-recipient-import-consumption-ceremony-contract.md)
defines a separate dormant `Plan`/`Commit` ceremony for consuming only a fully
imported intent. The content-addressed plan binds the completed mutation record
and receipt digest, the exact ordered membership-set digest, final coordinator,
fresh nonce and a lifetime of at most five minutes. Both stages carry only
opaque membership references for a future caller-owned live reload; commit
requires an exact `CONSUME` phrase and explicit approval. Responses are
current-Device signed, but no adapter, durable plan store or active
runtime/CLI/desktop authority is added yet.

[`RFC-0262`](docs/RFC-0262-m1238-recipient-import-consumption-read-adapter.md)
adds the dormant read-only side of that ceremony. It reloads the exact completed
mutation record without creating missing state, reconstructs its signed
evidence, reopens the active unconsumed intent, reloads caller-owned live
memberships and requires exact complete progress before issuing an ephemeral
plan. `Commit` is rejected before state access; no plan is persisted and no
intent is consumed, so active runtime/CLI/desktop/network authority is still
unchanged.

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md) before proposing changes. Suspected
vulnerabilities belong in the private process described by
[`SECURITY.md`](SECURITY.md), not in a public issue or pull request.

## Development checks

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

On Windows, use the stable-path test runner instead of launching hash-named
Cargo test executables directly:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass `
  -File .\scripts\run-cargo-tests-stable.ps1 `
  -Profile test `
  -CargoJobs 2 `
  -IsolatedTestsFile .\scripts\windows-ci-isolated-tests.json `
  -IsolatedTestOrder BeforeAggregate `
  -Run `
  -NoFailFast
```

This bounded runner keeps stable executable paths for Windows Firewall and
limits Cargo parallelism. On another host, `cargo test --workspace
--all-targets` remains useful for compatible tests, but it does not replace the
current Windows acceptance evidence.
