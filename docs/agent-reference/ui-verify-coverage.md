# WebView2 ui-verify coverage ledger

Status: Wave 2 slice S4. The Electron-only `src/main/ui-verify.js` driver is
replaced for an agreed subset by the dependency-free CDP driver in
`src-tauri/tests/webview2/`. This ledger records what is covered, what is
deliberately not, and why.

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

## Kept: the 4 agreed CDP suites

The opt-in `recovered-retest` suite writes only fixed fixture names in its
isolated mock root. It reloads the WebView for all nine status/reason variants,
checks the notice text (ordinary unsupported startup is silent), then requires
exactly ONE "Re-test recovered settings" action for `available` and none for
every other variant. It stubs the confirmation, double-clicks the action, and
asserts exactly one start carrying the fixture `offerId`/`revision` that the mock
host rejects. This proves renderer presentation, one-shot click gating and the
bridge payload shape only - not native admission, hardware safety or the host's
single-use offer. Production ignores the fixture file.

The opt-in `auto-preflight` suite checks the rendered Undervolt summary and CTA.
`auto-fresh-admission` instruments the bridge only after verifying the isolated
host and selected device are mock. It simulates live renderer admission and
injects read failures and changed settings; writes are replaced with sentinels.
It does not prove native write gates or live-hardware behavior.
It also tests the final post-promotion snapshot and the attempted promotion
restore on refusal. Instrumentation is removed from the current document and
the page reloaded; `auto-fresh-cleanup-failure` checks the same cleanup after
an intentionally failed scenario. The isolation check runs the order
`auto-preflight,auto-fresh-admission,auto-preflight`, so the preflight is
proven again on the reloaded, uninstrumented document.

| CDP suite | Steps | Ports from `runUiVerify` | Notes |
| --- | --- | --- | --- |
| `dashboard` | 8 | shell chrome, sidebar version line, card-grid order, GPU card title, retired PCI/status chrome, CPU & Memory rows, Performance Pulse, boot theme | `performance-pulse-live` skips when the host delivers no telemetry samples |
| `tuning` | 4 | tuning cards + title, mode row + `#/overclocking` alias, first-apply waiver dialog (Cancel/Accept), second-apply dialog-free, inline fan editor | Compares the W read-outs, not the percent-shaped raw state Battlemage returns |
| `monitoring` | 6 | telemetry panel structure, GPU/memory pairing, panel collapse, readout label contract, per-metric canvases, no FPS card | GPU pairing and value pins skip when the host has no GPU panels or no samples |
| `profiles` | 4 | browser controls, create, load/activate, delete | Activation pin skips when the mock answers "Profile activation not updated" |

22 CDP steps replace the agreed subset of the legacy default flow.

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
| `runOverlayVerify` | RETIRED | Overlay is a second window; recording/advanced-overlay mock surfaces are deferred to Wave 2.5 |
| `runAdvancedOverlayVerify` | RETIRED | Second window plus hotkey probe; deferred to Wave 2.5 |
| `verifyArcSleepPage` | RETIRED | Arc Sleep page is outside the agreed subset |

Counts: 4 CDP suites kept, 15 legacy runners with no CDP replacement.

## Retired variant matrix inside `runUiVerify`

| Variant | Status | Reason |
| --- | --- | --- |
| stock / extended OC ranges | RETIRED | Env matrix; the host must relaunch per variant |
| worker-apply toast | RETIRED | Needs an injected admin-approval path |
| featureset live swap | RETIRED | Multi-fixture launch |
| tweaks apply / registry failure / UAC cancel | RETIRED | Tweaks page outside the subset |
| fan-gate regression | RETIRED | See `runFanGateVerify` above |
| boot-apply / boot-apply-EXT / tray-apply | RETIRED | Seeded store plus main-process ordering |
| overlay / advanced overlay / arc-sleep base cap | RETIRED | Second windows or a separate page; Wave 2.5 |
| off-grid frequency / frozen temp / no power meter | RETIRED | Env overlays; deferred |
| theme variants (`RID_MOCK_THEME`) | RETIRED | The dashboard suite keeps only the boot-theme contract |
| close-to-tray real close probe | RETIRED | Closes the app; no main-process visibility over CDP |

Main-process-only probes retired with them: tray rebuild counts, FPS-poll
stop counter, window-op counters, open-external counter, hotkey probe,
`app:clear-cache-restart` counter, sysman consumer calls, and
`backend.injectFail` fault injection. CDP exposes the renderer, not the host
process, so these cannot be ported without a host-side test seam.

## Honest coverage loss

- The legacy driver's 335 steps are not ported one-to-one: 22 CDP steps cover
  the four agreed surfaces. Deep visual geometry pins, per-variant fixtures,
  and multi-window flows are gone.
- `summary.json` records SKIPs separately from passes. On the debug host used
  during S4, the native mock delivered no telemetry samples (pulse and readout
  values stayed `-`), and profile activation answered "Profile activation not
  updated" in mock mode. Those pins are skipped, not claimed as passing.
- `--seed` writes `%APPDATA%\ArcPower\settings.json` inside the isolated mock
  root before launch, but the mock compatibility session may re-seed waiver
  and theme state deterministically. Suites therefore adapt to the observed
  state instead of depending on a seed.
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
