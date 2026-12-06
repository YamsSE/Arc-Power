# Auto Tuning for Battlemage / B-series

Status: the renderer-run staged sweep is the core live path; the pure VF
planner, the continuous-session VF runner and the modal's VF mode are
implemented. VF live follows the same native gate; a mock host stays
write-free. `src-tauri/src/backend/auto_oc.rs` implements the ten preflight
refusals, the bounded step plan, the journal validation and the sweep state
machine, with unit tests; there is no native orchestrator, so the renderer-run
sweep is the only live path. The renderer surface is the Tuning Controls
header's Auto Tuning entry point, which opens the `auto-oc-modal.ts` dialog:
preflight, the staged PL/voltage/core plan, per-step progress and the saved
**Auto Tuning** profile. It renders in every build kind - release, debug and
mock - and its live run is gated by the native
`auto-oc-gate`, which needs only elevation on a real host. **Live tuning is
therefore enabled in release builds out of the box.** Every non-build-kind
safety rail is unchanged: the preflight refusals, journal-before-apply, the
fail-closed verified restore, the bounded step/soak budget, and abort on
thermal/TDR/WHEA/artifact evidence. The
staged scope supersedes the core-only scope described in section 1
(`docs/auto-oc-redesign.md`). The pure journal record covers the core fields
(run id, device key, phase, attempt, target/last verified MHz, stock
PL/TL/fan) plus the optional staged `stage`/`target`; the runtime adds the
physical BDF/LUID target when the live path is enabled. Live B580 evidence is
recorded in the P3 section below; each section marks what is fixture-testable
and what needs a desktop run.

### Visibility and the live-sweep gate

The entry point is not build-gated. `autoOcEntryVisible` (now in
`src/renderer/pure/auto-oc-gate.ts`, used by the Tuning Controls header in
`src/renderer/pages/tuning.ts`) returns true for every resolved
`auto-oc-gate` payload, so release, debug and mock hosts all show the button.
A missing payload leaves it hidden rather than guessing.

The payload now decides only whether a LIVE sweep may run. `enabled` is true on
a real host that is elevated and false on a mock host (`preview: true`) or an
unelevated host. There is no debug-build term and no environment variable:
`ARC_POWER_AUTO_OC_PREVIEW` and `ARC_POWER_AUTO_OC_LIVE` were removed from the
source on 2026-12-05. A release build is live-enabled as soon as the process is
elevated; a mock host opens the same button but runs a labelled, write-free
preview. Inside the dialog, `autoOcLiveRunAllowed` still refuses a run while a
preflight refusal is present (another sweep, unsupported hardware, non-stock
core, no native apply target), so visibility never bypasses a safety check.

## 1. Scope and non-goals

A bounded, journaled frequency-offset sweep for Intel Arc B-series/Battlemage, built
from what the product already writes (`gpuFreqOffsetMhz`, `gpu_capabilities.rs:340`,
`:350`, `:483`) and already runs (the Stability Lab workload,
`stability_runtime.rs:419`). One control is written, through `apply_scalars` with
read-back verification (`gpu_apply.rs:141`, `:214`) under the shared mutex
(`apply_lock.rs:8`). Power limit, temperature limit and fan are held: Battlemage's PL
is percent-shaped, not watts (`stability_runtime.rs:356-380`), and a fixed or curve fan
turns a thermal question into a fan question, so the fan must already be Auto.

Non-goals: no voltage offset - negative `gpuVoltOffsetV` writes are Alchemist Sysman routes
(`gpu_apply.rs:180-186`); the separate VF and VRAM stages are documented in
`docs/auto-oc-redesign.md`; no per-game profiles or boot enablement. No
artifact detection: no framebuffer diff, no ECC read. There IS an error counter and a
render-integrity probe (see "Render-integrity probe" below), but a step that "passes" only
proves that the probe's rotating band of the stressed targets read back byte-exactly, that
no new WHEA record appeared, and that no TDR/device-removed event or temperature breach was
observed inside the window - a starting point for the user's own testing, not a guarantee a
game will not crash. The probe reads a 64-row band of its own stress target; it never sees
the user's screen or a video/decode surface, so visually observed corruption is outside
its coverage. The profile name says "verified"; the UI must repeat this limit verbatim,
including the measured coverage (`N checks, X/s`).

## 2. Prerequisites and refusals

Every check runs before the first journal write and before any setter. Refusals use the
existing vocabulary - `ok:false`, `errorCode`, and a full-sentence `message` ending
with the change statement (`apply_gates.rs:13-14`).

