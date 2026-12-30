# Arc Power - Feature details

> 2026-12-10: Corrected the Auto Tuning summary to the shipped constants: core +175 MHz, separate 5 s PL and voltage windows.

The deeper feature set behind the [README](../README.md) key features. This page
is end-user documentation; architecture and IGCL integration notes live in the
other files of this directory.

## Expert controls

Capability-gated and hidden when the GPU does not expose them:

- VRAM frequency offset
- VRAM voltage offset
- GPU voltage lock
- Custom VF curves

These controls only appear on hardware that reports support for them.

Alchemist (A-series) also supports a driver-backed negative voltage offset
for undervolting. Arc Power bounds that control to **-200 mV in both Stock
and Advanced** - A-series cards are unstable beyond that, so the UI never
offers more. Battlemage (B-series) exposes the documented **-500 mV Stock /
-800 mV Advanced** floors. Every apply verifies the driver read-back.

### Applying changes

Each dirty control keeps its own per-card **Apply** (the precise single-control
path). The Tuning footer also has one global **Apply**: it sends only the
controls whose chip state is dirty, plus the active VF curve, in one
`applySettings` transaction. Fan, GPU Lock and Auto Tuning are not part of
that payload - they keep their own controls. The footer summary reads
`N pending changes` (or `No pending changes`), the button is hidden when clean
and in Lock mode, and a multi-control result is one aggregate toast. A partial
batch reads `N of M applied` and names the refused controls; the refused
control keeps its draft and its own error toast.

## Tuning profiles

Saved tuning profiles can be edited directly from their profile cards. The
editor opens from the stored profile values (not the live driver state), is
available only on the profile's uniquely identified owning GPU, and validates
against that GPU's already-loaded capabilities. Saving changes the saved
profile only; it does not apply settings or change which profile is active.
The edited values take effect on a later explicit Load or enabled boot apply.
Legacy profiles without a saved physical-GPU owner remain non-editable. The
editor reuses Tuning's supported scalar sliders, fan graph, fan modes, curve
presets and point editing. VF curves remain available in Tuning but are not
viewable or editable in the profile editor. Existing saved VF curves and their
metadata remain unchanged when other profile controls are saved. Unsupported
controls stay hidden and their saved values are preserved unchanged. Scalar ranges still use capability-aware step validation;
rounded number-field display does not let browser form validation reject a
valid value before the editor's validator runs.

## Extended range

On Alchemist (A770-class), power limits up to **375 W** and temperature
limits up to **115 °C** are available in Advanced OC Mode. Values above the
standard 252 W / 90 °C require an elevation prompt and an explicit confirm.
The <=315 W range applies through a bundled 2023-era IGCL runtime (Intel's
own, BSD-3-Clause, attributed in `THIRD_PARTY_NOTICES.txt`), which the
kernel-mode driver still accepts. Above 315 W, the limit applies through
the Level Zero sysman power pair (`zesPowerSetLimits`, sustained + burst
limits written in ONE call - the same mechanism that syncs the PL2 burst
domain on every apply today); the app-verified sysman acceptance ceiling on
the A770 is 375 W (the physical budget: 2x8-pin 300 W + slot 75 W), and
requests above the ceiling are refused honestly, never clamped.

## Safety design

- **Clamped ranges** - every value is bounded to the device-reported minimum
  and maximum in both the UI and the backend; Arc Power never overrides
  driver-level ceilings.
- **Verified read-backs** - every apply is confirmed by reading the value back
  from the driver, including a delayed re-read to catch momentary "lies". A
  setter returning success but leaving the read-back unchanged is reported as a
  failure, never as "applied".
- **Honest refusals** - when the driver refuses, you get a truthful per-control
  error with a message you can act on, never a silent failure or a fake success
  state.

## Stability test

A stability test drives a native D3D11 workload that keeps several submissions
in flight and adds a streaming sweep over the whole resident set. On the
owner's B580 a 60 s stock run moved from 42% mean utilisation and ~2.4 GB
touched to ~96% and ~11.6 GB of the card's 12 GB, so the stability test exercises the
memory system instead of idling between submissions. The run gates on WHEA,
Display driver-fault events, WebView2 process faults, telemetry freshness, a
rotating band integrity probe and VRAM evidence; the power threshold is 114%
of the reported board power (skipped, and stated, when no watt base exists).
A Sysman interface the driver does not implement degrades only that lane and
is recorded, so a run with clean workload/WHEA/artifact evidence can still
pass. A pass means no crash, TDR, artifact or WHEA in the window - a starting
point, not a guarantee. Reports carry the workload counters, both bandwidth
bases (issued traffic and unique per-submission traffic) and the VRAM
temperature source.

