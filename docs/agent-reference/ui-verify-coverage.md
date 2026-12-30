# WebView2 ui-verify coverage ledger

Status: Wave 3 (1.4.2). The Electron `--ui-verify` flag and its
`src/main/ui-verify.js` driver are retired: the Electron host was deleted, and
the native host has no `--ui-verify` mode. The replacement is the
dependency-free WebView2 CDP driver `src-tauri/tests/webview2/verify.mjs`,
which launches the native mock host (`arc-power-tauri.exe --mock
--ui-test-port=<port>`) and drives the WebView2 renderer over the Chrome
DevTools Protocol. This ledger records the current suites, what is covered,
mock coverage gaps, and why the legacy surface is retired.

The legacy driver is 10,954 lines with 335 `step(` calls and 25
`executeJavaScript` sites. Most of its porting cost is not the in-page
assertions: it is the main-process probes (tray rebuild counts, FPS-poll
counters, window-op counters, hotkey probes, `backend.injectFail`) that a CDP
client cannot see.

## How the CDP driver runs

```powershell
# repo root, Node 22+ (use .opencode/scripts/toolchain-env.ps1 on this host)
node src-tauri/tests/webview2/verify.mjs --self-check
node src-tauri/tests/webview2/verify.mjs --suites dashboard --timeout 45000
node src-tauri/tests/webview2/verify.mjs --suites dashboard,tuning,monitoring,profiles
node src-tauri/tests/webview2/verify.mjs --suites recovered-retest --timeout 45000
```

Options: `--port`, `--suites`, `--evidence`, `--exe`, `--timeout`, `--seed`,
`--keep`, `--self-check`, `--help`.

The driver spawns `arc-power-tauri.exe --mock --ui-test-port=<port>`, points
`ARC_POWER_TAURI_MOCK_ROOT` at a fresh direct child of `%TEMP%`
(`ArcPower-Tauri-Mock-*`, the shape `lifecycle::prepare_mock_environment`
validates), polls `http://127.0.0.1:<port>/json/list`, connects to the main
renderer page over WebSocket, and always kills the process tree. It never
touches the real `%APPDATA%\ArcPower` profile and never runs live
Sysman/IGCL/GPU probes.

CDP methods used: `Runtime.enable`, `Runtime.evaluate`, `Runtime.consoleAPICalled`,
`Runtime.exceptionThrown`, `Page.enable`, `Page.captureScreenshot`,
`Page.reload`, and `Emulation.setDeviceMetricsOverride` (for the 1280x820
evidence screenshot). Output per run: one PNG per suite, `steps.log`, and
`summary.json` in the evidence directory (default
`%TEMP%\arcpower-webview2-evidence\<stamp>`). A failed step never hides a
later failure: the suite stops at its first red step and the process exits
non-zero.

## Current CDP suites

`verify.mjs` defines nine suites (31 steps total). The default run (no
`--suites`) is the four agreed suites `dashboard`, `tuning`, `monitoring`,
`profiles` (22 steps). `--suites all` runs those plus `recovered-retest`,
`auto-preflight`, `auto-fresh-admission` and `auto-fresh-cleanup-failure`
(27 steps); `scroll-restoration` is excluded from `all` and must be named
explicitly.

| CDP suite | Steps | Notes |
| --- | --- | --- |
| `dashboard` | 8 | Shell chrome, sidebar version line, card-grid order, GPU card title, retired PCI/status chrome, CPU & Memory rows, Performance Pulse, boot theme; `performance-pulse-live` skips when the host delivers no telemetry samples |
| `tuning` | 4 | Tuning cards + title, mode row + `#/overclocking` alias, first-apply waiver dialog (Cancel/Accept), second-apply dialog-free, inline fan editor; compares the W read-outs |
| `monitoring` | 6 | Telemetry panel structure, GPU/memory pairing, panel collapse, readout label contract, per-metric canvases, no FPS card; pairing/value pins skip when the host has no GPU panels or samples |
| `profiles` | 4 | Browser controls, create, load/activate, delete; activation pin skips when the mock answers "Profile activation not updated" |
| `recovered-retest` | 1 | Nine recovered-retest status/reason variants, reloads, notice text, one-shot action gating and bridge payload shape; renderer presentation only, not native admission or hardware safety. Writes only fixed fixture names in its isolated mock root; production ignores the fixture file |
| `auto-preflight` | 2 | Passing Undervolt summary/CTA and nonzero-offset preflight refusal |
| `auto-fresh-admission` | 1 | Mock-only bridge instrumentation after the consent gate; read failures/changed settings and sentinel writes; tests post-promotion snapshot and promotion restore on refusal; does not prove native write gates |
| `auto-fresh-cleanup-failure` | 1 | Instrumentation is removed and the page reloads cleanly after an intentional scenario failure |
| `scroll-restoration` | 4 | Opt-in: `#page` cross-page reset, same-page restore, hash history and input cancel; not part of `--suites all` |