| # | Condition | Message |
| --- | --- | --- |
| 1 | Not Battlemage: `pciDeviceId` not `0x0000e2*` and the name fails the B-series pattern (`hardware-icons.ts:109`; native twin required) | "Auto Tuning is available on Intel Arc B-series graphics only. Nothing was changed." |
| 2 | `device.integrated`, `device.mobile`, or `intel_integrated_or_mobile(&device)` (`gpu_devices.rs:87`, `:104`, `game_profile_capabilities.rs:80`) | "Auto Tuning does not run on integrated, mobile or hybrid graphics. Nothing was changed." |
| 3 | `identityAmbiguous` or `deviceKeys.len() > 1` (hybrid or duplicate BDF) | "This GPU could not be identified unambiguously. Nothing was changed." |
| 4 | `controls.gpuFreqOffset !== true`, no `ranges.gpuFreqOffsetMhz`, or `overclockingSupported === false` | "This GPU does not expose a writable frequency offset. Nothing was changed." |
| 5 | `state.fanMode !== 'auto'` (`types.ts:90`, `fan_apply.rs:7`) | "Auto Tuning requires the fan in Auto mode. Set the fan to Auto and try again. Nothing was changed." |
| 6 | On battery (new probe; none exists today) | "Auto Tuning runs on AC power only. Connect the power adapter. Nothing was changed." |
| 7 | Arc Sleep active: `controller().is_running()` (`arc_sleep_controller.rs:345`) or a persisted non-null `arcSleepJournal` (`:391`) | "Arc Sleep is currently changing the frame limiter. Stop Arc Sleep before running Auto Tuning. Nothing was changed." |
| 8 | Stability run in progress: `status(None)` with `state == "running"`; a start attempt answers `ALREADY_ACTIVE` (`stability_runtime.rs:437`) | "A Stability Lab run is already active. Wait for it to finish. Nothing was changed." |
| 9 | Not elevated: `!host_elevated()` (`arc_sleep_system.rs:196`) | "Auto Tuning needs an elevated Arc Power host. Restart Arc Power as administrator. Nothing was changed." |
| 10 | Manual profile active: `activeProfileId`/`activeProfileIds` set (`settings_store.rs:120-146`) or live `gpuFreqOffsetMhz != 0` | "A manual profile is active on this GPU. Deactivate it, or reset to stock, before running Auto Tuning. Nothing was changed." |

Condition 9 refuses rather than using the elevated worker: each launch is a UAC prompt and
the worker owns no journal, so a crash mid-sweep would leave an unrecoverable offset.
Condition 6 has no implementation - nothing in `src-tauri` calls `GetSystemPowerStatus` - so
a new `power::on_ac() -> Option<bool>` is required and `None` refuses. Condition 2 cannot
rely on `caps`: a hybrid laptop enumerates its discrete Arc with `integrated:false`, so the
`deviceKeys` check plus the mobile name fallback are the honest bounds available today.

## 3. Sweep algorithm

Inputs: `deviceKey`, `durationSec` (60-90, default 75), `capMhz` (default 150, capped
by `min(ranges.gpuFreqOffsetMhz.max, AUTO_OC_OFFSET_CAP_MHZ)`).

Battlemage has no `device-limits` row, so `device_limits_of` returns the default shape
(`device_limits.rs:210`, `pure/device-limits.ts`); those defaults clamp W-unit controls only,
which is why PL/TL are never written.

1. **Preflight + journal.** Read `get-capabilities` and `get-current-settings`, run
   section 2, capture `stockPowerLimit`/`stockTempLimit`/`stockFanMode`, journal
   `phase:"applying"`, `targetMhz:0`.
2. **Stock step.** Apply `{gpuFreqOffsetMhz: 0}` and require
   `is_verified_success(perControl.gpuFreqOffsetMhz)`; a refused or unverified stock
   write aborts before the run leaves stock.
3. **Step + apply.** `stepMhz = max(25, ranges.gpuFreqOffsetMhz.step)`; the target is
   previous plus one step, snapped by `clamp_and_snap` semantics (`gpu_apply.rs:196`)
   and refused above the cap. Journal, apply, require `readBackEqual === true`.
4. **Soak.** One run per step: `{deviceKey, cadenceMs: 600, durationSec: window,
   abortTemperatureC: 85}` (`stability_contract.rs:6-10`), so each step has its own
   report, WHEA baseline and aggregates.
5. **Classify** (`classify_stability_run`, `stability_contract.rs:100`): `passed`
   advances; `warning` fails (fresh ratio < 0.8, missing metric, `driverErrorCount > 0`,
   `thresholdBreaches > 0`, WHEA above baseline, `:111`); `aborted` fails;
   `unavailable`/`no-workload`/`cancelled` is inconclusive and restores stock.
6. **Fail.** Step back one increment when the last verified offset is `> 0`, re-apply,
   verify, save the profile; if the first step failed, restore stock and report "no stable
   offset found". The step-back value is not re-soaked: it already passed, and a re-soak
   would present correlated evidence as independent evidence.
7. **Thermal guard, profile.** 85 C aborts even when the run would continue (the runtime's
   own abort is 90 C, `stability_runtime.rs:1141`); the renderer's "hot" band starts at
   83 C (`thermal.ts:16`). On success save the **Auto Tuning** profile with the verified offset
   `{gpuFreqOffsetMhz: n, fanMode: 'auto'}` via `profiles-save` (`profile_write.rs:249`),
   then delete the journal.

