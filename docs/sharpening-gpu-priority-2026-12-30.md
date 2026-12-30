# Helper GPU scheduling priority: flag-gated diagnostic experiment (2026-12-30)

30 December 2026. Track B load diagnosis (r6), flag-gated diagnostic
experiment. Scope: `src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.cpp`,
the rebuilt committed helper and its pin. **The default remains `off` and
flag-off GPU/process scheduling behaviour is unchanged**; the only added output
is one always-logged `INFO GPU_PRIORITY` line at device init. Promotion is
decided later only after a live A/B that passes the pre-registered gates below.

## r6 attribution summary (why this lever)

r6 live A/B on helper `4681BEF7` against the running E33 scene (PID 10336,
FG ON, game GPU utilisation ~91%, HAGS enabled `HwSchMode=2`) attributed the
helper's display loss to GPU scheduling contention rather than helper pipeline
work:

- Helper presented **72.56/s** but was displayed only **44.68/s** (coverage
  **61.58%**). Display interval p50 **22.216 ms**, p95 **44.445 ms**, p99
  **55.569 ms**; holds >3x **276** in 30 s; gaps >20 ms **780**.
- PresentMon helper `MsRenderPresentLatency` p50 **19.01 ms**, p95 **36.51 ms**;
  `MsGPUBusy` p50 **11.81 ms**, while uncontended helper work is only
  **0.2–0.5 ms**. Game App frames are ~**9.5 ms** GPU-busy; DWM pickup is
  **8.29 ms** (about the same ~7 ms as the game).
- FG OFF with the same helper: presented **83.79/s**, displayed **49.17/s**
  (coverage **58.69%**), p50 **16.722 ms**, p95 **38.919 ms**, p99
  **50.019 ms**, completion p50 **13.32 ms** / p95 **27.79 ms**.
- The D3D11 device was created with
  `D3D11CreateDevice(..., D3D11_CREATE_DEVICE_BGRA_SUPPORT, ...)` and no
  priority call was made.

The helper's own pass is short; it is being descheduled behind the game and
DWM, so its presents arrive in bursts and miss display. Research recommended a
primary lever of helper GPU scheduling priority via
`IDXGIDevice::SetGPUThreadPriority`, optionally with process priority class as
a separate variant; source cadence stays first and `--frame-latency=1` remains
another cell. `--direct-sample` is deferred; `tick` stays diagnostic.

## Flag and API implementation

`--gpu-priority=<spec>` / `ARC_POWER_GPU_PRIORITY`, default/empty `off`.
Precedence is the existing pattern: CLI > environment > default. The exact
empty CLI form `--gpu-priority=` is recognized as present, resolves to
`off` with `source=cli`, and overrides a non-empty environment value (r7
review fix; the argv match is a dedicated helper exercised by
`--probe-gpu-priority`). Invalid, unknown, duplicate, conflicting or
out-of-range input warns and resolves to `off`, never fatal.

| token | effect | API / encoding |
| --- | --- | --- |
| `off` | no change (default) | none; `INFO GPU_PRIORITY requested=off` still logged |
| `rel:<n>`, n in -7..7 | relative GPU priority | `IDXGIDevice::SetGPUThreadPriority(n)` |
| `abs:<n>`, n in 16..29 | absolute soft-realtime GPU priority | `IDXGIDevice::SetGPUThreadPriority(0x40000000 \| n)` |
| `proc:high` | helper process priority class | `SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS)` |
| `proc:realtime` | helper process priority class | `SetPriorityClass(GetCurrentProcess(), REALTIME_PRIORITY_CLASS)`; may fail without privilege -> warn once/no-op |

