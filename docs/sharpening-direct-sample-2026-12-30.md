# Direct-sample RCAS: flag-gated diagnostic experiment (2026-12-30)

30 December 2026. Track B load diagnosis, flag-gated diagnostic experiment.
Scope: `src-tauri/resources/sharpening-runtime/ArcPower.ScreenSharpen.cpp`,
`src-tauri/resources/sharpening-runtime/fsr1/ArcPower.Fsr1.hlsl`, the rebuilt
committed helper and its pins. **The default remains `off` and flag-off
capture/render/present behaviour (including the copy path) is unchanged**; the
only added output when enabled is `directSample=1` on `INFO PRESENTER` and
`INFO CAPTURE_SUMMARY` (plus the two fallback counters on CAPTURE_SUMMARY).
Promotion is decided later only after a live A/B that passes the
pre-registered gates below.

## Why (GPU-priority sweep + copy hypothesis)

The 2026-12-30 GPU-priority sweep showed `--gpu-priority=abs:24` fixes
FG OFF completely: helper display coverage 94.8%, display interval p50
11.111 ms / p95 16.671 ms / p99 22.227 ms, game unchanged. In FG ON the same
priority setting preempts the game: game p99 22.2 -> 33.3 ms and game display
112 -> 95/s while helper coverage rises to 88%. The helper device's WGC path
still executes a full-frame 5.76 MB `CopySubresourceRegion` (1616x939 WGC
frame -> 1600x900 `cropTexture`) before the tiny AIS-only RCAS draw.

Hypothesis: that full-frame copy is a large preempting GPU packet on the
prioritized helper device. Removing it leaves only the ~0.2-0.5 ms RCAS pass
and the Present on the prioritized device, so `abs:24` may fix FG ON helper
pacing without hurting the game. Independently, skipping the copy reduces GPU
work and helper latency even at baseline priority. `--direct-sample` exists to
measure that hypothesis; it is not a default change.

## Flag

`--direct-sample=<0|1>` (bare `--direct-sample` means 1) or
`ARC_POWER_DIRECT_SAMPLE`, default `0`/off. Precedence follows the existing
pattern: CLI > environment > default. An exact empty `--direct-sample=` is
present as an invalid CLI value (wins over the environment, warns, resolves to
off). Unknown/invalid values warn and use the default 0, never fatal.

Applies only to the WGC AIS-only no-upscale `sharpness > 0` `DirectRcasPs`
path (`SCALE <pid> <creation> 0 <pct>`). The compute EASU/RCAS upscale path,
SET/DDA, ASR and combined cursor routes are unchanged (the same crop-origin/
size load mapping could be extended to the compute path later, but is not
changed here).

## Implementation

- **Flag/report:** resolved once in `wmain` from the shared argv helper
  (bare and `=` forms), the environment, then default. `INFO PRESENTER`
  appends ` directSample=1` and `INFO CAPTURE_SUMMARY` appends
  ` directSample=1 directSampleRenders=<n> directSampleFallbacks=<n>` only
  when enabled; flag-off output is byte-identical to the previous helper.
- **No copy:** with direct sample enabled, `stageCapturedFrame` creates an SRV
  for the WGC capture texture (BGRA8, single mip) and keeps the WGC frame in one
  of the existing 2 ring slots as an *unsubmitted* staged direct source. It
  does not touch `cropTexture`/`cropSrv`. `renderPreparedFrame` binds that SRV
  directly to the new `RcasDirectPS` entry point instead of `cropSrv`/`RcasPS`.
- **Shader crop mapping:** `ArcPower.Fsr1.hlsl` adds `RcasDirectPS` and makes
  `FsrRcasLoadF` interpret `outputViewportOrigin.xy` as the crop origin and
  `.zw` as the crop size (no constant-buffer size change; the existing paths
  keep all four fields zero). Loads inside the crop offset into the WGC frame;
  taps outside the crop return zero, exactly matching `Texture2D::Load`
  out-of-bounds on the old pre-cropped texture. The RCAS math is unchanged and
  in-crop pixels are bit-identical to the copy path (WARP probe: 11 crop cases,
  `maxDirectCropDelta=0`, including top/left/bottom/right, interior non-zero
  origin, full frame, single row/column).
- **WGC frame lifetime/release:** the staged direct slot is not released by
  `pollWgcReleases` or `waitForWgcReleaseSlot`. Immediately after the RCAS
  draw, `completeStagedDirectRender` ends the slot's D3D11 event query, marks
  it submitted, and flushes before Present, so the query completes once the
  GPU has finished reading the WGC texture and the frame is released only when
  the query is observed done. The slot stays in the same 2-slot ring, so at
  most 2 of the 3 WGC pool buffers are held (no pool starvation). A newer
  capture replacing an *unrendered* staged frame releases that frame
  immediately (no GPU work has read it), preserving latest-wins and the tick
  render-ahead semantics. On overlay recreation the ring is cleared exactly as
  on the copy path (the staged frame is dropped once; the next capture renders
  directly). `clearWgcReleaseRing`, `pollWgcReleases`, `waitForWgcReleaseSlot`,
  `resetGraphics` and ring teardown handle submitted vs staged slots.
