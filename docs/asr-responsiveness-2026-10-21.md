# ASR and screen sharpening responsiveness — 21 October 2026

## Changes

ASR's mouse forwarding previously called `SendMessageTimeout` from the same thread that captured and presented frames. A game taking time to handle an input message could hold that thread for up to 50 ms per event. The same thread used a 100 ms capture timeout and vertical-refresh-synchronized presentation.

Mouse delivery now uses a separate ordered dispatcher. Consecutive mouse moves can be coalesced, while button transitions retain their order. Overlay teardown clears pending input for that target and releases buttons tracked by the dispatcher. It retains the existing ordinary Windows mouse-message mechanism; it does not introduce raw-input or DirectInput support.

Both ASR and Arc Image Sharpening acquire available desktop frames without waiting and service window messages during short idle waits. Presentation does not wait for vertical refresh or an occupied presentation queue. A busy presentation is retried without repeating the scaling/sharpening draws. The helper requests a maximum frame latency of one from its own DXGI device, and skips pointer-only desktop updates once the current source has been processed. This changes presentation scheduling; it does not guarantee a particular game FPS, latency, or absence of tearing.

The helper explicitly invalidates its captured crop and scaling buffers when the same foreground window's client geometry changes. The viewport and mouse transform update in the running loop. Current display bounds and rotation are also checked when deciding whether the capture output can be reused. Geometry refresh remains pending across capture timeouts, so an idle frame cannot discard a resize notification.

ASR's Apply button displays `Applying…` during the request and `Applied` after a successful preference save. Changing the selection or resetting clears that confirmation. Success and error toasts accompany the result; saved-but-idle ASR reports that it is waiting for an eligible game rather than claiming active scaling. Runtime recovery clears obsolete warning text.

## Focused verification

- The native helper builds with the existing optimized C++ build script; its executable hash is pinned in `sharpening-screen.js`.
- The Electron mock UI check holds an ASR save open to verify disabled controls and the busy label, then exercises success, waiting status, failure, retry, reset, and warning recovery through the actual IPC/renderer path.
- `test/native-screen-runtime-v2-probe.cpp` includes the production runtime and invokes its normal loop with only the stdin reader disabled. On the Intel Arc 1920×1080 output, it checks that the same foreground test HWND remains active while resized and repositioned, and that forwarded coordinates change from the original client center to the resized client center. It also exercises a slow target input handler and button release after capture loss. No user display mode is changed.

Build the native probe with `test/build-screen-runtime-v2-probe.ps1`, then run `.codex/task-artifacts/asr-runtime-v2/native-screen-runtime-v2-probe.exe` in an interactive desktop session. It creates temporary test windows and restores the previous foreground window on exit. It is not an automatic headless test.

These checks do not reproduce a particular game's frame-time distribution. A matched game run with ASR/sharpening off and on is still required to measure the remaining capture, spatial-filter, and desktop-composition cost. The controlled resize/input checks do not establish universal game, anti-cheat, cursor, or raw-input compatibility.

## October 24 game-test status

The changes above did not establish acceptable game responsiveness. The legacy
capture-overlay production path remains disabled. A separate WGC prototype
passed controlled cursor alignment checks, but Expedition 33 still felt uneven
to the user with both baseline and wait-before-render scheduling. The latter
was reported as potentially worse and is not accepted as a fix.

An isolated zero-capture-interval trial on October 24 also remained subjectively
bad. Its log verifies `MinUpdateInterval` changed from 160000 (16 ms) to zero
before capture, with wait-before-render disabled. Both the Off-before interval
and all 109 foreground polls during ASR passed; the Off-after interval lost
foreground and is excluded. The helper completed its 12-second deadline with
812 successful Present submissions and no retries. The overall run is partial,
but the valid ASR interval remains usable evidence.

Within the trimmed 7.98-second ASR interval, game telemetry contains 517
Application frames and 1457 XeSS-FG rows. These game records and the helper's
roughly 68 submissions per second measure different stages; neither establishes
the helper's actual displayed cadence. The current capture selected only the
game PID. WGC source timestamps remain irregular (raw gap median approximately
16.67 ms and p95 27.78 ms). Negative derived ages prevent using source-to-Present
subtraction as a latency measurement. The next diagnostic must distinguish
source cadence from helper presentation using separate process telemetry.

The retained run is `20261024T192950Z-e33-asr-ef167008` under the local
`.codex/task-artifacts/asr-wgc-proof/e33-comparison/runs/` folder. The user-visible
smoothness problem remains unresolved; these experiments are not distributable
performance fixes.

## Controlled presentation measurements on October 24

The first controlled-window run completed but achieved only about 65.6 source
submissions per second at a requested 120. Its standard waitable timer was a
test-fixture fault, so it cannot establish a 120 FPS condition. An independent
nonvisible timer probe reproduced approximately 15.64 ms standard waits versus
8.64 ms high-resolution waits for an 8.33 ms request. The fixture now requires
a per-handle high-resolution timer without a global timer-resolution request.

The subsequent paired run, `cadence-20261024T201133Z-fdeb34eefc5e4e6f8f021c3d79ce7229`,
completed with 7,201 source submissions in 60.0045 seconds, no skipped targets,
and approximately 120 source submissions per second in both helper phases.
Foreground, geometry, readback and owned-process cleanup checks passed.

The default two-pass Lanczos path and a diagnostic bilinear-only path used the
same capture, crop, host window, presentation policy and output viewport.
In their trimmed intervals, the helper's real DXGI swap chain reported:

| Metric | Lanczos | Bilinear diagnostic |
| --- | ---: | ---: |
| Mean GPU time | 1.918 ms | 0.696 ms |
| Positive DisplayedTime samples / DXGI rows | 738 / 959 | 776 / 958 |
| DisplayedTime p95 | 22.210 ms | 16.669 ms |
| DisplayedTime p99 | 33.323 ms | 27.779 ms |
| Maximum DisplayedTime | 50.004 ms | 33.338 ms |

These are process-level ETW timings, not physical input-to-photon measurements.
The analyzer keeps each owned PID and PresentRuntime/SwapChainAddress group
separate; helper `Other/0x0` records are not merged with the real DXGI chain.
This single fixed-order run supports a contribution from resizing cost, but
does not isolate time/order effects. Both paths retain longer displayed-frame
holds, and the user could not confidently distinguish their smoothness.
The bilinear path is a diagnostic, not an accepted replacement or performance
fix. Presentation-stage investigation remains open.

## Thumbnail feasibility on October 25

The disabled `NOREDIRECTIONBITMAP` host was rejected on this system. During
a guarded ten-second phase the source stayed foreground and enabled, but
received no covered mouse-button pairs. The user confirmed that clicks worked
before the covering bar appeared and stopped while it was present.

A separate layered DWM-thumbnail host preserved all three paired target clicks
during its complete ten-second phase. Because the user could not confirm the
displayed image, a separate automatic observer checked three owned-window
pixels before registration, during display, after a source repaint, and after
unregistration. Run `pixel-20261025T024429Z-97cf55f166ce4a548322da053fce4205`
passed: the shifted marker appeared red, changed to green with the source
repaint, then disappeared after unregistration. Foreground stayed unchanged;
the owned process exited normally without watchdog termination.

These results establish only rendering, live updates and input feasibility in
the tested window topology. They do not establish enlarged output cadence,
game compatibility or improved responsiveness.

The subsequent controlled cadence run,
`thumbnail-cadence-20261025T031240Z-051a17840ca04308aab25d40ace731eb`,
completed with 5,400 successful source submissions over 45.0031 seconds. The
source stayed approximately 120 submissions per second in each matched phase.
The DDA observer read only a single numeric frame-ID row, with no screenshot
files, invalid IDs, capture errors, record overflow or accumulated-frame gaps.
Both owned processes exited normally, with successful stream draining.

| Matched interval | Observed ID changes | Interval | Maximum sample gap |
| --- | ---: | ---: | ---: |
| Normal window before | 360 | 3.0104 s | 12.918 ms |
| Thumbnail active | 1,080 | 9.0027 s | 14.133 ms |
| Normal window after | 360 | 3.0092 s | 15.110 ms |

Every forward ID advance in the trimmed intervals was one. Independent review
confirmed the raw CSV and analysis agree. This supports near-source-rate
synthetic image updates through the thumbnail in this run. These are lower-bound
pixel observations, not scanout or input-latency measurements. The run did not
persist monitor/destination viewport dimensions, so it cannot independently
quantify the enlargement ratio. Game compatibility, mouse mapping at enlarged
coordinates and responsiveness in Expedition 33 remain to be validated before
production integration.

## Expedition 33 thumbnail trial on October 25

After the Windows reinstall and restoration of the C++ build tools, run
`20261025T200240Z-thumbnail-timing-94dc65502a8142eb8d57cfb830214252`
captured a complete four-second normal-window baseline and a complete
12.006396-second thumbnail phase. The recorded game client was 1280×720;
the Intel output, host and fitted destination were 1920×1080. All 770
foreground checks and 47 output checks in the active phase passed, with
successful DWM registration, update, flush and unregistration.

The user reported the result felt "MUCH MUCH Smoother" and confirmed normal
mouse-look and clicks during the enlarged section. This supports this exact
game/setup and direct-input topology; it does not establish universal mouse
compatibility.

Matched 500 ms edge trims, exact game PID and the same DXGI swap chain gave:

| Application telemetry | Before | Thumbnail active |
| --- | ---: | ---: |
| Records | 157 | 579 |
| Mean FrameTime | 19.1334 ms | 19.0064 ms |
| FrameTime p95 | 21.6155 ms | 21.6699 ms |
| Mean GPUTime | 9.8827 ms | 9.8993 ms |

The active interval separately contained 1,733 Intel XeSS-FG records; they
were not merged with Application records for these statistics. These short,
ordered intervals show approximately unchanged application pacing and GPU
time. Present mode changed from Hardware Composed: Independent Flip to
Composed: Flip. Process telemetry does not identify the cause of the perceived
improvement or measure physical input latency or thumbnail scanout.

The final normal-window phase lost foreground before its deadline and is
excluded. The overall run therefore remains partial; the completed baseline
and active phase remain valid. Native cleanup reported zero errors, the
observer exited without being killed, streams drained, and the unique ETW
session stopped successfully. Independent review confirmed the raw data.

Integration now replaces the ASR capture/presentation branch with this
thumbnail path, preserving the game catalog and foreground gates. Arc Power
activation, pause, shutdown and broader input compatibility still require
validation before packaging.

## API references

- [DXGI frame metadata](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/ns-dxgi1_2-dxgi_outdupl_frame_info)
- [DXGI presentation flags](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/dxgi-present)
- [SendMessageTimeout](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendmessagetimeoutw)

## ASR-only ordinary mouse input — probe build, 9 December 2026

The original layered thumbnail was click-through even when showing a menu.
Windows hit-tested the desktop at the physical hotspot, **not** at the
corresponding pixel in the thumbnail's source. A 1440×900 client at (240,66)
fitted to a 1920×1080 output occupies [96,1824) × [0,1080). A click at
(480,300) used to reach (240,234) in the client, not the displayed (320,250).
Clicks in the enlarged image but outside the original window could miss the
game altogether.

The diagnostic build uses the same fitted rectangle for DWM, the host region
and message mapping. Windows draws the ordinary visible pointer at the output
hotspot; there is no cursor texture, capture dependency or cursor warp. The
event's coordinates, not a later pointer sample, determine the recipient and
its coordinates. Hidden/suppressed system cursors retain click-through input.
The visibility decision observes the **global** Win32 cursor, not the game's
intent. In particular a visible-pointer game that clips or polls the physical
cursor rather than consuming mouse messages is not covered by this proof.
**Superseded on 10 December 2026:** clicking through on a hidden or suppressed
pointer was the defect described in "ASR input routing is independent of the
cursor answer" below; neither the global cursor nor the game's answer decides
routing any more.

`--probe-mouse-mapping`, `--probe-cursor-transform` and
`--probe-mouse-dispatcher` cover the fitted edges, centre, offset points,
outside-image rejection, a one-pixel round-trip tolerance and the button vs.
wheel coordinate convention. All 11 headless helper probes passed. No game,
overlay, capture or hardware probe ran. The production gate, executable and
pins were not changed.

