# Electron removal plan (1.3 → Electron-free)

Status: **Wave 3 host deletion complete; residuals below (1.4.2)**. Waves 0-2
are complete: the packaged native-only distributable is Electron-free (no
Electron binary, no compatibility-backend payload), dev/mock runs are
brokerless native - `run-tauri.ps1` launches the Tauri host without spawning
Electron - and the Electron `--ui-verify` driver is retired in favor of the
CDP driver in `src-tauri/tests/webview2/` (coverage ledger:
`docs/agent-reference/ui-verify-coverage.md`). Wave 3 deleted the Electron
host from `src/main` (`main.js`, `ipc.js`), relocated runtime assets to
`src-tauri/resources` and shared JS to `src/shared`, and removed the
Electron devDependency from `package.json`. Remaining: Wave 2.5 recording
mock surface (explicitly deferred), residual compatibility-backend references
in `build-tauri-dist.mjs`, the tracked `src/main` JS oracle closure, and local
(git-ignored) Electron-era probe script residue. This document tracks the
remaining work.

> Historical body: the phase sections below describe the migration as it
> happened. Statements about a compatibility broker, Electron-owned paths or
> "when the compatibility service is available" are history, not the current
> runtime - the host is brokerless native and packaged builds are Electron-free.
> One compatibility leftover is kept on purpose: `src/main/auto-update.js`
> still imports Electron's `app`/`net` as part of the JS oracle closure
> (never loaded by the native host).

## `--mock` support matrix (1.4.2)

`--mock` is a native, brokerless host mode (`scripts/run-tauri.ps1 -Mock` /
`npm run start:mock`); no Electron binary or compatibility broker is started.
Mock dispatch is checked first, and every unserved channel fails closed with
`<channel> is not available in mock mode` - it never falls through to hardware
or to a broker.

| Surface | Mock behavior |
| --- | --- |
| Core native mock channels | Served: `list-devices`, `device-set`/`device-get`, `get-capabilities`, `get-current-settings`, `health`, `sysinfo:get`, `pcie:check-link`, `oc-mode-get/set`, `waiver-get/accept`, `graphics:get`, `display:get`, `power-limits:read`, `voltage-offset:read`, `registry-catalog`, `apply-settings` (mock simulation), `telemetry-start/latest/stop`, `arc-sleep-state-get`, `stability-run-status`, `mock:list-featuresets`, store-backed `profiles-list`/`profiles-save`/`profiles-rename`, and service-level app/helper channels (`app-version`, `app-elevated`, `changelog:latest`, `diagnostics-text`, `clipboard-copy-text`, `recording-open-folder`, `recording-storage-info`, `recording-processes-list`, `recording-clip-copy`, `monitor-log-append`) |
| Recording media/editor | Unavailable in mock. The native `RecordingHub` (settings, runtime, engine, clip playback, editor jobs) is skipped when mock mode is on; unserved recording channels fail closed. |
| Advanced-overlay hub | Natively supported in mock: `advanced-overlay:get-state/toggle/close` and the `advanced-overlay:settings` event target are handled natively (no Electron fallback). Mock uses an inert hotkey callback (`hotkeyRegistered: false`) and starts with the master switch off (`profiles-settings-save` fails closed); panel window creation is guarded to require the isolated `ARC_POWER_TAURI_MOCK_ROOT` with `APPDATA` and the settings store under that root; host shutdown destroys any live panel. |
| `profiles-settings-save` | Fails closed in mock: the native `settings_patch` arm is non-mock only and mock dispatch does not serve the channel. |
| `startup-get` / `startup-set` | Unavailable in mock, as are `rtssStartupGet` / `rtssStartupSet`. |
| Overlay layouts | Unavailable in mock: `overlay-layouts-list`, `overlay-layout-save`, `overlay-layout-rename`, `overlay-layout-select`, `overlay-layout-delete`. |
| `stream-*` | Unavailable in mock (explicitly rejected before any native arm). |
| Intel driver | Unavailable in mock: `intel-driver-update-check`, `intel-driver-library`, `intel-driver-release`, download status/active/start/cancel/delete, page-open and install. |
| Postprocess | Unavailable in mock: `postprocess-sharpening:*` and `arc-super-resolution:*`. |
| RGB | Writes and vendor channels fail closed in mock (`rgb-vendor-*`, `intel-rgb-set`, `intel-rgb-effect-play`, `rgb-profile-*` mutations); read-only status/profile-list answer mock idle/empty shapes (`intel-rgb-status` = `controller-not-found`, `rgb-profile-list` = `available: false`). |
| Tweaks apply | Unavailable in mock (`registry-apply`; the native helper runs only in non-mock). |

Two non-runtime leftovers are deliberate. `src/main/` remains a tracked JS
oracle closure (69 files: stores, `ipc-core.js`, pure and recording helpers)
used by parity tests, with `src/main/auto-update.js` importing Electron's
`app`/`net` as oracle source only. Local (git-ignored) `scripts/` probe
harnesses still reference the removed Electron binary, but the active launchers
do not: `run-tauri.ps1` sets no Electron broker environment variables.

## What was done

