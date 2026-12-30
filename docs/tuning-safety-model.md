# Tuning safety model (Stability Lab revert-on-abort)

Status: **B1 implemented** (host revert-on-abort), with the single recovery
owner (B1-REARCH P5): boot, shutdown, WebView-fault, interactive reset and the
run finalizer all take ONE admission. Task A (the TDR validation gate at run
start) is done. B2 (host side) is delivered: the durable manual-apply lease,
the validation-pass clear and the unclean-shutdown marker. **B3 is delivered**:
a passing validation run records the session's last-known-good (LKG) tuple and
`restore-lkg` restores THAT tuple instead of falling back to stock. B4 (the
renderer request path and the UI surfacing) still owes its slice.

## Why this exists

A Stability Lab run is often launched by Auto Tuning after the host has already
written a tuning tuple (core offset, VF curve, VRAM clock, power/voltage
controls). If that run is not a clean validation pass, leaving the tuned tuple
on the card is the worst outcome: the evidence says the card failed, but the
card keeps running the failed settings. The host therefore needs a revert that
is journaled before the write, bounded, performed off the run thread, and
reported honestly - including when it fails.

### Renderer preflight is advisory, never the safeguard

The Auto Tuning modal now evaluates the same fourteen VF predicates for
Overclock and Undervolt (`evaluateAutoOcSharedPreflight` in
`pure/auto-oc.ts`): mandatory VF telemetry (writable control, valid range,
valid STOCK/LIVE tables, matching reference), BOTH core offsets readable and
zero, fan/profile/sleep/stability idle, and the elevated/live gate. Unknown
reads block and are never green. This checklist only decides whether the
renderer offers a start; it does not replace the host's native admission,
apply verification, journal-before-write or the recovery owner's single
admission described below. A VF retest may run with its verified custom curve
live, but never with invalid or missing curve data.

## Request contract (additive)

`stability-run-start` accepts these additive fields:

| Field | Values | Default |
| --- | --- | --- |
| `onAbort` | `"none"`, `"restore-lkg"`, `"reset-default"` | `"none"` |
| `validation` | boolean | `false` |
| `loadProfile` | `"soak"`, `"curve-sweep"`, `"autonomous"` | `"soak"` |

`normalize_stability_request` echoes `onAbort` and `validation` on every normalized request.
Only an **omitted** `onAbort` defaults to `"none"`; an explicit null or any
unknown value is refused with `"stability abort target is invalid"`. It is
never silently downgraded to `"none"`, because that would leave a tuned card
behind a failed validation. A non-boolean `validation` is `false`. The start
reply (status or the immediate-unavailable report) echoes both normalized
values, so a renderer never has to remember or re-derive them.

When `validation` is true the run start assesses the TDR policy
(`invalidate()` then `cached()`) **before** the active slot is taken. A policy
that is unsafe, reboot-pending, unknown, or whose source is absent refuses the
start with `stability-run-start refused: <code>`. No run is created, no GPU
write happens, no report is appended and the active slot is not consumed. A
non-validation start keeps the Task A behaviour (it runs and records the
verdict).

## Load profile and coverage gate

The default `soak` retains the unchanged fixed `TickWork` plan at 100 %
duty for VRAM/thermal evidence. Undervolt opts into `curve-sweep`: its
submission-counted schedule starts at H (3 s for windows under 40 s, 20 s
otherwise), then repeats H → M → L → M. The respective planned submission
periods are 1000/500/225/500 ms (about 2.1 s per cycle); H is the soak plan,
M is 50 % and L is 12.5 %, never zero, retaining at least two frames in flight.
The light phase is intended to move DVFS through the mid-curve; actual response
still needs the live stock validation noted in the migration ledger.

`autonomous` is the segmented profile whose per-segment evidence rides the
report; Auto Tuning starts every window with it (`auto-oc-runner.ts`).

The host publishes `curveCoverage: {profile, applicable, covered, reason,
clockLevels, clockSpreadMhz, samples:{h,m,l}, cycleMs, intensity}`.
Coverage requires `applicable && clockLevels >= 3 && clockSpreadMhz >= 500`.
A `validation:true` curve-sweep with `not-swept`, `no-samples`,
`levels-too-few` or `spread-too-small` becomes `outcome:"aborted"`,
`abortReason:"curve-coverage-unverified"`: an evidence gap, not a hardware
failure. It does not restore stock or abort the tuning session, record an LKG
tuple, or clear the manual lease. Non-validation windows are not aborted by
this gate; the renderer marks them unverified.

`workloadPlanUniqueBytesPerSec` is schedule-weighted
(`workloadPlanIntensity` is about 0.72 for 24 s and 0.79 for 60 s),
keeping the relative unique-byte gate meaningful. The validation power floor
uses the same intensity, clamped to [0.25, 1.0]; absent or NaN defaults to
1.0 so an unweighted host retains the strict floor. Clock-hold noise uses
window means only (`meanNoiseMhz = max(50, |b0-b1|)`), while within-window
`clockRangeMhz` is evidence only: otherwise the sweep's own spread would
mask a lost clock. Baseline, candidate, VRAM, retest and validation windows
all use the same profile, so holds compares like means. Native stability
metrics also publish `gpuVoltageV` and `throttle`; the UI voltage delta uses
measured voltage rather than a stock-table derivation.

## Revert decision

At finish, once, from the final classifier verdict:

- `validation_pass = classified outcome == "passed"`.
- A revert is required when `onAbort != "none"`, the run is not a validation
  pass, and the run wrote or sampled anything: `sampleCount > 0`,
  `tdrCount > 0`, device-lost growth during the run, or a reason in
  `{tdr, whea, gpu-temperature, sysman-reset-required,
  sysman-memory-degraded, driver-fault}`.
- A `curve-coverage-unverified` finish is an evidence gap and does not revert.
- An immediate-unavailable or device-changed finish never reverts: no write was
  performed in that window.
- Target: `reset-default` -> stock; `restore-lkg` -> the session's LKG tuple
  when one exists, otherwise stock (with the owner's explanation carried into
  `revertError` as a decision note). A TDR, device-lost growth, a Sysman reset
  requirement or degraded memory **always** targets stock, because the LKG may
  be the tuple that just failed.

With no tuning-safety owner wired, an opted-in failing run reports
`revertState: "unavailable"` with
`revertError: "no tuning-safety owner in this host"`. It never claims success.

Only the current run's workload is evidence. A run that never started a
workload (an immediate-unavailable/device-changed window) ignores any status
retained by the controller. The no-revert disposition is carried separately
from the reported reason through the tick -> finish handoff, so a device-changed
window that late evidence rewrites to `tdr` still schedules no revert. Sysman
`requiresReset`/`memoryDegraded` flags force stock directly, independently of
the displayed reason.

## Status and report shape (additive, identical on both surfaces)

```
revertState:  "none" | "pending" | "reverted" | "failed" | "unavailable"
reverted:     boolean | null
revertTarget: "stock" | "lkg" | null
revertError:  string | null        // bounded to 240 UTF-16 units
```

A validation pass additionally carries `lkgError: string` (bounded) when the
session LKG could not be recorded; it never changes the verdict or the revert
block.

`status_of` appends the block after `tdrPolicy*`; the saved report carries the
same block. `normalize_stability_report` whitelists the four fields when
`revertState` is present, clamps the enums, accepts only a real boolean for
`reverted`, and bounds the error. A report written before the field set existed
keeps its exact old shape. The stability store round-trips the block, and a
duplicate append for the same `runId` replaces the pending record with the
final one.

## Host failure taxonomy (verdictClass / verdictReasons / segmentSummary)

Every finished Stability run also carries an **additive** failure taxonomy
beside the legacy `outcome`. The legacy outcome vocabulary (`passed`,
`warning`, `no-workload`, `unavailable`, `aborted`, `cancelled`), the revert
decision and the `validation` request flag are unchanged: a class never
rewrites them. A host that predates the taxonomy publishes none of these
fields and every consumer keeps its old behavior exactly (see "Legacy host"
below).

### Classes and precedence

`pass < benign < inconclusive < setting < fatal`

| Class | Meaning | Ladder response |
| --- | --- | --- |
| `fatal` | the run, device or host must stop | abort the sweep and restore |
| `setting` | the value under test is unstable | step the axis back |
| `inconclusive` | no usable evidence; never a pass | stop the ladder, report not verified, restore |
| `benign` | host/measurement condition that does not blame the setting | keep the candidate as a noted pass |
| `pass` | nothing found | pass |