- **Fallbacks/errors:** if the WGC texture cannot provide an SRV (e.g. a driver
  texture without `D3D11_BIND_SHADER_RESOURCE`), or the crop is not a valid 1:1
  BGRA8 window inside the frame, the helper warns once and falls back to the
  existing copy path for that frame (invalid crops still raise the same
  validation error the copy path raised). If an already-staged direct capture
  does not match the render route/geometry, it is materialized through the
  existing copy path (or fails safely without leaving a slot held); a mismatch
  also warns once. No crash; flag-off source/display behaviour is unchanged.

## Headless validation

- `--probe-direct-sample` (new, WARP only): pins parser/precedence/default,
  exact warning texts, actual argv matching (bare, `--direct-sample=1`,
  exact empty, unknown `--direct-samplex`, last-wins), real environment
  read/restore, `INFO PRESENTER` suffix only-when-on, synthetic crop parity
  (11 cases, `maxDirectCropDelta=0`), staged-hold / render-query hold / release
  ordering, unrendered staged replacement, SRV-unavailable copy fallback with
  copied-pixel verification, invalid-crop rejection, and flag-off copy path.
- `--probe-fsr-shader` updated for the new `RcasDirectPS` entry
  (`entries=VS,EasuPS,RcasPS,RcasDirectPS,EasuCS,RcasCS`); `--probe-fsr-compute`
  passes unchanged; `--probe-wgc-release` passes (stuck-slot model updated for
  the submitted flag).
- Rust/tracked validation: focused pin test
  `bundled_helper_resolves_from_the_source_checkout_and_matches_the_pin` 1
  passed; `cargo test --manifest-path src-tauri/Cargo.toml --lib` 2365
  passed / 0 failed / 35 ignored; `tsc --noEmit` pass; tracked node tests 520
  pass / 0 fail.
- Probe build passed 19 of the 20 run headless probes (all except the
  pre-existing environmental `--probe-combined-cursor` exit 1 with the same
  sprite-draw/`spriteSeen=0` failure as the baseline). `--probe-dwm-fill` was
  not run per the headless-only constraint. No live game/helper/PresentMon/E33
  or Arc Power launch, Sysman/IGCL, packaging or commit was performed.
- `ArcPower.ScreenSharpen.cpp` `CDC3A2E6AA0B482CD947F690D17BE9602D080CB48C63C70CD27DCF19C7B637F1`
- `ArcPower.Fsr1.hlsl` `7A8B85A272B3A773903D44E2ABADF549B58DFCF1083584855E5AD7925AFCCCA4`
  (pinned in `FSR_ASSETS`); headers unchanged: ThumbnailAsr `61E39372...`,
  CursorTransform `66DBE34D...`, WindowCapture `A5C9D4A0...`, ffx headers unchanged.
- probe build `ArcPower.ScreenSharpen.probe.exe`
  `C746E7CB1128390E7F4E635ABA4E5BC520C60C3A1420118FF82CC1878F70506E`
  (973,312 B)
- committed helper `ArcPower.ScreenSharpen.exe`
  `59EC376DE4471D920CB50C1886DC835ED58C9B7736FA451788B25E2F374CC75D`
  (973,312 B), pinned in `src-tauri/src/backend/postprocess_sharpening.rs`
- release host `arc-power-tauri.exe` `3A149CD1AC5CC2F7A1D41CC2B5F69AC1312E32675E4C7A931E3FB4B3EB48F026` (40,267,264 B), embeds the new pin

**Scope of headless evidence:** flag/reporting, shader crop parity on WARP,
ring hold/release ordering and fallback paths. Actual WGC texture SRV
support on the Intel driver, live GPU packet/preemption effect, display
metrics and game impact are live-gate-only evidence; no headless probe claims
them.

## Expected live cells (30 s cells, same E33 scene)

Same E33 setup as the GPU-priority sweep (running E33, gameplay scene, FG
toggled only through the E33 Graphics UI, FG ON shows ~180/s XeSS-FG rows and
FG OFF 0 rows), AIS-only `SCALE <pid> <creation> 0 100`, source cadence (no
`--present-cadence=tick`), 1500 ms helper warmup, then a 30 s PresentMon 2.5.1
cell with `--process_name SandFall-Win64-Shipping.exe --process_name
ArcPower.ScreenSharpen.exe --process_name dwm.exe --qpc_time_ms --timed 30
--terminate_after_timed --no_console_stats --track_frame_type`. Copy the
helper under its real name for PresentMon and verify its SHA-256 is
`59EC376DE4471D920CB50C1886DC835ED58C9B7736FA451788B25E2F374CC75D`. Read
the helper's `INFO PRESENTER`/`INFO CAPTURE_SUMMARY` lines for every cell:
`directSample=1` present only in on cells; `directSampleRenders` should
match rendered AIS frames and `directSampleFallbacks=0` for a clean direct
cell. If fallbacks occur, record the cell's actual behaviour (copy fallback)
rather than relabelling it from flag-on. Verify ring counters clean
(`ringFullTimeouts=0`, `maxRingHeld<=2`, no dropped-staged regression).