The `auto-*` isolation check runs the order
`auto-preflight,auto-fresh-admission,auto-preflight`, so the preflight is
proven again on the reloaded, uninstrumented document.

22 default CDP steps replace the agreed subset of the legacy default flow.

## Opt-in: `scroll-restoration`

Not one of the 4 agreed CDP suites and not part of the 22 CDP steps.
`--suites all` does not select it. Pass `--suites scroll-restoration`.

| CDP suite | Steps |
| --- | --- |
| `scroll-restoration` | 4: `cross-page-reset`, `same-page-restore`, `hash-back-forward`, `input-cancel` |

```powershell
node src-tauri/tests/webview2/verify.mjs --self-check --suites scroll-restoration
node src-tauri/tests/webview2/verify.mjs --suites scroll-restoration --timeout 45000
```

`execution: not_run`. The real command needs a separate approval, a mock
executable, and matched after-captures. Do not substitute a headless preview.

The suite measures `#page` only after forcing 1280x820. It does not read or
write CSS. A page with no scroll range (`maxTop <= 0`) throws with the measured
numbers; it is not skipped, clamped, or resized. A red step on a later
authorized run is a product defect for a separate spec, not a suite edit.

## Retired legacy runners

| Legacy entry | Status | Reason |
| --- | --- | --- |
| `runUiVerify` (default flow) | KEPT in part | Only the four suites above; the rest of its ~228 steps are retired with the variants below |
| `runDisplayVerify` | RETIRED | Display page is outside the agreed subset; no CDP suite in S4 |
| `runGraphicsVerify` | RETIRED | Graphics tab is outside the agreed subset |
| `runFeaturesetVerify` | RETIRED | Needs one launch per featureset (b580/a770/pro-b50/arc-igpu); the driver runs one host per invocation |
| `runLaptopSysinfoVerify` | RETIRED | Separate laptop fixture launch |
| `runSyntheticOsVerify` | RETIRED | Separate synthetic-OS fixture launch |
| `runNoIntelVerify` | RETIRED | Separate no-Intel/no-device launch |
| `runTweaksApplyVerify` | RETIRED | Tweaks page is outside the agreed subset |
| `runFanGateVerify` | RETIRED | Needs a pre-seeded unaccepted session and the fan dialog gate; the tuning suite covers the waiver apply and fan editor separately |
| `runBootApplyVerify` | RETIRED | Needs a pre-seeded store and main-process boot-apply ordering |
| `runBootApplyExtVerify` | RETIRED | Same, plus the extended/stock variant combination |
| `runTrayApplyVerify` | RETIRED | Tray menu is a separate window plus a main-process tray probe |
| `runNoSysmanVerify` | RETIRED | Separate no-Sysman fixture launch |
| `runOverlayVerify` | RETIRED | Overlay is a second window; recording mock surface is deferred to Wave 2.5 |
| `runAdvancedOverlayVerify` | RETIRED | Second window plus hotkey probe; the mock hub is native (default off, inert hotkey, isolated root), but no CDP suite drives the second window |
| `verifyArcSleepPage` | RETIRED | Arc Sleep page is outside the agreed subset |

Counts: four agreed default CDP suites (nine suites total), 15 legacy runners
with no CDP replacement.

## Retired variant matrix inside `runUiVerify`

| Variant | Status | Reason |
| --- | --- | --- |
| stock / extended OC ranges | RETIRED | Env matrix; the host must relaunch per variant |
| worker-apply toast | RETIRED | Needs an injected admin-approval path |
| featureset live swap | RETIRED | Multi-fixture launch |
| tweaks apply / registry failure / UAC cancel | RETIRED | Tweaks page outside the subset |
| fan-gate regression | RETIRED | See `runFanGateVerify` above |
| boot-apply / boot-apply-EXT / tray-apply | RETIRED | Seeded store plus main-process ordering |
| overlay / arc-sleep base cap | RETIRED | Second windows or a separate page; recording/arc-sleep mock surfaces deferred |
| advanced overlay | RETIRED | Second window; the mock hub is native (default off, inert hotkey, isolated root) but has no CDP variant |
| off-grid frequency / frozen temp / no power meter | RETIRED | Env overlays; deferred |
| theme variants (`RID_MOCK_THEME`) | RETIRED | The dashboard suite keeps only the boot-theme contract |
| close-to-tray real close probe | RETIRED | Closes the app; no main-process visibility over CDP |

