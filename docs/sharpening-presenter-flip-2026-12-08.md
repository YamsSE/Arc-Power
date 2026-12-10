# Screen sharpening presenter: flip-discard HWND vs legacy composition

8 December 2026, decision updated 9 December 2026. Scope:
`src/main/sharpening-runtime/ArcPower.ScreenSharpen.cpp` only. The committed
`ArcPower.ScreenSharpen.exe` and all three SHA-256 pin sites are unchanged;
this work builds `ArcPower.ScreenSharpen.probe.exe` through
`build-screen-sharpen.ps1 -ProbeOutput`.

## Status: diagnostic-only, not shipped

The flip presenter is **not shippable**, and the product default is the shipped
legacy composition presenter. `auto` resolves to legacy. `--presenter=flip`
remains only as an explicit, opt-in diagnostic for measurement work; it is
never selected by default, by `ARC_POWER_PRESENTER`, or by any fallback path.

Why the flip path is rejected:

1. **Click-through is not demonstrated across processes.** `WM_NCHITTEST`
   returning `HTTRANSPARENT` forwards hit-tests only within the owning thread;
   the game is another process. The legacy presenter relies on
   `WS_EX_TRANSPARENT`. No live two-process input test showed the AIS flip
   overlay passing clicks through, so it could block game input.
2. **`Present(0, 0)` blocks.** The flip path presents on the same thread as the
   message pump and teardown. A full queue therefore stalls message processing
   and teardown exactly when the compositor is backpressured.
3. **No measured benefit.** In the partial A/B below, flip and legacy were
   within 0.2 ms on p99 and 1%-low and both presented ~100% of the game's
   frames. There is no pacing benefit to justify the two risks above.

The flip code remains in the probe build for diagnosis; production behaviour is
exactly the shipped composition presenter.

## Historical motivation (kept for context)

The flip prototype was built to address two suspected defects in the shipped
presenter:

1. `Present(0, DXGI_PRESENT_DO_NOT_WAIT)` treats `DXGI_ERROR_WAS_STILL_DRAWING`
   as "drop this frame and retry later". A field run presented 9,423 times
   against the game's 10,773 presents (~87%). A presenter must never abandon an
   admitted frame. The measurement run did not reproduce that abandonment:
   legacy showed `abandoned=0` and ~100% presented frames.
2. The output window is `WS_EX_LAYERED` with `LWA_ALPHA 255` over a
   `CreateSwapChainForComposition` surface. A composed surface cannot hold a
   hardware plane, so the overlay may drag the game into DWM composition. The
   windowed A/B could not observe a plane difference because the game was
   `Composed: Flip` in every cell, with or without the helper.

## Presenter selection

- `--presenter=auto|legacy|flip` (CLI) and `ARC_POWER_PRESENTER` (environment).
- Precedence: CLI, then environment, then `auto`.
- `auto` and `legacy` both resolve to `legacy-composition`. `auto` never
  probes flip. An invalid CLI value is fatal with exit code 2; an invalid
  environment value, including `flip`, is reported and ignored.
- Only an explicit `--presenter=flip` attempts the diagnostic presenter. It
  never degrades silently: on failure it reports
  `ERROR PRESENTER path=flip-discard-hwnd reason=<short> hr=0x...` and exits.

Selection is a pure table (`parsePresenterPreference`,
`parsePresenterEnvironment`, `presenterChoice`, `presenterRequiresFlip`,
`decidePresenter`, `presenterReportLine`) so `--probe-presenter-selection`
pins it without a device.

## Flip presenter contract (diagnostic path only)

The following documents the opt-in flip path. None of it runs unless
`--presenter=flip` is passed explicitly.

- Window class stays `ArcPowerScreenSharpenOverlayV1`, `WS_POPUP`, extended
  styles `WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW |
  WS_EX_NOREDIRECTIONBITMAP`. No `WS_EX_LAYERED`, no
  `SetLayeredWindowAttributes`.
- `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` and its verified readback
  are unchanged and still fatal on failure. `WM_MOUSEACTIVATE` returns
  `MA_NOACTIVATE`, the cursor reset and capture-changed handling are unchanged.
