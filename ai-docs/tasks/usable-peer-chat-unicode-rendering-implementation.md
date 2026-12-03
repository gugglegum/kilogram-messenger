# Portable readable Unicode — local GUI result

2026-12-03. Whole implementation candidate on `2333a5637a03d1e59af6574c17ae5fe3e9c82cdc`. Ready for root review; this implementation is not committed or released. Contact-flow publication `2333a563` is complete and separate.

## Result and real baseline

The current portable GUI renders the concrete `第二行 🙂` gap, mixed Cyrillic/Latin/CJK/basic monochrome emoji, reopened protected drafts and both history directions without changing the original strings. The actual old GUI `f7e0ec28…` reproduced missing Chinese/modern emoji in `.tmp/usable-peer-chat/gui-public-unicode-baseline-01`: one disposable account, saved draft, real offscreen egui/Glow capture, normal flush/owner/Job closure. Some older emoji already worked; this is not an all-default-fonts-fail claim. The before image is `.tmp/usable-peer-chat/unicode-tools-01/baseline.png` and its original PPM is retained in the baseline case.

The corrected GUI is `7cb32af821e74c5ecd67276059e15c2958a1af8c5a7710cb0be1ac21e025ef96`. Representative pixel-identical PNGs converted from actual GPU PPMs are in `.tmp/usable-peer-chat/unicode-visual-01`: `reopened-mixed-composer.png`, `incoming-mixed-history.png`, `long-wrapped-history.png`, `other-contact.png` and `long-draft-controls.png`. They were visually inspected. These are private adapter input/real render proofs, not native keyboard/IME/DWM or physical-network proofs.

## Source boundary and assets

The pinned egui/epaint 0.33.3 default proportional chain is Ubuntu-Light/NotoEmoji-Regular/emoji-icon-font; monospace also has Hack. Neither presenter previously installed custom fonts. `apps/kilogram-windows/src/lib.rs::run` now installs one shared `fonts::install` in the common eframe creation-context factory, covering account and legacy presenters. `src/fonts.rs` retains the existing chains and appends two fixed fallbacks to proportional and monospace. Static `include_bytes!` plus `OnceLock<FontDefinitions>` and shared `Arc<FontData>` avoid runtime file/network/system-font lookup and per-frame resource loading. Each egui context keeps its ordinary lazy glyph/atlas cache. The existing message widgets, bounded editor and rendering strings are unchanged.

| Asset | Exact source/version | Bytes / SHA256 |
| --- | --- | --- |
| NotoSansCJKsc-Regular.otf | Noto CJK Sans2.004, commit `523d033d6cb47f4a80c58a35753646f5c3608a78`, SC Regular 2.004 | 16,437,364 / `2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b` |
| NotoEmoji.ttf | Google Fonts distributor commit `8b0a1d0f5983c89bc2b93f1b5fb55f9e252744b5`; internal version 3.002 | 1,982,596 / `de6c18832938afc99caf132b39d6a30a19bac7f2e812e28db2535b4608d27551` |

