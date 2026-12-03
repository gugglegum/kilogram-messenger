# Background GUI qualification

2026-12-03. Candidate on `5d430137f24c82872ff8599809c45b4c591a4541`. Review before commit/push. The manual PC/laptop update remains deferred; this work neither controls nor inspects those applications, their profiles or the laptop.

## Supported mode and command

The existing private debug qualification channel now supports **non-activating offscreen rendering on the qualified Windows backend**. The drawable application window stays outside the current virtual desktop; this is not a claim that every native HWND has `WS_VISIBLE=false`. No Computer Use, system mouse/keyboard injection, clipboard operation, HTTP listener, second business engine, virtual desktop, display driver, service or startup task is needed.

After the existing source-bound build and unused-image stage into the stable own `gui-bin`, run:

```powershell
pwsh.exe -NoProfile -File scripts/test-peer-chat-desktop.ps1 `
  -Exe E:/AI-Projects/kilogram-p2p-messenger/.tmp/usable-peer-chat/gui-bin/kilogram-windows.exe `
  -Evidence E:/AI-Projects/kilogram-p2p-messenger/.tmp/usable-peer-chat/gui-public-background-example-01 `
  -Background -Smoke -Samples 1
```

Use a fresh `gui-public-*` evidence directory for every attempt. Omit `-Smoke` for the existing A–B–C regression, and choose its existing sample count; 62 samples are required for its unchanged p95 gate, while a shorter functional check does not establish that SLA. The work/whole budgets, private scope/sequence/widget guards and strict ordinary owner/EOF/Job cleanup remain in force. A missing render or acknowledgement is a failed observation.

The Python controller derives bounded negative coordinates from read-only virtual-desktop geometry and passes `--qualification-background X Y` alongside the existing explicit qualification case/profile. Do not select coordinates by hand or launch a staged portable GUI at a new path. This mode requires debug assertions, the explicit qualification environment and the same confined disposable workspace profile as the existing adapter. An invalid background invocation exits before creating an ordinary active error window. Ordinary mode without this flag keeps its native viewport configuration.

## Why offscreen rather than fully hidden

The actual pinned sources are eframe/egui-winit 0.33.3 and winit 0.30.13. Eframe's Glow integration initially hides the window but `EpiIntegration::post_rendering` unconditionally shows its first rendered frame. Its repaint path uses the native window's redraw messages. The first experiment additionally hid the window after that frame; it returned a Welcome frame but no required GPU readback, and normal protocol close also failed to progress. That attempt remains FAILED with watchdog cleanup, not a rendering PASS or a proven general Windows limitation.

The supported version uses the SDK's initial `active=false`, offscreen position and taskbar exclusion, and keeps the surface drawable. The normal renderer and `Painter::read_screen_rgba` still produce the actual UI pixels. Native input focus stays false; only the test-local egui RawInput focus is modeled true so text/Enter can exercise real widgets. Reports distinguish these two values. An unexpected native focus value refuses the test. The mode does not certify physical keyboard/IME, user-visible/DWM timing, minimized rendering, every GPU/Windows release, or all unsampled OS events.

## Read-only interference observations

`scripts/peer_chat_gui_background.py` retains the actual spawned GUI process and samples foreground PID plus only its own HWND geometry, styles, visibility, class and compositor/layer metadata. It reads no unrelated window titles, text, screenshots or clipboard. PID reuse after the retained process exits is excluded. Foreground acquisition, an interfering onscreen window, unexpected query failure, exhausted observation/output bounds or incomplete process closure fails qualification; normal cleanup still runs and diagnostic errors do not replace the primary UI failure.

Winit creates an auxiliary `Winit Thread Event Target` at the origin. Its constructor deliberately uses `WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW` and sets `WS_VISIBLE` for message delivery without initializing a displayed layer. Treating every `WS_VISIBLE` HWND as painted content produced preserved detector failures. No class-only exclusion was added. The narrow dispatcher predicate requires all those actual native styles and either measured zero alpha or the exact observed uninitialized-layer signature/class/style/16×16 geometry/query result of this pinned constructor. The metadata reader verifies the winit version/checksum before spawning. Other classes, opacity, missing flags, geometry changes, access errors and unknown query states retain refusal. The uninitialized-layer case is a **source-backed inference**, not an alpha value measured by the failed getter.

This distinction follows Microsoft's description of [layered-window initialization and hit testing](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#layered-windows), [opacity queries](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getlayeredwindowattributes), and [non-activating/tool window styles](https://learn.microsoft.com/en-us/windows/win32/winmsg/extended-window-styles). The event-target construction and exact metadata are retained with the evidence. Updating that backend requires reviewing this narrow predicate; it is not a general exception for failed visibility queries.

The actual rendered viewport must remain offscreen. Foreground sampling is bounded at 25 ms and is combined with the non-activating SDK source path and the GUI's native-focus refusal; it is not a proof of every sub-sampling OS event. Helper processes retain their existing source-bound `CREATE_NO_WINDOW` launches. Their resource closure is checked by the existing supervisor/Job reports; no helper window is activated to manufacture a reference.

## Implementation and evidence

Only four compiled GUI bodies differ from the accepted first-send repair: native option application, scoped argument parsing, qualification input/observations and app-local checks. All 638 other compiled inputs, including the account/permission/IPC/queue/recovery/cryptography/storage paths, remain byte-equal. Source snapshots are `.tmp/usable-peer-chat/background-gui-source-01` for the failed hidden experiment and `background-gui-source-02` for the supported mode. No schema, authority or wire change was made.

Final source-bound build48 uses GUI SHA256 `96e258fd733371a1a9ded8c6a74a53999fb186f38a0326140672c72372dda719`; the three helper images are unchanged. Stage23 preserves the prior own test images. Accepted kit07, its four static PEs/ZIP, deferred update helpers/evidence and frozen PC/B handoff are preserved separately; no new candidate replaces the pending user release.

Native82: 28 current app-local tests PASS, with normal empty/nonforced Job. This includes mode-absent native-builder equality, bounded/scoped argument refusal, production local-focus adaptation/native-focus refusal, wrong scope/widget refusal and the prior first-frame/ABA/current-send/receipt guards. The existing actual owner/DPAPI same-original recovery evidence is reused at unchanged business sources; it is not presented as a new offscreen ambiguous-result injection.

Smoke06: actual API/egui/GPU Welcome and Ready readbacks, create/ordinary close/reopen before saved-phrase acknowledgement, unchanged test identity, two normal closures and both native metadata observers PASS. No recovery words were exported or captured. Native foreground did not change to either GUI; the real viewports remained offscreen.

Cold02: actual background A–B first-send readiness with a held application-local data-bind socket, retained 12-byte draft and no early admission; then actual first delivery, initialized offline queue, ordinary sender reopen with the same original request/event in authenticated history **before B returns**, automatic delivery and equal three-row histories. GPU watches verify the first and offline message widgets; sender-reopened history also has an actual framebuffer readback. Four ordinary owners/EOF/empty nonforced Jobs and native observers pass.

Contacts02 is an actual current-image background A–B–C PASS: equal AB10/AC3 authenticated histories, 13 unique role-correct incoming notifications, two original queued IDs/events proved before and after sender reopen **before either peer returns**, automatic delivery, six current/prior-send coexistences preserving the current ID, seven normal closures and the expected duplicate-owner refusal. Four offscreen input-to-GPU observations have maximum/nearest-rank p95 237.1535 ms. The 62-sample p95 gate was not applied and `performance_qualified=false`; this is not a new latency SLA, user-visible/DWM timing or physical-network pass.

Contacts01 remains FAILED. Its raw trace proves that the driver consumed an initial automatic eight-row page and an explicit restart of that same page as successive pages, then awaited Next even though actual final batch3 (two rows) had already removed that button. The product retained all ten rows. The narrow `Window.history` correction establishes an idle/applied model before marking the first gesture, consumes only a newer batch, and waits for that exact batch to be applied before the next real widget click. No business API shortcut or history validation was removed. Cold02 and Contacts02 execute the corrected driver; the earlier cold pass is retained separately.

Independent reconstruction `.tmp/usable-peer-chat/background-gui-verification-02/receipt.json` checks 642 current/frozen/native/build bodies, all final images, 14 actual GUI generations' native metadata, 2,134 raw frames with native focus false and explicitly modeled local focus, 15 retained framebuffer files (including actual witness pixels), seven additional unsaved GPU witness receipts, cold original IDs/history and raw contact histories/notifications/causal journals. The producer intentionally saves the first successful message witness per window and all explicit screenshots; it hashes/witnesses later readbacks without retaining another PPM. The reader distinguishes these rather than inventing missing files. Two earlier reader failures (task-created bytecode in foreign scope, and this mistaken file requirement) are preserved; only the two new bytecode files were removed, without weakening foreign preservation.

Preservation verified 4,445 unrelated files, all 932 accepted repair evidence files, 161 frozen handoff artifacts, and the 61 explicitly frozen pending kit/update files. HEAD remains `5d430137`, index empty. No current manual window/profile, installed file or laptop was queried or changed in this outcome. All own test scopes are closed; publication remains pending root review.

Preserved failures remain FAILED: native79/81 and builds45/47 compiled/tested successfully but failed owned VCTIP cleanup; distinct cached native80/82/build46/48 closed cleanly. Smoke01 lacked GPU progress under hiding and required owned watchdog cleanup. Smoke02–05 were early strict native-detector failures during investigation of the SDK dispatcher, with no GUI input or ordinary functional PASS claimed. The later classification is bound to the pinned source and additional actual metadata; old receipts are not rewritten.
