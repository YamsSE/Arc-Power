# Auto Tuning for Battlemage / B-series

> 2026-12-10: Corrected the staged constants to the shipped code (core 175 MHz, VRAM 25 MHz to 2500 MHz) and labelled the removed VF Overclock scan details as historical.
> 2026-12-16: The native-orchestrator sections (75 s soak, 150 MHz cap, planned IPC channels) are historical. The live path is the renderer sweep; `src-tauri/src/backend/auto_oc.rs` is a dormant planning/parity layer.

Status: the renderer-run staged sweep is the core live path; the pure VF
planner and the continuous-session Undervolt runner are implemented, while the
VF Overclock mode was removed on 2026-12-08. VF live follows the same native
gate; a mock host stays write-free.
`src-tauri/src/backend/auto_oc.rs` implements the ten preflight refusals, the
bounded step plan, the journal validation and the sweep state machine, with unit
tests; there is no native orchestrator, so the renderer-run
sweep is the only live path. The renderer surface is the Tuning Controls
header's Auto Tuning entry point, which opens the `auto-oc-modal.ts` dialog:
preflight, the staged PL/voltage/core plan, per-step progress and the saved
**Auto OC** profile. It renders in every build kind - release, debug and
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

The entry IS model-gated (2026-12-09): Auto Tuning is offered only on **Intel
Arc B570 and B580**. `autoTuningModelOf(name, metadata)` (same module)
resolves the model from the adapter name after the legal tokens are stripped
(`Intel(R) Arc(TM) B580 Graphics` -> `B580`), with the verified B580 PCI id
`0xE20B` as the fallback when the name is generic. Every other family -
Alchemist, Arc Pro B50 (`0xE275`), a future B7xx - hides the button and
renders `AUTO_TUNING_UNSUPPORTED_NOTE` in its place ("Auto Tuning is available
on Intel Arc B570 and B580 graphics only."), so it is explained, never
silently missing. The modal's preflight repeats the gate
(`unsupported-model`) and the Profiles page's "Re-run Auto Tuning" toast
action is only offered on those two models. An unresolved adapter (no name or
caps yet) shows neither. A B570 is recognized by name only: no B570 PCI
device id is recorded anywhere in this tree.

The stress-test opt-in on the Tuning page ("Run stress test after apply") is
NOT model-gated - it stays available for every GPU family.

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
| 1b | Battlemage, but not B570/B580 (`autoTuningModelOf` in `pure/auto-oc-gate.ts` resolves null: Arc Pro B50, a future B7xx) | Renderer preflight: "Auto Tuning is available on Intel Arc B570 and B580 graphics only." |
| 2 | `device.integrated`, `device.mobile`, or `intel_integrated_or_mobile(&device)` (`gpu_devices.rs:87`, `:104`, `game_profile_capabilities.rs:80`) | "Auto Tuning does not run on integrated, mobile or hybrid graphics. Nothing was changed." |
| 3 | `identityAmbiguous` or `deviceKeys.len() > 1` (hybrid or duplicate BDF) | "This GPU could not be identified unambiguously. Nothing was changed." |
| 4 | `controls.gpuFreqOffset !== true`, no `ranges.gpuFreqOffsetMhz`, or `overclockingSupported === false` | "This GPU does not expose a writable frequency offset. Nothing was changed." |
| 5 | `state.fanMode !== 'auto'` (`types.ts:90`, `fan_apply.rs:7`) | "Auto Tuning requires the fan in Auto mode. Set the fan to Auto and try again. Nothing was changed." |
| 6 | On battery (new probe; none exists today) | "Auto Tuning runs on AC power only. Connect the power adapter. Nothing was changed." |
| 7 | Arc Sleep active/recovering: ANY Idle or Adaptive policy enabled (persisted `arcSleep.idleEnabled`/`adaptiveEnabled`, or live snapshot `policy`/`status` idle/adaptive, even when released), a persisted non-null `arcSleepJournal`, or snapshot status `recovery-pending`/`external-change` (`autoOcArcSleepGate` in `pure/auto-oc.ts`); controller `error` status is a separate refusal | Renderer gate: "Stop Arc Sleep first." (VF: "Stop Arc Sleep before the VF scan."); error: "Arc Sleep reported an error. Resolve it on the Arc Sleep page before running Auto Tuning." |
| 8 | Stability run in progress: `status(None)` with `state == "running"`; a start attempt answers `ALREADY_ACTIVE` (`stability_runtime.rs:437`) | "A Stability Lab run is already active. Wait for it to finish. Nothing was changed." |
| 9 | Not elevated: `!host_elevated()` (`arc_sleep_system.rs:196`) | "Auto Tuning needs an elevated Arc Power host. Restart Arc Power as administrator. Nothing was changed." |
| 10 | Manual profile active: `activeProfileId`/`activeProfileIds` set (`settings_store.rs:120-146`) or live `gpuFreqOffsetMhz != 0` | "A manual profile is active on this GPU. Deactivate it, or reset to stock, before running Auto Tuning. Nothing was changed." |

Condition 9 refuses rather than using the elevated worker: each launch is a UAC prompt and
the worker owns no journal, so a crash mid-sweep would leave an unrecoverable offset.
Condition 6 has no implementation - nothing in `src-tauri` calls `GetSystemPowerStatus` - so
a new `power::on_ac() -> Option<bool>` is required and `None` refuses. Condition 2 cannot
rely on `caps`: a hybrid laptop enumerates its discrete Arc with `integrated:false`, so the
`deviceKeys` check plus the mobile name fallback are the honest bounds available today.

Condition 7 is the renderer's single `autoOcArcSleepGate` (`pure/auto-oc.ts`):
any enabled Idle or Adaptive policy (persisted or live, even while the
controller has released the cap), a persisted `arcSleepJournal`, or snapshot
status `recovery-pending`/`external-change` blocks Auto Tuning. A snapshot
status of `error` is a separate `arc-sleep-error` refusal rather than an
unknown/missing read; the isolated native mock reports Arc Sleep disabled with
the full snapshot shape.

### Shared VF preflight (Overclock and Undervolt)

The renderer admission for BOTH tabs evaluates the same fourteen predicates from
one function (`evaluateAutoOcSharedPreflight` in `pure/auto-oc.ts`), so the
checklist, the summary, the initial admission and the post-consent fresh
admission cannot disagree. Rows, in order: B-series GPU; Discrete GPU; VF curve
(writable VF control explicitly supported); Curve range (finite bounds, ordered
min/max, finite `maxPoints >= 2`); STOCK curve; Live curve; Curve reference
(both tables valid and `matchesVfCurveReference(stock, live)`); Zero core
offsets (BOTH frequency and voltage read as zero); Fan Auto; No active profile;
Arc Sleep clear (no enabled Idle/Adaptive policy, journal, recovery/external-change
or error); Stability test idle; Elevated host; Live gate.

The B570/B580 model restriction stays an additional blocker: B-series alone is
not enough.

After consent, both modes require fresh successful state, capabilities, gate,
profile, Arc Sleep, Stability, health and journal reads before proceeding.
A rejected required read never falls back to cached state. A null Stability
status or journal denotes no active run or pending journal, respectively.
Overclock also rechecks the later settings read before mode promotion. A VF
retest may exempt only a valid reference mismatch; all other shared predicates
are still evaluated and enforced.

After the waiver and any mode promotion, Overclock reads the complete required
input set again and rechecks identity, recovery and admission using the exact
state and capabilities that become the plan and baseline. A failed read or
refusal stops before the sweep journal or controls. If this attempt promoted
the mode, its existing pre-run cleanup attempts to restore the captured mode;
a failed restore is not a verified restoration.

The isolated native mock explicitly reports Arc Sleep disabled and no active
Stability run; those mock-only fixtures are not live-host safety evidence.

State semantics: Ready means the predicate is known to pass. Not ready is a
known failure. Unknown means a required read or gate was unavailable - it blocks
and is never green. Skipped is only for a genuinely inapplicable optional Power
limit/Voltage stage or the existing preview-only exemptions (Fan Auto, Elevated
host, Live gate). A failed shared predicate on a live run is never Skipped.

Accepted compatibility consequences (literal copy, enforced identically):

- Overclock now blocks on GPUs without writable VF support, a valid VF range,
  or valid non-divergent VF telemetry.
- Both core offsets must be readable and zero; an unreadable offset is never
  treated as zero.
- The stricter `matchesVfCurveReference` check can reject a curve the old
  Overclock divergence check (`vfRestoreMatches`, 150 mV origin tolerance)
  allowed.

The checklist is a renderer gate only: native hardware and write safeguards
(apply verification, journal/recovery admission, the write fence) remain
authoritative. The one retest exception is the VF retest: it may run with its
verified custom curve live, but it never bypasses invalid or missing curve
data and never another refusal; a fresh (non-retest) divergent curve blocks.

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
   83 C (`thermal.ts:16`). On success save the **Auto OC** profile with the verified offset
   `{gpuFreqOffsetMhz: n, fanMode: 'auto'}` via `profiles-save` (`profile_write.rs:249`),
   then delete the journal.

Cost: `ceil(cap/25) + 1` steps of one apply plus one 75 s soak; the default cap is 7 steps, about 10
minutes. **Historical design:** the native-orchestrator sweep described in this section is superseded.
The shipped sweep is renderer-run (`src/renderer/auto-oc-runner.ts`): the core ramp caps at 175 MHz
(`pure/auto-oc.ts:25`), PL and voltage get 5 s windows and the core stage a 60 s final validation
(`:28-35`), and VRAM walks to 2500 MHz in 25 MHz steps with an 8 s window and a 3 s settle
(`:52-55`). `src-tauri/src/backend/auto_oc.rs` is a DORMANT planning/parity layer: its
`OFFSET_CAP_MHZ` 150 and `SOAK_WINDOW_SEC` 75 are not the live plan, and only its journal/recovery
helpers are used.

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
MHz. V2 stages are `pl`, `vf`, `validate`, `vram` and `manual`; the scalar
`targetMhz`/`lastVerifiedMhz` stay 0 on a `vf` record. A v1 journal must not
carry `vf`; both versions reject unknown keys.

Schema **2** also carries the Stability Lab's revert lease. A `stage:"manual"`
record needs no `vf` block and must not carry one; it may carry
`stockVfCurve` (validated like the other curves) so a later LKG restore can
return a curve without pretending to be a VF sweep. A manual record rejects
`stockTempLimit`/`stockFanMode` because B1 recovery cannot compare them.
Manual leases are host-owned: the generic journal write rejects a manual
record, only the lease API creates it, and completion requires the unchanged
`applying` phase. `recovery_action` compares every present stock field against
the live tuple for a manual record, and `journal_restore_settings` falls back
to `stockVfCurve` when `vf` is absent. A zero/None stock lease is verified
against the full supported default set at boot, not just the zero core offset.
See `docs/tuning-safety-model.md`.

**Written before every apply, never after.** The crash window is the setter: a wedged write
can take the process with it. Written first, the record is a claim ("we may have set this")
and recovery's worst case is writing 0 over 0 - idempotent. Written after, a crash inside
the setter leaves no evidence the card is off stock, and the next launch would boot-apply a
profile onto an unknown offset.

Boot behavior (implemented):

- **Native:** before `host_boot_apply`, the boot worker runs journal recovery
  under its admission (`recover_auto_oc_journal_bounded` ->
  `reconcile_pending_journal_checked`). The recovery reads the live tuple
  through `BrokerHardware`, restores the recorded pre-sweep patch - or the
  driver's whole-device stock reset when the record is a zero/None manual
  lease - and clears the journal only after the read-back proves the tuple is
  back. The restore is bound to the record's canonical physical identity and
  decided by the driver's own defaults (`RecoveryWitness`), never by a
  successful write. Only a record that is STILL pending afterwards
  (unreadable, restore failed, a write still in flight, or the bounded wait
  timed out) **skips the saved-profile apply** and publishes
  `BootApplyStatus::PreflightBlocked` with "An Auto-OC sweep journal is
  pending; the saved profile was not applied."; `maintenance_native_boot_ready`
  is released after the gate either way.
- VF restore read-back uses the same normalized proof at the curve write and
  final tuple check: exact point frequencies, a common voltage-origin shift of
  at most 150 mV and at most 1 mV residual. A mismatching or failed read gets
  up to three bounded attempts without repeating the write; failure keeps the
  journal. This does not enable interrupted-run retests: native retest
  admission remains unavailable as specified by `docs/adr/0001-vram-recovery-authority.md`.
- **Compatibility:** `src/main/auto-oc-journal.js` is a read-only, fail-closed sidecar
  probe (it never writes or deletes the file). The window-path boot apply (`main.js`)
  and the `--boot-apply` logon mode (`boot-apply-mode.js`) skip their apply while the
  journal is pending or unreadable (`auto-oc-journal-pending`).

Stacking a profile on an unverified offset is the one outcome that must not happen.

Recovery (implemented):

- **Automatic stock restore at boot.** The boot gate reconciles the pending
  record before anything else, so `auto_oc::recovery_action` is no longer
  policy-only: a host executor applies it. A sweep record restores the tuple
  it recorded (the pre-sweep scalars plus its curve) with one
  `apply-settings` call that carries `expectedTarget`, then re-reads and
  clears. A manual `stage:"manual"` zero/None lease is a whole-device stock
  reset: `restore_stock` proves the driver's defaults, resets (or patches when
  the driver exports no reset), and proves the read-back again.