Cost: `ceil(cap/25) + 1` steps of one apply plus one 75 s soak; the default cap is 7 steps, about 10
minutes. The sweep is **native, not renderer-driven**: a renderer loop cannot own a durable journal,
survive a window close or WebView2 crash, or avoid racing the native boot apply.

## 4. Durability journal and boot recovery

A new `Sidecar::AutoOc` (`sidecar_file.rs:7-14`) writes `auto-oc-journal.json` beside
`stability.json` through `SidecarFile::transaction` (atomic temp file + fsync + replace,
`sidecar_file.rs:66-90`). One writer, because one sweep runs.

    { "schemaVersion": 1, "runId": "auto-oc-<epoch-ms>", "deviceKey": "...",
      "phase": "applying"|"soaking"|"step-back"|"restoring"|"completed",
      "attempt": 3, "targetMhz": 75, "lastVerifiedMhz": 50, "stockPowerLimit": 100,
      "stockTempLimit": 90, "stockFanMode": "auto", "startedAt": "...", "updatedAt": "...",
      // staged journals only:
      "stage": "pl"|"voltage"|"core", "target": 0,
      "stockVoltOffsetRaw": 0, "stockFreqOffsetMhz": 0 }

Staged journals also carry `stage`, `target` and the raw
`stockVoltOffsetRaw`/`stockFreqOffsetMhz` restore baseline; older journals without them
stay valid. `stockPowerLimit` is the raw control value (percent-shaped on Battlemage),
not derived watts.

Schema **2** adds the VF stage. It requires a `vf` block:
`{pointIndex, pointVoltageV, targetFreqMhz, voltageTrialMv, step, stockCurve,
restoreCurve, verifiedCurve}`. The three curves use `{voltageV, freqMhz}` points,
have equal lengths (2-32), strictly increasing voltage and non-decreasing integer
MHz. V2 stages are `pl`, `vf` and `validate`; the scalar `targetMhz`/
`lastVerifiedMhz` stay 0 on a `vf` record. A v1 journal must not carry `vf`;
both versions reject unknown keys.

**Written before every apply, never after.** The crash window is the setter: a wedged write
can take the process with it. Written first, the record is a claim ("we may have set this")
and recovery's worst case is writing 0 over 0 - idempotent. Written after, a crash inside
the setter leaves no evidence the card is off stock, and the next launch would boot-apply a
profile onto an unknown offset.

Boot behavior (implemented):

- **Native:** the boot-apply owner checks the journal before `host_boot_apply`
  (`main.rs:1630`). A pending journal **skips the saved-profile apply** and publishes
  `BootApplyStatus::PreflightBlocked` with "An Auto-OC sweep journal is pending; the
  saved profile was not applied."; the journal is kept and
  `maintenance_native_boot_ready` is released after the gate.
- **Compatibility:** `src/main/auto-oc-journal.js` is a read-only, fail-closed sidecar
  probe (it never writes or deletes the file). The window-path boot apply (`main.js`)
  and the `--boot-apply` logon mode (`boot-apply-mode.js`) skip their apply while the
  journal is pending or unreadable (`auto-oc-journal-pending`).

Stacking a profile on an unverified offset is the one outcome that must not happen.

Not implemented yet:

- **Automatic stock restore at boot** - no code applies the journal's stock tuple.
  `auto_oc::recovery_action` is policy-only: it compares the live core offset and the
  raw stock PL/voltage/frequency tuple against the journal (staged journals; legacy
  journals fall back to the core-only rule) and returns `Clear`/`RestoreStock`, but
  nothing calls it at boot.
- A recovery-specific `PreflightBlocked` message from an automatic restore - there is no
  automatic restore yet, so the only boot message is the pending-journal skip above.

Detection: the file exists, parses, has `schemaVersion == 1` and `phase != "completed"`.
Unparsable or future-schema content is pending (`AutoOcJournalStore::pending` fails
closed), is never overwritten, and keeps the boot apply blocked; a `completed` record is
only deleted.

## 5. State machine

    idle -> approved -> applying -> soaking -> applying ... -> completed
                         ^            +-> step_back -> completed
                         |            +-> restoring -> completed | aborted
                         +--------------- (next step)

| State | Entered when | Exits |
| --- | --- | --- |
| `idle` | no run, no journal | `approved` on confirm; a journal found at launch keeps the boot gates blocking (no automatic restore yet) |
| `approved` | section 2 passed, user confirmed | `applying` after the journal write; `idle` on cancel |
| `applying` | journal written, setter in flight | `soaking` on verified read-back; `restoring` on refusal or unverified read-back |
| `soaking` | stability run started | `applying` (pass, under cap); `step_back` (fail, last verified > 0); `restoring` (first-step fail, inconclusive, 85 C, cancel, suspend) |
| `step_back` | last verified offset re-applied | `completed` after verified read-back and profile save |
| `restoring` | cancel, thermal abort, inconclusive, shutdown | `completed` when stock verifies; `aborted` when it does not (journal kept) |
| `completed` / `aborted` | terminal | - |