**Absolute-mode encoding (resolved against the SDK headers and documented
API):** `IDXGIDevice::SetGPUThreadPriority` uses bit 30 of the `Priority`
argument as the absolute-priority flag
(`D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE = 0x40000000` in
`d3dkmthk.h`, Windows 10+), ORed with the 5-bit priority value in bits [4:0].
Absolute values 0/1 are idle/normal, 2–15 are reserved, 16–29 are soft
realtime, 30 is hard realtime and 31 is internal use. This experiment exposes
only the 16–29 soft-realtime band and encodes it as `0x40000000 | n`;
`abs:30+` (30 = hard realtime, 31 = internal use; both rejected) triggers a
dedicated warning and falls back to `off`. Values below 16 are rejected. No D3DKMT context handle is needed: the same encoding is
accepted through `IDXGIDevice::SetGPUThreadPriority` as documented.

Tokens are comma-separated and may combine a GPU-priority token with a process
token (e.g. `proc:high,abs:16`, canonical `abs:16,proc:high`); `rel` and
`abs` are mutually exclusive and duplicates are rejected. Canonical reporting
order is GPU priority then process.

Application and safety:

- Applied on the device/init thread right after device creation in
  `Runtime::initializeDevice`, including recreated devices; capture, render,
  present and swap-chain logic are untouched.
- `IDXGIDevice` is queried from the created device; readbacks are
  `GetGPUThreadPriority` and `GetPriorityClass(GetCurrentProcess())`.
- Every device init logs one line, including the off default:
  `INFO GPU_PRIORITY requested=<canonical|off> applied=<canonical|none|off> hr=<hex> gpuThreadPriority=<int|unavailable> processPriorityClass=<idle|below-normal|normal|above-normal|high|realtime|unavailable|unknown> source=<cli|env|default> processHr=<hex>`.
- API/QueryInterface failure warns once per failure category and leaves the
  affected priority unchanged (no-op fallback); a QueryInterface failure leaves
  GPU priority unchanged while combined process tokens may still apply, and the
  helper continues with baseline behaviour. `proc:realtime` without privilege
  warns and no-ops. The flag affects the helper process only and never grants
  privileges. No explicit `SetThreadPriority` is called; `proc:high` /
  `proc:realtime` deliberately raise the whole helper process's CPU scheduling
  class.
- `--probe-gpu-priority` is a CPU-only probe pinning parsing, strict ranges,
  duplicate/conflict rejection, hard-realtime exclusion (30 = hard realtime,
  31 = internal use), CLI>env precedence including the actual argv path for
  exact empty `--gpu-priority=` overriding a non-empty environment, real
  environment read/restore, `0x40000000|n` encoding, process-class name
  mapping and the exact report lines. Existing probes are unchanged.

## Build being measured

Headless validation (r7): all 18 run probe modes pass, including the updated
`--probe-gpu-priority` with `empty-cli-argv=off-over-env` (the actual
`--gpu-priority=` argv path resolving to off/source=cli over a non-empty
environment); `--probe-combined-cursor` exits 1 in this desktop/E33 session
with the same pre-existing `scaled cursor sprite could not be drawn` /
`spriteSeen=0` environmental failure seen on the baseline, assertions
unchanged. Per the headless-only constraint `--probe-dwm-fill` was not run.
No live game, helper, PresentMon, E33/Arc Power launch, Sysman/IGCL, packaging
or commit was performed.

- `ArcPower.ScreenSharpen.cpp` `B2CAE4809E0067701DD88C11204EC24E70892B0D034A6DB92F5FEB6F29976C96`
- probe exe `ArcPower.ScreenSharpen.probe.exe` `CBC4A0A66C0EF67DDDE4D98F99BE60850497AD2989E8DDD8C6ED60967986E813` (935,424 B)
- committed helper `ArcPower.ScreenSharpen.exe` `478122DAB60A16609B897CA59021A1A5EEF03128D18FBE244E4E0304B95EEB14` (935,424 B), pinned in `src-tauri/src/backend/postprocess_sharpening.rs`
- release host `arc-power-tauri.exe` `5CE45B48261D110ECFAA199A6258BBF8901AF22E8A2BC8AA4CB660C7C9543B4B` (40,267,264 B), embeds the new pin (old pin absent)
- unchanged deps: ThumbnailAsr `61E39372...`, CursorTransform `66DBE34D...`, WindowCapture `A5C9D4A0...`, FSR `B5DAFD90...`

