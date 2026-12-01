# Physical peer-chat continuation — 2026-12-01

Baseline `2f1d3d7ea838b65386c6fecd001235a27bf564b5`. Same major [outcome](usable-peer-chat-outcome.md); no micro-review gates. **Physical LAN functional PASS** in `physical-lan-02`, including ordinary offline/sender restart/automatic delivery and exact histories. One-way LAN latency target remains unproven; physical different-network/NAT remains NOT EXERCISED. No commit/push until root acceptance of this scoped diff. Earlier handoff/preparation below remains historical evidence.

## Actual LAN result and remaining performance boundary

After the user's final ordinary-desktop restart/readiness, the new pinned case `night-20261201-fixed/lan-20261201-02` ran through the real public frontend on PC and laptop. No manual IP/artifact/preview IDs were required from the user; SSH supplied the single public invitation and test control only. Pairing, explicit disposable-account consent, actual runtime authentication/E2EE, message delivery and history used the product. Product images are unchanged. Actual ready process was laptop PID20924/start134405694322482779, SID ending1006, non-admin Windows session1/LSA logon2, loaded own hive and real current-user DPAPI roundtrip. Its plan/source pins and current image hashes were verified before activation. Old01 had closed, and no competing PC controller existed.

- Functional PASS:20 causal echo exchanges,2 separately originated laptop messages; laptop ordinary offline/empty Job; PC durable pending2; ordinary same-profile PC restart and two A-local history observations preserving both original pending IDs BEFORE B return; automatic queued2 plus2 online echo pairs; exactly equal final histories of50 distinct event IDs/text/roles. Ordinary notifications are unique:26 incoming on A and24 on B.
- Both B generations stopped with exit0, stdout/stderr EOF and empty/nonforced Jobs (PIDs20124 and22188). Final B result passed; PC outer exit0/empty/nonforced; `cleanup.json` has no primary/cleanup errors. No runtime crash was injected. Personal profiles were not used.
- Actual runtime status reports direct/direct live routes on both hosts. Both physical Wi-Fi addresses remain192.168.0.140/24 and192.168.0.152/24. This proves same-LAN physical communication; it does not identify every packet's selected interface or demonstrate cellular/NAT/different-network operation. PC VPN was unchanged.
- Cold two-account creation/pairing/first live admission:17.871s from active driver start, including product setup and test transport, excluding the human readiness wait. It is not a pure network dial measurement.
-20 PC-monotonic echo RTT samples: p50 **645.899ms**, p95 **1512.335ms**, maximum **1992.789ms**. RTT includes both directions, actual receiving/display, echo processing and adapter observation. It is not divided by two and is not one-way latency. The sufficient RTT-below500ms criterion is not met; the requested physical one-way p95 target remains unproven.
- Early raw A status loses live admission twice, and B also reports a live-to-offline transition during the sample phase. The long samples are retained. The16.038s disconnect/reconnect outlier from local fixture02 also remains unresolved; its cause is not established by this successful field run. No claim that crypto causes these delays is made. Local numerical counters separately expose owner/queue/round costs, but aggregate counters are not a per-message causal diagnosis.

Evidence: `.tmp/usable-peer-chat/physical-lan-02/{outer.json,case/result.json,case/connection.json,case/A-local-recovery-before-Breturn.json,case/exact-history.json,case/notifications.json,case/A-routes.json,case/B-result.json,case/cleanup.json}`. Full B public JSONL/stderr/numerical timings/ready/result are independently downloaded in `B-evidence.zip`, SHA256 `4c199bce4441bdd01db817beb1e8583b94a4ff256e8526014945954e93289280`,9 files,10408bytes; profiles/keys were not copied. Both sides' raw public streams and native timing counters remain available.