- **One owner.** Boot, shutdown, close-failure, a WebView fault and the
  interactive `reset-to-defaults` all take the same admission as a Stability
  run (`NativeRecovery::admit` -> `RecoverySession`). A refused admission is
  logged and the action is skipped; nothing touches the journal or the GPU
  under another owner's gate. Boot admits before IPC is exposed.
- **Who may consume what.** Boot recovery and a clean shutdown may consume a
  `stage:"manual"` lease; WebView recovery and the interactive reset restore
  sweep records and leave a manual lease for whichever owner can still act on
  it, because the Stability finalizer owns it while the process is alive.
  Recovery reconciles only the exact record it inspected, so a sweep replaced
  by a newly claimed lease is refused rather than consumed.
- **Identity and proof.** The record's durable alias resolves to one canonical
  physical target; the ordinal is a write hint only and a moved or mismatched
  adapter fails closed. The stock verdict comes from the driver's RAW defaults
  (`RecoveryWitness`), so a supported-but-unreadable control is `Unprovable`
  (never `Stock`), and an unverifiable restore keeps the journal and keeps the
  boot apply blocked.
- **Interactive reset.** `reset-to-defaults` drives the SAME `restore_stock`
  flow and fails closed: a refused admission reports busy without writing, and
  an `Unprovable` read-back is an error, not a silent success. A core
  frequency offset that is not absolutely 0 MHz is patched once and re-read,
  and a residual offset fails the reset.