**Scope of headless evidence:** parsing/precedence/encoding/report format and
unchanged probes. The actual `SetGPUThreadPriority` acceptance/readback on
the Intel driver, process-class privilege failure, per-cell display gain and
game impact are live-gate-only evidence; no headless probe claims them.

## Live sweep recipe (30 s cells, same E33 scene)

Same E33 setup as r6 (running E33 PID 10336, gameplay scene, FG toggled only
through the E33 Graphics UI, FG ON must show ~180/s XeSS-FG rows and FG OFF
0 rows), AIS-only `SCALE <pid> <creation> 0 100`, source cadence (no
`--present-cadence=tick`), 1500 ms helper warmup, then a 30 s PresentMon 2.5.1
cell with `--process_name SandFall-Win64-Shipping.exe --process_name ArcPower.ScreenSharpen.exe --process_name dwm.exe --qpc_time_ms --timed 30 --terminate_after_timed --no_console_stats --track_frame_type`.
Copy the helper under its real name for PresentMon and verify its SHA-256 is
`478122DAB60A16609B897CA59021A1A5EEF03128D18FBE244E4E0304B95EEB14`. Read the helper's `INFO GPU_PRIORITY` line from its stdout for
each cell: `requested` must match the cell, `source=cli` (or `env` if that
cell uses the env path), `applied` must show every requested component,
`hr`/`processHr` must be `0x00000000`, and `gpuThreadPriority` /
`processPriorityClass` readbacks must be recorded. Any cell whose readback
shows a failed/partial apply is recorded and judged as its actual applied
state (not relabelled as the requested one).

For each FG state (FG ON and FG OFF), run in order with adjacent AIS-OFF
brackets (no helper process) between variants:

```text
off1 -> off -> off2 -> proc:high -> off3 -> rel:7 -> off4 -> abs:16 -> off5 -> abs:24 -> off6
```

Cells: `off` = `--gpu-priority=off` (flag-off scheduling baseline;
priority behaviour must match the previous helper, while reporting adds the
`INFO GPU_PRIORITY` line); `proc:high` =
`--gpu-priority=proc:high`; `rel:7` = `--gpu-priority=rel:7`; `abs:16` =
`--gpu-priority=abs:16`; `abs:24` = `--gpu-priority=abs:24`. Optional
follow-up cells combine a passing variant with `--frame-latency=1` (e.g.
`--gpu-priority=abs:16 --frame-latency=1`); `proc:realtime` is optional and
must be recorded as failed/no-op if the helper is not elevated. Each variant
is compared with the mean of its adjacent AIS-OFF brackets (`off` with
`off1/off2`, `proc:high` with `off2/off3`, `rel:7` with `off3/off4`,
`abs:16` with `off4/off5`, `abs:24` with `off5/off6`). Bracket acceptance:
adjacent OFF cells agree within 0.5 ms on game p99 and within 0.5 ms on
1%-low displayed interval; otherwise retake the pair. Use the exact metric
definitions from `docs/sharpening-present-clock-2026-12-30.md` (no
interpolation percentiles, series filtering, helper real-swap-chain rows) and
compute coverage, display p50/p95/p99, holds >3x, gaps >20 ms,
`MsUntilDisplayed` and `MsRenderPresentLatency`.

## Pre-registered acceptance gates (unchanged from the research handoff)

For a variant to be promoted (only after a separate approved change), it must
pass **all** of these in **both** FG ON and FG OFF unless noted; failure keeps
the flag diagnostic-only and default `off`:

1. **Helper display coverage** >= **85%** (helper real displayed frames /
   helper real presents).
2. **Helper display interval**: p50 <= **11.2 ms** ideally (required
   <= **16.7 ms**), p95 <= **22.3 ms**, p99 <= **27.9 ms**.
3. **Tail counts** per 30 s cell: holds >3x <= **30**; gaps >20 ms <= **150**.
4. **PresentMon helper latency**: `MsUntilDisplayed` p50 <= **13 ms**,
   p95 <= **25 ms**; `MsRenderPresentLatency` p50 <= **3 ms**, p95 <= **8 ms**.
