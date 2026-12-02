# Native Windows desktop interaction — whole result

2026-12-03. Candidate on published baseline `168b3cf2f55c98ebb4ddc9d02e0834c6b2e6304f`; not yet published. Proposed verdict: **LOCAL_NATIVE_INTERACTION_PASS_WITH_STATED_LIMITS**. Whole-result review is required before commit/push. Historical Escape/interrupted attempts remain unchanged; the later explicit user resume authorized this work.

The graphical client now gives the composer focus after selecting a displayed chat or completing its exact decision, renders long history bubbles inside the chat width, waits for a new conversation's real history index and preserves the visible target when a read-only observation is temporarily busy. There is still one account/DB/runtime owner; permission, identity, request, cursor and shutdown gates were retained.

## Changes and their evidence

| Change | Production boundary | Meaningful check |
| --- | --- | --- |
| One-shot composer focus; shared Send/Enter eligibility; empty/unresolved drafts offer no new send | GUI `focus_composer` / `composer_can_send` | Exact target/navigation generation, mouse-release timing, Tab and ABA tests; actual native selection, approval, Enter, Shift+Enter, repeated Enter and return-from-close |
| Newly installed conversation waits for a real history index | Account `commands.rs::history_readiness`; desktop catalogue and `ConversationView.history_ready` | Only typed HistoryUnavailable with zero sources is waiting; existing-source missing index, integrity and invalid cursor remain failures. Native accepted C has usable history/composer |
| Incoming/outgoing history bubbles wrap at available width | GUI `history_message` | Native01 exposed clipping; native02 shows corrected outgoing A and incoming B. Actual egui old/new layout at 360/900 widths, both directions. Current ordinary manual window also shows wrapping and wheel scrolling |
| Inconclusive selection/prompt/catalogue observation does not publish absence | `selection.rs::try_offered/try_listed`, `decision.rs::try_offer`, facade view and catalogue | Actual mutex held in production facade/ingress: no new snapshot or action during contention; same target/ticket returns after unlock. Genuine revocation/ABA still clear/refuse stale authority. No blocking UI lock |
| Disposable private invitation observation avoids the user's clipboard | GUI `invitation_clipboard` | Actual egui platform-output test: ordinary CopyText remains; opted-in private fixture emits no OS clipboard command. No clipboard access in native checks |
| Two explicitly modeled pointer frames ignore unrelated motion | Existing debug qualification adapter only | Replay of public07 event ordering through actual Qualification::begin and a real button: old did not click, corrected clicks. Inspect/native frames, Escape, Close and physical pointer buttons survive; wrong scope/widget still refuse |

The busy-snapshot defect is independently reproduced source behavior. It is **not** established as the cause of historical public08 widget replacement. The source of public07's additional pointer motion is also unknown.

Current request/action/projection handling from desktop revision02 remains intact. Current tests execute production ingress/GUI reduction for stale predecessor receipts and refused inquiries; no new request is admitted while the original is unresolved. The current public run additionally witnesses 64 old-projection/current-request coexistences without changing the current request ID. Exact lost-reply/late-ACK timing remains explicitly modeled, not an OS-input timing claim.

## Actual native A–B–C

Disposable accounts were prepared once in `.tmp/usable-peer-chat/gui-public-native-interaction-03`; no keys were cloned and the same profiles were reopened. Native input used the supported Windows computer-use API after exact process/path/start/HWND binding. Private Inspect only observed the running GUI; it did not supply the tested keystrokes or clicks. Recovery words and invitation capabilities were excluded from screenshots/general native logs.

`native-01`, clean build34, is **PARTIAL_NATIVE_PASS_LAYOUT_DEFECT**. It supplied these actual OS interactions:

- Confirmed the displayed C account; native C approval completed and focused the composer.
- A→C `Привет C — native Unicode 🙂 /accept`; A→B literal `/accept native literal Б`; native Shift+Enter body `Строка 1\n第二行 🙂` (the stored body contains an actual newline).
- Tab/Shift+Tab, repeated empty Enter, B/C draft retention, focus away/back, B→A background reception while C stayed selected.
- A 2615-byte long message, maximize/restore, history controls, close/return preserving the draft and final normal close.

