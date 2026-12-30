# Present clock: tick-quantized presenter pre-registration (2026-12-30)

30 December 2026. Track B P1, flag-gated diagnostic experiment. Scope:
`src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.cpp` and the
rebuilt committed helper. **The default remains `--present-cadence=source`
and is unchanged**; `tick` is opt-in, and a failed live A/B keeps it
diagnostic-only (never promoted to the default or the app path).

## What is being tested

P0 (2026-12-30, `artifacts/track-b-p0-20261230/P0-FINAL.md`) established that
the FG-ON ceiling is WGC source cadence (~90/s median source gap 11.111 ms),
not the helper pipeline: product helper 87.56/s (coverage 89.6%, p99
27.8 ms), probe both 90.90/s, overlay-only 124.13/s, ring/queue counters clean.
P1 tests whether aligning helper presentation to the compositor clock tick
removes quantisation jitter without changing the game's tail:

- `--present-cadence=tick` uses `DCompositionWaitForCompositorClock`
  (Windows 11 build 22000+, dynamically loaded from `dcomp.dll`; no hard
  import). Windows 10, a missing export or a failed clock wait falls back to
  the unchanged `source` cadence with a report line.
- `--present-min-ticks=<1|2>` (default **2** for tick mode) sets the minimum
  compositor-tick quantum between presents.
- Tick mode drains/stages the newest capture *before* waiting, renders and
  flushes ahead of the tick, requires a **submitted** render (amended
  2026-12-30 before the live A/B to GPU-submitted ordering; the completed GPU
  render event query is diagnostic-only and never blocks Present — see
  "r5 amendment" below), and presents **at most one new frame per compositor
  tick**. It never re-presents the same sharpened frame
  (`duplicatePresents=0`) and skips a tick rather than presenting incomplete or
  stale work. Occlusion (`STATUS_GRAPHICS_PRESENT_OCCLUDED`) is skipped without
  busy-spinning. `source` behaviour and reporting stay byte-identical.
- Env equivalents: `ARC_POWER_PRESENT_CADENCE=tick` and
  `ARC_POWER_PRESENT_MIN_TICKS=1|2`. CLI > env > default; an invalid value
  warns and falls back to `source` / `2`, never fatal.
- Reporting: `INFO PRESENTER` and `INFO CAPTURE_SUMMARY` (and the probe exit
  line) carry `cadence=tick`, `minTicks=<n>`, `clock=compositor` (or
  `clock=unavailable`), and `fallback=<reason>` when present;
  `duplicatePresents=0` in tick mode.

## Build being measured (r4, 2026-12-30)

Headless validation: 18 probes run, 17 exit 0 including `--probe-tick-plan`;
`--probe-combined-cursor` exits 1 in this session with the same
`sprite could not be drawn` failure on the pre-change committed helper
`6B327C93...`, so it is an environment/desktop-state failure unrelated to this
change (see the r4 note below). `--probe-dwm-fill` was not run.

- `ArcPower.ScreenSharpen.cpp` `D0DFC2EFF88665522A87E5C463C1D672B6631C0D49455A0B00AB9B95D02F0480`
- probe exe `ArcPower.ScreenSharpen.probe.exe` `5849BC80A82EE49557425AD5AFB47F19D8C83C4E9C8F75FB376821DB44761D50` (902,656 B)
- committed helper `ArcPower.ScreenSharpen.exe` `F6E8EE963C7E3C0412F2B0C08E46259D3D4194B6095A83BA1BCB51FC983C3E5B` (902,656 B), pinned in `src-tauri/src/backend/postprocess_sharpening.rs`
- release host `arc-power-tauri.exe` `D0D4E54105AACFE63B8584C87EB4E6FE1A093F1143BFDDD65E8795E3C0634937` (40,267,264 B)
- unchanged headers: ThumbnailAsr.h `61E39372...`, CursorTransform.h `66DBE34D...`, WindowCapture.h `A5C9D4A0...`, FSR `B5DAFD90...`

