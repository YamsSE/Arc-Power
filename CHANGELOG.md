# Changelog

## 1.4.0-preview — 2026-12-10

### Major Fixes
- ASR: a hidden game pointer no longer leaves the last cursor sprite (spinner) on screen. Cursor sampling is tri-state — hidden (`SetCursor(nullptr)`), uninformative (own blank / suppressed / null), or a real shape; hidden clears the cached shape.
- ASR: the 50 ms `SendMessageTimeout` cursor ask moved off the host/hook thread onto a `ThumbnailCursorAsker` worker with a monotonic revision; the window procedure only requests and applies. Removes a per-mousemove input-lag stall.
- ASR: enlarged cursor aligned with the real pointer — closed-loop warp (integrate from the observed event, `GetCursorPos` readback after each `SetCursorPos`) and nearest-pixel rounding instead of flooring (≤ 0.5 source px in fit/stretch/cover).
- Tray: a deliberate right-click after the menu was closed by clicking elsewhere is no longer swallowed. Suppression is bounded to 250 ms, applies only inside the tray icon rect, and clears on focus-gained and on open.
- Tuning page repaints from the driver after an automatic revert; stale "Applied" markers clear (a reverted VRAM clock no longer reads "2484 MHz Applied").
- A control the supervised re-read cannot answer is shown as "—" / "Driver unavailable" with Apply withheld, instead of showing a stale value.
- Countdown and polling timers no longer freeze when the window is minimised or occluded (shared WebView browser args; Electron `backgroundThrottling: false`).
- Validation windows no longer abort as "not-stressing" on the old 65 % power floor; the floor is 0.35 of the applied watts limit, scaled by workload intensity (0.25–1.0).
- Validation load decisions use the raw check rate (`probeCoverage.checksPerSecRaw`); the display-rounded value could flip the verdict.
- A since-start published rate can no longer stand in for a window's load; such a window now fails as `unmeasured-throughput`.
- Undervolt: a VRAM step that passed while the session later recorded a fault is now caught and stepped back.
- Undervolt: a successful coverage retest now marks the row passed.
- Undervolt/Stability: session start retries on `ALREADY_ACTIVE` (5 attempts, 250 ms).

### Additions
- `loadProfile` run option (`soak` default, `curve-sweep` opt-in); invalid values are refused.
- Native curve-sweep workload (H → M → L → M, 1000/500/225/500 ms) with a coverage verdict requiring ≥ 8 samples, ≥ 3 levels, ≥ 500 MHz spread.
- New stability evidence fields: `loadProfile`, `workloadProfile`, `workloadLevel`, `workloadLevelTicks`, `workloadCycleMs`, `workloadPlanIntensity`, `curveCoverage`, `curveSamples` (≤ 512), `metrics.gpuVoltageV`, `metrics.throttle`, `probeCoverage`, `abortDetails`.
- Shared window classifier for tuning runs (new `pure/window-verdict.ts`) plus `pure/window-status.ts`.
- Named failure causes on tuning rows (artifact / TDR / WHEA / driver fault / threshold / load collapse / allocation / early session end / clock loss).
- Tray menu click-path diagnostic logging.
- Build gate `assertHelperFresh()`: staging refuses a screen-sharpening helper older than any of its seven native/FSR inputs.

### UI Changes
- Tuning's stress-test toggle copy names the 60 s window.
- Undervolt table uses the shared five-column layout; VRAM rows show "· N MHz observed (+Δ)".
- Failed and unverified rows print a named cause instead of a bare glyph.
- Tray menu tightened: padding 5 → 3 px, row height 34 → 28 px (36 → 30 px high contrast), column gap 8 → 6 px, separator margins reduced.

### Feature Adjustments
- Auto OC core cap 200 → 175 MHz (25 MHz steps unchanged).
- Auto Undervolt targets now −20 / −40 / −60 mV, replacing a single −100 mV target over five rungs.
- Manual supervised stress test 30 → 60 s.
- Every Undervolt 60 s validation runs in its own `validation:true` session.
- Undervolt noise band is `max(50, |b0−b1|)`; the "spread > 25 MHz" second-baseline trigger is gone.
- Undervolt "reach" is reported evidence, no longer a pass/fail gate.
- Curve-sweep windows use a 0.5× unique-bytes load floor; `curve-coverage-unverified` is an evidence gap (no revert, no LKG).
- `not-stressing` abort text names the failing floor with real numbers.

### Internal / Diagnostics
- `--probe-cursor-transform` extended: hidden-pointer shape clearing, closed-loop warp (exact / clamped-short / one-count reversal), hotspot edges, quantisation across fit/stretch/cover, stalled-game non-blocking ask.
- Rust tests pin the curve-sweep contract, `loadProfile` request/report, bounded 512-sample ring, raw-rate boundaries, D5 stock-fallback arbitration, and that both WebView builders share browser arguments.
- `stock_fallback` extracted into a pure `stock_fallback_verification`; semantics unchanged.

### Known limitations
- Preview build: both capture gates are open (`allow_capture_overlay`, `allow_asr_capture`). The recorded GPU-crash/frame-pacing safety stop is documented and pinned by test only — it is not in effect in this build.
- The screen-sharpening helper in this preview is restored from an earlier binary (`77B99EB0…`) and does not correspond to the current helper sources; the ASR cursor fixes above are source- and probe-verified, not proven present in the shipped helper.
- Curve-sweep DVFS response is unproven; proving it needs a user-approved live stock validation, never run automatically.
- Absolute-position warping cannot be edge-stable against an external pointer writer (game recentring, `ClipCursor`); the readback corrects only the warp's own mismatch.
- Undervolt "reach" no longer blocks a pass on its own.

## Unreleased

### Added