- Hit testing is `WM_NCHITTEST`: `HTTRANSPARENT` for AIS, `HTCLIENT` inside the
  ASR hit region and `HTTRANSPARENT` outside it. `SetWindowRgn` is not called on
  the flip path because it forces composition; it remains on the legacy path.
- Swap chain: `CreateSwapChainForHwnd` with `DXGI_SWAP_EFFECT_FLIP_DISCARD`,
  `BufferCount = 2`, `B8G8R8A8_UNORM`, `DXGI_ALPHA_MODE_IGNORE`,
  `DXGI_SCALING_STRETCH`, `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`,
  no `ALLOW_TEARING`. `SetMaximumFrameLatency(2)` is verified through
  `GetMaximumFrameLatency`; a mismatch is a reported failure (`reason=
  flip-latency-mismatch`), never a silent latency-1 presenter.
- Render targets follow the exposed back buffer. `Present(0, 0)` is blocking:
  a full queue waits, and an admitted frame is never abandoned. Admission
  before touching the back buffer is unchanged (waitable, `MsgWaitForMultiple
  ObjectsEx`, existing timeouts).
- `DXGI_ERROR_DEVICE_REMOVED`/`RESET` logs `WARN PRESENTER deviceLost hr=...`,
  tears the overlay down through the existing capture-recovery path and is
  fatal after three consecutive attempts (`ERROR fatal: PRESENTER deviceLost
  attempts=3`). `DXGI_STATUS_OCCLUDED` consumes the frame and keeps presenting.
  Geometry/monitor/target changes keep the existing recreate path; no
  `ResizeBuffers` was added.
- Reporting: `INFO PRESENTER path=flip-discard-hwnd buffers=2 latency=2
  syncInterval=0 waitable=true layered=false`, or `INFO PRESENTER
  path=legacy-composition reason=<short> hr=0x...` on every overlay creation.
  `INFO CAPTURE_SUMMARY` keeps its existing keys and adds `abandoned`,
  `presentStillDrawing`, `presentFailures`, `presentOccluded`, `presentedFps`
  and `softwareAdmissionDepthMax` (the helper's software admission depth, not
  the DXGI/DWM queue depth).
