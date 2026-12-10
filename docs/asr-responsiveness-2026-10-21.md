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
