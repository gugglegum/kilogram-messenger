# Controlled relay through the public peer frontend

Source candidate on `f54bc290733cc4db2492bcd9ab67cf533c3c7e4c`, 2026-12-01. Implements [the assigned outcome](usable-peer-chat-relayed-public-outcome.md). This is a controlled relay exercise on **one physical PC**, not physical LAN, NAT traversal or different-network evidence. The released PC/laptop kits and their waiting handoff remain unchanged.

## Product boundary

The explicit child-process diagnostic `KILOGRAM_TEST_PEER_ROUTE=relay-only` requires `--jsonl`. An absent variable retains ordinary Auto; other values fail. The diagnostic is for disposable profiles, persists its exact selection in the protected network state and connection progress, and refuses a saved mode mismatch before changing the account. Old ordinary records omit the new false field and deserialize unchanged. No new invitation syntax, routine user route setting, IP address or service file is introduced.

Both setup/control and runtime2 use the existing transport builders and strict RelayOnly policy. Control endpoints disable IP transports, await bounded relay readiness, assert zero advertised IPs and check the actual selected route before sending or accepting public setup payloads. Runtime profiles use `relay-only` with no direct bind, retaining the existing runtime connection/admission route gates. No direct fallback is added. HTTPS/certificate checks, capability/fingerprint checks, profile ownership, identity/device/context/authority/consent/exporter bindings and message E2EE remain authoritative.

Runtime status now also reports its actual selected path for strict RelayOnly under the existing live-lease/active/phase3 gates. Previously that report was conditional on `FreshRoute2::is_internet()`, which specifically denotes Auto and excluded strict RelayOnly. The fix does not infer a path from policy, change that helper's broader meaning or weaken admission; a real selected connection path is still required.

The diagnostic uses the existing public Iroh EU HTTPS relay. It neither hosts account/history data on a new server nor creates new infrastructure. Ordinary `select_internet`, explicit LAN and local behavior retain their previous route settings.

## Reproduction

Build with `scripts/build-peer-chat.ps1` under its existing Idle/jobs1 guard, then verify its source inventory, clean build receipt and three image hashes. With no owned test image in use, stage those images at the **existing** `.tmp/usable-peer-chat/bin` paths, preserving the old files separately. Do not refresh `.tmp/usable-peer-chat/manual-kit-pc/app` or the prepared laptop kit.

Run in an ordinary NativeToken context:

```powershell
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts/test-usable-peer-relayed.ps1 `
  -Exe E:/AI-Projects/kilogram-p2p-messenger/.tmp/usable-peer-chat/bin/kilogram-peer.exe `
  -Evidence E:/AI-Projects/kilogram-p2p-messenger/.tmp/usable-peer-chat/relay-public-reproduction-01 `
  -Samples 20
