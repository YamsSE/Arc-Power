# DDA diagnostics: log timestamps, frame lifetime, cadence probe

9 December 2026. Scope: `src/main/sharpening-runtime/ArcPower.ScreenSharpen.cpp`.
The committed `ArcPower.ScreenSharpen.exe` and its three SHA-256 pins are
unchanged; this work builds `ArcPower.ScreenSharpen.probe.exe` through
`build-screen-sharpen.ps1 -ProbeOutput`.

## Why

An Expedition 33 `GPUCrash` occurred 9 s after a Desktop Duplication AIS
overlay engaged. Forensics could not attribute it: DRED/breadcrumbs/Aftermath
were off, the engine log was never written, the dump recorded only Unreal's own
fatal raise, and there was no TDR or WER entry. `libxess_fg.dll` and friends
were loaded, so the game's own XeSS path is as plausible as the helper. The
next failure must leave enough evidence behind to tell the two apart.

## R4: helper log timestamps are CLI-only (confinement)

Every helper stdout status line can carry a prefix:

```text
[12:34:56.789 +1234ms] READY screen-sharpen-v1
```

- Format: `[HH:MM:SS.mmm +Nms] ` — local wall clock (24 h, milliseconds) plus
  monotonic milliseconds since process start (QPC-based).
- Enable only with the explicit `--log-timestamps` CLI flag. Without it the
  output is byte-identical.
- `ARC_POWER_LOG_TIMESTAMPS` is **ignored**. A managed app launch inherits the
  app's environment, and both protocol consumers
  (`src/main/sharpening-screen.js` and
  `src-tauri/src/backend/postsharpening.rs`) anchor on unprefixed
  READY/ACTIVE/IDLE records. An inherited variable must never be able to prefix
  those records and break a managed launch.
- Only `statusLine` (stdout) is affected; `WARN`/`ERROR` on stderr are
  unchanged.
- `--probe-log-timestamp` pins both forms:
  `[12:34:56.789 +1234ms] READY screen-sharpen-v1` and the byte-identical
  disabled string, and proves that `ARC_POWER_LOG_TIMESTAMPS=1` alone does not
  enable the prefix.

The `--help` text states the rule and the format.

## R5: DDA frame lifetime

The duplicated frame is now released immediately after `CopySubresourceRegion`
and before any shader pass or `Present(0, 0)`. Previously the frame was held
across the FSR1/RCAS work and the blocking present, keeping the desktop
duplication surface checked out for the whole render.

The RAII `FrameRelease` guard is unchanged and still releases on every exit
path, including `continue` from a failed `showOverlay`/cursor arm and any
exception before the copy. `release()` is idempotent, so the early release and
the destructor cannot double-release.

This is a lifetime fix only: the cadence, present behaviour, shaders, capture
bytes and user-visible output are unchanged.

## R6: DDA acquisition cadence probe (measure only)

`AcquireNextFrame(0)` is still polled exactly as before, with the same 2 ms
`waitForMessages` on idle. The cadence was deliberately **not** changed.

Set `ARC_POWER_DDA_CADENCE=1` on a Desktop Duplication run to print one
diagnostic line at `STOP`:

```text
INFO DDA_CADENCE seconds=… acquires=… frames=… timeouts=… acquisitionsPerSecond=…
  acquireCallMs=… idleWaitMs=… idleWaits=… presentBlockMs=… blockedMs=… blockedPercent=…
```

- `acquisitionsPerSecond` = successful frame acquisitions / measured seconds.
- `acquireCallMs` = total wall time inside `AcquireNextFrame`.
- `idleWaitMs` / `idleWaits` = the 2 ms idle message wait.
- `presentBlockMs` = wall time inside the blocking present.
- `blockedMs` = `idleWaitMs + presentBlockMs`; `blockedPercent` = its share of
  the measured session.

The counters are inert unless the variable is `1`; the product path performs no
extra clock query. A later live run can judge whether a 10–16 ms cadence is
safe.

`--probe-dda-cadence` is a headless counter/report probe with synthetic
timings (it opens no duplication session). It prints the exact shape:

```text
INFO DDA_CADENCE seconds=1.000 acquires=3 frames=2 timeouts=1 acquisitionsPerSecond=2.00
  acquireCallMs=5.0 idleWaitMs=4.0 idleWaits=2 presentBlockMs=5.0 blockedMs=9.0 blockedPercent=0.9
```