- **Stability Lab driver-fault lanes (code-complete, hardware-unverified).**
  One event-log query now returns WHEA records attributed to this run's GPU
  (`VEN_&DEV_` from `PrimaryDeviceName` — unrelated root-port records no longer
  abort a GPU run) plus Display driver-fault events (4101/4097/4113/4115/4109)
  newer than a run-start `EventRecordID` baseline; 4106/4107 are recovery
  notices and never fault a run. A new read-only Sysman lane polls
  `zesDeviceGetState` / `zesMemoryGetState` at 1 s; reset bit 0/1 or
  `repaired` aborts with `sysman-reset-required` (BDF named), a Display fault
  with `driver-fault`. A lane that cannot read reports `available:false`;
  an interface the driver does not implement is classified
  `status:"unsupported"`, recorded in the report and degrades only that lane,
  so a clean workload/WHEA/artifact run can still pass. A lane that should be
  readable but returns nothing still leaves the window unverified. **No live
  GPU verification of these lanes has been performed**: the Level Zero
  structure-type constants and the Display event ids are code-complete but
  hardware-unverified, and the read-only Sysman probe is deferred with all
  live-GPU work.
- **Report diagnostics.** `finishCleanupMs`, `deviceLostDuringApply`,
  `exitReason`, `driverFaultCount`, `driverFaults[]` and `sysman{}` now
  survive the report whitelist.
- **Probe coverage.** Passing rows report `(N checks, X/s)`; the session that
  hosts the VRAM steps probes on **every submission** (interval 1, standalone
  windows keep 8), and a window-end probe checks the last-drawn band before the
  report. The persisted report carries `probeCoverage` (`checks`,
  `checksPerSec`, `windowSec`). The probe is a rotating 64-row band of its own
  stress target; a full 3072-row readback was rejected because it would
  perturb the memory-bound load. Copy states that visually observed corruption
  and video/decode surfaces are outside its coverage.
- **WebView2 process faults are run evidence.** While a Stability run is
  active, a `gpu-process-exited` or `render-process-unresponsive` event is
  recorded as `renderFaults: [{ kind, at, runId }]`, the run is aborted as
  `driver-fault` even with clean workload counters, and the Auto-OC runner
  fails that row (or the previous row when the timestamp predates the window),
  steps the axis back and retests for 60 s. With no run active it stays a host
  notice.
- **TDR delay tweak.** **Tweaks > Long computation stability (TDR delay)**
  raises `TdrDelay` / `TdrDdiDelay` to 60 s for long compute runs and carries a
  **Restart required** chip. The native helper snapshots each value (app-owned
  `HKLM\SOFTWARE\ArcPower\Tweaks\tdr-delay`) before writing, so Revert
  restores a user's exact custom value or removes a value that did not exist;
  the card reports the live default / applied / custom values. Standalone
  Electron (dev) refuses the action instead of writing without a snapshot.
- **TDR-policy gate before Auto Tuning (Overclock + Undervolt).** Both start
  paths read the host's TDR verdict (`TdrLevel` / `TdrDelay` / `TdrDdiDelay`,
  boot-effective values versus the live registry) before planning or writing
  anything. An unsafe or reboot-pending policy shows an inline warning with a
  one-click **Revert TDR delay** for the consented tweak plus **Proceed
  anyway** / **Cancel**, with the restart note only when a change is actually
  pending; a proceed is recorded in the sweep journal as a TDR-policy override.
  An **unknown** verdict blocks without offering Revert or a restart claim. A revert that leaves a fresh verdict fully safe continues
  the start with no forced restart, while a still-unsafe or pending verdict
  keeps the restart requirement (the state-neutral note, never a "~60 s"
  claim).
- **Live driver-error detection and faster fail-safe aborts.** A live
  `driverError` sample lane (identity mismatch or a lost-device read) feeds
  `driverErrorCount` on the run report, a workload that stops retiring work
  aborts as `workload-hung` after a 1500 ms hang deadline, and a progress-stall
  watchdog aborts as `workload-stalled` after 3 consecutive non-advancing
  checks (2 below a 400 ms cadence) instead of waiting out the window. Each
  reason - including `workload-hung` - now has its own "Aborted — …" copy.

### Changed

- **A TDR is never reported as `unavailable`.** A device-loss/TDR signal
  recorded earlier in a run now outranks the generic `unavailable` outcome, so
  the report names the hardware event instead of a vanished adapter, and the
  Auto Tuning runner fails that row rather than treating the window as
  inconclusive.
- **VF Overclock removed.** Auto Tuning no longer offers the VF Overclock mode;
  Overclock (Core Offset) and Undervolt (VF Curve) remain. Saved curve-only
  profiles (`vfCurveAutoTuned:true`) still apply unchanged.
- **The app's own overlay is named Arc Power Overlay.** The hook-free renderer
  and its persisted provider id (`arcpower`) now use the product's own name
  everywhere. A settings file that still stores the former `capframex` id is
  read as the same overlay and rewritten to `arcpower`, so an existing HUD
  stays selected across the update.
- **Auto Tuning ships enabled.** The Tuning Controls entry and the live staged
  sweep are no longer preview- or debug-gated: a packaged release run as
  administrator is live-enabled by default. The `ARC_POWER_AUTO_OC_PREVIEW` and
  `ARC_POWER_AUTO_OC_LIVE` flags, their `option_env!` build wiring and the
  `AUTO_OC_LIVE_SWEEP_ENABLED = false` marker were removed. Every
  non-build-kind rail is unchanged: preflight refusals (B-series, AC power, fan
  Auto, stock core, idle Stability Lab, no active profile, no other sweep), the
  journal written before each apply (and the boot apply blocked while pending),
  read-back verification with fail-closed restore, the bounded step/soak
  budget, and abort on thermal/TDR/WHEA/artifact evidence.