- The stdin protocol, capture routes, shaders, `fsr1\` assets, mouse-mapping
  maths and RTSS behaviour are unchanged.

## Driver finding: DX11 flip exposes one buffer index

On the tested Intel Arc B580 (adapter `0xe20b`, `\\.\DISPLAY1`),
`IDXGISwapChain::GetBuffer(1)` returns `DXGI_ERROR_INVALID_CALL (0x887A0001)`
for `FLIP_DISCARD` and `FLIP_SEQUENTIAL` HWND chains, and
`IDXGISwapChain3::GetCurrentBackBufferIndex()` stays `0` across presents. The
DX11 runtime exposes the current back buffer through `GetBuffer(0)`; the buffer
rotation is internal. `selectBackBufferTarget()` therefore:

1. asks `GetCurrentBackBufferIndex()`,
2. calls `GetBuffer(index)` and falls back to `GetBuffer(0)` only when the
   driver rejects the indexed buffer,
3. caches the render target by the returned buffer identity and rebuilds it
   when the exposed buffer changes.

This is the portable form of "per-buffer render targets selected by
`GetCurrentBackBufferIndex()`": a driver that rotates the index gets one target
per buffer, and a driver that pins the index gets the current buffer's target.

## Headless evidence (probe exe)

All eight probes pass from `ArcPower.ScreenSharpen.probe.exe`:
`--probe-command-parser`, `--probe-capture-pacing`, `--probe-mouse-mapping`,
`--probe-fsr-shader`, `--probe-mouse-dispatcher`,
`--probe-presenter-selection`, `--probe-log-timestamp`,
`--probe-dda-cadence`.

- `--probe-presenter-selection` pins the corrected table: default/auto and
  `legacy` resolve to `legacy-composition`; environment `flip` is rejected;
  only explicit `--presenter=flip` requests the diagnostic presenter; explicit
  flip failure is fatal; exact report lines; `overlay-only` reports
  `capture=none`; incompatible `--capture` combinations are rejected. It also
  pins CLI-over-env precedence and both capture-route report lines.
- `--probe-capture-pacing` proves discards increment `abandoned`: a generic
  Present failure, a redraw that replaces a still-pending busy image, and
  teardown all count exactly once. Through the real completion path a generic
  failure counts once and a later teardown does not re-count it, including the
  product throw path. It derives `softwareAdmissionDepthMax` from real
  admissions (no seeded `2`), and a successful full-queue present still leaves
  `abandoned=0`.
- Live synthetic cell (`--probe-presenter=overlay-only --presenter=flip`, 10 s)
  from the earlier measurement run: `path=flip-discard-hwnd buffers=2
  latency=2 ...`, 1,457 presents, `abandoned=0 presentFailures=0`. The cell now
  reports `capture=none` and only sets `complete=1` when it actually presents.
- `WM_NCHITTEST` readback on the live flip overlay: AIS returns
  `HTTRANSPARENT (-1)`; ASR scale mode returns `HTCLIENT (1)` inside its hit
  region. This does not prove cross-process click-through.

## Decision on the open risk

`WM_NCHITTEST`/`HTTRANSPARENT` is documented to forward within the owning
thread, which is why the legacy presenter relies on `WS_EX_TRANSPARENT`
instead. No two-process input test demonstrated that the AIS flip overlay passes
clicks through to the game, and the blocking present plus the identical pacing
measurement remove any reason to keep testing it in production. The flip
presenter therefore stays diagnostic-only and the shipped presenter remains the
default.

## Partial live A/B (8-9 December 2026, stopped at the user's request)

Game: Expedition 33 (`SandFall-Win64-Shipping.exe`), 1440x900 windowed, XeSS,
no frame generation, no V-Sync (verified in `GameUserSettings.ini`). PresentMon
2.5.1, `--process_name ... --qpc_time_ms --no_console_stats --track_etw_status
--timed 140 --terminate_after_timed`, unique session names. Order per round:
control -> flip -> legacy -> control, 140 s per cell, helper restarted per cell.

Completed: round 1 control-a, flip and legacy (full 140 s each). Round 1
control-b was terminated at 80 s when the A/B was stopped, and rounds 2-3 never
ran. That control-b capture is contaminated (the game was foreground for only
38% of load samples; 1%-low 111.67 ms), so the interleaved control mean does not
exist and no verdict is possible. All artifacts are in `C:\ap-ais\flip\`
(`r1_control_b.aborted.csv` is the preserved partial capture).

```
cell     game frames  p99 ms  1%-low ms  stutters  helper presents  abandoned  presenter
control 11057        20.51   22.29      13        -                -          -
flip    10890        27.21   28.37      133       10988            0          flip-discard-hwnd
legacy  10852        27.64   28.48      159       10853            0          legacy-composition
```

Frame intervals above are `MsBetweenPresents` (the `MsBetweenDisplayChange`
column is absent for 1,288 flip and 1,442 legacy frames, so the frozen
display-change metric is computed on a biased subset there). `PresentMode` was
`Composed: Flip` for the game in every cell, including the control: in this
windowed configuration the game is composed with or without the helper, so the
missing hardware-plane difference cannot be observed from these rows.

Directional read only (not a verdict): flip and legacy are within 0.2 ms of each
other on p99 and 1%-low, and flip presented 100.9% of the game's frames with
`abandoned=0`. The shipped legacy presenter also showed `abandoned=0` and
presented 100.0% of the game's frames in this run, so the claimed field
abandonment was not reproduced here.

Resume:
1. Re-run the unchanged probe exe
   (`scripts/_flip-ab-run.ps1` -> `scripts/_flip-ab-orchestrator.ps1`, one UAC
   prompt). Complete cells with a CSV > 2 MB are skipped; set
   `APFLIP_FORCE=1` to redo them. Round 1 control-b, rounds 2 and 3 remain
   (9 cells, about 23 minutes).
2. Decide with the pre-registered rule from `C:\ap-ais\flip\plan.txt`.
   `scripts/_flip-ab-analyze.mjs` prints the tables and the criteria check.
3. Consider recording the control `PresentMode` per round first: if the game is
   `Composed: Flip` even without the helper, the composition hypothesis cannot
   be tested in windowed mode and an exclusive-fullscreen or borderless cell is
   the configuration that would expose it.