Authoritative sources: [Noto CJK Sans2.004 release](https://github.com/notofonts/noto-cjk/releases/tag/Sans2.004), [pinned CJK font](https://raw.githubusercontent.com/notofonts/noto-cjk/523d033d6cb47f4a80c58a35753646f5c3608a78/Sans/OTF/SimplifiedChinese/NotoSansCJKsc-Regular.otf), [pinned Google Fonts directory](https://github.com/google/fonts/tree/8b0a1d0f5983c89bc2b93f1b5fb55f9e252744b5/ofl/notoemoji). Upstream download URLs/commits/limits/digests and SFNT metadata are retained in `.tmp/usable-peer-chat/unicode-upstream-01`; the binary's internal 3.002 version is authoritative over the distributor's older archive_url label.

Both files are unmodified, not subset or internally renamed. Their original copyright/internal font names and OFL 1.1 texts are retained. The [OFL bundling guidance](https://openfontlicense.org/how-to-use-ofl-fonts/) allows this redistribution with the font license/copyright notices; application licensing does not replace the fonts' OFL. No derivative font naming decision is needed because no font bytes were modified. `apps/kilogram-windows/assets/fonts/{NOTICE.md,provenance.json,OFL-CJK.txt,OFL-Emoji.txt}` records exact provenance and notices; `.gitattributes` keeps font files binary. Full upstream files avoid maintaining an application-specific subset and silently omitting future common CJK characters; the size cost is explicit below. There is no font resolver or new dependency.

## Focused qualification and limits

`unicode-native-05` is the current clean six-test run through `run-cargo-tests-stable.ps1`, fixed `kilogram-windows-lib-kilogram_windows-tests.exe` SHA256 `561d02f255559536a3bbc6eec0d5c2cbe30c3e764b32f5f45377918937a198a1`. Compile-only Cargo precedes execution, Idle/jobs1, unchanged 663 compiled inputs, exit0, empty nonforced Job.

- Actual egui `has_glyph` (the pinned SDK compares against the replacement glyph) and raster atlas alpha prove **27 visible scalars**, with nonreplacement lookup and positive glyph pixels at 13/16/24px in both families. The default negative is measured separately; it includes Chinese, kana/hangul, `🙂 🦀 🫶 🫠` and U+0301. This is stronger than merely finding a nonblank screenshot. Repeated same-glyph layout does not grow the atlas.
- Original layout strings and reconstructed rows preserve NFC `é`, NFD `e\u0301`, line breaks, U+FE0E/U+FE0F and U+200D. Selectors/joiners have zero advance/no ink, not visible tofu. Long continuous text wraps within the qualified width.
- The actual production `Draft::edit` receives controlled egui paste/arrow/shift-selection/replacement. A real nonempty selection `[9,10]` and result `АБ 第二行 🙂 Z\u0301`, cursor `[10,10]`, are identical with default and bundled fonts.
- Actual production `Draft::edit`, `history_scroller` and `history_message` receive controlled wheel input. Editor offset moves 0→148.978; history 220→71.022, original bytes remain exact, controls stay inside 900×720. The real GUI also shows the long editor scrolled to its last lines and the ordinary Send/save controls accessible.

The bounded corpus is mixed Cyrillic/Latin, common CJK in SC glyph style, kana/hangul examples, combining acute, and basic monochrome emoji. **No new shaping engine** was introduced: ZWJ emoji such as `👩‍💻` show separate components, and heart variation selectors do not choose a color presentation. Complex-script shaping/mark positioning and the full Unicode/emoji repertoire are not qualified. The original sequences still round-trip unchanged. This does not claim color emoji, IME or native input qualification.

## Actual public GUI and exact durable data

`.tmp/usable-peer-chat/gui-public-unicode-01` passed using the current source-bound GUI via `scripts/test-peer-chat-desktop.ps1 -Unicode -Background`. It creates only disposable A/B/C profiles, uses one invitation per pair and the existing exact decision tickets. It exercises mixed text in A→B and a distinct literal `/accept` body in A→C, unbound text, switching, acknowledged protected draft close/reopen with no automatic send, then explicit sending. B is closed for the original send, A restarts, and B returns only after two A-local original proofs. No profile/key/DB clone or storage editing is used.

Independent `.tmp/usable-peer-chat/unicode-tools-04/verify.py` reconstructs raw `history-applied` and frame streams, rather than trusting result flags:

- AB histories equal **2** rows; AC equal **1**; **3 unique request/event IDs**, exact original UTF-8/scalars and correct incoming/outgoing roles, including NFC/NFD/selectors/ZWJ/literal slash.
- Original request `d4abdc77fc1e2e5dba2edc0ad8756881`, event `6862b74c373f488c70cfc4f54a08c77291b96a2ae8650a0c7922b90562388047`, survives in canonical A history before and after restart. Monotonic proof ticks **575605.1916153 / 575609.2356113**, both before Breturn **575609.8100653**; B receives it once automatically.
- Exactly **3** unique incoming background history notifications, with role-correct event IDs. Reopened account/device/context and draft bodies match; no pending send/history appeared before explicit Send. Other-contact/unbound drafts remain distinct.
- **6 GUI generations, 1,146 native-unfocused frames, 7 actual GPU readbacks, 6 normal owner closures and 6 confirmed draft flushes**. All own Jobs are empty, output/helper EOF/join/lease release are confirmed, with no force or explicit-unsaved close. The application does not take OS focus according to the existing bounded metadata observer.

The small affected scenario is intentionally not a new 62-sample latency campaign. The existing 500ms p95/2000ms maximum contract is unchanged; current latency is not qualified here. CLI/peer/bootstrap bytes are identical to the accepted contact-flow kit, and the authority/storage/send core is unchanged. Earlier accepted core/crypto/migration receipts are reused only for those unchanged sources, not relabeled current glyph or physical-network tests.

## Candidate kit and measured cost

Clean source-bound `unicode-build-02` uses Idle/jobs1, locked/offline build, no source changes, ordinary empty Job. `unicode-source-final-01/bodies` preserves all **663** compiled inputs. Current native/build inventories match after path normalization.

Portable candidate: `.tmp/usable-peer-chat/gui-kit-unicode-01/Kilogram-Desktop.zip`, SHA256 **`b498d290247fa0fcb3efb8e83e68b225249b2539c2612c271f4ff99e1126ac17`**. Eleven ZIP members: the usual four EXEs/launcher/guide/manifest plus four font notices/provenance under `licenses/fonts`. No account/key/history and no external runtime font directory. The packer checks the compiled source inventory and font provenance before packaging; independent verification compares every ZIP member and all four tested/target/packaged image hashes.

Both complete font byte sequences are found exactly once inside the tested GUI PE, at offsets 27,532,505 / 43,969,883. The packaged GUI is byte-identical to it, proving that qualification does not depend on developer-machine fonts.

Fonts total **18,419,960 bytes**. GUI grows 39,201,792→57,653,760 bytes (**+18,451,968**); ZIP 60,163,278→75,088,374 (**+14,925,096**). Static resources are shared and glyphs are rasterized lazily. The six isolated font/layout probes measure 0.3421–0.4862ms, each representative atlas 2048×32 RGBA (**262,144 bytes**), stable on repeat. These are renderer-context measurements, not full application startup, GPU upload timing or total process RAM; parser/cache/other GUI atlas allocations and larger repertoires can add memory. No full-startup/RAM improvement or latency causality is asserted.

## Preserved failures and continuation

`unicode-native-01` failed an incorrect wrap fixture consisting of short newline-separated paragraphs; it also required compiler VCTIP cleanup. The corrected long continuous paragraph passes. `unicode-native-02` assertions all passed but the aggregate remained failed because VCTIP was still owned. `unicode-native-03` failed the test's ScrollArea ID computation; it was corrected to the actual SDK's nested Id hashing. `unicode-native-04` all six passed but VCTIP cleanup again made the aggregate failed. Cached unchanged-source **native05** is the ordinary clean PASS. `unicode-build-01` exit0/source unchanged also required VCTIP cleanup and remains failed; cached **build02** is the clean PASS. No aggregate receipt was rewritten or cleanup gate relaxed.

Actual mutable aliases/product files were archived before replacement under `unicode-before-01`, native attempt artifacts and `unicode-stage-01/prior-images`; build01 images are also retained. Earlier partial source02 archives failed due to append/line-ending assumptions and remain preserved. `unicode-source-02-final` recovers the prior test prefix with **exact equality to the compiled native02 SHA256**, without rebuilding a historical executable. Final current source bodies are separately complete. The initial independent reader used the wrong source-archive subdirectory; frozen tools03 is preserved, tools04 corrects only that path and passes. No product receipts were changed for reader errors. The pre-existing lost d2 native alias remains the previously disclosed limitation and was not reconstructed or relabeled.

No CU/global input/clipboard, B/SSH, personal/installed files, accepted kit07, pending update, Windows/network/firewall/VPN/autostart settings or root-owned documents were changed. Frozen contact-flow/manual kits and failed attempts remain intact. Root task/review/coordination and other foreign changes are excluded from the future allowlist. Final scoped packet and postflight are under `.tmp/usable-peer-chat/unicode-review-01` / `unicode-postflight-01`; this result stops at whole review before commit/push or deployment.

Reproduce on a free own candidate path using the current scripts: build with `build-peer-chat-desktop.ps1 -Evidence <fresh>`, stage only after the existing unused-image/hash/backup gate, run `test-peer-chat-desktop.ps1 -Exe .tmp/usable-peer-chat/gui-bin/kilogram-windows.exe -Evidence <fresh gui-public-*> -Unicode -Background`, and pack with `pack-peer-chat-desktop.ps1 -Out <fresh> -BuildReceipt <clean receipt>`. Native checks use the stable runner with package `kilogram-windows`, filter `unicode_`, LibOnly/profile verification-scale/CargoJobs1/Run and an explicit own `KILOGRAM_DRAFT_TEST_EVIDENCE` path. Never execute a hash-named Cargo network harness directly.