```

Use a fresh evidence path. The native Job bounds are 900/930 seconds; the reused public driver has an 840-second scenario bound and ordinary owned cleanup. This process-scoped diagnostic does not alter Windows execution policy, firewall, VPN, tasks, services or startup configuration.

The fixture reuses the ordinary one-invitation product driver: both explicit consent actions, bidirectional messages, idle/resume, recipient offline, two saved sends, ordinary same-profile sender restart before recipient return, automatic delivery, online return, equal exact histories and notification reconciliation. The relay checker requires setup/control relay observations and both data-context routes in all four frontend generations. It independently checks the original pending IDs in both final histories and refuses silent reopening under Auto without changing the saved profile.

Timings use one driver's monotonic clock from input to receiver stdout; cold pairing is separate. There is no new relay latency gate, no subtraction of host wall clocks and no RTT/2 inference.

## Verification status

Seven affected frontend checks passed with clean owned cleanup (`relay-frontend-current-02`), including selection/backward compatibility, invitation bounds, DPAPI and cancellation. Connection selection, HTTPS refusal without mutation, strict profile/no bind, ordinary Auto and local route restoration passed with clean owned cleanup (`relay-core-check-03`). Initial incomplete fixture failure and compiler VCTIP cleanup failures remain preserved separately; successful test output inside a forced-cleanup invocation is not an overall PASS.

`relay-public-01` remains **FAILED**: the ordinary functional driver passed with exact equal 46-row histories, 46 notifications, sender restart/automatic queued delivery and nonforced empty cleanup, but the relay checker rejected missing actual data-route observations. Setup/control was observed through relay; data-route selection was not publicly observable because of the status condition described above. Cold pairing 16.710s, ordinary 40-sample p95 1410.929ms and maximum including resume 1450.458ms remain uncensored observations, not LAN performance evidence. Its source/image/receipts are preserved. The next candidate differs in exactly one build-inventory entry, `runtime2/runtime.rs`; the relay checker bytes remain identical.

`relay-public-02`: **PASS_CONTROLLED_PUBLIC_RELAY_ONLY**. All four frontend generations independently report zero control-endpoint IPs, actual client/server setup/control through relay, and both active data contexts selected through relay. Runtime profiles have strict `relay-only`, no direct bind and the pinned EU HTTPS relay. The same checker that refused01 passes02; no route predicate was relaxed.

Both final histories are exactly equal with 46 unique IDs: 40 ordinary bidirectional messages, two idle/resume messages, two originally queued messages and two online-return messages. The two original queued IDs are observed in A's history before its ordinary stop, recovered from the same A profile before B returns, then preserved in both final histories after automatic delivery. There are exactly 46 incoming notifications across the four generations. Reopening the diagnostic profile under ordinary Auto refuses before network/account mutation, with all profile file hashes unchanged. The frontend and native Job close ordinarily: exit0, no forced cleanup and empty owned Job.

Actual causal timings for02: cold pairing 15.411s; 40 ordinary samples p50 891.227ms, p95 1369.088ms, maximum 1508.925ms. Maximum including idle/recovery return is also 1508.925ms. These are one-driver input-to-receiver-stdout observations through the selected public relay, not RTT/2, synchronized-host estimates or the home-LAN target. No latency improvement is attributed to the status correction and no sample was dropped.

`relay-auto-01`: **PASS** on the same final images with the diagnostic variable absent. The ordinary public path creates Auto profiles bound to `0.0.0.0:0`, emits no diagnostic route events, exchanges both ways, recovers its two original pending IDs across sender restart, automatically delivers on recipient return and reconciles exact equal 8-row histories/8 notifications. Native cleanup is nonforced and empty. This is a short behavior regression, not a new performance benchmark.

Final source-bound build is `relay-build-04` (Idle/jobs1, clean 3300/3360 guard). Images at the separate existing test paths:

| Image | SHA256 |
| --- | --- |
| kilogram-peer.exe | `3b38e49595f8d7132b1486da40b0a8691f7dfc452ea2851d62afec7e5462a6b6` |
| kilogram-cli.exe | `beea3e3973c502bbe4d07002d936015231cc1b5de26edd6ef3eb75fe905639cb` |
| kilogram-bootstrap.exe | `b741010fb03b1445cac06b2254607579201deffe0486cdd03a47e4b699643bd0` |

Fresh optimized links `relay-build-01/03` have compiler exit0 but **failed overall** because their own VCTIP remained; the unchanged cached02/04 builds have clean receipts. The failed compile/test/field-stage artifacts remain separate. The later runtime-status correction is covered by the fresh actual public02 and Auto runs; the focused frontend/core checks cover unchanged selection, protected-state, UI/cancellation and profile-generation code. Unchanged consent/CAS/cryptographic implementation retains the prior accepted everyday evidence; no new broad Rust or Clippy campaign is claimed.

Current review package: `.tmp/usable-peer-chat/relay-review-01` (exact8 source/result files, raw/Git-blob/frozen pins, source/image linkage, independent raw history/notification/pending checks and full evidence inventory). This candidate awaits root acceptance before commit/push. The already accepted prior preparation was published separately as `f54bc290733cc4db2492bcd9ab67cf533c3c7e4c`.

The prepared PC field images and prior 161 local handoff evidence files remain unchanged; B is untouched by this task, with no new claim of ordinary readiness. Both-current physical LAN and an actual different-network/hotspot run remain pending their prepared human handoff. This relay result does not establish NAT traversal, two physical networks, censorship resistance or a serverless reachability guarantee.