**Manual Tuning-page apply (B2 host).** A supervised manual `apply-settings`
(`stressTest: true` on the options object) is not a sweep, but its setter has
the same crash window. Before the native setter runs, `bridge_invoke` claims a
schema-2 `stage:"manual"`, `phase:"applying"` lease with the zero/None stock
tuple for the target device (one identity-bound read plus one atomic journal
write). An ordinary apply-only write (`stressTest` absent or false) claims NO
lease: it cannot block Auto Tuning or cause a boot restore. Profile applies, a
pending record, an unreadable tuple and a mock host are skipped and logged; the
setter still runs. The claim goes through `write_manual_lease`, so a pending
sweep or another manual lease is never overwritten. A Stability run started
with `validation` that classifies `passed` calls
`clear_lease_on_validation_pass(deviceKey)`, which completes the lease only for
the matching canonical device. When the validation fails, the revert finalizer
adopts that pending lease for the same device and zero/None stock target (one
store transaction, no clear-then-write window) instead of refusing it, so the
supervised revert still runs. Both `stock` and `restore-lkg` targets adopt:
the LKG revert writes the session tuple and completes the adopted record, and
the device match is canonical identity (an alias spelling is the same card).
A different device or a tuple-bearing manual lease is refused. If a sweep
still finds a stale same-device manual-apply lease at its first `pl` or
`vf` record, it resolves it through the recovery owner first (verified stock
restore, lease completed), rewrites the sweep's crash-restore target to that
stock tuple, then writes the sweep journal; a failed resolution keeps the
lease and fails the sweep loudly. A lease no pass cleared is restored by the
next clean shutdown (a clean shutdown may now consume a manual lease) or by
boot recovery.

