# Auto Tuning: modal, staged PL/voltage/core, stress checks

> 2026-12-10: Corrected the staged constants to the shipped code: core cap 175 MHz, separate 5 s PL and voltage windows (10 s total), VRAM 25 MHz steps to 2500 MHz with a 3 s settle and 8 s window; removed stale VF Overclock claims.

Status: renderer half implemented (2026-12-01); native owned sweep still gated off.
Supersedes the card-only surface.

Implemented now (renderer):

- `pure/auto-oc.ts` plans the three stages in order: **power limit = the
  device maximum** (one step; skipped at max), **voltage = +30 mV** when the
  range allows positive offsets (one step, capped by `range.max`; a
  negative-only range keeps the bounded -10 mV sweep to
  max(range.min, -0.2 V)), and **core offset +25 MHz steps to
  min(175, range.max)** (first step +25 MHz). Every candidate snaps to the device step grid so the
  planned value is the value the setter verifies. Soak windows are **per
  stage**: PL and voltage each get their **own 5 s** window (10 s total), core **20 s** per step, and the VRAM path runs **25 MHz to 2500 MHz** in 8 s windows (3 s settle) followed by **one combined 60 s validation** of the full tuple (carried on the stage plan and used for the Stability run's `durationSec`). It classifies the
  TDR/artifact/WHEA/thermal soak failures and gates a "passed" verdict on
  `artifactChecks > 0` - no artifact probe, no pass.
  WHEA: the current native and Electron monitors count records **since the run
  started** and do **not** emit `baselineErrorCount` (treated as 0). The
  classifier keeps the delta form `max(0, errorCount - baselineErrorCount)`
  for future producers; with today's producers that is simply the run count,
  and a count is only labelled "pre-existing" when a baseline > 0 is present.
  A native `outcome: 'warning'` is classified by the host failure taxonomy
  below: a `benign` warning is a pass with a host note, a `setting` warning
  stays stage-local (step back), an `inconclusive` warning stops the ladder and
  is reported **not verified**, and a `fatal` one aborts and restores. A legacy
  host that publishes no class keeps the old stage-local behavior exactly.
- `auto-oc-runner.ts` runs the stages, journals before every apply, verifies
  every read-back, steps back per stage (PL/voltage continue, core ends the
  sweep) and, on an unsuccessful run, restores the captured pre-sweep tuple
  before clearing the journal. A successful run defers the apply
  (`deferApply`): the tuned tuple stays live, the journal is retained and the
  **Auto Tune Result** fly-in decides - **Apply tested** / **Apply safer
  step** commit the tested (or one-step-safer) tuple, while **Dismiss** closes
  only a preview or a proven reset (a live result is never discarded by
  dismissal). The comparison rows and the safe target come from
  the pure `pure/auto-tuning-apply.ts`.
  Any soak `state !== 'running'` is terminal; `thermal-abort`, `tdr`,
  `aborted`, `timeout`, `unavailable` and `no-workload` abort the whole
  sweep (`failed` and a `setting`-class `warning` remain stage-local; an
  `inconclusive` window stops the ladder instead of stepping down, and a
  `fatal` one aborts). A **slow window** -
  `workload-hung`/`workload-stalled`, or the renderer's own stale-feed
  watchdog - is **step-local on every path** (`isAutoOcSlowWindowOutcome`):
  it ends that step, the stage steps back and the sweep continues, instead of
  one slow window aborting + restoring everything. `artifact` stays step-local
  on the continuous core ramp; `whea` is FATAL in the host taxonomy, so a
  WHEA-classified ramp window aborts and restores the sweep (the fatal check
  runs before the soft-step branch). A soak that never reports a terminal
  state is cancelled and classified `timeout` rather than accepted.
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
- The saved core profile is named exactly **Auto OC**, is **bound** (saved with
  `deviceKey`/`deviceName`) and has a device-scoped id
  (`auto-oc-<sanitized key>`); the VF profile is **Auto UV**
  (`auto-uv-vfcurve-<sanitized key>`). Both activate through the normal
  bound-profile path and two GPUs cannot collide.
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
Automatic stock restore is also wired (2026-12-30): `auto_oc_journal` and
`main.rs` run `recover_auto_oc_journal_bounded` on boot (elevated, non-mock
boot-admission path, before `host_boot_apply`), on shutdown/close-failure, and
on WebView-fault takeover; an unelevated start leaves a pending journal for a
later elevated start (see the crash-recovery section).

Restore verdicts: the runner sets `phase: 'failed'` when the restore could not
be verified (outranking cancellation), and the modal's toast checks `restored`
before the phase, so a failed restore is never announced as "restored". The
result section surfaces `profileSaved`, `journalCleared` and `modeRestored`;

Restore safety rules: the `restoring` journal entry is best-effort (a failed
write never blocks the restore), a failed step-back fails closed (no profile is
saved from a tainted sweep), and a throwing restore keeps its error detail in
the final message.

The gate scope string is `staged-pl-voltage-core+vf-curve` (PL + scalar
voltage + core offset + VF curve). The Auto Tuning button is present in every
build kind, and a release build can run the staged core sweep when Arc Power is
elevated. **VF Overclock was removed on 2026-12-08**; the VF tab now offers
Undervolt only, so the VF overclock details below are historical. A mock host
remains write-free. The shipped default is enabled.

**Historical VF Overclock (removed 2026-12-08):** the VF clock was
informational. After PL, the removed runner captured an 8 s STOCK baseline and
recorded each step's observed max clock and delta; a target/clock difference
never failed or held a point. A point passes on an accepted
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

Not implemented here: there is no native orchestrator; the renderer-run staged
sweep is the live path, and its B580 passes are recorded in
`docs/auto-oc-b-series.md`. A clean staged run from stock remains the next live
verification, not a code switch. The native Stability stress checks are
implemented: `tdrCount`,
`artifactErrorCount`, `artifactChecks` and `workloadThreadFinished` ride the
live status and the persisted report, and a dead workload thread or grown
`workloadErrors` aborts the run as `workload-error`.

## Decisions

- The Tuning Controls header gets an **Auto Tuning** button. It opens an **in-app
  floating modal** above Tuning (not a second OS window). The existing
  bottom-of-page card is removed.
- Sweep scope: **core offset + power limit + scalar voltage offset + the
  optional VRAM clock stage** (the VRAM checkbox is on by default).
- Voltage is **scalar `gpuVoltOffsetV` only**. If the driver does not expose
  it, the voltage stage is skipped and the value is **omitted** from the
  profile; a supported stage that fails a step holds its last good value. The
  stage always starts from the live value (never a hardcoded 0), and a
  positive-capable range targets +30 mV (capped).
- Live gate: elevation on a real host, with no build-kind or
  environment-variable request, so a release build is live-enabled by default.
  Mock hosts run a labelled, no-write simulated preview; the live run applies
  and genuinely soaks each step. The button renders in every build kind and the
  preflight refusals still block a run.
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
  (interval 1), and the Auto Tuning **Undervolt session** asks for the same
  cadence so its 24 s candidate windows and its 60 s combined validation carry
  checks. The 8-submission default is NOT a real saving for those windows: a
  wall-clock bound (`PROBE_MAX_GAP_MS`, 1500 ms) already caps readbacks at one
  per 1500 ms, so the countdown only delays the first check and thins the rest
  exactly where coverage matters; a fresh workload with
  no recorded check yet probes on its next submission instead of waiting out a
  whole interval. A mismatch increments
  `artifactErrorCount` and aborts with reason `artifact-error`.
  `artifactChecks` counts completed readbacks, so **zero means "not measured",
  not "clean"**. The readback is asynchronous: the workload orders its band and
  oracle copies, ends a dedicated query and polls it (without flushing) on
  later submissions, and maps a double-buffered staging slot only after that
  query signals, so a probe costs the submit thread a copy and a poll instead
  of a queue drain (`PROBE_READBACK_SLOTS` is also the cap on outstanding
  readbacks). The workload publishes `workloadProbeInFlight` /
  `workloadProbeWaitMs` for the map window, `workloadProbeInterval` and
  `probeWaitMsMax` so a stored run is diagnosable offline, and the
  `workload-stalled` watchdog still aborts a probe that outstays its 5 s
  budget.
  **Coverage is bounded and is stated as such:** the probe sees a 64-row band
  of its own target plus a 256x64 exact-ALU integer oracle drawn into the same
  check and read by its own 64 KiB map (its integer result is compared
  byte-exactly, so a compute miscompute fails the check instead of passing
  silently), not the user's screen, the game's frame, or any video / decode
  surface. `probeCoverage.computeOracle` says
  `exact-alu` when the oracle ran and `not-measured` when it did not. A full 3072-row readback was rejected for VRAM windows: it is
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
- **WebView2 process faults are run evidence, and they are INCONCLUSIVE.**
  When the host reports `gpu-process-exited` or `render-process-unresponsive`
  while a Stability run is active, it records `renderFaults: [{ kind, at,
  runId }]` on that run and finishes it as `render-fault` - even when every
  workload counter is clean. `render-fault` is deliberately DISTINCT from
  `driver-fault`: the UI process failed, so the host taxonomy files it as a
  host measurement gap (`inconclusive`), while a REAL Display driver fault
  from the WHEA display lane stays `driver-fault`/fatal. The runner marks the
  row active at that moment `unverified` (a fault timestamp before the window
  belongs to the previous row), stops the ladder there (no further
  step-downs) and restores the pre-sweep tuple; the terminal copy says "not
  verified". With no run active the event is a host notice only.
  `renderFaults` is persisted in the stability report; the row detail names
  the kind.
- **Coverage is reported, not implied.** Each passed row states
  `N checks, X/s`; the persisted report carries `probeCoverage`
  (`checks`, `checksPerSec`, `windowSec`). The row also carries the window's
  load evidence: checks/s, unique-DRAM GB/s and the workload's frames in flight
  (`workloadUniqueBytes` delta over the window, `workloadUniqueBytesPerSec`
  as a named fallback, `workloadFramesInFlight`).
- **A window that was not stressing the GPU is never a pass.** If the whole
  window stayed under `AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC` (50 GB/s of
  unique traffic, ~11 % of the B580's 456 GB/s peak) while the GPU was busy
  (~100 % 3d), the window is **inconclusive** - "the workload was not
  stressing the GPU" - and the step fails and steps back. A 50 W / 20 GB/s soak
  is never reported as a validated tuning.

## Host failure taxonomy

The Stability host publishes an **additive** failure taxonomy beside the
legacy outcome; the full class table, condition table and persistence rules
live in `docs/tuning-safety-model.md`. The Auto Tuning runner consumes it as
follows.

- **Classes and precedence:** `pass < benign < inconclusive < setting <
  fatal`. The effective class is the maximum of the declared
  `verdictClass` and every published `verdictReasons[].class`; the renderer
  never downgrades host evidence.
- **`benign` is a pass WITH a note.** The row stays `passed` and displays the
  host note (also in its title), the candidate is kept, and no failure is
  counted. A benign copy-engine gap is a **note, not a stability oracle**: it
  says the host could not measure the copy engine, never that the setting was
  proven stable.
- **`setting` steps the axis back** (the legacy stage-local behavior).
- **`inconclusive` stops the ladder.** The row is `unverified`, the run
  reports **not verified**, and the pre-sweep tuple is restored. It is never
  retried and never steps down.
- **`fatal` aborts the sweep** and restores the whole tuple.
- **A host that publishes no class (legacy)** keeps every old rule exactly.

**Honest terminal states.** A run ends as **validated** (the tuple survived
its 60 s validation; `validated: true` and `finalValidatedMhz` reported),
**failed** (the setting/tuple failed and was stepped back or restored) or
**not verified** (the taxonomy stopped on an inconclusive window: the phase is
`failed` but the message says "Not verified", never "failed" as a verdict on
the setting and never "validated"; `validated`/`finalValidatedMhz`/
`keptMessage` are cleared).

**Progress terminal count rule.** The dial's denominator is the planned upper
bound while the run is in flight and the resolved row count once the phase is
terminal (`completed`/`failed`/`cancelled`), so a finished run reads
`n / n` (`autoOcDisplayTotal`). Only the count text changes: credit keeps
using the planned total and its 99 % cap, so `n / n` never implies success -
only an applied result reaches 100 %.

## Stages and defaults

1. **PL stage** (stock core/voltage): one target, the **device maximum**
   `range.max` (the user-approved power envelope). Applied alone, then its **own 5 s** window; the voltage step runs after this window and before core.
   Skipped when the live value is already at max. A failure keeps the live PL
   and continues; a thermal abort (>85 °C) stops the sweep and restores stock.
2. **Voltage stage** (stock core, chosen PL): positive offsets are part of the
   feature. If `controls.gpuVoltOffset` and `range.max > 0`, the target is a
   single **+30 mV** step capped by `range.max` - applied **after the PL window and before the core ramp**, then its **own 5 s** window; the value is retained for the rest of the run and saved in the resulting profile. A negative-only
   range keeps the bounded **-10 mV** sweep from the live value to
   `max(range.min, -200 mV)`. This -200 mV is Auto Tuning's sweep bound for
   every family, not the slider floor: the exposed floor is Alchemist
   (A-series) **-200 mV in both modes**, Battlemage (B-series) **-500 mV
   Stock / -800 mV Advanced**. A failure steps back to the last good value and
   continues to core.
3. **Core stage** (chosen PL/voltage): raise `gpuFreqOffsetMhz` in **+25 MHz**
   steps (first step +25 MHz) to `min(175, range.max)`. The whole ramp runs inside **one continuous
   Stability session** - `start` once before the first step, every step windows
   that same run, `stop` once after the last step - so a step can never collide
   with the previous run's terminal-but-still-active native slot. Each step
   windows **20 s**; an apply failure or a window without sample/artifact proof
   ends the ramp at the last passing step. A TDR/device-removed or thermal
   event is fatal to the whole sweep. An artifact mismatch that ends a step
   window is a failed step: the ramp stops at the last passing value and that
   tuple is validated, instead of killing the run. A WHEA-classified window is
   FATAL (the host taxonomy charges WHEA Fatal): the ramp aborts and the sweep
   restores the pre-sweep tuple.
   The highest passing step is then re-validated for **60 s**. If it fails, the
   previous passing step is re-tested for its own 60 s (bounded to 2
   step-downs) and that value becomes the result.
   The core stage only starts from the driver **STOCK** VF curve: the scalar
   core offset and the VF curve share one tuning surface on this driver, so a
   non-zero offset re-solves the whole curve and a custom curve cannot survive
   the sweep. A divergent live curve refuses the run before any write (see the
   shared-surface rule below).

Each stage journals before every apply, verifies every read-back, soaks for its
own window (PL and voltage 5 s each, 10 s total, core 20 s windows) and returns the captured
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
- A successful core sweep does NOT write the captured curve back over the
  newly activated profile: activation proved the saved mapping is the intended
  final state, so a captured curve is reported as one warning line and never
  keeps the journal. A failed activation still fails closed into the restore
  path.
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
  applied/active VF profile. The shared VF preflight now also refuses an
  unreadable, absent or malformed curve (mandatory VF telemetry) and a
  divergent reference for Overclock; see `auto-oc-b-series.md` section 2.
  Undervolt keeps the opposite precondition (zero core offsets for every curve
  write).

The saved core profile is named exactly **Auto OC** and includes
`{ powerLimitW, gpuVoltOffsetV (if used), gpuFreqOffsetMhz, fanMode: 'auto' }`
and `ocOnBoot: false`. The core ramp is **+25 MHz steps to +175 MHz**
(`min(175, range.max)`). A re-run updates the same named profile.

## VF target modes

The VF tab offers **Undervolt** only. VF Overclock (the per-point curve lift,
its scan-planning module and its runner) was removed in this release; legacy
curve-only Auto Tuning profiles (`vfCurveAutoTuned:true`) still apply
unchanged because the VF write itself is generic. There is no scalar voltage
write in this flow: the driver accepts frequencies at stock voltage rungs, so
the saved VF profile is **curve-only plus PL/VRAM/fan**; it never contains
`gpuVoltOffsetV`. The result line reports the measured `gpuVoltageV` effect
when the sensor exists, otherwise the derived effect is labelled.

- **Undervolt:** the Auto Tuning candidates target **−20, −40 and −60 mV**.
  Each candidate steepens the stock VF table to reach its target at the reference
  clock, applies it, settles 3 s and runs a **24 s** evidence window; the
  walk keeps the lowest-voltage candidate that maintains the stock clock inside
  the baseline noise band. The window is far above the host's own minimum run
  length (`STABILITY_DURATION_MIN_SEC` = 10 s) and keeps polling
  `VF_UNDERVOLT_TERMINAL_GRACE_MS` (2500 ms) past its own deadline, so a native
  terminal is observed instead of a stale `running` sample. A terminal
  published BEFORE the window's own duration is not evidence for THAT
  candidate, but in Undervolt it is a soft CANDIDATE failure: the failed row
  keeps the native reason, the last PASSING candidate (or the captured stock
  curve when none passed) is kept, the ladder stops, and a fresh session hosts
  the VRAM stage and the 60 s combined validation. Hard hardware events
  (`tdr`, `driver-fault`, `whea`, any `sysman-*`, device-removed) still
  abort and restore. A row PASSES only with three
  kinds of evidence: a render-integrity check (`artifactChecks > 0`), unique
  DRAM traffic above the Auto-OC 50 GB/s floor, and a peak clock that reached
  the **achievable** reference - `min(requestedRungMhz, baselinePeakMhz)`,
  within `VF_UNDERVOLT_REACH_TOLERANCE_MHZ` = 50, so a requested curve point
  above the card's boost ceiling is never the bar and a window that cannot hold
  the stock peak is not credited (no usable baseline peak = unverified). A
  VRAM window that ends the session early is a STEP failure, not a run abort:
  revert to the last passing VRAM value, prove it by read-back, and run the
  60 s combined session. A candidate or final-validation coverage-only failure
  spends one
  60 s same-tuple retest (at most `VF_UNDERVOLT_MAX_RETESTS` = 2 per run; the
  session budget is computed from that allowance and asserted under the host's
  900 s cap). The VRAM stage then runs the same 25 MHz steps on a 12 s screen
  window (a probe-cycle shortfall alone is advisory: never an error, a demotion
  or a step-back; its coverage retest is 12 s), each credited only
  after the setter's live read-back matches, with a verified step-back; the kept
  tuple gets one 60 s validation per distinct tuple (up to three) and the
  combined curve+VRAM tuple is re-read before the save. Rows are
  baseline/candidate/VRAM/validation; there is no separate confirmation row and
  no OC ladder or bisection on this page. The claim reports the measured/derived
  mV reduction and the clock held.
- **Undervolt clock diagnostics:** the error toast's **Copy diagnostics**, or
  the cleanup-pending alert's equivalent action, includes up to 32 in-memory
  baseline, candidate and validation window snapshots from that run. Each
  records the stability run ID, window and baseline mean clocks, noise band,
  comparison (null when not applicable or unmeasured), host state, outcome and
  abort reason, window-local sweep level count and slice issue, and probe-cycle
  coverage. Baseline windows report the final reference and band once computed.
  Missing values remain null; host codes and IDs outside the bounded safe form
  are omitted. These are diagnostic observations, not additional gates, and are
  not persisted by this feature.
- **Validation evidence (`validation:true`):** only an explicit FIXED-TUPLE
  validation run sets it - the standalone core final validation and the tuned
  manual-apply supervised soak. Intermediate OC stages, the shared
  final+VRAM session, the multi-tuple VRAM validation sessions and the UV
  baseline/candidate shared session stay unmarked, and the fixed-tuple start
  still requires a safe, un-overridden TDR verdict.
- **Result copy:** exactly
  `Tuning Finished: Following Settings found as Stable: +150 MHz Core, 2475 MHz VRAM @ +30 mV`
  (core) or `…: +0 MHz Core, 2475 MHz VRAM @ -48 mV` (Undervolt), followed by
  `60 s each step; not a game-stability guarantee`.
- **Recovery card:** each mode page shows one recovery action only when it
  differs from stock: **Deactivate Profile** when a profile is active and
  tuning is stock (no confirm), **Reset to default Settings** when tuning is
  non-stock with nothing active (inline confirm), or the merged **Deactivate
  Profile & Revert Settings** when both. Deactivate keeps its profile-only
  path. Reset and merged run the host-coordinated
  `tuning-recovery-transaction`: one admitted worker proves the driver's stock
  defaults by read-back, reconciles THIS GPU's active profile (removing only
  its map entry and owned legacy scalar, turning `ocOnBoot` off only when no
  adapter remains active), and clears the exact journal record it inspected
  LAST. The renderer's device key and active-profile id are hints; the host
  re-derives every decision and refuses a disagreement. The saved profile is
  kept. The card is disabled during a run, in preview (no GPU writes) and
  when the bridge method is absent or the host is mock. A success toast is
  shown only for a proven status with `readBackProven` and a settled journal;
  a timeout keeps the UI busy, never retries, and re-reads the journal with
  bounded backoff. The separate supervised reset on the Tuning page remains
  its own surface (zero offsets, driver STOCK curve, default PL/VRAM and stock
  OC mode, each read back); it is outside this modal and does not clear the
  Auto Tuning journal.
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

Deferred apply's production transaction lives in `src/renderer/auto-oc-result-operations.ts`.
The modal supplies bridge, selection and cleanup-latch boundaries; the same
transaction plans and verifies result writes, saves and verifies activation,
and fails closed rather than attempting an unguarded deferred restore. Fake-backed tests exercise this seam without contacting a GPU;
they do not constitute live hardware or UI verification.

An unresolved deferred result's final action is **Reset to Defaults**: it runs
the same host-coordinated recovery transaction as the recovery card (stock
proof, profile reconciliation, exact journal clear) for the frozen run target,
choosing the merged `deactivate-reset` when this GPU has an active profile
mapping. The action is disabled with a visible reason when the bridge method is
absent or the host is mock/preview. A proven success repaints the three value
columns with the authoritative stock read and allows closing; a refusal,
failure or timeout never claims stock, keeps the journal visible and never
retries automatically. Deferred failure restore and retry/dismiss restore
remain unavailable because they would replay the recorded pre-sweep tuple
instead of a proven stock end state, so `recoverPendingResult` stays blocked.
`recoverStock` uses the transaction only when the renderer holds an exact
pending record. No restored verdict is claimed by the renderer. The journal is
retained exactly until the host settles it; the next boot may attempt recovery. Core deferred activation also retains the journal whenever the captured
VF curve has at least two points, without checking whether restoration is needed. Normal sweep cancellation and finalization
remain separate paths; this restriction does not establish their concurrency
safety.

Deferred result application accepts a written search-admission result using the
native resolved-top allowance: a successful driver-adjusted read-back must be a
valid native table of the requested count and have a top no more than 50 MHz
above the requested top. Per-point frequency and common-voltage-origin bounds
are intentionally not re-imposed on this native-adopted write. A refusal, no-op,
missing read-back, or cleanup latch never proves an apply. The verified table,
not the requested draft, is saved and reported; a safer or driver-adjusted
table is not described as independently re-tested. An exact live match needs
no curve write. An already-live skip keeps its stricter common-origin proof,
including a 1 mV residual bound. A failed deferred apply is never reported as
restored without a host-coordinated recovery, and a post-write VF mismatch does
not offer Retry Apply because it could repeat a hardware write.

VRAM TDR recovery exposes each combined core/VRAM retest as its own 60-second
row. The initial TDR row is retained; a later stale-feed failure is classified
from that retest's evidence, not from the earlier TDR. These are fixture-backed
behavioral contracts, not evidence that any particular live GPU experienced a
specific failure.

## VRAM stage (Phase C)

- The core and Undervolt paths run one shared final VRAM stage after their own
  validation: raise the VRAM clock from the live value to `min(2500, range.max)`
  in **25 MHz** steps.
  The capability range/units are read at runtime: a whole-MHz range is used
  as-is and a GTS-shaped range converts x1000; the product never assumes the
  sample B580 range.
- Each step journals → applies `{ vramFreqOffsetGts }` → verifies read-back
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
  core **+25 / +50 / +75 / +100 / +125 / +150 / +175 / +200 MHz**
  (historical; the shipped cap is +175 MHz).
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

Host: Intel Arc B580, elevated debug host (with the then-required
`ARC_POWER_AUTO_OC_LIVE=1` build request, since removed) on
`staged-pl-voltage-core+vf-curve` with `preview:false`, driven through the real
Auto Tuning modal over CDP.

### VF Overclock pass (successful, adopted — historical, mode removed 2026-12-08)

- Start: stock curve (top 3210 MHz), PL raw 100, offsets 0, OC mode stock, no
  active profile.
- PL stage read back **247.4 W** (raw 114); voltage stage **+30 mV**.
- All four points were adopted; final curve top **3240 MHz**
  (1020/1730/2090/2450/2950/2990/3080/3200/3240/3240).
- Final validation **60 samples / 51 artifact checks**; the then-current VRAM
  ladder (seven earlier-generation steps) reached **2445 MHz** plus the combined
  60 s validation (60 samples / 49 checks). The shipped stage uses **25 MHz
  steps to 2500 MHz** with a 3 s settle and an 8 s window.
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

> 2026-12-30 correction: automatic stock restore is now wired.
> `auto_oc_journal` and `main.rs` execute `auto_oc::recovery_action` through
> `recover_auto_oc_journal_bounded` on the elevated, non-mock boot path (under
> boot admission, before `host_boot_apply`), on shutdown/close-failure, and on
> WebView-fault takeover, each under the single tuning-recovery admission. An
> unelevated start leaves a pending journal until an elevated start; the live
> B580 boot-recovery pass remains a desktop gate.

Crash recovery (stock restore wired to boot, shutdown and fault recovery): the
pending-journal boot gates skip the boot profile apply and report
`PreflightBlocked` on an unresolved or failed recovery, and the compatibility
window/`--boot-apply` paths use the read-only probe.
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
  one save/restore verdict line, a one-line disclaimer and a Refresh / Run test
  (or Run preview) / Close footer.
- Esc closes when idle; while running it asks to cancel (which restores the
  pre-sweep settings).
- Focus is trapped inside the modal; the Tuning page stays visible behind.
- Mock: PREVIEW badge and a simulated staged run (no writes). Live: READY only
  when the gate is enabled.

## Contract additions

(The `VfScan*` capture/status/row additions below belong to the VF Overclock
runner that was removed on 2026-12-08; they are kept as history.)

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
- Host failure taxonomy: fake-API runner cases for a benign noted pass, an
  inconclusive stop (no step-down, pre-sweep restore, unverified row), a
  setting step-down, a fatal abort and a legacy host without a class; pure
  row/cause and progress tests; native contract/runtime fixtures for the
  emitted class, reasons and segment summary. Fake/fixture only - no live GPU
  proof.
- UI: mock WebView2 probe opens the modal, runs the preview through the staged
  plan, and asserts the result table and no exceptions.

## Non-goals

- VRAM voltage tuning.
- Live package validation of the VRAM stage (scheduled separately).
- Native second window.