- **Auto Tuning reconciliation.** One-step-back + 60 s retest is now
  Auto-Tuning-wide (core ramp, VF points, UV candidates and VRAM); the VF OC
  cap is **3350 MHz** with the +30 mV lift expressed **per point in the curve**;
  **no point is ever skipped** — plateau rungs lift together toward 3350 and are
  measured; a lift that cannot be represented runs clamped and says so.
  **`workload-hung` is soft** — one-step revert, 60 s retest, then continue —
  while **TDR/device-removed/driver-fault stay fatal**. UV holds the **stock
  clock**, applies a whole-curve voltage reduction as a **−20 → −100 mV ladder**
  and then runs VRAM OC; core PL and voltage each get their **own short window**;
  both OC paths take the **driver-accepted PL maximum** first. Restore verifies
  the **curve, offsets, PL, VRAM and OC mode**, naming any field that fails.
  Profile apply now **resets to stock and verifies** before writing the profile
  (Profiles page, tray and boot). Profile names stay **`Auto OC`**,
  **`Auto OC VFCurve`** and **`Auto UV VFCurve`**.
- **Global Apply is back on Tuning.** The bar sits on the right, directly
  above the **Arc Hibernation Fix** card, with one primary **Apply** that sends
  only the dirty scalar controls (plus the active VF curve) in one
  `applySettings` transaction. It is hidden when clean and in Lock mode, shows
  `N pending changes`, keeps fan / GPU Lock / Auto Tuning out of its payload,
  and emits one honest aggregate toast for multi-control batches
  (`3 of 5 applied` on a partial). Per-card Apply remains the precise path.
- **Auto Tuning dial and card rework.** The modal now uses a header band with
  the mode chip and one-line spec, a 200x200 dial with bezel/tip/window rings,
  four telemetry tiles, a footer tally/elapsed/estimate tray, a single rAF
  spring, and a collapsed preflight summary with the full check list behind a
  disclosure.
- **Type-scale revert.** The +1 px typography pass was reverted in full:
  body text is 15px, the rem reference is 14px, every px role/`font:` size
  token/clamp bound is back to the 2026-12-02 frozen mapping, and the Auto
  Tuning modal, overlay HUD, RTSS base and adapter error screen are back to
  their pre-pass sizes. Typography-only container enlargements were reverted;
  the Apply bar stays relocated above Arc Hibernation Fix and the smaller VRAM
  driver text no longer needs the widened column.
- **Auto Tuning consumer overhaul.** Target Mode is **Overclock | Undervolt**
  only (the experimental Search mode, plan, runner and tests are removed).
  Undervolt walks `k*`, `k*−1`, … (max 4/rung floor); every passing candidate
  replaces the previous one, so the **deepest passing candidate wins** (not the
  shallowest), a deeper failure stops the walk and keeps the deepest passing
  candidate, and an all-pass walk is labelled **deepest tested**. The winner
  runs one 60 s validation and one confirmation and is saved/activated as
  **Auto UV VFCurve**.
  Core ramp is **+200 MHz** in 25 MHz steps. Every mode has **Restore Default
  Settings** (works while preflight is failing). Result copy is the exact
  `Tuning Finished: Following Settings found as Stable: …` line plus one
  ceiling line. Profile names are **Auto OC**, **Auto OC VFCurve** and
  **Auto UV VFCurve**, reusing the existing row on a re-run.
- **One combined validation.** The Auto Tuning VRAM path ends in a single 60 s
  validation of the full tuple, with **14 plan rows** and a **245 s (4:05)**
  estimate; per-candidate VRAM confirmations are removed from the model, dial
  and UI.
- **Stability hardening.** The run adds a workload-band integrity probe and
  gates on WHEA, telemetry freshness and VRAM evidence, plus a hung-device
  watchdog for a stalled window.
- **Stability soak saturation.** The workload keeps several submissions in
  flight (a ring of three event queries instead of one fence) and adds a
  streaming sweep phase that reads the whole resident set, so a live 60 s
  stock soak on the owner's B580 reaches ~96% mean utilisation instead of the
  42% recorded before the change, and the resident set grows from ~2.4 GB to
  ~11.6 GB of the card's 12 GB. The report exposes
  `workloadFramesInFlight`, `workloadSweepPasses` and two bandwidth figures:
  `workloadBandwidthBytesPerSec` counts **issued** traffic (L2 hits and
  re-reads included, so it can exceed the ~456 GB/s peak and is labelled
  `"issued"`), while `workloadUniqueBytesPerSec` counts each distinct target
  once per submission and is the figure comparable to DRAM.