Two host-side rules make that handoff trustworthy end to end. **Verdict
transport:** the run's terminal status publishes the CLASSIFIED outcome
(`passed|warning|no-workload|unavailable|aborted|cancelled`) in `outcome`
while `state` keeps the raw lifecycle value (`completed|aborted`), so the push
event, the retained terminal status and the saved report agree. Before this the
status carried the raw `completed` and the renderer's strict
`outcome === 'passed'` gate never fired, so a supervised pass read as "not
passed / no revert". **Supervised non-pass reverts:** a `validation` run with
an `onAbort` target reverts whenever a pending same-device manual-apply lease
proves the Tuning-page write is still held - including a window that never
sampled (immediate unavailable, a refused workload start, an abort before the
first tick), which the old "wrote or sampled" rule excluded. A pass never
reverts (it records the LKG and completes the lease), `onAbort:'none'` runs
(Auto-OC, Stability Lab) never touch the owner, and a revert that cannot
complete is `revertState:"failed"` with the lease kept for boot/shutdown -
never `"reverted"`.

**Session last-known-good (B3).** A Stability run started with `validation` that
classifies `passed` records the tuple it exercised as the SESSION's
last-known-good tuning (`%APPDATA%\ArcPower\tuning-lkg.json`,
`schemaVersion: 1`, one entry per canonical `deviceKey`, bounded to 8 adapters
by `verifiedAt`). The record is written through the same atomic sidecar
transaction as the journal and is never rewritten when the document is corrupt
or a future schema; a failed read or write is logged and reported as
`lkgError`, never as a run failure. An all-stock tuple is not recorded: stock
is already the fallback end state.