A run's class is the **maximum** of its findings (`pass` when there are
none): fatal outranks setting, setting outranks inconclusive, inconclusive
outranks benign, benign outranks pass. The renderer derives the same maximum
from the declared `verdictClass` plus every reason class, so a reason can
only **raise** the declared class - it never downgrades the host's evidence.

### Condition table (summary)

| Class | Codes |
| --- | --- |
| fatal | `tdr`, `whea`, `driver-fault`, `sysman-reset` |
| setting | `artifact`, `gpu-temperature`, `threshold`, `workload-hung`, `workload-stalled` |
| inconclusive | `workload-error`, `abort-unattributed`, `unavailable`, `no-samples`, `no-workload`, `artifact-checks-zero`, `fresh-ratio-low`, `missing-metrics`, `allocation-incomplete`, `segment-fail`, `segment-inconclusive`, `segment-no-samples`, `segment-no-power`, `segment-no-util`, `segment-idle-mid` |
| benign | `segment-copy-evidence`, `driver-sampler-errors`, `sysman-unreadable`, `segment-idle` |
| pass | no finding |

The vocabulary is fixed and host-independent: a reason is a stable token plus
its class, never host free text. Persistence derives the class from the code
(a stored report cannot carry a class/code mismatch), drops duplicates and
caps the list at eight.

### Additive fields

- `verdictClass`: `"pass" | "benign" | "inconclusive" | "setting" | "fatal"`.
- `verdictReasons`: ordered `[{ code, class }]`, deduped, at most eight.
- `segmentSummary`: `{ mode, verdict, failingGate, segmentIndex }` for the
  first non-pass segment; absent when every segment passed or none was
  recorded.

They appear on the live status, the retained terminal status and the saved
report. A fresh/running status carries none of them. `normalize_stability_report`
keeps a pre-taxonomy report byte-identical, raises a stored class to the
maximum stored reason class and normalizes an unrecognized stored class to
`inconclusive`, so a persisted `pass` can never hide a fatal reason.
`segmentSummary` strings are bounded and its index must be a non-negative
integer.

### Ladder rules (Auto Tuning)

- **benign = a noted pass.** The row stays `passed` (with a host note), the
  candidate is kept and validated, and no consecutive failure is counted.
- **setting = step down.** The row fails and the axis steps back; the kept
  tuple is validated again.
- **inconclusive = stop.** The ladder stops at once: no step-down and no
  retry. The row is shown `unverified`, `validated`/`finalValidatedMhz`/
  `keptMessage` are dropped, and the pre-sweep tuple is restored.
- **fatal = abort/restore** the whole sweep.
- **legacy host = no class:** every old rule (including the bounded
  escalation ladder and the single zero-artifact-check retest) applies
  exactly as before.

The taxonomy never upgrades hard counter evidence: a thermal, artifact,
WHEA/TDR or threshold finding keeps its failed verdict whatever the class
says. Below that, a `benign` class excuses measurement-shaped findings, an
`inconclusive` class is `unverified`, and `setting`/`fatal` keep the legacy
evidence mapping.

### Honest terminal states

A run ends in exactly one of three claims:

- **validated** - the tuned tuple survived its 60 s validation
  (`validated: true`, `finalValidatedMhz` reported) and the profile/result is
  offered or applied;
- **failed** - the setting or tuple failed, the run stepped back or restored,
  and the failure is named;
- **not verified** - the taxonomy stopped on an inconclusive window. The phase
  is `failed` (it is not a success), but the message says **Not verified
  (...)**, never "failed" as a verdict on the setting and never "validated".
  A restored tuple is reported with its read-back result.

### Accepted tradeoffs and approval defaults

- WHEA is **fatal**: a hardware error is never blamed on the setting.
- Driver sampler errors are **benign**: they are a host measurement lane.
- An unreadable Sysman lane is **benign**; an AVAILABLE lane that requires a
  device reset or reports degraded memory is **fatal**.
- An incomplete VRAM allocation is **inconclusive**: the workload measured a
  smaller target, so the window is not evidence about the setting.
- A final load collapse is **inconclusive**: the native `not-stressing`
  abort has no named gate and is filed as `abort-unattributed`, so an
  idle-GPU window can never be reported as a pass.
- A slow window (`workload-hung`/`workload-stalled`) is
  **setting-attributable**: the workload stopped retiring work while that
  setting was live.
- A render fault is a host-side condition, never a validated tuning: the
  WebView2 fault is recorded as `driver-fault` run evidence and the row
  fails/steps back.
- **No retry on inconclusive**: the ladder stops; the one bounded
  zero-artifact-check retest is not available to an inconclusive window.
- The native `outcome` stays `warning` (or whatever the legacy classifier
  said) with the class added beside it.
- The combined-session `validation` request flag is unchanged.

A benign copy-engine gap is a **note, not a stability oracle**:
`segment-copy-evidence` says the host could not measure the copy engine, not
that the tuned setting was proven stable. It is displayed on the row and
never turns a window into a pass on its own: the benign downgrade only
applies when the declared class is benign, no reason raised it and no hard
counter is present.

### Verification limits

The taxonomy is verified by fake/fixture evidence only: native contract and
runtime unit fixtures, and renderer tests over a fake bridge API. No live
GPU, driver, WebView2 or Event Log proof has been performed for these
classes; a live pass on real hardware remains an approval gate.

## In-run VRAM fallback (Auto Tuning)

A failed VRAM rung is recovered inside the same run before any post-run
recovery is considered. This is the renderer runner's own fallback, distinct
from the host checkpoint/takeover authority below.

- **Two-zone device-grid ladder.** The planned rungs are the 25 MHz zone
  through 2450 MHz, then the 10 MHz zone 2460-2500 MHz, deduped after the
  device snap. Each rung is snapped DOWN to the min-anchored capability grid
  and capped by `min(2500, range.max)` and by the live value (rungs at or
  below it are dropped). A rung whose native setter snap would move the
  target is dropped and named in `unusableRungs`/`note` - the ladder never
  rounds a target up silently.
- **Read-back is the credit.** A rung counts only when the live memory-clock
  read-back matches the applied value within the read-back tolerance (0.5 MHz,
  tighter when the next rung is closer than 2 MHz) and actually moved the
  clock up by at least half the expected step. A write that is accepted but
  unreadable, or that does not move the clock, is unverified and is not
  credited.
- **Cap at the last verified rung.** The tuple that goes to combined
  validation is the highest rung proved in this run (the pre-sweep value when
  none passed). Soft validation recovery may only step down to rungs already
  proved in this run (`planEscalationLadder`, at most two VRAM rungs); it
  never invents or re-tests an unproven value.
- **Fresh combined validation.** Each candidate - and each step-down - is
  re-applied and read-back verified first, then validated in a FRESH 60 s
  autonomous session. The failed window's evidence is never reused as the
  validation of the kept tuple.
- **Fatal precedence.** TDR/device loss, WHEA (outcome, reason, delta or
  cause), an over-limit temperature, or a session that never started is
  `fatal`: it aborts the sweep and restores. Fatal evidence is never an
  input to the soft ladder. A bare unattributable abort is a named
  infrastructure stop, never relabelled as VRAM instability.

## Seam

The runtime owns the decision; the binary crate owns the GPU write. The backend
crate defines:

```rust
pub enum RevertTarget { Stock, Lkg }
pub struct RevertPlan { run_id, device_key, target, reason }
pub trait TuningSafetyIo: Send + Sync {
    fn write_lease(&self, plan: &RevertPlan) -> Result<(), String>;
    fn apply_revert(&self, plan: &RevertPlan) -> Result<(), String>;
    fn verify_revert(&self, plan: &RevertPlan) -> Result<bool, String>;
    fn clear_lease(&self) -> Result<(), String>;
    fn clear_lease_on_validation_pass(&self, device_key: &str); // default no-op
    fn session_lkg(&self, device_key: &str) -> Option<serde_json::Value>;
    fn lkg_unavailable_note(&self, device_key: &str) -> Option<String>; // default None
    fn record_lkg(&self, device_key: &str, run_id: &str) -> Result<Option<serde_json::Value>, String>;
}
```