- **Stability power threshold is derived in watts.** The gate compared the
  measured wattage with the literal percentage, which counted 113 breaches on
  a healthy 147 W run. It now compares against 114% of the reported board
  power (247.4 W on the B580's 217 W limit); when no watt base exists the gate
  is skipped and the report says so.
- **The standard NSIS setup owns install and removal.** `build/setup.nsi`
  installs per machine into `%ProgramFiles%\Arc Power` with an HKLM
  registration, its own `uninstall.exe`, a Start Menu shortcut and an opt-in
  Desktop shortcut, and preserves user data unless the explicit cleanup is
  chosen. This replaces the bespoke Rust `--install`/`--uninstall` executor
  and the WebView setup window; the installed updater runs the same setup
  silently with `/S` and `/D=<install dir>` last.
- **The last native selects use the shared dropdown.** Driver Library's rollback
  version, both Stability Lab selectors and the Recording GIF preset now use the
  same animated, keyboard-navigable menu as Overlay/Settings (`Space`/`Enter`
  to open, arrows to move, `Enter` to commit, `Esc` to cancel, typeahead on
  long catalogues). The controls are 28 px with 13 px text, and the Stability
  Lab row wraps its actions below 1100 px so Cancel is no longer clipped at
  1000/900 px.
- **The D3D11 soak leaves VRAM for the desktop.** The workload sized its
  resident set at 80% of the adapter's reported VRAM: **10.19 GB of a 12 GB
  B580**, leaving ~1.8 GB for the desktop, compositor and WebView2. Residency
  then paged, frames in flight collapsed to one, and the supervised run read
  43 °C / 56 W / ~20 GB/s while the new "not stressing" gate failed it — the
  card looked full and was idle. The target is now `min(60% of total,
  total - 4 GiB)` with a 2 GiB floor (itself capped at half a small card) and a
  fixed 4 GiB cap when DXGI reports no dedicated VRAM, i.e. **~7.6 GB on the
  12 GB B580** with ~4.7 GiB left free so the engine stays fed. An allocation
  that still cannot reach its target keeps reporting
  `vramAllocationComplete:false`, and a window that still cannot stress stays
  inconclusive; neither is a pass, and neither crashes the run.

### Known limits

- **VF profiles are curve-only with a ±50 MHz adoption allowance.** The scalar
  `gpuVoltOffsetV` is no longer written in VF Overclock/Undervolt; +30 mV is a
  monotone curve lift derived from the STOCK mapping. Every Auto Tuning curve
  write adopts the driver's own re-solve when count/order/range are valid and
  the resolved top stays within ±50 MHz, recording the deltas. Auto Tuning
  profiles carry `vfCurveAutoTuned: true`, so apply and activation use the same
  allowance and report `adopted-upward` with the drift; manual profiles keep
  the strict upward rule and a >50 MHz drift still refuses. Old curve+offset
  profiles load through the native bracket (zero offsets → curve → re-apply
  offsets). The mock host reports profile activation as unsupported, so the
  mock probe proves the apply path and toast but not activation.
- **Partial Apply is unit-tested only.** The mock host has no per-control
  refusal fixture, so the `N of M applied` aggregate and draft-retention path
  are covered by the pure outcome tests; the per-control failure path is the
  existing apply machinery.
- **Two ASR tests fail pre-existing.** `asr-game-overrides.test.js` has two
  known failures unrelated to this release; the rest of the suite is green.
- **Live GPU runs remain deferred by the user.** The driver-fault/WHEA lanes
  are code-complete but hardware-unverified, and no live Auto Tuning sweep was
  run for this package. The 42% -> ~96% soak figures above are one live 60 s
  stock run on the owner's B580, not a step-by-step stability sweep.

### Added

- **Auto Tuning overhaul (consumer).** Three modes: Core offset (**Auto OC**),
  VF Overclock (**Auto OC VFCurve**) and VF Undervolt (**Auto UV VFCurve**).
  VF profiles are curve-only plus PL/VRAM/fan, express the +30 mV intent as a
  frequency lift, and report measured or derived voltage deltas. Undervolt
  walks four bounded candidates, keeps the **deepest passing** candidate and
  saves/activates its validated tuple. The exact result line is
  `Tuning Finished: Following Settings found as Stable: …` with one ceiling
  line. Toasts are 1 px smaller; all other typography stays at the reverted
  scale.
- **Auto Tuning in Tuning.** An **Auto Tuning** button opens
  a compact floating dialog with the preflight chips, the staged plan, live
  soak progress and the saved **Auto Tuning** profile. Stages: power limit to
  the device maximum, voltage +30 mV when the range allows positive offsets
  (a negative-only range keeps a bounded -10 mV sweep), and core offset in
  25 MHz steps to **+200 MHz**. Core steps use 20 s windows and the final
  validation runs 60 s. The button renders in every build kind. The live run
  starts in a release or debug build whenever Arc Power is elevated and the
  preflight passes; there is no environment variable or special build. A mock
  host offers a clearly labelled, no-write preview.
- **Per-game session summaries.** While a catalogued game is in the foreground,
  the native host now records one completed session: duration, sampled average
  and min/max FPS, sampled 1% low, GPU temperature, power, utilization and VRAM
  peak. The Dashboard's bottom card shows the most recent session resolved
  against the game catalog (display name plus banner/artwork, with an
  executable-name fallback and a "Not in catalog" chip), displays FPS as
  mean/min-max or "Not captured" when unsampled, and skips a zero-sample
  focus-loss tail in favour of that game's last measured session. Each Game
  Profile shows its game's most recent session, and Monitoring keeps no
  orphaned copy. The sidecar keeps 30 days or 1000 sessions and stores no
  process identifiers.
- **Overlay layouts.** Overlay Settings gains named layouts built from rows:
  reorder the six HUD lines, group stats into rows, set per-row alignment, gap
  and an 8 px-snapped offset, and drag rows in a live preview that uses the same
  formatter and markup as the HUD. Layouts saved before this release open as the
  existing six-line stack and migrate when saved; an invalid layout always falls
  back to that stack at render time.
- **Driver rollback from the Driver Library.** When Arc Power has observed a
  previous driver version on the selected GPU, the Driver Library offers a
  one-click rollback that resolves that older official Intel release, downloads
  and verifies it, then hands off to the normal interactive installer. When no
  previous version was observed, an explicit "Choose a previous version" picker
  lists older catalogue versions. This is a normal installer downgrade, not a
  Windows Device Manager rollback; compatibility is not guaranteed and Intel
  must still list the version.

### Fixed

- **ASR no longer becomes click-through when a game hides its cursor.** Cursor
  visibility and input routing were one decision: a game that answered
  `WM_SETCURSOR` `FALSE` made the upscaled overlay `WS_EX_TRANSPARENT`, so the
  mouse was no longer mapped. Hover highlighted a different card than the one
  under the pointer (the game read client coordinates from the physical overlay
  position) and a click outside the game window went to whatever was beneath it.
  Routing is now its own decision, taken from the block's state and never from
  the game's cursor answer: while the block is active the overlay always
  intercepts, warps and forwards mapped input, and only the sprite follows the
  answer. Click-through is applied only when the block has no eligible target,
  is stopped, has lost its pointer, or the game is not foreground — all four are
  asserted by `--probe-cursor-transform`.
- **Installed auto-update now drives the NSIS setup.** The updater reads
  `InstallLocation` from the HKLM uninstall registration (HKCU fallback),
  stages a host copy as a supervisor, exits, then runs
  `Arc-Power_Installer.exe /S /D=<install-dir>` with `/D=` last and unquoted.
  A non-zero setup exit is reported and the app is not relaunched; the old
  `--update --update-parent-pid` worker and the broken `--legacy-wrapper`
  installer path were removed.
- **A soft session end inside a VRAM/core window now steps back and
  validates.** An `artifact-error` (or WHEA) that ends the shared Stability
  session is classified from the abort reason even when the terminal counter
  snapshot is still zero, so it is a **step-local** failure: the runner
  reverts to the last passing value, runs the combined 60 s validation, and
  saves the profile. The row now reads `Artifact spotted at 2500 MHz — going
  back to 2475 MHz and retesting for 60 s.` TDR/device-removed,
  driver-fault, a refused session start and a failed restore stay **fatal**
  and restore the tuple.
- **Auto Tuning curve writes and activation adopt the driver's own re-solve.**
  The ±50 MHz top allowance (same count, ordered grid, integer frequencies)
  now covers the VF lift, per-point steps, UV candidates and post-step
  re-applies, and the saved `vfCurveAutoTuned` profile activates with the same
  allowance and reports `adopted-upward` plus the drift. Manual profiles keep
  the strict upward/one-step refusal; a drift beyond ±50 MHz or a changed
  count/order still refuses with a re-run prompt.
- **Overlay settings could stay on "Loading settings…".** The Overlay view waited
  without a bound for two optional monitor channels; a host that does not answer
  them (the mock compatibility broker) left the whole view blank. The optional
  lookup now falls back after 1.5 seconds and the view renders with every other
  control intact.
- **Saved-profile tuning controls.** The editor now matches Tuning's scalar,
  VF-curve and fan-curve controls without applying changes to the GPU. Copying
  a Tuning VF curve is explicit and uses only cached state; rounded scalar
  fields no longer fail browser step validation before profile validation.
- **Native telemetry reads VRAM temperature again.** `gpu_telemetry` shipped
  in 1.4.0 as an orphaned module with no callers, so the native lane never
  queried IGCL. VRAM temperature now resolves from IGCL
  `vramCurrentTemperature` with the matched LHM memory-junction sensor as the
  fallback, and the sample records `vramTempSource` (`igcl` / `lhm` /
  `null`, sticky per lane). A null/unsupported read is logged with the
  structure size/version and raw value instead of disappearing. The Metrics
  tile, overlay rows, layout rows, monitor log and Stability report share it.
- **An unsupported Sysman interface degrades its lane, not the run.** A driver
  that does not implement `zesDeviceGetState` / `zesMemoryGetState`
  (`ZE_RESULT_ERROR_UNSUPPORTED_VERSION`/`..._FEATURE`, unsupported size or
  enumeration, Sysman unavailable) is recorded as `status:"unsupported"` and
  no longer forces the run verdict to `unavailable`; a clean
  workload/WHEA/artifact run can still pass. A degraded/critical
  `zesMemoryGetState` health remains a genuine fault and aborts with
  `sysman-memory-degraded`.
- **Clip export progress is real.** The editor ran FFmpeg with
  `-loglevel error`, which suppresses the `time=` stats the progress parser
  reads, so a job reported 1% and then jumped to 100%. It now runs
  `-progress pipe:1 -nostats`, parses the progress blocks on both the native
  and Electron paths, and maps them monotonically onto 1-95 with 100 only
  after the clip is published.
- **The Profiles device-state guard recovers after boot.** `mount()` returned
  permanently when capabilities were absent, leaving a dead sentence with no
  retry and no subscription. It now subscribes for device state, clears itself
  when the caps/settings pair arrives, offers a Retry that performs a real
  re-read and reports the failure reason, and drops the read on a stale visit
  or a device switch instead of writing a mixed pair.
- **ReBAR is derived from the OS-assigned BAR, not the driver flag.** Detection
  now reads the ConfigMgr allocated log config (unelevated), with WMI and the
  D3D12 full-VRAM probe as additional evidence and the IGCL
  `resizable_bar_enabled` bytes as corroboration only. An assigned memory BAR
  at or above 2 GiB is `on`; ConfigMgr's own small range is `off`; a
  plausible (>=256 MiB) WMI range is `off` only with an explicit
  supported-but-disabled driver flag; a sub-256 MiB WMI figure is treated as
  no observation; unreadable or conflicting evidence stays `unknown` and is
  never reported as `off`. Every adapter appends one line to
  `%APPDATA%\ArcPower\rebar-diagnostic.log` under one session header, with
  the verdict, source, BAR bytes and raw driver answer, rotating at 256 KiB.
  **The 1.3.5 -> 1.4 release contained no ReBAR fix**; the detection shipped
  with the 1.3 native migration and had only been verified on one B580.
- **UI consistency pass.** The Tweaks category/tag pills share one fixed
  two-column table (all twelve size identically, labels centred, one row
  min-height), Settings pairs the Hotkeys card with Sidebar tabs in one shared
  row, the Driver Library hero no longer clips its title, and Dashboard,
  Graphics, Tuning and the Overlay sub-view use one hero/toolbar grammar with
  the frozen page-title and body type scale. Unavailable telemetry fields
  render as "-" instead of a real 0 A / 0 C reading, while a genuine zero is
  preserved.

### Known issues

- **The 1.4 setup has one dev-machine cycle, not a release gate.** On
  2026-12-07 one interactive install and uninstall cycle ran on the developer's
  Windows machine against a **pre-final** artifact; the captures (report, JSON
  records, screenshots) are kept with the development evidence and are not
  shipped. It found the `$APPDATA` cleanup defects. The purge fix lives only in
  the current `build/setup.nsi`, and the opt-in cleanup decision now runs in the
  app via the new Rust CLI; neither surface has been exercised by a cycle. The
  current source still needs the elevated VM pass in
  `docs/manual-verification/installer.md` before shipping. Silent update is
  unexercised; code signing is not implemented, so the live update round trip is
  blocked on it.
- **ReBAR is unverified on A-series and OEM-driver hardware.** The new
  ConfigMgr rule is live-verified on the owner's B580 (16 GiB assigned window
  versus a 20 MiB WMI join); no A-series or OEM machine has reported a
  `configmgr` verdict, a genuine `off`, or a multi-adapter log yet.