Each entry carries `{runId, sessionId, verifiedAt, outcome:"passed",
coreOffsetMhz, powerLimitRaw, voltOffsetRaw, vramFreqRaw, fanMode, vfCurve}` in
the RAW units `get-current-settings` returns, so a restore is exactly the same
`apply-settings` shape a Tuning-page apply uses. `sessionId` is
`"<wall-ms>-<pid>"`, and a tuple is only offered to the process that verified
it: after a restart `restore-lkg` falls back to stock, because nobody re-read
the card in between.

A failing validation run with `onAbort:"restore-lkg"` then reverts to THAT
tuple instead of the driver defaults, journal-first: a schema-2
`stage:"manual"` lease carrying the tuple (`stockFreqOffsetMhz`,
`stockPowerLimit`, `stockVoltOffsetRaw`, `stockVramFreqOffset`,
`stockVfCurve`) is written first, then at most TWO `apply-settings` writes on
the FIFO - the scalars and fan mode, then the curve alone - and the read-back
must match every recorded value (scalars within the stock tolerance, the curve
within the recovery tolerances) before the lease is cleared. No same-session
LKG, a previous session's record or a corrupt document selects stock instead,
with the reason carried in `revertError` as a note. See
`docs/tuning-safety-model.md`.

**Unclean-shutdown marker.** `session-open.json` is written atomically at
broker start and removed only after shutdown journal recovery and the
apply-worker drain, so the next launch knows whether the previous exit was
clean. Boot attaches `BootApplyReport.recovery` =
`{kind: "tuning-restored"|"sweep-restored"|"none", target, outcome, error?,
unclean}`. No pending record means no restore write: the saved tuning is left
as-is.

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
| `idle` | no run, no journal | `approved` on confirm; a journal found at launch is restored at boot, and only a failed restore keeps the boot gates blocking |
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
does not resume the sweep; a journal that is still pending is restored at the next boot, and only a restore that does not verify keeps the boot gates blocking.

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
| Orchestrator / boot / suspend | `Broker` field beside `stability` (`main.rs:210`) plus the recovery owner (`Broker::recovery`), dispatch beside `:4462`, pending-journal recovery before `host_boot_apply` (restore wired through `BrokerHardware`), cancel at `:1697-1712` |
| Profile save / renderer | `profile_write.rs:249`; `src/renderer/pages/tuning.ts` beside the freq card (`:1661`, `:1760`); new `components/auto-oc-dialog.ts` |