For each FG state (FG ON and FG OFF), run in order with adjacent AIS-OFF
brackets (no helper process) between variants:

```text
off1 -> off -> off2 -> direct -> off3 -> abs24 -> off4 -> abs24+direct -> off5
```

Cells: `off` = helper baseline (no `--direct-sample`, no priority);
`direct` = `--direct-sample=1`; `abs24` = `--gpu-priority=abs:24`;
`abs24+direct` = `--gpu-priority=abs:24 --direct-sample=1`. Optional
follow-up cells if direct passes: combine with `--frame-latency=1` or the
tick presenter only under a separate pre-registered cell. Each variant is
compared with the mean of its adjacent AIS-OFF brackets; bracket acceptance:
adjacent OFF cells agree within 0.5 ms on game p99 and within 0.5 ms on 1%-low
displayed interval, otherwise retake the pair. Use the exact metric
definitions from `docs/sharpening-present-clock-2026-12-30.md`.

## Pre-registered acceptance gates

Same gates as `docs/sharpening-gpu-priority-2026-12-30.md` (both FG ON and FG
OFF unless noted; failure keeps `--direct-sample` diagnostic-only and default
off):

1. **Helper display coverage** >= 85%.
2. **Helper display interval**: p50 <= 11.2 ms ideally (required <= 16.7 ms),
   p95 <= 22.3 ms, p99 <= 27.9 ms.
3. **Tail counts** per 30 s cell: holds >3x <= 30; gaps >20 ms <= 150.
4. **PresentMon helper latency**: `MsUntilDisplayed` p50 <= 13 ms,
   p95 <= 25 ms; `MsRenderPresentLatency` p50 <= 3 ms, p95 <= 8 ms.
5. **Game Rule 1:** game `MsBetweenDisplayChange` p99 <= (mean of adjacent
   AIS-OFF p99 values) + 0.2 ms.
6. **Game Rule 2:** game holds >3x and gaps >20 ms must not exceed the paired
   `off`/source cell by more than 5%, and the longest hold must not exceed it
   by more than 2 ms.
7. **Mechanism cleanliness:** ring counters clean, `directSampleFallbacks=0`,
   `duplicatePresents=0`, `presentFailures=0`, `presentStillDrawing=0`, no
   stale/pending discard regression; helper present counter and PresentMon
   real helper rows agree within 1%.
8. **Flag-off unchanged:** the `off` cell matches the previous helper baseline
   within bracket noise and its `INFO PRESENTER`/`INFO CAPTURE_SUMMARY` lines
   contain no `directSample` fields.
9. **Direct applied:** every `direct`/`abs24+direct` cell shows
   `directSample=1`, `directSampleRenders>0`, `directSampleFallbacks=0`, and
   (for `abs24` cells) the matching `INFO GPU_PRIORITY` readback lines.

## Risks

- **Crop parity:** direct loads are 1:1 and masked to the crop rectangle; any
  driver difference in out-of-bounds Load behaviour would show at crop edges.
  The WARP probe pins exact parity; a live visual check of the client edges is
  part of the cell review.
- **WGC texture SRV/driver support:** if the WGC pool texture lacks
  `D3D11_BIND_SHADER_RESOURCE` on a driver, direct setup falls back to the
  copy path with one warning and `directSampleFallbacks>0`; such a cell tests
  the fallback, not the optimization.
- **Frame hold/release:** the WGC frame is held until the render query
  completes; a query/driver stall would hold a ring slot and time out new
  captures exactly like the copy ring. The ring remains bounded at 2 of 3
  pool buffers; `maxRingHeld`, `ringFullTimeouts` and `droppedStaged` gate
  this.
- **Residual GPU cost:** direct sample removes the full-frame copy but still
  submits the RCAS draw and a Present; if `abs:24` still preempts the game in
  FG ON, the hypothesis is falsified rather than proved and the flag stays
  diagnostic-only.
- **No default/packaging change:** `off` remains the default; live evidence
  on Intel Arc B580 / Windows with HAGS is required before any promotion.
- **All-hardware safety:** only helper render/present code changes; no global
  OS/driver setting, no privilege elevation, no Sysman/IGCL probe, no live
  runs in this change.

## Reporting and artifacts

Live A/B results must be recorded in a separate dated evidence file under
`artifacts/` with the helper SHA
`59EC376DE4471D920CB50C1886DC835ED58C9B7736FA451788B25E2F374CC75D`, PresentMon
version, per-cell CSVs, helper stdout/stderr containing `INFO PRESENTER` /
`INFO CAPTURE_SUMMARY` (`directSample=1 directSampleRenders=...`) and
`INFO GPU_PRIORITY`, and the analyzer output; the pre-registered gates above
are not changed by this document. Until that live run passes, `--direct-sample`
stays diagnostic-only and `off` remains the default.