`StabilityRuntimeDeps.tuning` is `Option<Box<dyn TuningSafetyIo>>`. The native
owner is `NativeRecovery` in the binary crate
(`src-tauri/src/native_tuning_safety.rs`); see "Recovery owner" below.

## Finalize task (off the run thread)

`finish()` never waits on the write. It sets the pending block, persists the
report, publishes the terminal status, starts the finalize task and clears the
active slot. The task runs the journal-first sequence:

`write_lease -> apply_revert -> verify_revert -> clear_lease`

and updates the run's status, re-publishes the terminal status and re-appends
the SAME run id with the final block. A failure at any step (including an
unverified read-back) sets `revertState: "failed"`, `reverted: false` and the
seam error, and **keeps the lease** - clearing an unverified revert would hide
the evidence the next boot needs. There is no in-process retry. If the final
report append fails after the GPU revert succeeded, the live status keeps
`reverted: true` and carries the persistence failure FIRST in `revertError`
so a long earlier revert diagnostic cannot truncate it away; the message is
truncated at a safe UTF-16 boundary. It never claims the GPU failed.

`RuntimeInner.revert_in_flight` holds the run id while the task is live; the
gate is set before the active slot is cleared and is released by a guard's
`Drop`, so a panic still frees it. A `stability-run-start` while it is set is
refused with `"a tuning revert is still completing"`. A
`stability-run-cancel` that arrives while the report is pending (the run has
already left the active slot) returns the stored report and never starts a
second revert.

`shutdown()` does not wait for a revert. A lease that is still `applying` is
left for the next boot's journal recovery.

## Recovery owner

`NativeRecovery` (binary crate, `src-tauri/src/native_tuning_safety.rs`) is the
one owner of every privileged tuning recovery: boot, shutdown, a WebView fault,
an interactive `reset-to-defaults`, and a finished run's revert. It is the same
handle the runtime holds as its `TuningSafetyIo`, so the runtime's seam and the
host's call sites cannot disagree about who owns the GPU.

### One admission

`NativeRecovery::admit(owner)` takes the runtime's single `RecoveryFlight` gate
(`StabilityRuntime::begin_external_recovery`) and returns a `RecoverySession`
that owns the gate, the `RecoveryOwner` that took it and an admission sequence
number (recorded in `auto-oc.log` with every admit/release/refusal). That gate
is the SAME one `stability-run-start` takes:

- a Stability run can never start inside a recovery, and a recovery can never
  start inside a run;
- two recoveries can never overlap: the second `admit` is refused and names
  the owner that still holds the gate;
- a refused admit is logged and the action is skipped. Shutdown, close-failure
  and the WebView restore still finish (the journal is kept for the next boot);
  `reset-to-defaults` returns the refusal, so the button reads as busy.
  Nothing reads or writes the journal or the GPU under another owner's gate.

Boot recovery is admitted **before** `app.manage`, i.e. before IPC can reach
the tuning channels, and the session is moved into the boot worker. The
journal-recovery worker owns the session (and therefore the gate) for the whole
action, so a timed-out bounded caller no longer releases the gate while the
card may still be written. The session is released only once the decision is
durable: the journal was cleared, or it was kept and its outcome logged.

A run revert is not re-admitted. The runtime takes the flight before it spawns
the finalize task, and `admit(RunRevert)` records that owner and sequence
instead, so `apply_revert` cannot deadlock against its own run's gate.

### Identity

`tuning_recovery::RecoveryTarget` resolves the durable alias (or the ordinal
the interactive button sends) ONCE and carries the canonical physical identity:
`deviceKey`, PCI vendor/device, BDF and LUID. Every hardware step takes that
target; `driver_reset` revalidates it **under** the write gates immediately
before the reset, and every read is bound to
`expected_target()["physicalTarget"]`. The ordinal is a write hint only: a moved
ordinal, an ambiguous alias, or a row whose key no longer matches its PCI fields
fails closed instead of resetting whichever adapter now owns the ordinal.

### Witness

`RecoveryWitness` (crate-private `from_snapshot`) judges the driver's own
`bSupported` properties and RAW `Default` values, never the renderer's
policy-clamped ranges and never "the getter worked". `StockVerdict` is
three-valued: `Stock` only when every exposed control matches, `NotStock` with
the first mismatch, `Unprovable` when a default cannot be read, when no control
could be judged on a device that claims OC support, or when the witness belongs
to another adapter. Restore always ends on a read-back verdict - a successful
write never decides anything - and `Unprovable` is always an error.

### Journal authority

Boot recovery (`RecoveryAuthority::Boot`) and a clean shutdown
(`RecoveryAuthority::Shutdown`) may consume a `stage:"manual"` lease; a run
revert, a WebView fault and the interactive reset leave it for one of those
owners, because the finalizer owns it while the process is alive. Recovery
reconciles only the exact record it inspected: a sweep replaced by a newly
claimed manual lease between the read and the reconcile is refused, not
consumed. A failed restore keeps the journal, so the boot gate stays closed.

### Manual Tuning-page apply (durable lease + clear-on-pass)

A manual `apply-settings` from the Tuning page is not driven by a Stability
run, but a crash inside its setter has the same failure mode as a sweep.
Before the native setter runs, `bridge_invoke` (role `main`, non-mock, a proven
non-profile payload) claims the manual lease through `NativeRecovery` **only
when the renderer opts into the supervised stress test** (`stressTest: true`
on the apply options). An ordinary apply-only write sends no supervisor, so it
writes no lease: nothing can block Auto Tuning or trigger an unwanted restore.

- a `stressTest: true` apply reads the current tuple once, identity-bound. An
  unreadable tuple, a pending sweep/manual record, a profile apply, a mock host
  or an in-flight revert skip the claim and log why; the setter still runs;
- the claim writes the schema-2 `stage:"manual"`, `phase:"applying"` record
  with the zero/None stock tuple through `write_manual_lease`, which is atomic,
  so a pending sweep or another manual lease is never overwritten;
- one read and one journal write per supervised apply.

`finish()` clears the lease on a validated pass: when the request asked for
`validation` and the classified outcome is `passed`, it calls
`TuningSafetyIo::clear_lease_on_validation_pass(device_key)`. `NativeRecovery`
completes the lease ONLY when the run's device matches the lease it holds
(`complete_manual_lease` revalidates run/device/stage), and only once; a pass
for another device and a failing run are no-ops. This is a journal decision on
the finish path, never a GPU write.

When a failed supervised run reverts, the finalizer ADOPTS a pending manual
lease whose CANONICAL device identity matches the plan and whose recorded
target is the zero/None manual-apply shape; the read and the decision are one
store transaction, so there is no clear-then-write window without durable
evidence. Both revert targets adopt: a `stock` revert writes stock, and an
`restore-lkg` revert writes the session's LKG tuple and then completes the
adopted record (scalars, then the curve, as B3 already does). The match is
vendor/device/BDF/LUID identity, not string equality, so a `pnp:`/legacy
`pci:` spelling of the plan's canonical device is the same adapter. A pending
lease for a genuinely different device, a tuple-bearing manual lease and a
sweep record are still refused. Completion still revalidates the adopted
run/device/stage under the store lock.

**Stale manual lease at sweep start (pl + vf).** Because a manual-apply lease
blocks every unrelated journal write, a completed but uncleared lease must
never block Auto Tuning forever. The first sweep record of EITHER sweep kind
(`stage:"pl"` or `stage:"vf"`) is written through `NativeRecovery`, which
resolves a pending SAME-DEVICE zero/None manual-apply lease first: one
recovery admission, the identity-bound `restore_stock` proof, completion of
the adopted record, then the sweep record. The record's pre-sweep restore
tuple is REWRITTEN to the stock tuple the restore just proved (scalars and the
v2 restore curve), so a crash during the sweep restores stock, never the
unverified manual tuning. A resolve failure keeps the lease and fails the
write loudly; a different device, a pending sweep or a tuple-bearing manual
lease is left untouched for the store's existing refusal.

A lease that no validated pass cleared is restored by the next clean shutdown
(`RecoveryAuthority::Shutdown`) or by boot recovery. An unvalidated manual
apply is therefore not persisted across a restart: it is restored to stock. A
crash before either is exactly what the durable record covers.

