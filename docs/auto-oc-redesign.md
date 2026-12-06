# Auto Tuning: modal, staged PL/voltage/core, stress checks

Status: renderer half implemented (2026-12-01); native owned sweep still gated off.
Supersedes the card-only surface.

Implemented now (renderer):

- `pure/auto-oc.ts` plans the three stages in order: **power limit = the
  device maximum** (one step; skipped at max), **voltage = +30 mV** when the
  range allows positive offsets (one step, capped by `range.max`; a
  negative-only range keeps the bounded -10 mV sweep to
  max(range.min, -0.2 V)), and **core offset +25 MHz steps to
  min(200, range.max)**. Every candidate snaps to the device step grid so the
  planned value is the value the setter verifies. Soak windows are **per
  stage**: PL+voltage share **one 5 s** window, core **20 s** per step, and the VRAM path runs **25 MHz to 2500 MHz** in 8 s windows followed by **one combined 60 s validation** of the full tuple (carried on the stage plan and used for the Stability run's `durationSec`). It classifies the
  TDR/artifact/WHEA/thermal soak failures and gates a "passed" verdict on
  `artifactChecks > 0` - no artifact probe, no pass.
  WHEA: the current native and Electron monitors count records **since the run
  started** and do **not** emit `baselineErrorCount` (treated as 0). The
  classifier keeps the delta form `max(0, errorCount - baselineErrorCount)`
  for future producers; with today's producers that is simply the run count,
  and a count is only labelled "pre-existing" when a baseline > 0 is present.
  A native `outcome: 'warning'` is **stage-local** (step back), not a sweep
  abort.
- `auto-oc-runner.ts` runs the stages, journals before every apply, verifies
  every read-back, steps back per stage (PL/voltage continue, core ends the
  sweep) and restores the captured pre-sweep tuple before clearing the journal.
  Any soak `state !== 'running'` is terminal; `thermal-abort`, `tdr`,
  `artifact`, `whea`, `aborted`, `timeout`, `unavailable` and
  `no-workload` abort the whole sweep (`failed`/`warning` remain
  stage-local). A soak that never reports a terminal state is cancelled and
  classified `timeout` rather than accepted.
- Stage winners are display units (W, V, MHz) seeded from the stage's live
  value; the raw `{gpuFreqOffsetMhz, gpuVoltOffsetV, powerLimitW}` tuple is
  only used for the restore/verify path, so a percent-shaped B580 PL cannot be
  re-applied as watts.
- `components/auto-oc-modal.ts` is the Tuning Controls header entry point and
  floating dialog; the old bottom-of-page card is gone. Its status poll keeps
  the last non-null status per run and accepts pushed `completed`/`aborted`
  events, because the native status channel returns null once a run finalises.
- `auto_oc::Journal` carries optional `stage`/`target` plus the raw
  `stockVoltOffsetRaw`/`stockFreqOffsetMhz` restore baseline (old journals,
  including the pre-rename `stockVoltOffsetV` spelling, still parse and
  validate). The voltage baseline is the RAW control value - millivolts on a
  percent-shaped B580, never volts. Schema **2** adds a required `vf` block
  (point index/voltage/target/voltage-trial/step plus equal-length
  stock/restore/verified curves) for the VF stage; a v1 journal carrying `vf`
  is rejected.
- The saved profile is named exactly **Auto Tuning**, is **bound** (saved with
  `deviceKey`/`deviceName`) and has a device/offset-scoped id
  (`auto-tuning-<sanitized key>-<mhz>mhz`), so it can be activated through the
  normal bound-profile path and two GPUs cannot collide.
- `pure/active-profile.ts` owns the active-profile resolver and the
  deactivation patch. Native activation writes **both** the per-key map and
  the legacy scalar, so deactivation clears `activeProfileIds[deviceKey]` and
  the scalar when it equals this GPU's per-key/resolved id, while preserving
  every other adapter's mapping and a scalar that belongs to another adapter.
- `pure/auto-oc.ts` also owns the capability/state -> plan builder
  (`buildAutoOcStagedPlan`, `autoOcStageUnits`, `autoOcStageRange`) so the
  raw <-> display conversion is unit-tested rather than modal-only.

Voltage details: the stage starts from the **live** `gpuVoltOffsetV` (never a
hardcoded 0) and is skipped as `unknown-current` when the live value is
unavailable. Positive offsets are part of Auto Tuning: a positive-capable
range targets **+30 mV** (capped by the range); a negative-only range keeps the
bounded -10 mV sweep. An **unsupported** voltage stage is **omitted** from the
profile (not saved/held); a supported-but-failed stage still holds its last
good value.

The mock WebView2 modal preview probe is a **manual** verification step run
against `--mock --ui-test-port=<port>`; it is not committed to the repo.

The boot gates **are** wired: the native boot-apply owner (`main.rs:1630`) skips
the profile apply and reports `PreflightBlocked` while a journal is pending, and
the compatibility window-path / `--boot-apply` logon paths use the read-only,
fail-closed `src/main/auto-oc-journal.js` probe to skip theirs as well.
Automatically restoring the captured stock tuple at boot is a native follow-up
(see the crash-recovery section); the renderer writes `stockVoltOffsetRaw`/
`stockFreqOffsetMhz` so the native side has that baseline.

Restore verdicts: the runner sets `phase: 'failed'` when the restore could not
be verified (outranking cancellation), and the modal's toast checks `restored`
before the phase, so a failed restore is never announced as "restored". The
result section surfaces `profileSaved`, `journalCleared` and `modeRestored`;

Restore safety rules: the `restoring` journal entry is best-effort (a failed
write never blocks the restore), a failed step-back fails closed (no profile is
saved from a tainted sweep), and a throwing restore keeps its error detail in
the final message.

The gate scope string is `staged-pl-voltage-core+vf-curve` (PL + scalar
voltage + core offset + VF curve). A normal release build hides the Auto Tuning
button; a live-enabled package (built with `ARC_POWER_AUTO_OC_LIVE=1`) can run
the core or VF sweep when elevated. The VF mode additionally requires a valid
STOCK/LIVE reference, zero core offsets, Auto fan, no active profile, idle Arc
Sleep/Stability Lab, and the live gate. A mock/preview host remains write-free.
The shipped default is not enabled.

The VF clock is informational. After PL, the runner captures an 8 s STOCK
baseline and records each step's observed max clock and delta; a target/clock
difference never fails or holds a point. A point passes on an accepted
read-back, no new TDR/WHEA/artifact/threshold and <=85 C, and the sweep
continues to the remaining points and the 60 s validation. The VF PL target is
the app's device-limits/advanced ceiling, with the reported caps ceiling as a
single fallback; the actual read-back is reported and the row stays held when
the driver refuses the higher target. The final restore is an
origin-independent `{ vfCurve: stock, vfCurveResetToDefault: true }`; restore
matching tolerates the documented 150 mV common origin drift with exact
frequencies and relative shape. Step-backs use the failed live curve as the
rebase baseline. A driver re-solved read-back is **adopted** when it is a
valid whole curve and its effective top frequency is not more than the
documented normalization allowance below the verified top (**50 MHz or one
device frequency step, whichever is larger**). The verified top stays the
higher of the two for later comparisons; the point reports requested →
effective MHz, and a no-gain point is held. A read-back is rejected/stepped
back only when invalid/unreadable, its top drops beyond the allowance, or its
window fails; the failed target itself is never adopted. Step-backs apply the
same adoption contract and message the read-back top/allowance. Point caps are
checked for the edited point against the current adopted curve, so messages
name the real edited point and cap. Reset-to-default is the last resort and
ends the scan honestly. Every
stock-baseline, point and validation window requires positive sampleCount and
positive artifact-check evidence; zero samples/checks mean no profile. A
2026-12-01 B580 run completed all four points and the 60 s validation and
saved the Auto Tuning profile before this final proof/sample hardening; a
bounded re-check is the next live gate.

Not implemented here: the native orchestrator still ships behind
`AUTO_OC_LIVE_SWEEP_ENABLED = false`; the renderer-run staged sweep is the live
path, and its B580 passes are recorded in AGENTS.md. A clean staged run from
stock remains the next live gate. The native Stability stress checks are
implemented: `tdrCount`,
`artifactErrorCount`, `artifactChecks` and `workloadThreadFinished` ride the
live status and the persisted report, and a dead workload thread or grown
`workloadErrors` aborts the run as `workload-error`.

## Decisions

- The Tuning Controls header gets an **Auto Tuning** button. It opens an **in-app
  floating modal** above Tuning (not a second OS window). The existing
  bottom-of-page card is removed.
- Sweep scope: **core offset + power limit + scalar voltage offset**. VRAM
  tuning is explicitly out of scope.
- Voltage is **scalar `gpuVoltOffsetV` only**. If the driver does not expose
  it, the voltage stage is skipped and the value is **omitted** from the
  profile; a supported stage that fails a step holds its last good value. The
  stage always starts from the live value (never a hardcoded 0), and a
  positive-capable range targets +30 mV (capped).
- Live gate: `ARC_POWER_AUTO_OC_LIVE=1` at runtime or embedded at build time,
  plus elevation; there is no debug-build requirement for a live-enabled
  package. Mock hosts run a labelled, no-write simulated preview; the live run
  applies and genuinely soaks each step. A normal release build hides the
  button; a package built with the flag exposes it when elevated.
- Artifact errors, TDR/device-removed and WHEA are all checked during every
  soak. No artifact signal means no pass claim.

## Stress checks

- **WHEA**: counts are **since the run started**. Neither current producer
  emits `baselineErrorCount`, so the delta form (`errorCount -
  baselineErrorCount`, floored at 0) equals the run count today. The report
  keeps `wheaErrorCount`/`wheaDelta`; a step fails (`whea`, sweep abort) on any
  count > 0. The delta stays in place so a future producer that reports a
  lifetime total plus a baseline keeps working.
- **TDR / device-removed**: `GetDeviceRemovedReason` is checked at the top of
  every workload submission (before the event-query `Busy` gate, so a hung
  device cannot spin unanswered) and again after each batch is flushed. A
  non-zero reason increments `tdrCount`, stops the submit thread, and aborts
  the run with reason `tdr`. A failed `GetData`/`Map` carrying a DXGI
  device-loss HRESULT is the fallback signal.
- **Artifact integrity**: the workload writes a deterministic 64-row band
  into its own 3072-row stress target, copies that band to a staging texture,
  maps it back and compares it with the CPU-generated pattern. The band rotates
  each probe, so successive checks cover different rows without reading the
  whole target. During a VRAM step the probe runs on **every submission**
  (interval 1); standalone/long windows keep the cheaper default of one probe
  every 8 submissions. A mismatch increments `artifactErrorCount` and aborts
  with reason `artifact-error`. `artifactChecks` counts completed readbacks, so
  **zero means "not measured", not "clean"**.
  **Coverage is bounded and is stated as such:** the probe sees a 64-row band
  of its own target, not the user's screen, the game's frame, or any video /
  decode surface. A full 3072-row readback was rejected for VRAM windows: it is
  36 MiB per probe, and at every submission it would add a GPU->CPU copy and
  compare to a memory-bandwidth-bound load, changing the thing being measured.
  Passed rows report the measured coverage (`N checks, X/s`); the persisted
  stability report carries the same `probeCoverage` counts. A clean probe means
  "no artifact was observed by the stress probe", never "no visual corruption
  exists".
- **Workload health**: when the workload is active but its submit thread
  finished early, or `workloadErrors` grew after the run started, the run
  aborts with reason `workload-error`; a dead thread is never advertised as
  active. Monitor-only runs keep the existing `no-workload` outcome and are
  not turned into failures.
- The three new abort reasons are `tdr`, `artifact-error` and
  `workload-error`. Their counts are top-level status/report fields; they are
  not duplicated inside `abortDetails`.
- The runner treats any non-zero `tdrCount`, `artifactErrorCount`, WHEA delta
  or threshold breach as a failed step, and **requires `artifactChecks > 0`
  before passing a step**; a passed Stability report with zero checks is not
  proof of render integrity.
- **WebView2 process faults are run evidence.** When the host reports
  `gpu-process-exited` or `render-process-unresponsive` while a Stability run
  is active, it records `renderFaults: [{ kind, at, runId }]` on that run and
  finishes it as `driver-fault` - even when every workload counter is clean.
  The runner fails the row active at that moment (a fault timestamp before the
  window belongs to the previous row), then follows the normal rule: step the
  axis back, retest 60 s, keep the validated tuple or restore. With no run
  active the event is a host notice only. `renderFaults` is persisted in the
  stability report; the row detail names the kind.
- **Coverage is reported, not implied.** Each passed row states
  `N checks, X/s`; the persisted report carries `probeCoverage`
  (`checks`, `checksPerSec`, `windowSec`).

## Stages and defaults

1. **PL stage** (stock core/voltage): one target, the **device maximum**
   `range.max` (the user-approved power envelope). Applied together with the voltage step, then **one 5 s** window.
   Skipped when the live value is already at max. A failure keeps the live PL
   and continues; a thermal abort (>85 °C) stops the sweep and restores stock.
2. **Voltage stage** (stock core, chosen PL): positive offsets are part of the
   feature. If `controls.gpuVoltOffset` and `range.max > 0`, the target is
   **+30 mV** capped by `range.max` - applied with the PL step, then the same **5 s** window. A negative-only
   range keeps the bounded **-10 mV** sweep from the live value to
   `max(range.min, -200 mV)`. This -200 mV is Auto Tuning's sweep bound for
   every family, not the slider floor: the exposed floor is Alchemist
   (A-series) **-200 mV in both modes**, Battlemage (B-series) **-500 mV
   Stock / -800 mV Advanced**. A failure steps back to the last good value and
   continues to core.
3. **Core stage** (chosen PL/voltage): raise `gpuFreqOffsetMhz` in **+25 MHz**
   steps to `min(200, range.max)`. The whole ramp runs inside **one continuous
   Stability session** - `start` once before the first step, every step windows
   that same run, `stop` once after the last step - so a step can never collide
   with the previous run's terminal-but-still-active native slot. Each step
   windows **20 s**; an apply failure or a window without sample/artifact proof
   ends the ramp at the last passing step. A TDR/device-removed or thermal
   event is fatal to the whole sweep. An artifact mismatch or WHEA that ends a
   step window is a failed step: the ramp stops at the last passing value and
   that tuple is validated, instead of killing the run.
   The highest passing step is then re-validated for **60 s**. If it fails, the
   previous passing step is re-tested for its own 60 s (bounded to 2
   step-downs) and that value becomes the result.
   The core stage only starts from the driver **STOCK** VF curve: the scalar
   core offset and the VF curve share one tuning surface on this driver, so a
   non-zero offset re-solves the whole curve and a custom curve cannot survive
   the sweep. A divergent live curve refuses the run before any write (see the
   shared-surface rule below).

Each stage journals before every apply, verifies every read-back, soaks for its
own window (PL+voltage 5 s combined, core 20 s windows) and returns the captured
pre-sweep tuple on every exit path. Every standalone soak (PL, voltage, a final
validation that does not feed VRAM) is **joined** - cancelled/awaited once it
reports a terminal state - so the next `start` never races the previous native
slot. A foreign Stability run that is still running when the sweep starts
refuses the run before any write with
`A Stability Lab run is already active. Stop it before running Auto Tuning.`

Restore/mode rules:

- The restore re-applies the captured pre-sweep tuple **including the raw VF
  curve that was applied when the sweep started**. A core sweep never writes a
  curve, so it restores the captured points absolutely
  (`{ vfCurve, vfCurveBaseline: live }`) and never sends
  `vfCurveResetToDefault` (that flag writes the driver's own STOCK curve). The
  driver only accepts a curve write at zero core offsets, so the order is
  zero offsets -> absolute curve write -> re-apply the offsets.
- A successful core sweep re-applies the same captured curve after the profile
  is activated (activation rewrites the scalar controls) and fails closed into
  the restore path if it cannot.
- The OC mode is restored to the mode observed **immediately before this run**
  (read live at run start), not a hard-coded `stock`.
- **Refusal ordering.** The curve refusal is evaluated from FRESH live state
  before the advanced-mode promotion and before the waiver, so a curve that
  became custom after the modal opened changes nothing: no mode write, no
  journal, no restore path, only the refusal message.
- **Bounded start retry.** Every Stability start retries a busy native slot a
  bounded number of times (a terminal status can be published just before the
  slot is released). A final validation that still cannot start stops the sweep
  with `The final validation could not start: the previous Stability Lab session
  is still active (...)` and restores, instead of reporting a pass.
- **Shared tuning surface (core offset vs VF curve).** Writing a non-zero
  `gpuFreqOffsetMhz` re-solves the entire VF curve (live: stock 3210 MHz ->
  3360 MHz at +150 MHz). Core Offset therefore requires the driver stock curve:
  before any write the live curve is compared with `vfCurveDefault` (identity
  within the 150 mV origin tolerance) and a divergence refuses the run with
  `Core Offset needs the stock VF curve — the current curve is custom (top
  3360 MHz vs stock 3210 MHz). Reset the VF curve to stock first.` — no journal,
  no writes, no mode change, including when the divergent curve comes from an
  applied/active VF profile. The VF scan keeps the opposite precondition (zero
  core offsets for every curve write).

The saved core profile is named exactly **Auto OC** and includes
`{ powerLimitW, gpuVoltOffsetV (if used), gpuFreqOffsetMhz, fanMode: 'auto' }`
and `ocOnBoot: false`. The core ramp is **+25 MHz steps to +200 MHz**
(`min(200, range.max)`). A re-run updates the same named profile.

## VF target modes

The VF tab is **Overclock | Undervolt** only. There is no scalar voltage write
in either flow: the driver accepts frequencies at stock voltage rungs, so the
+30 mV intent is expressed as a **monotone frequency lift** derived from the
STOCK curve mapping (frequency at voltage+30 mV, capped by the next rung). The
saved VF profiles are **curve-only plus PL/VRAM/fan**; they never contain
`gpuVoltOffsetV`. The result line reports the measured `gpuVoltageV` effect
when the sensor exists, otherwise the derived effect is labelled.

- **Overclock:** applies the curve-only +30 mV lift, then runs the per-point
  frequency sweep and the combined 60 s validation. The saved profile is
  **Auto OC VFCurve**. Progress rows: power limit, stock baseline, one per VF
  point, validation, VRAM.
- **Undervolt:** candidates are `k*`, `k*−1`, `k*−2`, … (max 4 or the rung
  floor). Each candidate lifts the candidate rung and every rung through the
  anchor to the next stock frequency, applies it, settles 3 s, runs an 8 s
  window, and keeps the lowest-voltage candidate that maintains the stock clock
  inside the baseline noise band. A candidate that loses more than the band
  stops the walk. The winner then runs one 60 s validation, one 60 s
  confirmation, and is saved/activated as **Auto UV VFCurve**. Rows are only
  baseline/candidate/validation/confirmation; there is no OC ladder or
  bisection on this page. The claim reports the measured/derived mV reduction
  and the clock held.
- **Result copy:** exactly
  `Tuning Finished: Following Settings found as Stable: +150 MHz Core, 2475 MHz VRAM @ +30 mV`
  (core), `…: curve 3240 MHz, 2475 MHz VRAM @ +30 mV` (VF Overclock), or
  `…: +0 MHz Core, 2475 MHz VRAM @ -48 mV` (Undervolt), followed by
  `60 s each step; not a game-stability guarantee`.
- **Restore Default Settings** is available on every mode page. It works even
  while preflight is failing: it zeroes the core offsets, writes the driver
  STOCK curve, restores default PL/VRAM, sets stock OC mode, verifies each
  read-back, clears the journal, and refreshes preflight.
- **Curve adoption:** every curve write produced by Auto Tuning uses a ±50 MHz
  top allowance for the driver's own re-solve. Count/order/range must stay
  valid; requested → effective deltas are recorded. Auto Tuning profiles carry
  `vfCurveAutoTuned: true`, so profile apply and activation use the same rule
  and report `adopted-upward` with the drift. Manual profiles keep the strict
  upward rule, and drift beyond ±50 MHz is refused with a re-run prompt.
- **Legacy compatibility:** old profiles that carry a custom curve plus scalar
  offsets are applied by bracketing: zero offsets → write curve → re-apply the
  stored offsets, with both read-backs verified. A failed step refuses the
  profile and leaves the journal/boot gate in place.

## VRAM stage (Phase C)

- Both tabs run one shared final stage after the core/VF validation: raise the
  VRAM clock from the live value to `min(2500, range.max)` in **25 MHz** steps.
  The capability range/units are read at runtime: a whole-MHz range is used
  as-is and a GTS-shaped range converts x1000; the product never assumes the
  sample B580 range.
- Each 8 s step journals → applies `{ vramFreqOffsetGts }` → verifies read-back
  → settles 3 s → runs an 8 s window (samples > 0, artifact delta > 0, no
  TDR/WHEA/threshold, ≤85 °C). The observed memory clock is informational.
- A VRAM step fails when the observed memory clock does not move by at least
  half a step, and when `vramAllocationComplete` is false: a clock that never
  moved (or a workload that never reached its allocation) proves nothing.
- The stage runs on the **same continuous Stability session** as the final
  validation (Core: PL → voltage → one core-ramp session → final validation +
  VRAM on one session; VF: PL/voltage → points → validation → VRAM). No second
  session or resume gap for the validation/VRAM pair.
- A failed step steps back to the last passing value and runs a **60 s
  confirmation** there. A failed confirmation steps down one passing step and
  retries, bounded to **2 step-downs**. If no value confirms, stock VRAM is
  restored and reported; the core/VF result is still kept and the run succeeds.
  A full-pass ramp still confirms the top value for 60 s. The value left
  applied is always the last confirmed value (or stock); a confirmation failure
  only lowers VRAM.
- TDR/device-removed in a VRAM window is **fatal**: the run aborts and
  restores the whole tuple. Artifact, WHEA, threshold and over-temperature
  failures remain a step-back that ends the VRAM stage. A window whose session
  ends with abort reason `artifact-error` (or `whea`) is classified from that
  reason even when the terminal counter snapshot is still zero; the row reads
  like the other step failures (`Artifact spotted at 2500 MHz — going back to
  2475 MHz and retesting for 60 s.`) instead of an elapsed-milliseconds
  diagnostic. A cancelled VRAM window writes the captured stock VRAM value
  back before unwinding.
- Read-back / restore / journal failures keep their fatal semantics and restore
  the whole pre-sweep tuple. Progress rows show the requested MHz, observed
  memory clock + delta, °C and PASS ✓/✗/—; confirmation rows are labelled
  **60 s confirm**. The plan row is
  `VRAM <stock> → <target> MHz in 25 MHz steps (8 s each)`, and the result
  line reports the effective confirmed MHz (or "stock — no step confirmed").

## Live run (2026-12-01, Arc B580, earlier 75 s-step build)

- **Envelope:** maximum power limit (raw 114 / 247.4 W), **+30 mV** voltage,
  core **+25 / +50 / +75 / +100 / +125 / +150 / +175 / +200 MHz**.
- All six core steps passed real 75 s Stability soaks at 67-72 °C with WHEA,
  TDR and artifact checks clean (that build used 75 s steps; the shipped plan
  uses 20 s windows - see the re-validation below).
- The profile was saved as **Auto Tuning** (core +150, PL 114, voltage +30,
  fan Auto), the journal was cleared and the stock tuple was restored (offset
  0, PL 100, voltage 0); OC mode returned to stock.
- **Caveat:** the PL and voltage stages were **skipped** in this run - the
  interrupted prior run had already left max PL and +30 mV applied, so both
  stages were already at their targets. The core sweep therefore ran at that
  safe envelope. This is **not** a clean PL/voltage-stage validation; a staged
  run from stock (PL apply + soak, then +30 mV apply + soak, then core) is the
  next live gate.

## Live re-validation (2026-12-01/02, adopted VF + Core Offset)

Host: Intel Arc B580, elevated debug host with `ARC_POWER_AUTO_OC_LIVE=1`
(`staged-pl-voltage-core+vf-curve`, `preview:false`), driven through the real
Auto Tuning modal over CDP.

### VF Overclock pass (successful, adopted)

- Start: stock curve (top 3210 MHz), PL raw 100, offsets 0, OC mode stock, no
  active profile.
- PL stage read back **247.4 W** (raw 114); voltage stage **+30 mV**.
- All four points were adopted; final curve top **3240 MHz**
  (1020/1730/2090/2450/2950/2990/3080/3200/3240/3240).
- Final validation **60 samples / 51 artifact checks**; VRAM 7 x 10 MHz steps
  plus the combined 60 s validation at **2445 MHz (60 samples / 49 checks)**.
- Applied: adopted curve, +30 mV, PL 247.4 W, VRAM 2445, OC mode advanced,
  profile `auto-tuning-pci-0x00008086-0x0000e20b-3-0.0-vf` active; journal
  null.

### Core Offset pass (successful, +150 MHz)

- Start: **stock curve** (the earlier failed run had reset it), +30 mV, PL
  247.4 W, VRAM 2445, OC mode stock, no active profile, journal null. PL,
  voltage and VRAM were skipped by the plan (already at their targets).
- The ramp ran in **one continuous Stability session**: +25/+50/+75/+100/+125/
  +150 MHz, six **20 s** windows, all passed at 60/63/67/67/68/68 °C.
- Final validation **+150 MHz, 60 s, 40 artifact checks**, passed at 62 °C; no
  step-down was needed.
- Applied: core **+150 MHz**, +30 mV, PL 247.4 W, VRAM 2445, OC mode advanced,
  profile `auto-tuning-pci-0x00008086-0x0000e20b-3-0.0-150mhz` active; journal
  null.
- The live curve after the run is the stock shape re-solved with the offset
  (top **3360 MHz**). That observation is the reason for the stock-curve
  refusal above: the driver will not hold a custom curve under a non-zero core
  offset.

Crash recovery (**stock restore not yet wired to boot**): the pending-journal
boot gates are wired - native `main.rs` skips the boot profile apply and reports
`PreflightBlocked`, and the compatibility window/`--boot-apply` paths use the
read-only probe - but no stock restore runs yet.
`auto_oc::recovery_action` compares the live core offset, raw PL
(percent-shaped on Battlemage), raw voltage and frequency against the journal's
stock tuple. It restores stock when any recorded stock value differs (small
float tolerance) or the live core offset is non-zero/unreadable, and clears
only when the whole tuple matches (or the journal is completed/absent). Legacy
journals written before the staged stock fields have no PL/voltage baseline and
keep the old core-only rule; a legacy crash during the PL or voltage stage is a
documented limitation.

## Modal

- Button in the Tuning Controls header: **Auto Tuning**.
- Compact dialog: title **Auto Tuning** + mode badge (no subtitle/scope line),
  a collapsed preflight summary that expands to the full check list (gates + optional
  stage status), the dial with the chip/caption/step band, four telemetry tiles,
  the Stage/Value/Result/°C/Health table behind **Details**, one profile line +
  one save/restore verdict line, a one-line disclaimer and a Refresh / Run preview
  (or Run Auto Tuning) / Close footer.
- Esc closes when idle; while running it asks to cancel (which restores stock).
- Focus is trapped inside the modal; the Tuning page stays visible behind.
- Mock: PREVIEW badge and a simulated staged run (no writes). Live: READY only
  when the gate is enabled.

## Contract additions

`VfScanCapture` gains `targetMode: 'overclock' | 'undervolt'`,
`offsetV`, `offsetRange` and the raw `vram` capability/state;
`VfScanStatus` gains `voltageRequestedMv`/`voltageEffectiveMv` (scalar
offset), `vramEffectiveMhz`, `vramStockMhz` and `vramValidated`;
`VfScanRow` gains optional `requestedShiftMv`/`effectiveShiftMv` on
voltage rows, `observedMemMhz`/`deltaMemMhz` and `confirmation` on VRAM
rows. The VF profile carries the effective `gpuVoltOffsetV`.
`AutoOcStatus` gains the same VRAM effective/stock/validated fields and
`AutoOcProfile` gains `vramFreqOffsetGts`; `AutoOcBaseline` and the durable
journal add the raw stock VRAM clock.

`StabilityRunStatus` and `StabilityReport` gain:
`tdrCount?: number`, `artifactErrorCount?: number`, `artifactChecks?: number`
and (on the report) `workloadThreadFinished?: boolean`.

The native runtime always emits the counters; legacy or foreign reports that
lack them keep their exact shape (the contract serializes the fields only when
a finite, non-negative value / boolean is present). The Electron mock omits
them instead of writing zeros, because native zeros are measurements and mock
zeros would be a false "clean" claim. The workload health counters, the
`workload-error` abort, and the Auto Tuning `artifactChecks > 0` gate are covered
by fake-workload tests.

## Tests

- Pure planner: stage plans for PL/voltage/core, caps, skips, unsupported
  voltage.
- Runner: stage failure continues/ends correctly; step-back per stage; restore
  and journal; cancel; thermal/TDR/artifact failure.
- Native: workload fake seams for device-removed, artifact mismatch, an early
  finished submit thread and grown `workloadErrors`; runtime status/report
  fields (`tdrCount`, `artifactErrorCount`, `artifactChecks`,
  `workloadThreadFinished`); contract validation including oracle-generated
  fixture cases for the new report fields.
- VRAM: planner units/cap/step/degenerate/skip cases; both runners cover a
  full-pass ramp with one combined 60 s validation, a failed step reverting to
  the last good value, no-step-pass keeping stock, effective value in the saved
  profile, retained core/VF results, one continuous session, and a fatal
  apply/read-back failure that restores.
- UI: mock WebView2 probe opens the modal, runs the preview through the staged
  plan, and asserts the result table and no exceptions.

## Non-goals

- VRAM voltage tuning.
- Live package validation of the VRAM stage (scheduled separately).
- Native second window.