**Manual follow-up only, after separate approval:** use the diagnostic executable
with stdin, not a packaged build or a gate override. On an Intel SDR 1920×1080
output, position a windowed game's 1440×900 **client** at (240,66). With ASR
off, note menu hover/click targets and whether the cursor hides in gameplay.
Use a controller with the probe process's stdin open; focus the game and write
`ASR <game-pid> <creation-filetime>` (creation time is the game process's
`StartTime.ToFileTimeUtc()`). Wait for `ACTIVE <pid> ASR`, not `SCALE`.
Check hover and single clicks across the fitted image, including a target
outside the original client, wheel, drag/release into a side bar, menu →
mouse-look → menu, and Alt-Tab away/back. Send `STOP` and confirm normal
foreground, pointer, clicks and button release. If visual hover and activation
disagree, record the game/input mode, cursor flags, message recipient and
event coordinates; don't infer raw-input compatibility or ship the probe.

The follow-up review added four headless regression checks:

- Release left outside the fitted image, re-enter with right still held: the
  original child gets one left-up, with right still set. Reconciliation uses
  each button's message or async key state, not the current pointer position.
- The thumbnail class has no cursor. Its `WM_SETCURSOR` handler consumes the
  request and asynchronously asks the mapped game HWND, preserving HTCLIENT,
  the triggering message and a game's choice of no cursor. The probe verifies
  routing and the absence of a host arrow, not an actual desktop cursor.
  **Superseded on 9 December 2026: the host now owns a class cursor and always
  installs a 1×1 transparent cursor while the block is active. See the fill,
  cursor and warp section below.**
- The host accepts double-clicks. The same eligible child receives down / up /
  double-click / up; a class without `CS_DBLCLKS` gets an ordinary second
  down. A double-click counts as a held button for release and teardown.
- A source move during recipient conversion rejects the event. The next
  refreshed event at (480,300) delivers (320,250), not (220,250). Client
  bounds are checked before and after the live HWND/DPI conversion.

## ASR fill, cursor ownership and pointer warp — 9 December 2026

Two converging reviews of the ASR-only DWM thumbnail route agreed on the same
two symptoms and on their causes.

**Stuck "Loading" cursor.** The host class had no cursor, its `WM_SETCURSOR`
handler consumed the request and returned `TRUE` without calling `SetCursor`,
and `DefWindowProc` therefore never ran. Nothing replaced the game's last
shape, so a wait cursor stayed over the enlarged image until Alt-Tab destroyed
the host.

**One-row misalignment.** The game polls its own absolute cursor while this
route forwarded a mapped client point. For the fitted image the vertical error
is `Δy = 0.1667·Hy − 66` measured over the client height (zero at Hy≈396), so
in the upper half the highlight sat about one row above the pointer. A better
map cannot fix that: the polled position and the message position have to be
the same coordinate.

### Fill modes

`--asr-fill=<fit|stretch|cover>` (`ARC_POWER_ASR_FILL`, default **stretch**)
selects how the client image fills the output. For a 1440×900 client on a
1920×1080 output:

| mode | image | scale | visible | host region |
| --- | --- | --- | --- | --- |
| fit | 1728×1080 at x=96 | 1.2 uniform | the image | the image |
| stretch | 1920×1080 at (0,0) | 4/3 by 6/5 (11.1% anisotropy) | the output | the output |
| cover | 1920×1200 at y=−60 | 4/3 uniform | the output, client rows [45,855) | the output |

`fit` keeps the previous behaviour for comparison. The mapping still samples
pixel centres and stays half-open: `overlay→client cx = sample(ox − image.left,
Iw, Sw)`, `cy = sample(oy − image.top, Ih, Sh)`, with the symmetric inverse. A
point outside `visible` is rejected, so a click in a letterbox bar or on the
cropped band of `cover` no longer reports the nearest client pixel.

### One geometry

`ThumbnailPointerMap` now carries `output`, `image`, `visible = output ∩ image`
and both per-axis scales, and `hitRegion()` is the output for `stretch` and
`visible` otherwise. The DWM destination, the host window region, the message
map and the enlarged pointer sprite all read that one fill. The window-capture
(SCALE) route uses the same `fill()` for its viewport, hit region and mouse
geometry. That presenter draws through a D3D viewport and cannot crop a
negative origin, so `cover` there keeps `fit` geometry and warns once.

### Cursor ownership

**Superseded on 10 December 2026.** The bullets below describe the previous
desktop-state model: the host read intent from `GetCursorInfo`, and its own blank
kept that state reporting `CURSOR_SHOWING`, so a game that hid its cursor never
changed the host's belief. Intent now comes from the game's own `WM_SETCURSOR`
reply; see "ASR cursor intent" below.

- The host class registers the arrow as `wc.hCursor`.
- `WM_SETCURSOR` always installs a cursor: a 1×1 transparent cursor while the
  mapped game is the recipient (still forwarded asynchronously), the game's own
  shape — including "no cursor" — while it is not, and the arrow off the region.
- The blank is a real cursor handle, never `SetCursor(nullptr)`. A null cursor
  makes `GetCursorInfo` report `CURSOR_SUPPRESSED`, which is exactly the signal
  that flips the host to `WS_EX_TRANSPARENT` and stops forwarding; the blank
  stays `CURSOR_SHOWING`.
- Our blank is tracked separately from the game's cursor. A blank sample is not
  evidence either way; a suppressed or null cursor is the game hiding its own;
  any other handle is the game's shape and refreshes the sprite.
- The blank is re-asserted after every forwarded cursor message and on every
  tick (10 ms), because the game's own handler sets its shape asynchronously.
- The arrow is restored when the host stops, when the pointer leaves the region,
  and on Alt-Tab (the host is destroyed). A shape this host did not install is
  never replaced.

### Warp and sprite

The SCALE path's cursor model now also runs for the ASR-only route, which never
armed it before: `CursorTransform` is armed with `viewport = image` and
`clip = visible`, the OS pointer is warped to `clientOrigin + client`, and the
enlarged sprite is drawn from that physical pointer. With the pointer physically
inside the client, the game's own `GetCursorPos` poll returns the position its
messages carry. Host messages must therefore read the physical pointer
(`GetCursorPos` + `ScreenToClient`, the pattern the SCALE route uses) instead of
re-mapping the post-warp `lParam`, which would apply the transform twice. The
sprite re-captures its shape when `GetCursorInfo` reports a different handle, so
a spinner becomes an arrow without restarting the block. While the game hides
its cursor the host still warps and still forwards; only the sprite is omitted
(see "ASR input routing is independent of the cursor answer" below).

### DWM fill probe: the question is settled

`--probe-dwm-fill` creates a patterned 1440×900 source (magenta lines every
144 px across and every 90 px down) and its own full-output host, registers a
thumbnail to the whole 1920×1080 destination, reads the host's own pixels back
from the screen, and measures the line spacing and the first line. Three runs
agreed:

| measure | value |
| --- | --- |
| result | **stretched** |
| column spacing (144 px source) | 192.0 |
| row spacing (90 px source) | 108.0 |
| first column / first row | 0 / 0 |
| lines found | 10 × 10 |

Stretch predicts 192 by 108 from the origin; letterbox predicts 172.8 by 108
from column 96; cover predicts 192 by 120. **DWM stretches the thumbnail when
the destination is the whole output**, so `stretch` is a real option and not
merely a request the compositor ignores.

### Verification

Twelve headless probes pass: `--probe-command-parser`,
`--probe-mouse-mapping` (now `fit`/`stretch`/`cover` vectors, band rejection,
one-pixel round-trips and the `--asr-fill` precedence rules),
`--probe-mouse-dispatcher`, `--probe-cursor-transform` (including the cover
band clamp), `--probe-fsr-shader`, `--probe-log-timestamp`,
`--probe-presenter-selection`, `--probe-present-cadence`,
`--probe-capture-pacing`, `--probe-newest-frame`, `--probe-dda-cadence` and
`--probe-dwm-fill`. The diagnostic build is
`ArcPower.ScreenSharpen.probe.exe` SHA256
`46E97E6E308F31FC49E2D158AD00FE304DC91EDD8881E7F71FCEB06225120B53`. The
committed helper remains `05155C18…` and its pin is unchanged.

### What this still does not prove

No game ran and no overlay was placed against a real window. The following
remain unproven until a live run: that a polling game's own `GetCursorPos`
agrees with the forwarded messages frame by frame; how `ClipCursor` and a
recentring mouse-look game react to the warp; raw-input and DirectInput
behaviour; sprite alignment over a moved or resized client; the visual desktop
cursor itself (the probes verify the handles and decisions, not what the user
sees); whether a game that inspects cursor visibility draws its own software
cursor over the blank; and per-game compatibility in general.

## ASR cursor intent, 10 December 2026

### The defect

The host installed a 1×1 blank cursor via `SetCursor` whenever it owned the
pointer, so the hardware pointer stayed hidden under the enlarged sprite. That
blank is a real cursor handle and keeps `GetCursorInfo` reporting
`CURSOR_SHOWING` with a non-null handle. The previous classifier treated a
sample equal to our blank as "no evidence, keep the previous belief", so it
could not tell

- the game asking for a cursor (its shape was captured), from
- our own blank masking the game's "no cursor" state.

Once the game hid its cursor the belief never changed again and the sprite
persisted: the user saw a scaled cursor in the menu, in gameplay where the game
wanted none, and after closing the settings menu.

### The authority: the game's own answer

`WM_SETCURSOR` is now forwarded **synchronously** with a bounded timeout:
`SendMessageTimeoutW` (`SMTO_ABORTIFHUNG | SMTO_BLOCK`, 50 ms). The async
`SendNotifyMessageW` path cannot return the answer, and an unbounded send could
let a busy game stall the host loop. The reply is documented and authoritative:

| reply | meaning | host |
| --- | --- | --- |
| `TRUE` | the game's handler installed its own cursor | keep the blank, draw the sprite from the current shape |
| `FALSE` | the game wants the default or no cursor | release the blank, no sprite, **still intercepting, warping and forwarding** |
| timeout | not evidence | keep the last answer; ask again next poll |

The question is asked from both transition sources:

- on every real `WM_SETCURSOR` the host receives, with that message's own hit
  test and triggering message, so a mouse move is answered immediately;
- on a 200 ms poll (5 Hz) with `HTCLIENT` / `WM_MOUSEMOVE`, so loading into
  gameplay, closing a menu or entering mouse-look is noticed even when the mouse
  is still. The host tick is 10 ms; asking every tick would be wasteful, and
  every question already has a 50 ms bound.

While the block owns the pointer the question goes to the child under the
hotspot, as the system would. While the game owns it the hotspot is in the game's
own client, so the question goes to the game's window instead of a child mapped
through the enlarged image. No recipient (pointer outside the mapped image, lost
foreground, Alt-Tab) is the same answer as `FALSE`: release and restore.

`GetCursorInfo` no longer decides visibility. It only supplies the *shape*,
sampled right after a `TRUE` reply, before the host re-installs its blank, and it
refreshes the sprite when the game changes from a spinner to an arrow. A blank,
suppressed or null sample is not a shape and is never evidence.

### One decision: sprite and blank always agree

`ThumbnailCursorFrame {sprite, blank}` is computed from one answer and one shape,
and both fields are always equal (`thumbnailCursorFrame`). A blank is therefore
only ever installed while the sprite replaces it, so no path can leave the user
with a masked pointer and nothing drawn. `ThumbnailCursorAuthority` keeps the
last answered intent and the last shape; a timeout erases neither, so the sprite
returns with the game's current shape instead of restarting the block.
`applyHostCursor` is the single install site. `thumbnailForwardsInput` takes the
block's routing state, not this frame: the cursor answer stopped deciding input on
10 December 2026 (see below).

Restore paths are unchanged and all release both halves: `STOP`, leaving the
mapped image, Alt-Tab / foreground loss (the host is destroyed), capture loss,
and `destroyHost`, which clears the authority and releases the blank before the
host stops being the window under the pointer.