**A failed revert does not block the next supervised apply.** A revert that was
never verified keeps its lease for boot recovery, and that pending record used
to refuse the next supervised (Stress Test) apply forever with "an Auto-OC
journal is already pending". The Tuning-page claim now SUPERSEDES a pending
SAME-DEVICE `stage:"manual"` record in one atomic write
(`AutoOcJournalStore::supersede_manual_lease`): the incoming zero/None stock
lease replaces it, so the durable evidence never disappears (there is no
clear-then-write window), and a crash mid-write still restores the safe stock
end state. The write fence refuses while a revert is still writing, and a
pending sweep or another adapter is refused outright, so a crash-recovery
target is never replaced under its owner.

### Tuning VF normalization (Bounded-only UI)

The Tuning VF card shows one static Bounded note and no Strict or Adaptive
control. Every manual VF apply on that page composes bounded and omits both
`vfCurveStrictNormalization` and `vfCurveAdaptiveNormalization`. Those backend
and helper flags remain exported, but they are dormant and unreachable from
this UI. Profile activation still sends loaded settings unchanged; this does
not claim every apply or load path strips both flags.

### Session last-known-good (LKG) store (B3)

A supervised apply is only trusted after a validation run classified
`passed`, so the pass records the tuple that run exercised. The store is a
fixed sidecar, `%APPDATA%\ArcPower\tuning-lkg.json`, written through
`SidecarFile::transaction` (atomic temp file + fsync +
`store_file::atomic_replace`) and read only by the host:

    { "schemaVersion": 1,
      "devices": { "<canonical deviceKey>": {
        "runId": "stability-<id>", "sessionId": "<wall-ms>-<pid>",
        "verifiedAt": "2026-12-08T00:00:00.000Z", "outcome": "passed",
        "coreOffsetMhz": 150, "powerLimitRaw": 115, "voltOffsetRaw": -0.05,
        "vramFreqRaw": 0, "fanMode": "auto", "vfCurve": null } } }

- **One entry per adapter.** A record replaces that adapter's entry
  (`devices[deviceKey]`) and the document is bounded to **8 adapters**,
  evicting the least recently verified `verifiedAt` first. The entry being
  written is never the eviction victim. `deny_unknown_fields` and an exact
  `schemaVersion: 1` check mean a future or hand-edited document is refused.
- **Session scope.** `sessionId` is
  `format!("{wall_ms}-{process::id}")` from `SystemTdrClock`, computed once
  per process. `session_lkg` returns a tuple **only** when the record's
  `sessionId` is the current session's: a tuple that survived a restart is not
  evidence that the card is still running it, so it is never offered as a
  restore target.
- **Raw units.** Every value is the RAW control reading
  `services::recovery_state_for_target` returns (`map_state`), which is
  exactly the shape `apply-settings` consumes - no unit conversion and no
  second interpretation of the card.
- **Corrupt is never overwritten.** A document that does not parse, carries
  another schema version or has an unknown key is reported
  (`document()`/`record_lkg` return `Err`) and left byte-identical. Reads
  (`session_lkg`) turn that into "no LKG", so the revert still runs against
  stock; nothing at boot reads this file.

`record_lkg` runs on the finish path of a `validation && passed` run, BEFORE
`clear_lease_on_validation_pass`, and only for the run's own device:

1. resolve the run's durable alias to the canonical physical target;
2. read the live tuple once through the same identity-bound decode recovery
   uses (`recovery_evidence_for_target`);
3. a read failure, a mock host or an **all-stock** tuple (the driver's own
   defaults, proven by `RecoveryWitness`) records **nothing** and returns
   `Ok(None)`: stock is the same end state, and remembering it would let a
   failed run "revert" to the tuple that just failed;
4. otherwise write the entry with the current `sessionId`/`runId`.

A write failure is logged (`event=lkg-record outcome=failed` in
`auto-oc.log`), surfaced in the report as `lkgError` and **never fails the
run**: the verdict and the lease clear still happen.

### LKG revert

`restore-lkg` is a plan target of its own (`revertTarget: "lkg"`). The
runtime selects it only when `session_lkg` returns a tuple for the run's
device and the failure is not a TDR/device-loss/Sysman fault (those always
target stock, because the LKG may be the tuple that just failed). With no
same-session tuple the plan resolves to `Stock` - the pre-B3 behaviour - and
the owner's explanation is carried as the plan's decision note into
`revertError` (a previous session's record, an empty store or a corrupt
document); it is a note, not a failure, so `revertState` still reads
`reverted`.

The finalize task keeps the same journal-first sequence:

- `write_lease` writes a schema-2 `stage:"manual"` record that carries the
  LKG tuple itself (`stockFreqOffsetMhz`, `stockPowerLimit`,
  `stockVoltOffsetRaw`, `stockVramFreqOffset`, `stockVfCurve`), so a crash
  between the applies leaves boot recovery the same end state. The LKG lease
  itself is never replaced or adopted (only the Tuning-page zero/None
  manual-apply lease is adoptable, and this record is written when none is
  pending), and a tuple that vanished between the runtime's decision and this
  claim fails loudly instead of writing stock behind an LKG claim.
- `apply_revert` performs **at most TWO writes** on the shared apply FIFO:
  every scalar control and the fan mode in one `apply-settings`, then the curve
  alone. The first failure stops the revert and is reported; the write's own
  reply is never proof. The thread holds the process write fence and the
  caller's `REVERT_DEADLINE_MS` bound exactly like the stock reset.
- The curve write is a **referenced** write, never an absolute one. The
  recorded points are a tuple the card already ran, and the driver re-solves
  the simplified table when it is written again, so an origin-bound curve is
  both the shape the apply path refuses and the shape that made recovery report
  a restored card as failed. Immediately before the write, one identity-bound
  read supplies the live tuple and the driver's stock curve, and the write is
  one of exactly two documented forms:
  - reset intent, `{vfCurve: <driver stock>, vfCurveResetToDefault: true}`,
    when the recorded curve is stock-equivalent within the recovery tolerances;
  - a reference write, `{vfCurve, vfCurveBaseline: <that live read>,
    vfCurveSearchAdmission: true}` - the shape the working apply path uses, so
    the driver rebases the recorded curve onto the origin the card has.
  A live curve that cannot be read, or no longer matches the recorded point
  count, fails the revert instead of writing an absolute curve.
- `verify_revert` re-reads the live state (identity-bound) and compares every
  recorded value: scalars with `auto_oc::stock_matches`, the curve with the
  documented LKG adoption allowance (`auto_oc::vf_lkg_curve_matches`): equal
  point count, a valid ordered native curve live, at most
  `max(50 MHz, one device step)` per point and at the top, one common voltage
  origin within 150 mV, and the 1 mV relative-shape residual only where the
  frequency matched exactly. This is deliberately NOT the stock rule: a stock
  proof stays exact (identical integer MHz), because stock is the driver's own
  table rather than an adopted variant of it. A recorded control that is
  unreadable live, or a record with nothing recorded, can never prove the
  restore.
- An LKG read-back that MISSES escalates once to the driver's own defaults:
  `restore_stock` then `prove_stock`, on its own thread under the same write
  fence and deadline. A card proven at stock is a **successful** revert that
  reports `revertTarget: "stock"` with the note "the driver re-solved the last
  verified curve; the card was reset to driver defaults" in `revertError`, and
  the lease is completed. Only an unproven card is a failed revert
  (`revertState: "failed"`, lease kept) - a card that is verifiably at stock is
  never reported as "Revert FAILED".
- `clear_lease` removes the record only after a verified read-back.

### Unclean-shutdown marker

`%APPDATA%\ArcPower\session-open.json` is written atomically at broker start
(non-mock) as `{sessionId, bootTimeMs, openedAt}` and removed in
`Broker::shutdown` only after journal recovery and the apply-worker drain. A
present marker at the next start proves the previous host never reached a clean
exit; an unreadable marker fails closed (treated as unclean). The marker never
causes a write: boot recovery still acts only on a pending journal record.

The terminal `BootApplyReport.recovery` carries
`{kind, target, outcome, error?, unclean}` where `kind` is `tuning-restored`
(a `stage:"manual"` lease), `sweep-restored` (a sweep record) or `none`. With no
pending record the kind is `none`, no write happens, and the saved tuning is
left as-is.

### Broker hardware

`BrokerHardware` is the production `RecoveryHardware`:

- `inventory` -> `gpu_devices::list_devices_merged()` (read-only enumeration).
- `evidence` -> `services::recovery_evidence_for_target(&t.expected_target()["physicalTarget"])`:
  one probe-free, identity-bound read. The reversible fan probe never runs
  while the host is only proving stock.
- `read_state` -> `services::recovery_state_for_target(..)`: RAW driver values,
  with no accepted-temperature or frequency-offset adjustment.
- `driver_reset` -> `gpu_capabilities::reset_to_default_for_identity(..)` under
  the `reset-to-defaults` FIFO turn and the process-wide apply lock.
- `patch_reset` -> `apply-settings` with
  `[ordinal, settings, {"expectedTarget": t.expected_target()}]` through
  `run_native_apply_tracked`; a timed-out patch keeps its queue turn.
- `wait_idle` / `write_in_flight` -> the existing apply-worker wait and the
  process-wide reset write fence.
- `stock_proven` -> `services::forget_frequency_offset_guard(t.device_key())`:
  the session frequency-offset display mask is dropped only after the read-back
  proved stock. The S6 transaction drives a `GatedHardware` wrapper, which
  forwards this hook to the host hardware - the trait default is a no-op, so a
  wrapper that did not forward would silently keep the stale offset on screen.

Every arm except the read-only inventory refuses a mock host with `"mock host"`
before it touches the broker, so no test and no mock session reads or writes a
GPU control. `restore_stock` is the one reset flow: prove, revalidate, reset
(or patch when the driver exports no whole-device reset), prove the read-back,
then settle the core frequency offset to an absolute 0 MHz - a driver that
calls the applied offset its own `Default` is corrected with one patch and
re-read, and a residual offset is an error, never a success. A proven stock
also drops the session frequency-offset guard so the renderer's next read is
the driver's own value.
The interactive `reset-to-defaults` is exactly that call, so it carries no
policy, no identity resolution and no stock comparison of its own, and it fails
closed when the admission is refused or the proof is `Unprovable`.

#### A380 guarded V1 power exception

The A380 (Intel DG2 PCI device 0x56a5) remains the only guarded V1
anchored-grid exception allowed above its raw V2 power maximum (raw min/step
grid up to 75 W; existing routing unchanged), and only through the bundled 2023
V1 runtime:

- The raw DriverStore V2 range (same device, W units) is the witness. A request
  at or below its maximum stays on the ordinary V2 path.
- Above that maximum, the request must be in Advanced OC mode with an accepted
  waiver, on the raw min/step grid, and at most the anchored policy ceiling min
  + floor((75 - min) / step) * step. The raw maximum selects V1; it does not cap
  the ceiling. Stock A380 rows keep their 66 W / 90 C limits.
- Physical identity is proved in two places. ApplyIdentity
  (vendor/device/BDF/LUID, no domain) stays the selected-target proof, and
  ctlPciGetProperties on the SAME V2 adapter handle supplies the complete
  domain/bus/device/function. The V2 evidence is collected from a complete
  enumeration that re-resolves the target by physical identity (fresh raw index,
  no stale handles); an unsupported V2 target refuses. The V1 session is then
  re-enumerated completely. The strong path is unchanged: every V1
  target-vendor/device row answers ctlPciGetProperties and exactly one matches
  vendor/device and the full address; different-vendor/device rows never block
  on an unknown address. Any known V1/V2 address matching the target BDF (any
  vendor/device, any domain) is a conflict. A known target V1 address that
  mismatches the V2 full address or ApplyIdentity BDF refuses with no fallback.
- If the unique target V1 handle returns ERROR_UNSUPPORTED_FEATURE (0x4000_000a)
  from ctlPciGetProperties, an approved count fallback applies only when: the V2
  target full address is Known and matches ApplyIdentity; exactly one V1
  target-vendor/device handle exists and it is Unsupported; no V1 LUID was
  observed; exactly one V2 target-vendor/device adapter is at the expected BDF
  and no other V2 target-vendor/device adapter has an unknown BDF; if a complete
  SetupAPI snapshot exists, exactly one devnode matches at that BDF (unavailable
  PNP is allowed, disagreement refuses); and there is no known BDF conflict. Two
  V1 target handles always refuse. Any other state is a categorical V1 refusal
  with no waiver, no setter and no read-back; there is no ordinal, name,
  subsystem, PCI-only or broker fallback.
- LUID production requests none (NotRequested). The legacy LUID probe is opt-in,
  default off, and diagnostic-only. When V1 LUIDs are present they must be
  complete and a unique match or the proof refuses and never falls through to
  the count fallback; LUID never selects. No LUID value or raw id appears in
  messages, logs or diagnostics.
- This proof runs at PREFLIGHT, before the legacy waiver and before any legacy
  write; the accepted proof (Full or Count) is stored in the native target IO. A
  setter-time refresh re-runs the same resolver and compares the proof before
  the before-image and setter; only an index move is allowed and then rebinds
  the index and re-establishes the waiver. A failed refresh, waiver or proof
  match refuses the remaining legacy writes. The real 2023 runtime's
  ctlPciGetProperties behavior on A380 hardware remains unverified: a missing
  export, malformed answer or any non-unsupported native failure refuses the
  apply with no fallback and no write.
- The write is one exact V1 setter after a before-image read, followed by one
  independent same-target read-back. There is no retry, rollback, PL2 claim or
  broker fallback; setter and read-back failures report that driver state may
  have changed.
- Debug builds expose a read-only early-exit CLI, --a380-identity-diagnostic,
  before single-instance/profile/boot/Tauri startup. It never acquires apply
  locks and never calls a waiver or setter; it writes one categorical JSON
  report (per-V1-handle target-vendor/device and PCI status class; V2 target
  vendor/device/BDF/LUID uniqueness booleans; PNP availability and BDF
  uniqueness; production simulation result/basis/refusal stage v2-pci | v1-pci |
  v1-fallback; separate LUID-probe candidate booleans) with no raw ids, BDFs,
  LUID values or inventory dumps.

#### A580 Advanced capability-range exposure

A580 (Intel DG2 PCI device 0x56a2) Advanced capability exposes its table 300 W
power ceiling when the raw W witness is structurally valid. This is
capability-range exposure only: existing A580 write routing is unchanged, the
raw witness is unchanged, and stock A580 remains the existing `min(raw, 180)`
behavior. The separate PL2/V2 companion/effective-draw gap is unchanged and out
of scope. This is not a live-hardware verification.

A770, A750 and other listed cards retain the 1.4.0 raw-driver power-clamp
protection.

#### A770 fan Auto recovery after a proven reset

On the A770 (PCI 0x56a0) a successful whole-device driver reset can leave the
fan on curve. Only then, and only when the fan is the sole remaining mismatch
(every other supported control, VF included, proves stock with fan assumed
auto) and the fan is controllable, the transaction sends ONE target-bound
fanMode auto patch through the existing guarded recovery apply. The patch reply
is not proof: an independent same-target read plus the normal confirmation must
prove the complete stock state before the profile step. A failed or unproven
patch fails closed with a "may be partly reset" report and never retries, rolls
back or applies a profile. When the driver exports no whole-device reset, the
existing per-control patch path is unchanged.

#### Read-only one-shot PCIe driver-check channel

The declared `pcie:check-link` bridge channel and its native backend remain
in place and are invoked once automatically per app session: on the first
Dashboard render with an eligible discrete Intel GPU row (Intel 0x8086,
non-integrated, deviceKey, normalized PNP id, nonzero BDF), the renderer
calls the channel exactly once behind a module-level session flag. There is
no button, no `.pcie-check-*` chrome, no polling, no timer and no repeat on
re-render or remount. Preload keeps the declared bridge method and the bridge
contract keeps the channel (189 invokes / 23 events, including the two
profile-transfer file channels); the old
renderer one-shot check UI model and its `pcie-check-replies.json` fixture
remain removed. The channel is read-only and unadmitted: it never acquires
`process_tuning_admissions` or a tuning write guard, never enters
recovery/apply queues, and never polls.

One invocation is still one-shot: each request resolves one unique
physical adapter (unique OS PNP identity, matching vendor/device, then a
unique Sysman PCI device at the full domain/bus/device/function: an
explicitly supplied domain must match the full address, otherwise exactly
one device across all domains must match; nonzero BDF; duplicates, zero
and unreadable BDF fail closed) and spawns one fresh named OS thread that
owns its own PCI-only Sysman session and performs at most one
`zesDevicePciGetState`. The IPC handler waits off the async runtime
thread with a fixed 3 s bound. On timeout the reply says still running and
was not cancelled; the worker is detached without joining, freeing or
unloading, and a later request may start a fresh worker. A busy reply
states that no second driver read was started. There is no static or
global query worker and no query worker in orderly shutdown.