The run also reads the Windows TDR policy (`TdrLevel`, `TdrDelay`,
`TdrDdiDelay` under
`HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers`). The host publishes
both sides of the verdict: **effective** is the policy Windows loaded at this
boot (recorded on first observation) and **observed** is the live registry,
while the state (`safe`, `unsafe`, `unknown`) always describes the policy
actually in force. Outside that envelope - a `TdrDelay` or `TdrDdiDelay`
over 5 s, or a `TdrLevel` other than the Windows default 3 - the verdict is
`unsafe`: a raised timeout lets a hung GPU sit mid-run far longer than a
stress-test window can reliably survive. Windows loads the TDR policy with the
display driver stack, so **an edited registry value is not in force until the
machine restarts**: the verdict then carries `rebootPending` and the UI says
a restart is required instead of pretending the change already applied.

Auto Tuning (Overclock and Undervolt) checks that verdict before it plans or
writes anything. An unsafe or reboot-pending policy shows an inline warning
with a one-click **Revert TDR delay** for the consented tweak plus
**Proceed anyway** / **Cancel**, and a reboot-pending verdict also shows the
restart note; proceeding is recorded as a TDR-policy override in the sweep
journal. An **unknown** or unassessable policy blocks the same way but offers
**no Revert and no restart claim** - there is nothing known to revert and no
reboot that is known to fix it - so only Proceed anyway / Cancel are shown. Because a revert only changes the live registry, a follow-up
verdict that is still unsafe or pending keeps the gate closed with a restart; a
verdict that comes back fully safe (the tweak was applied mid-session and never
became boot-effective) continues the start with no restart.

A run that stops making progress aborts instead of waiting out its window. A
workload that stops retiring work for 1500 ms without a device-removed event
aborts as `workload-hung`, and a watchdog aborts as `workload-stalled` after
3 consecutive checks in which neither submissions nor probe readbacks advance
(2 consecutive checks below a 400 ms cadence). That is a count of samples at
the configured cadence - 250 to 2000 ms, default 600 ms - not a fixed
wall-clock bound. A TDR is reported with the TDR reason and is never folded
into `unavailable`; the live driver-error lane counts host-flagged samples
(identity mismatch or a lost-device read) as `driverErrorCount`, so a driver
fault surfaces even when the event log has no matching record. `workload-hung`,
`workload-stalled` and `tdr-policy-unsafe` each render their own
"Aborted — …" line in the stability test panel; an unrecognised reason still falls
back to a bare "Aborted".

## Runtime capability detection

Limits, ranges, steps, and units are read from the GPU at launch - never
hardcoded. The UI only shows what the device actually supports.

## System tray

Quick access and apply-on-startup controls without opening the window.

## Elevation model

- Dev builds delegate applies that need it to an elevated self-worker (one UAC
  prompt per apply).
- The packaged EXE is always elevated, so applies run in-process with no
  prompts; apply-on-startup runs through an elevated scheduled task.
- The warranty-waiver gate is prompted at open and on first apply; acceptance
  is permanent, and an apply that hits an unset waiver re-prompts once and
  retries automatically. OC-locked GPUs (Arc B50 / Arc Pro B50-class - the
  driver refuses `ctlOverclockWaiverSet` with `ERROR_UNSUPPORTED_FEATURE`)
  have no waiver: no prompt, the dashboard row reads "Not supported on this
  GPU", and fan/profile applies skip the gate (the driver's per-control
  refusals are the honest floor).

## Overlay and monitoring accuracy

- **FPS and frametime** - the preferred source is native RTSS shared memory
  for the foreground game's process. It supplies the game's own FPS,
  instantaneous frametime, native averages, and frame-time percentiles. If
  RTSS is not installed, is not running, or cannot hook the game (or its
  sample goes stale), Arc Power falls back to the bundled PresentMon v2.5.1
  console sidecar, which spawns per foreground process and reads that
  process's display-cadence frame intervals from Windows present ETW events
  (about a 500 ms window, 2.5 s stale horizon, then null - there is no DXGI
  desktop-presentation fallback). The ETW capture requires elevation, which
  the packaged Arc Power executable requests; an unelevated dev run degrades
  to "-" when RTSS is also absent. The custom Arc Power installer can install
  RTSS through WinGet and skips that step when RTSS is already installed.