**Scope of headless evidence:** `--probe-tick-plan` exercises the pure
planner (`planTickPresent` / `tickClockSupport`), the pure tick-loop ordering
predicates (`tickReadyFrameHeld` / `tickMayRenderAhead`), a stateful
tick-repeat model (180 Hz ticks, ~90/s captures, minTicks 2, one ready frame
plus one staged slot; asserts no ready-frame overwrite, presents 540/540,
renders 541 ≈ presents, no sub-2T intervals, no duplicate presents, and
incomplete-render skips without overwrite at 7 ms render time), the new
phase-timed spacing contract (spacing grant/hold, same-tick and
incomplete-render precedence; a model whose post-present work exceeds one tick
period hides every other tick edge and still presents 2T apart at ~90/s with
no sub-2T gap, no duplicates/overwrites, a skipped/recovered occlusion window,
and skip-reason counters). The dynamic `dcomp.dll` load, the real compositor
wait and `STATUS_GRAPHICS_PRESENT_OCCLUDED` handling, GPU event-query
completion, live tick-loop wiring, and message pumping are live-gate-only
evidence; no headless probe claims them.

**Live A/B is pending a separate live run and is not claimed here.** The P1
live partial data for the earlier `4D5ED610...` helper failed the mechanism
gates (helper presents 27.50/s vs 95.28/s source, renders 3585 vs presents 883,
`pendingReplaced=2701`, `ringFullTimeouts=8`, 4 sub-2T intervals), confirming
the pre-registered tick-edge ordering risk below. The build above fixes that
loop ordering and requires a fresh calibration + full live A/B; the default
remains `source`.

## Overlay-only calibration (run before the game matrix)

No capture and no game command; the overlay content is synthetic. This only
calibrates the presenter ceiling under tick pacing and is not a game gate:

```text
ArcPower.ScreenSharpen.exe --probe-presenter=overlay-only --present-cadence=tick --present-min-ticks=2 --target-pid=<pid> --probe-seconds=30
```

Run with `ARC_POWER_CAPTURE_STATS=1` and an unset `ARC_POWER_CAPTURE`; expect
`INFO PRESENTER ... cadence=tick buffers=2 minTicks=2 clock=compositor`,
`INFO PROBE ... duplicatePresents=0 ...`, and a presented rate consistent with
the compositor refresh divided by `minTicks` (e.g. ~90/s at 180 Hz with
`minTicks=2`). If the clock falls back (`clock=unavailable` /
`fallback=...`, or `INFO PRESENT_TICK ... fallback=clock-wait-failed`), stop
and do not run the matrix; the cell would be source cadence, not tick mode.
The r4 run below failed this rate gate because the GPU render-completion event
query took ~14 ms (2.5 T) under the live game's GPU load; see "r4 follow-up"
for the exact `INFO TICK_STATS` counters.

## Live A/B cell matrix (30 s cells)

Same E33 setup and PresentMon 2.5.1 capture as the P0 recipe: AIS-only
(`SCALE <pid> <creation> 0 100`, `--present-cadence=tick` only in tick
cells), 1500 ms helper warmup, then a 30 s PresentMon cell with
`--process_name SandFall-Win64-Shipping.exe --process_name ArcPower.ScreenSharpen.exe --process_name dwm.exe --qpc_time_ms --timed 30 --terminate_after_timed --no_console_stats --track_frame_type`
(the helper is copied under its real name for PresentMon, SHA verified against
`6B327C93...`). FG is toggled only through the E33 Graphics UI; FG OFF must
show 0 XeSS-FG rows and FG ON ~180/s XeSS-FG rows.

For each FG state (FG ON and FG OFF) run, in order:

```text
off1 -> source -> off2 -> tick -> off3
```

- `off1/off2/off3`: AIS-OFF brackets (no helper process), 30 s each.
- `source`: AIS-only helper, default `--present-cadence=source`, 30 s.
- `tick`: AIS-only helper, `--present-cadence=tick --present-min-ticks=2`, 30 s.

FG ON and FG OFF each get their own three OFF brackets. Each variant is
compared with the mean of its adjacent OFF cells: `source` against
`off1/off2`, `tick` against `off2/off3`. Bracket acceptance: the adjacent
OFF cells must agree within 0.5 ms on game p99 (`MsBetweenDisplayChange`,
exact formula below) and within 0.5 ms on the 1%-low displayed interval
(exact worst-1%-mean formula below); otherwise retake the pair before
starting the variant.