Main-process-only probes retired with them: tray rebuild counts, FPS-poll
stop counter, window-op counters, open-external counter, hotkey probe,
`app:clear-cache-restart` counter, sysman consumer calls, and
`backend.injectFail` fault injection. CDP exposes the renderer, not the host
process, so these cannot be ported without a host-side test seam.

## Mock coverage gaps

The CDP driver runs the native `--mock` host, which serves the core
store/read/telemetry channels and fails closed for unserved channels. Surfaces
the CDP suites cannot exercise in mock mode:

- Recording media and editor (`recording-*` engine/settings/editor/clip
  playback) - the native recording hub is disabled in mock.
- `profiles-settings-save`, `startup-get`/`startup-set`, overlay layout
  channels, `stream-*`, Intel driver channels, postprocess/Arc Super
  Resolution, RGB writes, and tweaks apply (`registry-apply`) - all fail
  closed in mock.
- Live hardware behavior: no live Sysman/IGCL/GPU probes or writes, no
  multi-featureset relaunch matrix, no second-window/tray flows in the CDP
  suites (including the supported advanced-overlay panel), and no main-process
  counters (tray rebuilds, FPS-poll stop, window-op counters, open-external,
  hotkeys, cache-restart, sysman calls, `backend.injectFail`).
- Mock-specific renderer proof only: `recovered-retest` and the `auto-*`
  suites instrument the bridge with sentinels and do not prove native
  admission, hardware safety, or host single-use offers.

Supported in mock but not yet covered by a CDP suite: the native
advanced-overlay hub now owns `advanced-overlay:get-state/toggle/close` and the
`advanced-overlay:settings` event target in `--mock` as well. Mock starts with
the master switch off (`profiles-settings-save` fails closed), uses an inert
hotkey callback (`hotkeyRegistered: false`), requires the isolated
`ARC_POWER_TAURI_MOCK_ROOT` with `APPDATA` and the settings store under that
root for panel window creation, and destroys any live panel on shutdown. A
second-window CDP suite remains absent.

## Honest coverage loss

- The legacy driver's 335 steps are not ported one-to-one: 22 default CDP
  steps cover the four agreed surfaces. Deep visual geometry pins, per-variant
  fixtures, and multi-window flows are gone.
- `summary.json` records SKIPs separately from passes. On the debug host used
  during S4, the native mock delivered no telemetry samples (pulse and readout
  values stayed `-`), and profile activation answered "Profile activation not
  updated" in mock mode. Those pins are skipped, not claimed as passing.
- `--seed` writes `%APPDATA%\ArcPower\settings.json` inside the isolated mock
  root before launch, but the native mock may deterministically seed waiver
  and theme state. Suites therefore adapt to the observed state instead of
  depending on a seed.
- Screen size is forced to 1280x820 only around the evidence screenshot; DOM
  assertions run at the host's real window size.

## Phase-4 validation commands

```powershell
# toolchain on PATH for this host
. .opencode/scripts/toolchain-env.ps1

# syntax + dry parse (no host launch)
node --check src-tauri/tests/webview2/cdp.mjs
node --check src-tauri/tests/webview2/launch.mjs
node --check src-tauri/tests/webview2/suites.mjs
node --check src-tauri/tests/webview2/verify.mjs
node src-tauri/tests/webview2/verify.mjs --self-check

# rebuild the host once the in-flight Rust slices land
powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/run-tauri.ps1 -BuildOnly

# per suite
node src-tauri/tests/webview2/verify.mjs --suites dashboard --timeout 45000
node src-tauri/tests/webview2/verify.mjs --suites tuning --timeout 45000
node src-tauri/tests/webview2/verify.mjs --suites monitoring --timeout 45000
node src-tauri/tests/webview2/verify.mjs --suites profiles --timeout 45000

# agreed subset in one host session
node src-tauri/tests/webview2/verify.mjs --suites all --timeout 45000
```

Expect exit 0 for each command; evidence lands under
`%TEMP%\arcpower-webview2-evidence\<stamp>` unless `--evidence` is given.