The on-demand ordinary parent advanced only after conclusive closure to fresh unactivated case03. Its real ready context is PID19876/start134405695988345346, same expected ordinary user/session/DPAPI gates; no active folder or activation exists. This is a readiness waiter, not a second messenger run. The parent has a hard end at17:10 Asia/Yekaterinburg Dec1, refuses a new case within960s of that end, and requests ordinary cleanup90s before the end. No startup task/service was created. Root selects substantive continuation after reviewing the actual result; no SSH polling is needed meanwhile.

## Preserved failed01 and fixed PS5 input

`physical-lan-01` remains FAILED, not a product durability failure or a cancellation PASS. The initial command was interrupted by chat steering, but the processes continued and ultimately timed out while B awaited readiness. Actual B public records show the first `/accept` confirmation followed immediately by rejection and then no account readiness. B nevertheless closed its own product generation normally (exit0/EOFs/empty/nonforced); PC outer exit1/empty/nonforced. The timeout must not be attributed solely to the mistaken STOP.

The original receiver inherited PS5/.NET Framework redirected-stdin encoding after `CMD chcp65001`. A real CMD/PS5 byte regression reproduces `EF BB BF 2F 61 63 63 65 70 74 0D 0A` for the first `/accept`, while the product correctly requires exact `/accept`. Raw stdin bytes of failed01 itself were not captured; the matching production construction path and rejection are reproduced, not silently relabelled as a product network failure.

The minimal correction scopes `Console.InputEncoding=UTF8(noBOM)` only around actual `Process.Start`, restores the caller's original encoding/code page, sends explicit UTF8 bytes, and selects UTF8 stdout/stderr decoding. PS5 has no `ProcessStartInfo.StandardInputEncoding`; writing BaseStream alone was also insufficient because .NET Framework creates and auto-flushes the StreamWriter in `Process.Start`, sending its BOM before the first caller write. Those failed experiments remain preserved. No machine/user execution policy, registry, firewall or system setting was changed by the agent.

`scripts/test-usable-peer-physical-input.ps1` exercises the actual production constructor/writer extracted from receiver AST under PS5/CMD65001: original BOM reproduced, corrected first byte2F/no BOM, Cyrillic stdout+stderr decoded exactly, caller restored, children exit0. `physical-input-native-02` passes with empty/nonforced Job. Native01 retains a strict forced receipt; the final focused check permits only bounded passive2s Job drain before its unchanged strict gate. This is not a waiver for the failed receipt.

`physical-localfixture-04`/`physical-local-04` exercises the entire corrected public-product receiver under actual CMD65001/PS5: pairing/consent,2 echo samples, offline/restart,14 exact history rows/notifications, both B ordinary stops and PC outer exit0/empty/nonforced. It remains a local fixture, not physical proof. Fixture03 failed only helper-source preparation before runtime and is preserved.

The initial night waiter02 had already loaded the old receiver. It was never activated or silently patched; the user pressed Q, its result reports `Cancelled by user`, empty/nonforced, and its parent stopped. The fresh fixed manifest/plans/tokens were delivered separately; original loaded receiver/CMD and all old evidence remain in the previous mailbox. New receiver SHA256 `591cab579d483ec5379459fe4f3dfaa13ed37572a2b6f59f439caf4117cb1537`; fixed manifest SHA256 `57c92803c4702614eb4f4b8b01c88b9675f9c10a8535a71768b8c92dad0cd44a`. Remote standby and receiver ValidateOnly both pass. The user explicitly accepted the firewall prompt and requested the same executable names/paths thereafter; these are preserved on both hosts. No Rust rebuild or new executable path was needed for this correction.

## Preserved boundaries

No PC autostart, scheduled task, service or installed agent was created/started. The removed `Kilogram-Lab-t13e-lab-A` remains unused. No old Apply/Restore lab mechanism is invoked. Personal manual-pilot accounts/windows/keys were not opened, stopped, cloned or used. Tests use separate disposable profiles. VPN, firewall, ACL and global execution-policy settings were not changed.