**Invalid-cell rule:** any helper cell is invalid (not evaluated) if it has
zero PresentMon rows, or if any clock-fallback line appears: `INFO PRESENTER`
with `clock=unavailable` or `fallback=` (including `fallback=windows-build`,
`fallback=dcomp-api-missing`, `fallback=clock-wait-failed`,
`fallback=presenter`), `INFO PRESENT_TICK ... fallback=clock-wait-failed`
(runtime `WAIT_FAILED` after overlay creation), or `INFO CAPTURE_SUMMARY`
with `cadence=tick ... clock=unavailable` or any `fallback=`. This applies to
overlay-create fallback and runtime fallback alike. A cell is also invalid if
any mechanism invariant below fails.

## Exact metric definitions

All intervals are in milliseconds, computed from PresentMon CSV rows for the
30 s cell using the P0 analyzer's parsing and filtering
(`artifacts/asr-e33-20261229/opt-scripts/opt-analyze.mjs`): `num(v)`
returns `null` for empty/`NA`/non-numeric text; an interval series keeps
only values that are non-null and `> 0`:

```js
const disp = rs.map(r => num(r[idx.MsBetweenDisplayChange]))
               .filter(v => v !== null && v > 0);
```

There is no timestamp-equality duplicate filter in the analyzer: a
zero/negative/NA `MsBetweenDisplayChange` row is excluded, and every
positive-valued row is kept. For `ArcPower.ScreenSharpen.exe`, the analyzer
splits rows by swap-chain address: `real` rows have
`SwapChainAddress !== '0x0'`; `zero` rows have
`SwapChainAddress === '0x0'` and are reported separately (`zeroRows`,
`zeroDisp`) and never merged into the real helper series.

- **Game displayed interval**: positive `MsBetweenDisplayChange` values for
  `SandFall-Win64-Shipping.exe` (the same series used by the P0 tables).
- **Game present interval**: positive `MsBetweenPresents` values for the game.
- **Helper present**: a helper row on the real swap chain
  (`SwapChainAddress !== '0x0'`) counted in the real present series; the
  helper `presents=` teardown counter is the cross-check and the PresentMon
  real helper row count must agree within 1%. The `0x0` zero rows are not
  helper presents.
- **Helper displayed frame**: a helper real-swap-chain row
  (`SwapChainAddress !== '0x0'`) whose `MsBetweenDisplayChange` is numeric
  and `> 0`. Rows with missing/`NA`/non-numeric/zero/negative
  `MsBetweenDisplayChange` or `SwapChainAddress === '0x0'` are excluded
  (`zeroRows`/`zeroDisp` reported separately); no same-timestamp duplicate
  filter is applied.
- **Coverage** = `helper real displayed frames / helper real presents` in
  the cell (e.g. P0 source 78.48 disp/s / 87.56 pres/s = 89.6%). Reported as
  both the ratio and percentage; also report game displayed coverage
  (`game displayed frames / game presents`) for the Dec 9 anomaly.
- **Refresh quantum `T`**: `1000 / refreshHz` from the cell's
  `INFO COMPOSITION refreshHz=` (179.999 Hz -> T = 5.5556 ms). Integer
  quantum multiples are `k*T` for k >= 1.
- **At-the-quantum histogram tolerance**: a displayed interval is "at the
  quantum" when `|interval - round(interval / T) * T| <= 0.25 ms`. The
  histogram reports the fraction of displayed intervals at 1T, 2T, 3T, ... and
  the at-quantum fraction; for `--present-min-ticks=2` the nominal tick
  interval is 2T = 11.111 ms, and the histogram must still show the 1T/2T/3T
  distribution. A "quantum miss" is an interval outside the 0.25 ms tolerance
  of every integer multiple.