It found long history text clipped horizontally. An invalid resize point was refused; a valid corner drag did not resize. Maximize and restore were observed; **window shrinking is not claimed**. Initial unexpected `jp`/`j` draft observations were not sent and were removed only from this own draft after refreshed focus; raw logs retain them without an invented cause. No new tool stop occurred after the final resume.

`native-02`, clean build36, verdict **PASS_NATIVE_GUI36_WRAP_AND_INPUT**:

- Actual incoming B and outgoing A long bubbles wrap; composer, Send and history controls remain reachable.
- Native A→B `После исправления: native Enter` and C→A `Ответ C — текущее окно`; empty repeated Enter adds no message.
- While A remains on B, C has one unread incoming message and B's draft remains unchanged. B→C→B restores the B draft; empty C Enter never sends that draft to C.
- Actual return-from-close preserves the draft/focus; final native close of A/B/C completes normally.

Raw semantic reconstruction gives equal **AB5 / AC2** histories, distinct request/event IDs and unchanged original five bodies across reopening. A's public identity/key hashes equal preparation. Both native scopes closed all three owners normally: exit0, EOF, clean/graceful/reaped, empty nonforced Jobs, worker joined and lease released. Evidence: native JSONL/window bindings/actions, semantic-verification.json, active03/04 outer receipts and PNGs `A-B-wrapped-history.png` / `B-incoming-wrapped-history.png`.

These are build34/build36 observations. The final image adds the separately tested busy-observation and private/modelled-adapter changes. `.tmp/usable-peer-chat/gui-native-source-verification-04/result.json` proves GUI receive/send/chat/history/focus/raw-input spans and facade send/decide/present authority spans unchanged from native GUI36; it does not pretend the old binary was the final binary.

## Final source, public run and ordinary launch

Final snapshot `.tmp/usable-peer-chat/gui-prototype-source-21` contains all **641** build inputs. Current files, frozen bodies, build42 and focused native65/67 inventories match. Build42 is clean, source unchanged, Idle/jobs1, empty nonforced owned Job. Final images:

| Stable filename | SHA256 |
| --- | --- |
| kilogram-windows.exe | `7c9d1edee407437fdbd3efcba184d37af77b40fc4109f923658dd096f57fab2b` |
| kilogram-cli.exe | `a0500fede75f1c0f86e718c0a39a54e6b91e34446a2ce66739116852fbefffa8` |
| kilogram-peer.exe | `764c60b5d26729d568e87922aaac8e6bda3430bba66a5339904d09d8482d0474` |
| kilogram-bootstrap.exe | `5c307741f1fd8f87c70069628acd1a1e67222b381396d23439579169ffaa1b53` |

Focused current-source results: **core native65: 21 passed**, **Windows native67: 24 passed**, normal owned closure. Optional actual fixture entries explicitly say NOT_EXERCISED in those aggregates. Previously accepted actual owner/IPC lost-reply and worker fixtures remain prior-image evidence with unchanged relevant source spans; they are not relabeled as rerun by these aggregates. No broad crypto/storage/Clippy campaign was added.

Final `.tmp/usable-peer-chat/gui-public-62-10` is **PASS** on these exact stable images and unchanged accepted public driver. Actual eframe/GPU history readback and causal monotonic timing, 62 steady samples: **p95 402.3522 ms; maximum 562.0630 ms**, within existing 500/2000 limits. This is local controller ingress→receiver GPU-widget readback, not native keyboard/DWM/physical-LAN latency.

Independent raw verification: `.tmp/usable-peer-chat/gui-native-final-public-verification-01/independent-verification.json`.

- Equal exact AB68/AC3 histories; 71 unique role-correct incoming notifications (34+34+1+2).
- Both original queued request/event IDs match before and after sender reopen while both peers are still closed; then automatic delivery and exact final histories.
- Same account/device across generations; invitation cancellation and same-owner control bind-outage recovery pass.
- Seven ordinary owner closures, one expected duplicate-owner refusal; all scopes empty/nonforced with EOF. Expected refusal remains a refusal.
- Actual pointer/render journals reconstruct every latency; 64 current-request/predecessor coexistences preserve current IDs. Private invitation records are redacted.