`auto-oc-cancel` sets a flag and never interrupts an in-flight setter: the orchestrator finishes that
write, cancels the stability run (`stability_runtime.rs:667`), restores stock and lands in `aborted` with
`reason: "cancelled by user"`. There is no separate `cancelled` state - one terminal shape keeps the
journal logic single-path. Suspend (`main.rs:1697-1712`, `state == "suspend"`) is a cancel, and resume
does not resume the sweep; a journal that is still pending keeps the boot gates blocking and is not automatically repaired yet.

## 6. Approval model

The live gate is the native `auto-oc-gate` command. It reports `enabled` when the
host is real and elevated; a mock host reports `preview` only. There is no build-kind
or environment-variable request, so a packaged release run as administrator is
live-enabled. The renderer adds the preflight refusals (`auto_oc::preflight` and
`pure/auto-oc.ts`) before starting, and the runner journals before every apply,
verifies every read-back, keeps a bounded step/soak budget and restores stock on
every exit path. The old `AUTO_OC_LIVE_SWEEP_ENABLED = false` marker and the
planned `auto-oc-start` channel it described were removed because the renderer-run
staged sweep is the shipped path.

Per-run confirmation, on top of the waiver gate (`waiver.ts:17`; never auto-accepted), must
state: the GPU name and stable key prefix; start 0, step 25 MHz, cap `<n>` MHz, step count and
duration; the 85 C abort and that stock is restored on abort, cancel or crash; that PL, TL and
fan are unchanged and must stay Auto; that "verified" means no crash, TDR, WHEA or temperature
breach in the window and does not guarantee game stability; and that a crash mid-sweep restores
stock at the next launch.

The live path shipped enabled after the B580 runs recorded in P3 below. A clean staged
run from stock (with the PL and voltage stages exercised rather than already at
target), a forced step-back, a kill during a setter with verified boot recovery and a
cancel remain the outstanding hardware gates; they are open verification items, not
code switches.

## 7. Evidence and telemetry

One record per step: `{step, offsetMhz, requestedAt, appliedAt, readBackMhz, readBackEqual, runId, outcome,
sampleCount, maxTempC, maxPowerW, maxCoreClockMhz, wheaDelta, tdrCount, artifactErrorCount,
artifactChecks, driverErrorCount, thresholdBreaches, deviceRemoved, durationSec, abortReason}`. Live fields come from `status()` (`metrics`, `thresholds`,
`whea`, `driverErrorCount`, `stability_runtime.rs:720-760`); aggregates from the persisted report
(`metricStats.currentTempC.max`, `metricStats.powerW.max`, `stability_contract.rs:199`), read after each run
because `status_of` does not carry `metricStats`.

User-visible: a Tuning panel section with the step table (offset, verdict, max temp, WHEA), the
saved profile, and a link to the per-step Stability Lab reports in Monitoring
(`monitoring.ts:1382`, `:1413`), reusing the existing outcome labels (`stability-outcome.ts`).

**Implemented now:** the native workload checks `ID3D11Device::GetDeviceRemovedReason`
at the top of every submission and after each flush, classifies device-loss HRESULTs, and
exposes `tdrCount`, `artifactErrorCount` and `artifactChecks` on the Stability status and
report; the runtime aborts on a TDR, a render-integrity mismatch, or a submit thread that
stopped or reported errors. The Auto-OC classifier must require `artifactChecks > 0` before
a step can be called verified.

## 8. Test plan

Pure/unit: cap = `min(device max, configured cap)`; step snapping when the driver step is coarser
than 25; refusal when the first step exceeds the cap; step count and duration. Outcome mapping for
all five verdicts, including `warning` with breaches and `aborted` with `gpu-temperature`. Every
transition in section 5, cancel from `applying`/`soaking`/`step_back`, suspend from each, restore
failure landing in `aborted` with the journal kept. Journal: round-trip, unknown or future
`schemaVersion` pending and never overwritten, `completed` record never acted on.

Fake-seam Rust (mirroring the `stability_runtime.rs` seams): apply seam returning verified / refused /
unverified-read-back / panic, asserting the journal is written before the setter and no second
setter runs after a refusal; stability seam returning each verdict, asserting step sequence,
step-back value and saved payload; recovery with offset 25 (one apply of 0, verify, delete), offset
0 (delete, no setter), unverified restore (journal kept, `PreflightBlocked`); boot ordering, with the
boot apply skipped when recovery fails.

Renderer: panel hidden while `enabled:false`; confirmation contains cap, window, 85 C abort and
the "not a guarantee" sentence; a `warning` step is never labelled "passed"; start disabled while
a Stability Lab run is active.

Desktop gates (not provable here): a live B580 sweep including the 85 C abort; a real TDR/device-removed
during a soak and the resulting step-back; a real downgrade (passes the soak, crashes a game); a process
kill during a setter then verified boot recovery; hybrid-laptop and on-battery refusals.

## 9. Implementation checklist