**No live acquisitions/second number is produced here: acquiring a frame
requires the live GPU output, which this task forbids. The real number needs a
live Desktop Duplication run with `ARC_POWER_DDA_CADENCE=1`.**

## R7: Desktop Duplication is refused for SCALE (decision)

The A/B harness produced two SCALE+DDA exposures. They are recorded here and
were not re-run for this change:

- **60 s exposure.** The game presented **nothing** to PresentMon for the whole
  overlay window; the first row appeared exactly when the helper logged
  `IDLE`. DDA cadence reported `acquisitionsPerSecond=5.78`, 3,872 timeouts,
  **99.2% blocked**, and 349 distinct frames from 4,221 acquisitions.
- **120 s exposure.** **`GPUCrash`**, `SecondsSinceStart=6030`, 116.7 s after
  DDA engaged, with no TDR, no WER entry and no game log. During the exposure
  the game's GPU 3D utilisation collapsed to a **10.8% mean** (12 of 24 samples
  at 0%) against a ~93% baseline, while CPU stayed active and the window stayed
  message-responsive: starved, not hung.
- The identical crash happened on the **first** DDA exposure (9 s), so this
  reproduces.

**Decision.** Desktop Duplication is unreachable for SCALE/AIS. The refusal
lives in `decideCapture(preference, CaptureContext::ScaleWindow)`, the single
function that resolves the capture route for both the product path and the
probe. A SCALE request that arrives with `--capture=dda` or
`ARC_POWER_CAPTURE=dda` resolves to Windows.Graphics.Capture and emits exactly
one stderr warning:

```text
WARN CAPTURE requested=dda applied=wgc reason=scale-desktop-duplication-refused; Desktop Duplication is disabled for window scaling because it starves the game's presentation path and has reproduced a GPU crash on Intel Arc; window capture will be used instead
```

The INFO PRESENTER line repeats the refusal as
`capture=wgc captureRequested=dda captureReason=scale-desktop-duplication-refused`.
Nothing falls back silently: the warning is on stderr even when no overlay is
created. Because the decision is made inside `decideCapture`, no caller can
route SCALE through DDA, and the DDA branch is unreachable for `command.scale`.

**Legacy SET is unchanged.** `decideCapture(..., LegacySet)` still returns DDA
with `reason=legacy-set-desktop-duplication`; `--capture=wgc` there still falls
back with `captureReason=legacy-set-has-no-window-capture`. `--capture` and
`ARC_POWER_CAPTURE` remain for the legacy route and for diagnostics; only the
`dda` value is refused for SCALE.

**The shipped route is unaffected.** Production never passes `--capture` and
never sets `ARC_POWER_CAPTURE`, so SCALE has always resolved to WGC (`auto`).
The only way to reach DDA on SCALE was the switch added for this diagnosis, and
that switch no longer has a DDA position.

### Probe assertions

`--probe-presenter-selection` now pins both directions without a device:

- `SCALE` + `capture=dda` ⇒ `route=wgc`, `fallback=1`, `requested=dda`,
  `reason=scale-desktop-duplication-refused`, plus the exact warning text
  above. The probe also asserts that `auto` and `wgc` carry no refusal.
- `SET` + `capture=dda` ⇒ `route=dda`, `fallback=0`,
  `reason=legacy-set-desktop-duplication`, and no refusal warning.

The presenter default was corrected in the same change: `auto` and
`legacy` resolve to the shipped `legacy-composition` presenter, `flip` is a
CLI-only diagnostic, and `ARC_POWER_PRESENTER=flip` is rejected. The probe also
pins `overlay-only` ⇒ `capture=none` and rejects an incompatible
`--capture` request instead of relabelling the cell.

Observed from `ArcPower.ScreenSharpen.probe.exe --probe-presenter-selection`:

```text
presenter-selection-probe capture-wgc=INFO PRESENTER path=flip-discard-hwnd buffers=2 latency=2 syncInterval=0 waitable=true layered=false capture=wgc
presenter-selection-probe capture-dda=INFO PRESENTER path=flip-discard-hwnd buffers=2 latency=2 syncInterval=0 waitable=true layered=false capture=wgc captureRequested=dda captureReason=scale-desktop-duplication-refused
presenter-selection-probe scale-dda-warning=CAPTURE requested=dda applied=wgc reason=scale-desktop-duplication-refused; Desktop Duplication is disabled for window scaling because it starves the game's presentation path and has reproduced a GPU crash on Intel Arc; window capture will be used instead
presenter-selection-probe PASS auto=legacy-default env-flip=rejected cli-flip=diagnostic-only cli-over-env reporting=exact capture=cli-over-env unknown=warn+auto fallback=legacy-set-reported scale-dda-refused
```