- **FPS limiter provider** - the General Graphics FPS Limit and each saved
  per-game FPS Limit use RTSS's verified profile limiter when its profile API
  is available. If RTSS cannot be read back or rejects a write, Arc Power
  keeps the existing Intel IGCL limiter path for that operation.
- **API badge** - the foreground graphics API is detected from the process's
  loaded modules: Vulkan and OpenGL-with-a-vendor-ICD rank above DirectX, a
  bare system OpenGL falls through to DirectX, and launcher-owned windows
  fall back to the child process that renders.
- **Classic stock theme** - the overlay renders the flat Classic surface by
  default. The former Arc theme is retired; a stored `arc` resolves to Classic
  at read time and the theme control is gone.
- **Stock HUD plan** - a fresh install and the editor's `New layout` start from
  CPU (Util, Temp, Power), GPU (Util, Core clock, Temp, Power), VRAM (VRAM,
  VRAM temp), RAM, FPS, Frametime, API - all centered with zero gap/offset.
  Existing saved layouts are never rewritten.
- **Single-adapter labels** - one GPU shows `GPU` / `VRAM` with no ordinal;
  two or more show `GPU1`/`GPU2` and `VRAM1`/`VRAM2` (custom labels get the
  `1`/`2` suffix only on multi-adapter plans).
- **Model-name headings** - CPU/GPU headings show the compact chip model
  (for example "A770" or "i7 5775C") by default. A custom row label overrides
  it; the old chip-name toggle was removed.
- **Frametime as a row** - the frametime graph is its own add/remove/reorder
  row in both renderers. RTSS emits its "<OBJ=...>" graph tag at that row's
  position; the Arc Power panel draws the chart where the row sits.
- **Glued units + a header divider** - every overlay value-unit pair is one
  token ("50W", "16.67ms" - never "50 W"), and a single aligned vertical
  divider line separates the FPS/CPU/RAM/GPU/VRAM row headers from their
  values (the column widens automatically when the chip-name labels are
  on; the headerless API row sits below the line).
- **Refreshed ReBAR + a straight value column** - the ReBAR pill refreshes
  on fast boots (concurrent boot readers share one driver query, so the
  pill lands green on the first render instead of staying gray), and every
  overlay row's values start at the same x - one character right of the
  divider line, never overlapping it.
- **Divider margins + an API header** - the overlay divider keeps a clear
  gap on both sides (the header side widened; every value starts two
  characters past its padded label, ~1.25ch right of the line), and the
  API row gained its "API" header - it is now the sixth labeled row of
  the divider column, its value after the line like the other five.
- **Temperatures** - CPU, GPU and VRAM temperatures round to whole degrees;
  AMD Ryzen CPU wattage comes from the RAPL energy counters (with an honest
  status in the log when the counters are unavailable or frozen).
- **RAM brand** - the JEDEC manufacturer decode covers more raw encodings,
  with a part-number fallback for modules whose SPD brand string the board
  BIOS reports as "Unknown".
- **M20 UI compaction** - the overlay divider now scales with the overlay
  size slider (its font is tied to the same scaled root as the rows), the
  Settings page was condensed so all cards fit the window without scrolling
  (with shorter, one-line descriptions), the Core-Offset range line hides
  when the gpuLock page switches to Lock mode, and the tuning sliders' blue
  fill no longer crosses the dark-blue thumb.

- **Alchemist fan Fixed mode** - on the Alchemist line (the dedicated fixed-speed API refuses with ERROR_UNSUPPORTED_FEATURE on the current driver), Fixed mode works through the flat-table mechanism: the fan-capability probe falls back to a flat 2-point speed table, the Fixed apply writes the flat table and verifies by read-back, and the editor's Fixed chip enables with the fixed % slider (a flat table reads back as the honest 'fixed' mode while the Curve chip still shows the table points).

## Game session summaries