- **Boot stock-restore is still unwired.** The Auto-OC journal blocks a boot
  profile apply while a run is pending, but the host does not apply the stock
  tuple after a crash mid-sweep; `auto_oc.rs` holds policy only.
- **`--mock` and `--ui-verify` still run under Electron.** Shipped builds are
  Electron-free, but mock mode and the UI verification harness need the
  Electron compatibility host; a native-only package cannot start `--mock`
  while mock forces `headless = false`.
- **The stability bandwidth counter is issued-vs-unique, not DRAM-metered.**
  `workloadBandwidthBytesPerSec` counts issued traffic and is labelled
  `"issued"`; it can read above the card's peak. The unique figure is derived
  from the plan, and `workloadUniqueBytesExceedsPeak` flags an implausible
  rate instead of presenting it as a measurement.
- **Global Apply partial results are unit-tested only.** The multi-control
  batch's partial path has fixtures, not a live hardware run.
- **Two ASR tests are pre-existing failures**
  (`per-game ASR On works with global Off…`, `an ASR override cannot make an
  unknown desktop executable eligible`), and `mock-featureset-degrade` depends
  on the workspace's ignored mock fixtures (it fails here because
  `mock/featuresets` contains variants the distribution does not ship).
- **The new fault lanes have no live GPU evidence** (Sysman constants, Display
  event ids); see the Added section above.