Final ordinary launch `.tmp/usable-peer-chat/gui-native-interaction-manual-01` used **the final image**, no qualification flag/environment/RawInput adapter, same existing A profile. PID53120/start134407204357405300/HWND11671436 were verified before input. Actual native typing, expired-permission Enter retaining the unsent draft, contact change/return, wheel scrolling, wrapped history, close/return and final close were exercised. AB5/AC2 prior bodies were visible and A identity/key hashes remained unchanged. No renewal or delivery under expired permission is claimed. Final exit0, stdout/stderr EOF, empty nonforced owned Job; joined-close window inventory empty. Fine-grained owner flags come from public/native A–B–C reports; the manual wrapper does not invent an additional such report.

## Preserved failures and coverage boundaries

| Receipt | Actual classification |
| --- | --- |
| Earlier probe01 | Completed ordinary welcome/help/close proof; not repeated merely because of resume |
| `gui-public-native-interaction-01/native-01` | FAILED observer latest-file sharing error; delivered bodies retained; normal modeled cleanup. Telemetry sharing regression/fix separately retained |
| `gui-public-native-interaction-02/native-01` | INTERRUPTED_NOT_EXERCISED after tool Escape; normal own cleanup, no native input pass |
| Case03 native-01 | Partial native pass with actual long-history layout defect; fixed and rerun in native-02 |
| public07 | FAILED synthetic C click; extra motion turned click into drag; normal cleanup |
| public08 | FAILED strict held-widget replacement; A required owned-Job cleanup and is **forced/failed**, B/C ordinary. No historical cause asserted |
| public09 | FAILED experimental modeled Enter without native foreground focus; no send admission, normal cleanup. Experiment reverted; driver again exactly equals HEAD |
| Earlier native/build iterations | Compile/test/10013/owned VCTIP failures retained as failures, including failed source snapshots. Compiler0 with surviving owned VCTIP is not a clean build. Final native65/67/build42 are distinct normal runs |

Native Shift+Enter and repeated individual Enter are proven. The API has no physical key-hold duration and no supported available IME was exercised; physical OS auto-repeat and native IME are **not claimed**. Production egui preedit/commit/held/ABA checks remain modeled. Native new edits after Enter were observed after durable clearing; exact late ACK timing remains modeled. No user clipboard operation was made; private fixture clipboard suppression and ordinary CopyText are platform-output tests. Cyrillic renders; some Chinese/emoji glyphs are missing despite exact Unicode body preservation. No DWM timing assertion, physical LAN/NAT result or full strict-Clippy pass is inferred.

## Portable handoff and completion

`.tmp/usable-peer-chat/gui-kit-final-06/Kilogram-Desktop.zip` SHA256 **`07380e3a12511412a28bd863db887b189e93d9ba80f629ce0a31f08d7bf20d1f`**. Manifest SHA256 `66ffe342c448f3554db5f43b82404c45ece3dd947c4cd5d931c15ce94b3d8bd2`. Exactly four source-bound EXEs, Start-Kilogram.cmd, Russian README and SHA256.json; no accounts, keys or history. Verification: `.tmp/usable-peer-chat/gui-kit-verification-06/receipt.json`. Archive/content/resolver evidence is distinguished from execution: actual launches retained `.tmp/usable-peer-chat/gui-bin`; the extracted new EXE path was not run and created no new firewall prompt.

Manual entry: extract the complete kit to a permanent directory, then open Start-Kilogram.cmd. The executable-relative profile and explicit ToolPaths remain authoritative; reopening uses that same directory. The old released physical-test PC/B kits and prepared field handoff were not refreshed or activated.

All own GUI scopes are closed. No B/SSH/Windows/firewall/VPN/policy/ACL/Task/service/autostart/personal-profile operation was performed. Foreign/root notes and frozen handoff are verified separately. Proposed publication contains only owned implementation/tests, guide and this note; root task/reviews/coordination remain excluded. Next action is whole-result review, not another physical attempt or adjacent outcome.