| Concern | Owner | Citation |
| --- | --- | --- |
| Verified write / direct route | `apply_scalars`, shape `Direct` with `{expectedTarget}` | `gpu_apply.rs:141`, `services.rs:3714`, `:3726` |
| FIFO, mutex, soak engine | `run_native_apply_fifo`, `Local\ArcPower-GPU-Apply-v1`, `stability-run-*` | `main.rs:3060`, `apply_lock.rs:8`, `stability_runtime.rs:419` |
| Sidecar durability / WHEA | `Sidecar` atomic replace + fsync, `WheaMonitor` | `sidecar_file.rs:7`, `:66-90`, `stability_whea.rs:36` |

New work:

| Step | File / function |
| --- | --- |
| Battlemage predicates + AC probe | new `backend/auto_oc_platform.rs` (twin of `hardware-icons.ts:109`, consuming `gpu_devices.rs:87`, `:104`) and `backend/power.rs` (`GetSystemPowerStatus`) |
| Journal sidecar + store | `sidecar_file.rs:7` (+`Sidecar::AutoOc`), new `backend/auto_oc_store.rs` |
| Sweep + state machine | new `backend/auto_oc.rs` (`plan`, `classify_step`, `transition`, `run`, `recovery_action` policy-only), plus the optional 85 C request field (`stability_contract.rs:62`, `stability_runtime.rs:1141`) |
| Device-removed signal | `stability_workload.rs:340-400` -> `workloadError`, `driverError` |
| Apply / stability seams | `main.rs:3060` wrapped for `auto_oc::new`; `main.rs:1392`, reports via `stability-latest` |
| Orchestrator / boot / suspend | `Broker` field beside `stability` (`main.rs:210`), dispatch beside `:4462`, pending-journal boot gate at `:1630` before `host_boot_apply` (stock restore not wired), cancel at `:1697-1712` |
| Profile save / renderer | `profile_write.rs:249`; `src/renderer/pages/tuning.ts` beside the freq card (`:1661`, `:1760`); new `components/auto-oc-dialog.ts` |

New IPC channels: `auto-oc-status`, `auto-oc-start`, `auto-oc-cancel`, and the main-window-only push
`auto-oc:status`. Wiring checklist: (1) preload methods beside `preload.cjs:84-88` and the subscription
beside `:261`; (2) regenerate `src-tauri/generated/bridge-contract.json` with
`scripts/build-tauri-frontend.mjs` (it also checks invoke/subscription counts); (3) the contract feeds
`contract_set` (`main.rs:588`) into `permitted` and `roleChannels` (`main.rs:1472`) - add `auto-oc:status` to
`roleEvents` for `main` only, mirroring `main.rs:693-701`; (4) dispatch from `bridge_invoke` after authorization
(`main.rs:4240`) following the `StabilityRuntime::should_handle` pattern (`main.rs:4462`) so mock runs delegate,
returning a snapshot immediately and running the sweep on a named thread like `ThreadSpawner`
(`stability_runtime.rs:54`); (5) no `src/main/*` equivalent is needed because `should_handle` is false in mock mode,
where the panel shows the disabled note.

### Assumptions and open questions

Assumed: the offset is the only Battlemage lever with a verified single-control write; 600 ms cadence
catches a TDR; 75 s reaches thermal steady state at stock PL (unproven). Open: whether 25 MHz is coarse
enough on a card whose driver step is larger; whether late-throttling cards need a confirmation soak
after step-back; how `identityAmbiguous` should behave on a docked hybrid laptop; and whether the offset
survives driver recovery - a TDR may reset it silently, making the recorded `lastVerifiedMhz` a lie.

## VF-curve scan (P2)

`src/renderer/pure/vf-scan.ts` owns the bounded VF plan: point selection
(high voltage first, terminal plateau skipped), integer-MHz targets capped by
the next point in the pre-apply curve/device maximum, the VF-only profile shape
and the restore match. The observed clock is informational. **VF profiles are
curve-only**: the old scalar `gpuVoltOffsetV` +30 mV intent is expressed as a
monotone frequency lift derived from the STOCK curve mapping, and the saved
profile is `{ vfCurve, vfCurveStockReference, powerLimitW, vramFreqOffsetGts,
fanMode }` with no scalar offset. The voltage effect is measured with
`gpuVoltageV` when available, otherwise labelled derived. Auto Tuning curve
writes and the saved profile's apply/activation use a ±50 MHz adoption allowance
for the driver's re-solve (count/order/range still hard-gated); activation
reports `adopted-upward` with the drift, while manual profiles stay strict.
Legacy profiles that already contain a curve plus offsets are applied by the
native bracket (zero offsets → write curve → re-apply the offsets, verifying
both read-backs).
`src/renderer/vf-undervolt-runner.ts` owns the curve-only Undervolt walk
(`k*`, `k*−1`, … max 4) and saves/activates **Auto UV VFCurve**.
`src/renderer/vf-scan-runner.ts` owns the continuous Overclock session:

- capture the live/STOCK curves, PL, fan and OC mode and refuse invalid or
  reference-mismatched curves;
- apply the app's PL ceiling, report the actual read-back as the driver max
  (a clamp is **passed**, not a refusal), and run its 15 s window;
