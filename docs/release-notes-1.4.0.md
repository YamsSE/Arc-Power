# Arc Power 1.4.0 release notes

These notes cover the 1.4 line through the unreleased fixes on this branch.
The full per-change record is in [CHANGELOG.md](../CHANGELOG.md).

## Stability Lab

- The native D3D11 stress test now keeps several submissions in flight and streams a
  sweep over the whole resident set. On the owner's B580 a 60 s stock run moved
  from 42% to ~96% mean utilisation and from ~2.4 GB to ~11.6 GB of the 12 GB
  card, so the test reaches the memory system instead of idling between
  submissions.
- The power gate compares watts with a watt threshold derived from the reported
  board power (114%, 247.4 W on a 217 W limit). When the device reports no watt
  base the gate is skipped and the report says so.
- A Sysman interface the driver does not implement is recorded as unsupported
  and degrades only that lane; a clean workload/WHEA/artifact run can still
  pass. A genuinely degraded memory-health result still aborts.
- Reports expose the in-flight and sweep counters, both bandwidth bases
  (issued traffic and unique per-submission traffic) and the VRAM temperature
  source.

## Monitoring

- Native VRAM temperature reads IGCL again with an LHM fallback; the sample
  records whether IGCL, LHM or neither answered. `gpu_telemetry` had shipped
  as an orphaned module with no callers.
- Unavailable telemetry renders as a dash rather than a real 0 A / 0 C.

## Recording

- Clip export reports real progress: FFmpeg runs with `-progress pipe:1
  -nostats`, progress is monotonic across 1-95%, and 100% appears only after
  the clip is published.
- An encoder rejected at start is surfaced as "reset to Automatic" instead of
  silently changing on disk, and a timed-out stop reconciles the engine rather
  than reporting success over a live recorder.

## Profiles

- The Profiles device-state guard recovers after boot: it subscribes to device
  state, clears itself when capabilities arrive, offers a retrying action and
  reports the failure reason.

## Dashboard

- The last-session card moved from Monitoring to the bottom of the Dashboard.
  It joins the game catalog for the display name and artwork, shows FPS as
  mean/min-max (or "Not captured"), and falls back to the executable name with
  a "Not in catalog" chip.

## ReBAR

- ReBAR is decided from the OS-assigned BAR (Windows ConfigMgr, unelevated)
  instead of the driver's `resizable_bar_enabled` flag. A 2 GiB-or-larger
  assigned window is on; a small ConfigMgr window is off; a WMI-only small
  range needs explicit driver agreement; unreadable or conflicting evidence
  stays unknown.
- Each adapter's verdict, source, BAR size and raw driver answer are appended
  to `%APPDATA%\ArcPower\rebar-diagnostic.log`.
- The 1.3.5 -> 1.4 release contained no ReBAR fix; the 1.3 detection had only
  been verified on one B580.

## Tweaks and UI

- Tweaks status pills share one fixed two-column table and align at every
  window width. The new **Long computation stability (TDR delay)** card raises
  `TdrDelay`/`TdrDdiDelay` to 60 s, snapshots the prior values and restores
  them exactly on Revert.
- Settings pairs the Hotkeys card with Sidebar tabs; the Driver Library hero
  no longer clips its title; Dashboard, Graphics, Tuning and the Overlay
  sub-view share one hero/toolbar grammar and the frozen page-title scale.

## Installer and updater

- A standard per-machine NSIS setup (`build/setup.nsi`) replaces the bespoke
  Rust `--install`/`--uninstall` executor and the WebView setup window. It
  installs to `%ProgramFiles%\Arc Power`, registers under HKLM, ships its own
  `uninstall.exe`, and keeps user data unless the explicit cleanup is chosen.
- The installed updater exits, stages a supervisor and runs the setup silently
  with `/S` and `/D=<install dir>` last; a non-zero setup exit is reported
  without relaunching.

## Known limits

- The NSIS setup has one interactive install/uninstall cycle on the dev machine
  (2026-12-07, pre-final artifact; the captures are kept with the development
  evidence and are not shipped); it exposed the `$APPDATA` cleanup defects. The
  current source still needs the elevated VM pass in
  `docs/manual-verification/installer.md`. Silent update is unexercised; code
  signing is not implemented, so the live update round trip is blocked on it.
- ReBAR has not been field-tested on A-series or OEM-driver hardware.
- Automatic stock restore at boot after a crash mid-sweep is implemented and
  fixture-tested: an elevated, non-mock start reconciles a pending Auto-OC
  journal before the boot profile apply, and shutdown and WebView-fault
  recovery share the same bounded recovery path; an unelevated start leaves the
  journal pending until an elevated start. A live B580 kill-mid-sweep
  boot-recovery pass remains a desktop hardware gate.
- `--ui-verify` is retired with the Electron host. `--mock` runs the native,
  brokerless host (`scripts/run-tauri.ps1 -Mock`), not Electron; shipped builds
  are Electron-free.
- The issued bandwidth counter is not a DRAM measurement and is labelled
  accordingly.