5. **Game Rule 1:** game `MsBetweenDisplayChange` p99 <= (mean of adjacent
   AIS-OFF p99 values) + **0.2 ms**.
6. **Game Rule 2:** game holds >3x and gaps >20 ms must not exceed the paired
   `off`/source cell by more than **5%**, and the longest hold must not
   exceed it by more than **2 ms**.
7. **Mechanism cleanliness:** ring counters clean, `duplicatePresents=0`,
   `presentFailures=0`, `presentStillDrawing=0`, no stale/pending discard
   regression; helper present counter and PresentMon real helper rows agree
   within 1%.
8. **Flag-off scheduling unchanged:** the `off` cell matches the previous
   helper scheduling baseline within bracket noise and logs `INFO GPU_PRIORITY
   requested=off applied=off` with baseline readbacks (reporting adds that one
   line).
9. **Apply reported + readbacks recorded:** each variant cell's `INFO
   GPU_PRIORITY` line shows `requested` == cell spec, `source=cli`, `applied`
   == requested canonical spec (not `none`/no partial apply), `hr=0x00000000`,
   `processHr=0x00000000` (or the documented realtime privilege failure cell),
   and the readbacks are recorded. Readback does not guarantee absolute mode
   was applied (`GetGPUThreadPriority` may return a relative/mapped value);
   the measured display metrics and latency prove effect. A refused/failed
   apply is a failed cell, not a pass by no-op.

## Risks

- **Privilege and preemption:** `proc:realtime` may fail without privilege
  (warn/no-op) and, if it succeeds, can starve system/DWM threads; `abs`
  16–29 is soft realtime and may preempt the game or DWM on the same GPU.
  Neither is allowed as a default, and 30 = hard realtime / 31 = internal use
  are both excluded (`abs:30`, `abs:31`, and any larger value).
- **Game tail regression:** raising helper GPU priority can lengthen game App
  frames or DWM pickup; Rules 1–2 gate this explicitly and must be evaluated
  per FG state against adjacent OFF brackets.
- **Driver honesty/readback:** `GetGPUThreadPriority` readback may report a
  relative/mapped value for an absolute request and some drivers can return
  `S_OK` without changing scheduling; the live sweep must judge by the
  measured display metrics and recorded readbacks, not the HRESULT alone.
- **Hardware/OS generality:** evidence will be Intel Arc B580 on Windows with
  HAGS enabled; absolute mode is Windows 10+ only. Do not generalise beyond the
  measured configuration or change defaults/packaging from this experiment.
- **All-hardware safety:** only the helper process's device/process priority
  is touched, no global OS/driver setting, no privilege elevation, no live
  sysman/IGCL probe, and no change to source cadence/render/present/swapchain
  code. Each failed component is a warning + no-op for that component (GPU
  QueryInterface failure leaves GPU priority unchanged while process tokens may
  still apply).

## Reporting and artifacts

Live A/B results must be recorded in a separate dated evidence file under
`artifacts/` with the helper SHA `478122DAB60A16609B897CA59021A1A5EEF03128D18FBE244E4E0304B95EEB14`, PresentMon version, per-cell
CSVs, helper stdout/stderr containing `INFO GPU_PRIORITY`, and the analyzer
output; the pre-registered gates above are not changed by this document. Until
that live run passes, `--gpu-priority` stays diagnostic-only and `off`
remains the default.

## Render-scoped GPU priority experiment (2026-12-30, later revision)

**Motivation.** The `abs:24` live sweep fixed FG OFF (helper coverage 94.8%,
display p99 22.2 ms) but under FG ON it still raised the game p99 from 22.2 to
27.8 ms while helper coverage reached only 88.0%. The remaining contention
model is that the helper's tiny RCAS render (~0.2-0.5 ms uncontended) needs
priority only while it executes; leaving the whole device at absolute priority
also prioritises the helper's copy/Present/WGC capture/DWM pickup work beside
the FG-ON game. The diagnostic hypothesis is that boosting only around the
RCAS render submission and restoring normal GPU priority before Present and
the next WGC capture keeps the helper's own render fast while no longer
preempting the game's App frames/DWM work.

**Flag.** `--gpu-priority-scope=<all|render>` / `ARC_POWER_GPU_PRIORITY_SCOPE`,
default `all`, CLI > environment > default, invalid (including the exact empty
form `--gpu-priority-scope=`) warns and uses `all`. `all` preserves the
previous behaviour: a `rel`/`abs` GPU token is applied once at device init.
`render` defers only the GPU component to the shared
`renderPreparedFrame` path (WGC source/display/tick and SCALE) and keeps
process-class tokens (`proc:high`/`proc:realtime`) process-wide and applied
once at device init. Legacy SET `render()`/`renderASR()` routes stay at
baseline GPU priority under `scope=render` (diagnostic/ASR-only routes, not
the product source path). Priority stays off by default; scope defaults to
`all`; flag-off scheduling is unchanged.

**Per-render mechanics (scope=render, rel/abs token, DXGI device available).**

1. At device init `applyGpuPriority` queries `IDXGIDevice`, reads the baseline
   `GetGPUThreadPriority` value (for restore), applies any process token once,
   and hands the DXGI device + baseline to the runtime. No high GPU priority is
   left on the device at init.
2. In `renderPreparedFrame`, after validation and before the first GPU command
   (copy-path blit, DirectRcasPs draw including `--direct-sample`, or
   EASU/RCAS compute + blit), `SetGPUThreadPriority(encoded target)` is applied.
3. After the draw (and after `completeStagedDirectRender()` on the direct
   path, which ends its own release query + flush), an event query is ended and
   flushed; the thread spins on `GetData` for at most **50 ms** while boosted
   so the GPU executes the render at high priority.
4. The guard restores GPU priority to the init baseline readback
   (`SetGPUThreadPriority(baseline)`, typically `0`/normal when the readback
   was unavailable) **before** `presentOverlay()` / the tick return, so Present,
   DWM pickup and the next WGC capture occur at normal priority. In tick mode
   the bounded wait happens before the diagnostic tick query and return.
5. Timeout or `GetData` failure resets the wait query, counts a timeout,
   warns once, restores priority and proceeds with Present/next capture
   (never fatal, never hangs). Boost/restore API failures each warn once and
   are counted; an exception after boost restores in the RAII destructor
   without waiting; `resetGraphics`/teardown restores if a boost is ever
   still recorded active. A `IDXGIDevice` query failure at init warns once,
   leaves the render-scope GPU component unavailable (process tokens still
   apply), and the guard is inert.
6. When priority is off (or scope=all), the guard does nothing: no priority
   calls, no extra query End/Flush, and the source/default path is unchanged.

**Reporting.** `INFO GPU_PRIORITY` now always appends `scope=<all|render>`
(after `processHr=`), including the `requested=off` line; this is the only
change to the off/default line (Gate 8 compatibility note: the scheduling
baseline and all earlier fields are unchanged; matching should accept the
appended `scope=all`). Under `scope=render` the init line reports
`applied=` for the init components only: a GPU-only render-scope cell logs
`applied=none` with `scope=render` (deferred, not a failed apply), and a
combined `proc:high,abs:24` cell logs `applied=proc:high` at init. Per-render
evidence is counted in `INFO CAPTURE_SUMMARY`, which appends only when
`scope=render` with a non-off priority spec:
`gpuPriorityScope=render gpuPriorityBoosts=<n> gpuPriorityRestores=<n>
gpuPriorityBoostFailures=<n> gpuPriorityRestoreFailures=<n>
gpuPriorityRenderTimeouts=<n>`. Off/scope=all CAPTURE_SUMMARY output is
unchanged.

**Headless validation (r8, this revision).** `--probe-gpu-priority` extended
with scope parsing/precedence/invalid fallback and actual argv/env paths,
init plan (`all` applies GPU at init; `render` defers a GPU token while
process tokens stay init-once), pure fallback decision (success/timeout/
failure all restore, present allowed) and pure ordering model (boost before
render, EndQuery+Flush before wait, restore before Present, rejected invalid
orders), plus exact report lines including `scope=`.

- `ArcPower.ScreenSharpen.cpp`
  `DD6AA3E7C26AC7E5351665915CE44574051E4B5A90984EFFD54DFD3E5DB278E0`
- probe exe `ArcPower.ScreenSharpen.probe.exe`
  `4E9B78D73E3B5BF5AEAE40C696FCC563B7CC52627E5DB4B5748A34CF1EA80AC5` (992,768 B)
- committed helper `ArcPower.ScreenSharpen.exe`
  `62ACAB4B3889D2CC4AE0D658802968295EC03FCAC53019DC0AF5E08DB781A0AC` (992,768 B),
  pinned in `src-tauri/src/backend/postprocess_sharpening.rs`
- unchanged deps: FSR shader `7A8B85A2...`, ThumbnailAsr `61E39372...`,
  CursorTransform `66DBE34D...`, WindowCapture `A5C9D4A0...`
- release host `arc-power-tauri.exe` `6CC577C5F00A37C45CE73A3A70F4918AE1AFA05AFC66F3E36067069A79154486` (40,267,264 B), embeds the new pin

**Scope of headless evidence:** parser/precedence/report/init-plan/ordering
model and unchanged render path when off/all. Driver priority-toggle overhead,
whether the Intel driver assigns queued GPU packets per submission priority or
only per thread, restore semantics after an absolute priority (whether
`SetGPUThreadPriority(baseline=0)` clears absolute mode as intended), boost
acceptance/readback, per-cell display gain and game impact are live-gate-only
evidence; no headless probe claims them.

**Live cells (30 s cells, same E33 scene and recipe as above; compare against
the `abs:24` scope=all cell).** Source cadence, AIS-only
`SCALE <pid> <creation> 0 100`, 1500 ms warmup, PresentMon 2.5.1 30 s cell,
FG ON and FG OFF separately, with adjacent AIS-OFF brackets between variants:

- `--gpu-priority=abs:24 --gpu-priority-scope=render` (copy path)
- `--gpu-priority=abs:24 --gpu-priority-scope=render --direct-sample=1`
  (direct path; `directSampleRenders` tracks renders, `directSampleFallbacks=0`)
- reference `--gpu-priority=abs:24` (scope=all default, existing r6/r7 cells)
  and `--gpu-priority=off` baseline.

For each scope=render cell verify the helper's `INFO GPU_PRIORITY` line has
`requested=abs:24`, `source=cli`, `scope=render`, `hr=0x00000000`, and
baseline `gpuThreadPriority` readback; verify `INFO CAPTURE_SUMMARY` shows
`gpuPriorityScope=render`, `gpuPriorityBoosts` / `gpuPriorityRestores`
matching rendered frames, `gpuPriorityBoostFailures=0`,
`gpuPriorityRestoreFailures=0`, `gpuPriorityRenderTimeouts=0` (any
non-zero diagnostic is recorded and the cell judged by actual applied state,
not relabelled). Gate 9 for scope=render replaces `applied == requested` with
the deferred-init rule above plus the per-render counters; all other
pre-registered gates (coverage, display interval/tails, helper latency, Game
Rules 1-2, mechanism cleanliness, flag-off baseline) are unchanged.

**Expected tradeoff / risks.** If the driver honours per-submission priority,
the helper render should stay fast and helper display coverage should match or
improve on `abs:24` while the game p99 returns toward the AIS-OFF baseline;
the costs are up to two extra `SetGPUThreadPriority` calls and one query
End/Flush/wait per frame, a possible up-to-50 ms stall on timeout before a
fallback restore, and driver-dependent restore semantics (absolute mode
cleared by baseline `0`; measured readback and display metrics decide). If
the driver applies priority per-thread or ignores mid-stream toggles, the
render-scope cell degenerates to baseline priority (no helper gain) and is
rejected. Default remains `all` (and priority remains `off`) until a separate
approved live A/B passes the gates in both FG states.