- capture an 8 s STOCK clock baseline, then start exactly one Stability session
  for the scan (`VF_SCAN_BUDGET_SEC + VF_SCAN_FINAL_SOAK_SEC + 120` = 780 s,
  600 ms cadence) and reuse it for every point and the final validation;
- for each selected point, raise the target in at most four bounded steps;
  each VF write is exactly `{ vfCurve, vfCurveBaseline }` and is journaled as
  schema v2 with `pointIndex/targetFreqMhz/voltageTrialMv/step` and the three
  curves;
- a step passes on accepted read-back plus no TDR/artifact/WHEA/threshold and
  <=85 °C; zero samples or zero artifact checks are unproven and no profile is
  saved. The observed clock and stock-baseline delta are recorded but never
  gate a point;
- a no-op/rejected/over-cap point is stepped back to the last verified curve;
  a normalized remap is adopted only when **no point is above the last
  verified curve** (exact/common-origin matches accepted); the failed
  target/live read-back is never adopted. A refused step-back may adopt the
  live curve only when it matches the verified curve; otherwise
  reset-to-default ends the scan honestly without a profile;
- point/validation deltas are measured from that window's cumulative baseline
  (never lifetime totals), and any non-`running` session is an abort;
- the final 60 s validation requires samples, positive artifact checks, no new
  TDR/artifact/WHEA, no 85 °C event, and a whole-curve read-back match;
- every exit restores the captured STOCK curve via reset-to-default (common
  origin tolerance 150 mV), restores PL/scalars and OC mode, clears the journal
  only after both restore checks verify, and saves the **Auto OC VFCurve**
  profile (`auto-oc-vfcurve-<safe key>`, `ocOnBoot:false`,
  `vfCurveStockReference` rather than `vfCurveBaseline`, and the raw PL unit)
  only for a completed validated run. Cancel restores without saving.

### One tuning surface: core offset and VF curve

On this driver the scalar core offset and the VF curve share **one** tuning
surface: writing a non-zero `gpuFreqOffsetMhz` re-solves the whole curve
(live: stock top 3210 MHz -> 3360 MHz at +150 MHz), so the earlier custom curve
is gone. The two modes therefore have opposite preconditions:

- **Core Offset** runs only from the driver STOCK curve. Before any write the
  run compares the live curve with `vfCurveDefault` (frequency+voltage identity
  within the documented 150 mV origin tolerance). A divergence refuses the run
  with `Core Offset needs the stock VF curve — the current curve is custom (top
  3360 MHz vs stock 3210 MHz). Reset the VF curve to stock first.` — no journal,
  no writes, no mode change. An active/applied VF profile with a divergent
  curve is refused the same way, because the comparison is against the live
  curve. An unreadable curve is left to the existing preflight instead of
  blocking GPUs without VF telemetry.
- **VF scan** still requires zero core offsets for every curve write (driver
  constraint); the `offset 0 -> curve -> re-apply offset -> verify` order is
  unchanged.

A core sweep also restores the captured pre-run curve (never
`vfCurveResetToDefault`) on failure/cancel and after a successful activation.
Because the driver re-solves on every offset write, the curve left applied by a
successful core run is the stock curve plus that offset — the same result the
driver itself produces for a scalar offset.

### Render-integrity probe, watchdog and fault injection

- The probe no longer draws a private 16 KiB canary. The stress pass shader writes
  a rotating **64-row band** of the real 3072x3072 targets with an exact pattern
  and alpha 1 (the SRC_ALPHA blend then stores it byte-exactly); every
  `ARTIFACT_CHECK_INTERVAL` submissions the workload copies that band from the
  last-drawn target into a staging texture and compares it byte-for-byte. The
  band and the probed target rotate, so over a run **every stressed target is
  checked** (unit-tested with a small target count).
- Cost: the readback grows from 16 KiB to **3072 x 64 x 4 = 768 KiB** per probe.
  A VRAM window asks for one probe on **every submission** (interval 1); long /
  standalone windows keep one probe per 8 submissions. The probe already drained
  the pipeline with its map; the added cost is the band copy plus the compare.
  A full-target probe was considered for VRAM and rejected: the target is 36 MiB,
  so every submission would add a 36 MiB GPU->CPU readback and compare to a
  memory-bandwidth-bound load, perturbing the window it is meant to measure.
  The persisted report records `probeCoverage` (`checks`, `checksPerSec`,
  `windowSec`) so the effective coverage survives with the run.
- What a pass now means: the stressed surface's band read back byte-exactly,
  samples and artifact checks advanced **inside** the window, WHEA was readable
  and clean, no TDR/device-removed event occurred, no thermal breach was seen,
  and (for VRAM) the memory clock moved by at least half a step with a complete
  allocation. It still cannot prove that an arbitrary rendered frame has no
  visual corruption; only the deliberate fault injection can prove the detection
  chain end to end.