### Probe

`--probe-cursor-transform` now runs `cursor-intent-probe`. A fake game window on
its own thread answers `WM_SETCURSOR` the way a game does: `TRUE` after
`SetCursor` with its own shape, `FALSE` without setting one, and a stalled
handler for the timeout. No game, overlay, capture or GPU work is involved; the
window is message-only and destroyed.

| case | assertion | result |
| --- | --- | --- |
| `TRUE` | answered, wants pointer, sprite drawn, blank installed, input forwarded | pass |
| `FALSE` | answered, no sprite, blank released, nothing forwarded | pass (that forwarding rule was the defect; superseded below) |
| `TRUE` again | sprite restored with the current shape and a blank | pass |
| shape change while `TRUE` | sprite follows the new shape, no mode transition | pass |
| stalled game | `!answered` well under a second, last answer and sprite kept | pass |
| blank / suppressed / null sample | never a drawable shape | pass |
| every answer/shape pair | `sprite == blank`; drawn only for `TRUE` plus a drawable shape | pass |
| forwarding gate | mouse messages only while a sprite is drawn | pass |

Two mutations confirmed the probe fails when it should: trusting "answered" but
not the `TRUE`/`FALSE` verdict (the reported defect) and installing the blank
without the sprite both exit 1. The same twelve headless probes pass
(`--probe-command-parser`, `--probe-mouse-mapping`, `--probe-mouse-dispatcher`,
`--probe-cursor-transform`, `--probe-fsr-shader`, `--probe-log-timestamp`,
`--probe-presenter-selection`, `--probe-present-cadence`,
`--probe-capture-pacing`, `--probe-newest-frame`, `--probe-dda-cadence`,
`--probe-dwm-fill`). The diagnostic build is
`ArcPower.ScreenSharpen.probe.exe` SHA256
`772785837FB3102BD932CFB7193F5EBE2C767B2059D7C809E9F34191EE0049D6`; the
committed helper is still `77B99EB0…` and its pin is unchanged. The native build
is not byte-reproducible (the compiler stamps the image), so that hash names the
artifact the probes above ran on.

### What a live game can still contradict

No game ran and no overlay was placed against a real window. The first defect of
this class was exactly a game-specific cursor policy, so these remain open:

- **A game that hides its cursor without ever answering `WM_SETCURSOR` `FALSE`.**
  If it answers `TRUE` and then calls `SetCursor(nullptr)` (or draws a software
  cursor and leaves the system one alone), the host keeps the last captured shape
  and would still draw a sprite. The answer is followed as authoritative; only a
  live run can show a game that answers dishonestly.
- **Shape sampling.** The sprite's shape comes from `GetCursorInfo` immediately
  after a `TRUE` reply. If a game's `SetCursor` is not reflected globally at that
  moment, no new shape is sampled and the previous one is reused; if none was
  ever sampled, no sprite is drawn at all (safe: no blank, no masked pointer, but
  no enlargement either).
- **Child-owned cursor policy.** The poll asks the game's own window while it
  owns the pointer. A child window that answers differently from its top-level
  parent, or a game with several viewport windows, is not covered.
- A 200 ms poll means a transition can be noticed up to 200 ms late when the
  mouse is perfectly still; a real cursor message is immediate. A game that stops
  answering keeps its last answer until it answers again.
- The probes verify handles and decisions, not what the desktop displays; cursor
  alignment, `ClipCursor`, raw input and anti-cheat behaviour still need a manual
  run.

## ASR input routing is independent of the cursor answer — 10 December 2026

### The defect

The cursor fix above wired two unrelated questions into one boolean: whether the
game wants a pointer drawn, and whether this host should intercept the mouse. A
game that answered `WM_SETCURSOR` `FALSE` set `WS_EX_TRANSPARENT` on the host,
stopped warping and stopped forwarding. The host therefore became click-through:

- the game received real mouse messages at the **physical overlay position** and
  read them as its own client coordinates, so hover highlighted a different card
  than the one under the pointer;
- a click outside the game window was delivered to whatever was beneath the
  host — a desktop or window button under the game — because the enlarged image
  no longer behaved as a window at all.

Neither symptom is about drawing a cursor. A game's choice not to draw a pointer
says nothing about whether we should be mapping its input.

### Separate decisions

`ThumbnailCursorFrame {sprite, blank}` still answers only "draw a pointer?" and
`ThumbnailInputState` answers only "route input?". `thumbnailInputState` is
derived from block conditions alone — running, host, eligible target,
foreground, pointer capture — and takes no cursor input, so no answer to
`WM_SETCURSOR` can change it.

| state | conditions | host |
| --- | --- | --- |
| `Active` | running, host, eligible target, foreground, capture | intercepts; never click-through |
| `NoTarget` | no eligible game window or output | click-through |
| `Stopped` | block stopped or host destroyed | click-through |
| `CaptureLost` | the block lost the pointer it maps from | click-through |
| `NotForeground` | the game is not the foreground window | click-through |

`thumbnailInputExStyle` is the only place that writes `WS_EX_TRANSPARENT`, and it
takes only a `ThumbnailInputState`. `makeHost` creates the window without the bit
and applies `Active` before the first frame; `syncPointerMode` re-applies
`Active` on every tick as a repair; `destroyHost` is the only caller that applies
a click-through state, immediately before the host is hidden and destroyed. There
is no path from an active block to the bit.

### Input and the sprite

While active, the pointer is warped into the game's client and every mouse
message is mapped and forwarded whether or not a sprite is drawn, so the game's
own `GetCursorPos` poll keeps agreeing with the messages it receives. The only
thing the cursor answer still decides is the drawing:

| reply | routed | warped | sprite | blank |
| --- | --- | --- | --- | --- |
| `TRUE` | yes | yes | drawn from the game's shape | installed |
| `FALSE` | yes | yes | none | released |

`CursorTransform::drawSprite(shape, wanted)` is that decision: `wanted = false`
drops the sprite (window and shape) while the hook, the warp and the mapped
pointer stay armed. `captureCursorWithoutShape` arms the transform with nothing
to draw, so a false answer no longer has to stop the transform to hide the
sprite. The gesture is no longer cleared on a false answer either: a held button
keeps its recipient across the transition.

### Probe

`--probe-cursor-transform` (case `cursor-intent-probe`) extends the intent probe
with routing and hit-test cases. The fake game window answers `TRUE`, `FALSE` and
stalls, the map is the production `fit` of a 1440×900 client on a 1920×1080
output, and the style assertions run against a real host window created with
`ThumbnailAsrRuntime::hostBaseExStyle()` and driven through
`ThumbnailAsrRuntime::applyInputState`. No game, overlay, capture or GPU work is
involved.

| case | assertion | result |
| --- | --- | --- |
| `TRUE` | answered, wants pointer, sprite drawn, blank installed, input forwarded | pass |
| `FALSE` | answered, no sprite, no blank, input still forwarded | pass |
| `FALSE` mapping | forwarded `lParam` is the mapped client point `(960,516)`, not the overlay position `(960,540)` | pass |
| `TRUE` again | sprite restored with the current shape and a blank | pass |
| shape change while `TRUE` | sprite follows the new shape, no mode transition | pass |
| stalled game | `!answered` well under a second, last answer and sprite kept | pass |
| active, both answers | real host window has no `WS_EX_TRANSPARENT`; host base style starts clear | pass |
| inactive states | `NoTarget`, `Stopped`, `CaptureLost`, `NotForeground` each set the bit | pass |
| hit test, active | a point inside the image returns the host and never the window below | pass |
| hit test, inactive | the same point returns the window below | pass |
| recovery | `Active` after a click-through state clears the bit again | pass |
| every answer/shape pair | `sprite == blank`; drawn only for `TRUE` plus a drawable shape | pass |
| forwarding gate | mouse messages while routing, never for `WM_SETCURSOR`/`WM_KEYDOWN` | pass |

Three mutations confirmed the probe fails when it should, each rebuilt and run
separately: making `Active` carry `WS_EX_TRANSPARENT` (the reported defect),
making the hit test ignore the bit, and forwarding the raw overlay position
instead of the mapped client point. Each exits 1.

The twelve headless probes pass (`--probe-command-parser`,
`--probe-log-timestamp`, `--probe-mouse-mapping`, `--probe-mouse-dispatcher`,
`--probe-cursor-transform`, `--probe-fsr-shader`, `--probe-presenter-selection`,
`--probe-present-cadence`, `--probe-capture-pacing`, `--probe-newest-frame`,
`--probe-dda-cadence`, `--probe-dwm-fill`). The diagnostic build is
`ArcPower.ScreenSharpen.probe.exe` SHA256
`3FCFDDE42BCF33C59CB5125CFA0B287E7BB5F9EFE77C9F2D7F3E35A8BD559E5F`. The
helper for that build was `1BD73AF7…`; the committed helper and its pin were
later restored to the asr3 binary (`77B99EB0…`), which does not correspond to
the current helper sources — see the follow-up section below. The native build is
not byte-reproducible (the compiler stamps the image), so that hash names the
artifact the probes above ran on.

### What a live run still has to prove

