# Screen sharpening presenter tuning levers (diagnostic)

9 December 2026. Scope: `src/main/sharpening-runtime/ArcPower.ScreenSharpen.cpp`
and `src/main/sharpening-runtime/ArcPower.WindowCapture.h`. The committed
`ArcPower.ScreenSharpen.exe` and all three SHA-256 pin sites are unchanged; this
work builds only `ArcPower.ScreenSharpen.probe.exe` through
`build-screen-sharpen.ps1 -ProbeOutput`.

> A third lever on the same presenter - `--present-cadence=source|display`,
> which decouples presentation from capture - is documented in
> `docs/sharpening-present-cadence-2026-12-09.md`. It is **not** shipped: the
> display cadence missed all three pre-registered smoothness gates.

## Why

The shipped path (1.3.4 app -> committed helper, WGC capture, legacy presenter)
measured a real but small cost over two independent 300 s pairs: p99
**+0.56/+0.67 ms**, 1%-low **+1.60/+1.69 ms (~7%)**, p50 +0.13, p95 +0.35, GPU
busy unchanged, hitch count identical. That is a tail-shaped per-frame cost,
not stutters. Two candidate causes were testable without touching the shipped
binary: the legacy swap chain's frame-latency queue, and stale captured frames
being rendered after the presenter becomes ready.

## Lever 1: legacy presenter frame latency

`--frame-latency=1|2` plus `ARC_POWER_FRAME_LATENCY`; default **2** (today's
behaviour). Precedence is CLI, then environment, then the default. An invalid
value is never fatal: it warns (`--frame-latency expects 1|2; using the default
2`, or the `ARC_POWER_FRAME_LATENCY` form) and falls back to 2. The environment
cannot override a CLI value.

The lever applies only to the **legacy composition presenter on the WGC path**.
That chain is created with
`DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`; the code calls
`IDXGISwapChain2::SetMaximumFrameLatency(n)` and verifies the result through
`GetMaximumFrameLatency`. A mismatch fails overlay creation rather than
claiming a latency that was not applied. The DDA chain and the flip presenter
are deliberately untouched; neither is given a latency claim.

Reported shape (the paced legacy line):

```text
INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=2 waitable=true newestOnly=0
INFO CAPTURE_PRESENT flip-sequential waitable=true maximumFrameLatency=2
```

`latency=` is the value read back from DXGI, not the request. `waitable=true`
states that the chain was created with the waitable flag (without it the
latency does not gate admission). The existing unhonoured-capture suffix
(`captureRequested=`/`captureReason=`) still follows `capture=`.

## Lever 2: newest capture only

`--newest-only=0|1` plus `ARC_POWER_NEWEST_ONLY`; default **0**. Same
precedence and invalid-value behaviour (`--newest-only expects 0|1; using the
default 0`). When enabled, the WGC drain keeps only the newest frame available
by the time the presenter is ready; every replaced frame is counted in an
explicit `superseded=` counter **before** the copy and shader passes. A
superseded frame is never counted in `abandoned`: it was never admitted,
rendered or presented. The counter is reported in `INFO CAPTURE_SUMMARY` and in
the `INFO PROBE cell=both` exit line:

```text
INFO CAPTURE_SUMMARY renders=... presents=... abandoned=0 ... superseded=17 ...
```

The default keeps the historical `nextFrame` behaviour (the newest of at most
two pooled frames, with no counter), so a default run is unchanged. The drain
is bounded by the WGC frame pool's capacity, because that pool holds two
frames; the headless probe proves the accounting, not a deeper queue.

The tuning suffix is appended only to the paced legacy presenter line. The
DDA presenter line and the flip line keep their existing shape.

## Headless evidence

Build (probe output only):

```text
build-screen-sharpen.ps1 -ProbeOutput
source     DCE40C05EF0AB154614E3B71B16485143B393828B9EC0BA7BA31AAAA798DB9F0
WindowCapture.h F066E03120C32D1A33D13E0B59952548AE310D434E5F8A2C7ECC81F4988FB1E5
probe exe  D997EA53276FA9287DE7CAAF089BD1304BFD62AB3FBE1BB1B5F122D0038F0AED
committed  B3A0252FB839013AF2D4BC7C884A1D79E2A67405F3131E61CB1DD5D12038709C (untouched)
```

All probes pass from `ArcPower.ScreenSharpen.probe.exe`:

```text
--probe-command-parser      exit 0
--probe-log-timestamp       PASS enabled="[12:34:56.789 +1234ms] READY screen-sharpen-v1" ... env=ignored cli=--log-timestamps
--probe-dda-cadence         PASS acquires=3 frames=2 timeouts=1 idleWaits=2 reset=1
--probe-capture-pacing      PASS flipFullQueueAbandoned=0 flipFullQueueBlocked=1 admissionDepthMax=2 discarded=3
--probe-newest-frame        PASS queued=3 kept=3 superseded=2 defaultSuperseded=0 singleSuperseded=0
--probe-mouse-mapping       exit 0
--probe-cursor-transform    exit 0
--probe-mouse-dispatcher    Mouse dispatcher probe passed ...
--probe-fsr-shader          exit 0
--probe-presenter-selection PASS ... tuning=defaults(latency=2,newestOnly=0) cli-over-env warnings=exact
```

`--probe-newest-frame` is the headless proof for lever 2. Its fake capture
source is the smallest `FrameType` the drain template accepts: an integer id
plus `valid()`, `close()` and move support. Offering `{1,2,3}` keeps frame 3
and counts two superseded frames; the default drain keeps the newest but counts
nothing; a single frame counts nothing; an empty queue keeps nothing. The
runtime counter is separate from `abandoned`, so a capture-side discard cannot
inflate the present-discard counter.

`--probe-presenter-selection` now also pins: defaults resolve to latency 2 and
newest-only 0; `--frame-latency=1`, `--frame-latency=2`, `--newest-only=0` and
`--newest-only=1` are accepted; `3`, `0` (latency), `2` (newest-only) and empty
values are rejected with the exact warning text; CLI beats the environment; and
the exact tuned line is

```text
INFO PRESENTER path=legacy-composition reason=legacy-requested hr=0x00000000 capture=wgc latency=1 waitable=true newestOnly=1
```

## Live measurement (one session, game live, elevated)

Run: 9 December 2026, `SandFall-Win64-Shipping.exe` pid 11628, 1440x900
client, windowed, game foreground at every cell start. Staged probe
`ArcPower.ScreenSharpen.exe` SHA-256
`D997EA53276FA9287DE7CAAF089BD1304BFD62AB3FBE1BB1B5F122D0038F0AED`
(a copy of the probe build, named so PresentMon's exact `--process_name`
matches). Committed helper SHA-256
`B3A0252FB839013AF2D4BC7C884A1D79E2A67405F3131E61CB1DD5D12038709C`,
untouched. PresentMon 2.5.1, one ETW session at a time, `--timed 300`,
`--terminate_after_timed`, both process names. Order:
`off1 -> default -> off2 -> latency1 -> off3 -> newest`. Preflight (20 s,
`both` mode) passed: helper rows 1,395, span 19.9 s, complete=1,
captured/presents 1,835, gate PASS.

All six cells passed the strict-stdio evidence gate (`HelperOwner probe`):
PresentMon non-empty, System excerpt with no `ERROR`, game log
`unavailable(disabled)`, helper stdout non-empty, helper stderr present, and
the helper/load agreement (helper 0/1/0/1/0/1).

### Game `MsBetweenPresents` (coverage = used/total)

| cell | variant | used/total | p50 | p95 | p99 | 1%-low | hitches>50ms | GPU busy | helper rows | span s | superseded | abandoned | gate |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| off1 | off | 22908/22908 | 12.983 | 14.500 | 20.505 | 21.907 | 0 | 99.851% | 0 | - | - | - | PASS |
| default | latency=2, newest=0 | 22934/22934 | 13.013 | 14.401 | 16.077 | 20.529 | 0 | 99.898% | 21665 | 299.919 | 0 | 1 | PASS |
| off2 | off | 23267/23267 | 12.893 | 14.119 | 14.775 | 15.263 | 0 | 99.988% | 0 | - | - | - | PASS |
| latency1 | latency=1, newest=0 | 22977/22977 | 13.005 | 14.364 | 15.459 | 19.394 | 0 | 99.876% | 21456 | 299.870 | 0 | 1 | PASS |
| off3 | off | 23281/23281 | 12.879 | 14.127 | 14.786 | 15.294 | 0 | 99.855% | 0 | - | - | - | PASS |
| newest | latency=2, newest=1 | 22948/22948 | 13.015 | 14.386 | 15.870 | 20.060 | 0 | 99.871% | 21803 | 299.923 | 1 | 1 | PASS |

`abandoned=1` in every ON cell is the probe's final admitted-but-never-presented
frame at teardown, not a presented frame and not a superseded frame;
`superseded` is reported separately and `newest` counted exactly one over 300 s.

### Game `MsBetweenDisplayChange` (diagnostic only)