- **Live GPU runs remain deferred by the user.** No live Auto Tuning,
  VF-overclock or step-by-step Stability sweep was run for this package; the
  soak figures above come from one 60 s stock run. The VF adoption allowance
  and the soft-session-end step-back are fixture/unit-proven only. The
  driver-fault/WHEA lanes remain hardware-unverified.

## 1.4.0 — 2026-11-27

### Added

- **Direct tuning-profile editing.** Saved tuning profiles can be edited on
  their uniquely identified owning GPU without reading or changing live driver
  settings. Saves update only stored values and reject profiles changed or
  deleted while the editor was open; active mappings and profile metadata stay
  intact.
- **Copy diagnostics on every error toast.** Each error toast now offers a
  one-click copy of the app version, Windows build, GPU and driver rows,
  startup registration state and the tails of the operational logs, with the
  toast text at the top. No profile contents or credentials are included.
- **Consistent temperature colours.** CPU, GPU and VRAM temperatures share one
  advisory scale (warm/hot/critical) on the monitoring page.
- **Tray quick actions.** The native tray lists every unique saved OC profile
  as an activation action and marks persisted active profiles with a check,
  alongside recording, Instant Replay and overlay toggles. A selected profile
  is applied to its resolved physical GPU, with broker fallback when the
  native host cannot safely own the apply; native-only runs fail closed when
  no compatibility broker is available.

### Changed

- Version 1.4.0 across the app and installer.

## 1.3.6 — 2026-11-26

### Fixed

- **Monitoring could stay blank on a slow sensor start.** The
  LibreHardwareMonitor bridge's first sample enumerates every sensor the host
  allows (MSR clocks/voltage/power, SuperIO fans, SPD, the GPU) and can take
  longer than the steady-state poll timeout. The app killed and restarted the
  bridge every 6 seconds, so no CPU or GPU telemetry ever arrived while the
  D3DKMT utilization, memory and CPU-frequency fallbacks kept showing partial
  data. The first request after a bridge start now gets a 30-second window.
- **Start-at-boot, profile delete and Full Reset work on non-English Windows.**
  `reg` and `schtasks` localize their "value/task not found" messages, but the
  startup code matched English words only. On German Windows a missing
  `ArcPower` Run value or `ArcPowerStartup` task was reported as a failure
  ("task query failed: Das System kann die angegebene Datei nicht finden"),
  which broke the Start-at-boot toggle, profile deletion and the Full Reset
  snapshot. Absence is now detected by the tools' exit code, and the Run values
  are read and written through the Windows registry API instead of `reg.exe`,
  so no text is parsed at all. Any remaining tool output is decoded from the
  console code page, so Russian and CJK installs no longer show mojibake.
- **Starting RTSS with Windows can be enabled again.** The RTSS startup
  registration check had the same English-only matching, so a missing
  `ArcPowerRTSS` value made the toggle fail on localized Windows when enabling
  or disabling it.
- **Manually adding a game no longer crashes.** The executable picker used the
  modern shell dialog (`IFileOpenDialog`) that crashes on systems with a
  third-party shell namespace or provider. It now uses the classic comdlg32
  file browser, the same generation of API that fixed the Recording folder
  picker.
- **Game scan survives and explains a bad entry.** The scan aborted with "Game
  scan failed safely" whenever one entry panicked. Stripping a trailing `.exe`
  sliced at `len - 4`, which panics when the name ends in a multi-byte
  character (e.g. "Grüße.exe"), and a single malformed uninstall entry,
  shortcut or artwork file could blank the whole catalog. Each phase is now
  isolated and the fallback reports the actual panic.

## 1.3.5 — 2026-11-26

