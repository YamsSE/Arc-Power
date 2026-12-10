# Present cadence lever: display-tick presentation (diagnostic)

9 December 2026. Scope: `src/main/sharpening-runtime/ArcPower.ScreenSharpen.cpp`.
The committed `ArcPower.ScreenSharpen.exe` and all three SHA-256 pin sites are
unchanged; this work builds only `ArcPower.ScreenSharpen.probe.exe` through
`build-screen-sharpen.ps1 -ProbeOutput`.

## Why

Latency is not the product goal; evenness of visible delivery is. The shipped
path presents once per captured frame, so a long interval between captures is a
long interval between visible updates. This lever tests the opposite policy:
keep the shader proportional to real frames, but drive presentation from the
compositor's tick so the output keeps refreshing while the source stalls.

## The lever

`--present-cadence=source|display` plus `ARC_POWER_PRESENT_CADENCE`, default
**source** (today's behaviour). Precedence is CLI, then environment, then the
default; an invalid value warns
(`--present-cadence expects source|display; using the default source`, or the
`ARC_POWER_PRESENT_CADENCE` form) and falls back to `source`. The environment
cannot override a CLI value.

- `source` - unchanged: one present per captured frame, paced by the legacy
  chain's frame-latency waitable.
- `display` - render only when a new captured frame arrives (the shader stays
  proportional to real frames), but present on every frame-latency-waitable
  tick. A tick with no new capture re-presents the already-sharpened texture
  without re-running the shader. The chain is `FLIP_SEQUENTIAL`, which preserves
  back-buffer contents, so a duplicate shows the image already on screen.

One decision drives both the product loop and the headless probe
(`cadenceAction`): `Render` when a capture is available, `PresentDuplicate`
when the cadence is `display` and an image has been accepted by the display,
otherwise `Wait`. Display cadence also drains captures to the newest one and
counts every replaced frame, so no more than one render is ever queued.

Scope is the **legacy composition presenter on the WGC path** only:
`Runtime::displayCadence()` requires `presenterWaitable`, which only that chain
sets. The DDA chain, the flip presenter and the FSR shaders are untouched.

### Reporting

```text
INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=display
INFO CAPTURE_SUMMARY renders=... presents=... ... superseded=N duplicatePresents=M ... cadence=display
INFO PROBE cell=both complete=... renders=... presents=... superseded=N duplicatePresents=M ... cadence=display
```

`duplicatePresents` counts presents that re-displayed an already-rendered
texture. It is separate from `superseded` (captures replaced before the shader)
and from `abandoned` (admitted/rendered frames that never reached a present). A
duplicate present is never a render, never a superseded capture and never an
abandoned frame.

## Headless evidence

```text
build-screen-sharpen.ps1 -ProbeOutput
source          981EF30C199D2920407C02D3C7C7562FC2235485AE3C62474A7EEFA0F24D356D
WindowCapture.h F066E03120C32D1A33D13E0B59952548AE310D434E5F8A2C7ECC81F4988FB1E5 (unchanged)
probe exe       575038490284C17D9E47C5505B69749274444B5D91BD9B3BD2FFBE54B449C1E5
committed       B3A0252FB839013AF2D4BC7C884A1D79E2A67405F3131E61CB1DD5D12038709C (untouched)
```

All probes pass from `ArcPower.ScreenSharpen.probe.exe`, exit 0:
`--probe-command-parser`, `--probe-log-timestamp`, `--probe-dda-cadence`,
`--probe-capture-pacing`, `--probe-newest-frame`, `--probe-present-cadence`,
`--probe-presenter-selection`, `--probe-mouse-mapping`,
`--probe-cursor-transform`, `--probe-mouse-dispatcher`, `--probe-fsr-shader`.

The new `--probe-present-cadence` is the device-free proof that display cadence
presents duplicates without re-running the shader: it drives a synthetic 60-tick
sequence (30 capture arrivals, one three-frame burst) through the same decision
the product loop uses.

```text
present-cadence-probe PASS ticks=60 display(renders=30 presents=60 duplicatePresents=30 superseded=2) source(renders=30 presents=30 duplicatePresents=0 superseded=2)
```

`--probe-presenter-selection` now also pins: defaults resolve to
`cadence=source`; `source` and `display` are accepted and reported; `both`,
`Display`, `source ` and empty values are rejected with the exact warning text;
the CLI beats the environment; and the tuned line is

```text
INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0 cadence=display
```

Process-level checks (invalid CLI, invalid environment, CLI over a bad and a good
environment value) warn and resolve exactly as pinned; the CLI value silences
the environment warning.

A live 25 s smoke run proved the mechanism end to end before the matrix:
`capturedFrames=1207 renders=1207 presents=2677 duplicatePresents=1470
superseded=21 abandoned=0 cadence=display`. Desktop captures taken during both
cadences (with `--probe-affinity=off`) showed the same mean luminance and
standard deviation, so a duplicate present displays a real image and not an
undefined back buffer.

## Live measurement

Run: 9 December 2026, `SandFall-Win64-Shipping.exe` pid 11628, 1440x900 client,
windowed, 1920x1080 @ 180 Hz panel, game foreground at every cell start. Staged
probe `ArcPower.ScreenSharpen.exe` SHA-256
`575038490284C17D9E47C5505B69749274444B5D91BD9B3BD2FFBE54B449C1E5` (a copy of the
probe build, named so PresentMon's exact `--process_name` matches). Committed
helper `B3A0252F...8709C` untouched. PresentMon 2.5.1, one ETW session at a time,
`--timed 300`, `--terminate_after_timed`, both process names.

Settled-control protocol: 120 s untimed pre-roll discarded, `off1` gated on the
first vs last 100 s of `MsBetweenPresents` (|dp99| and |d1%-low| <= 0.5 ms, up to
two retakes, never start treatment on an unstable control). Order:

```text
off1 -> source -> off2 -> display -> off3 -> source2
```

The second `source` cell gives the variant its own bracket (`off2<->off3`) and
checks that `source` reproduces. Control accepted on attempt 1
(dp99 0.071 ms, d1%-low 0.163 ms). Every cell passed the strict-stdio evidence
gate; helper rows were present in every ON cell and the helper/load agreement was
0/1/0/1/0/1. No crash, no watchdog, no ETW conflict, no hardware probe.

### Game `MsBetweenPresents`

| cell | variant | cadence | used/total | p50 | p95 | p99 | 1%-low | hitches>50ms | GPU busy | helper rows | span s | renders | presents | superseded | duplicatePresents | abandoned | gate |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| off1 | off | - | 23267/23267 | 12.894 | 14.120 | 14.800 | 15.266 | 0 | 99.854% | 0 | - | - | - | - | - | - | PASS |
| source | source | source | 22945/22945 | 13.010 | 14.369 | 15.794 | 20.186 | 0 | 99.860% | 21693 | 299.892 | 22065 | 22065 | 0 | 0 | 1 | PASS |
| off2 | off | - | 23261/23261 | 12.902 | 14.137 | 14.778 | 15.232 | 0 | 99.855% | 0 | - | - | - | - | - | - | PASS |
| display | display | display | 22986/22986 | 13.000 | 14.365 | 15.570 | 19.313 | 0 | 99.855% | 35812 | 299.959 | 16607 | 37330 | 99 | 20723 | 0 | PASS |
| off3 | off | - | 23270/23270 | 12.893 | 14.116 | 14.727 | 15.142 | 0 | 99.855% | 0 | - | - | - | - | - | - | PASS |
| source2 | source | source | 22945/22945 | 13.009 | 14.380 | 15.997 | 20.414 | 0 | 99.863% | 21790 | 299.925 | 22061 | 22061 | 0 | 0 | 1 | PASS |

`renders = presents` in both `source` cells and `duplicatePresents = 0`: the
default is unchanged. In `display`, presents split exactly into
16607 rendered + 20723 duplicates = 37330, the shader ran only for real
captures, `abandoned=0`, and `superseded=99` replaced-frame events were counted.

`abandoned=1` in the `source` cells is the probe's final admitted-but-never-
presented frame at teardown, as in earlier runs; `display` ends on a presented
tick, so it is 0.

### Game `MsBetweenDisplayChange` (displayed-interval distribution)

Optionally 0 rows are excluded (coverage = used/total). Hold thresholds are the
pooled OFF median x1.5 = 16.692 ms and x3 = 33.384 ms; the OFF median is
11.128 ms (69798 intervals; per-cell 11.127 / 11.128 / 11.128).

| cell | cov | n | p50 | p95 | p99 | 1%-low | mean | var (ms2) | std | holds>1.5x | holds>1.5x/min | holds>3x | longest hold | hitches>50ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| off1 | 1.000 | 23267 | 11.127 | 16.680 | 16.704 | 16.726 | 12.891 | 6.668 | 2.582 | 551 | 110.2 | 0 | 16.819 | 0 |
| source | 0.703 | 16128 | 16.665 | 33.338 | 38.907 | 40.716 | 18.595 | 65.502 | 8.093 | 6799 | 1360.2 | 737 | 50.087 | 7 |
| off2 | 1.000 | 23261 | 11.128 | 16.680 | 16.703 | 16.719 | 12.895 | 6.675 | 2.584 | 531 | 106.2 | 0 | 16.837 | 0 |
| display | 0.890 | 20456 | 11.146 | 27.773 | 27.809 | 30.307 | 14.663 | 27.411 | 5.236 | 3542 | 708.5 | 29 | 55.554 | 1 |
| off3 | 1.000 | 23270 | 11.128 | 16.680 | 16.703 | 16.721 | 12.890 | 6.669 | 2.582 | 530 | 106.0 | 0 | 16.859 | 0 |
| source2 | 0.703 | 16124 | 16.666 | 33.337 | 38.906 | 40.912 | 18.603 | 66.224 | 8.138 | 6848 | 1369.8 | 741 | 55.568 | 8 |

Every value lands on a multiple of the 5.556 ms panel period: OFF runs at two
refreshes (11.1 ms), `source` at three (16.7 ms) with 6- and 7-refresh tails,
`display` at two for the median but with a 5-refresh (27.8 ms) mode.

### Brackets and spreads

| variant | adjacent OFF | spread p50 | spread p99 | spread 1%-low | spread holds>1.5x | spread longest |
|---|---|---:|---:|---:|---:|---:|
| source | off1, off2 | 0.001 | 0.001 | 0.007 | 20 | 0.018 |
| display | off2, off3 | 0.000 | 0.000 | 0.002 | 1 | 0.022 |
| source2 | off3 | - | - | - | - | - |

Both brackets are tight: the OFF cells agree to 0.001-0.022 ms on every metric.

### Variant vs the mean of its adjacent OFF cells

Displayed intervals unless marked; negative is lower/faster.

| metric | source | display | source2 |
|---|---:|---:|---:|
| p50 | +5.537 | **+0.018** | +5.538 |
| p95 | +16.658 | +11.093 | +16.657 |
| p99 | +22.204 | +11.106 | +22.203 |
| 1%-low | +23.994 | +13.587 | +24.191 |
| variance (ms2) | +58.830 | +20.739 | +59.555 |
| holds>1.5x | +6258 | +3011.5 | +6318 |
| holds>3x | +737 | +29 | +741 |
| longest hold | +33.259 | +38.706 | +38.709 |
| coverage | -0.297 | -0.110 | -0.297 |
| presents p50 | +0.112 | +0.102 | +0.116 |
| presents p99 | +1.005 | +0.817 | +1.270 |
| presents 1%-low | +4.937 | +4.126 | +5.272 |
| hitches>50ms | +7 | +1 | +8 |

### Pre-registered judgement (display vs mean of off2+off3)

1. Long holds (>1.5x OFF median) fall by >= 25%: display 3542 vs 530.5, a
   **567.7% increase**. **FAIL**.
2. The longest displayed hold falls by >= 2 ms: 55.554 ms vs 16.848 ms, a
   **38.7 ms increase**. **FAIL**.
3. 1%-low does not regress by more than 0.5 ms: 30.307 vs 16.720, a
   **+13.587 ms regression**. **FAIL**.

**`display` is not worth pursuing under the pre-registered rule.**

### Latency cost (reported, not gated)

- `MsBetweenPresents`: p50 +0.102 ms, p95 +0.239 ms, p99 +0.817 ms, 1%-low
  +4.126 ms against the adjacent-OFF mean.
- Displayed-interval p50 +0.018 ms (the OFF-like median is restored), mean
  +1.771 ms, variance +20.739 ms2.
- GPU busy and game present hitches are unchanged (0 hitches in every cell).

So the trade is not "a little more latency for much smoother delivery"; the
median is restored but the tail is re-quantised onto a longer mode and the hold
count stays 6.7x the no-helper baseline.

### Display-change coverage anomaly

The anomaly reproduces in this run: `source` 0.703 and `source2` 0.703 versus
1.000 in every OFF cell. Presenting on the display tick raises it to **0.890**.
That is informative in both directions: the anomaly is substantially
**presentation-driven** (a helper present stream competes for composition slots
and suppresses the game's display-change rows), and it is **not fully** fixed by
duplicate presents - the residual 11% is what 119 presents/s of helper output
still does to the game's display attribution. It is not a pure harness artefact,
but it is also not something the cadence lever can eliminate.

### Reproducibility

The two `source` cells reproduce: off-adjusted p50 differs by 0.001 ms, p99 by
0.001 ms, 1%-low by 0.196 ms, holds>1.5x by 49 of ~6800 (0.7%). The one metric
that does **not** reproduce is the single longest hold (50.087 vs 55.568 ms,
5.5 ms apart between two identical cells), which is why `display`'s 55.554 ms
must be read as "inside the source spread", not as a new record.

### Observed side effect

`display` captured 16607 frames against 22065/22061 in the `source` cells
(-24.7%) while presenting 37330 times. Waiting on the presentation slot instead
of draining the capture pool first costs about a quarter of the WGC frames, so
the overlay showed fewer distinct images even though it presented more often.
The game-side series above is measured independently of that, but any future
version of this lever must drain captures before it waits.

## Verdict

Not worth shipping to the app path. Display cadence is a real improvement on the
shipped `source` cadence (holds>1.5x -48%, 1%-low -10.4 ms, p99 -11.1 ms,
variance -58%, median back to the OFF-like 11.1 ms, coverage 0.703 -> 0.890), but
it misses all three pre-registered smoothness gates against the no-helper
baseline, keeps the worst visible hold at the `source` level, adds a 27.8 ms
(5-refresh) mode in ~11% of intervals, and drops ~25% of captures. The remaining
jitter is therefore not a presentation-cadence problem that can be fixed by
presenting duplicates; it lives in how the helper's output and the game's frames
share the compositor.

## What this does not do

- It does not change the shipped binary, its pins, the app, the DDA path, the
  flip presenter or the FSR shaders. `source` remains the default and is
  byte-for-byte the previous behaviour (`renders = presents`, `duplicatePresents=0`).
- It does not probe clocks, voltages or fans, inject into the game, or edit game
  files.
- The live matrix uses the probe executable, not the app-spawned committed
  helper, so its numbers are a diagnostic comparison, not a product measurement.