The binding uses the official Level Zero `zes_pci_state_t` ABI: 48 bytes,
align 8, stype 0x17, status at 16, qualityIssues at 20, stabilityIssues at 24,
speed`{gen@32,width@36,maxBandwidth@40}`, with null pNext and the exported
`zesDevicePciGetState` symbol validated as optional. The echoed stype, known
status values, flag masks/consistency and speed values (`-1` unknown; other
negatives invalid) are validated; `maxBandwidth` is never used. A successful
`LINK_ERROR` is a status observation, not a call failure. The maximum from
`zesDevicePciGetProperties` stays separate from the current link and is never
promoted to current; uncorroborated Gen1 x1 is not shown as a link. Missing
export or unsupported results are reported honestly unavailable, never as a
link; the existing SetupAPI/OS metadata path is unchanged and the B580's
1x1/1x1 default remains honest unavailable.

Accepted residual risk: a never-returning `zesDevicePciGetState` call may
overlap a concurrent whole-device reset or write (including an interactive
IGCL reset). Published Level Zero documentation guarantees simultaneous threads
only for the same function, not same-handle cross-API concurrency; admission
does not solve that because write/reset paths ignore admission and admission is
a non-exclusive refcount. A zero-concurrency requirement would need a separate
killable helper process; this design does not claim that and must not be
weakened into claiming cancellation or clean bounded process exit.

The Dashboard inline display prefers the validated OS system-info snapshot
and shows only the detected current PCIe generation and width. The OS tooltip
shows only that current link, with source attribution and system-info snapshot
context plus the idle-downtrain caveat: `Current: PCIe
4.0 x8. Last system-info snapshot; the link may downtrain at idle and is not
polled live.` An ancestor adds ` reported by {source} (ancestor link may
differ from the GPU endpoint)` before the final period. When the OS snapshot
has no validated link, it falls back to the one-shot driver reply's current
`{gen,width}` link only for `unknown`, `quality-issues`, or
`stability-issues` status replies, rendered as the pill label `PCIe {gen}.0 x{width}` (no `@`; the old
mono/accent/650 span inside `.kv-gpu-identity` is not used). The driver tooltip states source and status honestly
(e.g. `Intel driver reports PCIe 3.0 x8 (link status: unknown). One-shot
snapshot; not polled live.`). A `link-error` reply never produces an inline
or tooltip link. When neither source has a link, or the reply has no current,
the row shows the pill label `PCIe -` with a neutral reason; no value is fabricated. The
inline value is a snapshot, never an instantaneous
link, and nothing polls or refreshes it periodically (no button, no timer, one call
per session). The backend emits canonical nested `pcie.reason` (never top-level
`pcieReason`); the renderer reads the canonical shape first and tolerates the
deprecated top-level form only for version skew. All validation is fake/injected
only; no test loads `ze_loader.dll`, creates a real Sysman session, starts a
device provider, touches hardware or launches the app. The B580 driver's
support for the PCI-state call remains unverified.

### Write fence and deadline

The dedicated revert thread holds the process-wide write fence until the actual
reset returns; a timed-out caller (`REVERT_DEADLINE_MS = 20 s`) still returns,
but the fence does not, and `stability-run-start` stays refused until it clears.
The same fence is acquired by boot recovery around its direct reset. A
timed-out fallback patch keeps its queued job alive so the fence cannot be
released early.

#### Auto Tuning recovery transaction (S6)

The interactive Reset / Deactivate & Revert path is one host-coordinated
transaction on the native-owned `tuning-recovery-transaction` channel (role
`main`). It never falls through to the compatibility broker: a mock host, a
malformed request and every refusal are answered natively. The bridge method is
`recoveryTransaction(deviceId, request)`.

Request: `{kind: 'reset' | 'deactivate-reset', expectedTarget:
gpuApplyTargetOptions(device)-style physical target, expectedActiveProfileId:
string | null}`. Every renderer value is a HINT: the host resolves the adapter
from its own inventory by ordinal AND key, re-reads settings/profiles, and
re-inspects the journal. A hint that disagrees is a refusal, never a target.

Reply: `{status, code?, message, state, readBackProven, journal, activeProfile,
steps}` with statuses `stock-proven | stock-proven-profile-cleared |
already-stock | refused | failed | timeout | journal-changed | profile-changed`
and codes `busy | mock | identity | manual-lease | journal-unreadable |
profile-changed | journal-changed | restore-failed | profile-clear-failed |
timeout`. No success status is ever returned unless the read-back is proven
and the journal step is settled.

#### One lock order

RecoveryFlight -> Settings SAVE_QUEUE -> apply FIFO turn -> process apply lock -> journal mutex

- The `RecoveryFlight` admission (`InteractiveReset`) is outermost and is the
  same gate a Stability run start takes.
- `SAVE_QUEUE` spans the settings/profiles re-read, the deactivation commit and
  its verification. The save uses the under-queue variant; the queue is not
  reentrant.
- One apply FIFO turn and the process apply lock follow, exactly like
  `driver_reset`. The reset write fence is acquired inside FIFO ownership.
- The journal store's internal mutex is the innermost lock: it is entered per
  operation from inside the held gates and never held across another
  acquisition.
- The bounded apply-worker drain runs immediately BEFORE the FIFO turn:
  waiting while holding the turn would wait on queued jobs that are blocked by
  that same turn. Once the turn and the apply lock are held,
  `write_in_flight()` is re-confirmed without blocking.
- This transaction deliberately holds `SAVE_QUEUE` before it waits for the
  FIFO turn - that IS the documented order. The invariant that makes it safe
  is the absence of the reverse: no path waits for `SAVE_QUEUE` while holding
  a FIFO turn. Renderer/apply channels never touch the save queue inside a
  write, and the tray activation releases FIFO before it persists. Every
  other fence holder (run revert, boot recovery, sweep lease resolution)
  already owns the `RecoveryFlight`, so FIFO-then-fence here cannot deadlock
  with fence-then-FIFO there.

#### Writer/activation inventory (what the transaction excludes)

Serialized by the gate order above:

- renderer `apply-settings` (FIFO + apply lock);
- profile apply (`profileApply`) and Auto-OC sweep applies (FIFO);
- `reset-to-defaults` (FIFO; refused while this transaction holds the flight);
- game-profile applies (FIFO);
- `profiles-activate-snapshot`, `profiles-settings-save`, tray activation and
  every other active-map writer (`SAVE_QUEUE`);
- tray apply (FIFO for the write, `SAVE_QUEUE` for the activation);
- the boot apply worker (boot `RecoveryFlight`; it also skips the profile
  apply while an Auto-OC journal is pending);
- every journal recovery owner (`RecoveryFlight`).

The compatibility fallback is excluded structurally: the channel is
native-owned, so it refuses instead of returning `None` to the broker.

External third-party writers (Intel Graphics Software, another Arc Power
process, any IGCL client) are OUTSIDE the in-process guard. The named-pipe
session auth and the single-instance host are the arbitration for another
host; for a foreign process only the identity-bound read-back defends - the
stock verdict compares the driver's own RAW defaults to a fresh read after the
write, and a successful write is never evidence.

#### Journal disposition

- `inspect_pending` runs exactly ONCE, before any GPU read or write.
- Unreadable document: refused with no GPU IO (the boot rule).
- `stage:"manual"` lease: a NonBoot authority refuses and leaves it for the
  finalizer, boot recovery or a clean shutdown; no write, no clear.
- A pending sweep record: the card is restored and proven at stock first, then
  the profile step runs, and only then the exact inspected record is cleared
  through `clear_if_matches(expected)` LAST.
- A record replaced between inspection and clear: `journal-changed`, kept.
- The restore-provenance file is never deleted or rewritten by the
  transaction itself. The store's exact-record clear retires that record's
  provenance by run id as part of the same guarded operation; a kept journal
  keeps its provenance, so a later boot recovery still owns the same evidence.

#### Timeout and crash ordering