The accepted kit05 EXEs are reused without Rust rebuild: peer `e6e27dd3b0057dbd6fbd2a1c57507418fbe5efdefd826b4baf60f2092e5fd6d6`, CLI `065d45e6affae60a58ab2ca6a1116c152b81e868d807aa0075dc463f90ac6a29`, bootstrap `9838a5b97e6550d852b306b6b892d88df94551e295bffa5add61db100f0c44a9`. Existing foreign8 remain excluded.

## Actual delivery / environment

Pinned-host-key SSH/SFTP uses `test@192.168.0.152`, explicitly bound to PC `192.168.0.140`. Actual remote host/user are `PAUL_HP_OMEN` / `paul_hp_omen\test`; expected SID `S-1-5-21-2671144489-3236106012-1032288181-1006`. The observed laptop Wi-Fi is Up at `192.168.0.152/24` (Realtek RTL8852AE); PC physical Wi-Fi is Up at `192.168.0.140/24`. PC `xray_tun` also exists and was left unchanged. These observations are topology evidence, not proof of product traffic or NAT traversal.

The previously absent directory `C:\Users\test\KilogramLab\usable-peer-chat` was created as a separate test kit. Original Laptop ZIP SHA256 `fb6d0a9aa6b0282e1f5d77b7f796c6cf3d364d85715b727ba0c0703015e23ad0` was transferred, rehashed remotely, extracted into `kit`, and all11 manifest members verified. No personal data were transferred. Two narrowly scoped test helpers were added as a pinned overlay; base kit files were preserved. Native `kilogram-peer.exe --help` exits0 under SSH, establishing loader startup only, not DPAPI/account readiness.

Remote WMI process-owner inspection returned AccessDenied; that read-only failure is preserved in `physical-prep-20261201-01`. No permissions were broadened. Explorer PIDs/sessions are not treated as proof of the required interactive identity.

## One required human step

On the laptop, in the **ordinary desktop of user test**, not Run as administrator, open:

```text
C:\Users\test\KilogramLab\usable-peer-chat\LAN-test.cmd
```

Leave the window open when it says **«Готов к тесту»**, and tell root that it is ready. No invitation, IP, file selection, recovery words or preview ID needs to be copied by the user. Q cancels the waiter. The ready window lasts up to12 hours starting at this click; it is not an already ticking15-minute product test. Nothing runs at Windows startup.

The launcher verifies its plan/source hashes, actual own SID, non-elevation, LSA logon type2/nonzero Windows session, loaded own profile hive and real current-user DPAPI protect/unprotect. It then writes `ready.json` and waits. It creates no product account before activation. Thus the remaining human requirement cannot be replaced by an SSH network-logon process or assumed from Explorer presence.

Plan SHA256 `3db9e512bc9bd9746bfb1c40990e5c503ef10584c91b13ad3edafbf1745a096d`; launcher SHA256 `72af64f42a45eebda67f7a6c1d2cfd56cbfca334c05105e86dc878fb0c865a1b`. Actual delivered source/helper pins and remote validation are in `.tmp/usable-peer-chat/physical-handoff-20261201-01/handoff.json`. The plan is one-use and the waiter has an exclusive claim; a second invocation cannot overwrite a live case's result.

Remote default Restricted execution policy rejected the initial script-file validation before any readiness/account/runtime. Revalidation used the exact process-only `-ExecutionPolicy Bypass` already present in the test CMD. Machine/user policy lists before/after are identical; no Set-ExecutionPolicy, UAC, task or service operation. `-ValidateOnly` passes and does not run the context probe or active scenario. This failure/repair is preserved, not hidden.

## Ready-to-run PC scenario after human readiness

```powershell
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File scripts/test-usable-peer-physical.ps1 -Exe .tmp/usable-peer-chat/manual-kit-pc/app/kilogram-peer.exe -Evidence .tmp/usable-peer-chat/physical-lan-01 -Mailbox C:/Users/test/KilogramLab/usable-peer-chat/kit/handoff/lan-20261201-01 -Connection .tmp/usable-peer-chat/physical-handoff-20261201-01/connection.json -Network LAN -Samples 20
```