| cell | used/total | p50 | p95 | p99 | 1%-low | hitches>50ms |
|---|---:|---:|---:|---:|---:|---:|
| off1 | 22908/22908 | 11.130 | 16.689 | 22.216 | 22.766 | 0 |
| default | 16337/22934 (0.712) | 16.663 | 33.325 | 38.906 | 40.594 | 9 |
| off2 | 23267/23267 | 11.128 | 16.680 | 16.703 | 16.911 | 0 |
| latency1 | 17039/22977 (0.742) | 16.653 | 27.814 | 38.899 | 40.161 | 10 |
| off3 | 23281/23281 | 11.127 | 16.679 | 16.703 | 17.196 | 0 |
| newest | 16381/22948 (0.714) | 16.662 | 33.330 | 38.905 | 40.628 | 11 |

The display-change series is reported separately, never used for the verdict.
The ON cells lose ~26-29% of their display-change rows and move to a ~16.67 ms
(60 Hz) display cadence while `MsBetweenPresents` stays ~13.0 ms p50; this is a
separate display-path observation, not a `MsBetweenPresents` hitch (present
hitches are 0 in every cell).

### Control-bracket finding

`off1` is a **two-regime cell**: the first 160 s have p99 ~21 ms and 1%-low
~22-23 ms, then from 160 s the tail is ~14.8 ms and 1%-low ~15.0-15.5 ms, while
p50 stays ~12.98 ms throughout. `off2` and `off3` are stable in the second
regime from their first bucket. The transition is tail-only (the p50 does not
move), so `off1` is not representative of the steady state that `default` and
the two variants ran in.

Adjacent-OFF means: `default` uses off1+off2 (p99 17.640, 1%-low 18.585);
`latency1` uses off2+off3 (14.781, 15.279); `newest` uses off3 only (14.786,
15.294; the prescribed order has no fourth OFF). Default's two cycle
comparisons disagree (p99 -4.428 vs off1 / +1.302 vs off2; 1%-low -1.378 /
+5.266), so the pre-registered agreement requirement fails for `default`.
`latency1`'s two cycle comparisons agree (p99 +0.684 / +0.673; 1%-low +4.131 /
+4.100). `newest` has one adjacent OFF, so agreement is n/a.

### Variant vs default (raw, and off-adjusted by the adjacent-OFF means)

| metric | latency1 raw | latency1 off-adj | newest raw | newest off-adj |
|---|---:|---:|---:|---:|
| p50 | -0.008 | +0.044 | +0.002 | +0.061 |
| p95 | -0.037 | +0.150 | -0.015 | +0.168 |
| p99 | **-0.618** | **+2.241** | -0.207 | +2.647 |
| 1%-low | **-1.135** | **+2.171** | -0.469 | +2.822 |
| hitches | 0 | 0 | 0 | 0 |
| GPU busy | -0.022 pp | ~-0.024 pp | -0.027 pp | ~+0.038 pp |

Negative is lower frame time. `latency1` improves both 1%-low and p99 by more
than 0.5 ms in the raw same-session comparison, but the required off-adjusted
comparison flips to a regression because `default`'s bracket contains the
two-regime `off1`. `newest` is below the 0.5 ms bar raw and counts only one
superseded frame in 300 s (one queueing event in 21,803 presents), so capture
staleness behind the presenter was not happening.

## Verdict

**Neither lever is certified as worth pursuing under the pre-registered rule.**

- `newest-only` is a plain no-win: `superseded=1` over 300 s, raw p99 -0.207
  ms and 1%-low -0.469 ms (below 0.5), no hitch change.
- `latency1` is the only candidate: raw p99 -0.618 ms and 1%-low -1.135 ms
  meet the 0.5 ms bar, and its own adjacent offs agree. But the required
  off-adjusted comparison is +2.241 / +2.171 ms (worse) because `off1` changes
  tail regime mid-cell, and `default`'s cycle comparisons fail the agreement
  requirement. The raw signal is therefore a hint, not a certified win.
- The remaining tail cost is **not** in the helper's capture-freshness tuning.
  Whether frame-latency 1 can remove part of it is unresolved by this run; a
  clean repeat with a settled OFF control (and no two-regime OFF cell) would be
  required before claiming a latency/smoothness trade.

No crash, no watchdog, no helper-row void, no ETW conflict, and no hardware
probe occurred. The committed binary and all three pins remain unchanged.

## What this does not do

- It does not change the shipped binary, its pins, the app, the DDA path, the
  flip presenter or the FSR shaders.
- It does not probe hardware clocks, voltages or fans, and it does not inject
  into the game.
- The live matrix uses the probe executable, not the app-spawned committed
  helper, so its absolute numbers are a diagnostic comparison, not a new
  product measurement.