The caller waits at most 20 s (`RECOVERY_TRANSACTION_DEADLINE_MS`, the same
bound as the Stability revert). On timeout it returns `timeout` and never claims
a journal change; the worker keeps the session (flight), the gates and the
write fence until its decision is durable. The renderer must not retry: the
next transaction is refused by the flight until the worker releases it.

Crash windows, all safe:

1. before the reset: the journal is intact, boot recovery restores;
2. after the reset, before the clear: the journal is intact and the card is
   stock; the next recovery's stock proof is idempotent and then clears;
3. after the profile commit, before the clear: the profile is already
   deactivated, so a same-hint retry is refused as `profile-changed` - safe,
   not identical. Re-reading the profile state and retrying with the fresh
   hint clears the retained record; the card is stock either way.
4. after the exact-record clear: the decision is durable.

The VF cleanup latch is cleared only by `restore_stock`'s existing
two-consecutive-prove rule; this transaction adds no other latch writer.

### Residuals

- **`gpuLock` null means Stock.** Lock support is symbol-bound, not
  presence-bound: a bound getter that reports null/absent is indistinguishable
  from a legitimately unlocked card, so it proves stock instead of deadlocking
  boot recovery. A zero pair is the same state; any other value is `NotStock`.
- **Single instance only.** The admission gate is per process: two hosts on one
  adapter are not arbitrated by it. The named-pipe session auth and the
  single-instance host remain the guard for that case.
- **Lease ownership.** `verify_revert` still refuses to verify or clear a
  manual lease that is not the SAME run/device and still `applying`, so a
  record replaced or completed underneath the finalizer is never treated as
  this run's proof.
- **The LKG fan mode, not the fan curve.** The store records `fanMode` only:
  a fixed or curve fan is returned to its mode, not to its exact curve or
  percentage. The schema-2 manual lease also refuses `stockFanMode` (recovery
  cannot compare it), so a boot restore of an LKG lease proves every other
  recorded control and leaves the fan to the driver.
- **LKG is one session.** Only the process that verified a tuple may restore
  it. A host restart, a crash and a resumed session all fall back to stock:
  the tuning is re-proved by a fresh validation run, not inherited from a
  record whose live state nobody re-read.
- **LKG is not boot evidence.** Boot recovery reconciles the Auto-OC journal
  only; it never reads `tuning-lkg.json`, so a corrupt LKG document can never
  block or change a boot apply.

## Journal schema delta (§5.4)

The Auto-OC journal schema stays **2**; changes are additive:

- `STAGES_V2` gains `"manual"`.
- `stock_vf_curve: Option<Vec<VfCurvePoint>>` (`stockVfCurve` on the wire) is
  validated by the existing `validate_journal_vf_curve` and allowed only when
  `stage == "manual"`.
- A schema-2 record with `stage == "manual"` needs no `vf` block; it must not
  carry one. Manual records also reject `stockTempLimit`/`stockFanMode`
  because recovery cannot compare them, so the LKG store - not the lease -
  remains the authority for the fan mode. An LKG revert writes the tuple it is
  about to restore into these fields (`stockFreqOffsetMhz`,
  `stockPowerLimit`, `stockVoltOffsetRaw`, `stockVramFreqOffset`,
  `stockVfCurve`), so boot recovery can finish the same end state after a
  crash between the two applies. No schema field was added for B3.
- `journal_restore_settings` falls back to `stock_vf_curve` when `vf` is
  absent.
- `recovery_action` has a `manual` branch that compares every present recorded
  field (`stock_freq_offset_mhz`, `stock_power_limit`,
  `stock_volt_offset_raw`, `stock_vram_freq_offset`, `stock_vf_curve`)
  against the live tuple. Any mismatch or unreadable value restores stock;
  only a full match clears.
- Phase is `"applying"` while the revert is pending and `"completed"` just
  before the lease is removed.

## B2/B3/B4 status

- **B2 (host side)**: delivered - the durable manual-apply lease, the
  validation-pass clear and the unclean-shutdown marker/boot evidence. The
  renderer request path that passes `onAbort`/`validation` is B4b; the host
  contract stays additive and no bridge method changed.
- **B3 (host side)**: delivered - the session LKG store
  (`backend::tuning_lkg`), `record_lkg` on a validation pass, the
  `lkg_unavailable_note` fallback note and the two-write LKG revert with its
  read-back. The journal still accepts `stockVfCurve` for the lease.
- **B4**: surface the block in the Stability UI/report list, including the
  loud failed state, the pending window and `lkgError`.

## Host-owned tuning checkpoint authority (VRAM recovery, Phase 2)

The LKG store restores a tuple the user already proved *in this session*. The
VRAM-recovery work adds a stricter, separately persisted proof for a
multi-axis tuple (power, core, voltage, VF, VRAM): `backend::tuning_checkpoint`
in `%APPDATA%\ArcPower\tuning-checkpoint.json`. It is not an LKG substitute
and never writes or relaxes `tuning-lkg.json`.

- **Host evidence only.** The complete raw supported tuple is read natively.
  A `StabilityWindow` carries host provenance, a host window id, the native
  classifier's outcome AND verdict class, and coverage of every required axis
  (a VRAM/multi-axis window must observe VRAM) plus artifact/workload/WHEA
  coverage. A renderer-asserted window is refused; an explicit driver default
  (`Some(0)`) is kept distinct from an unsupported axis (absent).
- **Pre-sweep baseline first.** The pre-sweep tuple is captured and flushed
  before the first sweep write. An incomplete read refuses the sweep; it is
  never recorded as a partial baseline.
- **Candidate rule.** A checkpoint is published only when the pre-window read,
  a qualifying identity-bound window and the post-window read all agree, the
  read provenance matches the binding, and no write, device change, reset,
  unknown mutation, timeout or competing operation intervened.
- **Write coordination.** Every mutation takes a persisted write intent that
  advances the generation BEFORE dispatch. A crash leaves the intent pending,
  so a later tuple can never look untouched; an unaccounted mutation is
  sticky. The checkpoint is a historical restore candidate across later
  accounted writes, never proof the hardware is currently there. A failed
  rung is recorded beside, never over, the last passing checkpoint.
- **Mediation gate.** Accepted-tuple recovery stays DISABLED (baseline-only)
  until the host admission explicitly asserts that every mutation path
  participates. This slice does not wire that admission: Phase 3 owns the
  `main.rs` fencing/recovery-admission work.
- **Corrupt is never overwritten.** Exact schema version, `deny_unknown_fields`,
  whole-document validation and the existing atomic replace mean a torn,
  future, tampered or mismatched document grants no authority and keeps its
  bytes.
- **Grid reconciliation.** `gpu_units::clamp_and_snap` remains the
  JavaScript-parity oracle (zero-anchored drift guard). The native apply path
  uses `clamp_and_snap_device_grid`, which keeps the min-anchored capability
  grid so a planned rung is never silently re-rounded.
## Runner leases, liveness and native takeover (VRAM recovery, Phase 3)

The checkpoint authority above answers "what tuple did the host prove". Phase 3
answers "may this runner still act on it". It is implemented by
`backend::tuning_takeover` plus the host wiring in `native_checkpoint.rs`.

### Lease and stale-run fencing

- Every Stability run is issued a host lease `{runId, generation}` at start;
  the generation only increases. Revocation bumps it, so the old value can
  never match again.
- Runner actions that can write, start/cancel a relevant window, move run
  state or clear recovery evidence validate the lease at dispatch. A refusal
  is the typed stale-run error (`stale-run:<code> runId=...`), never host
  prose: `lease-missing`, `run-mismatch`, `generation-mismatch`, `revoked`,
  `takeover-in-progress`.
- The durable sweep run id is bound to the same lease book when the pre-sweep
  baseline is captured. A revoked generation refuses `stability-run-cancel`,
  `auto-oc-journal-write` and `auto-oc-journal-clear` with no side effect,
  while `stability-run-status` stays readable (a takeover may be observed,
  never inherited).
- `apply-settings` carries an optional `opts.runnerLease` `{runId,
  generation}`; the apply worker validates it against the live lease book in
  `MediationTicket::begin` before any write is dispatched. Even without a
  presented lease, a checkpointed run is fenced by `validate_active` on its
  durable run id, so a revoked or takeover-owned sweep can never write. A
  malformed lease is refused, never treated as absent.
- `auto-oc-journal-clear` is a runner action too: it validates the pending
  record's run and refuses while a takeover record is unresolved or the
  journal/checkpoint is unreadable (evidence is kept, never guessed away).