All eight probes pass from the probe executable:
`--probe-command-parser`, `--probe-mouse-mapping`,
`--probe-mouse-dispatcher`, `--probe-fsr-shader`,
`--probe-capture-pacing`, `--probe-presenter-selection`,
`--probe-log-timestamp`, `--probe-dda-cadence`.

Only the diagnostic artifact was rebuilt
(`build-screen-sharpen.ps1 -ProbeOutput`, probe SHA-256
`72D8974EC0635008A773B8F34A5BC05A7113BE951FCD7FF58B82FA1F8DED9219`). The
committed `ArcPower.ScreenSharpen.exe` still hashes to
`B3A0252FB839013AF2D4BC7C884A1D79E2A67405F3131E61CB1DD5D12038709C`, and its
three pins are unchanged: `src/main/sharpening-screen.js`,
`src-tauri/src/backend/postprocess_sharpening.rs`, and
`test/native-sharpening-staging.test.js`.

## Probe evidence

The eight headless probes pass from the probe executable:

```text
--probe-command-parser        exit 0
--probe-capture-pacing        PASS flipFullQueueAbandoned=0 flipFullQueueBlocked=1 admissionDepthMax=2 discarded=3
--probe-mouse-mapping         exit 0
--probe-fsr-shader            exit 0
--probe-presenter-selection   PASS auto=legacy-default env-flip=rejected cli-flip=diagnostic-only …
--probe-log-timestamp         PASS enabled="[12:34:56.789 +1234ms] READY …" disabled=byte-identical env=ignored cli=--log-timestamps
--probe-dda-cadence           PASS acquires=3 frames=2 timeouts=1 idleWaits=2 reset=1
```

`--probe-capture-pacing` now proves the discard accounting: a generic Present
failure, a redraw that replaces a still-pending busy image, and teardown each
increment `abandoned` exactly once (`discarded=3`), while a successful
full-queue present keeps `abandoned=0`. It also drives the real completion
path, including the product throw path, and proves teardown does not re-count a
frame already discarded. It derives `admissionDepthMax` from real software
admissions instead of seeding it.

A stdin `STOP` run with no flag produced exactly `READY screen-sharpen-v1`,
and so did a run with `ARC_POWER_LOG_TIMESTAMPS=1`: the variable is ignored.
`--log-timestamps` produced the prefixed form
`[HH:MM:SS.mmm +Nms] READY screen-sharpen-v1`, which is why it is confined to
an explicit standalone diagnostic.

Committed binary (unchanged):
`B3A0252FB839013AF2D4BC7C884A1D79E2A67405F3131E61CB1DD5D12038709C`.

## A/B harness evidence gate

The capture-route A/B harness lives outside the repository at
`%LOCALAPPDATA%\Temp\opencode\ap-ais\ais-capture-ab\`. Its gate is documented in
`EVIDENCE-GATE.md` there and is shared by the runner and the analyzer
(`ais-evidence.ps1`). The game-log requirement is three-state, not pass/fail:
`present`, `unavailable(disabled)` (empty before and after; this install
writes no Unreal log even while the game runs, so this does **not** void the
cell), and `missing(expected)` (logs existed before but not after, or the
directory became unreadable; this voids). PresentMon CSV, the ±30 minute
System event excerpt, and helper stdout/stderr (helper cells) remain mandatory.
A crash cell replaces the game log with a copied `UECC-*` crash folder; a
crash cell without that folder is void. A crash cell with the folder passes the
evidence gate but is still excluded from performance means. `run.json` and
`load.csv` must also agree on the helper count.

Because this title logs nothing, **DRED/breadcrumbs are the only route to a
GPU-fault detail**, so the gate treats a crash folder and its dump as the
primary evidence.

The known `r1-control-a` defect (`load.csv helper=1` in all 29 samples vs
`run.json helper: null`) is repaired in place with the original preserved as
`load.csv.pre-repair` and a `data-repair.json` record. The sampler now counts
helper processes by name and never queries PID 0. The derived `metrics.json`
cache was regenerated (original kept as `metrics.json.pre-repair`), so it no
longer carries `loadMax.helper=1`. The cell remains void under the new gate:
it predates the evidence recorder, so its game-log verdict is
`missing(expected) — game-log evidence was never recorded`, and it has no
System excerpt. That is the honest outcome.