**Historical:** the planned IPC channels below (`auto-oc-status`, `auto-oc-start`, `auto-oc-cancel`, and the main-window-only push `auto-oc:status`) were superseded - the shipped sweep runs in the renderer over the existing `auto-oc-gate` and `auto-oc-journal-*` channels, and none of the planned channels exist. Wiring checklist: (1) preload methods beside `preload.cjs:84-88` and the subscription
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

## VF curve (P2)

`src/renderer/pure/vf-scan.ts` keeps only the helpers shared with the profile
and restore paths: the lift copy, the apply classification, the VF-only profile
shape, the restore write plan, the core-offset curve refusal and the restore
match. VF Overclock's point selection and target planning were removed with the
mode (2026-12-08). The observed clock is informational. **VF profiles are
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
(`k*`, `k*−1`, … max 4) and saves/activates **Auto UV** (legacy
**Auto UV VFCurve** profiles still apply).
**Removed (2026-12-08): VF Overclock.** The per-point curve-lift scan
(`src/renderer/vf-scan-runner.ts`), its scan-planning constants and functions
in `src/renderer/pure/vf-scan.ts`, and `test/vf-scan-plan.test.ts` were
deleted. The modal's VF tab now renders the Undervolt plan, progress and
actions directly, with no mode sub-control. The removal is renderer-only - no
backend, IPC, preload, fixture or schema change - and legacy curve-only Auto
Tuning profiles (`vfCurveAutoTuned:true`) still apply unchanged because the VF
write is generic.

### Removed VF Overclock scan (history)

`src/renderer/vf-scan-runner.ts` owned the continuous Overclock session:

- capture the live/STOCK curves, PL, fan and OC mode and refuse invalid or
  reference-mismatched curves;
- apply the app's PL ceiling, report the actual read-back as the driver max
  (a clamp is **passed**, not a refusal), and run its historical 15 s
  `vf-scan-runner` window (the shipped staged PL window is 5 s);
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
  curve. An unreadable, absent or malformed curve is no longer waved through:
  the shared VF preflight (see section 2) requires valid STOCK and LIVE tables
  and a matching reference, so Overclock blocks on GPUs without VF telemetry
  too. A VF retest is the only exception: it runs with its verified custom
  curve live, but invalid or missing curve data still blocks it.
- **VF curve writes** (Undervolt, like the removed VF scan) still require
  zero core offsets (driver constraint); the `offset 0 -> curve -> re-apply
  offset -> verify` order is unchanged.

A core sweep also restores the captured pre-run curve (never
`vfCurveResetToDefault`) on failure/cancel and after a successful activation.
Because the driver re-solves on every offset write, the curve left applied by a
successful core run is the stock curve plus that offset — the same result the
driver itself produces for a scalar offset.

### Render-integrity probe, watchdog and fault injection

- The probe no longer draws a private 16 KiB canary, and it no longer reads a
  band the previous submission had just written. **Four verification targets**
  are reserved out of every traffic phase (sweep destination and sources,
  copies, clears and the blend rotation all take their modulus from
  `targets - reserved`), so nothing folds their bytes between the write and the
  readback. The stress pass shader writes a rotating **64-row band** with an
  exact pattern and alpha 1 (the SRC_ALPHA blend stores it byte-exactly) using a
  **band-height viewport**, so the write is 768 KiB of stores and not a whole
  3072x3072 pass.