### Fixed
- **Updates and reinstalls no longer hit "access denied" on a locked install
  folder.** When the recording runtime, LHM bridge, sharpening helper or
  compatibility backend is still holding the install directory open, setup and
  the update worker now terminate those Arc Power helpers and retry the
  directory move instead of failing on `os error 5`.
- **Profiles apply on boot after moving the install.** Setup re-points the
  Windows startup logon task (and legacy Run value) at the new executable when
  the install location changes, so the app still launches at logon and runs the
  `ocOnBoot` profile apply instead of silently pointing at the old path.
- **RTSS overlay chip names.** The native OSD now respects the Chip Names
  toggle: the GPU row shows the model ("B580") only when the toggle is on and
  "GPU" when off, the CPU row shows the cut-down model ("i7 5960X", "R5 3600"),
  the VRAM row is always plain "VRAM", and factory memory tokens
  ("12GB GDDR6") are dropped from the label. Multi-GPU rows are numbered when
  chip names are off.
- **Hotkey grammar.** Every hotkey field now accepts a single function key
  (F1-F24) on its own. Letters and numbers still need Ctrl, Alt, or Shift, and
  two-modifier chords (for example Ctrl+Alt+F1) are always accepted.
- **Single instance.** A second Arc Power launch now exits instead of starting
  a duplicate tray, overlays, hotkeys and recording engine.
- **Arc Power Overlay starts when selected.** Switching the renderer to the Arc
  Power Overlay (or enabling the overlay, or saving a layout change) starts the
  software HUD again. A recent change had left it to the hotkey only, so the HUD
  appeared not to start.
- **Arc Image Sharpening / ASR frame pacing.** The capture-overlay provider is
  gated off in production: its second composition presentation changed the
  game's VRR/frame-pacing path and produced erratic frame times. Settings stay
  stored, but sharpening reports unavailable and the helper never launches
  until a non-intrusive path exists.

### Added

- **Highest power plan tweak.** A Tweaks card switches the Windows power plan
  between High performance and Balanced with `powercfg /setactive`.
- **Windows Update driver exclusion.** A Tweaks card writes
  `HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\ExcludeWUDriversInQualityUpdate=1`
  so Windows Update stops pushing an older driver over the clean install.
- **Intel oneVPL encoder option.** The bundled `obs-qsv-onevpl-boost` plugin
  now registers its frame encoders under ids the Ascent recorder host accepts
  (`obs_qsv11_vpl_av1/hevc/h264`), so "AV1 (oneVPL)", "HEVC (oneVPL)" and
  "H264 (oneVPL)" appear as Intel choices and are preferred for automatic
  selection. The plugin's texture encoders cannot create a oneVPL D3D11 session
  under this recorder host, so these run through the plugin's frame path; the
  built-in `obs_qsv11` texture encoders remain as the fallback (and are picked
  automatically if a oneVPL start fails). Saved `obs_qsv_vpl_*` selections
  resolve to the built-in encoders.

### Changed

- **Tweaks.** Removed the read-only Fullscreen Optimizations card.
- Version 1.3.5 across the app, installer, README and website.

## 1.3.4 — 2026-11-24

### Fixed

- **Installer upgrades no longer require removing the old version.** A stale,
  differently-named, or mismatched uninstall registration is repaired instead
  of blocking setup. Legacy uninstall keys are removed after the new
  registration lands. The uninstaller no longer refuses to run when its
  registration values are malformed.
- **Installer location.** New installs default to the all-users
  `%ProgramFiles%\Arc Power` folder. An existing per-user AppData install is
  offered a one-time move to Program Files; profiles and recordings are kept.
- **Recording folder Browse no longer crashes.** The picker now uses the
  classic `SHBrowseForFolder` browser instead of the modern shell folder
  dialog, which was crashing inside `Show` on this system. It runs on the
  thread that owns the main window, keeps the app's working folder unchanged,
  and writes a diagnostic trail to `%APPDATA%\ArcPower\dialog.log`.