- Watchdogs: the submit thread bounds consecutive `Busy` returns (**5 s**) and
  records `workloadHangs`, which aborts with the distinct reason
  `workload-hung` (never `tdr`). The runtime also aborts with
  `artifact-progress` when the probe counter does not advance for more than
  five samples.
- WebView2 process faults (`gpu-process-exited`, `render-process-unresponsive`)
  are recorded on the active run as `renderFaults` (`kind`, `at`, `runId`) and
  finish it as `driver-fault`; the Auto-OC runner fails that row and steps the
  axis back even when the workload counters stayed clean. With no active run
  the event is only a host notice.
- Debug-only fault injection: `ARC_STABILITY_FAULT_INJECT=1` flips one expected
  band byte so the whole chain (workload -> counters -> status -> abort -> UI)
  can be exercised. The env read is compiled out of release builds; a release
  binary must not contain the variable name.

The compact Auto Tuning modal has a **Core offset | VF curve** segmented
control. VF mode shows the VF preflight, the PL/Stock baseline/VF/validation
plan and the Point/Observed-Δ/Target/Result/°C/Health table (plus PL and
Validation rows). The mock preview reads the fixture curves and simulates the
table with no writes; the
header keeps the PREVIEW badge. In a live-enabled elevated build the VF button
requires `VF_LIVE_SCAN_ENABLED`, the native gate (`staged-pl-voltage-core+vf-curve`)
and the strict preflight; the preview path remains write-free.

## P3 live VF scans (2026-12-01)

Both hosts ran elevated (with the then-required `ARC_POWER_AUTO_OC_LIVE=1`
build request, since removed), the `staged-pl-voltage-core+vf-curve` gate
enabled and `preview:false`. Preflight
was stock mode, zero core offsets, fan Auto, no active profile, and STOCK==LIVE
(10-point table, 1020-3210 MHz).

**First run (strict-clock pass/fail).** The PL stage applied the then-reported
247.4 W (raw 114) and passed its 15 s window. Point #8 (1095 mV), target
3120 MHz, observed a 2833 MHz maximum; the 50 MHz clock gate marked it failed.
The absolute restore setter returned `invalid-argument` and the immediate
read-back missed the then-strict 2 mV verdict (now 150 mV). A later read showed STOCK frequencies
and relative shape with a **+75 mV common origin shift**. PL raw 100, offsets
0, mode stock; journal cleared after independent shape/relative verification.
No profile was saved.

**Second run (fixed informational clock + max-PL attempt).** The VF plan asked
for the app's device-limits ceiling **315 W** with the driver fallback
247.4 W. The driver read back **247.38 W**; the PL row stayed **held** and
reported the actual ceiling. The 8 s stock baseline was **2850 MHz / 55 °C**.
Point #8 (1095 mV), target 3120 MHz, passed cleanly at **2833 MHz (−17 vs
baseline), 58 °C**; the observed clock was informational and did not fail the
point. Point #7 (1041 mV), target 3050 MHz, observed **2850 MHz (+0), 62 °C**,
then the step-back write did not read back the last verified curve (driver
remap) and was restore-fatal. Points #6/#5 and validation were not reached; no
profile was saved.

The final reset-to-default restore verified the STOCK frequencies and relative
shape with a **−7 mV** common origin shift, PL raw 100, offsets 0, OC mode
stock, journal null. The remaining live edge was the **step-back remap**.

**Third run (remap adoption + clamp reporting).** The PL request 315 W read
back **247.38 W**; the row is **passed** as "PL max 247.38 W (driver clamp;
requested 315 W)". The stock baseline was **2850 MHz / 56 °C**. All selected
points and the validation passed, with observed clocks informational only:

| Row | Target | Observed | Delta | Temp | Result |
| --- | --- | --- | --- | --- | --- |
| Point #8 (1095 mV) | 3120 MHz | 2833 MHz | −17 | 58 °C | Passed |
| Point #7 (1041 mV) | 3050 MHz | 2850 MHz | +0 | 62 °C | Passed |
| Point #6 (991 mV) | 2950 MHz | 2950 MHz | +100 | 64 °C | Passed |
| Point #5 (945 mV) | 2820 MHz | 2950 MHz | +100 | 65 °C | Passed |
| Validation | 3220 MHz | 2950 MHz | +100 | 66 °C | Passed |

The over-cap step read-backs were driver remaps; the step-back adopted the
normalized/valid read-back, updated the verified curve and continued. The final
reset-to-default restored the STOCK frequencies/relative shape with a **+75 mV**
common origin shift, PL raw 100, offsets 0, OC mode stock, journal null.

An **Auto Tuning** profile was saved:
`auto-tuning-pci-0x00008086-0x0000e20b-3-0.0-vf`, name **Auto Tuning**,
`vfCurve` [1020, 1730, 2090, 2440, 2820, 2950, 3050, 3130, 3220, 3220],
`vfCurveStockReference` the captured STOCK, raw `powerLimitW` 114, fan Auto,
`ocOnBoot:false`, device key/name set. The Point #8 3120 MHz target was
driver-remapped to **3130 MHz** in the saved curve; the observed 2833 MHz clock
is informational and the point is not failed on that difference.