- The readback is **lagged by two submissions** (`PROBE_LAG_SUBMISSIONS`): the
  band the previous submission wrote is still in L2, so a check reads the bands
  from t-2..t-5 instead. At least one full ~40 GiB sweep of DRAM traffic lands
  between write and read, which is thousands of times L2, so a clean band is
  evidence the **DRAM read path** carried the bytes — the failure mode a tuned
  memory clock actually produces. Expected bytes are unchanged: the pattern is
  band-relative (x, band row, 7x+13row), so the same oracle covers every band.
- Cost: one check copies and compares **K = 4 bands = 3 MiB** (four stacked
  3072 x 64 bands) inside **one** blocking `Map`, so the queue is drained once
  per check, not four times. A VRAM window asks for one check on **every
  submission** (interval 1), and so does the Auto Tuning **Undervolt session**
  (its 24 s candidate windows and its 60 s combined validation). The
  "standalone windows keep 8" rationale was wrong on its own terms: the native
  wall-clock bound already caps readbacks at one per `PROBE_MAX_GAP_MS`
  (1500 ms), so an 8-submission countdown saves nothing on a slow workload and
  makes checks SPARSE on a fast one - a 60 s window can then end with so few
  checks that the row has no coverage at all. Auto-OC's PL/voltage/final
  soaks keep the default. A full-target probe was considered for VRAM and rejected: the
  target is 36 MiB, so every submission would add a 36 MiB GPU->CPU readback and
  compare to a memory-bandwidth-bound load, perturbing the window it measures.
  A wrong byte anywhere still raises exactly **one** `artifactErrorCount` and
  stops the workload through the existing abort path.
- The persisted report records `probeCoverage`: `checks`, `checksPerSec`,
  `windowSec`, plus the additive `elapsedSec` (the rate is measured over the
  run's **elapsed** time, so an aborted window reports a real figure instead of
  0.0/s), `mode: "lagged-dram"`, `lagSubmissions`, `bandsPerCheck`,
  `verificationTargets`, and the compute-side pair `computeOracle`
  (`exact-alu` / `not-measured`) and `aluBands` (1 when the oracle ran, 0 when
  it did not). The same residency fields (`workloadProbeMode`,
  `workloadProbeLagSubmissions`, `workloadProbeBandsPerCheck`,
  `workloadProbeVerificationTargets`, `workloadProbeComputeOracle`) ride the
  live workload status, and the run's last measured `vramTempC` is flat next to
  `vramTempSource` on both the status and the report.
- Abort precedence: a submit thread that has **finished** (or a workload whose
  `workloadErrors` grew) aborts the run as `workload-error` and carries its
  own error text, before the progress watchdog can label the same frozen
  counters `workload-stalled` — the stall label only describes "the counters
  stopped", which is a symptom. `workload-stalled` is kept for a live thread
  whose counters froze with no probe in flight past its budget. Evidence found
  only at the stop (tdr > artifact > hang > exit) **upgrades** a watchdog label,
  and a TDR always wins. The report now persists `workloadErrors` and the
  bounded, single-line `workloadError`, so the cause survives offline instead
  of living only on the submit thread's stderr.