Arc Power follows each catalogued game **process** and records one summary when
that process exits (or the host exits): process lifetime, focused time,
sampled average/minimum/maximum FPS, the sampled 1% low, GPU temperature,
board power, GPU utilization and the VRAM peak. Duration is the process
lifetime, backdated to the process creation time so a game already running
when Arc Power launches is not reset to zero; the backdate is capped at Arc
Power's own start, so time before the app was watching is never claimed.
Alt-tabbing, another monitor or a loading screen does not pause it. "In
focus" is stored separately and is the time the game owned the foreground.
FPS and telemetry are still sampled only while the game is in focus, so a
long background stretch lowers the sample count relative to duration; the
card labels FPS "Frame rate (in focus)" and no verified sample reads
"Not captured". Rows written before process-lifetime duration have no
focusMs and are labelled "Duration (focused)" instead of being presented as a
whole-session lifetime. The Dashboard's bottom card shows the most recent
session resolved against the game catalog (catalog display name plus
banner/artwork), falling back to the executable name with a "Not in catalog"
chip and a neutral cover when there is no catalog match. When the newest row
has no verified FPS sample, the card shows the same game's last measured
session within five minutes instead. Each Game Profile shows its own game's
last session. The store keeps at most 1000 sessions for 30 days, and no
process id or other process identifier is written to disk. "Sampled" means
the value comes from the telemetry poll cadence, not from a per-frame capture.

## Recording and clip export

Clip export in the recording editor reports real progress. FFmpeg runs with
`-progress pipe:1 -nostats`, and the parsed progress blocks move
monotonically through 1-95% while the clip is written; 100% appears only after
the file is published. A rejected encoder is pushed back to the page as
Automatic with an explicit error, and a stop that times out reconciles the
engine instead of reporting success over a recorder that is still running.

GIF export generates a 256-colour palette from the clip and dithers it
instead of using FFmpeg's fixed 8x8x4 GIF palette, so dark UI colours stay
accurate. HDR recordings (PQ or HLG) are refused for GIF with an explicit
message until tone mapping is available; export an MP4 clip instead.

## Resizable BAR (ReBAR)

The ReBAR pill is decided from the BAR the OS assigned (Windows ConfigMgr's
allocated log config, readable without elevation), not from the driver's
`resizable_bar_enabled` flag. An assigned memory window of at least 2 GiB
reads "on"; a small ConfigMgr window reads "off"; a WMI-only small range needs
an explicit supported-but-disabled driver answer before it can say "off"; a
sub-256 MiB WMI figure is ignored as a mis-join; unreadable or conflicting
evidence stays unknown rather than claiming "off". The driver flag is
corroboration, not the verdict. Each adapter's evidence is appended to
`%APPDATA%\ArcPower\rebar-diagnostic.log` under one session header.

## Overlay layouts

Overlay Settings can keep several named layouts. A layout is a list of rows;
each row groups HUD stats, and carries an alignment, a gap and a pixel offset.
The preview renders the same formatter output and the same markup as the HUD,
and rows drag on an 8 px grid inside a safe-margin guide. Layouts saved before
rows existed open as the historical six-line stack and migrate on save. The
renderer validates every payload and falls back to the six-line stack rather
than showing a malformed HUD.

## Tweaks

Each Tweaks card is a fixed two-column status table: the category pill and the
state pill share one width, with centred labels and one row height, so all
twelve pills align at every window width. The **Long computation stability
(TDR delay)** card raises `TdrDelay`/`TdrDdiDelay` to 60 s for long compute
runs and carries a **Restart required** chip; the app snapshots each prior
value before writing, so Revert restores an exact custom value or removes a
value that did not exist, and the card reports the live default, applied and
custom values. The other cards (MPO, HAGS, Game DVR, Windows Update driver
exclusion, power plan) report their live state the same way and revert to the
OS default rather than a guessed value. An apply reports each step; a failing
step names what it tried to write and why it failed (for example
`access denied (0x5)`), a run that landed nothing says Revert is a no-op, and
a host that cannot apply at all disables the buttons with the reason instead
of starting a run that cannot land.

## Auto Tuning