Do not run before root/user readiness. The driver validates the ready incarnation/plan and rejects an already activated case. An immutable activation starts the laptop's fresh900/930-second active guard; the PC has its own900/930-second guard and BelowNormal process priority. Readiness time is excluded. SSH moves only test control/evidence; all account pairing, signed consent/locators and messages use the ordinary public frontend. One product invitation is delivered automatically. Same immutable test-signal replay is idempotent on a lost SSH reply; changed signal bytes are refused.

The narrow laptop adapter has only start/stop/send/history/snapshot/finish operations, at most96 bounded request frames, at most2 own product starts, one fixed disposable profile and one retained child handle. It is not a service, task, updater or general lab agent. Ordinary stop requires exit0/stdout+stderr EOF/empty Job; timeout/force never becomes PASS. Q/controller cancellation remains scoped to this case.

Active checks:20 PC→laptop→PC causal echo RTT samples;2 separately originated laptop messages; real laptop ordinary offline/empty Job; PC durable pending2; PC same-profile restart and two A-local history proofs with original event IDs **before** laptop return; automatic queued delivery plus2 new online echo pairs; exact50-row histories/roles/text/IDs and ordinary notification uniqueness; both ordinary laptop stops and PC stops; actual live direct/relay observations on both sides, with network snapshots at readiness/activation/end. Numerical runtime/control diagnostics are enabled only in these test processes. No runtime fault injection or user-profile migration.

RTT uses one PC `perf_counter` from input flush to authenticated echo display, includes both directions/receiver processing and is never halved. A RTT bound can constrain either leg, but a larger RTT does not determine one-way latency. Stdout, not compositor, is observed. No local fixture or relay-only observation is physical different-network proof.

## Relevant independent checks

`physical-local-01` and `physical-local-02` exercise the real new PowerShell receiver/private-pipe product and the complete two-start/offline/restart/history path with2 samples and14 exact rows. Both actual outer and receiver results pass with empty/nonforced Jobs and ordinary exit/EOF. Ordinary SID/logon2/DPAPI gates were exercised locally. These are **local fixtures**, not physical LAN.

Fixture02 includes one16.038-second RTT outlier: B received the message promptly, both connection streams changed live→offline, and A later returned to direct admission before seeing the echo. This is observed disconnect/reconnect, not established crypto/UI cost or a demonstrated root cause. The sample and raw records are preserved; no performance PASS is claimed from this small fixture. Diagnostic capture is prepared for the real LAN attempt. Fixture01's two RTTs were below294ms but are likewise not LAN performance acceptance.

PS5 parser and Python AST checks pass. No broad Rust suite or compilation was launched. The only delivered test-source overlay files are `test-usable-peer-context.ps1` (existing read-only C# token/DPAPI implementation reused) and `test-usable-peer-physical-receiver.ps1`. PC wrapper/driver and this note are the proposed source changes; publication awaits root review.

Evidence: `.tmp/usable-peer-chat/physical-prep-20261201-02` (topology/base delivery), `physical-handoff-20261201-01` (source pins/plan/launcher/validation/policy/loader), local fixture/controller01+02, and the final handoff inventory. Ready/active files on the laptop were still absent at preparation completion. Next callback is actual LAN verdict after the required user step, unless a concrete external blocker occurs.

## Different-network continuation

After LAN results, prepare the hotspot case before asking the user to switch. The current LAN SSH mailbox cannot be assumed reachable after leaving the LAN. The hotspot continuation needs pre-delivered configuration and on-demand standby/automatic E2EE activation, or another explicitly available control path; it must not rely on the old private SSH address surviving the switch. Coordinate one physical step with the user, confirm genuinely separate/cellular uplink and factual network/path observations, preserve PC Internet/VPN, and retain the same honest latency/cleanup gates. Different-network/NAT verdict remains open.