- What a pass now means: a lagged band on a verification surface — written by
  the same stress shader, read two submissions later from DRAM — read back byte-exactly,
  **and** the exact-ALU oracle (a 256x64 `R8G8B8A8_UINT` target drawn inside the
  same check by a pure `uint` chain over the pixel id and a per-check seed,
  copied `UINT -> UINT` into its own staging texture and read by a second
  64 KiB `Map`, then compared byte-exactly against the CPU's recomputation) if
  the allocation built it. The integer oracle is what turns an undervolt/compute miscompute into an
  `artifactErrorCount` instead of a silent pass: the old probe only ever proved
  memory-write integrity. Samples and artifact checks advanced **inside** the
  window, WHEA was readable and clean, no TDR/device-removed event occurred, no
  thermal breach was seen, and (for VRAM) the memory clock moved by at least half
  a step with a complete allocation. `probeCoverage.computeOracle` states
  `exact-alu` or `not-measured`; a pass whose report says `not-measured` is
  memory evidence only. It still cannot prove that an arbitrary rendered frame
  has no visual corruption; only the deliberate fault injection can prove the
  detection chain end to end.
- Watchdogs: the submit thread bounds consecutive `Busy` returns (**5 s**) and
  records `workloadHangs`, which aborts with the distinct reason
  `workload-hung` (never `tdr`). The runtime aborts with `workload-stalled`
  when neither `workloadSubmits` nor `artifactChecks` advances for 3 ticks
  (2 below 400 ms). The probe's readback is asynchronous now (ordered copies,
  a polled query, and a map only after it signals), so it no longer freezes
  either counter. The workload still publishes `workloadProbeInFlight` /
  `workloadProbeWaitMs` for the map window, and an outstanding readback that
  outstays its **5 s** budget is marked overdue so the runtime aborts
  `workload-stalled` instead of passing a dead probe silently.
  The probe is also time-bound: it runs when the submission countdown reaches
  zero **or** `PROBE_MAX_GAP_MS` (1500 ms) has passed since the last recorded
  check, so a slow submission rate cannot leave a window with no check.
- WebView2 process faults (`gpu-process-exited`, `render-process-unresponsive`)
  are recorded on the active run as `renderFaults` (`kind`, `at`, `runId`) and
  finish it as `driver-fault`; the Auto-OC runner fails that row and steps the
  axis back even when the workload counters stayed clean. With no active run
  the event is only a host notice.
- Debug-only fault injection: `ARC_STABILITY_FAULT_INJECT=1` flips one expected
  band byte and one expected oracle byte so the whole chain (workload ->
  counters -> status -> abort -> UI) can be exercised on either half of the
  readback. The env read is compiled out of release builds; a release binary
  must not contain the variable name.

**Historical (VF Overclock removed 2026-12-08; the VF tab now offers Undervolt
only).** The compact Auto Tuning modal had an **Overclock | Undervolt**
segmented control (the internal modes were `core` / `vf`; both tabs' run CTA
read **Auto Tuning**, and the mock preview read "Run preview" / "Auto Tuning
preview"). VF mode showed the VF preflight, the PL/Stock baseline/VF/validation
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
247.4 W (raw 114) and passed its historical 15 s `vf-scan-runner` window. Point #8 (1095 mV), target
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

### VF Overclock pass (successful, adopted — historical, mode removed 2026-12-08)

- Start: stock curve (top 3210 MHz), PL raw 100, offsets 0, OC mode stock, no
  active profile.
- PL stage asked for the device ceiling and read back **247.4 W (raw 114)**;
  voltage stage applied **+30 mV**.
- All four points were adopted; the final curve top was **3240 MHz**
  (`vfCurve` 1020/1730/2090/2450/2950/2990/3080/3200/3240/3240).
- Final validation: **60 samples / 51 artifact checks**, passed.
- VRAM: the shipped ladder is **25 MHz steps to 2500 MHz** (3 s settle, 8 s
  window each); this earlier run used the pre-change ladder to **2445 MHz** plus
  the **combined 60 s validation** (60 samples / 49 checks).
- Applied tuple: adopted curve, `gpuVoltOffsetV` +30 mV, PL **247.4 W**,
  VRAM 2445 MHz, OC mode advanced, profile
  `auto-tuning-pci-0x00008086-0x0000e20b-3-0.0-vf` active; journal null.

### Core Offset pass (successful, +150 MHz)

- Start: **stock curve** (the previous failed core run had reset it), +30 mV,
  PL 247.4 W, VRAM 2445 MHz, OC mode stock, no active profile, journal null.
- PL and voltage stages were skipped by the plan (already at max / +30 mV);
  VRAM was skipped under the then-current target (2445 was within half a step).
  The shipped target is 2500 MHz.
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