- The Auto Tuning renderer presents its host-issued Stability lease in the
  optional `runnerLease` options on cancel and journal clear, including result
  review. The host rejects malformed, revoked or stale presented leases, and
  independently fences the durable journal run when the lease is absent. A
  lease is never reconstructed from a journal. Cancel and clear retain an
  admission guard and serialize their check/effect with lease revocation;
  journal removal also verifies the inspected record still matches.
- A run that was never leased keeps the legacy path: the older renderer sends
  no lease, and the host must not break it while the renderer adoption lands.

### Liveness challenge

A WebView2 GPU-process fault (or an unresponsive renderer) during an active
run records the render fault as run evidence and sends a challenge bound to
`{challengeId, runId, generation}`; the status push carries it
(`livenessChallenge`) and the runner answers on
`stability-run-liveness-ack`. The runner has **2 s**:

- a valid ack settles the challenge as acknowledged. The run continues, but the
  fault stays in the evidence and the existing classifier still decides the
  window: an ack proves liveness, not stability. A render fault is always
  filed as a fixed `render-fault` **inconclusive** finding, so an
  acknowledged fault can complete but never pass, and `abortReason:
  render-fault` is never left unattributed. The fatal taxonomy is unchanged;
- an invalid ack (wrong run/generation/challenge, or late) is rejected and can
  never revive the challenge;
- no ack, a destroyed renderer or an invalid answer after the deadline starts
  the takeover.

### Takeover

The takeover sequence is fixed and durable-first:

1. revoke the runner generation (both the window lease and the checkpoint run
   lease), so every later action is stale;
2. finish the unresponsive run (a runner that acknowledged in the race keeps
   its run);
3. persist the takeover intent in the checkpoint document - the durable step,
   BEFORE any gate;
4. take the single Stability recovery admission (`RecoveryFlight`) and the
   established gate order: RecoveryFlight -> SAVE_QUEUE -> apply FIFO turn ->
   process apply lock -> write fence -> journal mutex;
5. close write admission and drain every already-admitted write/window
   operation with a **5 s** deadline;
6. select the last eligible host checkpoint when policy permits, otherwise the
   recorded complete pre-sweep baseline;
7. restore it and verify EVERY axis by an independent read;
8. record the result and clear the takeover only when the restore was verified
   and the durable transition succeeded.

Checkpoint selection inspects the actual journal only after the admission
drain and under the recovery write gates. Admitted sweep-journal updates are
included in that drain; a timed-out manual-lease worker retains its write
fence. A pending journal permits only the baseline, a completed matching
journal can associate an otherwise eligible checkpoint, and a missing journal
does not manufacture an association. An unreadable journal blocks recovery
and keeps the durable takeover rather than being treated as absent. This does
not assert `mediationComplete` or enable checkpoint recovery in production.
If that admission is established later, a settled matching record also requires
a fresh identity-bound capability and unit fingerprint before checkpoint
selection. This read never invokes the reversible fan probe; a failed read
falls back to baseline-only, and a changed identity cannot authorize the
stored checkpoint. Baseline-only recovery does not perform that read.

A drain timeout does **not** cancel an unknown hardware write: the takeover
stays in `drain-timeout`, keeps the gate and the evidence, and issues no
competing restore. A failed or partial restore is kept as `failed`, visible and
blocking. An incomplete or unreadable baseline is a refusal that blocks tuning,
never a "defaults" restore: the driver-default reset remains the separate
`reset-to-defaults` operation, explicitly verified.

The durable takeover record lives in `tuning-checkpoint.json`
(`takeover`), written before any gate is taken. `auto-oc-journal-write` and
journal recovery refuse while it is unresolved, so a crash mid-takeover is
visible and blocking on the next start instead of looking like a clean run.

### Mediation status

Every native apply on the shared apply worker takes a write-admission guard,
validates the runner lease against the live lease book, and - when a sweep is
active - a persisted checkpoint write intent before the setter. Gated recovery
patches and whole-device driver resets are recorded as unaccounted mutations
instead. The host does **not** assert
`mediationComplete`: accepted-tuple recovery remains disabled and recovery is
baseline-only until a later slice proves every mutation path participates.

### Bridge surface

`stability-run-liveness-ack` is the only new invoke channel (main role); the
status document adds `runnerLease` and `livenessChallenge`. The private
transport and role model are unchanged.

The Auto Tuning core and VF runners subscribe while their run is active and
answer a challenge immediately, only after the start response established the
matching run and generation. A challenge arriving during start is held until
that response; a reloaded renderer cannot adopt another run's lease. Duplicate
and already-expired challenges are not answered again. A refusal or failed
bridge call stops the renderer runner and warns that recovery may be in
progress; it does not claim that recovery succeeded. An accepted answer does
not remove render-fault evidence or establish stability.

### Verification limits

Leases, challenge races, drain outcomes, takeover phases and the per-axis
read-back are verified by native unit tests with fake hardware. No live GPU,
WebView2 or driver proof has been performed; a live run remains an approval
gate.

## Recovered-settings retest

The typed retest contract replaces the notice-derived retest. It is a
host-owned, explicitly requested retest of one proven LKG tuple, not a
same-window proof and not generic accepted-tuple recovery.

- **Bridge contract.** The main renderer alone may call
  `recovered-retest-status` (no arguments) and `recovered-retest-start`
  (`{offerId, revision}`) through `recoveredRetestStatus()` /
  `startRecoveredRetest(request)`. The typed status union is `available`
  (`offerId`, `revision`), `blocked` (`recovery_pending`,
  `authority_unproven`, `reconciliation_required`, `device_unavailable`),
  `unavailable` (`no_proven_candidate`, `not_supported`), `consumed`,
  `stale`, or the durable phases `in_progress`, `committed`, `restored` and
  `recovery_blocked`. Start returns `started`, or `rejected` with a status.
  `offerId`/`revision` are opaque, bounded, host-generated correlation
  values - never authorization credentials - and a request cannot supply the
  device or the tuple.
- **Host-owned offer and admission.** The host derives the status from the
  durable schema-2 checkpoint, not from a renderer hint. It re-resolves the
  checkpoint device key against the merged inventory, then maps live facts -
  device identity, capability fingerprint, fan mode (only `auto`), recorded
  versus live VRAM and LKG validity - to eligible or blocked. When every gate
  is proven the host issues the one-shot offer itself; a consumed offer is
  reported as `consumed` and never re-issued. Start revalidates the request
  against that offer, consumes it atomically together with a fresh pre-retest
  tuple read, takes the single recovery admission and runs one background
  worker: gated apply and read-back, a fresh window, a bounded status poll,
  then either a durable success marker or a verified restore. A failed or
  unverified restore keeps ownership and blocks tuning. No retest resumes
  automatically after a restart.
- **One action, one shot.** The renderer shows ONE "Re-test recovered
  settings" action, and only for a host `available` offer. The restart notice
  is a refresh trigger, never evidence. The confirmation states that an
  UNVERIFIED HISTORICAL candidate will be re-applied and tested, that success
  keeps it, and that failure attempts restoration of the freshly captured
  prior state; it never claims the candidate matches the current GPU. A click
  is claimed before the confirmation await (a duplicate click is inert), only
  `offerId`/`revision` are sent, and status is refreshed after start, a
  restart notice, settlement and a stale rejection. A generation guard drops
  stale async replies. `blocked`, `unavailable`, `consumed`, `stale`,
  `committed`, `restored`, `in_progress` and `recovery_blocked` map to honest text with
  no action. The isolated mock fixture can exercise the union, but its starts
  are rejected; production ignores the fixture.
- **Three separate authorities.** An explicitly requested UNVERIFIED-LKG
  retest re-applies a historical candidate and runs a fresh validation window
  on it; it does not claim the original window was live. Checkpoint
  same-window proof - binding a window to the tuple that was actually live -
  is still NOT established: WHEA has no proven live watermark and the other
  producers cannot prove cut-off attribution. Generic accepted-tuple recovery
  also stays disabled because the host never asserts `mediationComplete`.
  [ADR 0002](adr/0002-unverified-lkg-retest.md) supersedes
  [ADR 0001](adr/0001-vram-recovery-authority.md) for this feature; bridge
  details are in [tauri-migration.md](tauri-migration.md).