- **Holds >3x (and descriptive >1.5x)**: for a given FG state, pool the
  `MsBetweenDisplayChange` intervals of its AIS-OFF cells and take the pooled
  median `M_off`. A hold >3x is a displayed interval `> 3 * M_off`;
  holds >1.5x is `> 1.5 * M_off`. Report count, count per minute, and longest
  hold per cell; also report the same counts for the helper displayed series
  against the game OFF median (clearly labelled helper series).
- **Gaps >20 ms**: count (and percentage) of consecutive intervals exceeding
  20.000 ms in a series: `MsBetweenDisplayChange` for the game and for the
  helper, and `MsBetweenPresents` for the game. Each count is reported in the
  tables; the gate uses the game `MsBetweenDisplayChange` gaps >20 ms.
- **Percentiles (p50, p95, p99; exact P0 analyzer formula, no
  interpolation):** sort the filtered series ascending and take
  `index = min(n - 1, max(0, floor((n - 1) * p)))`, returned as
  `Number(sorted[index].toFixed(3))`. This is the exact `pct`/`stats`
  implementation of the P0 analyzer
  `artifacts/asr-e33-20261229/opt-scripts/opt-analyze.mjs`, which computed
  the P0 baseline tables; no linear interpolation is used and the P0
  baselines need no recomputation for this formula:

  ```js
  const pct = (arr, p) => {
    if (!arr.length) return null;
    const s = [...arr].sort((a, b) => a - b);
    const i = Math.min(s.length - 1, Math.max(0, Math.floor((s.length - 1) * p)));
    return +s[i].toFixed(3);
  };
  ```

  `max` = `Number(Math.max(...arr).toFixed(3))` and `mean` =
  `Number((sum / n).toFixed(3))` (the same `stats` implementation).
  `variance`, if reported, is the population variance of the same filtered
  series rounded to 3 decimals.