The clock behavior is now purely observational: a target/observed difference
never fails, holds, or stops a point. The PL row reports the requested target
and the actual read-back; the driver's reported/reachable PL ceiling on this
B580 is **247.38 W (raw 114)**.

### Final review hardening (no live writes yet)

- A step-back response read-back is adopted only when it matches the verified
  curve or a **normalized remap has no point above the last verified curve**
  (exact/common-origin matches accepted); the failed target/live read-back is
  never adopted. A refused/no-op step-back may adopt live only when it matches
  the verified curve. Reset-to-default is the last resort and ends honestly
  without a profile.
- Every stock-baseline, point and validation window requires positive
  `sampleCount` and a positive artifact-check delta in addition to no
  TDR/artifact/WHEA/threshold and <=85 °C. Zero samples/checks mean no profile.
- The PL row shows the **applied** read-back (247.38 W), with the requested
  315 W in the detail; the clamp is a passed driver max.
- Native profile activation and recovery accept the documented 150 mV common
  origin while keeping frequencies and relative shape exact.
- The UI copy now says the pass is the accepted read-back plus no new event;
  the observed clock is informational, and the live button uses the
  apply/stress-test tooltip.

The live table above was produced before this final proof/sample hardening; a
bounded live re-check will verify the stricter path. No live writes were made
in this hardening task.

## First hardware validation (2026-11-30)

Host: Intel Arc B580, driver 32.0.101.9175, desktop (AC), elevated debug host.
The developer driver (`scripts/auto-oc-live-sweep.mjs`, journaled, CDP-driven)
ran the pass path: stock verify, then +25 / +50 / +75 / +100 / +125 / +150 MHz,
each with the real Stability Lab workload for 75 s.

All six steps passed with zero threshold breaches and zero WHEA records; the
final +150 MHz run peaked at 63 °C. Stock was restored and read back as 0 MHz,
the journal was cleared, and OC mode returned to stock. The verified profile
"Auto Tuning 150 MHz" was saved with offset 150 MHz, fan Auto,
PL 100 W, TL 100 °C and `ocOnBoot` off. The user's active profile mapping was
cleared for the run; the saved profile contents were not modified.

Not yet exercised live: a forced step-back (no step failed), a kill during an
in-flight setter, cancel at each phase, and boot recovery from a pending
journal. There is no native orchestrator; the renderer-run sweep is the only
live path. The Auto Tuning entry is visible in every build kind (release
included), and the live gate is enabled when the app is elevated.


## Live re-validation (2026-12-01/02, adopted VF + Core Offset)

Host: Intel Arc B580, elevated debug host (with the then-required
`ARC_POWER_AUTO_OC_LIVE=1` build request, since removed) on
`staged-pl-voltage-core+vf-curve` with `preview:false`, driven through the real
Auto Tuning modal over CDP.

### VF Overclock pass (successful, adopted)

- Start: stock curve (top 3210 MHz), PL raw 100, offsets 0, OC mode stock, no
  active profile.
- PL stage asked for the device ceiling and read back **247.4 W (raw 114)**;
  voltage stage applied **+30 mV**.
- All four points were adopted; the final curve top was **3240 MHz**
  (`vfCurve` 1020/1730/2090/2450/2950/2990/3080/3200/3240/3240).
- Final validation: **60 samples / 51 artifact checks**, passed.
- VRAM: 7 x 10 MHz steps (2435..2445, the 2450 target is not a whole step from
  2445) plus the **combined 60 s validation** at **2445 MHz (60 samples / 49 checks)**.
- Applied tuple: adopted curve, `gpuVoltOffsetV` +30 mV, PL **247.4 W**,
  VRAM 2445 MHz, OC mode advanced, profile
  `auto-tuning-pci-0x00008086-0x0000e20b-3-0.0-vf` active; journal null.

### Core Offset pass (successful, +150 MHz)

- Start: **stock curve** (the previous failed core run had reset it), +30 mV,
  PL 247.4 W, VRAM 2445 MHz, OC mode stock, no active profile, journal null.
- PL and voltage stages were skipped by the plan (already at max / +30 mV);
  VRAM was skipped as already at the 2450 MHz target (2445 is within half a
  step).
- The whole ramp ran in **one continuous Stability session** - the per-step
  `start`/`stop` collision (`A Stability Lab run is already active` at step 2)
  is gone.
- Steps: +25/+50/+75/+100/+125/+150 MHz, each a **20 s** window, all passed at
  60/63/67/67/68/68 °C.
- Final validation: **+150 MHz, 60 s, 40 artifact checks**, passed at 62 °C; no
  step-down re-test was needed.
- Applied: core **+150 MHz**, voltage +30 mV, PL 247.4 W, VRAM 2445 MHz, OC
  mode advanced, profile
  `auto-tuning-pci-0x00008086-0x0000e20b-3-0.0-150mhz` active; journal null.
- The live curve after the run is the stock shape re-solved with the offset
  (top **3360 MHz**), which is why the core sweep now requires the stock curve.