### Phase 1 — Native boot apply
`host_boot_apply` shares the tray's `host_profile_apply` coordinator:
every active GPU profile is planned before any setter, one unproven entry
prevents the entire native batch from writing, and `ocOnBoot` gates the run.
In an elevated, non-mock native-owned boot run, a blocked batch applies nothing,
publishes the `preflight-blocked` diagnostic, and does not fall back to a
compatibility broker. This holds for Tauri dev and packaged native-only runs.
Mock/unelevated and other already-delegated boot modes remain broker-owned when
the compatibility service is available; mock behavior is unchanged. The broker
is launched with `ARC_POWER_NATIVE_BOOT_APPLY=1` for elevated, non-mock Tauri dev
runs; packaged runs never launch it.

Before capability preflight, native boot retries GPU inventory and exact target
resolution for all active entries up to five times, one second apart. Missing,
ambiguous, and read-only targets are never accepted; exhaustion reports the
actual blocker. Capability failures are not retried: the native-only capability path
can perform a reversible fan probe and its errors do not establish a safe,
transient pre-write failure. Tray applies remain one-shot.
After readiness, boot reloads settings and profiles before capability reads;
changed settings or active entries (including complete selected profile
documents), or a reload error, abort the attempt without broker fallback or
automatic reapply. Comparing all settings is deliberately conservative, so an
unrelated settings edit can also skip this boot apply. The two reloads are not
atomic with one another or with independent later writers: edits after their
respective reads can still race preflight and execution, including ABA changes.
Shutdown cooperatively cancels the retry and checks again before capability
reads and each profile execution; the terminal report records cancellation.
An operation already in flight cannot be interrupted or assumed unwritten.
Suspend is a separate power event and does not cancel boot apply.

Native-only `boot-apply-outcome` retains the legacy `{ ok, detail, at }` fields
and adds diagnostic status plus per-profile preflight/execution outcomes. Mixed
plans with refused controls report `partial` and `ok: false`, while identifying
the refused control names and noting that routed controls may have applied.
A boot-enabled run with no active profiles also surfaces a focused warning;
intentional `ocOnBoot` disablement does not. The report slot is initialized
before the broker state is exposed to renderer commands. The preflight report
identifies the first blocker and marks later active profiles not attempted; it
includes no profile settings, capability snapshot or GPU state. The renderer
query waits off the async runtime thread for a terminal
report, selected by native boot ownership rather than writer presence; when
native boot did not run, it retains Electron's legacy query path (or returns
null if a native-only host has no report source). This avoids losing the
result to the detached executor race.
Target-resolution blockers distinguish an absent key, an ambiguous inventory
match, and a read-only or identity-ambiguous row without echoing the persisted
GPU key.
Blocked/partial/failed native boot applies surface a focused warning. This
report is diagnostic only and does not change apply policy.

### Phase 2 — Delegated settings keys
All 37 `profiles-settings-save` keys are native. The remaining 17 overlay keys
were ported with their Electron validators (position, renderer, hex colors,
stats, device keys, hotkey letter, booleans, scale/opacity/poll clamps, theme,
collision order).
The parity fixture has 230 cases. Only unknown keys and values the tagged codec
cannot reduce to plain JSON still delegate.

### Phase 3 — Native recording toast
`native_recording_toast` creates a host-owned passive WebView lazily, emits
`recording:notification` through the `arc-power:broker-event` envelope, derives
start/stop and action-result toasts from native recording events, and destroys
the window after a bounded delay. Dev/mock runs keep the Electron window via
`ARC_POWER_NATIVE_RECORDING_TOAST=0`.

### Phase 4 — Remaining channels and process removal
- `health`: native wire-encoded report.
- `sysinfo:get`: new `backend/native_sysinfo.rs`, built from Win32 registry and
  memory APIs plus the native GPU inventory; unknown fields stay null.
- `fps-poll`: native FPS provider chain (RTSS shared memory first, then the
  restored bundled `PresentMon64.exe` sidecar, then null) for every role whose
  channel allow-list authorizes it (`main` and `overlay`); no DXGI desktop-
  presentation fallback.
- `reset-to-defaults`: builds the patch from each device's capability
  `default` values plus auto fan and the driver's stock VF curve, then applies
  it through the native FIFO.
- Private temperature lease: `native_private_invoke` in `main.rs` replaces
  Electron's `__native-temperature-apply-lease:{begin,finish,cancel}` service.
  It holds the native apply FIFO, publishes refusals to the native cache, and
  produces the begin/finish envelopes the fail-closed lease assertions verify.
- Media: already native outside mock mode.
- `Broker::start` runs headless in packaged builds: no compatibility process,
  no pipe, no readiness wait. Writer/child are optional, and `request()` fails
  closed if anything unexpectedly tries to use a missing service.
- `build-tauri-dist.mjs --native-only` omits `compatibility-backend`, copies
  the bundled PawnIO installer to `resources/`, and records the native-only
  provenance.

## Verification
- Rust lib 1021/0, bins 74/0, `check --bins` exit 0.
- Node parity/boot tests 12/12.
- Packaged payload check: no `electron.exe`, no `compatibility-backend`,
  native hash matches, both wrappers `requireAdministrator`.

## Residual gates
- No live GPU/display apply was performed by automation. Boot apply, tray
  apply, temperature lease, reset-to-defaults and the toast window need an
  approved desktop pass on real hardware.
- A crash/kill mid-sweep followed by an elevated restart to prove live boot
  stock restore (`recover_auto_oc_journal_bounded`) remains an approved
  desktop hardware pass; the recovery path is implemented and fixture-tested,
  not live-proven.
- Dev/mock runs are native and brokerless; the recording mock surface remains
  deferred to Wave 2.5, and a mock-only distributable would need the mock media
  bridge ported too.