- **A-series undervolt no longer invents a core-clock offset (issue #37).**
  The negative-voltage Sysman path still returns the requested (or pre-apply)
  frequency offset, and a session guard now keeps that value on every later
  `get-current-settings` read instead of exposing the driver's derived
  `+172 MHz`. A zero/positive voltage apply or reset-to-defaults clears the
  guard.
- **Fan applies handle duplicate top temperatures, the 20 C floor and mode lag.** A curve with
  two points at 100 C is now pulled back to 99/100 C instead of being sent as
  101 C, which the driver silently rejected and left in Auto. The editor and
  normalizer now use the driver's 20-100 C table range, so a 0 C first point is
  moved to 20 C. After a successful table write that still reads back `auto`,
  the app also does one controlled default/table re-entry before failing.
- **A-series fan capability restored.** The native fan probe now blocks on the
  shared GPU apply mutex instead of skipping when it is briefly held. An
  apply-triggered capabilities read could otherwise skip the reversible probe
  and leave an A770 fan reported as read-only (`canControl=false`) for the
  session.
- **Consistent 252–315 W power routing.** The planner and executor now agree on
  one threshold: 252–315 W always uses the bundled 2023 Intel runtime, and only
  above 315 W uses the Level Zero Sysman sustained/burst pair. A 252–315 W
  boot/tray apply no longer skips the 2023-runtime gate and then fails at
  write time.
- **Overlay monitor selection.** Overlay Settings now has an Overlay Monitors
  card for the Arc Power HUD and the Advanced Overlay. The choice is saved in
  `%APPDATA%\ArcPower\overlay-monitors.json` and applied immediately. RTSS
  continues to follow the game window.
- **Uninstaller running-app check.** The setup and removal now enumerate
  processes natively instead of running PowerShell/WMI. If Arc Power is still
  open, the page shows "Close Arc Power before installing or removing it, then
  retry." instead of a CLIXML error.
- **Reset to defaults now resets the whole device.** It calls the driver's
  `ctlOverclockResetToDefault` under the shared apply locks, clears GPU locks
  and VF curves, and verifies every supported control before reporting
  success. Older drivers fall back to the per-control patch and still refuse
  an unverified result.
- **Tray/boot apply read-back reaches the renderer.** `device:state-updated`
  is now wire-encoded like every other native event.
- **Stock/Advanced mode changes propagate between windows.** Native
  `oc-mode-set` broadcasts `oc-mode:updated` with fresh caps/state and a
  monotonic revision to the main window and Advanced Overlay.
- **Overlay settings contract.** The HUD push now sends
  `overlayChipNames`/`overlayPollMs`; `overlay:get-state` returns the complete
  state; `overlay-resize` honors the renderer's measured GPU count; enabling
  the software HUD reveals an existing window; disabling or switching to RTSS
  destroys the resident WebView process.
- **Overlay styling.** The Advanced Overlay active tab now wins against the
  shared `.oc-mode-btn.active` rule instead of being overridden.
- **Sysinfo startup safety.** The first CIM snapshot has a hard 10 s process
  deadline, runs off the async workers, and retries after a transient failure
  instead of latching null for the session.
- **Native-only fan control.** When Electron's success-only fan-probe cache is
  missing, the packaged native host runs the same reversible probe and
  restores default mode before accepting fan control. The probe holds the
  shared GPU apply mutex (bounded, skipped when busy) so it cannot interleave
  with another writer.
- **Extended temperature setpoints are remembered for the session**, so a page
  refresh does not show the legacy 90 °C sentinel after an accepted extended
  apply.
- **Window maximize state** is emitted natively in native-only runs.
- **WebView setup and uninstaller.** The installer now opens the Arc Power
  setup window with the Electron branding: version, install location picker,
  desktop shortcut, launch-after-install, optional RTSS installation through
  WinGet, progress and finish. The uninstaller uses the same window and keeps
  the existing cleanup helper. If WebView2 setup cannot start, the classic
  prompt flow remains as the fallback.
- **GPU usage matches Task Manager's busiest engine.** The overlay now takes
  the higher of the D3DKMT node reading and the Windows GPU Engine (PDH)
  reading, so a Compute-heavy workload at 100% is no longer hidden behind a
  30% 3D engine. The source is recorded in `gpuUtilSource`.
- **Recording start/stop events are logged.** `%APPDATA%\ArcPower\recording.log`
  now records the requested encoder, resolved runtime encoder, target,
  start result, and every started/stopped/error event. This is the missing
  evidence for the B390 report where recording stops after about one second.
- **Tray memory.** The main WebView2 is suspended with the official
  `TrySuspend` when the window is hidden to the tray or minimized, and resumed
  when shown. The controller is explicitly set `IsVisible(false)` first because
  WebView2 refuses to suspend a visible webview; the result is logged to
  `%APPDATA%\ArcPower\webview.log`. The Arc Power HUD, Advanced Overlay,
  recording toast and status pill are separate WebViews; RTSS is native shared
  memory, so none of them depend on the main UI WebView.
- **Inactive pages.** Leaving a tab or hiding the window clears the page DOM,
  runs the page's `leave` hooks (timers, canvases, media, subscriptions), and
  rebuilds the page from persisted state when it returns.
- **Clip hover previews.** Hover videos are metadata-only until hovered and are
  fully removed, with `src` cleared and `load()` called, on pointer leave,
  list redraw, tab change, player open and page leave.
- **CI smoke.** The GitHub workflow now runs the headless mock smoke instead of
  a local-only UI harness that is not committed.
- **Delayed ReBAR refresh** joins the verdict into the existing inventory
  instead of replacing the device list and potentially retargeting the
  focused GPU.
- **Installer move safety.** If the old per-user folder contains files Setup
  did not install, it is kept with a notice instead of being deleted.
- **Packaging guard.** The native packager refuses a renderer bundle that is
  older than `src/renderer`, and both NSIS wrappers now carry 1.3.4 version
  metadata so a stale portable is identifiable in Explorer.
- **Declined native applies** report a product refusal instead of leaking the
  compatibility transport error; `boot-apply-outcome` only returns null in a
  headless run.
- **Test suites.** Fixed the bin exit-attribution extractor, the compatibility
  packaging `ReferenceError`, the native-only staging coverage, the
  profile-apply/version fixtures, and several stale Electron/UI source tests.

### Added

- **Sidebar tab visibility.** Settings → Navigation now lets you hide Graphics,
  Arc Sleep, Monitoring, Recording, Profiles and Tweaks from the sidebar.
  Dashboard, Tuning and Settings always stay visible. The preference is stored
  locally, like the sidebar width.

### Changed

- Version 1.3.4 across the app, installer, README and website.

### Verification

- `tsc --noEmit` clean.
- `cargo test --lib`: 1063 passed, 0 failed, 25 ignored.
- `cargo test --bins`: 96 passed, 0 failed, 1 ignored.- `cargo check --bins` clean.
- Focused node suites for overlay, ReBAR, settings, profile apply, temperature
  lease, version, theme, documentation and packaging: green.
- Native-only payload verified: no Electron binary, no compatibility backend,
  all required runtimes present, administrator manifests on both wrappers.

Live gates still requiring a desktop run: upgrading from 1.3.2/1.3.3, the
recording-folder picker, the reversible fan probe and repeated fan applies, the
A770 undervolt/refresh, B580 ReBAR detection, overlay/toast/splash behavior,
reset-to-defaults, and the display/Arc Sync writes.

## 1.3.3 — 2026-11-24

- Fixed the A770 negative-voltage apply reporting a derived positive core
  clock offset (for example `+172 MHz`) and capturing it into profiles.
- Fixed manual fan applies failing after several changes in one session.

## 1.3.2 — 2026-11-23

- Native-only startup, settings, profile, recording, overlay and fan hotfixes.