The probe drives the real host window style and the real mapping maths, but not
a live game. Still open: what the user sees for a `FALSE` game (its own cursor
is warped into the game's client, so it is drawn at the game's own position, not
at the enlarged sprite's position); a game that answers `FALSE` and then expects
raw or relative mouse input, which this route still does not synthesize; and
per-game compatibility in general.

## ASR cursor follow-up: tri-state sample, off-thread ask, closed-loop warp — 10 December 2026

This supersedes the "A game that hides its cursor without ever answering
`WM_SETCURSOR` `FALSE`" open item above. It does not change the committed
helper or its pin.

### Four defects, one change set

1. **Permanent spinner / spinner in gameplay (one cause).**
   `ThumbnailCursorAuthority::observe` only replaced its cached shape with a
   non-null sample and never cleared it, so `frame()` kept drawing the last
   shape whenever the game answered `TRUE`. `GetCursorInfo` samples now return
   a tri-state `{Hidden, Uninformative, Shape}` (`ArcPower.ThumbnailAsr.h:193`).
   `TRUE` + `Hidden` (`flags == 0`, no handle, what `SetCursor(nullptr)`
   produces) clears the cached shape (`:291`); `Uninformative` (our 1×1 blank,
   `CURSOR_SUPPRESSED`, a null handle) keeps the previous shape so the sprite
   survives games whose `SetCursor` we cannot observe; `FALSE` is unchanged.
   The invariant `sprite == blank` and the single `applyHostCursor` install site
   are preserved.
2. **The cursor ask no longer runs on the host/hook thread.**
   The 50 ms `SendMessageTimeoutW(...SMTO_BLOCK)` moved to
   `ThumbnailCursorAsker` (`:308`), a worker that publishes
   `{answered, wantsPointer, shape}` with a monotonic revision. The window
   procedure only calls `requestCursorAsk` and answers from the last applied
   frame (`:493`); `syncPointerMode` applies the newest observation on the next
   tick (`:616`). The 200 ms periodic question is kept so a menu closing under a
   still mouse is still noticed. No `SendMessageTimeout` is called from the host
   window procedure.
3. **Warp is closed-loop.** `CursorTransform` now integrates from
   `observed_`, the last event actually processed, and after every
   `SetCursorPos` reads `GetCursorPos` back and stores the achieved position as
   the baseline (`ArcPower.CursorTransform.h:20`, `:57`, `:170`). A clamp
   mismatch is absorbed instead of replayed as motion. The band clamp is
   deliberately unchanged.
4. **Residual misalignment was quantisation, not DPI.** `transformAxis` rounds
   to the nearest client pixel and clamps after rounding
   (`ArcPower.CursorTransform.h:35`) instead of flooring, which had left the
   forwarded pixel up to one source pixel behind in stretch. The DPI conversion
   was not touched.

Click-through is unchanged: `thumbnailInputClickThrough` is still the only
predicate, `applyInputState` the only writer of `WS_EX_TRANSPARENT`, `Active`
is applied while the block runs, and routing never reads the cursor frame. The
probe now also asserts that a host created from `hostBaseExStyle` never carries
the transparent bit while active.

### Probe cases added to `--probe-cursor-transform`

| case | assertion | result |
| --- | --- | --- |
| `TRUE` + `SetCursor(nullptr)` | no sprite, no blank, cached shape cleared | pass |
| `TRUE` + own shape | sprite + blank (existing) | pass |
| `TRUE` + our blank sample | previous shape kept, sprite survives | pass |
| `FALSE` | no sprite (existing), still forwarding | pass |
| warp landing on target | zero net motion | pass |
| warp clamped 7 px short | no jump on the landing event | pass |
| one count back at the clamp | sprite moves on the first event | pass |
| hotspot edge | tip can rest on `image.right-1` / `image.bottom-1` | pass |
| quantisation | ≤ 0.5 source px across fit / stretch / cover | pass |
| stalled fake game | caller reads the published observation without blocking; the worker is a different thread and the next observation still arrives | pass |

Each fix has a mutation that makes the probe exit 1: not clearing on a hidden
sample; removing the worker thread; measuring the warp delta from the intended
target; and flooring `transformAxis` again. Final diagnostic build:
`ArcPower.ScreenSharpen.probe.exe` SHA256
`714832D783EB8398E52DD001F3233BA2C891BF8922FCF1822833CF0BFA69860F`. The
committed helper is the restored asr3 binary, pinned as
`77B99EB0DE5E80CD02C15F10ACDB3294AC966D562737E2351137C5828569D750` at all
three sites (`HELPER_SHA256` in `src/main/sharpening-screen.js` and
`src-tauri/src/backend/postprocess_sharpening.rs`, plus
`test/native-sharpening-staging.test.js`). That binary does not correspond to
the current helper sources, so the fixes above are source- and probe-verified,
not proven present in the shipped helper.

### Recorded design limit

Even with a closed-loop warp, **absolute-position warping cannot be edge-stable
against an external pointer writer**. A game that recentres the pointer every
frame, or `ClipCursor`, can move it after our readback and before the next
event; the next event then reports that external write as delta and the sprite
drifts at the edge. The readback fixes the warp's own mismatch, not another
process's writes. A follow-up worth evaluating is a **delta-driven** sprite:
integrate the low-level/raw relative motion into the sprite and use the warp
only to keep the OS pointer inside the game client, never as the motion source.
That is a separate behavioural change and is not part of this fix.

## ASR DWM-thumbnail cursor/input correction — 29 December 2026

Source and probe correction for the ASR-only DWM-thumbnail route. The rebuilt
helper is `11D8572D167343E81C3F66F1775941614F166517001499BD561C156EE4939B40`
(800,256 B; sources: `ArcPower.ScreenSharpen.cpp` `E7042682…`,
`ArcPower.ThumbnailAsr.h` `5E2D92B7…`, `ArcPower.CursorTransform.h`
`66DBE34D…`, `ArcPower.WindowCapture.h` `AEBEED30…`). It is pinned in
`src-tauri/src/backend/postprocess_sharpening.rs`; no distribution was staged
and packaged 1.4.x helpers (all `77B99EB0…`) predate both the 10 December
and these fixes.

This section supersedes the following false or incomplete claims above:

- **“the applied frame is kept between the two edges of a hardware click” /
  blank and sprite always agree.** Blank and sprite were driven by two
  different frames while a physical button was held (`appliedFrame_` for the
  blank, `frame_` for the sprite): a TRUE→FALSE menu transition could blank
  the pointer with no sprite, and FALSE→TRUE could draw the real cursor and
  the sprite together. One displayed frame now drives both halves, latches
  the displayed frame and shape while any physical button or gesture is held,
  and applies the newest authority frame after release.
- **“ask on every real `WM_SETCURSOR` is immediate and harmless.”** The host
  asked the game synchronously for every host `WM_SETCURSOR`, up to roughly
  200 synthetic messages/s on the game UI thread. The per-`WM_SETCURSOR` ask
  is removed; the worker keeps the 200 ms poll and asks on target/detail/
  recipient/foreground/mode changes, coalesced with at least 100 ms between
  asks (≤10/s steady, hard cap ≤20/s). The worker samples after the ask and
  re-installs the blank before publishing only when the answer wants a
  drawable shape and the host permit is true.
- **“restore paths release both halves and are unchanged.”** `stop()` is now
  route-aware (mode stored at arm). SCALE keeps the enlarged-position restore
  plus the game `WM_SETCURSOR` post; ASR leaves the pointer inside the game
  client (if already inside, leave it; otherwise last achieved/observed
  client point, then mapped point, then pre-arm point — never `visual_`) and
  posts no `WM_SETCURSOR`.
- **“`releaseBlank` never clobbers because `GetCursor` reports the global
  cursor.”** `GetCursor` is per-thread; a host thread that never set its
  cursor reports `0x10007` (IDC_WAIT, the busy ring), not arrow. Host cursor
  state and release now use `GetCursorInfo`/validated host handles. Release
  recognizes our 1x1 blank, the alternate blank, the owned snapshot copy
  installed for VisibleFallback, and the captured snapshot source as
  host-owned; it never overwrites an unrelated game-set shape and never calls
  `SetCursor(nullptr)`. When the current cursor is host-owned it restores the
  captured cursor shape, preferring `snapshot.source` while that handle is
  still valid, then the owned snapshot copy, then explicit `IDC_ARROW`
  (0x10003). On stop/Alt-Tab/destroy/off-`HTCLIENT` the cursor is restored
  before snapshot handles are freed; a snapshot handle still selected by the
  host thread or global cursor is kept alive rather than destroyed under the
  pointer.
- **“FALSE means no sprite/no blank; sprite == blank.”** Superseded by the
  three-mode policy below: the P0 live baseline showed E33 answers
  `WM_SETCURSOR` FALSE in both menu and gameplay, so the reply cannot choose
  between visible and hidden.

### P0 live signals (packaged helper 470FE104, ASR-only stretch, FG on)

The read-only P0 baseline in `artifacts/asr-e33-20261229/p0-probe/` measured:

- E33 answers `WM_SETCURSOR` FALSE in both menu and gameplay, with ASR active
  and stopped; the reply is not an intent signal.
- While the host owns the pointer, `GetCursorInfo` shows the host thread's
  cursor, not the game's.
- Gameplay vs menu is observable from the game thread/cursor clip:
  `GetGUIThreadInfo(gameThread).hwndCapture == game hwnd` in gameplay and
  `0` in menu; `GetClipCursor` is the client-inset rect
  `(161,67)-(1759,965)` in gameplay and the full screen `(0,0)-(1920,1080)`
  in menu. Both flip with Tab/Esc even while ASR is active.
- Non-owner game-thread `SetCursor` does not change `GetCursorInfo` while
  the host owns the pointer, so sampled shapes equal to host-installed
  handles/blank are ignored as uninformative; the arm snapshot (or explicit
  `IDC_ARROW`) supplies the system shape.
- A fresh host thread's unset `GetCursor()` reports `0x10007` IDC_WAIT; the
  explicit arrow is `LoadCursorW(NULL, IDC_ARROW)` = `0x10003`.

### Three-mode host cursor policy (active ASR)

1. **Sprite(shape):** the host installs its 1×1 blank plus the scaled sprite.
   A FALSE answer without a hidden signal uses the arm snapshot shape if it
   was visible/copyable before the host window was created, otherwise the
   explicit `IDC_ARROW` (for E33 menus, the snapshot arrow; 38×38 at 1.2×
   stretch, hotspot from the icon via `lround` — 0 for system arrow). The
   sprite is drawn before the blank is installed, so no frame shows the
   native pointer at the warped position.
2. **Hidden:** the host keeps the 1×1 blank installed with **no sprite** while
   routing/warp continues. Used for a TRUE+Hidden sample and for a FALSE
   answer with a positive hidden signal.
3. **Native/release:** only when the host is not under the pointer
   (`LOWORD(lParam) != HTCLIENT`), on stop, Alt-Tab/foreground loss, or
   destroy. Never `SetCursor(nullptr)` on the host and never release/install
   arrow while active on `HTCLIENT`, except the visible-fallback state
   (initial decision pending or sprite draw failure: no blank and no sprite).
   **Invariant: a blank is installed iff the displayed frame is Sprite with a
   drawn sprite, or Hidden.** The old `sprite == blank` invariant is replaced.

Decision rules: TRUE+Shape (guarded against host handles) → Sprite(shape);
TRUE+Hidden → Hidden; TRUE+Uninformative keeps the previous frame (first:
Sprite(snapshot) if a shape exists, else Hidden); timeout keeps the previous
frame and never causes Hidden; FALSE + positive hidden signal → Hidden; FALSE
otherwise → Sprite(snapshot/system arrow). The hidden signal prefers
`GetGUIThreadInfo(gameThread).hwndCapture == game hwnd` (primary) or
`GetClipCursor != full screen` (secondary), sampled at most every 50 ms with
2-consecutive-poll hysteresis; it is never derived from a timeout or the arm
snapshot. The arm snapshot is captured in `makeHost` **before**
`CreateWindowExW` via `GetCursorInfo` + `CopyIcon`, falling back to explicit
`IDC_ARROW`. The host re-asserts the correct cursor every tick; because
`SetCursor(same)` can early-return after host recreate/Alt-Tab with a still
pointer, the host verifies the global cursor and toggles through a second
transparent/arrow handle to force the refresh. The worker still asks on
state/target changes; there is no host-thread `SendMessage` to the game. As
P0 established, a non-owner worker thread's `SetCursor` does not change the
global cursor, so the worker rehide is defensive and inactive in practice;
the owner-thread host tick/WM_SETCURSOR re-assert is what keeps the blank
displayed. The asker's `sampleShape` ignores both host blank handles, not only
the primary blank.

### Other fixes in this correction

- **Mask cursors and non-fatal drawing.** Mask-only `ICONINFO` cursors
  (`hbmColor == NULL`: top AND, bottom XOR) are converted directly to
  premultiplied sprites: transparent (AND=1/XOR=0), opaque black (0/0),
  opaque white (0/1), and a documented opaque mid-grey approximation for
  inversion (1/1). Shape-metric, sprite-creation, conversion and
  `UpdateLayeredWindow` failures are non-fatal after arm: routing/warp stay,
  the sprite is omitted, the host shows the visible fallback (no blank/no
  sprite), and the log is rate-limited; `stop()`/`thumbnailAsr.reset()` are
  not called. Only routing/hook/arm failures remain fatal.
- **Button/wheel dispatcher reliability.** Button and wheel events get at
  most two bounded 50 ms sends; continued timeout falls back to
  `PostMessage` for ups and wheels (never moves). A down that still fails is
  dropped, not marked held, and suppresses its matching up. Once a target
  needs posted fallback, later events for that target stay in ordered posted
  mode until target teardown so a synchronous send cannot overtake a posted
  up. Moves remain coalesced/bounded; the non-move queue is bounded by
  retiring only downs (with suppression), never ups or wheels; timeouts are
  counted and warned once per target.
- **Event-time positions.** The host computes the mapped client point when it
  receives each mouse message (warped mode: `GetCursorPos` +
  `ScreenToClient` then) and carries it in the event; the dispatcher never
  queries the live cursor. Moves use the event-time point; a stationary click
  uses the latched press point for its matching up; a drag (intervening move)
  uses the release event-time point; in-flight down/up are never re-mapped.
- **Edge behavior and input region.** Pixel-centre mapping keeps the
  stretch 1600×900→1920×1080 edges exact (visual 0/1919/1079 ↔ client
  0/1599/899); just-outside points are rejected for non-captured mapping and
  forward attempts, and clamped to valid edge pixels only for captured motion.
  Motion clamps the visual sprite into the visible band and maps back inside
  the source client; `arm` clamps its initial visual point into the band so
  cover's cropped source rows cannot start the sprite/pointer off-image and
  snap on the first move. Repeated edge overshoot clamps locally and returns
  without teleport; a non-zero-hotspot sprite tip stays at the visual image
  edge even when the sprite window extends off-screen; ASR stop restore never
  uses `visual_`. The ASR host input region is the union of the fill hit
  region and the source client (`ThumbnailPointerMap::asrHostRegion`), so the
  host covers the full image and any warped source-client position overlapping
  fit bars/cropped cover bands. Clicks at image edges hit the host, map to
  valid client pixels and forward; bar/cropped points are rejected by
  `toClient`/`thumbnailMouseEvent` and never silently clamped or forwarded.
  A game ClipCursor inset (E33 gameplay) is absorbed by warp readback without
  replaying as motion; E33 menus leave the clip full screen, so visible menu
  edges are reachable.
- **Rounding and atomic target.** One pixel-centre mapping convention is used
  for `ThumbnailPointerMap` image/source/inverse maps, `CursorTransform`
  axis mapping, overlay pointer mapping and inverse checks, with
  clamp-to-valid-pixel. Hotspots and negative precise motion use `lround`;
  `setTarget` publishes HWND+detail as one locked snapshot. Endpoint/cover
  geometry is unchanged.

### Probes (probe build from this source, all exit 0)

`--probe-cursor-transform` (cursor-intent-probe plus CursorTransform cases):
three-mode authority table (FALSE+system → Sprite+blank; TRUE+Hidden → Hidden
blank/no sprite; FALSE+hidden signal → Hidden; timeout keeps; arm snapshot
used; host-cursor samples ignored), hidden signal capture/clip + 2-poll
hysteresis, display latch for all modes, host commit (draw before blank;
blank iff sprite drawn or hidden), release captured-source/owned-snapshot-
safe/arrow-fallback/game-shape-preserved ordering, explicit arrow/no busy
ring, stale refresh toggle, real owner-window cursor checks, mask-only
`CreateIconIndirect` + system I-beam/cross conversion and
`drawSprite`, forced conversion/draw failure keeps transform active,
ASR-vs-SCALE stop restore plan, pixel-centre rounding/lround/negative motion,
edge mapping/repeated-edge stability/arm band clamp/sprite-tip-at-edge,
atomic setTarget snapshot, bounded ask rate (≤10/s steady), 200 ms poll,
and alternate-blank sample filtering. The worker rehide claim is labeled as
owner-thread direct/permit-only with cross-thread worker inactive; the
`--help` probe list now includes `--probe-cursor-transform`.
`--probe-mouse-mapping`: pixel-centre inverse/negative-origin cases,
event-time points, stationary press point, drag release point, existing fill
cases, and ASR edge cases (stretch corner mapping/rejection, host region
covers image + unions source, edge clicks map inside client/forward, bars and
cropped bands rejected). `--probe-mouse-dispatcher`: stalled target up posted/ordered/held
cleared, timed-out down dropped with matching up suppressed, post-fallback
ordering, timeout counted/warned once, existing queue/move cases. Other
headless probes stay green: `--probe-command-parser`, `--probe-log-timestamp`,
`--probe-presenter-selection`, `--probe-present-cadence`,
`--probe-capture-pacing`, `--probe-newest-frame`, `--probe-dda-cadence`,
`--probe-fsr-shader`. `--probe-dwm-fill` was not run (display takeover; needs
separate approval and no game/helper foreground).

### Route split and open live gate

The DWM-thumbnail route is exercised only for ASR-only (`ASR <pid>
<creation>`, host `ArcPowerThumbnailAsrHostV1`, no helper swap chain). With
AIS on (or sharpness > 0) the same ASR selection uses `SCALE <pid> <creation>
1 <pct>` and the WGC overlay `ArcPowerScreenSharpenOverlayV1`; SCALE keeps its
enlarged-position restore and `WM_SETCURSOR` post, and its click-through
policy is unchanged. Packaged 1.4.x helpers predate these fixes and this task
did not rebuild them. The rebuilt helper is probe-verified only: live E33
acceptance of the new build (Sprite arrow/blank alignment in menus, Hidden
blank/no-sprite in gameplay, held transitions, clicks/wheel/Alt-Tab/STOP,
perf/PresentMon discovery) remains **pending**; no live pass is claimed here.


## Tranche 1 helper CPU/latency refinements — 29 December 2026

Low-risk CPU/latency cleanup for the ASR/AIS helper. No environment default,
capture route, presenter, overlay style, DWM registration or shader change; AIS
pacing/border and ASR cursor/edge policies are unchanged.

1. **Deadline message wait.** `messageAwareDelay` now uses one
   `MsgWaitForMultipleObjectsEx(0, nullptr, remaining, QS_ALLINPUT,
   MWMO_INPUTAVAILABLE)` plus a pump per wake until the deadline or stop,
   instead of 2 ms slices. `requestStop()` posts a thread message so
   STOP/EOF/Ctrl-C still wakes immediately; cursor/LL-hook redraw and input
   still wake immediately and all queued messages are pumped. The ASR 10 ms
   tick drops from ~5 waits to one per tick (~500 to ~100 idle wait wakeups per
   second); this is a helper wait count, not a game frame-time measurement.
2. **Cursor ask target cache and single cursor read.**
   `ThumbnailAsrRuntime::syncPointerMode` caches the WM_SETCURSOR ask
   target/detail and recomputes only when the pointer moved, hidden
   signal/gesture/foreground/source/warp mode changed, or the 50 ms fallback
   elapsed. `cursorRecipient` passes its single `GetCursorPos` into
   `mappedEvent`, removing the duplicate read. Stationary ticks skip the
   child/DPI/recipient chain (~20-30 User32/cross-process calls per 10 ms tick);
   sprite/visual/input coordinates are never cached.
3. **Output eligibility recheck.** The ASR output check interval is 1000 ms
   (was 250 ms), invalidated immediately by
   WM_DISPLAYCHANGE/WM_DPICHANGED and WM_SETTINGCHANGE. `IDXGIFactory1` is
   cached and the DISPLAYCONFIG path/mode vectors are reused; a failed query
   still tears the host down (fail-closed).
4. **Notified cursor asker.** `ThumbnailCursorAsker` waits on a condition
   variable until its next due/eligible time and is notified by
   `requestAsk()`/`stop()` instead of 5 ms polling. The 110 ms minimum ask
   interval and 200 ms poll are preserved; the pure schedule never waits less
   than 1 ms.
5. **Mouse dispatcher prune.** `pruneInvalidHeldTargetsLocked` runs on button,
   wheel, clear and stop paths, not every WM_MOUSEMOVE; the worker still
   revalidates each target and invalid targets are still rejected.
6. **WGC drain.** The frame-pool drain keeps raw frames to the newest survivor
   (bounded to pool capacity + 1 = 4) and extracts surface/texture/timestamp
   only for that survivor; older frames are closed without surface access.

Reviewed edge fixes (same day): the cached `IDXGIFactory1` is recreated when
`!IsCurrent()` and reset in `destroyHost`/`clearTarget` (and on
display/DPI/settings broadcasts), so topology/rotation/resolution/adapter
changes while the ASR host is absent get a fresh enumeration without per-tick
churn while current. The WGC raw drain closes its candidate and any held
survivor BEFORE `Recreate` on a content-size change and returns no survivor
for that tick, so no old-pool frame is extracted after `Recreate`;
`makeHost`'s duplicate initial cursor set/request was removed and
`waitForMessages` checks `WAIT_FAILED` defensively.

Probe build (`ArcPower.ScreenSharpen.probe.exe` SHA256 `325F18BD743102846F83F25B5BC727A9F1C63A21711BF7321DD4A3D7E37EFB90`)
passed all twelve headless probes with exit 0: `--probe-command-parser`,
`--probe-log-timestamp`, `--probe-cursor-transform`,
`--probe-mouse-mapping`, `--probe-mouse-dispatcher`,
`--probe-capture-pacing`, `--probe-wgc-release`, `--probe-newest-frame`,
`--probe-present-cadence`, `--probe-fsr-shader`, `--probe-fsr-compute`,
`--probe-presenter-selection`. New assertions pin the asker wait plan
(min 110 ms/poll 200 ms/wait >= 1 ms), cursor-cache invalidation
(pointer/state/50 ms fallback), output recheck interval/messages/factory
invalidation/IsCurrent, non-move prune gate, bounded drain and raw-drain
close-before-Recreate ordering; `--probe-dwm-fill` was not run. The rebuilt
committed helper is
`24DE6833460834E7695F9721F20D446E58073BFC909B504C1E37C80E5C28449A`
(807,424 B; sources: ScreenSharpen.cpp `793DA752…`, ThumbnailAsr.h
`61E39372…`, WindowCapture.h `A5C9D4A0…`, CursorTransform.h
`66DBE34D…`, FSR shader `B5DAFD90…`), pinned in
`src-tauri/src/backend/postprocess_sharpening.rs`, and the release host was
rebuilt from this tree. No live run, game probe, hardware probe or
distribution staging was performed, and no game-FPS/frame-time improvement is
claimed.

## Combined ASR+AIS cursor/input parity fix - 30 December 2026

The combined route (`SCALE <pid> <creation> 1 <pct>`, WGC overlay
`ArcPowerScreenSharpenOverlayV1`, interactive with no `WS_EX_TRANSPARENT`)
previously did not run the ASR-only three-mode cursor policy: its
`WM_SETCURSOR` called `SetCursor(nullptr)` while the cursor transform was
active, it armed once after first present with `RestoreMode::Scale`, drew no
sprite in SCALE, used only `asrMap.hitRegion()` (leaving the warped pointer
outside the overlay for off-center fit), and let `mapOverlayPoint` skip bounds
while active. The AIS-only route (`SCALE <pid> <creation> 0 <pct>`) remains
click-through and unchanged; the ASR-only DWM route (`ASR <pid> <creation>`,
`ArcPowerThumbnailAsrHostV1`) is unchanged.

What changed (combined route only):

- Reuses the existing `ArcPower.ThumbnailAsr.h` helpers unchanged: three-mode
  `ThumbnailCursorAuthority`/`ThumbnailCursorDisplay`, arm snapshot
  (`thumbnailCaptureArmSnapshot`, visible+copyable else explicit `IDC_ARROW`),
  `thumbnailHostCommit`/`thumbnailHostSample`, `ThumbnailHiddenDetector`,
  `ThumbnailCursorAsker`, and `thumbnailApplyHostCursor` /
  `thumbnailReleaseArmSnapshot` release ordering. `ArcPower.ThumbnailAsr.h`,
  `ArcPower.CursorTransform.h`, `ArcPower.WindowCapture.h` and the FSR shader
  are byte-identical to the Tranche 1 baseline.
- Combined `CombinedAsrCursor` captures the arm snapshot before overlay
  creation/show, starts the off-thread `ThumbnailCursorAsker` (50 ms bounded
  ask, 200 ms poll, >=110 ms coalesced min interval; never a synchronous ask on
  `WM_SETCURSOR`, mouse forwarding or the input thread; the ask target keeps a
  held gesture's original child recipient while a button is down). The asker's
  initial synthetic null-target FALSE publication is absorbed as a baseline and
  never resolves the combined authority: no real target is established until
  that baseline is consumed, so the initial state stays VisibleFallback and a
  timeout before the first real target answer also retains VisibleFallback (not
  Sprite(snapshot)). Observations while `askTarget_` is null are dropped and
  their revision is advanced so they cannot replay later. The hidden signal is
  polled at a 50 ms scheduled cadence (wall-clock interval also includes the
  SCALE loop wait) with two consecutive samples (primary
  `GetGUIThreadInfo(gameThread).hwndCapture == game`; secondary
  `GetClipCursor != full screen`), and the authority table is reused unchanged:
  TRUE+Shape -> Sprite(shape); TRUE+Hidden -> Hidden; timeout retains previous;
  first no-observation -> VisibleFallback; FALSE+hidden -> Hidden; FALSE
  otherwise -> Sprite(snapshot/arrow); displayed frame latched during held
  buttons/gestures.
- A per-tick scope guard in the WGC SCALE branch runs on every loop iteration
  while the combined overlay is visible, including all `continue` paths (not
  only after capture/present). Each tick updates the display frame, arms the
  transform with `captureCursorWithoutShape` when no sprite shape is needed
  (`RestoreMode::Asr`), draws/updates the sprite, and commits the 1x1
  transparent blank via `thumbnailApplyHostCursor` iff Sprite was drawn or
  Hidden, else the snapshot/explicit arrow (never nullptr). Sprite draw failure
  is non-fatal: rate-limited warn, VisibleFallback, routing/warp kept, no
  overlay teardown; only capture/arm/hook failure stops the overlay.
- `WM_SETCURSOR` HTCLIENT re-asserts the displayed frame through
  `thumbnailApplyHostCursor` (never `SetCursor(nullptr)` on combined);
  non-HTCLIENT releases our blank/snapshot and calls `DefWindowProcW`.
  `hideOverlay` releases blank/snapshot and stops the asker before stopping
  the transform/destroying the overlay (stop, Alt-Tab, foreground loss, hide,
  failure exits). Release restores the captured snapshot source or explicit
  arrow and leaves an unrelated game cursor untouched.
- Hit region is `outputLocalRect(asrMap.asrHostRegion(clientBounds),
  runtime.outputBounds)` (visible image union source client) so an off-center
  fit warped pointer stays inside the overlay; unwarped mapping rejects
  bar/cropped points outside the visible band (matching ASR `toClient`) and
  maps edges with the same pixel-centre formula; warped mapping uses
  `GetCursorPos` + `ScreenToClient` and rejects a pointer escaped outside the
  source client union arm; captured releases clamp. Cover on WGC still keeps
  fit geometry and warns once. The unreachable legacy-DDA combined arm path
  (SCALE is always WGC) keeps an aligned RestoreMode::Asr arm and asrHostRegion
  region for consistency; the combined per-tick host runs in the WGC branch.

Validation: probe build `ArcPower.ScreenSharpen.probe.exe` SHA256
`9CAA4AB820D9A34DFEBABF57F5DB98AEF5BE03D5E198186C30306E63C92CC6CD`
(from `ArcPower.ScreenSharpen.cpp` SHA256
`B3C98BA2644202E55F2F351AE8D70E3562AE4725722AFBAE29947C888E0E5C5B`) passed all
fifteen headless probes with exit 0 (the thirteen existing non-DWM-fill
probes, including `--probe-dda-cadence`, plus `--probe-combined-cursor`
and `--probe-combined-hit-region`); `--probe-dwm-fill` was not run. The
combined-cursor probe now drives `CombinedAsrCursor::tick()`/`tickForProbe`
wiring (not only helpers): initial no-observation VisibleFallback (not
Sprite(snapshot)), real-answer timeout before first answer retains
VisibleFallback, arm-without-shape, FALSE menu resolves Sprite(snapshot)+blank,
draw failure falls back with routing kept, non-HTCLIENT `handleSetCursor`
release/restore, and no `SetCursor(nullptr)` on the combined path; alongside
the pure policy assertions (blank iff Sprite drawn or Hidden, VisibleFallback
snapshot/arrow, snapshot fallback to arrow, FALSE+no-hidden -> Sprite(arrow),
FALSE+hidden -> Hidden, TRUE+hidden -> Hidden, timeout retains, held latch,
release blank+restore arrow) and the hit-region/mapping behavior (stretch+fit
union, overlay-local conversion, edge clicks inside client, bar/cropped
rejection, off-center fit pointer retained, warped escape rejection, captured
clamp, WGC cover keeps fit geometry). The final committed helper was rebuilt
from the same source:
`054E3175519925D40BC10BD3FF2F225BEBB575DA38EA947821C2EBD79BBA8BBB`
(833,024 B), `HELPER_SHA256` updated in
`src-tauri/src/backend/postprocess_sharpening.rs`, and the release host was
rebuilt from this tree. No live E33/game run, hardware probe, distribution
staging or commit was performed. Live acceptance for the combined route
(menus, gameplay hidden, off-center/stretch edges, click/wheel/Alt-Tab/STOP,
perf/PresentMon) remains pending; no live pass is claimed.


## Combined ASR+AIS click delivery and dispatcher timeout policy — 30 December 2026

Follow-up to the combined ASR+AIS cursor/input parity fix. Scope is the combined
click path and mouse dispatcher timing/observability only; ASR-only, AIS-only,
DWM thumbnail, FSR shader/compute, capture pacing, presenter selection and RTSS
behaviour are unchanged. Host helper-stderr persistence (T5) is not part of
this task, and no live game run is claimed.

1. **Combined overlay gesture state machine.** `ArcPower.ThumbnailAsr.h` is
   unchanged and its existing `ThumbnailGesture` is reused as-is through a
   small `CombinedOverlayMouse` wrapper in `ArcPower.ScreenSharpen.cpp` that
   owns the gesture and mirrors held button bits / `inputTarget` into
   `MouseForwardState`. The wrapper is gated on the combined geometry
   (`g_mouse.game`, populated only for `command.asr` overlay paths); AIS-only
   leaves it null and keeps its click-through path unchanged. Overlay button
   messages are recorded with `wantsDouble=false` (the overlay class has no
   `CS_DBLCLKS`). Stationary up uses the latched press point, drag up keeps its
   release point, and a held gesture keeps its original child recipient.
   Before a button message while a gesture is held, an ASR-style pre-reconcile
   uses that message's button state (an up marks its key present, a new down
   marks it absent) to flush a missed earlier up. If a held button's up cannot
   be mapped, its latched (press or last drag) up is still emitted to the held
   target. A per-tick reconcile runs once per main-loop iteration at the top of
   the main loop (before any early-return branch) whenever combined geometry is
   active, sampling physical keys with the same `SM_SWAPBUTTON` left/right rule
   as ASR; a second reconcile with the same state emits nothing. Each emitted
   up is enqueued directly, clears its mirrored button bit, clears `inputTarget`
   when no gesture remains, and releases overlay capture if still owned.
2. **Capture loss and geometry retention.** `WM_CAPTURECHANGED` on the combined
   path now calls a capture-lost helper instead of `clearMouseForwarding`: it
   emits one matching up per held gesture at its latched press/last-drag point
   and clears only gesture/button/`inputTarget` state. `g_mouse.game`,
   `viewport`, `visible`, `source`, `sourceWidth/Height` and `gamePid` are
   retained until `destroyOverlay`; `clearMouseForwarding` remains teardown-only
   and resets gesture state along with the existing `clearAndRelease` release.
   The E33 `SetCapture` unknown is addressed by the same combined change (no
   SetCapture instrumentation was added).
3. **Dispatcher timeout policy.** Button and other non-move sends use a 200 ms
   single attempt (`kButtonSendTimeoutMs=200`); moves remain 50 ms. A timed-out
   down is not dropped or re-posted: it may still be processed by the game if
   its window procedure has begun handling it, so it is treated as possibly
   delivered, recorded as held with its last point, and the target enters the
   existing sticky `postedTargets_` mode. Its matching up is posted behind it
   and is never suppressed; `droppedDowns`/`suppressedUps` are unchanged by a
   timeout. Pre-send failures (non-move queue overflow or definite failures
   such as access denied/invalid identity) keep the existing drop+suppress
   semantics. Timeout warnings no longer claim a retry.
4. **Mapping unchanged / injected input limitation.** The combined mapping is
   unchanged: unwarped overlay `(368,227)` maps to stretch client `(307,189)`
   and warped/native client `(208,161)` stays `(208,161)`. In the warped branch
   the overlay lParam is ignored and the game client position comes from
   `GetCursorPos` + `ScreenToClient`. Injected `mouse_event` does not move the
   real OS pointer, so it is not a valid live gate for this route; live
   acceptance must use a real OS pointer.
5. **Bounded observability.** `MouseDispatcher::aggregateStats()` exposes
   aggregate totals without changing `statsFor`. Alongside periodic
   `INFO CAPTURE_SUMMARY` and the teardown summary, the helper emits
   `INFO MOUSE_FORWARD timeouts=<n> timeoutWarnings=<n> droppedDowns=<n>
   suppressedUps=<n> postedTargets=<n> heldButtons=<n>` only when any value is
   non-zero; with all zero the existing output stays byte-identical.

Validation: probe build (`ArcPower.ScreenSharpen.probe.exe` SHA256
`BF24BB5BDABB50DD3ACD7F21BFA7C0086137F550DCD322B460F3B8DEB0DF76E8`) passed all
seventeen headless probes with exit 0: `--probe-command-parser`,
`--probe-log-timestamp`, `--probe-dda-cadence`, `--probe-capture-pacing`,
`--probe-capture-timing`, `--probe-wgc-release`, `--probe-newest-frame`,
`--probe-present-cadence`, `--probe-mouse-mapping`, `--probe-cursor-transform`
(cursor-intent probe), `--probe-combined-cursor`, `--probe-combined-hit-region`,
`--probe-combined-gesture` (new), `--probe-mouse-dispatcher`, `--probe-fsr-shader`,
`--probe-fsr-compute` and `--probe-presenter-selection`; `--probe-dwm-fill` was
not run. New assertions pin the dispatcher semantics (timed-out down
possibly-delivered + held + sticky posted + matching up posted in order exactly
once, up not suppressed, `droppedDowns` unchanged, `suppressedUps=0`, held
clears, warning counted once across multiple timeouts; timed-out up posted;
queue-overflow drop+suppress), the combined mapping values, and the new
combined-gesture probe (stationary up press point, drag release point, per-tick
reconcile one up then none, new down flushes missed up first, unmappable up
emits latched held target, capture-lost one up with sentinel geometry
retained). The final committed helper was rebuilt from the same source:
`55E69429C48FD97012CBB4FE09858EF7B3C7E9418F3B99425FCED2D4CF8A9D23`
(856,064 B; ScreenSharpen.cpp `9BF554D7…`; ThumbnailAsr.h `61E39372…`,
CursorTransform.h `66DBE34D…`, WindowCapture.h `A5C9D4A0…`, FSR shader
`B5DAFD90…`), `HELPER_SHA256` updated in
`src-tauri/src/backend/postprocess_sharpening.rs`, and the release host was
rebuilt from this tree (SHA256 `4C5716BCD3FA3F3257695617257C2B4B9A3447FC5D66F68A148CF765A52CEE1E`). No live E33/game run,
hardware probe, packaging or commit was performed. Live acceptance of the
combined click path (real OS pointer click/drag/wheel/Alt-Tab/STOP, timeout
warning visibility, perf) remains pending; no live pass is claimed.

## Track B P1 tick-quantized presenter experiment — 30 December 2026

Flag-gated diagnostic experiment in `ArcPower.ScreenSharpen.cpp`; the default
remains `--present-cadence=source` (behaviour and reporting byte-identical).
Added `--present-cadence=tick` and `--present-min-ticks=<1|2>`
(`ARC_POWER_PRESENT_CADENCE` / `ARC_POWER_PRESENT_MIN_TICKS`; CLI > env >
default; invalid warns and falls back to source / 2; tick default `minTicks=2`).
Tick mode uses Windows 11 (build 22000+) `DCompositionWaitForCompositorClock`
dynamically loaded from `dcomp.dll`; Windows 10, a missing export or a failed
clock wait falls back to source with a report line. It drains/stages the newest
capture before waiting (admit-after-drain in tick mode), renders and flushes ONE
ready frame ahead of the tick, requires a GPU render-completion event query,
presents at most one new frame per compositor tick, never re-presents the same
sharpened frame (`duplicatePresents=0`), enforces `--present-min-ticks`, handles
`STATUS_GRAPHICS_PRESENT_OCCLUDED` without busy-spinning, and pumps messages in
<=2 ms slices while waiting. `INFO PRESENTER` / `INFO CAPTURE_SUMMARY` report
`cadence=tick minTicks=<n> clock=<compositor|unavailable>` and
`fallback=<reason>` when present; source/display lines are unchanged. New
headless probe `--probe-tick-plan` pins no new frame -> hold, at most one
present per tick, `minTicks` 1 and 2, same frame never twice, incomplete render
hold, occlusion skip, stop/teardown skip, and clock-unavailable / Win10 /
missing-API fallback. Updated `--probe-command-parser` and
`--probe-presenter-selection` pin CLI/env/invalid precedence, defaults, warning
text and exact tick `INFO PRESENTER` lines.

P1 live partial data (helper `4D5ED610...`, FG ON `FGON_tick_g`) confirmed
the pre-registered tick-edge ordering failure: the inner wait loop and tick edge
unconditionally drained/rendered; `tickRenderAhead` rendered over a held ready
frame, `tickRenderPrepared` replaced the pending frame and reset the GPU
completion query, and `tickDecision` required `!tickStaged`. Result: renders
3585 vs presents 883, `pendingReplaced=2701`, `ringFullTimeouts=8`,
`droppedStaged=8`, helper presents 27.50/s vs 95.28/s source, four sub-2T
intervals (see `artifacts/track-b-p1-live-20261230/P1-PARTIAL-ANALYSIS.md`).
Fix in `ArcPower.ScreenSharpen.cpp`: ready-frame state
(`tickReadyFrameHeld`) is independent of the staged slot; render-ahead runs
only through `tickMayRenderAhead` when no ready frame (complete or in flight) is
held, a staged capture exists and the display is not occluded; the tick edge
plans without draining/rendering; `tickRenderPrepared`/`tickRenderSynthetic`
refuse to overwrite a held ready frame; newer captures only replace the staged
slot (superseded) and never touch the ready frame or ring lifetimes; the WGC
release ring is polled before staging. `--probe-tick-plan` now also runs a
stateful tick-repeat model (180 Hz ticks, ~90/s captures, minTicks 2; asserts no
ready-frame overwrite, presents 540/540, renders 541 ~= presents, no sub-2T
intervals, no duplicates, and incomplete-render skips without overwrite).

`--probe-tick-plan` still exercises only pure planner/ordering logic and a
pure stateful model; dynamic `dcomp.dll` load, real compositor wait/occlusion,
GPU event-query completion, live tick-loop wiring and message pumping are
live-gate-only evidence. Remaining live risks: source/game cadence phase against
the 2T tick grid can still miss an eligible tick and yield occasional 3T
intervals; the fixed helper needs a fresh overlay-only calibration + full live
A/B before any promotion decision (tick stays diagnostic-only, default
`source`).

Validation: probe build `ArcPower.ScreenSharpen.probe.exe` SHA256
`E6ABBB1E954CA530B408BAE00AFBE1CC04D6375F0808FB96E5191DB897F1E331` (883,712 B)
passed all 18 headless probes exit 0 (17 existing + `--probe-tick-plan`;
`--probe-dwm-fill` not run). Committed helper rebuilt from the same source
(`ArcPower.ScreenSharpen.cpp` `A6ACEADD41A89F03FA94160E799E5B0A65D97D70173CD605E9FBB9E573BC7747`):
`6B327C93640D84FFDDE6F5C83250164B8880A45158DBFBA2017AC344578DCD6E`
(883,712 B; ThumbnailAsr.h `61E39372`, CursorTransform.h `66DBE34D`,
WindowCapture.h `A5C9D4A0`, FSR `B5DAFD90` unchanged), `HELPER_SHA256`
updated in `src-tauri/src/backend/postprocess_sharpening.rs`, and the release
host rebuilt (SHA256 `5C57E102DB1D664C840D41C1E2AB759B1F125D5E25E27C78B89C2A5550EB3979`).
No live game/PresentMon/tick run, hardware probe, packaging or commit was
performed. Pre-registered live A/B metrics and rules are in
`docs/sharpening-present-clock-2026-12-30.md`; fresh live A/B is pending a
separate live run and failure keeps tick diagnostic-only.

### Track B P1 r4 follow-up (2026-12-30): instrumentation, root cause, calibration fail

The r3 overlay-only calibration (helper `6B327C93...`) presented 67.16/s
(2015 presents/30 s, mean interval 14.888 ms = 2.68 T) with clean counters.
r4 added env-gated `INFO TICK_STATS` instrumentation (tick rate/gaps, per-edge
plan reasons, present outcomes, present gaps, exact flush -> GPU-ready latency
from wait-slice query polling, outside-wait work, missed-tick inference) and
hardened the tick loop; it also extended `--probe-tick-plan` with spacing
grant/hold/no-bypass planner cases and a phase-timed model (post-present work
> one tick hides every other tick edge; still 2T presents ~90/s, no sub-2T
gap, occlusion skip/recovery, skip reasons).

**Root cause:** the loss is the GPU render-completion event-query latency under
the live game's GPU load, not tick counting, minTicks, loop order or missed
waits. r4 calibration against the already-running E33 (PID 10336, gameplay,
FG ON, foreground) observed `ticks=5374` at `tickRate=179.16/s`,
`tickGapMean=5.582 ms`, `outsideWaitMean=0.111 ms`, `missedTicks=27`, with
`planPresent=1991`, `holdMinTicks=132`, `holdRenderIncomplete=3251`, every
other plan reason 0, and **`flushToReadyMean=14.066 ms` (max 38.722 ms,
n=1991) = 2.52 T** (E33 read-only GPU Engine counters at the same time:
~90.9% 3D + 26.0% compute). With one ready frame in flight and the
completed-query gate, present spacing is at least render -> GPU-ready latency
quantised to ticks: `presentGapMean=15.058 ms` (2.70 T),
`presentGapMin=10.585 ms`, `subMinTickPresents=0`, `renders=1992
presents=1991`, `abandoned=1`, `duplicatePresents=0`,
`presentStillDrawing=0`, `presentFailures=0`, `presentOccluded=0`,
`ringFullTimeouts=0`, `admissionTimeouts=0`, `presentedFps=66.36`.
Diagnostics on the same E33: `--present-min-ticks=1` = 68.32/s with
`holdMinTicks=0`, `holdRenderIncomplete=3340`; `--present-buffers=3` =
69.49/s (`flushToReadyMean=12.52 ms`); the r1 helper `4D5ED610...`
re-measured today = 67.26/s (2018 presents/30 s) vs its r1 calibration
86.62/s at 06:28. So A6ACEADD did not regress pacing: the r1 calibration ran
under lighter game GPU load.

Fix/hardening kept in the tick loops (strict completed-query gate preserved;
no threshold change): phase-timed `planTickPresent` eligibility
(`tickSpacingKnown`/`tickSpacingOk`, wall-clock spacing from
`DwmGetCompositionTimingInfo` period with first-gap fallback, pure counter
path default) so an unobserved tick edge does not stretch the 2T grid;
present-completion-anchored min-ticks spacing (`presentGapMin=10.585 ms`,
`subMinTickPresents=0`); overlay-only probe render-ahead admission retries
moved into the wait-slice loop (no blocking retry outside the clock wait);
wait-slice GPU-query polling with exact `flushToReady*`; matching tick-edge/
wait/decision bookkeeping in probe-both and product SCALE loops.

**Result: r4 overlay-only calibration FAILS Rule 4** (66.36/s vs floor
76.50/s; -26.3% vs 89.9995/s target; all other calibration checks pass:
`cadence=tick buffers=2 minTicks=2 clock=compositor`, no fallback, `complete=1
cancelled=0`, `duplicatePresents=0`, `presentStillDrawing=0`). Live A/B
matrix NOT RUN; `tick` stays diagnostic-only and `source` remains the
default. E33 left open (PID 10336, responding, foreground, FG ON) and
`%APPDATA%\ArcPower\postprocess-sharpening.json` unchanged `6A8A813C...`.
With one frame in flight and the completed-query gate the rate is bounded by
`1/mean(render->GPU-ready)` (~71/s, 66.4/s after tick quantisation) under this
load; reaching ~90/s requires a pre-registration/design amendment (e.g. two
rendered frames in flight or an amended completion definition) for the lead to
decide.

Validation (r4): probe build `ArcPower.ScreenSharpen.probe.exe`
`5849BC80A82EE49557425AD5AFB47F19D8C83C4E9C8F75FB376821DB44761D50` (902,656 B)
passed 17 of 18 probes including `--probe-tick-plan`; `--probe-combined-cursor`
failed identically (`spriteSeen=0`) on the pre-change committed helper
`6B327C93...` in this desktop/E33 session (environmental, not caused by this
change); `--probe-dwm-fill` not run. Committed helper rebuilt from
`ArcPower.ScreenSharpen.cpp`
`D0DFC2EFF88665522A87E5C463C1D672B6631C0D49455A0B00AB9B95D02F0480`:
`F6E8EE963C7E3C0412F2B0C08E46259D3D4194B6095A83BA1BCB51FC983C3E5B` (902,656 B;
headers ThumbnailAsr `61E39372`, CursorTransform `66DBE34D`, WindowCapture
`A5C9D4A0`, FSR `B5DAFD90` unchanged), `HELPER_SHA256` updated in
`src-tauri/src/backend/postprocess_sharpening.rs`, release host rebuilt
(`D0D4E54105AACFE63B8584C87EB4E6FE1A093F1143BFDDD65E8795E3C0634937`,
40,267,264 B). `npx tsc --noEmit` pass; `node --test src` 520 pass/0 fail;
repo `node --test` 1536 pass / 2 fail only in `artifacts/option-i-clean-*`
scratch copies (pre-existing) / 3 skipped; Rust tests: lib 2365 passed / 0
failed / 35 ignored, `mock_smoke` 1 passed, bin 249 passed / 1 failed
pre-existing `tests::every_deliberate_exit_has_exactly_one_stable_reason_tag`
(`main.rs` branch WIP "production_source must include the late exit sites",
unrelated to this change).
Calibration outputs under `artifacts/track-b-p1-live-20261230-r4/`
(`live/CAL_overlay_only_tick.*` cycle 2 helper `F6E8EE96...`,
`live/CAL_overlay_only_tick.cycle1.*` helper `F523460E...`, diagnostic logs
under `out/`). No E33 restart/settings/config change, no PresentMon cell, no
Sysman/IGCL, no packaging, no commit.

### Track B P1 r5 (2026-12-30): GPU-submitted ordering completion rule, calibration pass

**Pre-registration amendment (before live A/B; thresholds unchanged):** r4
root-caused the tick calibration cap to the completed GPU event query
(`flushToReadyMean=14.066 ms ≈ 2.52 T`, one ready frame, all other reasons
zero). Tick mode now uses **GPU-submitted ordering**: a frame rendered and
flushed on the same immediate context before Present is presentable at the next
eligible compositor tick without CPU-waiting for the render event query; DXGI
flip/DComp queue ordering guarantees submitted GPU work completes before
display, and the waitable token/buffer-availability still gates backbuffer
reuse (unavailable token skips/holds the render). The event query is kept
diagnostic-only (`INFO TICK_STATS` adds `presentQueryReady`,
`presentQueryPending`, `presentQueryAgeMean`, `presentQueryAgeMax`). Guards
unchanged: one new frame per tick, submitted render required
(`render-incomplete` hold otherwise), serial duplicate guard, no overwrite of
a held ready frame, 100 ms stale discard, min-ticks/phase spacing (never
sub-2T), occlusion/STOP/pump, source/display untouched, default `source`.
`planTickPresent` gates on `renderSubmitted` and treats
`renderQueryComplete` as diagnostic; `--probe-tick-plan` pins submitted+
query-pending presentation and stateful 14 ms-query-latency models (~540/540
presents, zero incomplete holds, no duplicates/overwrites, occlusion
skip/recovery) plus the unchanged guards.

**Calibration result (PASS Rule 4):** helper
`4681BEF79569BFACEE01FD28F23B3DA19E8375DB54704B6B63C6C650FD2CB1F8` (904,704 B)
against already-running E33 PID 10336 (gameplay FG ON, foreground; config
unchanged `6A8A813C...`):
- 30 s run 1: **87.69/s** (2631 presents, 2632 renders, `abandoned=1`), within
  76.50–103.50/s; `holdRenderIncomplete=0`, `holdMinTicks=2313`,
  `holdNoFrame=426`, `duplicatePresents=0`, `subMinTickPresents=0`,
  `ringFullTimeouts=0`, `presentGapMean=11.402 ms` (min 10.510, max 44.600),
  `presentQueryPending=1717`, `presentQueryAgeMean=10.006 ms`,
  `flushToReadyMean=9.106 ms`, `ticks=5370` (~179.03/s),
  `admissionTimeouts=535`.
- 30 s repeat: **88.06/s** (2642 presents, 2643 renders, `abandoned=1`),
  `holdRenderIncomplete=0`, `holdMinTicks=2301`, `holdNoFrame=432`,
  `duplicatePresents=0`, `subMinTickPresents=0`, `ringFullTimeouts=0`,
  `presentGapMean=11.352 ms` (min 10.529, max 22.423),
  `presentQueryPending=1762`, `presentQueryAgeMean=9.950 ms`,
  `flushToReadyMean=9.117 ms`, `ticks=5375` (~179.20/s),
  `admissionTimeouts=543`.
Both runs: `cadence=tick buffers=2 minTicks=2 clock=compositor`, no fallback,
`complete=1 cancelled=0`, `presentStillDrawing=0`, `presentFailures=0`,
`presentOccluded=0`, `droppedStaged=0`, `maxRingHeld=0`,
`pendingReplaced=0`, `staleTimeouts=0`, ring counters clean,
`renders≈presents`. `admissionTimeouts` now counts non-blocking waitable-token
retry slices (not present failures); rate and gaps stay within target. Full
live A/B matrix not run (separate live gate); `tick` stays diagnostic-only,
default remains `source`.

Validation (r5): probe build `4DB1EA18...` (904,704 B) passed 17 of 18
headless probes including `--probe-tick-plan`; `--probe-combined-cursor`
failed identically (`spriteSeen=0 drawFail=1`) on the r4 helper
`F6E8EE96...` in this desktop/E33 session (environmental, not caused by this
change); `--probe-dwm-fill` not run. Committed helper rebuilt from
`ArcPower.ScreenSharpen.cpp`
`B4F99E22D2C94AD2B091B4D9140358EE4005BB686680E057798823548C7E9EC4`:
`4681BEF7...` (904,704 B; headers unchanged ThumbnailAsr `61E39372`,
CursorTransform `66DBE34D`, WindowCapture `A5C9D4A0`, FSR `B5DAFD90`),
`HELPER_SHA256` updated in
`src-tauri/src/backend/postprocess_sharpening.rs`, release host rebuilt
(`1529FD2F96CAC0DA332471816CAFDE0B008C4F0BA4D9258EF4DCB6B1BC85D24B`, `40,267,264` B). Tests:
``npx tsc --noEmit` pass`; ``node --test src` 520 pass / 0 fail`; `Rust lib 2365 passed / 0 failed / 35 ignored`.
Calibration outputs under `artifacts/track-b-p1-live-20261230-r5/`
(`live/CAL_overlay_only_tick.*`, `live/CAL_overlay_only_tick_repeat.*`,
`out/probes-r5.log`). E33 left open/untouched (PID 10336, foreground,
FG ON); no E33 restart/settings/config change, no PresentMon cell, no
Sysman/IGCL, no packaging, no commit.

### Track B helper GPU scheduling priority diagnostic (r6, 2026-12-30)

r6 live A/B attributed the helper display loss to GPU scheduling contention
rather than pipeline work: helper presented 72.56/s but displayed only 44.68/s
(coverage 61.58%, display p50 22.216 / p95 44.445 / p99 55.569 ms, holds >3x
276, gaps >20 ms 780; `MsRenderPresentLatency` p50 19.01 / p95 36.51 ms,
`MsGPUBusy` p50 11.81 ms vs 0.2–0.5 ms uncontended helper work; FG OFF
presented 83.79/s, displayed 49.17/s, coverage 58.69%, p50 16.722 / p95
38.919 / p99 50.019 ms). A new flag-gated diagnostic lever,
`--gpu-priority=<spec>` / `ARC_POWER_GPU_PRIORITY` (default/empty **off**),
applies helper GPU scheduling priority right after device creation (including
recreated devices): `rel:<n>` (-7..7) via `IDXGIDevice::SetGPUThreadPriority`;
`abs:<n>` (16..29 soft realtime) encoded as `0x40000000 | n` (bit 30
absolute-priority flag, `D3DKMT_SETCONTEXTSCHEDULINGPRIORITY_ABSOLUTE`,
Windows 10+; 30 = hard realtime and 31 = internal use, both rejected);
`proc:high` / `proc:realtime` via `SetPriorityClass` (raises the helper
process CPU scheduling class, no explicit `SetThreadPriority`; realtime may
fail without privilege -> warn/no-op). Tokens are comma-separated; rel/abs are
mutually exclusive; unknown/duplicate/out-of-range warns and uses off, never
fatal; CLI > env > default, with an exact empty `--gpu-priority=` present as
off/source=cli and overriding the environment. Every device init logs
`INFO GPU_PRIORITY requested=... applied=... hr=... gpuThreadPriority=<readback>
processPriorityClass=<readback> source=... processHr=...` including
`requested=off`; API failure warns once and leaves the affected priority
unchanged (a QueryInterface failure leaves GPU priority unchanged while
process tokens may still apply). Capture/render/present/swapchain code is
untouched; `off` scheduling is unchanged and the always-logged
`INFO GPU_PRIORITY` line is the only new output. `--probe-gpu-priority` is a
CPU-only probe pinning parsing/precedence/ranges/encoding/report format and the
actual argv matching path for empty `--gpu-priority=`.

Validation (r7 diagnostic): `ArcPower.ScreenSharpen.cpp`
`B2CAE4809E0067701DD88C11204EC24E70892B0D034A6DB92F5FEB6F29976C96`; probe build
`CBC4A0A6...` (935,424 B) passed all 18 run probe modes including the updated
`--probe-gpu-priority` (`empty-cli-argv=off-over-env`: actual
`--gpu-priority=` argv path resolves to off/source=cli over a non-empty
environment); `--probe-combined-cursor` exits 1 in this desktop/E33 session
with the same pre-existing sprite-draw/`spriteSeen=0` environmental failure
as the baseline (no assertion change); `--probe-dwm-fill` not run. Committed
helper `478122DAB60A16609B897CA59021A1A5EEF03128D18FBE244E4E0304B95EEB14`
(935,424 B), `HELPER_SHA256` updated in
`src-tauri/src/backend/postprocess_sharpening.rs`. **No live sweep/promotion
was run**; the flag is diagnostic-only and `off` remains the default until a
separate live A/B passes the pre-registered gates in
`docs/sharpening-gpu-priority-2026-12-30.md`.

### Track B direct-sample RCAS diagnostic (2026-12-30)

The research-deferred `--direct-sample=<0|1>` / `ARC_POWER_DIRECT_SAMPLE`
(default off; bare `--direct-sample` = 1; CLI > env > default; invalid warns
and uses off) flag-gated experiment adds a WGC AIS-only DirectRcasPs path that
binds the WGC capture texture directly as the RCAS SRV with the client crop
origin/size in `outputViewportOrigin` (new `RcasDirectPS` entry in
`fsr1/ArcPower.Fsr1.hlsl`; `FsrRcasLoadF` offsets in-crop loads and returns zero
outside the crop so edge pixels match the pre-cropped copy path) and skips the
full-frame WGC-to-`cropTexture` `CopySubresourceRegion`. The WGC frame is held
in the existing 2-slot release ring as a staged direct slot until an event query
ended after the RCAS draw completes (flushed before Present); a newer capture
replacing an unrendered staged frame releases it immediately. Compute
EASU/RCAS upscale, SET/DDA, ASR and combined cursor routes are unchanged;
SRV/crop/geometry failures warn once and fall back to the existing copy path;
flag-off output and render path are byte-identical except for no new fields.
`INFO PRESENTER` appends `directSample=1` and `INFO CAPTURE_SUMMARY` appends
`directSample=1 directSampleRenders=<n> directSampleFallbacks=<n>` only when
enabled. `--probe-direct-sample` is a new headless WARP probe pinning parser
precedence/warnings/argv/env, 11 synthetic crop-parity cases
(`maxDirectCropDelta=0`), hold/release ordering, SRV/crop fallbacks and the
flag-off copy path; `--probe-fsr-shader` entries include `RcasDirectPS`.

Validation (diagnostic): `ArcPower.ScreenSharpen.cpp`
`CDC3A2E6AA0B482CD947F690D17BE9602D080CB48C63C70CD27DCF19C7B637F1`,
`ArcPower.Fsr1.hlsl`
`7A8B85A272B3A773903D44E2ABADF549B58DFCF1083584855E5AD7925AFCCCA4`;
probe build `C746E7CB...` (973,312 B) passed 19 of the 20 run probe modes
including `--probe-direct-sample` and the updated `--probe-fsr-shader`;
`--probe-combined-cursor` exits 1 in this desktop/E33 session with the same
pre-existing sprite-draw/`spriteSeen=0` environmental failure as the baseline
(no assertion change); `--probe-dwm-fill` not run. Committed helper
`59EC376DE4471D920CB50C1886DC835ED58C9B7736FA451788B25E2F374CC75D`
(973,312 B), `HELPER_SHA256` and `FSR_ASSETS` updated in
`src-tauri/src/backend/postprocess_sharpening.rs`; release host rebuilt
(`3A149CD1AC5CC2F7A1D41CC2B5F69AC1312E32675E4C7A931E3FB4B3EB48F026`, `40,267,264` B). Tests:
`npx tsc --noEmit` pass; tracked node tests 520 pass / 0 fail;
focused pin test `bundled_helper_resolves_from_the_source_checkout_and_matches_the_pin`
1 passed; `Rust lib 2365 passed / 0 failed / 35 ignored`. **No live sweep/promotion was run** (no E33/Arc
Power launch, no PresentMon cell, no Sysman/IGCL, no packaging, no commit);
the flag is diagnostic-only and `off` remains the default until a separate
live A/B passes the pre-registered gates in
`docs/sharpening-direct-sample-2026-12-30.md` (cells `off`, `direct`,
`abs:24`, `abs:24+direct` with adjacent AIS-OFF brackets in FG ON/OFF).

Render-scoped GPU priority diagnostic (2026-12-30, r8): `--gpu-priority-scope=
<all|render>` / `ARC_POWER_GPU_PRIORITY_SCOPE` (default `all`, CLI > env >
default, invalid warns and uses `all`). `all` keeps the existing init-once
GPU priority; `render` defers only the `rel`/`abs` GPU token to the shared
`renderPreparedFrame` path (WGC source/display/tick and SCALE; process tokens
stay init-once; legacy SET `render()`/`renderASR()` stay baseline): boost
before the first render command, end+flush an event query and wait at most
50 ms while boosted, then restore the init baseline priority before Present /
next capture; timeout/failure/exception always restores and proceeds (never
fatal), warning once and counting boosts/restores/failures/timeouts in `INFO
CAPTURE_SUMMARY` only when `scope=render` with a non-off spec. `INFO
GPU_PRIORITY` now always appends `scope=<all|render>` (off scheduling and
earlier fields unchanged; under `scope=render` `applied=` lists init
components only, so a GPU-only cell logs `applied=none`, deferred).
`--probe-gpu-priority` extended for scope parsing/precedence/argv/env/invalid
fallback, init plan, fallback decision and pure boost-render-wait-restore-
present ordering; 19 of 20 headless probes exit 0 (`--probe-combined-cursor`
environmental exit 1 unchanged, `--probe-dwm-fill` not run). Source
`ArcPower.ScreenSharpen.cpp`
`DD6AA3E7C26AC7E5351665915CE44574051E4B5A90984EFFD54DFD3E5DB278E0`; probe
build `4E9B78D7...` (992,768 B); committed helper
`62ACAB4B3889D2CC4AE0D658802968295EC03FCAC53019DC0AF5E08DB781A0AC` (992,768 B),
pin updated in `src-tauri/src/backend/postprocess_sharpening.rs`; release
host rebuilt (6CC577C5F00A37C45CE73A3A70F4918AE1AFA05AFC66F3E36067069A79154486, 40,267,264 B). `npx tsc --noEmit`, focused pin test,
Rust lib and tracked node tests pass; **no live game/helper/PresentMon/E33
run, Sysman/IGCL, packaging or commit**; priority default remains `off` and
scope default `all` until the render-scoped live cells pass
`docs/sharpening-gpu-priority-2026-12-30.md`.