- **Game p99**: `pct(gameDisplayed, 0.99)` using the exact formula above.
- **1%-low (worst-1% mean):** sort the filtered series ascending; let
  `K = max(1, ceil(0.01 * n))`; 1%-low is the arithmetic mean of the last
  (slowest) `K` values, returned as `Number((sum / K).toFixed(3))`. This is
  the definition used by the Dec 9/29 tables and
  `artifacts/ais-e33-live-20261229/analyze-e33-presentmon.mjs` ("1%-low =
  mean of slowest ceil(1%*N) intervals"). The P0 `opt-analyze.mjs` does not
  emit 1%-low, so the live analysis must compute it with this exact formula
  from the same filtered series for both OFF brackets and variants; the
  bracket baselines are recomputed under this definition.

## Pre-registered judgement rule

For each of FG ON and FG OFF, the tick cell is judged against the mean of its
adjacent AIS-OFF cells (`off2/off3`):

1. **Primary game-tail rule (pre-registered):** game `MsBetweenDisplayChange`
   p99 (exact `pct(..., 0.99)` formula above, no interpolation) <= (mean of
   the two adjacent AIS-OFF p99 values) + **0.2 ms**. Equivalently, the tick
   cell's p99 minus the adjacent-OFF mean p99 must be <= +0.2 ms. This must
   hold for **both** FG ON and FG OFF (each FG state judged separately; no
   pooling across FG states).
2. **No game-smoothness regression vs source:** game holds >3x and
   `MsBetweenDisplayChange` gaps >20 ms in the tick cell must not exceed the
   paired `source` cell by more than 5% (and the longest hold must not exceed
   the source cell's longest hold by more than 2 ms).
3. **Mechanism invariants (must all hold in every tick cell):**
   `duplicatePresents=0`; `presentFailures=0`; `presentStillDrawing=0`;
   `ringFullTimeouts=0`; `INFO PRESENTER` reports `cadence=tick minTicks=2
   clock=compositor` with no `fallback=`; `INFO CAPTURE_SUMMARY` reports
   `cadence=tick minTicks=2 clock=compositor` with no `fallback=`; no
   `INFO PRESENT_TICK ... fallback=` line appears; rendered frames are not
   re-presented (helper `renders`/`presents`/pending counters and
   `duplicatePresents=0`; PresentMon helper displayed rows are cross-checked
   against the helper present count); and the at-the-quantum fraction (tolerance 0.25 ms)
   is at least 0.95 with no displayed interval shorter than `2*T - 1.0 ms`
   (at most one present per tick and min-ticks 2 enforced).
4. **Calibration sanity:** the overlay-only calibration command above, run
   immediately before the matrix in the same session, reports
   `duplicatePresents=0`, no clock fallback (`INFO PRESENTER`/`INFO
   CAPTURE_SUMMARY`/`INFO PROBE`/`INFO PRESENT_TICK`), and a presented rate
   within +-15% of `refreshHz / minTicks` (~90/s at 180 Hz with
   `minTicks=2`).

### Known implementation risk (pre-registered for live review) and P1 outcome

Tick-edge drain/render ordering can overwrite a completed ready frame before
`tickDecision()` runs and drop that tick: at the tick edge the loop drains the
newest capture and renders it ahead before planning, so a previously completed
frame may be replaced and that tick skipped. The calibration rate and gap
histograms must detect this. If the overlay-only calibration presented rate is
more than 15% below `refreshHz / minTicks`, or if live 3T gaps appear (a
material `3*T` quantum population above the paired `source` cell's 3T
fraction) together with a rate loss against the paired `source` cell, this
ordering will be revisited before promotion.

**P1 live partial outcome and fix (2026-12-30):** the FG ON `FGON_tick_g` cell
(helper `4D5ED610...`) confirmed F4: the inner 2 ms wait loop and the tick edge
unconditionally called `tickDrainLatest()` + `tickRenderAhead()`;
`tickRenderAhead()` rendered whenever a capture was staged even while a
completed/in-flight ready frame was held, `tickRenderPrepared()` replaced the
pending frame and reset its GPU completion query, and `tickDecision()` required
`!tickStaged`. Ready frames were overwritten before planning and ticks skipped
(renders 3585 vs presents 883, `pendingReplaced=2701`); continuous re-renders
also filled the 2-slot WGC ring (`ringFullTimeouts=8`, `droppedStaged=8`) and
the collapse produced a 6T median with four sub-2T intervals. The fix in the
build above: ready-frame state (`tickReadyFrameHeld`) is independent of the
staged slot; render-ahead runs only via `tickMayRenderAhead` when no ready frame
(complete or in flight) is held, a staged capture exists and the display is not
occluded; the tick edge plans without draining/rendering; `tickRenderPrepared`
refuses to overwrite a held ready frame; newer captures only replace the staged
slot (superseded) while ready; the WGC release ring is polled before staging and
the wait loop no longer renders per slice. Live risks remaining: source/game
cadence phase against the 2T tick grid can still miss an eligible tick and
produce occasional 3T intervals; the dynamic clock wait, occlusion wake, GPU
completion timing and WGC ring behaviour still require the fresh live
calibration + full A/B with the new helper; tick stays diagnostic-only and the
default remains `source` until a separate approved promotion decision.

### r4 follow-up (2026-12-30): tick-loop instrumentation, root cause, fix, calibration result

**Outcome: calibration still FAILS Rule 4; matrix NOT RUN; `tick` stays
diagnostic-only and `source` remains the default.** Thresholds were not
changed. The r4 helper added `INFO TICK_STATS` (emitted only under
`ARC_POWER_CAPTURE_STATS=1` in tick mode; never carries `fallback=`) and was
run against the already-running E33 (PID 10336, gameplay, FG ON, foreground;
`%APPDATA%\ArcPower\postprocess-sharpening.json` unchanged
`6A8A813C...` before and after; E33 left open and untouched).

**Instrumentation (`INFO TICK_STATS` fields):** observed compositor ticks and
`tickRate`, `periodMs`, wait slices/timeouts/occluded/failed, per-edge plan
counts (`decisions`, `planPresent`, `holdMinTicks`,
`holdRenderIncomplete`, `holdNoFrame`, `holdDuplicate`, `holdSameTick`,
`skipOccluded`, `skipStop`, `holdClockUnavailable`), present outcomes
(`outcomePresented`/`Deferred`/`Occluded`/`Failed`), observed `tickGapMean`/
`tickGapMax`/`missedTicks`, present gap mean/min/max and
`subMinTickPresents`, **flush → GPU-ready latency** measured by polling the
render-completion event query during the wait slices (`flushToReadyCount`,
`flushToReadyMean`, `flushToReadyMax`), `incompleteAgeMax`, max decision
spacing, and time spent outside the compositor wait (`outsideWaitMean`/
`outsideWaitMax`).

**Root cause (measured): the loss is the GPU render-completion event query
latency under the live game's GPU load, not tick counting, minTicks, loop
order, or missed waits.** The r4 calibration (helper `F6E8EE96...`) over 30 s
observed `ticks=5374` at `tickRate=179.16/s`, `tickGapMean=5.582 ms` (two
ticks = 11.16 ms), `outsideWaitMean=0.111 ms`, `missedTicks=27` (0.5%), and
plan reasons `planPresent=1991`, `holdMinTicks=132`,
`holdRenderIncomplete=3251`, every other reason 0. **The GPU event query took
`flushToReadyMean=14.066 ms` (max 38.722 ms, n=1991) ≈ 2.52 T after flush**,
so an eligible 2T edge (11.16 ms) almost never sees a completed frame while
E33 uses the GPU (read-only Windows GPU Engine counters at the same time:
E33 PID 10336 ≈ 90.9% 3D + 26.0% compute). With one ready frame in flight and
the completed-query-before-present gate, the present interval is at least the
render→GPU-ready latency; the tick grid quantises it to mostly 3T:
`presentGapMean=15.058 ms` (2.70 T), `presentGapMin=10.585 ms`,
`subMinTickPresents=0`, `renders=1992 presents=1991`, `abandoned=1`,
`duplicatePresents=0`, `presentStillDrawing=0`, `presentFailures=0`,
`presentOccluded=0`, `ringFullTimeouts=0`, `admissionTimeouts=0`,
`presentedFps=66.36`. Diagnostic runs on the same E33 confirm the cap:
`--present-min-ticks=1` gave 68.32/s with `holdMinTicks=0` and
`holdRenderIncomplete=3340` (query-latency ceiling, independent of minTicks);
`--present-buffers=3` gave 69.49/s (`flushToReadyMean=12.52 ms`). The earlier
r1 helper `4D5ED610...` re-measured today under the same E33 state gives
67.26/s (2018 presents/30 s) versus its r1 calibration 86.62/s at 06:28, so
the A6ACEADD loop fix did not regress pacing: the r1 pass was measured under a
lighter game GPU load. Calibration cycle 1 (helper `F523460E...`) gave
66.83/s (2005 presents/30 s, `holdRenderIncomplete=3242`, `holdMinTicks=136`)
and one `subMinTickPresents` flag from Present-call duration jitter.

**Code changes kept (strict completed-query gate preserved):**
- Pure `planTickPresent` gains phase-timed eligibility inputs
  (`tickSpacingKnown`/`tickSpacingOk`); the live `tickDecision` passes
  wall-clock spacing since the last accepted Present against
  `minTicks * period - 0.75 ms` (period from `DwmGetCompositionTimingInfo`,
  first-gap fallback), so a tick edge that was not observed does not stretch
  the 2T grid; the pure counter path stays the default for probes/tests.
- Present-completion-anchored min-ticks spacing so two Present calls are never
  closer than `minTicks*period - 0.75 ms` even when one Present call took a
  few ms of GPU backpressure (cycle 1 had one diagnostic sub-min present gap;
  cycle 2 has `presentGapMin=10.585 ms`, `subMinTickPresents=0`).
- Overlay-only probe tick loop: non-blocking admission/render-ahead retries
  now run only between compositor waits (inside the timeout-slice loop), never
  in a blocking retry outside the clock wait.
- Wait-slice polling of the render-completion event query
  (`tickPollGpuReady`) plus the exact `flushToReady*` measurement, and the
  same wait/edge/decision bookkeeping in the probe-both and product SCALE tick
  loops.
- `--probe-tick-plan` extended: spacing grant/hold/no-bypass planner cases and
  a phase-timed model (post-present work > 1 tick hides every other tick edge;
  still 2T presents ≈ 90/s, no sub-2T gap, no duplicates/overwrites, occlusion
  skip+recovery, skip-reason counters).

**Why this does not pass Rule 4 as written:** with one rendered frame in flight
and a completed GPU event query required before Present, the present rate is
bounded by `1 / mean(render→GPU-ready)` ≈ 71/s under this game load (66.4/s
after tick quantisation), below the 76.50/s floor. Reaching ~90/s with the
strict gate requires hiding GPU scheduling latency (for example two rendered
frames in flight / a deeper present pipeline, or an amended completion
definition such as Present ordered after the flushed render on the same
immediate context). Both change the pre-registered mechanism ("one ready frame
plus one staged slot", "requires a completed GPU render event query") and the
first also changes swap-chain buffer depth (default `buffers=2`); neither is a
threshold loosening and neither was made here. The lead must decide whether to
amend the pre-registration/design (and re-run calibration + full A/B) or keep
`tick` diagnostic-only.

**If any rule fails for either FG state, `tick` stays diagnostic-only and is
not promoted; `source` remains the default.** If a rule passes, promotion
still requires a separate approved change; this experiment never edits the
default cadence, buffers, latency, capture interval, ASR DWM route, combined
cursor/click/gesture behaviour, FSR shaders, overlay styles/input, or border.

### r5 amendment (2026-12-30): GPU-submitted ordering completion rule

**Amended before the live A/B, after the r4 GPU-query latency finding;
thresholds unchanged.** r4 measured that presenting only after a completed GPU
render event query caps the tick presenter at the query latency
(`flushToReadyMean=14.066 ms ≈ 2.52 T` under E33's GPU load, 66.36/s), because
one ready frame is in flight and every other plan reason was zero. The
completion definition for tick mode is therefore amended from "GPU render
event query completed before Present" to **GPU-submitted ordering**:

- A frame rendered and flushed on the same immediate context before Present is
  presentable at the next eligible compositor tick **without CPU-waiting for
  the render event query**. DXGI flip/DComp queue ordering guarantees the
  submitted GPU work completes before display; the frame-latency waitable
  token/buffer availability still gates backbuffer reuse (if the token is not
  available, rendering is skipped/held rather than overwriting a buffer still
  in flight).
- The event query is kept **diagnostic only**: `INFO TICK_STATS` reports
  query-ready age via `presentQueryReady` / `presentQueryPending` /
  `presentQueryAgeMean` / `presentQueryAgeMax` alongside the existing exact
  `flushToReady*` measurement; a pending query never blocks Present.
- All mechanism guards are unchanged: one new frame per compositor tick;
  Present only when the render was submitted (incomplete/unsubmitted work is
  held as `render-incomplete`); the same serialized frame is never presented
  twice (`duplicatePresents=0`); render-ahead waits while a ready frame is
  held; the 100 ms stale-frame discard; `--present-min-ticks` and phase-timed
  spacing (never sub-2T); occlusion, STOP and message pumping; `source` and
  `display` paths, defaults, buffers and reporting remain unchanged.
- `planTickPresent` now gates on `renderSubmitted` (the gate) and treats
  `renderQueryComplete` as diagnostic; `--probe-tick-plan` pins that a
  submitted render presents while the query is pending (including the
  stateful models with a 14 ms query latency: ~540/540 presents, zero
  incomplete holds, no duplicates/overwrites, occlusion skip/recovery), while
  unsubmitted renders still hold, and duplicate/same-tick/min-ticks guards
  stay in force.

**Build (r5):** `ArcPower.ScreenSharpen.cpp`
`B4F99E22D2C94AD2B091B4D9140358EE4005BB686680E057798823548C7E9EC4`;
probe exe `ArcPower.ScreenSharpen.probe.exe`
`4DB1EA18B94923CBE4B8CFF411EE77F2391F90EEA900A7AB80620EF7D29321D7`
(904,704 B); committed helper `ArcPower.ScreenSharpen.exe`
`4681BEF79569BFACEE01FD28F23B3DA19E8375DB54704B6B63C6C650FD2CB1F8`
(904,704 B), pinned in `src-tauri/src/backend/postprocess_sharpening.rs`;
release host `arc-power-tauri.exe` `1529FD2F96CAC0DA332471816CAFDE0B008C4F0BA4D9258EF4DCB6B1BC85D24B`
(`40,267,264` B); unchanged headers ThumbnailAsr `61E39372...`,
CursorTransform `66DBE34D...`, WindowCapture `A5C9D4A0...`, FSR
`B5DAFD90...`. Headless probes: 17 of 18 exit 0 including
`--probe-tick-plan`; `--probe-combined-cursor` exits 1 in this desktop/E33
session with the same `spriteSeen=0`/`drawFail=1` failure on the r4 helper
`F6E8EE96...` and unchanged assertions (environmental, not caused by this
change); `--probe-dwm-fill` was not run.

**r5 overlay-only calibration result (helper `4681BEF7...`, running E33
PID 10336, gameplay FG ON, foreground; config unchanged `6A8A813C...`):**
30 s run 1 presented **87.69/s** (2631 presents, 2632 renders, `abandoned=1`),
run 2 (repeat) **88.06/s** (2642 presents, 2643 renders, `abandoned=1`) —
both within the pre-registered 76.50–103.50/s Rule 4 window (~90/s target,
-2.3% / -2.2%). Both runs: `cadence=tick minTicks=2 clock=compositor`
(`buffers=2`), no fallback lines, `complete=1 cancelled=0`,
`duplicatePresents=0`, `presentStillDrawing=0`, `presentFailures=0`,
`presentOccluded=0`, `ringFullTimeouts=0`, `droppedStaged=0`,
`maxRingHeld=0`, `pendingReplaced=0`, `staleTimeouts=0`,
`subMinTickPresents=0`, `presentGapMean=11.40/11.35 ms` (2.05/2.04 T, min
10.51/10.53 ms), `holdRenderIncomplete=0` (r4: 3251), `holdMinTicks
=2313/2301`, `holdNoFrame=426/432`, `holdDuplicate=0`, `holdSameTick=0`,
`presentQueryPending=1717/1762` vs `presentQueryReady=914/880`
(`presentQueryAgeMean≈10.0 ms`, max 16.2/17.0 ms), `flushToReadyMean=9.11/
9.12 ms`, `ticks=5370/5375` at ~179/s, `missedTicks=30/24`, `outsideWait
Mean=0.143/0.144 ms`, `admissionTimeouts=535/543` (non-blocking waitable-token
retry slices, not present failures), `renders≈presents`, ring counters clean.
Overlay-only calibration **PASSES Rule 4**; the full live A/B matrix is still
pending a separate live run and is not claimed here. `tick` remains
diagnostic-only and the default remains `source`.


## Reporting and artifacts

Live A/B result must be recorded in a separate dated evidence file under
`artifacts/` with the helper SHA `4681BEF79569BFACEE01FD28F23B3DA19E8375DB54704B6B63C6C650FD2CB1F8`,
PresentMon/analyzer versions, per-cell CSVs and helper stdout/stderr. The P1
partial live data for the earlier `4D5ED610...` helper (which failed the
mechanism gates) is recorded separately under `artifacts/track-b-p1-live-20261230/`.
The r4 overlay-only calibration (helper `F6E8EE96...`, cycle 2; cycle 1
`F523460E...`) and diagnostic outputs are under
`artifacts/track-b-p1-live-20261230-r4/` (`live/CAL_overlay_only_tick.*`,
`live/CAL_overlay_only_tick.cycle1.*`, `out/diag-*.*`); the r4 matrix was not
run. The r5 overlay-only calibration under GPU-submitted ordering (helper
`4681BEF7...`) is under `artifacts/track-b-p1-live-20261230-r5/`
(`live/CAL_overlay_only_tick.*`, `live/CAL_overlay_only_tick_repeat.*`,
`out/probes-r5.log`, `out/cargo-*.log`, `out/tsc.log`,
`out/node-test-src.log`). This document pre-registers the rules; the r5
calibration passes Rule 4 and the fresh live A/B result is not claimed here.