The Tuning Controls header has an **Auto Tuning** button that opens a compact
floating dialog. It runs four stages by default: the **power limit to the
device maximum**, the **voltage offset to +30 mV** (when the range allows
positive offsets; a negative-only range keeps a bounded -10 mV sweep), the
**core offset in 25 MHz steps to 175 MHz**, and the **VRAM offset in 25 MHz
steps to 2500 MHz** (the VRAM stage is on by default and can be unchecked).
PL and voltage each get their **own 5 s window** (10 s total); the +30 mV voltage step runs after PL and before the core
ramp, is kept for the rest of the run and saved in the profile. Each core step
runs a **20 s** window and the last passing step a **60 s** final stability test;
VRAM then walks **25 MHz steps to 2500 MHz** with a 3 s settle, an **8 s**
window and a **60 s** confirmation. Every window
requires fresh samples and a positive artifact-check delta and checks WHEA,
TDR, artifact readbacks, thresholds and temperature. The dialog shows
a collapsed preflight summary (the full check list expands in place), the dial with
live progress per step and the saved profile
(named **Auto OC**; the legacy matcher still reads the old **Auto Tuning**
name when migrating a profile). A pass means no crash, TDR, artifact or WHEA in the
stress-test window - a starting point, not a guarantee. The live run is available in
every build, release included, whenever Arc Power is running elevated and the
GPU passes the preflight; no environment variable or special build is needed. A
mock host offers a labelled no-write preview. Before every apply the sweep
writes the durable `auto-oc-journal.json`, which blocks the boot profile apply
while it is pending; the pre-sweep settings are restored and read back on abort
or cancel, while a crash leaves the journal pending for the next boot's gate,
and the step/stress-test budget is bounded. Thermal, TDR and WHEA evidence abort
the run; an artifact mismatch ends the step at the last passing value instead
of killing the sweep.

A successful run keeps the tested settings live but unsaved and opens an
**Auto Tune Result** panel above the dialog with a **Setting | Before test |
Tested | Safer step** comparison. **Apply tested** applies the tested tuple,
**Apply safer step** applies one tuner step safer (core and VRAM back one step,
clamped at stock and the pre-run VRAM clock, power limit and voltage unchanged
- the safer tuple is not re-tested), and **Dismiss** closes only a preview or a
proven reset: a live result is never discarded by dismissal and waits for an
apply, a reset, or an explicit close of an error result. The dialog stays inert
behind the panel, which takes focus on its tested action when available. In a mock host the run is a labelled no-write
preview: the panel opens for both Overclock and Undervolt, but both apply
actions stay disabled and Dismiss only closes it.

The dialog also has an **Undervolt** mode:
VF Overclock (the per-point VF-curve lift) was removed in this release. Saved
curve-only Auto Tuning profiles (`vfCurveAutoTuned:true`) still apply
unchanged. Undervolt keeps the current power limit, which it does not raise,
captures a 24 s STOCK clock baseline (plus one noise retry when the first
window is noisy), then walks the voltage rungs downward in a **-20/-40/-60 mV**
ladder (three candidates) and keeps the deepest candidate that holds the stock
clock inside the baseline noise band. Each candidate settles 3 s and runs a
24 s evidence window; the walk then runs the same 25 MHz VRAM steps as
Overclock on a 12 s screen window (its probe-cycle shortfall is advisory - it
never surfaces as an error and never demotes or steps the ladder back), and the
kept tuple gets one 60 s validation (a failing tuple steps
down to the next distinct tuple, up to three). Undervolt varies the load to
exercise the voltage-frequency curve rather than only its top operating point;
a window that did not demonstrate a sweep is unverified, not a pass. Every
window checks WHEA, TDR,
artifact readbacks, thresholds and temperature, and a row only PASSES with
probe coverage (a check was recorded), load evidence (unique DRAM traffic above
the profile-scaled Auto-OC load floor) and reach (the peak clock reached the ACHIEVABLE
reference - the lower of the requested rung and the stock peak the baseline
measured - within 50 MHz, so a curve point above the card's boost ceiling is
never the bar). A VRAM step that ends the session early is that step failing:
the ladder reverts to the last passing VRAM value, proves it, and the 60 s
combined validation runs on a fresh session. A candidate or final-validation
coverage-only failure gets one 60 s same-tuple retest (the run spends at most
two); a VRAM coverage retest is 12 s, and a VRAM probe shortfall alone is
advisory and never surfaces as an error. A terminal the host
publishes before the window's own duration never validates anything. The saved
**Auto UV** profile (legacy **Auto UV VFCurve** profiles still apply) carries
the VF curve, its STOCK reference, the raw power-limit value, fan Auto and
`ocOnBoot:false`; the combined tuple (curve + VRAM) is re-read and verified
before the save, and a failed restore keeps the journal instead of substituting
a synthetic stock curve.
